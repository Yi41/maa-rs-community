//! `maa-agent` CLI: `schema` · `state` · `plan` · `run` · `diagnose`.
//!
//! `plan` is read-only. `run` re-derives state and plan and refuses unless the plan hash
//! equals the one the human approved with `--approve`; consuming steps additionally need the
//! human to run the printed `maa policy grant` commands first. `diagnose` only reads a trace.

use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::{Parser, Subcommand};
use maa_agent::diagnose::{
    diagnose_with_baseline, find_baseline, sanitize, write_sample, RunEvidence,
};
use maa_agent::execute::{collect_state, execute, ExecOptions};
use maa_agent::state::{DEFAULT_MAX_AGE_MINUTES, MAX_AGE_MINUTES_LIMIT};

use maa_agent::{grant_drafts, objective_labels, plan, validate, AccountState, GoalSpec};
use maa_ipc::WsBackend;
use serde_json::json;

const MAX_STEP_TIMEOUT_SECS: u64 = 86_400;

#[derive(Parser)]
#[command(
    name = "maa-agent",
    version,
    about = "Goal-driven planner/executor for maad (unofficial maa-rs)"
)]
struct Cli {
    #[arg(long, global = true)]
    daemon_file: Option<PathBuf>,
    /// Facts older than this are stale (treated as unknown).
    #[arg(
        long,
        global = true,
        default_value_t = DEFAULT_MAX_AGE_MINUTES,
        value_parser = clap::value_parser!(i64).range(1..=MAX_AGE_MINUTES_LIMIT)
    )]
    max_age_minutes: i64,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Print the GoalSpec JSON Schema (give this to the LLM).
    Schema,
    /// Project account state from the daemon's recorded runs (read-only).
    State,
    /// Preview: plan + validation verdict + approval drafts. Read-only.
    Plan {
        #[arg(long)]
        goal: PathBuf,
        /// Use a saved state file instead of the daemon (offline preview).
        #[arg(long)]
        state: Option<PathBuf>,
    },
    /// Execute a previewed plan. Needs the exact plan hash and an AI write key.
    Run {
        #[arg(long)]
        goal: PathBuf,
        #[arg(long)]
        approve: String,
        /// File with the AI write key (else MAA_RS_AI_WRITE_KEY).
        #[arg(long)]
        ai_key_file: Option<PathBuf>,
        #[arg(
            long,
            default_value_t = 900,
            value_parser = clap::value_parser!(u64).range(1..=MAX_STEP_TIMEOUT_SECS)
        )]
        step_timeout_secs: u64,
        /// EXPERIMENTAL (ADR-008): permit consuming steps under the AI lease when the daemon
        /// was started with --allow-ai-consuming and a human signed a matching grant. Off by
        /// default; consuming steps stay paused/refused.
        #[arg(long)]
        allow_ai_consuming: bool,
        /// EXPERIMENTAL (ADR-008 M5): independent opt-in for multi-run fight plans (2..=5 runs).
        /// Requires daemon + agent --allow-ai-consuming and a multi-run plan-bound grant.
        #[arg(long)]
        allow_ai_multi_run: bool,
    },
    /// Diagnose one recorded run from the daemon or from a file. Read-only.
    Diagnose {
        /// Ask the daemon for this run (`trace.query`).
        #[arg(long, required_unless_present = "trace", conflicts_with = "trace")]
        run_id: Option<String>,
        /// Read a trace.jsonl or a saved trace.query JSON instead (offline).
        #[arg(long)]
        trace: Option<PathBuf>,
        /// Compare with this successful run (file) instead of asking the daemon for one.
        #[arg(long)]
        baseline: Option<PathBuf>,
        /// Also write a redacted regression-sample candidate into this directory.
        #[arg(long)]
        sample_out: Option<PathBuf>,
        /// Allow --sample-out to point into a testdata or fixtures directory.
        #[arg(long, requires = "sample_out")]
        confirm_testdata: bool,
    },
}

fn die(msg: impl std::fmt::Display) -> ! {
    eprintln!(
        "{}",
        json!({"error": "maa-agent", "message": msg.to_string()})
    );
    std::process::exit(2)
}

fn backend(cli: &Cli) -> WsBackend {
    // Same resolution as maad / maa / maa-mcp (MAA_RS_DAEMON, then the runtime dir).
    let path = cli
        .daemon_file
        .clone()
        .unwrap_or_else(maa_ipc::discovery::discovery_path);
    WsBackend::new(path).unwrap_or_else(|e| die(e))
}

fn read_goal(p: &Path) -> GoalSpec {
    let text = std::fs::read_to_string(p).unwrap_or_else(|e| die(format!("read goal: {e}")));
    GoalSpec::parse(&text).unwrap_or_else(|e| die(e))
}

fn main() {
    let cli = Cli::parse();
    match &cli.cmd {
        Cmd::Schema => println!(
            "{}",
            serde_json::to_string_pretty(&GoalSpec::json_schema()).unwrap_or_default()
        ),
        Cmd::State => {
            let s = collect_state(&backend(&cli), cli.max_age_minutes)
                .unwrap_or_else(|e| die(e.message));
            println!("{}", serde_json::to_string_pretty(&s).unwrap_or_default());
        }
        Cmd::Plan { goal, state } => {
            let goal = read_goal(goal);
            let state: AccountState = match state {
                Some(p) => {
                    serde_json::from_str(&std::fs::read_to_string(p).unwrap_or_else(|e| die(e)))
                        .unwrap_or_else(|e| die(format!("state file: {e}")))
                }
                None => collect_state(&backend(&cli), cli.max_age_minutes)
                    .unwrap_or_else(|e| die(e.message)),
            };
            let p = plan(&goal, &state);
            let v = validate(&goal, &state, &p);
            let drafts = grant_drafts(&p, &v);
            let objectives = objective_labels(&p);
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "state": state,
                    "objectives": objectives,
                    "plan": p,
                    "verdict": v,
                    "grant_drafts": drafts
                }))
                .unwrap_or_default()
            );
            if !v.ok {
                std::process::exit(1);
            }
        }
        Cmd::Run {
            goal,
            approve,
            ai_key_file,
            step_timeout_secs,
            allow_ai_consuming,
            allow_ai_multi_run,
        } => {
            let goal = read_goal(goal);
            let key = match ai_key_file {
                Some(p) => std::fs::read_to_string(p)
                    .unwrap_or_else(|e| die(e))
                    .trim()
                    .to_string(),
                None => std::env::var("MAA_RS_AI_WRITE_KEY")
                    .unwrap_or_else(|_| die("MAA_RS_AI_WRITE_KEY not set")),
            };
            let b = backend(&cli);
            let state = collect_state(&b, cli.max_age_minutes).unwrap_or_else(|e| die(e.message));
            let p = plan(&goal, &state);
            let v = validate(&goal, &state, &p);
            let opts = ExecOptions {
                approved_hash: approve.clone(),
                ai_key: key,
                poll: Duration::from_millis(500),
                step_timeout: Duration::from_secs(*step_timeout_secs),
                max_age_minutes: cli.max_age_minutes,
                allow_ai_consuming: *allow_ai_consuming,
                allow_ai_multi_run: *allow_ai_multi_run,
            };
            let report = execute(&p, &v, &b, &opts);
            println!(
                "{}",
                serde_json::to_string_pretty(&report).unwrap_or_default()
            );
            if report.stopped_reason.is_some() {
                std::process::exit(1);
            }
        }
        Cmd::Diagnose {
            run_id,
            trace,
            baseline,
            sample_out,
            confirm_testdata,
        } => {
            let from_file = |p: &PathBuf| RunEvidence::from_path(p).unwrap_or_else(|e| die(e));
            let (evidence, retained) = match (trace, run_id) {
                (Some(p), _) => (from_file(p), None),
                (None, Some(id)) => {
                    let b = backend(&cli);
                    let ev = RunEvidence::from_daemon(&b, id).unwrap_or_else(|e| die(e.message));
                    // The comparison is optional; failing to fetch it must not hide the diagnosis.
                    let base = match baseline {
                        Some(_) => None,
                        None => find_baseline(&b, &ev).unwrap_or(None),
                    };
                    (ev, base)
                }
                (None, None) => die("pass --run-id or --trace"),
            };
            let base = baseline.as_ref().map(from_file).or(retained);
            let d = diagnose_with_baseline(&evidence, base.as_ref());
            if let Some(dir) = sample_out {
                let path =
                    write_sample(&evidence, &d, dir, *confirm_testdata).unwrap_or_else(|e| die(e));
                eprintln!("wrote candidate for human review: {}", path.display());
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&sanitize(&json!(d))).unwrap_or_default()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_rejects_out_of_range_max_age_and_step_timeout() {
        assert!(Cli::try_parse_from(["maa-agent", "--max-age-minutes", "0", "schema"]).is_err());
        assert!(Cli::try_parse_from(["maa-agent", "--max-age-minutes", "-1", "schema"]).is_err());
        assert!(
            Cli::try_parse_from(["maa-agent", "--max-age-minutes", "999999999", "schema"]).is_err()
        );
        assert!(Cli::try_parse_from([
            "maa-agent",
            "run",
            "--goal",
            "g.json",
            "--approve",
            "abc",
            "--step-timeout-secs",
            "0"
        ])
        .is_err());
        assert!(Cli::try_parse_from([
            "maa-agent",
            "run",
            "--goal",
            "g.json",
            "--approve",
            "abc",
            "--step-timeout-secs",
            "999999999999"
        ])
        .is_err());
        assert!(Cli::try_parse_from([
            "maa-agent",
            "--max-age-minutes",
            "60",
            "run",
            "--goal",
            "g.json",
            "--approve",
            "abc",
            "--step-timeout-secs",
            "300"
        ])
        .is_ok());
    }
}
