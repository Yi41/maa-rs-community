use crate::process_runner::ProcessRunner;
use crate::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MailMode {
    Inspect,
    Claim,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MailNameClass {
    Allowed,
    Stop,
    BlockedDangerous,
    BlockedUnknown,
}

pub(crate) enum MailFrontier {
    Evaluate {
        allowed: Vec<String>,
        watch: Vec<String>,
    },
    CompleteEmpty,
    Blocked(Vec<String>),
}

pub(crate) const MAIL_STEP_LIMIT: usize = 64;
const MAIL_REDLINE_REWARD_MARKERS: &[&str] = &[
    "源石",
    "合成玉",
    "加急许可",
    "加急",
    "寻访凭证",
    "十连寻访",
    "寻访",
    "抽卡",
    "理智液",
    "理智顶液",
    "理智合剂",
    "应急理智",
    "理智小样",
    "浓缩理智",
    "理智",
];
const MAIL_UNSAFE_ACTION_MARKERS: &[&str] = &[
    "删除", "忽略", "拒收", "丢弃", "放弃", "销毁", "清空", "出售", "分解",
];
const MAIL_AMBIGUOUS_REWARD_MARKERS: &[&str] = &[
    "神秘", "随机", "概率", "盲盒", "任选", "自选", "未知", "???", "\u{fffd}",
];
pub(crate) const MAIL_REWARD_OCR_TIMEOUT_MS: u64 = 8_000;
const MAIL_SAFE_REWARD_MARKERS: &[&str] = &[
    "龙门币",
    "信用点",
    "信用",
    "基础作战记录",
    "初级作战记录",
    "中级作战记录",
    "高级作战记录",
    "作战记录",
    "招聘许可",
    "招募许可",
    "家具零件",
    "赤金",
    "技巧概要·卷1",
    "技巧概要·卷2",
    "技巧概要·卷3",
    "技巧概要",
];
const MAIL_SAFE_CONTEXT_LABELS: &[&str] = &["活动奖励", "系统邮件", "邮件附件", "附件", "奖励"];

fn normalize_mail_line(raw: &str) -> String {
    maa_vision::normalize_ocr_text(raw)
        .chars()
        .filter(|&c| !matches!(c, '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{feff}'))
        .collect()
}

fn is_mail_quantity_line(norm: &str) -> bool {
    let stripped = norm
        .trim_start_matches(['x', 'X', '×', '*', '+'])
        .trim_end_matches(['个', '份', '张', '点']);
    !stripped.is_empty()
        && stripped.chars().any(|c| c.is_ascii_digit())
        && stripped.chars().all(|c| c.is_ascii_digit() || c == ',')
}

fn is_mail_safe_reward_line(norm: &str) -> bool {
    let trimmed = norm.trim_end_matches(|c: char| {
        c.is_ascii_digit() || matches!(c, 'x' | 'X' | '×' | '*' | '+' | ',' | '个' | '份' | '张')
    });
    if MAIL_SAFE_REWARD_MARKERS.contains(&norm) || MAIL_SAFE_REWARD_MARKERS.contains(&trimmed) {
        return true;
    }
    MAIL_SAFE_CONTEXT_LABELS.iter().any(|label| {
        trimmed
            .strip_prefix(label)
            .is_some_and(|rest| MAIL_SAFE_REWARD_MARKERS.contains(&rest))
    })
}

/// Classify visible mail reward text conservatively. Activity mails are not rejected merely
/// because they are activity mails: only redline rewards, unsafe actions, or unknown/absent
/// reward evidence cause a skip. Every non-empty OCR line must be accounted for by the safe
/// whitelist (or a pure quantity / benign header alongside at least one safe reward).
/// Returns `(allow, reason_code)`.
pub(crate) fn mail_classify_reward_lines(lines: &[String]) -> (bool, &'static str) {
    let normalized: Vec<String> = lines
        .iter()
        .map(|l| normalize_mail_line(l))
        .filter(|l| !l.is_empty())
        .collect();
    if normalized.is_empty() {
        return (false, "mail_reward_unknown");
    }
    let joined_compact: String = normalized.concat();
    let any_matches = |markers: &[&str]| {
        markers
            .iter()
            .any(|m| normalized.iter().any(|line| line.contains(m)) || joined_compact.contains(m))
    };
    if any_matches(MAIL_UNSAFE_ACTION_MARKERS) {
        return (false, "mail_reward_unsafe_action");
    }
    if any_matches(MAIL_REDLINE_REWARD_MARKERS) {
        return (false, "mail_reward_redline");
    }
    if any_matches(MAIL_AMBIGUOUS_REWARD_MARKERS) {
        return (false, "mail_reward_ambiguous");
    }
    let mut saw_safe_reward = false;
    for line in &normalized {
        if is_mail_safe_reward_line(line) {
            saw_safe_reward = true;
        } else if is_mail_quantity_line(line) || MAIL_SAFE_CONTEXT_LABELS.contains(&line.as_str()) {
            continue;
        } else {
            return (false, "mail_reward_unknown");
        }
    }
    if saw_safe_reward {
        return (true, "mail_reward_safe");
    }
    // No recognized safe reward marker (including activity-only or quantity-only mails): skip.
    (false, "mail_reward_unknown")
}

/// Evaluate the mandatory pre-claim reward OCR evidence. Any missing, failed, slow, empty,
/// partial, ambiguous, redline, or unsafe result denies the claim (fail-closed).
pub(crate) fn mail_reward_ocr_guard(
    result: Result<Vec<String>, String>,
    elapsed: Duration,
) -> Result<(), &'static str> {
    let lines = result.map_err(|_| "mail_reward_ocr_failed")?;
    if elapsed > Duration::from_millis(MAIL_REWARD_OCR_TIMEOUT_MS) {
        return Err("mail_reward_ocr_timeout");
    }
    let (allowed, reason_code) = mail_classify_reward_lines(&lines);
    if allowed {
        Ok(())
    } else {
        Err(reason_code)
    }
}

fn mail_segments(name: &str) -> Vec<&str> {
    name.split('@')
        .map(|seg| seg.split('#').next().unwrap_or(seg))
        .collect()
}

fn mail_dangerous_segment(seg: &str) -> bool {
    seg == "TodaysSupplies"
        || seg.starts_with("TodaysSupplies")
        || seg.starts_with("StartToWakeUp")
        || seg.starts_with("StartLoginBServer")
        || seg.starts_with("GameStart")
        || seg.starts_with("OfflineConfirm")
        || seg.starts_with("SwitchTheme")
        || seg.starts_with("CloseAnno")
        || seg.starts_with("WeeklyTask")
        || seg.starts_with("AwardFinished")
        || seg.starts_with("DailyTask")
        || seg.starts_with("ReceiveAward")
        || seg.starts_with("NotDownloadVoice")
        || seg == "Home"
}

fn mail_allowed_base(mode: MailMode, base: &str) -> bool {
    match base {
        "MailBegin"
        | "MailReturnToHome"
        | "Mail"
        | "MailWithoutAward"
        | "ReceivedAllMail"
        | "LoadingText"
        | "LoadingTextPostDelay"
        | "LoadingIcon"
        | "ReturnButton"
        | "ReturnConfirm"
        | "QuickSwitch@ToHome"
        | "QuickSwitch@ToHome@Entry"
        | "QuickSwitch@ToHome@Open"
        | "QuickSwitch@Confirm"
        | "ReceiveMail" => true,
        "CloseTaskMail" | "CloseTaskMailDouble" => mode == MailMode::Claim,
        _ => false,
    }
}

pub(crate) fn mail_classify_name(mode: MailMode, name: &str) -> MailNameClass {
    let segs = mail_segments(name);
    if segs.last().is_some_and(|s| *s == "Stop") {
        return MailNameClass::Stop;
    }
    if segs.iter().any(|s| mail_dangerous_segment(s)) {
        return MailNameClass::BlockedDangerous;
    }
    for i in 0..segs.len() {
        let suffix = segs[i..].join("@");
        if mail_allowed_base(mode, &suffix) {
            return MailNameClass::Allowed;
        }
    }
    MailNameClass::BlockedUnknown
}

pub(crate) fn filter_mail_frontier(mode: MailMode, names: &[String]) -> MailFrontier {
    let mut allowed = Vec::new();
    let mut dangerous = Vec::new();
    let mut unknown = Vec::new();
    for name in names {
        match mail_classify_name(mode, name) {
            MailNameClass::Allowed => allowed.push(name.clone()),
            MailNameClass::Stop => {}
            MailNameClass::BlockedDangerous => dangerous.push(name.clone()),
            MailNameClass::BlockedUnknown => unknown.push(name.clone()),
        }
    }
    if !allowed.is_empty() {
        let mut watch = dangerous;
        watch.extend(unknown);
        return MailFrontier::Evaluate { allowed, watch };
    }
    if dangerous.is_empty() && unknown.is_empty() {
        MailFrontier::CompleteEmpty
    } else {
        let mut blocked = dangerous;
        blocked.extend(unknown);
        MailFrontier::Blocked(blocked)
    }
}

pub(crate) fn mail_suffix_equals(name: &str, target: &str) -> bool {
    let segs = mail_segments(name);
    (0..segs.len()).any(|i| segs[i..].join("@") == target)
}

pub(crate) fn mail_terminal_reason(mode: MailMode, name: &str) -> Option<&'static str> {
    if mail_suffix_equals(name, "ReceivedAllMail") {
        return Some("mailbox_empty");
    }
    if mode == MailMode::Inspect && mail_suffix_equals(name, "ReceiveMail") {
        return Some("mail_present");
    }
    None
}

pub(crate) fn mail_input_capability(mode: MailMode, name: &str) -> &'static str {
    if mode == MailMode::Claim
        && (mail_suffix_equals(name, "ReceiveMail")
            || mail_suffix_equals(name, "CloseTaskMail")
            || mail_suffix_equals(name, "CloseTaskMailDouble"))
    {
        "mail:claim"
    } else {
        "mail:inspect"
    }
}

pub(crate) fn mail_action_safe(action: &str) -> bool {
    matches!(action, "ClickSelf" | "ClickRect" | "DoNothing")
}

const STARTUP_MAX_RETURN_CLICKS: u64 = 8;

/// Runs upstream-style StartUp ProcessTask (initial 4 entry tasks, retry_times=50,
/// task_delay=Config.task_delay*2 = 1000ms, bounded `ReturnButton` limit 8, `StartButton1` limit 0).
/// Falls back to the legacy single-chain runner only when fixture resources do not define
/// the StartUp entry list (e.g. M0 tests with a single synthetic `StartUp` node).
pub fn run_startup(ctx: &EngineContext<'_>, on_trace: &mut dyn FnMut(NodeTrace)) -> RunOutcome {
    let entries = [
        "StartAtHome",
        "StartWithSanity",
        "SwitchTheme@ToggleSettingsMenu",
        "StartUpBegin",
    ];
    let resolver = TaskResolver::new(ctx.resources);
    let has_entries = entries.iter().all(|n| resolver.resolve(n).is_ok());
    if has_entries {
        let mut times_limits = BTreeMap::new();
        times_limits.insert("ReturnButton".to_string(), STARTUP_MAX_RETURN_CLICKS);
        times_limits.insert("StartButton1".to_string(), 0);
        let opts = ProcessTaskOptions {
            initial_tasks: entries.iter().map(|s| s.to_string()).collect(),
            retry_times: 50,
            task_delay_ms: 1000,
            times_limits,
        };
        run_task_list(ctx, "StartUp", &opts, on_trace)
    } else {
        run_chain(ctx, "StartUp", on_trace)
    }
}

/// M2 vertical slice: runs the `Award` daily task (`AwardBegin` entry).
/// Starting from the main lobby, `AwardBegin` navigates to the mission page via
/// `Task-Entry`, claims available rewards and returns. It does not consume sanity.
pub fn run_award(ctx: &EngineContext<'_>, on_trace: &mut dyn FnMut(NodeTrace)) -> RunOutcome {
    let opts = ProcessTaskOptions {
        initial_tasks: vec!["AwardBegin".to_string()],
        retry_times: 20,
        task_delay_ms: 500,
        times_limits: BTreeMap::new(),
    };
    run_task_list(ctx, "Award", &opts, on_trace)
}

pub fn run_mail_inspect(
    ctx: &EngineContext<'_>,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    run_mail_slice(ctx, "MailInspect", MailMode::Inspect, on_trace)
}

/// M2 vertical slice: claims mail using only explicitly human-granted `mail:claim` writes for
/// `ReceiveMail` / `CloseTaskMail*`; navigation uses bounded `mail:inspect`.
pub fn run_mail_claim(ctx: &EngineContext<'_>, on_trace: &mut dyn FnMut(NodeTrace)) -> RunOutcome {
    run_mail_slice(ctx, "MailClaim", MailMode::Claim, on_trace)
}

fn run_mail_slice(
    ctx: &EngineContext<'_>,
    chain: &str,
    mode: MailMode,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    let opts = ProcessTaskOptions {
        initial_tasks: vec!["MailBegin".to_string()],
        retry_times: 20,
        task_delay_ms: 500,
        times_limits: BTreeMap::new(),
    };
    let started = Instant::now();
    let resolver = TaskResolver::new(ctx.resources);
    let sink = TraceSink::new(on_trace);
    let mut runner = ProcessRunner {
        ctx,
        resolver: &resolver,
        chain,
        started,
        sink,
        mail_mode: Some(mode),
        mail_steps: 0,
    };
    runner.run_process(
        &opts.initial_tasks,
        opts.retry_times,
        opts.task_delay_ms,
        &opts.times_limits,
        0,
    )
}
