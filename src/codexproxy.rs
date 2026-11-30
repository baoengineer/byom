//! `openai-codex`: Codex models through a local CLIProxyAPI instance.
//!
//! CLIProxyAPI owns the Codex sign-in and token refresh and serves Anthropic Messages, so
//! requests take the ordinary forwarding path. byom holds only the proxy's client key.
use serde_json::Value;

use crate::providers::Provider;

pub const ID: &str = "openai-codex";
pub const DEFAULT_BASE: &str = "http://127.0.0.1:8317";
pub const REPO: &str = "https://github.com/router-for-me/CLIProxyAPI";

/// What the proxy's model list answered.
#[derive(Debug, PartialEq, Eq)]
pub enum Probe {
    /// Nothing accepts connections at the address.
    Stopped,
    /// HTTP 401 or 403: the client key is missing or not one the proxy accepts.
    KeyRejected,
    /// The key works; these are the model IDs served. Empty until the proxy has a sign-in.
    Serving(Vec<String>),
    /// Some other answer, such as another program on the port.
    Unexpected(String),
}

/// Ask the proxy for its model list with a client key.
pub async fn probe(client: &reqwest::Client, provider: &Provider, key: Option<&str>) -> Probe {
    let mut request = client
        .get(crate::catalog::models_url(provider))
        .timeout(std::time::Duration::from_secs(5));
    if let Some(key) = key {
        request = request.bearer_auth(key).header("x-api-key", key);
    }
    let response = match request.send().await {
        Ok(response) => response,
        Err(e) if e.is_connect() => return Probe::Stopped,
        Err(e) if e.is_timeout() => return Probe::Unexpected("timed out".into()),
        Err(_) => return Probe::Unexpected("request failed".into()),
    };
    let code = response.status().as_u16();
    if matches!(code, 401 | 403) {
        return Probe::KeyRejected;
    }
    if code != 200 {
        return Probe::Unexpected(format!("HTTP {code}"));
    }
    let Ok(body) = response.json::<Value>().await else {
        return Probe::Unexpected("not a model list".into());
    };
    let Some(data) = body["data"].as_array() else {
        return Probe::Unexpected("not a model list".into());
    };
    Probe::Serving(
        data.iter()
            .filter_map(|m| m["id"].as_str().map(str::to_owned))
            .collect(),
    )
}

/// The proxy's command name when it is on PATH: Homebrew installs `cliproxyapi`, release
/// archives ship `cli-proxy-api`.
pub fn installed() -> Option<&'static str> {
    let path = std::env::var_os("PATH")?;
    ["cliproxyapi", "cli-proxy-api"]
        .into_iter()
        .find(|name| std::env::split_paths(&path).any(|dir| dir.join(name).is_file()))
}

fn command() -> &'static str {
    installed().unwrap_or("cliproxyapi")
}

fn set_address() -> String {
    format!("byom config set providers.{ID}.base_url <url>")
}

/// How to start the proxy.
pub fn start_hint() -> String {
    let command = command();
    if command == "cliproxyapi" {
        "brew services start cliproxyapi (or run cliproxyapi in a terminal)".into()
    } else {
        format!("run {command} in a terminal")
    }
}

/// How to give the proxy a Codex sign-in.
pub fn sign_in_hint() -> String {
    let command = command();
    format!(
        "{command} -codex-login (opens OpenAI's consent page; {command} -codex-device-login without a browser)"
    )
}

/// Every step from nothing to a working provider.
pub fn setup(base_url: &str) -> String {
    let command = command();
    format!(
        "First-time setup:\n\
         \x20 1. Install CLIProxyAPI:  brew install cliproxyapi   (other systems: {REPO})\n\
         \x20 2. Set a client key:     in the proxy's config (Homebrew: $(brew --prefix)/etc/cliproxyapi.conf),\n\
         \x20                          set server.host to \"127.0.0.1\" and replace access.api-keys with one\n\
         \x20                          long random key of your own (older configs: host and api-keys)\n\
         \x20 3. Sign in to Codex:     {command} -codex-login\n\
         \x20 4. Start the proxy:      {start}\n\
         \x20 5. Connect byom:         byom login {ID}   (paste the client key from step 2)\n\
         byom expects the proxy at {base_url}. Another address: {address}",
        start = start_hint(),
        address = set_address(),
    )
}

/// What to do about a probe result that is not a working model list.
pub fn guide(probe: &Probe, base_url: &str) -> String {
    match probe {
        Probe::Stopped if installed().is_none() => format!(
            "CLIProxyAPI is not installed (no cliproxyapi or cli-proxy-api on PATH) and nothing answers at {base_url}.\n{}",
            setup(base_url)
        ),
        Probe::Stopped => format!(
            "CLIProxyAPI is installed but not running at {base_url}.\n\
             Start it: {}\n\
             If it listens on another address: {}\n\
             Not set up yet? {}",
            start_hint(),
            set_address(),
            setup(base_url)
        ),
        Probe::KeyRejected => format!(
            "CLIProxyAPI at {base_url} rejected the client key (HTTP 401).\n\
             The key must be one of the entries under access.api-keys in the proxy's config (api-keys in older configs).\n\
             It is the proxy's own client key, not an OpenAI API key. Then run: byom login {ID}"
        ),
        Probe::Serving(models) if models.is_empty() => format!(
            "CLIProxyAPI at {base_url} accepts the key but serves no models: it has no Codex sign-in yet.\n\
             Sign in: {}\n\
             Then: byom models --refresh --provider {ID}",
            sign_in_hint()
        ),
        Probe::Serving(_) => String::new(),
        Probe::Unexpected(what) => format!(
            "{base_url} did not answer like CLIProxyAPI ({what}). Check that the proxy, not another program, listens there.\n\
             Another address: {}",
            set_address()
        ),
    }
}

/// The message in an error body: Anthropic's `error.message`, the proxy's own `error` string,
/// or the text itself.
fn upstream_message(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    let parsed: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let message = parsed["error"]["message"]
        .as_str()
        .or_else(|| parsed["error"].as_str())
        .or_else(|| parsed["message"].as_str())
        .or_else(|| parsed["detail"].as_str())
        .unwrap_or(text.trim());
    let mut message: String = message.chars().take(400).collect();
    if message.is_empty() {
        message = "no message".into();
    }
    message
}

/// An error answer from the proxy that needs explaining, as Anthropic status, kind and message.
/// Other answers pass through as the proxy sent them.
pub fn explain(
    status: u16,
    body: &[u8],
    base_url: &str,
    model: &str,
) -> Option<(u16, &'static str, String)> {
    let message = upstream_message(body);
    match status {
        401 if matches!(message.as_str(), "Invalid API key" | "Missing API key") => Some((
            401,
            "authentication_error",
            format!(
                "CLIProxyAPI at {base_url} rejected byom's client key. Save one of the proxy's access.api-keys: byom login {ID}"
            ),
        )),
        401 | 403 => Some((
            status,
            if status == 403 {
                "permission_error"
            } else {
                "authentication_error"
            },
            format!(
                "Codex access was denied (HTTP {status}): {message}. OpenAI or your workspace refused the Codex sign-in that CLIProxyAPI holds; byom did not try another route. If the sign-in expired, run: {}. The other OpenAI route is the openai provider (byom login openai), which you pick as openai/<model>.",
                sign_in_hint()
            ),
        )),
        400 | 404 if message.contains("unknown provider for model") => Some((
            status,
            "invalid_request_error",
            format!(
                "CLIProxyAPI has no signed-in account that serves {model}. Sign in: {}. Then: byom models --refresh --provider {ID}",
                sign_in_hint()
            ),
        )),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::{Auth, Protocol};

    fn provider(base_url: &str) -> Provider {
        Provider {
            id: ID.into(),
            name: "OpenAI Codex".into(),
            protocol: Protocol::Anthropic,
            base_url: base_url.into(),
            auth: Auth::ApiKey,
            signup: String::new(),
            note: String::new(),
            models: Vec::new(),
            builtin: true,
            models_dev: String::new(),
        }
    }

    /// A stand-in proxy: `/v1/models` accepts the key `good` and lists `models`.
    async fn proxy(models: &'static [&'static str]) -> String {
        use axum::http::{HeaderMap, StatusCode};
        let list = move |headers: HeaderMap| async move {
            if headers.get("authorization").and_then(|v| v.to_str().ok()) != Some("Bearer good") {
                return (
                    StatusCode::UNAUTHORIZED,
                    axum::Json(serde_json::json!({"error": "Invalid API key"})),
                );
            }
            let data: Vec<Value> = models
                .iter()
                .map(|id| serde_json::json!({"id": id, "object": "model", "owned_by": "openai"}))
                .collect();
            (
                StatusCode::OK,
                axum::Json(serde_json::json!({"data": data, "object": "list"})),
            )
        };
        let app = axum::Router::new().route("/v1/models", axum::routing::get(list));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn probe_tells_stopped_rejected_empty_and_serving_apart() {
        let client = reqwest::Client::new();
        let closed = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            format!("http://{}", l.local_addr().unwrap())
        };
        assert_eq!(
            probe(&client, &provider(&closed), Some("good")).await,
            Probe::Stopped
        );
        let empty = provider(&proxy(&[]).await);
        assert_eq!(probe(&client, &empty, None).await, Probe::KeyRejected);
        assert_eq!(
            probe(&client, &empty, Some("bad")).await,
            Probe::KeyRejected
        );
        assert_eq!(
            probe(&client, &empty, Some("good")).await,
            Probe::Serving(Vec::new())
        );
        let serving = provider(&proxy(&["gpt-5.6", "gpt-5.3-codex"]).await);
        assert_eq!(
            probe(&client, &serving, Some("good")).await,
            Probe::Serving(vec!["gpt-5.6".into(), "gpt-5.3-codex".into()])
        );
    }

    #[test]
    fn every_failed_probe_names_the_next_command() {
        let base = DEFAULT_BASE;
        assert!(guide(&Probe::Stopped, base).contains(base));
        assert!(guide(&Probe::Stopped, base).contains("byom login openai-codex"));
        let rejected = guide(&Probe::KeyRejected, base);
        assert!(rejected.contains("access.api-keys") && rejected.contains("not an OpenAI API key"));
        let empty = guide(&Probe::Serving(Vec::new()), base);
        assert!(empty.contains("-codex-login") && empty.contains("byom models --refresh"));
        assert!(guide(&Probe::Serving(vec!["m".into()]), base).is_empty());
        assert!(guide(&Probe::Unexpected("HTTP 404".into()), base).contains("HTTP 404"));
    }

    #[test]
    fn proxy_errors_are_explained_and_others_pass() {
        let base = DEFAULT_BASE;
        let (status, kind, message) =
            explain(401, br#"{"error":"Invalid API key"}"#, base, "gpt-5.6").unwrap();
        assert_eq!((status, kind), (401, "authentication_error"));
        assert!(message.contains("rejected byom's client key"));
        assert!(message.contains("byom login openai-codex"));

        let denied = br#"{"type":"error","error":{"type":"permission_error","message":"Workspace does not allow this client"}}"#;
        let (status, kind, message) = explain(403, denied, base, "gpt-5.6").unwrap();
        assert_eq!((status, kind), (403, "permission_error"));
        assert!(message.contains("Workspace does not allow this client"));
        assert!(message.contains("byom did not try another route"));
        assert!(message.contains("byom login openai"));

        let unserved = br#"{"type":"error","error":{"type":"invalid_request_error","message":"unknown provider for model gpt-5.6"}}"#;
        let (status, _, message) = explain(400, unserved, base, "gpt-5.6").unwrap();
        assert_eq!(status, 400);
        assert!(message.contains("no signed-in account that serves gpt-5.6"));

        assert!(explain(429, br#"{"error":{"message":"slow down"}}"#, base, "m").is_none());
        assert!(
            explain(
                400,
                br#"{"error":{"message":"bad tool schema"}}"#,
                base,
                "m"
            )
            .is_none()
        );
    }
}
