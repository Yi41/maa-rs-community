//! Standalone CLI for the Stage 2 PC Window Surface PoC.
//!
//! It never registers itself as a provider in `maa-core` and never touches ADB/MuMu. All
//! operations are read-only unless an explicit resize/state-test/input flag is passed.

use std::path::{Path, PathBuf};

use clap::{Args, Parser, Subcommand};
use maa_controller::surface::{SurfaceIo, SurfaceSession};
use maa_pc_surface_poc::*;
use serde::Serialize;
use serde_json::json;

#[derive(Parser, Debug)]
#[command(
    name = "maa-pc-surface-poc",
    about = "Stage 2 PoC: native PC window discovery, capture, supervision, vision reuse and safe input feasibility (not wired to core)"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Discover matching top-level windows by process name/class/title (read-only).
    Discover {
        #[command(flatten)]
        query: QueryArgs,
        #[arg(long)]
        json_out: Option<PathBuf>,
    },
    /// Full probe: discover, optional client resize, capture samples, structured health.
    Probe {
        #[command(flatten)]
        query: QueryArgs,
        /// Resize the client area, e.g. 1280x720 (explicit opt-in; never done implicitly).
        #[arg(long)]
        resize_client: Option<String>,
        /// Capture backend: auto | wgc | printwindow | bitblt.
        #[arg(long, default_value = "auto")]
        backend: String,
        /// Number of timed capture samples on the selected backend.
        #[arg(long, default_value_t = 5)]
        samples: u32,
        /// Per-capture timeout in milliseconds (WGC waits for a fresh frame).
        #[arg(long, default_value_t = 800)]
        timeout_ms: u64,
        /// Save the first captured RGBA frame as PNG.
        #[arg(long)]
        frame_out: Option<PathBuf>,
        /// Write the JSON report here (also printed to stdout).
        #[arg(long)]
        json_out: Option<PathBuf>,
    },
    /// Resize the discovered window so its client area matches WxH.
    ResizeClient {
        #[command(flatten)]
        query: QueryArgs,
        #[arg(long, default_value = "1280x720")]
        size: String,
        #[arg(long)]
        json_out: Option<PathBuf>,
    },
    /// Evaluate existing templates + PP-OCR on a saved frame (no scaling/normalization).
    VisionEval {
        #[arg(long)]
        frame: PathBuf,
        #[arg(long, default_value = "vendor/MaaAssistantArknights/resource")]
        resource: PathBuf,
        #[arg(long, default_value = "cn")]
        variant: String,
        #[arg(long, default_value_t = 0.8)]
        threshold: f64,
        #[arg(long)]
        ocr: bool,
        #[arg(long)]
        json_out: Option<PathBuf>,
    },
    /// Self-test PostMessage + Windows touch injection on a PoC-owned temporary window.
    InputSelftest {
        #[arg(long)]
        json_out: Option<PathBuf>,
    },
    /// Guarded single tap on a discovered window (requires --allow-send).
    InputTap {
        #[command(flatten)]
        query: QueryArgs,
        #[arg(long)]
        x: i32,
        #[arg(long)]
        y: i32,
        /// postmessage | touch.
        #[arg(long, default_value = "touch")]
        channel: String,
        /// Explicit safety gate: without this flag the tool performs a dry run and sends nothing.
        #[arg(long)]
        allow_send: bool,
        #[arg(long)]
        frame_before: Option<PathBuf>,
        #[arg(long)]
        frame_after: Option<PathBuf>,
        #[arg(long)]
        json_out: Option<PathBuf>,
    },
    /// Minimize, move offscreen, or cover with a temporary PoC overlay; capture WGC meanwhile, then restore.
    StateTest {
        #[command(flatten)]
        query: QueryArgs,
        /// minimize | offscreen | occlude.
        #[arg(long)]
        mode: String,
        #[arg(long)]
        save_dir: PathBuf,
        #[arg(long)]
        json_out: Option<PathBuf>,
    },
    /// Exercise the Stage 1 SurfaceSession facet adapter on the PC window (no core registration).
    SurfaceSmoke {
        #[command(flatten)]
        query: QueryArgs,
        /// postmessage | touch.
        #[arg(long, default_value = "postmessage")]
        channel: String,
        #[arg(long)]
        json_out: Option<PathBuf>,
    },
}

#[derive(Args, Debug, Clone)]
struct QueryArgs {
    #[arg(long, default_value = "Arknights.exe")]
    process: String,
    #[arg(long)]
    class: Option<String>,
    #[arg(long)]
    title: Option<String>,
}

impl QueryArgs {
    fn to_query(&self) -> WindowQuery {
        WindowQuery {
            process_name: self.process.clone(),
            class_name: self.class.clone(),
            title_contains: self.title.clone(),
        }
    }
}

#[derive(Serialize)]
struct ProbeReport {
    ok: bool,
    dpi_awareness: Option<String>,
    query: WindowQuery,
    window: Option<WindowSnapshot>,
    resized: Option<ResizeInfo>,
    capture: CaptureReport,
    issues: Vec<SurfaceIssue>,
    notes: Vec<String>,
}

#[derive(Serialize)]
struct ResizeInfo {
    requested: [u32; 2],
    before: [u32; 2],
    after: [u32; 2],
    dpi_after: u32,
}

fn parse_size(s: &str) -> Result<(u32, u32), String> {
    let lower = s.to_ascii_lowercase();
    let (w, h) = lower
        .split_once('x')
        .ok_or_else(|| format!("size `{s}` must look like 1280x720"))?;
    let width: u32 = w
        .trim()
        .parse()
        .map_err(|_| format!("invalid width in `{s}`"))?;
    let height: u32 = h
        .trim()
        .parse()
        .map_err(|_| format!("invalid height in `{s}`"))?;
    if width == 0 || height == 0 {
        return Err("width and height must be non-zero".to_string());
    }
    Ok((width, height))
}

fn write_json<T: Serialize>(value: &T, path: Option<&Path>) -> anyhow::Result<String> {
    let text = serde_json::to_string_pretty(value)?;
    if let Some(path) = path {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        std::fs::write(path, format!("{text}\n"))?;
    }
    println!("{text}");
    Ok(text)
}

fn main() {
    let cli = Cli::parse();
    let result = run(cli);
    if let Err(err) = result {
        eprintln!("error: {err:#}");
        std::process::exit(1);
    }
}

fn run(cli: Cli) -> anyhow::Result<()> {
    match cli.command {
        Command::Discover { query, json_out } => cmd_discover(query, json_out),
        Command::Probe {
            query,
            resize_client,
            backend,
            samples,
            timeout_ms,
            frame_out,
            json_out,
        } => cmd_probe(
            query,
            resize_client,
            &backend,
            samples,
            timeout_ms,
            frame_out,
            json_out,
        ),
        Command::ResizeClient {
            query,
            size,
            json_out,
        } => cmd_resize(query, &size, json_out),
        Command::VisionEval {
            frame,
            resource,
            variant,
            threshold,
            ocr,
            json_out,
        } => cmd_vision_eval(&frame, &resource, &variant, threshold, ocr, json_out),
        Command::InputSelftest { json_out } => cmd_input_selftest(json_out),
        Command::InputTap {
            query,
            x,
            y,
            channel,
            allow_send,
            frame_before,
            frame_after,
            json_out,
        } => cmd_input_tap(
            query,
            x,
            y,
            &channel,
            allow_send,
            frame_before,
            frame_after,
            json_out,
        ),
        Command::StateTest {
            query,
            mode,
            save_dir,
            json_out,
        } => cmd_state_test(query, &mode, &save_dir, json_out),
        Command::SurfaceSmoke {
            query,
            channel,
            json_out,
        } => cmd_surface_smoke(query, &channel, json_out),
    }
}

fn cmd_discover(query_args: QueryArgs, json_out: Option<PathBuf>) -> anyhow::Result<()> {
    let dpi = enable_dpi_awareness();
    let query = query_args.to_query();
    let result = discover_window(&query);
    #[derive(Serialize)]
    struct Report<'a> {
        ok: bool,
        dpi_awareness: Option<&'a str>,
        #[serde(flatten)]
        discovery: &'a DiscoveryResult,
        issues: Vec<SurfaceIssue>,
    }
    let mut issues = Vec::new();
    if result.chosen.is_none() {
        issues.push(SurfaceIssue::error(
            IssueCode::WindowNotFound,
            format!(
                "no top-level window matched process={} class={:?} title~={:?} ({} top-level windows scanned)",
                query.process_name,
                query.class_name,
                query.title_contains,
                result.scanned_top_level_windows
            ),
        ));
    }
    let report = Report {
        ok: result.chosen.is_some(),
        dpi_awareness: dpi.as_ref().err().map(|s| s.as_str()),
        discovery: &result,
        issues,
    };
    write_json(&report, json_out.as_deref())?;
    if result.chosen.is_none() {
        std::process::exit(1);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn cmd_probe(
    query_args: QueryArgs,
    resize_client: Option<String>,
    backend: &str,
    samples: u32,
    timeout_ms: u64,
    frame_out: Option<PathBuf>,
    json_out: Option<PathBuf>,
) -> anyhow::Result<()> {
    let dpi = enable_dpi_awareness();
    let query = query_args.to_query();
    let discovery = discover_window(&query);
    let mut report = ProbeReport {
        ok: false,
        dpi_awareness: dpi.as_ref().err().cloned(),
        query: query.clone(),
        window: discovery.chosen.clone(),
        resized: None,
        capture: CaptureReport {
            requested_backend: backend.to_string(),
            selected_backend: None,
            ok: false,
            timeout_ms,
            first_frame_ms: None,
            width: None,
            height: None,
            frame_stats: None,
            samples: Vec::new(),
            attempts: Vec::new(),
            issues: Vec::new(),
            frame_path: None,
        },
        issues: Vec::new(),
        notes: vec![baseline_note().to_string()],
    };
    let Some(chosen) = discovery.chosen else {
        report.issues.push(SurfaceIssue::error(
            IssueCode::WindowNotFound,
            format!(
                "no top-level window matched process={} class={:?} title~={:?} ({} top-level windows scanned)",
                query.process_name, query.class_name, query.title_contains, discovery.scanned_top_level_windows
            ),
        ));
        write_json(&report, json_out.as_deref())?;
        std::process::exit(1);
    };
    let hwnd = hwnd_from_u64(chosen.hwnd);
    if let Some(size) = resize_client {
        let (w, h) = parse_size(&size).map_err(anyhow::Error::msg)?;
        let before = [chosen.geometry.client_width, chosen.geometry.client_height];
        match resize_client_area(hwnd, w, h) {
            Ok(after) => {
                report.resized = Some(ResizeInfo {
                    requested: [w, h],
                    before,
                    after: [after.geometry.client_width, after.geometry.client_height],
                    dpi_after: after.geometry.dpi,
                });
                report.window = Some(after);
            }
            Err(err) => {
                report.issues.push(
                    SurfaceIssue::error(
                        IssueCode::CaptureFailed,
                        format!("resize client: {}", err.message),
                    )
                    .with_detail(json!({"detail": err.context})),
                );
            }
        }
    }
    let window = report
        .window
        .clone()
        .or_else(|| snapshot_window(hwnd))
        .unwrap_or(chosen);
    let backend_parsed = CaptureBackend::parse(backend).ok_or_else(|| {
        anyhow::anyhow!("unknown backend `{backend}`; use auto|wgc|printwindow|bitblt")
    })?;
    let (raw, capture) = capture_window_samples(
        hwnd,
        backend_parsed,
        timeout_ms,
        samples,
        Some((BASELINE_WIDTH, BASELINE_HEIGHT)),
    );
    report.capture = capture;
    if let (Some(path), Some(raw)) = (&frame_out, &raw) {
        match save_rgba_png(path, &raw.rgba, raw.width, raw.height) {
            Ok(()) => report.capture.frame_path = Some(path.display().to_string()),
            Err(err) => report
                .issues
                .push(SurfaceIssue::error(IssueCode::CaptureFailed, err.message)),
        }
    }
    if window.occluded_points > 0 {
        let covered: Vec<_> = window
            .occlusion
            .iter()
            .filter(|s| !s.covered_by_target)
            .collect();
        report.issues.push(
            SurfaceIssue::warning(
                IssueCode::WindowOccluded,
                format!(
                    "{} of {} client sample points are covered by another window",
                    window.occluded_points,
                    window.occlusion.len()
                ),
            )
            .with_detail(json!({"occluded_points": covered})),
        );
    }
    if !window.visible {
        report.issues.push(SurfaceIssue::error(
            IssueCode::WindowHidden,
            "window is not visible",
        ));
    }
    if window.minimized {
        report.issues.push(SurfaceIssue::error(
            IssueCode::WindowMinimized,
            "window is minimized",
        ));
    }
    if report.capture.requested_backend == "auto" {
        for attempt in &report.capture.attempts {
            if !attempt.ok && attempt.backend == "wgc" {
                let code = attempt
                    .error_code
                    .as_deref()
                    .and_then(|c| serde_json::from_value::<IssueCode>(json!(c)).ok())
                    .unwrap_or(IssueCode::CaptureUnavailable);
                report.issues.push(SurfaceIssue::warning(
                    code,
                    format!(
                        "WGC failed ({}); auto capture fell back to {:?}",
                        attempt
                            .error_message
                            .clone()
                            .unwrap_or_else(|| "unknown error".to_string()),
                        report.capture.selected_backend
                    ),
                ));
            }
        }
    }
    report.issues.extend(report.capture.issues.clone());
    report.ok = report.capture.ok && !report.issues.iter().any(|i| i.is_error());
    write_json(&report, json_out.as_deref())?;
    if !report.ok {
        std::process::exit(1);
    }
    Ok(())
}

fn cmd_resize(query_args: QueryArgs, size: &str, json_out: Option<PathBuf>) -> anyhow::Result<()> {
    let _ = enable_dpi_awareness();
    let (w, h) = parse_size(size).map_err(anyhow::Error::msg)?;
    let query = query_args.to_query();
    let discovery = discover_window(&query);
    let Some(chosen) = discovery.chosen else {
        let report = json!({
            "ok": false,
            "issues": [SurfaceIssue::error(IssueCode::WindowNotFound, "no matching window")],
            "query": query,
        });
        write_json(&report, json_out.as_deref())?;
        std::process::exit(1);
    };
    let before = [chosen.geometry.client_width, chosen.geometry.client_height];
    let after = resize_client_area(hwnd_from_u64(chosen.hwnd), w, h);
    let (ok, window, issues) = match after {
        Ok(window) => (
            window.geometry.client_width == w && window.geometry.client_height == h,
            Some(window),
            Vec::new(),
        ),
        Err(err) => (
            false,
            None,
            vec![SurfaceIssue::error(IssueCode::CaptureFailed, err.message)],
        ),
    };
    let report = json!({
        "ok": ok,
        "requested": [w, h],
        "before": before,
        "window": window,
        "issues": issues,
    });
    write_json(&report, json_out.as_deref())?;
    if !ok {
        std::process::exit(1);
    }
    Ok(())
}

fn cmd_vision_eval(
    frame: &Path,
    resource: &Path,
    variant: &str,
    threshold: f64,
    ocr: bool,
    json_out: Option<PathBuf>,
) -> anyhow::Result<()> {
    let report = vision_eval(frame, resource, variant, threshold, ocr)?;
    write_json(&report, json_out.as_deref())?;
    let ocr_failed = ocr && !report.ocr_ran;
    if report.templates_evaluated == 0 || ocr_failed {
        std::process::exit(1);
    }
    Ok(())
}

fn cmd_input_selftest(json_out: Option<PathBuf>) -> anyhow::Result<()> {
    let _ = enable_dpi_awareness();
    let report = run_input_selftest().map_err(|e| {
        anyhow::anyhow!(
            "input selftest failed: {} (context={})",
            e.message,
            e.context
        )
    })?;
    write_json(&report, json_out.as_deref())?;
    let ok = report.postmessage.ok && report.touch_inject.ok && !report.real_cursor_moved;
    if !ok {
        std::process::exit(1);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn cmd_input_tap(
    query_args: QueryArgs,
    x: i32,
    y: i32,
    channel: &str,
    allow_send: bool,
    frame_before: Option<PathBuf>,
    frame_after: Option<PathBuf>,
    json_out: Option<PathBuf>,
) -> anyhow::Result<()> {
    let _ = enable_dpi_awareness();
    let query = query_args.to_query();
    let discovery = discover_window(&query);
    let Some(window) = discovery.chosen else {
        let mut report = empty_input_report(channel, x, y, &query);
        report.issues.push(SurfaceIssue::error(
            IssueCode::WindowNotFound,
            "no matching window for input tap",
        ));
        write_json(&report, json_out.as_deref())?;
        std::process::exit(1);
    };
    let hwnd = hwnd_from_u64(window.hwnd);
    let (before_raw, before_capture) = capture_window_samples(
        hwnd,
        CaptureBackend::Auto,
        1000,
        1,
        Some((BASELINE_WIDTH, BASELINE_HEIGHT)),
    );
    if let (Some(path), Some(raw)) = (&frame_before, &before_raw) {
        save_rgba_png(path, &raw.rgba, raw.width, raw.height)
            .map_err(|e| anyhow::anyhow!("save before frame: {}", e.message))?;
    }
    let before_slice = before_raw
        .as_ref()
        .map(|r| (r.rgba.as_slice(), r.width, r.height));
    let mut report = input_tap_probe(hwnd, &window, x, y, channel, allow_send, before_slice);
    let (after_raw, after_capture) = capture_window_samples(
        hwnd,
        CaptureBackend::Auto,
        1000,
        1,
        Some((BASELINE_WIDTH, BASELINE_HEIGHT)),
    );
    if let (Some(path), Some(raw)) = (&frame_after, &after_raw) {
        save_rgba_png(path, &raw.rgba, raw.width, raw.height)
            .map_err(|e| anyhow::anyhow!("save after frame: {}", e.message))?;
    }
    if let (Some(before), Some(after)) = (&before_raw, &after_raw) {
        if before.width == after.width && before.height == after.height {
            apply_after_frame_pair(
                &mut report,
                &before.rgba,
                &after.rgba,
                after.width,
                after.height,
            );
        }
    }
    if !before_capture.ok {
        report.notes.push(format!(
            "before capture issue: {:?}",
            before_capture.issues.first().map(|i| i.code)
        ));
    }
    if !after_capture.ok {
        report.notes.push(format!(
            "after capture issue: {:?}",
            after_capture.issues.first().map(|i| i.code)
        ));
    }
    write_json(&report, json_out.as_deref())?;
    let failed = !report.delivered
        || report.cursor_moved
        || !report.window_from_point_is_target
        || report.issues.iter().any(|i| i.is_error());
    if failed {
        std::process::exit(1);
    }
    Ok(())
}

fn empty_input_report(channel: &str, x: i32, y: i32, _query: &WindowQuery) -> InputReport {
    InputReport {
        input_channel: channel.to_string(),
        requested_client_point: [x, y],
        screen_point: [0, 0],
        target_hwnd: None,
        target_process: None,
        window_from_point_is_target: false,
        cursor_before: [0, 0],
        cursor_after: [0, 0],
        cursor_moved: false,
        cursor_delta: [0, 0],
        delivered: false,
        was_foreground: false,
        frame_before_sha256: None,
        frame_after_sha256: None,
        frame_mean_abs_diff: None,
        frame_changed_ratio: None,
        target_responded: None,
        notes: Vec::new(),
        issues: Vec::new(),
    }
}

fn cmd_state_test(
    query_args: QueryArgs,
    mode: &str,
    save_dir: &Path,
    json_out: Option<PathBuf>,
) -> anyhow::Result<()> {
    let _ = enable_dpi_awareness();
    let query = query_args.to_query();
    let discovery = discover_window(&query);
    let Some(window) = discovery.chosen else {
        let report = json!({
            "ok": false,
            "mode": mode,
            "issues": [SurfaceIssue::error(IssueCode::WindowNotFound, "no matching window for state test")],
            "query": query,
        });
        write_json(&report, json_out.as_deref())?;
        std::process::exit(1);
    };
    let mut report = run_window_state_test(hwnd_from_u64(window.hwnd), mode, Some(save_dir))
        .map_err(|e| anyhow::anyhow!("state test failed: {} (context={})", e.message, e.context))?;
    report.report_path = json_out.as_ref().map(|p| p.display().to_string());
    write_json(&report, json_out.as_deref())?;
    let ok = report.restored && report.captured_before && report.captured_after_restore;
    if !ok {
        std::process::exit(1);
    }
    Ok(())
}

fn cmd_surface_smoke(
    query_args: QueryArgs,
    channel: &str,
    json_out: Option<PathBuf>,
) -> anyhow::Result<()> {
    let _ = enable_dpi_awareness();
    let query = query_args.to_query();
    let discovery = discover_window(&query);
    let Some(window) = discovery.chosen else {
        let report = json!({
            "ok": false,
            "issues": [SurfaceIssue::error(IssueCode::WindowNotFound, "no matching window")],
            "query": query,
        });
        write_json(&report, json_out.as_deref())?;
        std::process::exit(1);
    };
    let surface = PcWindowSurface::new(window.hwnd, channel)
        .map_err(|e| anyhow::anyhow!("PcWindowSurface::new: {}", e.message))?;
    let session: SurfaceSession = surface
        .into_session(&window.process_name, window.pid)
        .map_err(|e| anyhow::anyhow!("into_session: {}", e.message))?;
    let info = session.info_json();
    let capture = session.capture();
    let health = session.frame_health();
    let supervised = session.supervise();
    let capture_ok = capture.is_ok();
    let capture_meta = capture
        .as_ref()
        .ok()
        .map(|f| json!({"width": f.width, "height": f.height, "bytes": f.rgba.len()}));
    let capture_err = capture.as_ref().err().map(|e| e.message.clone());
    let report = json!({
        "ok": capture_ok,
        "surface_info": info,
        "capture": capture_meta,
        "capture_error": capture_err,
        "health": health,
        "supervisor": supervised,
        "notes": ["SurfaceSession facet adapter exercised in isolation; not registered with maa-core or the daemon"],
    });
    write_json(&report, json_out.as_deref())?;
    let _ = &session as &dyn SurfaceIo;
    if !capture_ok {
        std::process::exit(1);
    }
    Ok(())
}
