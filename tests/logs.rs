//! `byom logs` end to end on a fixture log; TZ=UTC keeps the times fixed.
use std::process::{Command, Output};

const DAY: u64 = 86400;

fn fixture() -> (tempfile::TempDir, u64) {
    let dir = tempfile::tempdir().unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    std::fs::create_dir_all(dir.path().join("logs")).unwrap();
    // Oldest first: ages in seconds, model, outcome.
    let rows: [(u64, &str, &str); 8] = [
        (3 * DAY, "zai/glm-5", "ok"),
        (3 * DAY - 60, "zai/glm-5", "HTTP 500: upstream failed"),
        (2 * DAY, "openai/gpt-5", "HTTP 429"),
        (DAY + 100, "openai/gpt-5", "ok"),
        (3 * 3600, "zai/glm-5-air", "ok"),
        (7200, "local/qwen3", "connection refused"),
        (1200, "zai/glm-5", "HTTP 429: rate limited"),
        (60, "claude-sonnet-4-5", "ok"),
    ];
    let mut text = String::new();
    for (age, model, outcome) in rows {
        text.push_str(
            &serde_json::json!({
                "at": now - age, "model": model, "transport": "http",
                "first_token_ms": 120, "total_ms": 900, "outcome": outcome,
                "usage": {"input_tokens": 10, "output_tokens": 5}
            })
            .to_string(),
        );
        text.push('\n');
    }
    std::fs::write(dir.path().join("logs/bridge.log"), text).unwrap();
    (dir, now)
}

fn run(dir: &std::path::Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_byom"))
        .args(args)
        .env("BYOM_HOME", dir)
        .env("HOME", dir)
        .env("TZ", "UTC")
        .output()
        .unwrap()
}

fn models(dir: &std::path::Path, args: &[&str]) -> Vec<String> {
    let out = run(dir, args);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .filter(|l| l.contains("/") || l.contains("claude"))
        .filter(|l| !l.starts_with("Times") && !l.starts_with("TIME"))
        .map(|l| l.split_whitespace().nth(2).unwrap().to_owned())
        .collect()
}

#[test]
fn rows_show_local_date_and_time() {
    let (dir, _) = fixture();
    let out = String::from_utf8(run(dir.path(), &["logs"]).stdout).unwrap();
    let row = out.lines().nth(1).unwrap();
    let time: Vec<&str> = row.split_whitespace().take(2).collect();
    assert_eq!(time[0].len(), 10);
    assert_eq!(time[1].len(), 8);
    assert!(out.contains("Times are local (UTC)."));
    assert!(!out.contains("Times are UTC"));
}

#[test]
fn filters_each_select_their_rows() {
    let (dir, _) = fixture();
    let p = dir.path();
    assert_eq!(
        models(p, &["logs", "--model", "openai/"]),
        ["openai/gpt-5"; 2]
    );
    assert_eq!(
        models(p, &["logs", "--model", "zai/glm-5-air"]),
        ["zai/glm-5-air"]
    );
    assert_eq!(models(p, &["logs", "--provider", "local"]), ["local/qwen3"]);
    assert_eq!(models(p, &["logs", "--provider", "zai"]).len(), 4);
    assert_eq!(
        models(p, &["logs", "--errors"]),
        ["zai/glm-5", "openai/gpt-5", "local/qwen3", "zai/glm-5"]
    );
    assert_eq!(
        models(p, &["logs", "--since", "30m"]),
        ["zai/glm-5", "claude-sonnet-4-5"]
    );
    assert_eq!(models(p, &["logs", "--since", "6h"]).len(), 4);
    assert_eq!(models(p, &["logs", "--since", "24h"]).len(), 4);
    assert_eq!(models(p, &["logs", "--since", "7d"]).len(), 8);
}

#[test]
fn filters_combine_and_rows_are_capped_after_filtering() {
    let (dir, _) = fixture();
    let p = dir.path();
    assert_eq!(
        models(
            p,
            &["logs", "--errors", "--provider", "zai", "--since", "7d"]
        ),
        ["zai/glm-5", "zai/glm-5"]
    );
    assert_eq!(
        models(p, &["logs", "--errors", "-n", "2"]),
        ["local/qwen3", "zai/glm-5"]
    );
    assert_eq!(
        models(p, &["logs", "--errors", "--provider", "zai", "-n", "1"]).len(),
        1
    );
}

#[test]
fn since_accepts_a_date() {
    let (dir, _) = fixture();
    assert_eq!(
        models(dir.path(), &["logs", "--since", "2000-01-01"]).len(),
        8
    );
    assert_eq!(
        models(dir.path(), &["logs", "--since", "2999-01-01"]).len(),
        0
    );
    let out = run(dir.path(), &["logs", "--since", "soon"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("bad --since"));
}

#[test]
fn json_is_one_object_per_line_and_nothing_else() {
    let (dir, now) = fixture();
    let out = run(
        dir.path(),
        &["logs", "--json", "--errors", "--provider", "zai"],
    );
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    let rows: Vec<serde_json::Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["status"], "HTTP 500: upstream failed");
    assert_eq!(rows[1]["status"], "HTTP 429: rate limited");
    assert_eq!(rows[1]["model"], "zai/glm-5");
    assert_eq!(rows[1]["route"], "http");
    assert_eq!(rows[1]["tokens_in"], 10);
    assert_eq!(rows[1]["tokens_out"], 5);
    assert_eq!(rows[1]["total_ms"], 900);
    assert_eq!(rows[1]["at"], now - 1200);
    assert_eq!(rows[1]["time"].as_str().unwrap().len(), 19);
    // No matches: empty stdout.
    let none = run(dir.path(), &["logs", "--json", "--model", "nope/"]);
    assert!(none.status.success());
    assert!(none.stdout.is_empty());
}

#[test]
fn no_match_and_empty_log_messages() {
    let (dir, _) = fixture();
    let out = String::from_utf8(run(dir.path(), &["logs", "--model", "nope/"]).stdout).unwrap();
    assert_eq!(out.trim(), "No requests match.");
    let empty = tempfile::tempdir().unwrap();
    let out = String::from_utf8(run(empty.path(), &["logs"]).stdout).unwrap();
    assert!(out.starts_with("No requests logged yet"));
}

#[test]
fn unknown_provider_lists_known_ones() {
    let dir = tempfile::tempdir().unwrap();
    let out = run(dir.path(), &["models", "--provider", "nosuch"]);
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("unknown provider nosuch"), "{err}");
    assert!(
        err.contains("known providers:") && err.contains("openai"),
        "{err}"
    );
    assert!(!err.contains("Sign in"));
}
