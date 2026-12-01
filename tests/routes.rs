#![cfg(unix)]

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_byom");

const CONFIG: &str = r#"{
  "model": "zai/glm-5",
  "background": "zai/glm-5-air",
  "subagent": "ghost/x",
  "aliases": {"opus": "zai/glm-5", "haiku": "kimi/k3"},
  "providers": {"zai": {"api_key": "test-key", "models": ["glm-5", "glm-5-air"]}},
  "fallbacks": {"zai/glm-5": ["zai/glm-5-air", "zai/nope"]}
}"#;

fn home(config: &str, rules: Option<&str>) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("config.json"), config).unwrap();
    if let Some(rules) = rules {
        fs::write(dir.path().join("path-rules.json"), rules).unwrap();
    }
    dir
}

fn byom(home: &Path, args: &[&str]) -> Output {
    Command::new(BIN)
        .args(args)
        .current_dir(home)
        .env_clear()
        .env("BYOM_HOME", home)
        .env("HOME", home)
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn routes_prints_every_section() {
    let h = home(
        CONFIG,
        Some(r#"{"local_only": ["~/vault", "/work/client"]}"#),
    );
    let out = byom(h.path(), &["routes"]);
    let s = text(&out.stdout);
    assert!(out.status.success(), "{s}");
    let order: Vec<usize> = [
        "Roles",
        "Aliases",
        "Fallbacks",
        "Local-only folders",
        "From ",
    ]
    .iter()
    .map(|h| s.find(h).unwrap_or_else(|| panic!("missing {h}: {s}")))
    .collect();
    assert!(order.windows(2).all(|w| w[0] < w[1]), "{s}");
    assert!(s.contains("main        zai/glm-5 (zai) ready"), "{s}");
    assert!(
        s.contains("subagent    ghost/x (ghost) unknown model"),
        "{s}"
    );
    assert!(s.contains("opus        zai/glm-5\n"), "{s}");
    assert!(s.contains("haiku       zai/glm-5-air\n"), "{s}");
    assert!(s.contains("sonnet      zai/glm-5 (auto)"), "{s}");
    assert!(
        s.contains("zai/glm-5 -> zai/glm-5-air -> zai/nope (unknown model)"),
        "{s}"
    );
    assert!(s.contains("~/vault  local models only"), "{s}");
    assert!(s.contains("/work/client  local models only"), "{s}");
    assert!(s.contains("config.json and "), "{s}");
    assert!(s.contains("path-rules.json"), "{s}");
}

#[test]
fn with_nothing_available_unset_slots_say_so() {
    let h = home("{}", None);
    let s = text(&byom(h.path(), &["routes"]).stdout);
    assert_eq!(s.matches("(no model available)").count(), 6, "{s}");
    assert!(s.contains("Fallbacks\n  (none)"), "{s}");
}

const ROSTER: &str = r#"[
  {"id": "zai/glm-5", "provider": "zai", "name": "GLM 5", "listed": true},
  {"id": "zai/glm-5-air", "provider": "zai", "name": "GLM 5 Air", "listed": true}
]"#;

fn with_roster(config: &str) -> tempfile::TempDir {
    let h = home(config, None);
    fs::create_dir_all(h.path().join("cache")).unwrap();
    fs::write(h.path().join("cache/roster.json"), ROSTER).unwrap();
    h
}

#[test]
fn unset_slots_show_what_launch_fills_in() {
    let h = with_roster(r#"{"providers": {"zai": {"api_key": "k"}}}"#);
    let s = text(&byom(h.path(), &["routes"]).stdout);
    assert_eq!(s.matches("(Claude Code default)").count(), 1, "{s}");
    for slot in ["main", "background", "opus", "sonnet", "haiku"] {
        assert!(
            s.lines().any(|l| l.trim_start().starts_with(slot)
                && l.contains("zai/glm-5")
                && l.contains("(auto)")),
            "{slot}: {s}"
        );
    }
    assert!(s.contains("subagent    (Claude Code default)"), "{s}");
}

#[test]
fn an_alias_on_an_unsigned_provider_is_flagged() {
    let h = home(r#"{"aliases": {"haiku": "kimi/k3"}}"#, None);
    let s = text(&byom(h.path(), &["routes"]).stdout);
    assert!(
        s.contains("haiku       kimi/k3 (provider not signed in)"),
        "{s}"
    );
}

#[test]
fn routes_agree_with_the_launch_plan_in_models_json() {
    let h = with_roster(r#"{"providers": {"zai": {"api_key": "k"}}}"#);
    let routes: serde_json::Value =
        serde_json::from_slice(&byom(h.path(), &["routes", "--json"]).stdout).unwrap();
    let models: serde_json::Value =
        serde_json::from_slice(&byom(h.path(), &["models", "--json"]).stdout).unwrap();
    for role in ["main", "background", "subagent"] {
        assert_eq!(
            routes["roles"][role]["model"], models["roles"][role],
            "{role}"
        );
    }
    assert_eq!(
        routes["aliases"]["haiku"]["model"],
        models["roles"]["background"]
    );
}

#[test]
fn routes_json_has_the_documented_shape() {
    let h = home(
        CONFIG,
        Some(r#"{"local_only": ["~/vault", "/work/client"]}"#),
    );
    let out = byom(h.path(), &["routes", "--json"]);
    assert!(out.status.success());
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["roles"]["main"]["status"], "ready");
    assert_eq!(v["roles"]["subagent"]["status"], "unknown model");
    assert_eq!(v["aliases"]["haiku"]["model"], "zai/glm-5-air");
    assert_eq!(v["aliases"]["sonnet"]["auto"], true);
    assert_eq!(
        v["fallbacks"]["zai/glm-5"]["then"][1]["status"],
        "unknown model"
    );
    assert_eq!(v["local_only"][0]["path"], "~/vault");
    assert_eq!(v["local_only"][0]["allowed"], "local models only");
    assert!(v["problems"].as_array().unwrap().len() >= 2);
    assert!(
        v["sources"]["path_rules"]
            .as_str()
            .unwrap()
            .ends_with("path-rules.json")
    );
}

#[test]
fn malformed_path_rules_is_one_line_and_exit_1() {
    let h = home(CONFIG, Some("{\n"));
    let out = byom(h.path(), &["routes"]);
    let s = text(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "{s}");
    assert!(s.contains("Roles") && s.contains("Aliases"), "{s}");
    let bad: Vec<&str> = s.lines().filter(|l| l.contains("fix the file")).collect();
    assert_eq!(bad.len(), 1, "{s}");
    assert!(bad[0].contains("path-rules.json"), "{s}");
    assert!(bad[0].contains("line 2 column 0"), "{s}");
    assert!(bad[0].ends_with("fix the file or remove it"), "{s}");
    let json = byom(h.path(), &["routes", "--json"]);
    assert_eq!(json.status.code(), Some(1));
    let v: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    assert!(
        v["problems"]
            .to_string()
            .contains("fix the file or remove it")
    );
}

#[test]
fn check_paths_explain() {
    let h = home(CONFIG, Some(r#"{"local_only": ["~/vault"]}"#));
    let p = h.path();
    let vault = p.join("vault/x.txt");
    let vault = vault.to_str().unwrap();
    // Without --explain: silent success, exit 2 on refusal.
    let ok = byom(p, &["check-paths", "--model", "ollama/q", vault]);
    assert!(ok.status.success() && ok.stdout.is_empty());
    let no = byom(p, &["check-paths", "--model", "zai/glm-5", vault]);
    assert_eq!(no.status.code(), Some(2));
    assert!(!text(&no.stderr).contains("Rule:"));
    // With --explain.
    let ok = byom(
        p,
        &["check-paths", "--explain", "--model", "ollama/q", vault],
    );
    let s = text(&ok.stdout);
    assert!(ok.status.success());
    assert!(
        s.starts_with(&format!("allowed: ollama/q may read {vault}")),
        "{s}"
    );
    assert!(s.contains("local_only entry ~/vault"), "{s}");
    let open = p.join("open/y.txt");
    let ok = byom(
        p,
        &[
            "check-paths",
            "--explain",
            "--model",
            "zai/glm-5",
            open.to_str().unwrap(),
        ],
    );
    assert!(ok.status.success());
    assert!(text(&ok.stdout).contains("no local_only rule covers it"));
    let no = byom(
        p,
        &["check-paths", "--explain", "--model", "zai/glm-5", vault],
    );
    assert_eq!(no.status.code(), Some(2));
    let e = text(&no.stderr);
    assert!(e.contains("Rule: local_only entry ~/vault"), "{e}");
    assert!(no.stdout.is_empty());
}

#[test]
fn key_command_runs_once_for_the_plan_and_once_for_status() {
    let dir = tempfile::tempdir().unwrap();
    let count = dir.path().join("count");
    let config = format!(
        r#"{{
  "model": "zai/glm-5",
  "aliases": {{"opus": "zai/glm-5"}},
  "providers": {{"zai": {{"api_key": "!echo x >> {}", "models": ["glm-5", "glm-5-air"]}}}},
  "fallbacks": {{"zai/glm-5": ["zai/glm-5-air", "zai/glm-5"]}}
}}"#,
        count.display()
    );
    let h = home(&config, None);
    let out = byom(h.path(), &["routes"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    // One run for the launch plan, one shared by every status line.
    assert_eq!(fs::read_to_string(&count).unwrap().lines().count(), 2);
}

#[test]
fn empty_local_providers_drops_the_providers_clause() {
    let h = home(
        "{}",
        Some(r#"{"local_only": ["/work/client"], "local_providers": []}"#),
    );
    let s = text(&byom(h.path(), &["routes"]).stdout);
    assert!(
        s.contains("/work/client  local models only (loopback)\n"),
        "{s}"
    );
}

#[test]
fn models_hint_does_not_claim_signed_out_after_a_key_is_set() {
    let roster =
        r#"[{"id": "claude-sonnet-5", "provider": "anthropic", "name": "S", "listed": true}]"#;
    for (config, signed_out) in [
        ("{}", true),
        (r#"{"providers": {"zai": {"api_key": "k"}}}"#, false),
    ] {
        let h = home(config, None);
        fs::create_dir_all(h.path().join("cache")).unwrap();
        fs::write(h.path().join("cache/roster.json"), roster).unwrap();
        let s = text(&byom(h.path(), &["models"]).stdout);
        assert_eq!(
            s.contains("No provider is signed in yet"),
            signed_out,
            "{s}"
        );
    }
}

#[test]
fn claude_models_are_not_ready_when_claude_code_is_signed_out() {
    // env_clear leaves no `claude` on PATH, so Claude Code counts as signed out.
    let h = home(
        r#"{"relay": true, "model": "zai/glm-5", "aliases": {"opus": "claude-opus-5-5"},
            "providers": {"zai": {"api_key": "k", "models": ["glm-5"]}}}"#,
        None,
    );
    let out = byom(h.path(), &["routes", "--json"]);
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["roles"]["main"]["status"], "ready", "{v}");
    assert_eq!(
        v["aliases"]["opus"]["status"], "provider not signed in",
        "{v}"
    );
}

#[test]
fn check_paths_refuses_the_codex_proxy_and_what_it_cannot_decide() {
    let h = home(
        r#"{"fallbacks": {"ollama/q": ["zai/glm-5"]}}"#,
        Some(r#"{"local_only": ["~/vault"]}"#),
    );
    let vault = h.path().join("vault");
    fs::create_dir(&vault).unwrap();
    let vault = vault.to_str().unwrap();
    // A loopback proxy that forwards to OpenAI is not local.
    let out = byom(
        h.path(),
        &[
            "check-paths",
            "--model",
            "openai-codex/gpt-5.3-codex",
            vault,
        ],
    );
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    // A local model with a cloud fallback is refused for the fallback.
    let out = byom(h.path(), &["check-paths", "--model", "ollama/q", vault]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        text(&out.stderr).contains("zai/glm-5"),
        "{}",
        text(&out.stderr)
    );
    let out = byom(h.path(), &["check-paths", "--model", "ollama/other", vault]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    // HOME unset: `~/vault` cannot be resolved, so the answer is a refusal, not exit 1.
    let out = Command::new(BIN)
        .args(["check-paths", "--model", "ollama/other", vault])
        .current_dir(h.path())
        .env_clear()
        .env("BYOM_HOME", h.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
}
