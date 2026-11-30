//! Scripted stand-in for a local CLIProxyAPI, used by `tests/e2e/codex_proxy.sh` to drive
//! the real Claude Code through the `openai-codex` provider without a Codex sign-in.
//!
//! It accepts one client key, `mock-client-key`, and answers a wrong or missing key the way
//! the proxy does: HTTP 401 `{"error":"Invalid API key"}`. `/v1/models` lists three models.
//! `/v1/messages` streams Anthropic events in several chunks: the first prompt gets one Bash
//! call whose input arrives in pieces, a request carrying a tool result gets the final
//! answer, and the model `gpt-mock-denied` gets HTTP 403. Each request is logged as one JSON
//! line to the file named by `MOCK_LOG`.
//!
//! Usage: cargo run --example mock_cliproxy -- <port>
use std::io::Write;

use axum::{
    body::{Body, Bytes},
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

const KEY: &str = "mock-client-key";
const COMMAND: &str = "echo codex-mock-ok";
const ANSWER: &str = "Codex mock done.";

fn event(name: &str, data: Value) -> String {
    format!("event: {name}\ndata: {data}\n\n")
}

/// Anthropic stream events for one content block, tool input split across deltas.
fn events(block: &Value, stop: &str) -> Vec<String> {
    let mut out = vec![event(
        "message_start",
        json!({"type": "message_start", "message": {"id": "msg_mock", "type": "message",
            "role": "assistant", "model": "gpt-mock-codex", "content": [], "stop_reason": null,
            "stop_sequence": null, "usage": {"input_tokens": 10, "output_tokens": 0}}}),
    )];
    let mut start = block.clone();
    let deltas: Vec<Value> = if block["type"] == "tool_use" {
        start["input"] = json!({});
        let input = block["input"].to_string();
        let cut = input.len() / 2;
        [&input[..cut], &input[cut..]]
            .iter()
            .map(|part| json!({"type": "input_json_delta", "partial_json": part}))
            .collect()
    } else {
        start["text"] = json!("");
        vec![json!({"type": "text_delta", "text": block["text"]})]
    };
    out.push(event(
        "content_block_start",
        json!({"type": "content_block_start", "index": 0, "content_block": start}),
    ));
    for delta in deltas {
        out.push(event(
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 0, "delta": delta}),
        ));
    }
    out.push(event(
        "content_block_stop",
        json!({"type": "content_block_stop", "index": 0}),
    ));
    out.push(event(
        "message_delta",
        json!({"type": "message_delta", "delta": {"stop_reason": stop, "stop_sequence": null},
            "usage": {"output_tokens": 5}}),
    ));
    out.push(event("message_stop", json!({"type": "message_stop"})));
    out
}

async fn handle(log: String, uri: Uri, headers: HeaderMap, body: Bytes) -> Response {
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned()
    };
    let request: Value = serde_json::from_slice(&body).unwrap_or_default();
    let key_ok = header("authorization") == format!("Bearer {KEY}") || header("x-api-key") == KEY;
    let messages = request["messages"].to_string();
    let record = json!({
        "path": uri.path(), "model": request["model"], "key_ok": key_ok,
        "stream": request["stream"],
        "bridge_key_forwarded": headers.contains_key("x-byom-key"),
        "user_agent": header("user-agent"),
        "tools": request["tools"].as_array().map_or(0, Vec::len),
        "tool_result": messages.contains("tool_result"),
        "tool_output_seen": messages.contains("codex-mock-ok") && messages.contains("tool_result"),
    });
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log)
    {
        let _ = writeln!(file, "{record}");
    }
    if !key_ok {
        return (
            StatusCode::UNAUTHORIZED,
            axum::Json(json!({"error": "Invalid API key"})),
        )
            .into_response();
    }
    if uri.path() == "/v1/models" {
        let data: Vec<Value> = ["gpt-mock-codex", "gpt-mock-mini", "gpt-mock-denied"]
            .iter()
            .map(|id| json!({"id": id, "object": "model", "created": 0, "owned_by": "openai"}))
            .collect();
        return axum::Json(json!({"data": data, "object": "list"})).into_response();
    }
    if uri.path() != "/v1/messages" {
        return axum::Json(json!({})).into_response();
    }
    if request["model"] == "gpt-mock-denied" {
        return (
            StatusCode::FORBIDDEN,
            axum::Json(
                json!({"type": "error", "error": {"type": "permission_error",
                "message": "Workspace policy does not allow Codex through this client"}}),
            ),
        )
            .into_response();
    }
    let has_bash = request["tools"]
        .as_array()
        .is_some_and(|tools| tools.iter().any(|t| t["name"] == "Bash"));
    let call = has_bash && !messages.contains("tool_result");
    let block = if call {
        json!({"type": "tool_use", "id": "toolu_codexmock1", "name": "Bash",
            "input": {"command": COMMAND, "description": "Print the marker"}})
    } else {
        json!({"type": "text", "text": ANSWER})
    };
    let chunks = events(&block, if call { "tool_use" } else { "end_turn" });
    let stream = futures_util::stream::unfold(chunks.into_iter(), |mut chunks| async move {
        let chunk = chunks.next()?;
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        Some((Ok::<_, std::io::Error>(Bytes::from(chunk)), chunks))
    });
    (
        [("content-type", "text/event-stream")],
        Body::from_stream(stream),
    )
        .into_response()
}

#[tokio::main]
async fn main() {
    let port: u16 = std::env::args()
        .nth(1)
        .and_then(|p| p.parse().ok())
        .expect("usage: mock_cliproxy <port>");
    let log = std::env::var("MOCK_LOG").expect("MOCK_LOG must name a log file");
    let app = axum::Router::new().fallback(move |uri: Uri, headers: HeaderMap, body: Bytes| {
        handle(log.clone(), uri, headers, body)
    });
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .expect("bind mock port");
    println!("mock cliproxy listening {port}");
    axum::serve(listener, app).await.expect("serve mock");
}
