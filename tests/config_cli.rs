//! `byom config` and `byom logout`: redaction, model validation, discovery.
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_byom");
const KEY: &str = "sk-abcdefghijklmnop1234";
const SEED: &str = r#"{
  "model": "zai/glm-5",
  "providers": {
    "zai": { "api_key": "sk-abcdefghijklmnop1234", "models": ["glm-5", "glm-5-air"] },
    "short": { "api_key": "tiny", "base_url": "http://127.0.0.1:9", "protocol": "openai-chat" },
    "envy": { "api_key": "$ENVY_KEY", "base_url": "http://127.0.0.1:9", "protocol": "openai-chat" },
    "cmd": { "api_key": "!pass show cmd", "base_url": "http://127.0.0.1:9", "protocol": "openai-chat" }
  }
}
"#;

fn home(seed: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    fs::write(&path, seed).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn byom(home: &Path, args: &[&str]) -> Output {
    Command::new(BIN)
        .env_clear()
        .env("BYOM_HOME", home)
        .env("HOME", home)
        .args(args)
        .output()
        .unwrap()
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}
fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn get_redacts_secrets_and_reveal_prints_them() {
    let h = home(SEED);
    let o = byom(h.path(), &["config", "get", "providers.zai.api_key"]);
    assert!(o.status.success());
    assert_eq!(out(&o).trim(), "sk-…1234");
    let o = byom(h.path(), &["config", "get", "providers.short.api_key"]);
    assert_eq!(out(&o).trim(), "(set)");
    let o = byom(h.path(), &["config", "get", "providers.envy.api_key"]);
    assert_eq!(out(&o).trim(), "$ENVY_KEY");
    let o = byom(h.path(), &["config", "get", "providers.cmd.api_key"]);
    assert_eq!(out(&o).trim(), "!pass show cmd");
    let o = byom(h.path(), &["config", "get", "providers"]);
    assert!(!out(&o).contains(KEY));
    assert!(out(&o).contains("sk-…1234"));
    let o = byom(h.path(), &["config", "get", "providers.zai", "--reveal"]);
    assert!(out(&o).contains(KEY));
    let o = byom(
        h.path(),
        &["config", "get", "--reveal", "providers.zai.api_key"],
    );
    assert_eq!(out(&o).trim(), KEY);
}

#[test]
fn set_does_not_echo_secrets() {
    let h = home("{}");
    let o = byom(h.path(), &["config", "set", "providers.zai.api_key", KEY]);
    assert!(o.status.success());
    assert!(!out(&o).contains(KEY) && !err(&o).contains(KEY));
    assert_eq!(out(&o).trim(), "providers.zai.api_key = sk-…1234");
    assert!(
        fs::read_to_string(h.path().join("config.json"))
            .unwrap()
            .contains(KEY)
    );
    let o = byom(
        h.path(),
        &["config", "set", "providers.zai.api_key", "$ZAI_KEY"],
    );
    assert_eq!(out(&o).trim(), "providers.zai.api_key = $ZAI_KEY");
}

#[test]
fn bad_model_is_refused_and_config_is_untouched() {
    let h = home(SEED);
    let before = fs::read(h.path().join("config.json")).unwrap();
    for args in [
        vec!["config", "set", "model", "bogus/zzz"],
        vec!["config", "set", "background", "bogus/zzz"],
        vec!["config", "set", "subagent", "nonsense"],
        vec!["config", "set", "aliases.opus", "anything"],
        vec![
            "config",
            "set",
            "fallbacks.zai/glm-5",
            "zai/glm-5-air,bogus/zzz",
        ],
        vec!["config", "set", "fallbacks.bogus/zzz", "zai/glm-5"],
    ] {
        let o = byom(h.path(), &args);
        assert_eq!(o.status.code(), Some(1), "{args:?}");
        assert!(
            err(&o).contains("bogus/zzz")
                || err(&o).contains("anything")
                || err(&o).contains("nonsense")
        );
        assert!(out(&o).is_empty());
        assert_eq!(
            fs::read(h.path().join("config.json")).unwrap(),
            before,
            "{args:?}"
        );
    }
}

#[test]
fn bad_model_error_suggests_up_to_three_close_ids() {
    let h = home(SEED);
    let o = byom(h.path(), &["config", "set", "model", "glm-6"]);
    assert_eq!(o.status.code(), Some(1));
    let e = err(&o);
    assert!(e.contains("\"glm-6\""), "{e}");
    assert!(e.contains("Did you mean: zai/glm-5"), "{e}");
    let list = e
        .split("Did you mean: ")
        .nth(1)
        .unwrap()
        .lines()
        .next()
        .unwrap();
    assert!(list.split(", ").count() <= 3);
}

#[test]
fn force_writes_a_bad_model_with_a_warning() {
    let h = home(SEED);
    let o = byom(
        h.path(),
        &["config", "set", "model", "bogus/zzz", "--force"],
    );
    assert!(o.status.success(), "{}", err(&o));
    assert!(err(&o).contains("warning"));
    let o = byom(h.path(), &["config", "get", "model"]);
    assert_eq!(out(&o).trim(), "bogus/zzz");
}

#[test]
fn known_and_configured_models_pass() {
    let h = home(SEED);
    for (key, value) in [
        ("model", "zai/glm-5-air"),
        ("subagent", "zai/glm-5"),
        ("aliases.haiku", "short/whatever"),
        ("fallbacks.zai/glm-5", "zai/glm-5-air, short/x"),
        ("model", ""),
    ] {
        let o = byom(h.path(), &["config", "set", key, value]);
        assert!(o.status.success(), "{key}={value}: {}", err(&o));
    }
}

#[test]
fn unset_get_is_empty_on_stdout_and_unknown_lists_keys() {
    let h = home("{}");
    for key in [
        "model",
        "fallbacks.zai/glm-5",
        "providers.zai.api_key",
        "aliases.opus",
    ] {
        let o = byom(h.path(), &["config", "get", key]);
        assert_eq!(o.status.code(), Some(0), "{key}");
        assert!(out(&o).is_empty(), "{key}");
        assert_eq!(err(&o).trim(), "(unset)", "{key}");
    }
    let o = byom(h.path(), &["config", "get", "nope"]);
    assert_eq!(o.status.code(), Some(1));
    let e = err(&o);
    assert!(
        e.contains("\"nope\"") && e.contains("background") && e.contains("providers"),
        "{e}"
    );
}

#[test]
fn keys_lists_settings_with_redacted_values() {
    let h = home(SEED);
    let o = byom(h.path(), &["config", "keys"]);
    assert!(o.status.success());
    let s = out(&o);
    assert!(!s.contains(KEY));
    for key in [
        "model",
        "background",
        "subagent",
        "aliases.opus",
        "relay",
        "teams",
        "fallbacks.<model>",
    ] {
        assert!(s.contains(key), "{key}\n{s}");
    }
    let line = s
        .lines()
        .find(|l| l.starts_with("providers.zai.api_key"))
        .unwrap();
    assert!(line.contains("sk-…1234"), "{line}");
    let line = s.lines().find(|l| l.starts_with("model ")).unwrap();
    assert!(line.contains("zai/glm-5"));
}

#[test]
fn help_documents_key_and_value() {
    let h = home("{}");
    for sub in ["get", "set", "unset"] {
        let o = byom(h.path(), &["config", sub, "--help"]);
        assert!(out(&o).contains("Setting path"), "{sub}");
    }
    let o = byom(h.path(), &["config", "set", "--help"]);
    assert!(out(&o).contains("fallbacks.zai/glm-5") && out(&o).contains("New value"));
    let o = byom(h.path(), &["logout", "--help"]);
    assert!(out(&o).contains("Provider ID"));
}

#[test]
fn logout_unknown_provider_lists_providers() {
    let h = home("{}");
    let o = byom(h.path(), &["logout", "nosuch"]);
    assert_eq!(o.status.code(), Some(1));
    let e = err(&o);
    assert!(
        e.contains("unknown provider \"nosuch\". Providers: ") && e.contains("zai"),
        "{e}"
    );
    let o = byom(h.path(), &["logout", "zai"]);
    assert!(o.status.success());
    assert!(out(&o).contains("No saved sign-in for zai."));
}

#[test]
fn logout_clears_sign_in_when_config_is_malformed() {
    let h = home("{bad");
    let auth = h.path().join("auth.json");
    fs::write(&auth, r#"{"zai": {"token": "t"}}"#).unwrap();
    fs::set_permissions(&auth, fs::Permissions::from_mode(0o600)).unwrap();
    let o = byom(h.path(), &["logout", "zai"]);
    assert!(
        out(&o).contains("Signed out of zai."),
        "{}{}",
        out(&o),
        err(&o)
    );
    assert!(!fs::read_to_string(&auth).unwrap().contains("zai"));
}

#[test]
fn keys_lines_fit_80_columns_with_long_values() {
    let seed = r#"{"providers": {"cmd": {"api_key": "!pass show some/very/long/path/to/a/secret/entry --with --flags --and-more-arguments-here", "base_url": "http://127.0.0.1:9", "protocol": "openai-chat"}}}"#;
    let h = home(seed);
    let o = byom(h.path(), &["config", "keys"]);
    assert!(o.status.success());
    for line in out(&o).lines() {
        assert!(
            line.chars().count() < 80,
            "{} cols: {line}",
            line.chars().count()
        );
    }
    let o = byom(h.path(), &["config", "get", "providers.cmd.api_key"]);
    assert!(out(&o).contains("--and-more-arguments-here"));
    let o = byom(h.path(), &["config", "keys"]);
    assert!(out(&o).contains("providers.cmd.api_key  !pass"));
}

#[test]
fn empty_roster_refusal_hints_at_provider_prefix() {
    let h = home("{}");
    let o = byom(h.path(), &["config", "set", "model", "glm-5"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(
        err(&o).contains("byom has no model list yet; run `byom models --refresh`"),
        "{}",
        err(&o)
    );
}

const ROSTER: &str = r#"[
  {"id": "zai/glm-5", "provider": "zai", "name": "GLM 5", "listed": true},
  {"id": "claude-sonnet-4-5", "provider": "anthropic", "name": "Sonnet 4.5", "listed": true}
]"#;

fn with_roster(seed: &str) -> tempfile::TempDir {
    let h = home(seed);
    fs::create_dir_all(h.path().join("cache")).unwrap();
    fs::write(h.path().join("cache/roster.json"), ROSTER).unwrap();
    h
}

fn refused(h: &Path, key: &str, value: &str) -> String {
    let before = fs::read(h.join("config.json")).unwrap();
    let o = byom(h, &["config", "set", key, value]);
    assert_eq!(o.status.code(), Some(1), "{key}={value}: {}", out(&o));
    assert_eq!(fs::read(h.join("config.json")).unwrap(), before);
    err(&o)
}

#[test]
fn built_in_provider_prefix_alone_is_not_enough() {
    let h = with_roster(SEED);
    let e = refused(h.path(), "model", "groq/llama-typo");
    assert!(
        e.contains("\"groq/llama-typo\"") && e.contains("not set up"),
        "{e}"
    );
    assert!(e.contains("byom models --refresh"), "{e}");
    assert!(e.contains("configured provider"), "{e}");
}

#[test]
fn a_configured_provider_with_a_list_refuses_a_name_outside_it() {
    let h = with_roster(SEED);
    let e = refused(h.path(), "model", "zai/glm-typo");
    assert!(e.contains("no model \"glm-typo\""), "{e}");
    assert!(e.contains("Did you mean: zai/glm-5"), "{e}");
}

#[test]
fn bare_claude_ids_need_the_relay_and_a_roster_match() {
    let h = with_roster(SEED);
    let e = refused(h.path(), "model", "claude-sonnet-4-5");
    assert!(e.contains("relay"), "{e}");
    let relay = SEED.replacen('{', "{\"relay\": true,", 1);
    let h = with_roster(&relay);
    let e = refused(h.path(), "model", "claude-sonet-4-5");
    assert!(e.contains("no model \"claude-sonet-4-5\""), "{e}");
    assert!(e.contains("Did you mean: claude-sonnet-4-5"), "{e}");
    let o = byom(h.path(), &["config", "set", "model", "claude-sonnet-4-5"]);
    assert!(o.status.success(), "{}", err(&o));
}
