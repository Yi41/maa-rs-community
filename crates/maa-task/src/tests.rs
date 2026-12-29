use super::*;
use crate::slices::award::*;
use crate::slices::fight::*;
use crate::slices::mall::*;
use crate::slices::recruit::*;
use crate::slices::startup_mail::*;

#[test]
fn full_match_requires_whole_normalized_line() {
    assert!(ocr_text_matches("开始行动", "开始行动", true));
    assert!(!ocr_text_matches("开始行动 代理指挥", "开始行动", true));
    assert!(ocr_text_matches("开始行动 代理指挥", "开始行动", false));
    // NFKC + whitespace normalization applies to both sides.
    assert!(ocr_text_matches("开始 行动", "开始行动", true));
    assert!(ocr_text_matches("ＡＢＣ１２３", "ABC123", true));
    assert!(!ocr_text_matches("abc", "ABC", true));
    assert!(!ocr_text_matches("anything", "", true));
    assert!(!ocr_text_matches("anything", "", false));
}

#[test]
fn mail_allowlist_is_strict_and_fail_closed() {
    for mode in [MailMode::Inspect, MailMode::Claim] {
        for denied in [
            "TodaysSupplies",
            "StartToWakeUpCheck",
            "StartLoginBServer",
            "GameStartUpdateOCR",
            "OfflineConfirm",
            "OfflineConfirmImpl",
            "Mail@OfflineConfirm",
            "SwitchTheme@ToggleSettingsMenu",
            "CloseAnnos",
            "CloseAnnoTexas",
            "Mail@CloseAnno#next",
            "WeeklyTask",
            "AwardFinished",
            "DailyTask",
            "ReceiveAward",
            "NotDownloadVoice",
        ] {
            assert_eq!(
                mail_classify_name(mode, denied),
                MailNameClass::BlockedDangerous,
                "{denied} must be denied"
            );
        }
        for allowed in [
            "MailBegin",
            "MailReturnToHome",
            "Mail",
            "MailWithoutAward",
            "ReceivedAllMail",
            "LoadingText",
            "Mail@LoadingText",
            "LoadingTextPostDelay",
            "LoadingIcon",
            "ReturnButton",
            "ReturnButton@LoadingText",
            "ReturnConfirm",
            "QuickSwitch@ToHome",
            "QuickSwitch@ToHome@Entry",
            "QuickSwitch@ToHome@Open",
            "QuickSwitch@Confirm",
            "ReceiveMail",
        ] {
            assert_eq!(
                mail_classify_name(mode, allowed),
                MailNameClass::Allowed,
                "{allowed} should be allowed"
            );
        }
        assert_eq!(mail_classify_name(mode, "Stop"), MailNameClass::Stop);
        assert_eq!(mail_classify_name(mode, "Mail@Stop"), MailNameClass::Stop);
        assert_eq!(
            mail_classify_name(mode, "FromStageSN"),
            MailNameClass::BlockedUnknown
        );
    }
    assert_eq!(
        mail_classify_name(MailMode::Claim, "CloseTaskMail"),
        MailNameClass::Allowed
    );
    assert_eq!(
        mail_classify_name(MailMode::Claim, "CloseTaskMailDouble"),
        MailNameClass::Allowed
    );
    assert_eq!(
        mail_classify_name(MailMode::Inspect, "CloseTaskMail"),
        MailNameClass::BlockedUnknown
    );

    let names = vec![
        "Mail".to_string(),
        "ReceiveMail".to_string(),
        "OfflineConfirm".to_string(),
        "Stop".to_string(),
    ];
    match filter_mail_frontier(MailMode::Inspect, &names) {
        MailFrontier::Evaluate { allowed, watch } => {
            assert_eq!(allowed, vec!["Mail", "ReceiveMail"]);
            assert_eq!(watch, vec!["OfflineConfirm"]);
        }
        _ => panic!("expected evaluate frontier"),
    }
    match filter_mail_frontier(MailMode::Claim, &["Stop".to_string()]) {
        MailFrontier::CompleteEmpty => {}
        _ => panic!("Stop-only frontier must complete safely"),
    }
    match filter_mail_frontier(
        MailMode::Claim,
        &["OfflineConfirm".to_string(), "Stop".to_string()],
    ) {
        MailFrontier::Blocked(blocked) => assert_eq!(blocked, vec!["OfflineConfirm"]),
        _ => panic!("dangerous blocked frontier must fail closed"),
    }
    match filter_mail_frontier(MailMode::Inspect, &["CloseTaskMail".to_string()]) {
        MailFrontier::Blocked(blocked) => assert_eq!(blocked, vec!["CloseTaskMail"]),
        _ => panic!("claim-only node must be blocked in MailInspect"),
    }

    assert_eq!(
        mail_input_capability(MailMode::Claim, "ReceiveMail"),
        "mail:claim"
    );
    assert_eq!(
        mail_input_capability(MailMode::Claim, "CloseTaskMailDouble"),
        "mail:claim"
    );
    assert_eq!(
        mail_input_capability(MailMode::Claim, "Mail"),
        "mail:inspect"
    );
    assert_eq!(
        mail_input_capability(MailMode::Inspect, "ReceiveMail"),
        "mail:inspect"
    );
}

#[test]
fn fight_allowlist_is_strict_and_dangerous_nodes_fail_closed() {
    let dangerous = [
        "UseMedicine",
        "UseMedicine@Stop",
        "MedicineConfirm",
        "MedicineNotConfirmed",
        "MedicineConfirmed",
        "UseStone",
        "NoStone",
        "StoneConfirm",
        "StoneConfirmWait",
        "CloseStonePage",
        "CloseStonePageExceeded",
        "AbandonAction",
        "PrtsErrorConfirm",
        "FightMissionFailed",
        "FightMissionFailedAndStop",
        "OfflineConfirm",
        "OfflineConfirmAfterBattle",
        "AnnihilationConfirm",
        "StartButton1TryAgain",
        "StartButton2TryAgain",
    ];
    for mode in [FightMode::Inspect, FightMode::Start] {
        for name in dangerous {
            assert_eq!(
                fight_classify_name(mode, name),
                FightNameClass::BlockedDangerous,
                "{name} must be blocked dangerous in {mode:?}"
            );
            assert!(!fight_allowed_base(mode, name));
        }
        for stop in ["Stop", "PRTS1@Stop", "StartButton1@Stop"] {
            assert_ne!(
                fight_classify_name(mode, stop),
                FightNameClass::Allowed,
                "{stop} must never route to generic Stop"
            );
        }
        assert_eq!(
            fight_classify_name(mode, "UseMedicine@LoadingText"),
            FightNameClass::BlockedDangerous
        );
        assert_eq!(
            fight_classify_name(mode, "DailyTask"),
            FightNameClass::BlockedUnknown
        );
    }
    for allowed in ["StartButton1", "UsePrtsSuccessCheck", "UnableToAgent2"] {
        assert_eq!(
            fight_classify_name(FightMode::Inspect, allowed),
            FightNameClass::Allowed,
            "{allowed} should be observable in Inspect"
        );
    }
    assert_eq!(
        fight_classify_name(FightMode::Inspect, "StartButton1@x"),
        FightNameClass::BlockedUnknown,
        "unexpected node variants stay fail-closed"
    );
    for allowed in [
        "StartButton2",
        "PRTS1",
        "EndOfAction",
        "PrtsStillLoading",
        "CheckLevelUp",
        "ClickCorner",
        "ClickCornerAfterPRTS",
        "CloseAnno",
        "TerminalDefault",
        "GoLastBattle",
    ] {
        assert_eq!(
            fight_classify_name(FightMode::Start, allowed),
            FightNameClass::Allowed,
            "{allowed} should be allowed in Start"
        );
        assert_eq!(
            fight_classify_name(FightMode::Inspect, allowed),
            FightNameClass::BlockedUnknown,
            "{allowed} must not be traversed by Inspect"
        );
    }
    for action in ["Stop", "Input", "Swipe"] {
        assert!(
            !fight_action_safe(action),
            "{action} must not be a Fight action"
        );
    }
    for action in ["ClickSelf", "ClickRect", "DoNothing"] {
        assert!(fight_action_safe(action), "{action} should be safe");
    }
    assert_eq!(
        fight_input_capability(FightMode::Start, "StartButton1"),
        Some("fight:start")
    );
    assert_eq!(
        fight_input_capability(FightMode::Start, "CheckLevelUp"),
        Some("fight:start")
    );
    assert_eq!(
        fight_input_capability(FightMode::Start, "ClickCornerAfterPRTS"),
        Some("fight:start")
    );
    assert_eq!(
        fight_input_capability(FightMode::Inspect, "StartButton1"),
        None
    );
    assert_eq!(
        fight_input_capability(FightMode::Start, "UseMedicine"),
        None
    );
}

#[test]
fn fight_b6_fixed_stage_and_sanity_guard_are_strict() {
    for ok in [
        "1-7",
        "ATION1-7",
        "OPERATION 1-7",
        "OPERATION1-7",
        "RATION1-7",
    ] {
        assert!(
            fight_text_is_fixed_stage(ok),
            "{ok:?} should be fixed stage"
        );
    }
    for bad in [
        "S1-7", "H1-7", "EX1-7", "A1-7", "l1-7", "I1-7", "1-1-7", "11-7", "1-8", "1-17", "",
        "N1-7", "TION1-7",
    ] {
        assert!(!fight_text_is_fixed_stage(bad), "{bad:?} must be rejected");
    }
    let line = |text: &str, score: f64| OcrRegion {
        text: text.to_string(),
        score,
        rect: Rect::new(0, 0, 10, 10),
    };
    // Cost parsing: whole-string grammar only; never scrape digits from a misread.
    for (ok, want) in [("-6", 6), ("−6", 6), (" - 6 ", 6), ("-30", 30)] {
        assert_eq!(fight_parse_cost(&[line(ok, 0.99)]), Some(want), "{ok:?}");
    }
    for bad in [
        "1-6", "-0", "--6", "-6abc", "", "-06", "- 0", "+6", "6", "-", "−",
    ] {
        assert_eq!(fight_parse_cost(&[line(bad, 0.99)]), None, "{bad:?}");
    }
    assert_eq!(
        fight_parse_cost(&[line("-6", 0.79)]),
        None,
        "low score is unreadable"
    );
    assert_eq!(
        fight_parse_cost(&[line("-6", 0.99), line("-7", 0.99)]),
        None,
        "conflicting cost lines fail closed"
    );
    // Sanity pair: exactly one slash, both sides pure ASCII digits, max > 0, cur > max allowed.
    assert_eq!(
        fight_parse_sanity_pair(&[line("60/201", 0.99)]),
        Some((60, 201))
    );
    assert_eq!(
        fight_parse_sanity_pair(&[line("60 / 201", 0.99)]),
        Some((60, 201))
    );
    assert_eq!(
        fight_parse_sanity_pair(&[line("60/9", 0.99)]),
        Some((60, 9)),
        "cur > max (medicine overflow) is allowed"
    );
    for bad in [
        "60/0", "60/201/9", "6a0/201", "60/201a", "/201", "60/", "60//201", "60 201", "",
    ] {
        assert_eq!(fight_parse_sanity_pair(&[line(bad, 0.99)]), None, "{bad:?}");
    }
    assert_eq!(
        fight_parse_sanity_pair(&[line("60/201", 0.79)]),
        None,
        "low score is unreadable"
    );
    // Fixed 1-7 cost must be exactly 6, inside the general 1..=30 cap.
    assert_eq!(fight_evaluate_sanity_guard(55, 6), Ok(()));
    assert_eq!(
        fight_evaluate_sanity_guard(0, 6),
        Err("insufficient_sanity")
    );
    assert_eq!(
        fight_evaluate_sanity_guard(5, 6),
        Err("insufficient_sanity")
    );
    for bad_cost in [0u64, 12, 30] {
        assert_eq!(
            fight_evaluate_sanity_guard(100, bad_cost),
            Err(if bad_cost == 0 {
                "sanity_cost_out_of_range"
            } else {
                "fixed_stage_cost_mismatch"
            }),
            "fixed 1-7 cost {bad_cost} must be rejected"
        );
    }
    assert_eq!(
        fight_evaluate_sanity_guard(100, 31),
        Err("sanity_cost_out_of_range")
    );
    assert_eq!(FIGHT_MAX_SANITY_COST, 30);
    assert_eq!(FIGHT_FIXED_SANITY_COST, 6);
    assert_eq!(FIGHT_MAX_RUNS, 1);
    assert_eq!(FIGHT_CLOSE_ANNO_MAX_ATTEMPTS, 1);
    assert_eq!(FIGHT_RETURN_MAX_WAIT_MS, 10_000);
    assert_eq!(FIGHT_OCR_MIN_SCORE, 0.80);
    assert_eq!(FIGHT_NAV_MAX_ATTEMPTS, 3);
}

#[test]
fn template_presence_has_an_undecided_band() {
    let read = |score: Option<f64>, matched: bool| {
        let mut obs = mall_unknown_obs(String::new());
        obs.result.error = None;
        obs.result.score = score;
        obs.result.threshold = Some(0.8);
        obs.result.matched = matched;
        template_presence(&obs)
    };
    assert_eq!(read(Some(0.8), true), Presence::Visible);
    assert_eq!(read(Some(0.64), false), Presence::Absent);
    for unclear in [Some(0.79), Some(0.66), Some(f64::NAN), None] {
        assert_eq!(read(unclear, false), Presence::Uncertain, "{unclear:?}");
    }
    // Contradictory or broken observations are never read as an answer.
    assert_eq!(read(Some(0.5), true), Presence::Uncertain);
    let mut broken = mall_unknown_obs("template file not found".into());
    broken.result.score = Some(0.1);
    broken.result.threshold = Some(0.8);
    assert_eq!(template_presence(&broken), Presence::Uncertain);
}

#[test]
fn sanity_inspect_parser_accepts_only_one_trustworthy_pair() {
    let line = |text: &str, score: f64| OcrRegion {
        text: text.to_string(),
        score,
        rect: Rect::new(0, 0, 10, 10),
    };
    let read = |lines: &[OcrRegion]| sanity_parse_strict(lines).map(|(c, m, _)| (c, m));
    for (text, want) in [
        ("60/201", (60, 201)),
        (" 60 / 201 ", (60, 201)),
        ("0/135", (0, 135)),
        // Overflow after a refill is legitimate.
        ("250/135", (250, 135)),
    ] {
        assert_eq!(read(&[line(text, 0.99)]), Ok(want), "{text:?}");
    }
    assert_eq!(read(&[line("60/0", 0.99)]), Err("zero_max"));
    for bad in [
        "60/201/9",
        "6a0/201",
        "60/2o1",
        "/201",
        "60/",
        "60//201",
        "6 0/201",
        "060/201",
        "-60/201",
        "６０/201",
    ] {
        assert_eq!(read(&[line(bad, 0.99)]), Err("malformed_pair"), "{bad:?}");
    }
    assert_eq!(
        read(&[line("60/99999999999999999999999", 0.99)]),
        Err("malformed_pair"),
        "overflow is not a number"
    );
    for none in ["60 201", "60", ""] {
        assert_eq!(read(&[line(none, 0.99)]), Err("no_pair"), "{none:?}");
    }
    assert_eq!(read(&[]), Err("no_pair"));
    assert_eq!(read(&[line("60/201", 0.79)]), Err("low_confidence"));
    assert_eq!(read(&[line("60/201", f64::NAN)]), Err("low_confidence"));
    assert_eq!(
        read(&[line("60/201", 0.99), line("80/201", 0.99)]),
        Err("conflicting_pairs")
    );
    assert_eq!(
        read(&[line("60/201", 0.99), line("6a/201", 0.99)]),
        Err("malformed_pair"),
        "one bad line spoils the reading"
    );
    assert_eq!(
        read(&[line("理智", 0.99), line("60/201", 0.99)]),
        Ok((60, 201)),
        "lines without a slash are irrelevant"
    );

    let rect_line = |text: &str, score: f64, x: i32, y: i32, w: i32, h: i32| OcrRegion {
        text: text.to_string(),
        score,
        rect: Rect::new(x, y, w, h),
    };
    let lobby = vec![
        rect_line("172", 0.999, 42, 3, 155, 97),
        rect_line("十", 0.844, 19, 38, 42, 46),
        rect_line("理智/201", 0.999, 76, 103, 111, 39),
    ];
    assert_eq!(read(&lobby), Ok((172, 201)));
    assert_eq!(
        read(&[
            rect_line("250", 0.99, 42, 3, 100, 80),
            rect_line("理智/135", 0.99, 76, 90, 100, 30),
        ]),
        Ok((250, 135)),
        "lobby overflow above max is valid"
    );
    assert_eq!(
        read(&[
            rect_line("172", 0.79, 42, 3, 155, 97),
            rect_line("理智/201", 0.99, 76, 103, 111, 39),
        ]),
        Err("low_confidence"),
        "low-confidence current makes the lobby reading unknown"
    );
    assert_eq!(
        read(&[
            rect_line("172", 0.99, 42, 3, 155, 97),
            rect_line("理智/201", 0.79, 76, 103, 111, 39),
        ]),
        Err("low_confidence"),
        "low-confidence slash line makes the lobby reading unknown"
    );
    assert_eq!(
        read(&[rect_line("理智/201", 0.99, 76, 103, 111, 39)]),
        Err("missing_current")
    );
    assert_eq!(
        read(&[
            rect_line("172", 0.99, 42, 3, 100, 80),
            rect_line("173", 0.99, 42, 3, 100, 80),
            rect_line("理智/201", 0.99, 76, 103, 111, 39),
        ]),
        Err("ambiguous_current")
    );
    assert_eq!(
        read(&[
            rect_line("172", 0.99, 300, 3, 100, 80),
            rect_line("理智/201", 0.99, 76, 103, 111, 39),
        ]),
        Err("missing_current"),
        "a number elsewhere in the ROI is not accepted as current sanity"
    );
    assert_eq!(
        read(&[
            rect_line("172", 0.99, 42, 3, 155, 97),
            rect_line("理智/201", 0.99, 76, 103, 111, 39),
            rect_line("理智/202", 0.99, 76, 150, 111, 39),
        ]),
        Err("conflicting_pairs")
    );
    assert_eq!(
        read(&[
            rect_line("172", 0.99, 42, 3, 155, 97),
            rect_line("理智/201/9", 0.99, 76, 103, 111, 39),
        ]),
        Err("malformed_pair")
    );
}

#[test]
fn fight_single_battle_timeout_boundary_is_fail_closed() {
    assert!(!fight_battle_timed_out(Duration::from_millis(0)));
    assert!(!fight_battle_timed_out(Duration::from_millis(
        FIGHT_BATTLE_MAX_WAIT_MS - 1
    )));
    assert!(fight_battle_timed_out(Duration::from_millis(
        FIGHT_BATTLE_MAX_WAIT_MS
    )));
    assert!(fight_battle_timed_out(Duration::from_millis(
        FIGHT_BATTLE_MAX_WAIT_MS + 1
    )));
    assert_eq!(FIGHT_BATTLE_MAX_WAIT_MS, 300_000);
    assert!(!fight_return_timed_out(Duration::from_millis(
        FIGHT_RETURN_MAX_WAIT_MS - 1
    )));
    assert!(fight_return_timed_out(Duration::from_millis(
        FIGHT_RETURN_MAX_WAIT_MS
    )));
}

#[test]
fn recruit_tag_parser_accepts_ordinary_and_blocks_redline_or_rare() {
    let ordinary = vec![
        "近战位".to_string(),
        "先锋干员".to_string(),
        "治疗".to_string(),
        "输出".to_string(),
        "防护".to_string(),
    ];
    let a = recruit_parse_tags(&ordinary).expect("ordinary tags");
    assert_eq!(a.tags.len(), 5);
    assert!(a.hard_redline.is_empty());
    assert!(a.rare.is_empty());
    assert!(!a.manual_review_required);
    assert!(!a.recommended.is_empty());

    let redline = vec![
        "高级资深干员".to_string(),
        "资深干员".to_string(),
        "近战位".to_string(),
        "输出".to_string(),
        "治疗".to_string(),
    ];
    let r = recruit_parse_tags(&redline).expect("redline tags parse");
    assert_eq!(r.hard_redline, vec!["高级资深干员", "资深干员"]);
    assert!(r.manual_review_required);
    assert!(r.recommended.is_empty());

    let rare = vec![
        "支援".to_string(),
        "削弱".to_string(),
        "快速复活".to_string(),
        "控场".to_string(),
        "爆发".to_string(),
    ];
    let x = recruit_parse_tags(&rare).expect("rare tags parse");
    assert!(x.hard_redline.is_empty());
    assert_eq!(x.rare.len(), 5);
    assert!(x.manual_review_required);
    assert!(x.recommended.is_empty());

    // Upstream ocrReplace narrow normalization also catches abbreviated OCR lines.
    let abbrev = vec![
        "高级资".to_string(),
        "资深".to_string(),
        "近战位".to_string(),
        "输出".to_string(),
        "治疗".to_string(),
    ];
    let b = recruit_parse_tags(&abbrev).expect("abbrev redline parse");
    assert_eq!(b.hard_redline.len(), 2);

    // Unknown tag, wrong count, and duplicates all fail closed.
    assert!(recruit_parse_tags(&[
        "近战位".to_string(),
        "输出".to_string(),
        "治疗".to_string(),
        "防护".to_string(),
        "未知标签".to_string(),
    ])
    .is_err());
    assert!(recruit_parse_tags(&["近战位".to_string()]).is_err());
    assert!(recruit_parse_tags(&[
        "近战位".to_string(),
        "近战位".to_string(),
        "治疗".to_string(),
        "输出".to_string(),
        "防护".to_string(),
    ])
    .is_err());
}

#[test]
fn recruit_required_nodes_do_not_include_normal_refresh_button() {
    assert!(!RECRUIT_WATCH_TEMPLATE_NODES.contains(&"RecruitRefresh"));
    assert!(RECRUIT_WATCH_TEMPLATE_NODES.contains(&"RecruitNowConfirm"));
    assert!(RECRUIT_WATCH_TEMPLATE_NODES.contains(&"RecruitNoRefresh"));
    assert!(RECRUIT_WATCH_OCR_NODES.contains(&"RecruitNow"));
    assert!(RECRUIT_REQUIRED_NODES.contains(&"RecruitConfirm"));
    assert_eq!(RECRUIT_INPUT_CAPABILITY, "recruit:start");
    assert!(!RECRUIT_KNOWN_TAGS.contains(&"公开招募"));
}

#[test]
fn recruit_timer_guard_without_ocr_fails_closed_with_zero_write() {
    use maa_controller::MockController;
    use maa_resource::ClientVariant;

    let vendor = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../vendor/MaaAssistantArknights/resource");
    if !vendor.join("tasks.json").exists() {
        return;
    }
    let resources = ResourceSet::load(&vendor, ClientVariant::Cn, None).expect("vendor resource");
    let templates = TemplateLibrary::new();
    let ctrl = MockController::new(vec![]);
    let cancel = AtomicBool::new(false);
    let frame = Frame::new("timer-ocr-none", 1280, 720, vec![0u8; 1280 * 720 * 4]);
    let ctx = EngineContext {
        run_id: "run-timer-no-ocr",
        task_id: 1,
        task_type: "RecruitStart",
        resources: &resources,
        surface: SurfaceRef::from_controller(&ctrl),
        ocr: None,
        templates: &templates,
        cancel: &cancel,
        max_steps: 10,
        max_wall_ms: 0,
        boundary: None,
    };
    let resolver = TaskResolver::new(&resources);
    let mut traces: Vec<NodeTrace> = Vec::new();
    let mut on_trace = |t: NodeTrace| traces.push(t);
    let mut sink = TraceSink::new(&mut on_trace);
    let err = recruit_verify_nine_hour_timer(
        &ctx,
        &resolver,
        "RecruitStart",
        &mut sink,
        &frame,
        "timer-ocr-none",
    )
    .expect_err("missing OCR must reject the timer proof");
    assert_eq!(err.status, RunStatus::Failed);
    assert_eq!(err.reason.as_deref(), Some("recruit_time_ocr_failed"));
    assert_eq!(
        err.error
            .as_ref()
            .and_then(|e| e.context.get("reason_code"))
            .and_then(|v| v.as_str()),
        Some("recruit_time_ocr_failed")
    );
    let last = traces.last().expect("guard emits a failed trace");
    assert_eq!(last.node, "RecruitTimerH");
    assert_eq!(last.decision.reason_code, "recruit_time_ocr_failed");
    assert!(
        last.action.is_none(),
        "timer guard must not dispatch a write"
    );
    assert!(ctrl.clicks().is_empty(), "zero device click");
}

#[cfg(test)]
mod property_tests {
    use super::*;
    use proptest::prelude::*;

    fn region(text: impl Into<String>, score: f64) -> OcrRegion {
        OcrRegion {
            text: text.into(),
            score,
            rect: Rect::new(0, 0, 100, 40),
        }
    }

    proptest! {
        #[test]
        fn fight_text_is_fixed_stage_only_accepts_fixed_stage_and_known_prefixes(
            text in any::<String>(),
        ) {
            if fight_text_is_fixed_stage(&text) {
                let norm: String = text.chars().filter(|c| !c.is_whitespace()).collect();
                prop_assert!(norm.ends_with(FIGHT_FIXED_STAGE));
                let prefix = &norm[..norm.len() - FIGHT_FIXED_STAGE.len()];
                prop_assert!(prefix.is_empty() || FIGHT_STAGE_OCR_PREFIXES.contains(&prefix));
            }
        }

        #[test]
        fn fight_text_is_fixed_stage_accepts_known_prefixes_with_whitespace(
            prefix in prop::sample::select(
                std::iter::once("")
                    .chain(FIGHT_STAGE_OCR_PREFIXES.iter().copied())
                    .collect::<Vec<_>>()
            ),
            ws in "[ \\t\\n]{0,3}",
        ) {
            let text = format!("{prefix}{ws}1{ws}-{ws}7");
            prop_assert!(fight_text_is_fixed_stage(&text), "{:?}", text);
        }

        #[test]
        fn fight_text_is_fixed_stage_rejects_unknown_prefix(prefix in "[A-Za-z0-9]{1,6}") {
            prop_assume!(!FIGHT_STAGE_OCR_PREFIXES.contains(&prefix.as_str()));
            let candidate = format!("{}1-7", prefix);
            prop_assert!(!fight_text_is_fixed_stage(&candidate));
        }

        #[test]
        fn fight_parse_cost_accepts_positive_cost_with_whitespace(
            n in 1u64..=1_000_000u64,
            sign in prop::sample::select(vec!['-', '−']),
            ws in "[ \\t]{0,2}",
        ) {
            let text = format!("{ws}{sign}{ws}{n}{ws}");
            prop_assert_eq!(fight_parse_cost(&[region(text, 0.80)]), Some(n));
        }

        #[test]
        fn fight_parse_cost_ignores_low_score_or_non_cost_lines(
            n in 1u64..=1_000_000u64,
            low in 0.0f64..0.7999,
            noise in "[^\\-−\\n]{0,8}",
        ) {
            let lines = vec![
                region(format!("-{n}"), low),
                region(noise, 0.99),
            ];
            prop_assert_eq!(fight_parse_cost(&lines), None);
        }

        #[test]
        fn fight_parse_cost_fails_closed_on_conflicts_and_malformed_lines(
            n1 in 1u64..=1_000_000u64,
            n2 in 1u64..=1_000_000u64,
            tail in "[A-Za-z_/]{1,4}",
        ) {
            prop_assume!(n1 != n2);
            let conflict = vec![region(format!("-{n1}"), 0.99), region(format!("−{n2}"), 0.99)];
            prop_assert_eq!(fight_parse_cost(&conflict), None);
            prop_assert_eq!(fight_parse_cost(&[region(format!("-0{n1}"), 0.99)]), None);
            prop_assert_eq!(fight_parse_cost(&[region(format!("--{n1}"), 0.99)]), None);
            prop_assert_eq!(
                fight_parse_cost(&[region(format!("-{n1}{tail}"), 0.99)]),
                None
            );
        }

        #[test]
        fn sanity_parse_strict_roundtrips_valid_pairs_including_overflow(
            current in 0u64..=9999u64,
            max in 1u64..=9999u64,
            ws in "[ \\t]{0,2}",
            noise in prop::collection::vec("[^/]{0,10}", 0..4),
        ) {
            let mut lines: Vec<OcrRegion> = noise
                .into_iter()
                .map(|text| region(text, 0.95))
                .collect();
            lines.push(region(format!("{ws}{current}{ws}/{ws}{max}{ws}"), 0.80));
            let (got_current, got_max, matched) = sanity_parse_strict(&lines).unwrap();
            prop_assert_eq!((got_current, got_max), (current, max));
            prop_assert!(matched.text.contains('/'));
        }

        #[test]
        fn sanity_parse_strict_fails_closed_on_bad_pairs(
            current in 0u64..=9999u64,
            max in 1u64..=9999u64,
            other_max in 1u64..=9999u64,
        ) {
            prop_assume!(max != other_max);
            prop_assert_eq!(
                sanity_parse_strict(&[region(format!("{current}/{max}"), 0.79)]).map(|(c, m, _)| (c, m)),
                Err("low_confidence")
            );
            prop_assert_eq!(
                sanity_parse_strict(&[region(format!("0{current}/{max}"), 0.99)]).map(|(c, m, _)| (c, m)),
                Err("malformed_pair")
            );
            prop_assert_eq!(
                sanity_parse_strict(&[region(format!("{current}/{max}/{max}"), 0.99)]).map(|(c, m, _)| (c, m)),
                Err("malformed_pair")
            );
            prop_assert_eq!(
                sanity_parse_strict(&[region(format!("{current}/0{max}"), 0.99)]).map(|(c, m, _)| (c, m)),
                Err("malformed_pair")
            );
            prop_assert_eq!(
                sanity_parse_strict(&[region(format!("{current}/0"), 0.99)]).map(|(c, m, _)| (c, m)),
                Err("zero_max")
            );
            prop_assert_eq!(
                sanity_parse_strict(&[region(format!("{current}/{max}"), 0.99), region(format!("{current}/{other_max}"), 0.99)]).map(|(c, m, _)| (c, m)),
                Err("conflicting_pairs")
            );
            prop_assert_eq!(sanity_parse_strict(&[region("no pair", 0.99)]).map(|(c, m, _)| (c, m)), Err("no_pair"));
        }
    }
}

#[cfg(test)]
mod mail_reward_tests {
    use std::time::Duration;

    use super::{mail_classify_reward_lines, mail_reward_ocr_guard};

    fn lines(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn ordinary_mail_reward_is_allowed() {
        assert_eq!(
            mail_classify_reward_lines(&lines(&["龙门币", "2000"])),
            (true, "mail_reward_safe")
        );
        assert_eq!(
            mail_classify_reward_lines(&lines(&["作战记录", "100"])),
            (true, "mail_reward_safe")
        );
    }

    #[test]
    fn ordinary_activity_reward_is_not_rejected_for_being_activity() {
        assert_eq!(
            mail_classify_reward_lines(&lines(&["活动奖励", "信用点", "500"])),
            (true, "mail_reward_safe")
        );
    }

    #[test]
    fn redline_reward_mail_is_skipped() {
        for marker in ["源石", "合成玉", "加急许可", "加急"] {
            assert_eq!(
                mail_classify_reward_lines(&lines(&[marker, "100"])),
                (false, "mail_reward_redline"),
                "marker={marker}"
            );
        }
    }

    #[test]
    fn delete_ignore_and_unknown_mail_are_skipped() {
        assert_eq!(
            mail_classify_reward_lines(&lines(&["删除", "龙门币"])),
            (false, "mail_reward_unsafe_action")
        );
        assert_eq!(
            mail_classify_reward_lines(&lines(&["忽略", "龙门币"])),
            (false, "mail_reward_unsafe_action")
        );
        assert_eq!(
            mail_classify_reward_lines(&[]),
            (false, "mail_reward_unknown")
        );
        assert_eq!(
            mail_classify_reward_lines(&lines(&["活动奖励", "神秘礼物"])),
            (false, "mail_reward_ambiguous")
        );
        assert_eq!(
            mail_classify_reward_lines(&lines(&["龙门"])),
            (false, "mail_reward_unknown")
        );
        assert_eq!(
            mail_classify_reward_lines(&lines(&[""])),
            (false, "mail_reward_unknown")
        );
        assert_eq!(
            mail_classify_reward_lines(&lines(&["拒收", "龙门币"])),
            (false, "mail_reward_unsafe_action")
        );
        assert_eq!(
            mail_classify_reward_lines(&lines(&["自选奖励", "信用点"])),
            (false, "mail_reward_ambiguous")
        );
    }

    #[test]
    fn ocr_guard_denies_error_timeout_and_partial_evidence() {
        assert_eq!(
            mail_reward_ocr_guard(Err("ocr timeout".into()), Duration::from_millis(5)),
            Err("mail_reward_ocr_failed")
        );
        assert_eq!(
            mail_reward_ocr_guard(Ok(lines(&["龙门币"])), Duration::from_secs(9)),
            Err("mail_reward_ocr_timeout")
        );
        assert_eq!(
            mail_reward_ocr_guard(Ok(lines(&["龙门"])), Duration::from_millis(5)),
            Err("mail_reward_unknown")
        );
        assert_eq!(
            mail_reward_ocr_guard(Ok(lines(&[])), Duration::from_millis(5)),
            Err("mail_reward_unknown")
        );
        assert_eq!(
            mail_reward_ocr_guard(Ok(lines(&["源石", "龙门币"])), Duration::from_millis(5)),
            Err("mail_reward_redline")
        );
        assert_eq!(
            mail_reward_ocr_guard(
                Ok(lines(&["活动奖励", "信用点", "500"])),
                Duration::from_millis(5)
            ),
            Ok(())
        );
    }

    #[test]
    fn mail_ocr_normalizes_whitespace_blocks_gacha_and_sanity_and_enforces_whole_line_whitelist() {
        for sneaky in [
            vec!["源 石", "龙门币"],
            vec!["合\u{3000}成\u{200b}玉", "100"],
            vec!["源", "石"],
            vec!["寻 访 凭 证", "1"],
            vec!["十连寻访", "龙门币"],
            vec!["应急理智顶液", "1"],
            vec!["理智合剂", "龙门币"],
            vec!["理智小样", "2"],
        ] {
            assert_eq!(
                mail_classify_reward_lines(&lines(&sneaky)),
                (false, "mail_reward_redline"),
                "sneaky={sneaky:?}"
            );
        }

        assert_eq!(
            mail_classify_reward_lines(&lines(&["？ ？ ？", "龙门币"])),
            (false, "mail_reward_ambiguous")
        );

        // Whole-line whitelist: mixed mail with one safe item and one unrecognized item MUST fail closed.
        assert_eq!(
            mail_classify_reward_lines(&lines(&["龙门币", "限定干员信物"])),
            (false, "mail_reward_unknown")
        );
        assert_eq!(
            mail_classify_reward_lines(&lines(&["龙门币异铁"])),
            (false, "mail_reward_unknown")
        );
        assert_eq!(
            mail_classify_reward_lines(&lines(&["2000"])),
            (false, "mail_reward_unknown")
        );
        assert_eq!(
            mail_classify_reward_lines(&lines(&["活动奖励", "500"])),
            (false, "mail_reward_unknown")
        );

        assert_eq!(
            mail_classify_reward_lines(&lines(&[
                "活动奖励",
                "龙门币",
                "２０００",
                "高级作战记录",
                "×5",
            ])),
            (true, "mail_reward_safe")
        );
        assert_eq!(
            mail_classify_reward_lines(&lines(&["活动奖励 信用点 500"])),
            (true, "mail_reward_safe")
        );
        assert_eq!(
            mail_classify_reward_lines(&lines(&["活动奖励 信用点 500 异铁"])),
            (false, "mail_reward_unknown")
        );
    }

    #[test]
    fn sub_error_ignored_never_swallows_cancel_or_redline_outcomes() {
        use crate::process_runner::is_non_ignorable_sub_outcome;
        use crate::{RunOutcome, RunStatus};
        use maa_types::error::{MaaCode, MaaError};

        let cancelled = RunOutcome {
            status: RunStatus::Cancelled,
            last_node: Some("SubNode".to_string()),
            steps: 1,
            traces: 1,
            error: None,
            reason: Some("cancelled".to_string()),
        };
        assert!(is_non_ignorable_sub_outcome(&cancelled));

        for reason in [
            "blocked_node",
            "mail_reward_redline",
            "mail_reward_ocr_unavailable",
            "redline_blocked",
            "ERR_POLICY_DENY_HARD_REDLINE",
        ] {
            let blocked = RunOutcome {
                status: RunStatus::Failed,
                last_node: Some("SubNode".to_string()),
                steps: 1,
                traces: 1,
                error: Some(
                    MaaError::new(MaaCode::VisionError, "blocked")
                        .context(serde_json::json!({ "reason_code": reason }))
                        .data(),
                ),
                reason: Some(reason.to_string()),
            };
            assert!(
                is_non_ignorable_sub_outcome(&blocked),
                "reason `{reason}` must not be swallowed by sub_error_ignored"
            );
        }

        let recoverable = RunOutcome {
            status: RunStatus::Failed,
            last_node: Some("SubNode".to_string()),
            steps: 1,
            traces: 1,
            error: Some(
                MaaError::new(MaaCode::Timeout, "timeout")
                    .context(serde_json::json!({ "reason_code": "timeout_no_next_matched" }))
                    .data(),
            ),
            reason: Some("timeout_no_next_matched".to_string()),
        };
        assert!(!is_non_ignorable_sub_outcome(&recoverable));
    }
}

mod pr4_wave2_regression_tests {
    use super::*;
    use crate::slices::fight::{
        fight_input_capability, fight_validate_exec_node, fight_watch_popups_prepared_cached,
        FightMode, FightWatch,
    };
    use crate::slices::infrast::infrast_reward_panel_confirmed;
    use crate::slices::mall::{
        mall_card_rect_to_source, mall_overview_should_scan_candidates, mall_should_block_sold_out,
    };
    use maa_controller::{MockController, SurfaceRef};
    use maa_resource::{ClientVariant, ResourceSet};
    use maa_types::frame::Frame;
    use maa_types::geometry::Rect;
    use maa_types::trace::{Observation, ObserveResult, OcrObservation, OcrRegion};
    use maa_vision::TemplateLibrary;
    use std::sync::atomic::AtomicBool;

    fn solid_frame(w: u32, h: u32) -> Frame {
        let mut rgba = vec![40u8; (w * h * 4) as usize];
        for px in rgba.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        Frame::new(format!("f-{w}x{h}"), w, h, rgba)
    }

    fn letterboxed_frame(outer_w: u32, outer_h: u32, ox: u32, oy: u32, iw: u32, ih: u32) -> Frame {
        let mut rgba = vec![0u8; (outer_w * outer_h * 4) as usize];
        for px in rgba.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        for y in 0..ih {
            for x in 0..iw {
                let dst = (((oy + y) * outer_w + (ox + x)) * 4) as usize;
                rgba[dst] = 75;
                rgba[dst + 1] = 95;
                rgba[dst + 2] = 115;
            }
        }
        Frame::new(format!("lb-{outer_w}x{outer_h}"), outer_w, outer_h, rgba)
    }

    fn write_placeholder_png(root: &std::path::Path, file_name: &str) {
        let mut img = image::RgbImage::new(16, 16);
        for (x, y, px) in img.enumerate_pixels_mut() {
            *px = image::Rgb([
                ((x * 13 + y * 7) % 200 + 30) as u8,
                ((x * 5 + y * 17) % 200 + 30) as u8,
                ((x * 11 + y * 3) % 200 + 30) as u8,
            ]);
        }
        img.save(root.join("template").join(file_name)).unwrap();
    }

    fn write_minimal_resource_dir(root: &std::path::Path, tasks_json: &str) {
        std::fs::create_dir_all(root.join("tasks")).unwrap();
        std::fs::create_dir_all(root.join("template")).unwrap();
        std::fs::write(root.join("tasks/fixture.json"), tasks_json).unwrap();
        write_placeholder_png(root, "unused.png");
        let ocr = root.join("PaddleOCR");
        std::fs::create_dir_all(ocr.join("det")).unwrap();
        std::fs::create_dir_all(ocr.join("rec")).unwrap();
        std::fs::write(ocr.join("det/inference.onnx"), b"fixture-det").unwrap();
        std::fs::write(ocr.join("det/version.txt"), "fixture_det\n").unwrap();
        std::fs::write(ocr.join("rec/inference.onnx"), b"fixture-rec").unwrap();
        std::fs::write(ocr.join("rec/keys.txt"), "a\nb\n").unwrap();
        std::fs::write(ocr.join("rec/version.txt"), "fixture_rec\n").unwrap();
        std::fs::write(root.join("ocr_config.json"), "{}\n").unwrap();
    }

    #[test]
    fn fight_validate_exec_node_accepts_do_nothing_poll_nodes_and_denies_input_capability() {
        let dir = tempfile::tempdir().unwrap();
        write_minimal_resource_dir(
            dir.path(),
            r#"{
              "PRTS1": {
                "algorithm": "MatchTemplate",
                "template": "BattleOfficiallyBegin.png",
                "roi": [1165, 20, 75, 65],
                "action": "DoNothing"
              },
              "EndOfAction": {
                "algorithm": "MatchTemplate",
                "template": "EndOfAction.png",
                "roi": [0, 290, 70, 60],
                "action": "DoNothing"
              },
              "PrtsStillLoading": {
                "algorithm": "MatchTemplate",
                "template": "PageLoading-Black.png",
                "roi": [1155, 0, 125, 100],
                "action": "DoNothing"
              }
            }"#,
        );
        for name in [
            "BattleOfficiallyBegin.png",
            "EndOfAction.png",
            "PageLoading-Black.png",
        ] {
            write_placeholder_png(dir.path(), name);
        }
        let res = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();
        let resolver = TaskResolver::new(&res);

        for node in ["PRTS1", "EndOfAction", "PrtsStillLoading"] {
            let mut task = resolver.resolve(node).unwrap();
            assert!(
                fight_validate_exec_node(node, &task),
                "{node} with DoNothing must pass fight_validate_exec_node"
            );
            assert_eq!(
                fight_input_capability(FightMode::Start, node),
                None,
                "{node} is DoNothing and must not receive fight:start input capability"
            );
            task.action = "ClickSelf".to_string();
            assert!(
                !fight_validate_exec_node(node, &task),
                "{node} with ClickSelf must fail fight_validate_exec_node"
            );
        }
    }

    #[test]
    fn fight_watch_popups_fails_closed_when_ocr_missing_and_ocr_watch_node_present() {
        let dir = tempfile::tempdir().unwrap();
        write_minimal_resource_dir(
            dir.path(),
            r#"{
              "UseMedicine": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.99, "roi": [40, 40, 60, 60] },
              "UseStone": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.99, "roi": [40, 40, 60, 60] },
              "NoStone": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.99, "roi": [40, 40, 60, 60] },
              "MedicineConfirm": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.99, "roi": [40, 40, 60, 60] },
              "AbandonAction": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.99, "roi": [40, 40, 60, 60] },
              "PrtsErrorConfirm": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.99, "roi": [40, 40, 60, 60] },
              "OfflineConfirm": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.99, "roi": [40, 40, 60, 60] },
              "OfflineConfirmAfterBattle": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.99, "roi": [40, 40, 60, 60] },
              "AnnihilationConfirm": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.99, "roi": [40, 40, 60, 60] },
              "FightMissionFailed": { "algorithm": "OcrDetect", "text": ["任务失败"], "roi": [36, 226, 482, 269] }
            }"#,
        );
        let res = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();
        let resolver = TaskResolver::new(&res);
        let templates = TemplateLibrary::new();
        let ctrl = MockController::new(vec![]);
        let cancel = AtomicBool::new(false);
        let ctx = EngineContext {
            run_id: "run-ocr-watch-fail-closed",
            task_id: 1,
            task_type: "FightStart",
            resources: &res,
            surface: SurfaceRef::from_controller(&ctrl),
            ocr: None,
            templates: &templates,
            cancel: &cancel,
            max_steps: 10,
            max_wall_ms: 0,
            boundary: None,
        };
        let frame = solid_frame(1280, 720);
        let mut cache_opt = None;
        let watch =
            fight_watch_popups_prepared_cached(&ctx, &resolver, &frame, None, &mut cache_opt);
        assert!(
            matches!(watch, FightWatch::Fatal(ref node, _, _) if node == "FightMissionFailed"),
            "missing OCR with FightMissionFailed defined must fail closed as Fatal"
        );
    }

    #[test]
    fn infrast_reward_panel_confirmed_enforces_finite_ocr_confidence_threshold() {
        let make_obs = |matched: bool, score: Option<f64>, region_score: f64| Observation {
            algorithm: "OcrDetect".to_string(),
            roi: Some(Rect::new(0, 500, 500, 220)),
            params: serde_json::json!({}),
            result: ObserveResult {
                matched,
                score,
                threshold: None,
                rect: Some(Rect::new(50, 600, 120, 32)),
                ocr: Some(OcrObservation {
                    text: "可收获".to_string(),
                    confidence: score,
                    regions: vec![OcrRegion {
                        text: "可收获".to_string(),
                        score: region_score,
                        rect: Rect::new(50, 600, 120, 32),
                    }],
                }),
                alternatives: vec![],
                error: None,
            },
            elapsed_ms: 1.0,
        };

        assert!(!infrast_reward_panel_confirmed(&make_obs(
            true,
            Some(0.35),
            0.35
        )));
        assert!(!infrast_reward_panel_confirmed(&make_obs(
            true,
            Some(f64::NAN),
            0.90
        )));
        assert!(!infrast_reward_panel_confirmed(&make_obs(
            true,
            Some(0.85),
            0.45
        )));
        assert!(!infrast_reward_panel_confirmed(&make_obs(
            false,
            Some(0.95),
            0.95
        )));
        assert!(infrast_reward_panel_confirmed(&make_obs(
            true,
            Some(0.85),
            0.85
        )));
    }

    #[test]
    fn mall_card_rect_to_source_scales_across_resolutions_and_letterbox() {
        let card = [26, 174, 240, 210];

        assert_eq!(
            mall_card_rect_to_source(&solid_frame(1280, 720), card),
            Rect::new(26, 174, 240, 210)
        );
        assert_eq!(
            mall_card_rect_to_source(&solid_frame(1920, 1080), card),
            Rect::new(39, 261, 360, 315)
        );
        assert_eq!(
            mall_card_rect_to_source(&solid_frame(2560, 1440), card),
            Rect::new(52, 348, 480, 420)
        );
        // 2560x1080 ultrawide with 320px left/right black bars -> x shifts by +320 on 1.5x viewport.
        assert_eq!(
            mall_card_rect_to_source(&letterboxed_frame(2560, 1080, 320, 0, 1920, 1080), card),
            Rect::new(359, 261, 360, 315)
        );
    }

    #[test]
    fn mall_sold_out_allows_overview_scan_and_blocks_only_on_detail_overlay() {
        // Overview page with sold-out items present still scans per-slot candidates when credit is sufficient.
        assert!(mall_overview_should_scan_candidates(true, false));
        assert!(!mall_overview_should_scan_candidates(true, true));
        assert!(!mall_overview_should_scan_candidates(false, false));

        // Upfront SoldOut block applies only on detail_overlay, never on overview page.
        assert!(!mall_should_block_sold_out(false, true));
        assert!(!mall_should_block_sold_out(false, false));
        assert!(!mall_should_block_sold_out(true, false));
        assert!(mall_should_block_sold_out(true, true));
    }
}

#[cfg(test)]
mod w6_track_c_tests {
    use super::*;
    use maa_controller::{
        FightStartPhase, InputDispatchResult, InputDispatchStatus, InputSink, Supervisor,
        SupervisorReport, SurfaceRef, WriteAuthorization,
    };
    use maa_resource::{ClientVariant, ResourceSet};
    use maa_types::error::MaaError;
    use maa_types::frame::Frame;
    use maa_types::geometry::Rect;
    use maa_types::trace::{Observation, ObserveResult};
    use maa_vision::{OcrFullResult, OcrLine, TemplateLibrary};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Mutex;

    fn build_min_resources(tasks: serde_json::Value) -> (tempfile::TempDir, ResourceSet) {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("tasks")).expect("tasks");
        std::fs::create_dir_all(dir.path().join("image")).expect("image");
        std::fs::create_dir_all(dir.path().join("template")).expect("template");
        // Placeholder so ResourceSet validation sees the explicit template during load; tests
        // that exercise runtime missing-template fail-closed remove it after load.
        std::fs::write(
            dir.path().join("template/missing_popup.png"),
            b"placeholder",
        )
        .expect("placeholder template");
        std::fs::write(
            dir.path().join("tasks/tasks.json"),
            serde_json::to_string(&tasks).unwrap(),
        )
        .expect("write tasks");
        let ocr = dir.path().join("PaddleOCR");
        std::fs::create_dir_all(ocr.join("det")).expect("det");
        std::fs::create_dir_all(ocr.join("rec")).expect("rec");
        std::fs::write(ocr.join("det/inference.onnx"), b"det").expect("det");
        std::fs::write(ocr.join("det/version.txt"), "v1\n").expect("detv");
        std::fs::write(ocr.join("rec/inference.onnx"), b"rec").expect("rec");
        std::fs::write(ocr.join("rec/keys.txt"), "a\n").expect("keys");
        std::fs::write(ocr.join("rec/version.txt"), "v1\n").expect("recv");
        std::fs::write(dir.path().join("ocr_config.json"), "{}\n").expect("ocrcfg");
        let res = ResourceSet::load(dir.path(), ClientVariant::Cn, None).expect("load");
        (dir, res)
    }

    #[test]
    fn unmatched_reason_classifies_frame_too_small_separately_from_template_not_found() {
        let obs_small = Observation {
            algorithm: "MatchTemplate".to_string(),
            roi: None,
            params: Value::Null,
            result: ObserveResult {
                matched: false,
                score: Some(0.0),
                threshold: Some(0.8),
                rect: None,
                ocr: None,
                alternatives: vec![],
                error: Some("frame_too_small: 16x16 below 64x64 minimum".to_string()),
            },
            elapsed_ms: 0.0,
        };
        let (code, _) = unmatched_reason(&obs_small);
        assert_eq!(code, "frame_too_small");

        let obs_missing = Observation {
            algorithm: "MatchTemplate".to_string(),
            roi: None,
            params: Value::Null,
            result: ObserveResult {
                matched: false,
                score: None,
                threshold: Some(0.8),
                rect: None,
                ocr: None,
                alternatives: vec![],
                error: Some("missing template foo.png".to_string()),
            },
            elapsed_ms: 0.0,
        };
        let (code2, _) = unmatched_reason(&obs_missing);
        assert_eq!(code2, "template_not_found");
    }

    #[test]
    fn execute_action_resolved_swipe_forwards_input_authorization() {
        struct AuthSwipeSurface {
            auth_calls: Mutex<Vec<String>>,
        }
        impl maa_controller::FrameSource for AuthSwipeSurface {
            fn capture(&self) -> Result<Frame, MaaError> {
                Ok(Frame::new("f", 1280, 720, vec![128; 1280 * 720 * 4]))
            }
        }
        impl InputSink for AuthSwipeSurface {
            fn tap(&self, _x: f64, _y: f64) -> Result<(), MaaError> {
                Ok(())
            }
            fn swipe(&self, _: (f64, f64), _: (f64, f64), _: u64) -> Result<(), MaaError> {
                Ok(())
            }
            fn key(&self, _key: &str) -> Result<(), MaaError> {
                Ok(())
            }
            fn dispatch_swipe_authorized(
                &self,
                capability: &str,
                authorization: &WriteAuthorization,
                _from: (f64, f64),
                _to: (f64, f64),
                _duration_ms: u64,
            ) -> InputDispatchResult {
                self.auth_calls
                    .lock()
                    .unwrap()
                    .push(format!("{capability}:{authorization:?}"));
                InputDispatchResult {
                    status: InputDispatchStatus::Accepted,
                    detail: None,
                }
            }
        }
        impl Supervisor for AuthSwipeSurface {
            fn supervise(&self) -> SupervisorReport {
                let mut report = SupervisorReport::disconnected();
                report.connected = true;
                report
            }
        }

        let (_dir, res) = build_min_resources(serde_json::json!({
            "SwipeNode": {
                "algorithm": "JustReturn",
                "action": "Swipe",
                "specificRect": [100, 200, 10, 10],
                "rectMove": [400, 200, 10, 10],
                "specialParams": [250]
            }
        }));
        let task = resolve_task(&res, "SwipeNode").expect("resolve swipe");
        let surface = AuthSwipeSurface {
            auth_calls: Mutex::new(Vec::new()),
        };
        let templates = TemplateLibrary::new();
        let cancel = AtomicBool::new(false);
        let ctx = EngineContext {
            run_id: "auth-swipe",
            task_id: 1,
            task_type: "Test",
            resources: &res,
            surface: SurfaceRef::from_surface(&surface),
            ocr: None,
            templates: &templates,
            cancel: &cancel,
            max_steps: 10,
            max_wall_ms: 0,
            boundary: None,
        };
        let obs = Observation {
            algorithm: "JustReturn".to_string(),
            roi: None,
            params: Value::Null,
            result: ObserveResult {
                matched: true,
                score: Some(1.0),
                threshold: None,
                rect: None,
                ocr: None,
                alternatives: vec![],
                error: None,
            },
            elapsed_ms: 0.0,
        };
        let auth = WriteAuthorization::FightStart {
            phase: FightStartPhase::Start,
            sanity_current: Some(120),
        };
        let out = execute_action_resolved(
            &ctx,
            &task,
            &obs,
            (1280, 720),
            Some("fight:run"),
            Some(&auth),
        );
        assert!(out.record.ok);
        assert_eq!(
            *surface.auth_calls.lock().unwrap(),
            vec![format!("fight:run:{auth:?}")]
        );
    }

    #[test]
    fn mail_watch_tasks_fail_closed_on_missing_node_or_missing_template() {
        use maa_controller::Controller;

        struct StaticCtrl;
        impl Controller for StaticCtrl {
            fn is_connected(&self) -> bool {
                true
            }
            fn capture(&self) -> Result<Frame, MaaError> {
                Ok(Frame::new("f", 1280, 720, vec![128; 1280 * 720 * 4]))
            }
            fn click(&self, _: f64, _: f64) -> Result<(), MaaError> {
                Ok(())
            }
            fn swipe(&self, _: (f64, f64), _: (f64, f64), _: u64) -> Result<(), MaaError> {
                Ok(())
            }
        }

        // Case 1: Dangerous watch node (`OfflineConfirm`) is listed in next but undefined in tasks.json
        let (_dir1, res1) = build_min_resources(serde_json::json!({
            "MailBegin": {
                "algorithm": "JustReturn",
                "action": "DoNothing",
                "next": ["Mail", "OfflineConfirm"]
            },
            "Mail": {
                "algorithm": "JustReturn",
                "action": "DoNothing"
            }
        }));
        let templates = TemplateLibrary::new();
        let ctrl = StaticCtrl;
        let cancel = AtomicBool::new(false);
        let ctx1 = EngineContext {
            run_id: "mail-watch-missing",
            task_id: 1,
            task_type: "MailInspect",
            resources: &res1,
            surface: SurfaceRef::from_controller(&ctrl),
            ocr: None,
            templates: &templates,
            cancel: &cancel,
            max_steps: 10,
            max_wall_ms: 0,
            boundary: None,
        };
        let mut traces1 = Vec::new();
        let out1 = run_mail_inspect(&ctx1, &mut |t| traces1.push(t));
        assert_eq!(out1.status, RunStatus::Failed);
        assert_eq!(out1.reason.as_deref(), Some("blocked_node"));

        // Case 2: Dangerous watch node (`OfflineConfirm`) resolves but its template PNG is missing
        let (_dir2, res2) = build_min_resources(serde_json::json!({
            "MailBegin": {
                "algorithm": "JustReturn",
                "action": "DoNothing",
                "next": ["Mail", "OfflineConfirm"]
            },
            "Mail": {
                "algorithm": "JustReturn",
                "action": "DoNothing"
            },
            "OfflineConfirm": {
                "algorithm": "MatchTemplate",
                "template": "missing_popup.png",
                "action": "Stop"
            }
        }));
        std::fs::remove_file(_dir2.path().join("template/missing_popup.png"))
            .expect("remove template before run");
        let ctx2 = EngineContext {
            run_id: "mail-watch-unreadable",
            task_id: 2,
            task_type: "MailInspect",
            resources: &res2,
            surface: SurfaceRef::from_controller(&ctrl),
            ocr: None,
            templates: &templates,
            cancel: &cancel,
            max_steps: 10,
            max_wall_ms: 0,
            boundary: None,
        };
        let mut traces2 = Vec::new();
        let out2 = run_mail_inspect(&ctx2, &mut |t| traces2.push(t));
        assert_eq!(out2.status, RunStatus::Failed);
        assert_eq!(out2.reason.as_deref(), Some("blocked_node"));
    }

    #[test]
    fn mail_reward_ocr_guard_uses_viewport_reuses_cache_and_emits_error_outcome() {
        use crate::process_runner::{mail_reward_guard_cached_ocr, mail_reward_guard_roi};
        use maa_controller::Controller;
        use std::collections::HashMap;

        // 1) 1280x800 (16:10) frame with black letterbox bars top/bottom (y=0..40, y=760..800).
        let (w, h) = (1280u32, 800u32);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for y in 40..760 {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                rgba[idx] = 100;
                rgba[idx + 1] = 110;
                rgba[idx + 2] = 120;
                rgba[idx + 3] = 255;
            }
        }
        let lb_frame = Frame::new("lb", w, h, rgba);
        let guard_roi = mail_reward_guard_roi(None, &lb_frame);
        assert_eq!(guard_roi, Rect::new(0, 40, 1280, 720));

        // 2) Per-frame `ocr_cache` populates on miss and reuses on hit without re-invoking OCR.
        let mut cache = HashMap::new();
        let calls = AtomicUsize::new(0);
        let (first, _) = mail_reward_guard_cached_ocr(&mut cache, guard_roi, || {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(OcrFullResult {
                lines: vec![OcrLine {
                    text: "源石".to_string(),
                    score: 0.99,
                    rect: Rect::new(100, 100, 60, 24),
                }],
                elapsed_ms: 1,
            })
        });
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(matches!(first, CachedOcr::Ok(_)));
        let (second, elapsed2) = mail_reward_guard_cached_ocr(&mut cache, guard_roi, || {
            calls.fetch_add(1, Ordering::SeqCst);
            Err(MaaError::new(
                maa_types::error::MaaCode::OcrError,
                "should not be called on cache hit",
            ))
        });
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(elapsed2, std::time::Duration::ZERO);
        assert!(matches!(second, CachedOcr::Ok(_)));

        // 3) End-to-end `run_mail_claim` denial sets `Decision.outcome = "error"` and `reason_code`.
        struct StaticCtrl;
        impl Controller for StaticCtrl {
            fn is_connected(&self) -> bool {
                true
            }
            fn capture(&self) -> Result<Frame, MaaError> {
                Ok(Frame::new("f", 1280, 720, vec![128; 1280 * 720 * 4]))
            }
            fn click(&self, _: f64, _: f64) -> Result<(), MaaError> {
                Ok(())
            }
            fn swipe(&self, _: (f64, f64), _: (f64, f64), _: u64) -> Result<(), MaaError> {
                Ok(())
            }
        }
        let (_dir, res) = build_min_resources(serde_json::json!({
            "MailBegin": {
                "algorithm": "JustReturn",
                "action": "DoNothing",
                "next": ["ReceiveMail"]
            },
            "ReceiveMail": {
                "algorithm": "JustReturn",
                "action": "DoNothing"
            }
        }));
        let ctrl = StaticCtrl;
        let templates = TemplateLibrary::new();
        let cancel = AtomicBool::new(false);
        let ctx = EngineContext {
            run_id: "mail-ocr-denied-outcome",
            task_id: 3,
            task_type: "MailClaim",
            resources: &res,
            surface: SurfaceRef::from_controller(&ctrl),
            ocr: None,
            templates: &templates,
            cancel: &cancel,
            max_steps: 10,
            max_wall_ms: 0,
            boundary: None,
        };
        let mut traces = Vec::new();
        let out = run_mail_claim(&ctx, &mut |t| traces.push(t));
        assert_eq!(out.status, RunStatus::Failed);
        assert_eq!(out.reason.as_deref(), Some("mail_reward_ocr_unavailable"));
        let last = traces.last().expect("at least one trace");
        assert_eq!(last.decision.outcome, "error");
        assert_eq!(last.decision.reason_code, "mail_reward_ocr_unavailable");
    }
}

mod w7_p2_slice_tests {
    use super::*;
    use crate::slices::award::award_sort_tabs;
    use crate::slices::fight::sanity_parse_strict;
    use crate::slices::infrast::{
        infrast_build_exit_reward_obs, infrast_check_residual_notification,
        infrast_inspect_click_policy, infrast_remaining_reward_task, infrast_reward_drawer_open,
        infrast_reward_matched_marker, infrast_validate_exec_node, run_infrast_collect,
        run_infrast_inspect,
    };
    use crate::slices::mall::{mall_credit_tab_should_poll, mall_select_candidate_for_balance};
    use crate::slices::nav::{
        fight_detail_should_poll_transition, fight_observe_terminal_entry, RecruitNavPending,
        NAV_MAX_ATTEMPTS, NAV_TRANSITION_MAX_POLLS,
    };
    use crate::slices::recruit::{
        recruit_frame_size, recruit_nav_should_poll_after_budget, recruit_parse_tags,
    };
    use crate::slices::startup_mail::{
        filter_mail_frontier, mail_classify_reward_lines, MailFrontier, MailMode,
    };
    use maa_controller::{MockController, SurfaceRef};
    use maa_resource::{ClientVariant, ResourceSet};
    use maa_types::frame::Frame;
    use maa_types::geometry::Rect;
    use maa_types::trace::{Observation, ObserveResult, OcrRegion};
    use maa_vision::TemplateLibrary;
    use std::sync::atomic::AtomicBool;

    fn solid_frame(w: u32, h: u32) -> Frame {
        let mut rgba = vec![40u8; (w * h * 4) as usize];
        for px in rgba.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        Frame::new(format!("w7-{w}x{h}"), w, h, rgba)
    }

    fn letterboxed_frame(outer_w: u32, outer_h: u32, ox: u32, oy: u32, iw: u32, ih: u32) -> Frame {
        let mut rgba = vec![0u8; (outer_w * outer_h * 4) as usize];
        for px in rgba.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        for y in 0..ih {
            for x in 0..iw {
                let dst = (((oy + y) * outer_w + (ox + x)) * 4) as usize;
                rgba[dst] = 75;
                rgba[dst + 1] = 95;
                rgba[dst + 2] = 115;
            }
        }
        Frame::new(format!("w7-lb-{outer_w}x{outer_h}"), outer_w, outer_h, rgba)
    }

    fn write_png_at(path: &std::path::Path, w: u32, h: u32, seed: u32) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let mut img = image::RgbImage::new(w, h);
        for (x, y, px) in img.enumerate_pixels_mut() {
            *px = image::Rgb([
                ((x * 13 + y * 7 + seed) % 200 + 30) as u8,
                ((x * 5 + y * 17 + seed * 3) % 200 + 30) as u8,
                ((x * 11 + y * 3 + seed * 5) % 200 + 30) as u8,
            ]);
        }
        img.save(path).unwrap();
    }

    fn write_minimal_resource_dir(root: &std::path::Path, tasks_json: &str) {
        std::fs::create_dir_all(root.join("tasks")).unwrap();
        std::fs::create_dir_all(root.join("template")).unwrap();
        std::fs::write(root.join("tasks/fixture.json"), tasks_json).unwrap();
        write_png_at(&root.join("template/unused.png"), 16, 16, 1);
        let ocr = root.join("PaddleOCR");
        std::fs::create_dir_all(ocr.join("det")).unwrap();
        std::fs::create_dir_all(ocr.join("rec")).unwrap();
        std::fs::write(ocr.join("det/inference.onnx"), b"fixture-det").unwrap();
        std::fs::write(ocr.join("det/version.txt"), "fixture_det\n").unwrap();
        std::fs::write(ocr.join("rec/inference.onnx"), b"fixture-rec").unwrap();
        std::fs::write(ocr.join("rec/keys.txt"), "a\nb\n").unwrap();
        std::fs::write(ocr.join("rec/version.txt"), "fixture_rec\n").unwrap();
        std::fs::write(root.join("ocr_config.json"), "{}\n").unwrap();
    }

    fn make_infrast_fixture_dir(root: &std::path::Path) {
        let tasks_json = r#"{
          "InfrastEnteredFlag": { "algorithm": "MatchTemplate", "template": "InfrastOverview.png", "templThreshold": 0.99 },
          "InfrastControl": { "algorithm": "MatchTemplate", "template": "ControlCenter.png" },
          "InfrastControlMini": { "algorithm": "MatchTemplate", "template": "ControlCenterMini.png" },
          "InfrastDorm": { "algorithm": "MatchTemplate", "template": "Dorm.png" },
          "InfrastDormMini": { "algorithm": "MatchTemplate", "template": "DormMini.png" },
          "InfrastOffice": { "algorithm": "MatchTemplate", "template": "Office.png" },
          "InfrastOfficeMini": { "algorithm": "MatchTemplate", "template": "OfficeMini.png" },
          "InfrastReception": { "algorithm": "MatchTemplate", "template": "Reception.png" },
          "InfrastReceptionMini": { "algorithm": "MatchTemplate", "template": "ReceptionMini.png" },
          "InfrastTraining": { "algorithm": "MatchTemplate", "template": "Training.png" },
          "InfrastTrainingMini": { "algorithm": "MatchTemplate", "template": "TrainingMini.png" },
          "InfrastRecycle": { "algorithm": "MatchTemplate", "template": "Recycle.png" },
          "InfrastRecycleMini": { "algorithm": "MatchTemplate", "template": "RecycleMini.png" },
          "InfrastProcessing": { "algorithm": "MatchTemplate", "template": "InfrastProcessing.png" },
          "InfrastProcessingMini": { "algorithm": "MatchTemplate", "template": "InfrastProcessingMini.png" },
          "OfflineConfirm": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.99 },
          "PrtsErrorConfirm": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.99 },
          "UseStone": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.99 },
          "NoStone": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.99 },
          "MedicineConfirm": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.99 },
          "GachaConfirm": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.99 },
          "RecruitNowConfirm": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.99 },
          "RecruitRefreshConfirm": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.99 },
          "TerminalDefault": { "algorithm": "MatchTemplate", "template": "Default/Terminal.png", "action": "ClickSelf", "roi": [844, 58, 268, 272] },
          "InfrastDefault": { "algorithm": "MatchTemplate", "template": "Default/EnterInfrast.png", "action": "ClickSelf", "roi": [930, 540, 230, 180] },
          "InfrastNotification": { "algorithm": "MatchTemplate", "template": "InfrastNotification.png", "action": "ClickSelf" },
          "InfrastReward": { "algorithm": "OcrDetect", "text": ["可收获", "订单交付", "员信赖", "材料产出"], "action": "ClickSelf" },
          "InfrastRewardRecycleProduct": { "algorithm": "MatchTemplate", "template": "ItemObtainedIcon.png", "specificRect": [100, 100, 50, 50] },
          "InfrastExitReward": { "algorithm": "JustReturn", "action": "ClickRect", "specificRect": [250, 100, 50, 50] }
        }"#;
        write_minimal_resource_dir(root, tasks_json);
        for tpl in [
            "InfrastOverview.png",
            "ControlCenter.png",
            "ControlCenterMini.png",
            "Dorm.png",
            "DormMini.png",
            "Office.png",
            "OfficeMini.png",
            "Reception.png",
            "ReceptionMini.png",
            "Training.png",
            "TrainingMini.png",
            "Recycle.png",
            "RecycleMini.png",
            "InfrastProcessing.png",
            "InfrastProcessingMini.png",
            "InfrastNotification.png",
            "ItemObtainedIcon.png",
        ] {
            write_png_at(&root.join("template").join(tpl), 16, 16, 7);
        }
        // Placeholders so ResourceSet validation succeeds during load; the lobby-probe tests
        // remove them before execution to exercise the runtime missing-template fatal path.
        for tpl in ["Default/Terminal.png", "Default/EnterInfrast.png"] {
            write_png_at(&root.join("template").join(tpl), 16, 16, 7);
        }
    }

    fn remove_lobby_probe_templates(root: &std::path::Path) {
        for tpl in ["Default/Terminal.png", "Default/EnterInfrast.png"] {
            std::fs::remove_file(root.join("template").join(tpl)).unwrap();
        }
    }

    fn make_tpl_obs(matched: bool, score: Option<f64>, threshold: Option<f64>) -> Observation {
        Observation {
            algorithm: "MatchTemplate".to_string(),
            roi: None,
            params: serde_json::json!({}),
            result: ObserveResult {
                matched,
                score,
                threshold,
                rect: None,
                ocr: None,
                alternatives: vec![],
                error: None,
            },
            elapsed_ms: 1.0,
        }
    }

    // F-P2-052
    #[test]
    fn f_p2_052_award_sort_tabs_prefers_visible_over_higher_unmatched_or_nan() {
        let mut tabs = vec![
            (
                "WeeklyTask",
                "other",
                make_tpl_obs(false, Some(0.88), Some(0.90)),
            ),
            (
                "AwardFinished",
                "weekly",
                make_tpl_obs(true, Some(0.82), Some(0.75)),
            ),
        ];
        award_sort_tabs(&mut tabs);
        assert_eq!(tabs[0].0, "AwardFinished");

        let mut nan_tabs = vec![
            (
                "WeeklyTask",
                "other",
                make_tpl_obs(false, Some(f64::NAN), Some(0.80)),
            ),
            (
                "AwardFinished",
                "weekly",
                make_tpl_obs(true, Some(0.85), Some(0.80)),
            ),
        ];
        award_sort_tabs(&mut nan_tabs);
        assert_eq!(nan_tabs[0].0, "AwardFinished");

        let mut both_non_visible = vec![
            (
                "WeeklyTask",
                "other",
                make_tpl_obs(false, Some(f64::NAN), Some(0.80)),
            ),
            (
                "AwardFinished",
                "weekly",
                make_tpl_obs(false, Some(0.42), Some(0.80)),
            ),
        ];
        award_sort_tabs(&mut both_non_visible);
        assert_eq!(both_non_visible[0].0, "AwardFinished");
    }

    // F-P2-053
    #[test]
    fn f_p2_053_infrast_inspect_click_policy_reflects_navigation_attempts() {
        assert_eq!(
            infrast_inspect_click_policy(0),
            (true, "read_only_zero_clicks")
        );
        assert_eq!(
            infrast_inspect_click_policy(1),
            (false, "read_only_lobby_navigation_only")
        );
        assert_eq!(
            infrast_inspect_click_policy(3),
            (false, "read_only_lobby_navigation_only")
        );
    }

    // F-P2-054
    #[test]
    fn f_p2_054_infrast_inspect_and_collect_surface_lobby_probe_fatal() {
        let dir = tempfile::tempdir().unwrap();
        // Deliberately omit UiTheme/Default/Terminal.png so nav_probe_lobby returns LobbyProbe::Fatal.
        make_infrast_fixture_dir(dir.path());
        let res = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();
        remove_lobby_probe_templates(dir.path());
        let templates = TemplateLibrary::new();
        let cancel = AtomicBool::new(false);

        let ctrl_inspect = MockController::new(vec![solid_frame(1280, 720)]);
        let ctx_inspect = EngineContext {
            run_id: "w7-f-p2-054-inspect",
            task_id: 1,
            task_type: "InfrastInspect",
            resources: &res,
            surface: SurfaceRef::from_controller(&ctrl_inspect),
            ocr: None,
            templates: &templates,
            cancel: &cancel,
            max_steps: 10,
            max_wall_ms: 0,
            boundary: None,
        };
        let out_inspect = run_infrast_inspect(&ctx_inspect, &mut |_| {});
        assert_eq!(out_inspect.status, RunStatus::Failed);
        assert_eq!(out_inspect.reason.as_deref(), Some("lobby_probe_failed"));

        let ctrl_collect = MockController::new(vec![solid_frame(1280, 720)]);
        let ctx_collect = EngineContext {
            run_id: "w7-f-p2-054-collect",
            task_id: 2,
            task_type: "InfrastCollect",
            resources: &res,
            surface: SurfaceRef::from_controller(&ctrl_collect),
            ocr: None,
            templates: &templates,
            cancel: &cancel,
            max_steps: 10,
            max_wall_ms: 0,
            boundary: None,
        };
        let out_collect = run_infrast_collect(&ctx_collect, &mut |_| {});
        assert_eq!(out_collect.status, RunStatus::Failed);
        assert_eq!(out_collect.reason.as_deref(), Some("lobby_probe_failed"));
    }

    // F-P2-055
    #[test]
    fn f_p2_055_sanity_parse_strict_scales_vertical_tolerance_on_hidpi() {
        // 1440p/4K-like line height 48px -> vert_tol = max(8, 48/3) = 16px.
        // Overlap is 148 - 136 = 12px (> old hardcoded 8px, <= 16px).
        let hidpi_lines = vec![
            OcrRegion {
                text: "172".to_string(),
                score: 0.96,
                rect: Rect::new(100, 100, 90, 48),
            },
            OcrRegion {
                text: "理智/201".to_string(),
                score: 0.95,
                rect: Rect::new(90, 136, 180, 48),
            },
        ];
        let parsed =
            sanity_parse_strict(&hidpi_lines).expect("12px overlap at 48px line height must pass");
        assert_eq!((parsed.0, parsed.1), (172, 201));

        // Excessive overlap (20px > 16px) still fails closed.
        let too_low = vec![
            OcrRegion {
                text: "172".to_string(),
                score: 0.96,
                rect: Rect::new(100, 108, 90, 48),
            },
            OcrRegion {
                text: "理智/201".to_string(),
                score: 0.95,
                rect: Rect::new(90, 136, 180, 48),
            },
        ];
        assert_eq!(sanity_parse_strict(&too_low).err(), Some("missing_current"));
    }

    // F-P2-056
    #[test]
    fn f_p2_056_infrast_inspect_and_collect_honor_cancel_token() {
        let dir = tempfile::tempdir().unwrap();
        make_infrast_fixture_dir(dir.path());
        let res = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();
        remove_lobby_probe_templates(dir.path());
        let templates = TemplateLibrary::new();
        let cancel = AtomicBool::new(true);

        let ctrl1 = MockController::new(vec![solid_frame(1280, 720)]);
        let ctx1 = EngineContext {
            run_id: "w7-f-p2-056-inspect",
            task_id: 1,
            task_type: "InfrastInspect",
            resources: &res,
            surface: SurfaceRef::from_controller(&ctrl1),
            ocr: None,
            templates: &templates,
            cancel: &cancel,
            max_steps: 10,
            max_wall_ms: 0,
            boundary: None,
        };
        let out1 = run_infrast_inspect(&ctx1, &mut |_| {});
        assert_eq!(out1.status, RunStatus::Cancelled);
        assert_eq!(out1.reason.as_deref(), Some("cancelled"));

        let ctrl2 = MockController::new(vec![solid_frame(1280, 720)]);
        let ctx2 = EngineContext {
            run_id: "w7-f-p2-056-collect",
            task_id: 2,
            task_type: "InfrastCollect",
            resources: &res,
            surface: SurfaceRef::from_controller(&ctrl2),
            ocr: None,
            templates: &templates,
            cancel: &cancel,
            max_steps: 10,
            max_wall_ms: 0,
            boundary: None,
        };
        let out2 = run_infrast_collect(&ctx2, &mut |_| {});
        assert_eq!(out2.status, RunStatus::Cancelled);
        assert_eq!(out2.reason.as_deref(), Some("cancelled"));
    }

    // F-P2-057
    #[test]
    fn f_p2_057_infrast_validate_exec_node_rejects_empty_danger_templates() {
        let dir = tempfile::tempdir().unwrap();
        write_minimal_resource_dir(
            dir.path(),
            r#"{
              "OfflineConfirm": { "algorithm": "MatchTemplate", "template": "unused.png" },
              "UseStone": { "algorithm": "MatchTemplate" }
            }"#,
        );
        let res = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();
        let resolver = TaskResolver::new(&res);

        let valid = resolver.resolve("OfflineConfirm").unwrap();
        assert!(infrast_validate_exec_node("OfflineConfirm", &valid));

        let mut empty_tpl = resolver.resolve("UseStone").unwrap();
        empty_tpl.templates.clear();
        for danger in [
            "OfflineConfirm",
            "PrtsErrorConfirm",
            "UseStone",
            "NoStone",
            "MedicineConfirm",
            "GachaConfirm",
            "RecruitNowConfirm",
            "RecruitRefreshConfirm",
        ] {
            assert!(
                !infrast_validate_exec_node(danger, &empty_tpl),
                "{danger} with empty templates must be rejected"
            );
        }
        empty_tpl.templates = vec!["   ".to_string()];
        assert!(!infrast_validate_exec_node("UseStone", &empty_tpl));
        assert!(!infrast_validate_exec_node("UnknownNode", &valid));
    }

    // F-P2-058
    #[test]
    fn f_p2_058_mall_select_candidate_skips_unaffordable_earlier_slot() {
        let slots = vec![("家具零件", 45u64), ("赤金", 20u64)];
        assert_eq!(
            mall_select_candidate_for_balance(slots.clone(), 25),
            Some(("赤金", 20))
        );
        assert_eq!(
            mall_select_candidate_for_balance(slots, 10),
            Some(("家具零件", 45))
        );
        assert_eq!(
            mall_select_candidate_for_balance(vec![("超价", 999u64), ("零价", 0u64)], 100),
            None
        );
    }

    // F-P2-059
    #[test]
    fn f_p2_059_mall_credit_tab_polls_during_switch_delay() {
        assert!(mall_credit_tab_should_poll(false, false, 1, 0));
        assert!(mall_credit_tab_should_poll(
            false,
            false,
            1,
            NAV_TRANSITION_MAX_POLLS - 1
        ));
        assert!(!mall_credit_tab_should_poll(
            false,
            false,
            1,
            NAV_TRANSITION_MAX_POLLS
        ));
        assert!(!mall_credit_tab_should_poll(false, true, 1, 0));
        assert!(!mall_credit_tab_should_poll(true, false, 1, 0));
        assert!(!mall_credit_tab_should_poll(false, false, 0, 0));
    }

    // F-P2-060
    #[test]
    fn f_p2_060_infrast_residual_notification_propagates_resolve_error() {
        let dir = tempfile::tempdir().unwrap();
        // Deliberately omit InfrastNotification node so resolution fails.
        write_minimal_resource_dir(dir.path(), r#"{}"#);
        let res = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();
        let resolver = TaskResolver::new(&res);
        let templates = TemplateLibrary::new();
        let ctrl = MockController::new(vec![]);
        let cancel = AtomicBool::new(false);
        let ctx = EngineContext {
            run_id: "w7-f-p2-060",
            task_id: 1,
            task_type: "InfrastCollect",
            resources: &res,
            surface: SurfaceRef::from_controller(&ctrl),
            ocr: None,
            templates: &templates,
            cancel: &cancel,
            max_steps: 10,
            max_wall_ms: 0,
            boundary: None,
        };
        let frame = solid_frame(1280, 720);
        let mut traces = Vec::new();
        let mut on_trace = |t: NodeTrace| traces.push(t);
        let mut sink = TraceSink::new(&mut on_trace);
        let err = infrast_check_residual_notification(
            &ctx,
            &resolver,
            &mut sink,
            "InfrastCollect",
            &frame,
            "f-tail",
        )
        .expect_err("missing InfrastNotification must propagate Err instead of swallowing");
        assert_eq!(err.status, RunStatus::Failed);
        assert_eq!(err.reason.as_deref(), Some("resource_incomplete"));
    }

    // F-P2-061
    #[test]
    fn f_p2_061_infrast_exit_reward_obs_sets_viewport_object_and_clears_error() {
        let frame = letterboxed_frame(2560, 1080, 320, 0, 1920, 1080);
        let obs = infrast_build_exit_reward_obs(&frame);
        assert_eq!(obs.algorithm, "JustReturn");
        assert!(obs.result.matched);
        assert!(obs.result.error.is_none());
        assert_eq!(
            obs.params.get("viewport"),
            Some(&serde_json::json!([320, 0, 1920, 1080]))
        );
    }

    // F-P2-062
    #[test]
    fn f_p2_062_fight_detail_polls_transition_only_after_nav_click() {
        assert!(!fight_detail_should_poll_transition(false, 0));
        assert!(fight_detail_should_poll_transition(true, 0));
        assert!(fight_detail_should_poll_transition(
            true,
            NAV_TRANSITION_MAX_POLLS - 1
        ));
        assert!(!fight_detail_should_poll_transition(
            true,
            NAV_TRANSITION_MAX_POLLS
        ));
    }

    // F-P2-063
    #[test]
    fn f_p2_063_fight_observe_terminal_entry_preserves_primary_hit_when_secondary_missing() {
        let dir = tempfile::tempdir().unwrap();
        write_minimal_resource_dir(dir.path(), r#"{}"#);
        let tpl_path = dir.path().join("template/UiTheme/Default/Terminal.png");
        write_png_at(&tpl_path, 32, 32, 11);
        // Deliberately do NOT create Terminal-90.png so the secondary template is missing.
        let tpl_img = image::open(&tpl_path).unwrap().to_rgb8();

        // Stamp the exact 32x32 template inside Terminal ROI [844, 58, 268, 272] on 1280x720.
        let mut frame = solid_frame(1280, 720);
        for (tx, ty, px) in tpl_img.enumerate_pixels() {
            let fx = 900 + tx;
            let fy = 120 + ty;
            let dst = ((fy * 1280 + fx) * 4) as usize;
            frame.rgba[dst] = px[0];
            frame.rgba[dst + 1] = px[1];
            frame.rgba[dst + 2] = px[2];
            frame.rgba[dst + 3] = 255;
        }

        let res = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();
        let templates = TemplateLibrary::new();
        let ctrl = MockController::new(vec![]);
        let cancel = AtomicBool::new(false);
        let ctx = EngineContext {
            run_id: "w7-f-p2-063",
            task_id: 1,
            task_type: "FightStart",
            resources: &res,
            surface: SurfaceRef::from_controller(&ctrl),
            ocr: None,
            templates: &templates,
            cancel: &cancel,
            max_steps: 10,
            max_wall_ms: 0,
            boundary: None,
        };
        let (obs, fatal) = fight_observe_terminal_entry(&ctx, &frame);
        assert!(
            fatal.is_none(),
            "secondary missing must not fail primary hit"
        );
        assert!(
            obs.result.matched,
            "primary Terminal.png hit must be preserved"
        );
        assert!(obs.result.error.is_none());
        assert_eq!(
            obs.params.get("bestTemplate"),
            Some(&serde_json::json!("UiTheme/Default/Terminal.png"))
        );
    }

    // F-P2-064
    #[test]
    fn f_p2_064_sleep_interruptible_preserves_cancelled_vs_stopped_reason() {
        let dir = tempfile::tempdir().unwrap();
        write_minimal_resource_dir(dir.path(), r#"{}"#);
        let res = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();
        let templates = TemplateLibrary::new();
        let ctrl = MockController::new(vec![]);
        let cancel = AtomicBool::new(true);
        let ctx_cancel = EngineContext {
            run_id: "w7-f-p2-064-cancel",
            task_id: 1,
            task_type: "FightStart",
            resources: &res,
            surface: SurfaceRef::from_controller(&ctrl),
            ocr: None,
            templates: &templates,
            cancel: &cancel,
            max_steps: 10,
            max_wall_ms: 0,
            boundary: None,
        };
        assert_eq!(sleep_interruptible(&ctx_cancel, 50), Err("cancelled"));

        let cancel_false = AtomicBool::new(false);
        let stop_boundary = || BoundaryAction::Stop;
        let ctx_stop = EngineContext {
            run_id: "w7-f-p2-064-stop",
            task_id: 2,
            task_type: "FightStart",
            resources: &res,
            surface: SurfaceRef::from_controller(&ctrl),
            ocr: None,
            templates: &templates,
            cancel: &cancel_false,
            max_steps: 10,
            max_wall_ms: 0,
            boundary: Some(&stop_boundary),
        };
        assert_eq!(sleep_interruptible(&ctx_stop, 50), Err("stopped"));
    }

    // F-P2-065
    #[test]
    fn f_p2_065_recruit_frame_size_tracks_confirm_frame_dimensions() {
        let start_frame = solid_frame(1280, 720);
        let confirm_frame = solid_frame(1920, 1080);
        assert_eq!(recruit_frame_size(&start_frame), (1280, 720));
        assert_eq!(recruit_frame_size(&confirm_frame), (1920, 1080));
        assert_ne!(
            recruit_frame_size(&start_frame),
            recruit_frame_size(&confirm_frame)
        );
    }

    // F-P2-066
    #[test]
    fn f_p2_066_recruit_rare_review_tags_include_shift_and_specialist() {
        let shift_tags: Vec<String> = ["位移", "近卫干员", "先锋干员", "输出", "近战位"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let shift_res = recruit_parse_tags(&shift_tags).unwrap();
        assert!(shift_res.manual_review_required);
        assert_eq!(shift_res.rare, vec!["位移"]);
        assert!(shift_res.recommended.is_empty());

        let spec_tags: Vec<String> = ["特种干员", "近卫干员", "先锋干员", "输出", "近战位"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let spec_res = recruit_parse_tags(&spec_tags).unwrap();
        assert!(spec_res.manual_review_required);
        assert_eq!(spec_res.rare, vec!["特种干员"]);
        assert!(spec_res.recommended.is_empty());
    }

    // F-P2-067
    #[test]
    fn f_p2_067_recruit_nav_polls_transition_after_final_attempt() {
        assert!(recruit_nav_should_poll_after_budget(
            true,
            NAV_MAX_ATTEMPTS,
            RecruitNavPending::OverviewToTags,
            0
        ));
        assert!(recruit_nav_should_poll_after_budget(
            true,
            NAV_MAX_ATTEMPTS,
            RecruitNavPending::LobbyToOverview,
            NAV_TRANSITION_MAX_POLLS - 1
        ));
        assert!(!recruit_nav_should_poll_after_budget(
            true,
            NAV_MAX_ATTEMPTS,
            RecruitNavPending::OverviewToTags,
            NAV_TRANSITION_MAX_POLLS
        ));
        assert!(!recruit_nav_should_poll_after_budget(
            true,
            NAV_MAX_ATTEMPTS,
            RecruitNavPending::None,
            0
        ));
        assert!(!recruit_nav_should_poll_after_budget(
            false,
            NAV_MAX_ATTEMPTS,
            RecruitNavPending::OverviewToTags,
            0
        ));
    }

    // F-P2-068
    #[test]
    fn f_p2_068_filter_mail_frontier_watches_unknown_and_preserves_prefix_whitelist() {
        let names = vec![
            "Mail".to_string(),
            "OfflineConfirm".to_string(),
            "CloseTaskMail".to_string(),
            "UnexpectedCustomPopup".to_string(),
        ];
        match filter_mail_frontier(MailMode::Inspect, &names) {
            MailFrontier::Evaluate { allowed, watch } => {
                assert_eq!(allowed, vec!["Mail"]);
                assert_eq!(
                    watch,
                    vec!["OfflineConfirm", "CloseTaskMail", "UnexpectedCustomPopup"]
                );
            }
            _ => panic!("expected Evaluate frontier with unknown nodes watched"),
        }
        // Preserve 81a383b per-line whitelist & strict `活动奖励 信用点 500` prefix compatibility.
        assert_eq!(
            mail_classify_reward_lines(&["活动奖励 信用点 500".to_string()]),
            (true, "mail_reward_safe")
        );
        assert_eq!(
            mail_classify_reward_lines(&["活动奖励".to_string(), "未识别礼盒".to_string()]),
            (false, "mail_reward_unknown")
        );
    }

    #[test]
    fn infrast_collect_multi_category_helpers_advance_and_forbid_duplicates_and_unsafe_labels() {
        let dir = tempfile::tempdir().unwrap();
        make_infrast_fixture_dir(dir.path());
        let res = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();
        let resolver = TaskResolver::new(&res);
        let base_reward = resolver.resolve("InfrastReward").unwrap();

        let make_ocr_obs =
            |matched: bool, score: f64, matched_text: &str, lines: &[(&str, f64)]| Observation {
                algorithm: "OcrDetect".to_string(),
                roi: Some(Rect::new(0, 594, 793, 117)),
                params: serde_json::json!({ "matchedText": matched_text }),
                result: ObserveResult {
                    matched,
                    score: Some(score),
                    threshold: None,
                    rect: None,
                    ocr: Some(maa_types::trace::OcrObservation {
                        text: lines
                            .iter()
                            .map(|(t, _)| *t)
                            .collect::<Vec<_>>()
                            .join(" | "),
                        confidence: Some(score),
                        regions: lines
                            .iter()
                            .map(|(t, s)| OcrRegion {
                                text: (*t).to_string(),
                                score: *s,
                                rect: Rect::new(200, 650, 80, 30),
                            })
                            .collect(),
                    }),
                    alternatives: vec![],
                    error: None,
                },
                elapsed_ms: 1.0,
            };

        // win32-7.png: both manufacture (`可收获`) and trade (`订单交付`) present.
        let win7 = make_ocr_obs(
            true,
            0.99,
            "可收获",
            &[
                ("4点击全部收获", 0.99),
                ("2点击全部交付", 0.99),
                ("订单交付", 0.99),
                ("待办事项", 0.99),
                ("可收获", 0.99),
            ],
        );
        assert_eq!(infrast_reward_matched_marker(&win7), Some("可收获"));
        assert!(infrast_reward_drawer_open(&win7));

        // win32-8.png: after clicking `可收获`, only `订单交付` remains collectible.
        let next_task = infrast_remaining_reward_task(&base_reward, &["可收获"])
            .expect("remaining collectible markers must exist");
        assert_eq!(next_task.text, vec!["订单交付", "员信赖", "材料产出"]);
        let win8 = make_ocr_obs(
            true,
            0.99,
            "订单交付",
            &[
                ("2点击全部交付", 0.99),
                ("订单交付", 0.99),
                ("待办事项", 0.99),
            ],
        );
        assert_eq!(infrast_reward_matched_marker(&win8), Some("订单交付"));
        assert!(infrast_reward_drawer_open(&win8));

        // Exhausting all 4 whitelisted markers stops further reward passes.
        assert!(infrast_remaining_reward_task(
            &base_reward,
            &["可收获", "订单交付", "员信赖", "材料产出"]
        )
        .is_none());

        // Forbidden / non-collectible labels are never accepted as reward markers.
        for label in ["一键换班", "无人机", "干员疲劳", "待办事项"] {
            let unsafe_obs = make_ocr_obs(true, 0.99, label, &[(label, 0.99)]);
            assert_eq!(
                infrast_reward_matched_marker(&unsafe_obs),
                None,
                "label `{label}` must never be clicked"
            );
        }

        // Drawer open check honors `待办事项` at finite confidence >= 0.6 only.
        let drawer_only = make_ocr_obs(false, 0.95, "", &[("待办事项", 0.95)]);
        assert!(infrast_reward_drawer_open(&drawer_only));
        let drawer_low_conf = make_ocr_obs(false, 0.95, "", &[("待办事项", 0.45)]);
        assert!(!infrast_reward_drawer_open(&drawer_low_conf));
        let unrelated = make_ocr_obs(false, 0.95, "", &[("开始行动", 0.95)]);
        assert!(!infrast_reward_drawer_open(&unrelated));
    }

    #[test]
    fn infrast_collect_rechecks_bell_after_toast_settle_and_never_retries_stuck_marker() {
        let vendor = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../vendor/MaaAssistantArknights/resource");
        if !vendor.is_dir() {
            eprintln!("skip: vendored resource snapshot not present");
            return;
        }
        let reward_roi = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../testdata/infrast_reward_text_roi.png");
        let res = ResourceSet::load(&vendor, ClientVariant::Cn, None).expect("load vendor");
        let ocr_assets = res.ocr.as_ref().expect("vendor OCR assets");
        let ocr = maa_vision::OcrEngine::load(
            &ocr_assets.det_model,
            &ocr_assets.rec_model,
            &ocr_assets.rec_keys,
            1,
        )
        .expect("load OCR engine");
        let templates = TemplateLibrary::new();

        let paste_in_roi = |rgba: &mut [u8], path: &std::path::Path, roi: [u32; 4]| {
            let img = image::open(path).unwrap().to_rgb8();
            let (iw, ih) = img.dimensions();
            let x = roi[0] + (roi[2] - iw) / 2;
            let y = roi[1] + (roi[3] - ih) / 2;
            for py in 0..ih {
                for px in 0..iw {
                    let src = ((py * iw + px) * 3) as usize;
                    let dst = (((y + py) * 1280 + (x + px)) * 4) as usize;
                    rgba[dst..dst + 3].copy_from_slice(&img.as_raw()[src..src + 3]);
                    rgba[dst + 3] = 255;
                }
            }
        };
        let paste_at = |rgba: &mut [u8], path: &std::path::Path, x: u32, y: u32| {
            let img = image::open(path).unwrap().to_rgb8();
            let (iw, ih) = img.dimensions();
            for py in 0..ih {
                for px in 0..iw {
                    let src = ((py * iw + px) * 3) as usize;
                    let dst = (((y + py) * 1280 + (x + px)) * 4) as usize;
                    rgba[dst..dst + 3].copy_from_slice(&img.as_raw()[src..src + 3]);
                    rgba[dst + 3] = 255;
                }
            }
        };
        let make_overview = |id: &str, with_bell: bool| {
            let mut rgba = solid_frame(1280, 720).rgba;
            paste_in_roi(
                &mut rgba,
                &vendor.join("template/InfrastPic/InfrastOverview.png"),
                [0, 100, 300, 150],
            );
            if with_bell {
                paste_in_roi(
                    &mut rgba,
                    &vendor.join("template/InfrastPic/Notification/InfrastNotification.png"),
                    [1100, 0, 180, 300],
                );
            }
            Frame::new(id, 1280, 720, rgba)
        };
        let make_reward = |id: &str| {
            let mut rgba = solid_frame(1280, 720).rgba;
            paste_at(&mut rgba, &reward_roi, 0, 600);
            Frame::new(id, 1280, 720, rgba)
        };

        // Case A: top-right toast occludes bell immediately after collect; settle recheck catches it.
        let ctrl_a = MockController::new(vec![
            make_overview("a0", true),
            make_reward("a1"),
            make_overview("a2_toast_occluded", false),
            make_overview("a3_toast_faded_bell_visible", true),
        ]);
        let cancel_a = AtomicBool::new(false);
        let ctx_a = EngineContext {
            run_id: "infrast-toast-settle",
            task_id: 1,
            task_type: "InfrastCollect",
            resources: &res,
            surface: SurfaceRef::from_controller(&ctrl_a),
            ocr: Some(&ocr),
            templates: &templates,
            cancel: &cancel_a,
            max_steps: 20,
            max_wall_ms: 0,
            boundary: None,
        };
        let mut traces_a = Vec::new();
        let out_a = run_infrast_collect(&ctx_a, &mut |t| traces_a.push(t));
        assert_eq!(out_a.status, RunStatus::Failed, "{:?}", out_a.reason);
        assert_eq!(out_a.reason.as_deref(), Some("infrast_collect_unverified"));
        assert_eq!(
            ctrl_a.clicks().len(),
            2,
            "notification + single reward click only"
        );
        let last_a = traces_a.last().unwrap();
        assert_eq!(last_a.observation.params["toastSettleVerified"], true);
        assert_eq!(last_a.observation.params["notificationVisible"], true);

        // Case B: stuck `可收获` marker is never double-clicked; exits cleanly and fails closed.
        let ctrl_b = MockController::new(vec![
            make_overview("b0", true),
            make_reward("b1"),
            make_reward("b2_stuck_same_marker"),
            make_overview("b3_exit_with_bell", true),
        ]);
        let cancel_b = AtomicBool::new(false);
        let ctx_b = EngineContext {
            run_id: "infrast-stuck-marker",
            task_id: 2,
            task_type: "InfrastCollect",
            resources: &res,
            surface: SurfaceRef::from_controller(&ctrl_b),
            ocr: Some(&ocr),
            templates: &templates,
            cancel: &cancel_b,
            max_steps: 20,
            max_wall_ms: 0,
            boundary: None,
        };
        let mut traces_b = Vec::new();
        let out_b = run_infrast_collect(&ctx_b, &mut |t| traces_b.push(t));
        assert_eq!(out_b.status, RunStatus::Failed, "{:?}", out_b.reason);
        assert_eq!(out_b.reason.as_deref(), Some("infrast_collect_unverified"));
        assert_eq!(
            ctrl_b.clicks().len(),
            3,
            "notification + reward once + exit reward"
        );
        let reward_dispatches: usize = traces_b
            .iter()
            .filter(|t| t.node == "InfrastReward" && t.action.is_some())
            .count();
        assert_eq!(reward_dispatches, 1, "stuck marker must never be retried");
        assert_eq!(
            traces_b.last().unwrap().observation.params["collectedMarkers"],
            serde_json::json!(["可收获"])
        );
    }

    #[test]
    fn startup_allows_bounded_return_button_and_blocks_start_button1() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("tasks")).unwrap();
        std::fs::create_dir_all(dir.path().join("template")).unwrap();
        let ret_rgb = vec![240u8; 24 * 16 * 3];
        let home_rgb = vec![90u8; 24 * 16 * 3];
        let mut start_rgb = vec![0u8; 24 * 16 * 3];
        for i in 0..(24 * 16) {
            start_rgb[i * 3] = (i % 250) as u8;
            start_rgb[i * 3 + 1] = ((i * 3) % 250) as u8;
            start_rgb[i * 3 + 2] = 200;
        }
        // Make distinct patterns so template matching cannot cross-match.
        let mut ret_pat = ret_rgb;
        for y in 0..16 {
            for x in 0..24 {
                let idx = (y * 24 + x) * 3;
                ret_pat[idx] = if x < 12 { 250 } else { 20 };
                ret_pat[idx + 1] = if y < 8 { 240 } else { 40 };
                ret_pat[idx + 2] = ((x + y) * 8) as u8;
            }
        }
        let mut home_pat = home_rgb;
        for y in 0..16 {
            for x in 0..24 {
                let idx = (y * 24 + x) * 3;
                home_pat[idx] = if (x / 4 + y / 4) % 2 == 0 { 220 } else { 30 };
                home_pat[idx + 1] = 180;
                home_pat[idx + 2] = if x % 2 == 0 { 200 } else { 60 };
            }
        }
        image::RgbImage::from_raw(24, 16, ret_pat.clone())
            .unwrap()
            .save(dir.path().join("template/ret.png"))
            .unwrap();
        image::RgbImage::from_raw(24, 16, home_pat.clone())
            .unwrap()
            .save(dir.path().join("template/home.png"))
            .unwrap();
        image::RgbImage::from_raw(24, 16, start_rgb.clone())
            .unwrap()
            .save(dir.path().join("template/start1.png"))
            .unwrap();
        let tasks_json = r#"{
          "StartAtHome": { "algorithm": "MatchTemplate", "template": "home.png", "templThreshold": 0.9, "roi": [20, 20, 40, 30], "action": "Stop", "next": [] },
          "StartWithSanity": { "algorithm": "MatchTemplate", "template": "start1.png", "templThreshold": 0.95, "roi": [400, 400, 40, 30], "action": "DoNothing", "next": [] },
          "SwitchTheme@ToggleSettingsMenu": { "algorithm": "MatchTemplate", "template": "home.png", "templThreshold": 0.9, "roi": [20, 20, 40, 30], "action": "Stop", "next": [] },
          "StartUpBegin": { "algorithm": "JustReturn", "next": ["StartButton1", "ReturnButton"] },
          "StartButton1": { "algorithm": "MatchTemplate", "template": "start1.png", "templThreshold": 0.9, "roi": [100, 100, 40, 30], "action": "ClickSelf", "next": [] },
          "ReturnButton": { "algorithm": "MatchTemplate", "template": "ret.png", "templThreshold": 0.9, "roi": [200, 200, 40, 30], "action": "ClickSelf", "next": ["StartAtHome"] }
        }"#;
        std::fs::write(dir.path().join("tasks/tasks.json"), tasks_json).unwrap();
        let ocr = dir.path().join("PaddleOCR");
        std::fs::create_dir_all(ocr.join("det")).unwrap();
        std::fs::create_dir_all(ocr.join("rec")).unwrap();
        std::fs::write(ocr.join("det/inference.onnx"), b"d").unwrap();
        std::fs::write(ocr.join("det/version.txt"), "v1\n").unwrap();
        std::fs::write(ocr.join("rec/inference.onnx"), b"r").unwrap();
        std::fs::write(ocr.join("rec/keys.txt"), "a\n").unwrap();
        std::fs::write(ocr.join("rec/version.txt"), "v1\n").unwrap();
        std::fs::write(dir.path().join("ocr_config.json"), "{}\n").unwrap();

        let res = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();
        let templates = TemplateLibrary::new();
        let paint = |id: &str, x: usize, y: usize, pat: &[u8]| {
            let mut f = solid_frame(1280, 720);
            for py in 0..16 {
                for px in 0..24 {
                    let s = (py * 24 + px) * 3;
                    let d = ((y + py) * 1280 + (x + px)) * 4;
                    f.rgba[d..d + 3].copy_from_slice(&pat[s..s + 3]);
                    f.rgba[d + 3] = 255;
                }
            }
            f.id = id.to_string();
            f
        };

        // ReturnButton on subpage clicks once and lands on StartAtHome (Stop).
        // Round 1 evaluates the 4 StartUp entries (`StartUpBegin` JustReturn); Round 2 sees `sub`
        // and clicks `ReturnButton`; Round 3 sees `home` and completes via `StartAtHome`.
        let ctrl_ret = MockController::new(vec![
            paint("sub-1", 205, 205, &ret_pat),
            paint("sub-2", 205, 205, &ret_pat),
            paint("home", 25, 25, &home_pat),
        ]);
        let cancel_ret = AtomicBool::new(false);
        let ctx_ret = EngineContext {
            run_id: "startup-ret-ok",
            task_id: 1,
            task_type: "StartUp",
            resources: &res,
            surface: SurfaceRef::from_controller(&ctrl_ret),
            ocr: None,
            templates: &templates,
            cancel: &cancel_ret,
            max_steps: 20,
            max_wall_ms: 0,
            boundary: None,
        };
        let mut traces_ret = Vec::new();
        let out_ret = run_startup(&ctx_ret, &mut |t| traces_ret.push(t));
        assert_eq!(out_ret.status, RunStatus::Completed, "{:?}", out_ret.reason);
        assert_eq!(ctrl_ret.clicks().len(), 1, "ReturnButton clicked once");
        assert!(traces_ret
            .iter()
            .any(|t| t.node == "ReturnButton" && t.action.is_some()));

        // StartButton1 remains structurally blocked at limit 0 (zero clicks).
        let ctrl_start = MockController::new(vec![
            paint("battle-1", 105, 105, &start_rgb),
            paint("battle-2", 105, 105, &start_rgb),
        ]);
        let cancel_start = AtomicBool::new(false);
        let ctx_start = EngineContext {
            run_id: "startup-block-start1",
            task_id: 2,
            task_type: "StartUp",
            resources: &res,
            surface: SurfaceRef::from_controller(&ctrl_start),
            ocr: None,
            templates: &templates,
            cancel: &cancel_start,
            max_steps: 10,
            max_wall_ms: 0,
            boundary: None,
        };
        let mut traces_start = Vec::new();
        let out_start = run_startup(&ctx_start, &mut |t| traces_start.push(t));
        assert_eq!(
            ctrl_start.clicks().len(),
            0,
            "StartButton1 must never be clicked by StartUp"
        );
        assert!(
            traces_start
                .iter()
                .any(|t| t.node == "StartButton1" && t.decision.reason_code == "max_times_exceeded"),
            "expected StartButton1 max_times_exceeded, got {:?}",
            out_start.reason
        );
    }

    #[test]
    fn recruit_lobby_anchor_uses_mask_for_badge_and_ocr_fallback() {
        let vendor = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../vendor/MaaAssistantArknights/resource");
        if !vendor.is_dir() {
            eprintln!("skip: vendored resource snapshot not present");
            return;
        }
        let res = ResourceSet::load(&vendor, ClientVariant::Cn, None).expect("load vendor");
        let templates = TemplateLibrary::new();
        let resolver = TaskResolver::new(&res);
        let recruit_tpl = image::open(vendor.join("template/UiTheme/Default/Recruit.png"))
            .unwrap()
            .to_rgb8();
        let (tw, th) = recruit_tpl.dimensions();

        // Paint Recruit.png inside [925, 425, 200, 150] and cover its black corner cutout with orange badge.
        let mut frame = solid_frame(1280, 720);
        let ox = 950usize;
        let oy = 470usize;
        for py in 0..th as usize {
            for px in 0..tw as usize {
                let p = recruit_tpl.get_pixel(px as u32, py as u32);
                let dst = ((oy + py) * 1280 + (ox + px)) * 4;
                if p[0] == 0 && p[1] == 0 && p[2] == 0 {
                    // Bright orange notification badge over masked corner.
                    frame.rgba[dst] = 245;
                    frame.rgba[dst + 1] = 105;
                    frame.rgba[dst + 2] = 25;
                } else {
                    frame.rgba[dst] = p[0];
                    frame.rgba[dst + 1] = p[1];
                    frame.rgba[dst + 2] = p[2];
                }
                frame.rgba[dst + 3] = 255;
            }
        }
        let ctrl = MockController::new(vec![]);
        let cancel = AtomicBool::new(false);
        let ctx = EngineContext {
            run_id: "recruit-mask-test",
            task_id: 1,
            task_type: "RecruitInspect",
            resources: &res,
            surface: SurfaceRef::from_controller(&ctrl),
            ocr: None,
            templates: &templates,
            cancel: &cancel,
            max_steps: 5,
            max_wall_ms: 0,
            boundary: None,
        };
        let (obs, fatal) =
            crate::slices::nav::nav_observe_node(&ctx, &resolver, "RecruitDefault", &frame);
        assert!(fatal.is_none(), "{fatal:?}");
        assert!(
            obs.result.matched,
            "masked RecruitDefault should match despite orange badge corner: score={:?}",
            obs.result.score
        );
        assert!(obs.result.score.unwrap_or(0.0) >= 0.90);

        // Blank frame fails closed (no match even with OCR enabled).
        let ocr_assets = res.ocr.as_ref().expect("vendor OCR assets");
        let ocr = maa_vision::OcrEngine::load(
            &ocr_assets.det_model,
            &ocr_assets.rec_model,
            &ocr_assets.rec_keys,
            1,
        )
        .expect("load OCR");
        let ctx_ocr = EngineContext {
            ocr: Some(&ocr),
            ..ctx
        };
        let blank = solid_frame(1280, 720);
        let (blank_obs, blank_fatal) =
            crate::slices::nav::nav_observe_node(&ctx_ocr, &resolver, "RecruitDefault", &blank);
        assert!(blank_fatal.is_none());
        assert!(!blank_obs.result.matched, "blank frame must fail closed");
    }
}
