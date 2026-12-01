//! `byom doctor`: check everything a session depends on and say how to fix what fails.
use anyhow::Result;
use serde_json::{Value, json};

use crate::providers::Auth;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Ok,
    Note,
    Fail,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::Note => "note",
            Status::Fail => "fail",
        }
    }
}

struct Check {
    group: &'static str,
    name: String,
    status: Status,
    detail: String,
    fix: Option<String>,
}

#[derive(Default)]
struct Report {
    checks: Vec<Check>,
}

impl Report {
    fn add(&mut self, group: &'static str, status: Status, name: &str, detail: &str, fix: &str) {
        self.checks.push(Check {
            group,
            name: name.to_owned(),
            status,
            detail: detail.to_owned(),
            fix: (!fix.is_empty()).then(|| fix.to_owned()),
        });
    }

    fn ok(&mut self, group: &'static str, name: &str, detail: &str) {
        self.add(group, Status::Ok, name, detail, "");
    }

    fn note(&mut self, group: &'static str, name: &str, detail: &str) {
        self.add(group, Status::Note, name, detail, "");
    }

    fn fail(&mut self, group: &'static str, name: &str, detail: &str, fix: &str) {
        self.add(group, Status::Fail, name, detail, fix);
    }

    fn count(&self, status: Status) -> usize {
        self.checks.iter().filter(|c| c.status == status).count()
    }

    fn json(&self) -> Value {
        let (ok, notes, failed) = (
            self.count(Status::Ok),
            self.count(Status::Note),
            self.count(Status::Fail),
        );
        json!({
            "ok": failed == 0,
            "checks": self.checks.iter().map(|c| json!({
                "group": c.group,
                "name": c.name,
                "status": c.status.as_str(),
                "detail": c.detail,
                "fix": c.fix,
            })).collect::<Vec<_>>(),
            "summary": {"ok": ok, "notes": notes, "failed": failed},
        })
    }

    fn print(&self, first_run: bool) {
        if first_run {
            println!("No provider is set up yet. Next:");
            println!("  1. byom login    sign in to a provider or save an API key");
            println!("  2. byom          start a session");
            println!();
        }
        let mut group = "";
        for check in &self.checks {
            if check.group != group {
                if !group.is_empty() {
                    println!();
                }
                println!("{}", check.group);
                group = check.group;
            }
            let mark = match check.status {
                Status::Ok => "ok  ",
                Status::Note => "--  ",
                Status::Fail => "FAIL",
            };
            if check.detail.is_empty() {
                println!("  {mark} {}", check.name);
            } else {
                println!("  {mark} {}: {}", check.name, check.detail);
            }
            if let Some(fix) = &check.fix {
                println!("       fix: {fix}");
            }
        }
        println!(
            "\n{} ok, {} notes, {} failed",
            self.count(Status::Ok),
            self.count(Status::Note),
            self.count(Status::Fail)
        );
    }
}

/// What a provider's model list URL answered.
#[derive(Debug, PartialEq, Eq)]
enum Reach {
    Up,
    /// HTTP 401 or 403.
    Rejected(u16),
    /// HTTP 5xx.
    ServerError(u16),
    /// No HTTP answer; the reason is short.
    Down(&'static str),
}

async fn probe(client: &reqwest::Client, url: &str, key: Option<&str>) -> Reach {
    let mut request = client.get(url);
    if let Some(key) = key {
        request = request.bearer_auth(key).header("x-api-key", key);
    }
    match request.send().await {
        Ok(response) => match response.status().as_u16() {
            code @ (401 | 403) => Reach::Rejected(code),
            code if code >= 500 => Reach::ServerError(code),
            _ => Reach::Up,
        },
        Err(e) if e.is_timeout() => Reach::Down("timed out"),
        Err(_) => Reach::Down("connection failed"),
    }
}

/// The check a keyed provider's reachability produces: status, detail and fix.
fn keyed_result(
    id: &str,
    status: &str,
    url: &str,
    reach: &Reach,
    key_ref: &str,
) -> (Status, String, String) {
    match reach {
        Reach::Up => (Status::Ok, format!("{status}; reachable"), String::new()),
        Reach::Rejected(code) => (
            Status::Fail,
            format!("key rejected (HTTP {code}) by {url}"),
            if let Some(var) = key_ref.strip_prefix('$') {
                format!("update ${var}")
            } else if key_ref.starts_with('!') {
                format!("update the command in providers.{id}.api_key")
            } else if !key_ref.is_empty() {
                format!("byom config set providers.{id}.api_key <new key>")
            } else {
                format!("byom login {id}")
            },
        ),
        Reach::ServerError(code) => (
            Status::Fail,
            format!("provider error (HTTP {code}) from {url}"),
            "wait and run byom doctor again; check the provider's status page".into(),
        ),
        Reach::Down(why) => (
            Status::Fail,
            format!("not reachable at {url} ({why})"),
            format!(
                "check your network; to change the address: byom config set providers.{id}.base_url <url>"
            ),
        ),
    }
}

const CLAUDE: &str = "Claude Code";
const CONFIG: &str = "Config";
const BRIDGE: &str = "Bridge";
const PROVIDERS: &str = "Providers";
const PATH_RULES: &str = "Path rules";

pub async fn run(json: bool) -> Result<()> {
    let mut report = Report::default();

    let version = std::process::Command::new("claude")
        .arg("--version")
        .output();
    match version {
        Ok(out) if out.status.success() => {
            let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            report.ok(CLAUDE, "Installed", &text);
        }
        _ => report.fail(
            CLAUDE,
            "Installed",
            "`claude` not found on PATH",
            "install Claude Code from https://claude.com/claude-code",
        ),
    }

    let claude = crate::launch::claude_signed_in();
    let loaded = crate::config::load();
    let config = loaded.as_ref().cloned().unwrap_or_default();

    match (config.relay, claude) {
        (true, true) => report.ok(
            CLAUDE,
            "Claude relay",
            "on; Claude models use Claude Code's own sign-in",
        ),
        (true, false) => report.note(
            CLAUDE,
            "Claude relay",
            "inactive; Claude Code is not signed in (`claude auth login` to add Claude models)",
        ),
        (false, _) => report.note(CLAUDE, "Claude relay", "off in config"),
    }

    match &loaded {
        Ok(_) => {
            let path = crate::store::config_path()?;
            let shown = if path.exists() {
                path.display().to_string()
            } else {
                format!("{} (not created; defaults)", path.display())
            };
            report.ok(CONFIG, "File", &shown);
        }
        Err(e) => {
            report.fail(
                CONFIG,
                "File",
                &format!("{e:#}"),
                "correct the JSON in the file `byom config path` prints, or move it aside and run `byom config`",
            );
        }
    }

    match crate::launch::bridge_version().await {
        Some(v) if v == env!("CARGO_PKG_VERSION") => {
            report.ok(BRIDGE, "Bridge", &format!("running {v}"))
        }
        Some(v) => report.note(
            BRIDGE,
            "Bridge",
            &format!(
                "running {v}; the next `byom run` replaces it with {}",
                env!("CARGO_PKG_VERSION")
            ),
        ),
        None => report.note(BRIDGE, "Bridge", "not running; start a session with `byom`"),
    }

    let client = crate::catalog::client(8)?;
    let (usable, attempted) = check_providers(&mut report, &config, &client, claude).await;
    if usable > 0 {
        report.ok(PROVIDERS, "Usable providers", &usable.to_string());
    } else {
        report.fail(
            PROVIDERS,
            "Usable providers",
            "0",
            "byom login (sign in or save an API key)",
        );
    }

    for (model, outcome) in &crate::roster::capped(&crate::roster::log_entries()) {
        let short: String = outcome.chars().take(100).collect();
        report.note(PROVIDERS, &format!("{model} limited recently"), &short);
    }

    check_path_rules(&mut report);

    let failed = report.count(Status::Fail);
    if json {
        println!("{}", serde_json::to_string_pretty(&report.json())?);
        if failed > 0 {
            std::process::exit(1);
        }
        return Ok(());
    }
    report.print(usable == 0 && attempted == 0);
    if failed > 0 {
        std::process::exit(1);
    }
    Ok(())
}

fn check_path_rules(report: &mut Report) {
    let path = match crate::pathrules::rules_path() {
        Ok(path) => path,
        Err(_) => return,
    };
    if !path.exists() {
        return;
    }
    match crate::pathrules::load() {
        Ok(rules) => report.ok(
            PATH_RULES,
            "path-rules.json",
            &format!(
                "{} local-only folder{}",
                rules.local_only.len(),
                if rules.local_only.len() == 1 { "" } else { "s" }
            ),
        ),
        Err(e) => report.fail(
            PATH_RULES,
            "path-rules.json",
            &format!("{e:#}"),
            &format!(
                "edit {}: valid JSON, local_only folders absolute or starting with ~/",
                path.display()
            ),
        ),
    }
}

/// Checks every provider; returns how many are usable and how many had a sign-in or key to try.
async fn check_providers(
    report: &mut Report,
    config: &crate::config::Config,
    client: &reqwest::Client,
    claude: bool,
) -> (usize, usize) {
    let (mut usable, mut attempted) = (0, 0);
    let mut auth_file_failed = false;
    for provider in crate::providers::all(config) {
        let id = provider.id.as_str();
        let status = crate::accounts::status(config, &provider, claude);
        match provider.auth {
            Auth::ChatGpt => {
                if crate::store::auth::get(id).ok().flatten().is_none() {
                    report.note(PROVIDERS, id, "not signed in (`byom login openai`)");
                    continue;
                }
                attempted += 1;
                match crate::auth::access_token().await {
                    Ok(_) => {
                        usable += 1;
                        report.ok(PROVIDERS, id, "ChatGPT sign-in valid")
                    }
                    Err(e) => report.fail(PROVIDERS, id, &format!("{e:#}"), "byom login openai"),
                }
            }
            Auth::ClaudeCode => {
                if claude && config.relay {
                    usable += 1;
                    attempted += 1;
                }
            }
            Auth::ApiKey if id == crate::codexproxy::ID => {
                use crate::codexproxy::{Probe, guide, probe};
                let base = provider.base_url.trim_end_matches('/');
                let key = match crate::providers::api_key(config, &provider) {
                    Ok(Some(key)) => key,
                    // Quiet until set up, unless the proxy is already running without a key.
                    Ok(None) => {
                        if probe(client, &provider, None).await == Probe::KeyRejected {
                            report.note(
                                PROVIDERS,
                                id,
                                &format!(
                                    "CLIProxyAPI is running at {base}; byom has no client key (`byom login {id}`)"
                                ),
                            );
                        }
                        continue;
                    }
                    Err(e) => {
                        report.fail(
                            PROVIDERS,
                            id,
                            &format!("{e:#}"),
                            &format!("byom login {id}"),
                        );
                        continue;
                    }
                };
                attempted += 1;
                let state = probe(client, &provider, Some(&key)).await;
                let headline = |text: String| text.lines().next().unwrap_or_default().to_owned();
                match &state {
                    Probe::Serving(models) if !models.is_empty() => {
                        usable += 1;
                        report.ok(
                            PROVIDERS,
                            id,
                            &format!(
                                "client key accepted; CLIProxyAPI at {base} serves {} model(s)",
                                models.len()
                            ),
                        );
                    }
                    Probe::Stopped => report.fail(
                        PROVIDERS,
                        id,
                        &headline(guide(&state, base)),
                        &format!(
                            "{}; another address: byom config set providers.{id}.base_url <url>",
                            crate::codexproxy::start_hint()
                        ),
                    ),
                    Probe::KeyRejected => report.fail(
                        PROVIDERS,
                        id,
                        &headline(guide(&state, base)),
                        &format!("byom login {id} with a key from the proxy's access.api-keys"),
                    ),
                    Probe::Serving(_) => report.fail(
                        PROVIDERS,
                        id,
                        &headline(guide(&state, base)),
                        &format!(
                            "{}, then byom models --refresh",
                            crate::codexproxy::sign_in_hint()
                        ),
                    ),
                    Probe::Unexpected(_) => report.fail(
                        PROVIDERS,
                        id,
                        &headline(guide(&state, base)),
                        &format!("byom config set providers.{id}.base_url <url>"),
                    ),
                }
            }
            Auth::ApiKey => match crate::providers::api_key(config, &provider) {
                Ok(Some(key)) => {
                    attempted += 1;
                    let url = crate::catalog::models_url(&provider);
                    let reach = probe(client, &url, Some(&key)).await;
                    let key_ref = config.providers.get(id).map_or("", |c| c.api_key.as_str());
                    let (state, detail, fix) = keyed_result(id, &status, &url, &reach, key_ref);
                    if state == Status::Ok {
                        usable += 1;
                    }
                    report.add(PROVIDERS, state, id, &detail, &fix);
                }
                Ok(None) => {}
                Err(e) => {
                    let from_config = config
                        .providers
                        .get(id)
                        .is_some_and(|c| !c.api_key.is_empty());
                    if from_config {
                        report.fail(
                            PROVIDERS,
                            id,
                            &format!("{e:#}"),
                            &format!(
                                "set the variable or command named in providers.{id}.api_key, or run `byom login {id}`"
                            ),
                        );
                    } else if !auth_file_failed {
                        // One shared file backs every saved key, so report it once.
                        auth_file_failed = true;
                        let dir = crate::store::home()
                            .map_or_else(|_| "<byom home>".into(), |h| h.display().to_string());
                        report.fail(
                            PROVIDERS,
                            "auth.json",
                            &format!("{e:#}"),
                            &format!("fix or move aside {dir}/auth.json, then byom login <id>"),
                        );
                    }
                }
            },
            Auth::None => {
                // Built-in local servers stay quiet until the user configures them.
                if provider.builtin && !config.providers.contains_key(id) {
                    if crate::providers::reachable(&provider) {
                        usable += 1;
                        attempted += 1;
                        report.ok(PROVIDERS, id, "local server running");
                    }
                    continue;
                }
                let url = crate::catalog::models_url(&provider);
                match probe(client, &url, None).await {
                    Reach::Down(_) => {
                        report.note(
                            PROVIDERS,
                            id,
                            &format!("not running at {}", provider.base_url),
                        );
                    }
                    Reach::ServerError(code) => {
                        attempted += 1;
                        report.fail(
                            PROVIDERS,
                            id,
                            &format!("provider error (HTTP {code}) from {url}"),
                            "check the server's own log, then run byom doctor again",
                        );
                    }
                    _ => {
                        usable += 1;
                        attempted += 1;
                        report.ok(PROVIDERS, id, "local server running");
                    }
                }
            }
        }
    }
    (usable, attempted)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A local server answering every GET with `code`; returns its base URL.
    async fn stub(code: u16) -> String {
        let status = axum::http::StatusCode::from_u16(code).unwrap();
        let app = axum::Router::new().fallback(move || async move { (status, "x") });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        format!("http://{addr}")
    }

    async fn result(url: &str) -> (Status, String, String) {
        let client = crate::catalog::client(3).unwrap();
        let reach = probe(&client, url, Some("k")).await;
        keyed_result("zai", "key in config", url, &reach, "sk-literal")
    }

    #[tokio::test]
    async fn rejected_key_names_the_code_and_url() {
        for code in [401, 403] {
            let url = stub(code).await;
            let (state, detail, fix) = result(&url).await;
            assert_eq!(state, Status::Fail);
            assert!(detail.contains(&format!("key rejected (HTTP {code})")));
            assert!(detail.contains(&url));
            assert!(fix.contains("providers.zai.api_key"));
        }
    }

    #[test]
    fn rejected_key_fix_follows_the_reference() {
        let rejected = Reach::Rejected(401);
        let fix = |key_ref: &str| keyed_result("kimi", "s", "u", &rejected, key_ref).2;
        assert_eq!(fix("$KIMI_TEST_KEY"), "update $KIMI_TEST_KEY");
        assert_eq!(
            fix("!pass kimi"),
            "update the command in providers.kimi.api_key"
        );
        assert!(fix("sk-x").contains("api_key <new key>"));
        assert_eq!(fix(""), "byom login kimi");
    }

    #[tokio::test]
    async fn server_error_names_the_code() {
        let url = stub(500).await;
        let (state, detail, fix) = result(&url).await;
        assert_eq!(state, Status::Fail);
        assert!(detail.contains("provider error (HTTP 500)"));
        assert!(detail.contains(&url));
        assert!(!fix.is_empty());
    }

    #[tokio::test]
    async fn closed_port_is_not_reachable() {
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let url = format!("http://127.0.0.1:{port}");
        let (state, detail, fix) = result(&url).await;
        assert_eq!(state, Status::Fail);
        assert!(detail.contains("not reachable at"));
        assert!(detail.contains(&url));
        assert!(fix.contains("providers.zai.base_url <url>"));
    }

    #[tokio::test]
    async fn any_other_answer_is_reachable() {
        let url = stub(404).await;
        let (state, detail, fix) = result(&url).await;
        assert_eq!(state, Status::Ok);
        assert_eq!(detail, "key in config; reachable");
        assert!(fix.is_empty());
    }

    #[test]
    fn json_has_the_documented_shape() {
        let mut report = Report::default();
        report.ok(CLAUDE, "Installed", "2.0");
        report.note(BRIDGE, "Bridge", "not running");
        report.fail(PROVIDERS, "zai", "key rejected", "byom login zai");
        let view: Value = serde_json::from_str(&report.json().to_string()).unwrap();
        assert_eq!(view["ok"], false);
        assert_eq!(view["summary"], json!({"ok": 1, "notes": 1, "failed": 1}));
        let checks = view["checks"].as_array().unwrap();
        assert_eq!(checks.len(), 3);
        assert_eq!(checks[0]["group"], "Claude Code");
        assert_eq!(checks[0]["status"], "ok");
        assert!(checks[0]["fix"].is_null());
        assert_eq!(checks[2]["status"], "fail");
        assert_eq!(checks[2]["fix"], "byom login zai");
    }
}
