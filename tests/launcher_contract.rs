#![cfg(unix)]

use std::fs;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_byom");

/// A port free at startup, shared by every launcher in this test binary.
fn port() -> u16 {
    static PORT: std::sync::OnceLock<u16> = std::sync::OnceLock::new();
    *PORT.get_or_init(|| {
        TcpListener::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    })
}

struct OwnedChild(Child);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn command(home: &std::path::Path, bin: &std::path::Path) -> Command {
    let mut command = Command::new(BIN);
    command
        .env_clear()
        .env("BYOM_HOME", home)
        .env("HOME", home)
        .env("PATH", bin)
        .env("BYOM_PORT", port().to_string());
    command
}

#[test]
fn help_and_unconfigured_status_are_local_and_safe() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("absent");
    let output = command(&home, temp.path()).arg("--help").output().unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("run"));
    let output = command(&home, temp.path()).arg("status").output().unwrap();
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("byom is not running. Start a session with: byom")
    );
    assert!(!home.exists());
}

// All shared-port scenarios live in one test so they cannot race each other.
#[tokio::test]
async fn launcher_process_contract() {
    const PORT: fn() -> u16 = port;
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("state");
    let bin = temp.path().join("bin");
    fs::create_dir(&home).unwrap();
    fs::create_dir(&bin).unwrap();
    let fake = bin.join("claude");
    fs::write(&fake, r##"#!/bin/sh
if [ "$1" = auth ]; then
  printf '{"loggedIn":%s,"authMethod":"claude.ai","apiProvider":"firstParty"}\n' "${FAKE_CLAUDE_SIGNED_IN:-false}"
  exit 0
fi
printf 'arg=<%s>\n' "$@"
printf 'headers=%s\n' "$ANTHROPIC_CUSTOM_HEADERS"
printf 'bedrock=%s\nvertex=%s\nfoundry=%s\nopenai=%s\neditor=%s\npath=%s\n' "${CLAUDE_CODE_USE_BEDROCK-unset}" "${CLAUDE_CODE_USE_VERTEX-unset}" "${CLAUDE_CODE_USE_FOUNDRY-unset}" "${OPENAI_API_KEY-unset}" "$EDITOR" "$PATH"
printf 'connectors=%s\n' "$ENABLE_CLAUDEAI_MCP_SERVERS"
printf 'base=%s\ntoken=%s\nmodel=%s\nopus=%s\nsonnet=%s\nhaiku=%s\ntraffic=%s\napi=%s\n' "$ANTHROPIC_BASE_URL" "$ANTHROPIC_AUTH_TOKEN" "$ANTHROPIC_MODEL" "$ANTHROPIC_DEFAULT_OPUS_MODEL" "$ANTHROPIC_DEFAULT_SONNET_MODEL" "$ANTHROPIC_DEFAULT_HAIKU_MODEL" "$CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC" "${ANTHROPIC_API_KEY-unset}"
"##).unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o700)).unwrap();
    let catalog = r#"[{"slug":"configured-model","display_name":"","description":"","context_window":0,"effort_levels":[],"default_effort":null,"listed":true}]"#;
    fs::create_dir_all(home.join("cache")).unwrap();
    fs::write(home.join("cache/models.json"), catalog).unwrap();
    // An existing roster keeps launches from refreshing over the network.
    fs::write(home.join("cache/roster.json"), "[]").unwrap();
    let upstream = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    upstream.set_nonblocking(true).unwrap();
    fs::write(
        home.join("config.json"),
        serde_json::json!({
            "model": "configured-model",
            "relay": true,
            "upstream_base_url": format!("http://{}/v1", upstream.local_addr().unwrap())
        })
        .to_string(),
    )
    .unwrap();

    // Start the bridge ourselves, never a detached launcher-owned daemon.
    let mut bridge = OwnedChild(
        command(&home, &bin)
            .args(["bridge", "--port", &PORT().to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(300))
        .build()
        .unwrap();
    let url = format!("http://127.0.0.1:{}/health", PORT());
    let deadline = Instant::now() + Duration::from_secs(5);
    let key = loop {
        assert!(
            bridge.0.try_wait().unwrap().is_none(),
            "owned bridge exited before readiness"
        );
        if let Ok(key) = fs::read_to_string(home.join("bridge.key"))
            && let Ok(response) = client.get(&url).bearer_auth(key.trim()).send().await
            && response.status() == 200
        {
            break key.trim().to_owned();
        }
        assert!(
            Instant::now() < deadline,
            "owned bridge readiness timed out"
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    };
    assert_eq!(client.get(&url).send().await.unwrap().status(), 401);
    assert_eq!(
        client
            .get(&url)
            .bearer_auth("wrong-key")
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let status = command(&home, &bin).arg("status").output().unwrap();
    assert!(status.status.success(), "{status:?}");
    assert!(String::from_utf8_lossy(&status.stdout).contains("ready"));

    let mut runs = Vec::new();
    for model in [None, Some("model-one"), Some("model-two")] {
        let mut launch = command(&home, &bin);
        launch.arg("run");
        if let Some(model) = model {
            launch.arg(model);
        }
        launch
            .args(["--", "--print", "two words", "", "--model=forwarded"])
            .env("ANTHROPIC_API_KEY", "must-be-removed")
            .env("ANTHROPIC_MODEL", "must-be-overridden")
            .env("CLAUDE_CODE_USE_BEDROCK", "1")
            .env("CLAUDE_CODE_USE_VERTEX", "1")
            .env("CLAUDE_CODE_USE_FOUNDRY", "1")
            .env("OPENAI_API_KEY", "synthetic-unused")
            .env("EDITOR", "synthetic-editor")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        runs.push((
            model.unwrap_or("configured-model"),
            OwnedChild(launch.spawn().unwrap()),
        ));
    }
    for (model, mut child) in runs {
        // wait_with_output consumes Child; keep ownership guarded until it exits.
        let deadline = Instant::now() + Duration::from_secs(5);
        while child.0.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "fake Claude timed out");
            std::thread::sleep(Duration::from_millis(20));
        }
        use std::io::Read;
        let mut stdout = String::new();
        child
            .0
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut stdout)
            .unwrap();
        assert!(child.0.wait().unwrap().success());
        let mut lines = stdout.lines();
        assert_eq!(lines.next(), Some("arg=<--settings>"), "{stdout}");
        let settings = lines.next().unwrap();
        assert!(
            settings.contains("modelPicker")
                && settings.contains(model)
                && settings.contains(r#""teammateMode":"in-process""#),
            "{settings}"
        );
        assert!(
            stdout.contains("arg=<--print>\narg=<two words>\narg=<>\narg=<--model=forwarded>\n"),
            "{stdout}"
        );
        for line in [
            format!("base=http://127.0.0.1:{}", PORT()),
            format!("token={key}"),
            format!("headers=x-byom-key: {key}"),
            format!("model=openai/{model}"),
            format!("opus=openai/{model}"),
            format!("sonnet=openai/{model}"),
            format!("haiku=openai/{model}"),
            "traffic=1".into(),
            "connectors=false".into(),
            "api=unset".into(),
            "bedrock=unset".into(),
            "vertex=unset".into(),
            "foundry=unset".into(),
            "openai=unset".into(),
            "editor=synthetic-editor".into(),
            format!("path={}", bin.display()),
        ] {
            assert!(
                stdout.lines().any(|actual| actual == line),
                "missing {line:?}: {stdout}"
            );
        }
    }
    for (args, expected) in [
        (vec!["run"], "openai/configured-model"),
        (vec!["--resume", "saved-session"], "openai/configured-model"),
        (vec!["run", "--", "--continue"], "openai/configured-model"),
        (
            vec!["run", "chosen-model", "--resume", "saved-session"],
            "openai/chosen-model",
        ),
        (
            vec!["--resume", "saved-session", "--model", "explicit-model"],
            "explicit-model",
        ),
        (
            vec!["--continue", "--model=explicit-model"],
            "explicit-model",
        ),
        (
            vec!["run", "--", "--", "--", "--model=prompt-text"],
            "openai/configured-model",
        ),
    ] {
        let output = command(&home, &bin).args(&args).output().unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let child_args: Vec<_> = stdout
            .lines()
            .filter_map(|line| line.strip_prefix("arg=<").and_then(|s| s.strip_suffix('>')))
            .collect();
        let options: Vec<_> = child_args
            .iter()
            .copied()
            .take_while(|arg| *arg != "--")
            .collect();
        let models: Vec<_> = options
            .iter()
            .enumerate()
            .filter_map(|(i, arg)| {
                if *arg == "--model" {
                    Some(options[i + 1])
                } else {
                    arg.strip_prefix("--model=")
                }
            })
            .collect();
        assert_eq!(models, vec![expected], "{args:?}: {stdout}");
    }
    // Signed in to Claude: Claude Code keeps its credential and Claude defaults.
    let relay = command(&home, &bin)
        .args(["run", "--", "--resume", "saved-session", "--print", "x"])
        .env("FAKE_CLAUDE_SIGNED_IN", "true")
        .env("ANTHROPIC_API_KEY", "user-anthropic-key")
        .env("CLAUDE_CODE_USE_BEDROCK", "1")
        .output()
        .unwrap();
    assert!(relay.status.success(), "{relay:?}");
    let stdout = String::from_utf8_lossy(&relay.stdout);
    assert!(
        stdout.contains(r#""replaceBuiltInOptions":false"#),
        "{stdout}"
    );
    for line in [
        "token=".to_owned(),
        format!("headers=x-byom-key: {key}"),
        // The configured main model applies; unset slots keep Claude's defaults.
        "model=openai/configured-model".into(),
        "opus=".into(),
        "haiku=".into(),
        "traffic=".into(),
        "connectors=".into(),
        "api=user-anthropic-key".into(),
        "bedrock=unset".into(),
    ] {
        assert!(
            stdout.lines().any(|actual| actual == line),
            "missing {line:?}: {stdout}"
        );
    }
    assert!(
        String::from_utf8_lossy(&relay.stderr).contains("relay"),
        "first relay run explains the relay"
    );

    fs::write(home.join("config.json"), r#"{"relay":true}"#).unwrap();
    let native = command(&home, &bin)
        .args(["--resume", "saved-session"])
        .env("FAKE_CLAUDE_SIGNED_IN", "true")
        .output()
        .unwrap();
    assert!(native.status.success(), "{native:?}");
    let stdout = String::from_utf8_lossy(&native.stdout);
    assert!(!stdout.contains("arg=<--model"), "{stdout}");
    assert!(stdout.lines().any(|line| line == "model="), "{stdout}");

    let wrong_home = temp.path().join("wrong-state");
    fs::create_dir(&wrong_home).unwrap();
    fs::write(wrong_home.join("bridge.key"), "b".repeat(64)).unwrap();
    fs::create_dir_all(wrong_home.join("cache")).unwrap();
    fs::write(wrong_home.join("cache/models.json"), catalog).unwrap();
    fs::set_permissions(
        wrong_home.join("bridge.key"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    let status = command(&wrong_home, &bin).arg("status").output().unwrap();
    assert!(!status.status.success());
    let rejected = command(&wrong_home, &bin)
        .args(["run", "rejected-model"])
        .output()
        .unwrap();
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("refusing to launch Claude"));
    assert!(
        rejected.stdout.is_empty(),
        "fake Claude must not run without authenticated readiness"
    );
    assert_eq!(
        upstream.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "launch/readiness must not contact the configured upstream"
    );
}

/// An empty PATH directory (no claude) and a home with a provider on a closed port.
fn seeded(temp: &std::path::Path, closed: u16) -> std::path::PathBuf {
    let home = temp.join("state");
    fs::create_dir_all(&home).unwrap();
    fs::write(
        home.join("config.json"),
        serde_json::json!({
            "providers": {"zai": {"base_url": format!("http://127.0.0.1:{closed}"), "api_key": "sk-test"}}
        })
        .to_string(),
    )
    .unwrap();
    home
}

fn closed_port() -> u16 {
    TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

#[test]
fn doctor_json_is_one_object_and_exits_like_text() {
    let temp = tempfile::tempdir().unwrap();
    let home = seeded(temp.path(), closed_port());
    let output = command(&home, temp.path())
        .args(["doctor", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let view: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(view["ok"], false);
    let checks = view["checks"].as_array().unwrap();
    let zai = checks.iter().find(|c| c["name"] == "zai").unwrap();
    assert_eq!(zai["group"], "Providers");
    assert_eq!(zai["status"], "fail");
    assert!(zai["detail"].as_str().unwrap().contains("not reachable at"));
    assert!(zai["fix"].is_string());
    assert!(view["summary"]["failed"].as_u64().unwrap() >= 1);

    let text = command(&home, temp.path()).arg("doctor").output().unwrap();
    assert_eq!(text.status.code(), Some(1));
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.contains("\nProviders\n"));
    assert!(text.contains("fix: "));
    assert!(text.contains(" failed\n"));
    // A key was tried, so this is not a first run.
    assert!(!text.contains("No provider is set up yet"));
}

#[test]
fn doctor_on_an_empty_home_says_what_to_do_first() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("state");
    let output = command(&home, temp.path()).arg("doctor").output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.starts_with("No provider is set up yet. Next:\n  1. byom login"));
    assert!(text.contains("2. byom "));
}

#[test]
fn status_json_when_not_running() {
    let temp = tempfile::tempdir().unwrap();
    let home = seeded(temp.path(), closed_port());
    let output = command(&home, temp.path())
        .args(["status", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let view: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(view["running"], false);
    assert!(view["port"].is_u64());
    assert!(view["pid"].is_null());
    assert_eq!(view["recent_requests"], 0);
    let zai = view["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "zai")
        .unwrap();
    assert_eq!(zai["ready"], true);
    assert!(zai["capped_until"].is_null());
    assert!(zai["last_error"].is_null());
}

#[test]
fn models_with_no_provider_ends_with_a_login_hint() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("state");
    fs::create_dir_all(home.join("cache")).unwrap();
    // A non-empty cached roster keeps `models` from refreshing over the network.
    fs::write(
        home.join("cache/roster.json"),
        r#"[{"id":"zai/glm-5","provider":"zai","name":"GLM 5","listed":true}]"#,
    )
    .unwrap();
    let output = command(&home, temp.path()).arg("models").output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("zai/glm-5"), "{text}");
    assert!(
        text.trim_end()
            .ends_with("No provider is signed in yet. Run `byom login` to add one."),
        "{text}"
    );
}
