//! `byom models` and `byom logs`: the model roster with live status, and the
//! request log.
use std::collections::HashMap;

use anyhow::Result;
use serde_json::{Value, json};

use crate::catalog::Entry;
use crate::providers::{Auth, Provider};

/// A plan or rate limit within this window marks a model as capped.
const CAPPED_SECONDS: u64 = 5 * 3600;

/// One bridge log line.
pub fn log_entries() -> Vec<Value> {
    let Ok(path) = crate::store::log_path() else {
        return Vec::new();
    };
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Models whose latest request in the window hit a plan or rate limit.
pub fn capped(log: &[Value]) -> HashMap<String, String> {
    capped_at(log)
        .into_iter()
        .map(|(model, (_, outcome))| (model, outcome))
        .collect()
}

/// Like `capped`, with the time of the limiting request.
fn capped_at(log: &[Value]) -> HashMap<String, (u64, String)> {
    let mut latest: HashMap<String, (u64, String)> = HashMap::new();
    for entry in log {
        let (Some(model), Some(at)) = (entry["model"].as_str(), entry["at"].as_u64()) else {
            continue;
        };
        if now().saturating_sub(at) > CAPPED_SECONDS {
            continue;
        }
        let outcome = entry["outcome"].as_str().unwrap_or("").to_owned();
        latest.insert(crate::providers::canonical(model), (at, outcome));
    }
    latest
        .into_iter()
        .filter(|(_, (_, outcome))| outcome.contains("limit") || outcome.contains("HTTP 429"))
        .collect()
}

/// Each provider's readiness, limit window and last failed request, for `byom status --json`.
pub fn providers_json(config: &crate::config::Config, claude: bool) -> Vec<Value> {
    let log = log_entries();
    let capped = capped_at(&log);
    crate::providers::all(config)
        .iter()
        .map(|provider| {
            let ready = provider_ready(config, provider, claude) == "ready";
            let (capped_until, last_error) = log_view(&log, &capped, &provider.id);
            json!({
                "id": provider.id,
                "ready": ready,
                "capped_until": capped_until,
                "last_error": last_error,
            })
        })
        .collect()
}

/// A provider's limit-window end and latest failed request, from the request log.
fn log_view(
    log: &[Value],
    capped: &HashMap<String, (u64, String)>,
    id: &str,
) -> (Option<u64>, Option<String>) {
    let of_provider = |m: &str| crate::providers::split(&crate::providers::canonical(m)).0 == id;
    let capped_until = capped
        .iter()
        .filter(|(model, _)| of_provider(model))
        .map(|(_, (at, _))| at + CAPPED_SECONDS)
        .max();
    // The latest request for this provider, when it failed.
    let last_error = log
        .iter()
        .rev()
        .find(|e| e["model"].as_str().is_some_and(of_provider))
        .and_then(|e| e["outcome"].as_str())
        .filter(|outcome| *outcome != "ok")
        .map(str::to_owned);
    (capped_until, last_error)
}

fn provider_ready(
    config: &crate::config::Config,
    provider: &Provider,
    claude: bool,
) -> &'static str {
    match provider.auth {
        Auth::ClaudeCode if claude && config.relay => "ready",
        Auth::ClaudeCode
            if crate::providers::api_key(config, provider)
                .ok()
                .flatten()
                .is_some() =>
        {
            "ready"
        }
        Auth::ClaudeCode => "signed-out",
        Auth::ChatGpt
            if crate::store::auth::get(&provider.id)
                .ok()
                .flatten()
                .is_some() =>
        {
            "ready"
        }
        Auth::ChatGpt => "signed-out",
        Auth::ApiKey
            if crate::providers::api_key(config, provider)
                .ok()
                .flatten()
                .is_some() =>
        {
            if crate::providers::offline(provider) {
                "offline"
            } else {
                "ready"
            }
        }
        Auth::ApiKey => "no-key",
        Auth::None if crate::providers::reachable(provider) => "ready",
        Auth::None => "offline",
    }
}

/// The roster as Claude and scripts see it.
pub fn roster_json(
    config: &crate::config::Config,
    roster: &[Entry],
    include_hidden: bool,
) -> Value {
    let providers = crate::providers::all(config);
    let claude = crate::launch::claude_signed_in();
    let log = log_entries();
    let capped = capped(&log);
    let models: Vec<Value> = roster
        .iter()
        .filter(|e| include_hidden || e.listed || e.provider == crate::providers::CLAUDE_PROVIDER)
        .filter_map(|e| {
            let provider = providers.iter().find(|p| p.id == e.provider)?;
            let mut status = provider_ready(config, provider, claude);
            if status == "ready" && capped.contains_key(&e.id) {
                status = "capped";
            }
            Some(json!({
                "id": e.id,
                "provider": e.provider,
                "provider_name": provider.name,
                "name": e.name,
                "agent": if crate::providers::is_claude(&e.id) { Value::Null } else { json!(crate::skill::agent_type(&e.id)) },
                "status": status,
                "context_window": e.context_window,
                "max_output": e.max_output,
                "reasoning": e.reasoning,
                "effort_levels": e.effort_levels,
                "tools": e.tools,
                "images": e.images,
                "price_per_million": {"input": e.cost_input, "output": e.cost_output},
                "in_model_picker": e.listed,
            }))
        })
        .collect();
    let plan = crate::launch::plan(
        config,
        &crate::catalog::cached().unwrap_or_default(),
        roster,
        None,
        config.relay && claude || crate::providers::claude_key(config),
    )
    .ok();
    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "relay": config.relay && claude,
        "roles": {
            "main": plan.as_ref().and_then(|p| p.model.clone()),
            "background": plan.as_ref().and_then(|p| p.background.clone()),
            "subagent": plan.as_ref().and_then(|p| p.subagent.clone()),
        },
        "models": models,
    })
}

pub async fn print(
    json_output: bool,
    provider: Option<String>,
    refresh: bool,
    all: bool,
) -> Result<()> {
    let config = crate::config::load()?;
    if let Some(id) = &provider {
        let known: Vec<String> = crate::providers::all(&config)
            .into_iter()
            .map(|p| p.id)
            .collect();
        if !known.contains(id) {
            anyhow::bail!(
                "unknown provider {id}; known providers: {}",
                known.join(", ")
            );
        }
    }
    let mut roster = crate::catalog::roster_cached();
    if refresh || roster.is_empty() {
        roster = crate::catalog::refresh(&config).await;
    }
    let all_view = roster_json(&config, &roster, all);
    if let Some(id) = &provider {
        roster.retain(|e| &e.provider == id);
    }
    let view = roster_json(&config, &roster, all);
    if json_output {
        println!("{}", serde_json::to_string_pretty(&view)?);
        return Ok(());
    }
    let mut models = view["models"].as_array().cloned().unwrap_or_default();
    // Usable models first, then by provider order.
    models.sort_by_key(|m| m["status"] != "ready");
    if models.is_empty() {
        println!("No models yet. Sign in with `byom login`, then run `byom models --refresh`.");
        return Ok(());
    }
    // A key saved after the last refresh has no roster rows yet, so sign-in state counts too.
    let claude = crate::launch::claude_signed_in();
    let signed_in = all_view["models"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|m| matches!(m["status"].as_str(), Some("ready" | "capped")))
        || crate::providers::all(&config)
            .iter()
            .any(|p| p.auth != Auth::None && provider_ready(&config, p, claude) == "ready");
    println!(
        "{:<42} {:>8} {:>16}  STATUS",
        "MODEL", "CONTEXT", "$/M IN/OUT"
    );
    for m in &models {
        let context = m["context_window"].as_u64().unwrap_or(0);
        let price = &m["price_per_million"];
        let (input, output) = (
            price["input"].as_f64().unwrap_or(0.0),
            price["output"].as_f64().unwrap_or(0.0),
        );
        println!(
            "{:<42} {:>8} {:>16}  {}{}",
            m["id"].as_str().unwrap_or(""),
            if context == 0 {
                "-".into()
            } else {
                format!("{}k", context / 1000)
            },
            if input == 0.0 && output == 0.0 {
                "-".into()
            } else {
                format!("{input:.2}/{output:.2}")
            },
            m["status"].as_str().unwrap_or(""),
            if m["in_model_picker"] == false
                && !m["id"].as_str().unwrap_or("").starts_with("claude")
            {
                " (hidden)"
            } else {
                ""
            }
        );
    }
    if !all
        && roster
            .iter()
            .any(|e| !e.listed && e.provider != crate::providers::CLAUDE_PROVIDER)
    {
        println!(
            "\nSome models are hidden from /model; show them with --all, add them with providers.<id>.models."
        );
    }
    if !signed_in {
        println!("\nNo provider is signed in yet. Run `byom login` to add one.");
    }
    Ok(())
}

/// Filters for `byom logs`; all that are set must match.
#[derive(Default, Clone)]
pub struct LogFilter {
    /// Exact model ID or a prefix of it.
    pub model: Option<String>,
    pub provider: Option<String>,
    /// Failed requests and HTTP 429 only.
    pub errors: bool,
    /// Earliest request time, Unix seconds.
    pub since: Option<u64>,
}

impl LogFilter {
    fn matches(&self, entry: &Value) -> bool {
        let model = entry["model"].as_str().unwrap_or("");
        if let Some(want) = &self.model
            && !model.starts_with(want.as_str())
            && !crate::providers::canonical(model).starts_with(want.as_str())
        {
            return false;
        }
        if let Some(want) = &self.provider
            && entry_provider(model) != *want
        {
            return false;
        }
        if self.errors && !is_error(entry) {
            return false;
        }
        match self.since {
            Some(since) => entry["at"].as_u64().unwrap_or(0) >= since,
            None => true,
        }
    }
}

fn entry_provider(model: &str) -> String {
    let id = crate::providers::canonical(model);
    match id.split_once('/') {
        Some((provider, _)) => provider.to_owned(),
        None => crate::providers::CLAUDE_PROVIDER.to_owned(),
    }
}

/// Any outcome other than "ok" is a failure; that includes HTTP 429.
fn is_error(entry: &Value) -> bool {
    let outcome = entry["outcome"].as_str().unwrap_or("");
    !outcome.is_empty() && outcome != "ok"
}

/// A `--since` value: an age (`30m`, `6h`, `24h`, `7d`) or a local date (`YYYY-MM-DD`).
#[derive(Debug, PartialEq)]
pub enum Since {
    Age(u64),
    Date(i32, u32, u32),
}

pub fn parse_since(text: &str) -> Result<Since, String> {
    let bad = || format!("bad --since {text:?}; use 30m, 6h, 24h, 7d or YYYY-MM-DD");
    let text = text.trim();
    if let Some(unit) = text.chars().last().filter(|c| c.is_ascii_alphabetic()) {
        let n: u64 = text[..text.len() - 1].parse().map_err(|_| bad())?;
        let unit = match unit {
            'm' => 60,
            'h' => 3600,
            'd' => 86400,
            _ => return Err(bad()),
        };
        return Ok(Since::Age(n.saturating_mul(unit)));
    }
    let mut parts = text.split('-');
    let (Some(y), Some(m), Some(d), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(bad());
    };
    let (y, m, d): (i32, u32, u32) = (
        y.parse().map_err(|_| bad())?,
        m.parse().map_err(|_| bad())?,
        d.parse().map_err(|_| bad())?,
    );
    if y < 1970 || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return Err(bad());
    }
    Ok(Since::Date(y, m, d))
}

impl Since {
    fn resolve(&self, now: u64) -> u64 {
        match *self {
            Since::Age(secs) => now.saturating_sub(secs),
            Since::Date(y, m, d) => local::midnight(y, m, d),
        }
    }
}

/// Local time through the C library; no time crate is needed.
mod local {
    #[cfg(unix)]
    mod sys {
        use std::ffi::{c_char, c_int, c_long};

        #[repr(C)]
        pub struct Tm {
            pub sec: c_int,
            pub min: c_int,
            pub hour: c_int,
            pub mday: c_int,
            pub mon: c_int,
            pub year: c_int,
            pub wday: c_int,
            pub yday: c_int,
            pub isdst: c_int,
            pub gmtoff: c_long,
            pub zone: *const c_char,
        }

        unsafe extern "C" {
            pub fn tzset();
            pub fn localtime_r(time: *const i64, out: *mut Tm) -> *mut Tm;
            pub fn mktime(tm: *mut Tm) -> i64;
        }

        pub fn tm(at: u64) -> Option<Tm> {
            let time = at as i64;
            let mut out = std::mem::MaybeUninit::<Tm>::zeroed();
            // SAFETY: localtime_r fills `out` when it returns non-null.
            unsafe {
                tzset();
                if localtime_r(&time, out.as_mut_ptr()).is_null() {
                    return None;
                }
                Some(out.assume_init())
            }
        }
    }

    /// "2026-11-14 23:41:05" in the local zone.
    pub fn format(at: u64) -> String {
        #[cfg(unix)]
        if let Some(t) = sys::tm(at) {
            return format!(
                "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
                t.year + 1900,
                t.mon + 1,
                t.mday,
                t.hour,
                t.min,
                t.sec
            );
        }
        let (y, m, d) = civil(at / 86400);
        let day = at % 86400;
        format!(
            "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}",
            day / 3600,
            (day / 60) % 60,
            day % 60
        )
    }

    /// The local zone's abbreviation, such as "JST" or "UTC".
    pub fn zone(at: u64) -> String {
        #[cfg(unix)]
        if let Some(t) = sys::tm(at)
            && !t.zone.is_null()
        {
            // SAFETY: tm_zone points to a NUL-terminated string owned by libc.
            return unsafe { std::ffi::CStr::from_ptr(t.zone) }
                .to_string_lossy()
                .into_owned();
        }
        "UTC".into()
    }

    /// Unix seconds at 00:00 local time on a date.
    pub fn midnight(y: i32, m: u32, d: u32) -> u64 {
        #[cfg(unix)]
        {
            let mut t = sys::Tm {
                sec: 0,
                min: 0,
                hour: 0,
                mday: d as _,
                mon: m as i32 - 1,
                year: y - 1900,
                wday: 0,
                yday: 0,
                isdst: -1,
                gmtoff: 0,
                zone: std::ptr::null(),
            };
            // SAFETY: `t` is a valid, initialised struct tm.
            let secs = unsafe {
                sys::tzset();
                sys::mktime(&mut t)
            };
            return secs.max(0) as u64;
        }
        #[allow(unreachable_code)]
        {
            let y = y as i64 - (m <= 2) as i64;
            let era = y.div_euclid(400);
            let yoe = y - era * 400;
            let doy = (153 * ((m as i64 + 9) % 12) + 2) / 5 + d as i64 - 1;
            let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
            ((era * 146097 + doe - 719468) * 86400).max(0) as u64
        }
    }

    /// Days since 1970-01-01 to (year, month, day).
    pub fn civil(days: u64) -> (i64, u32, u32) {
        let z = days as i64 + 719468;
        let era = z.div_euclid(146097);
        let doe = z - era * 146097;
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
        let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
        (yoe + era * 400 + (m <= 2) as i64, m, d)
    }
}

const TAIL_CHUNK: usize = 64 * 1024;

/// The last `limit` matching entries of a log, oldest first, reading from the end in chunks.
/// The log is in time order, so reading stops at the first entry older than `filter.since`.
pub fn tail_entries(path: &std::path::Path, filter: &LogFilter, limit: usize) -> Vec<Value> {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let Ok(mut pos) = file.seek(SeekFrom::End(0)) else {
        return Vec::new();
    };
    let mut found: Vec<Value> = Vec::new();
    // Bytes of a line whose start is in an earlier chunk.
    let mut carry: Vec<u8> = Vec::new();
    'read: while pos > 0 && found.len() < limit {
        let size = (TAIL_CHUNK as u64).min(pos) as usize;
        pos -= size as u64;
        let mut buf = vec![0u8; size];
        if file.seek(SeekFrom::Start(pos)).is_err() || file.read_exact(&mut buf).is_err() {
            break;
        }
        buf.extend_from_slice(&carry);
        // Everything before the first newline may be a partial line, unless this is the file start.
        let start = if pos == 0 {
            0
        } else {
            match buf.iter().position(|b| *b == b'\n') {
                Some(i) => i + 1,
                None => {
                    carry = buf;
                    continue;
                }
            }
        };
        carry = buf[..start].to_vec();
        for line in buf[start..].split(|b| *b == b'\n').rev() {
            let Ok(entry) = serde_json::from_slice::<Value>(line) else {
                continue;
            };
            if let Some(since) = filter.since
                && entry["at"].as_u64().unwrap_or(0) < since
            {
                break 'read;
            }
            if filter.matches(&entry) {
                found.push(entry);
                if found.len() >= limit {
                    break 'read;
                }
            }
        }
    }
    found.reverse();
    found
}

/// One log entry as the fields of a table row.
fn row_json(entry: &Value) -> Value {
    let at = entry["at"].as_u64().unwrap_or(0);
    let usage = &entry["usage"];
    let (tokens_in, tokens_out) = match (
        usage["input_tokens"].as_u64(),
        usage["output_tokens"].as_u64(),
    ) {
        (Some(i), Some(o)) => (
            json!(
                i + usage["cache_read_input_tokens"].as_u64().unwrap_or(0)
                    + usage["cache_creation_input_tokens"].as_u64().unwrap_or(0)
            ),
            json!(o),
        ),
        _ => (Value::Null, Value::Null),
    };
    let route = match entry["transport"].as_str() {
        Some("websocket") if entry["continued"] == true => Some("ws+cont"),
        other => other,
    };
    let outcome = entry["outcome"].as_str().unwrap_or("");
    json!({
        "at": at,
        "time": local::format(at),
        "model": entry["model"].as_str().unwrap_or(""),
        "route": route,
        "first_token_ms": entry["first_token_ms"],
        "total_ms": entry["total_ms"],
        "tokens_in": tokens_in,
        "tokens_out": tokens_out,
        "outcome": outcome.chars().take(60).collect::<String>(),
        "status": outcome,
    })
}

pub fn print_logs(lines: usize, filter: &LogFilter, json_output: bool) -> Result<()> {
    let path = crate::store::log_path()?;
    let rows = tail_entries(&path, filter, lines);
    if json_output {
        for entry in &rows {
            println!("{}", row_json(entry));
        }
        return Ok(());
    }
    if rows.is_empty() {
        if path.exists() && std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0) > 0 {
            println!("No requests match.");
        } else {
            println!("No requests logged yet ({}).", path.display());
        }
        return Ok(());
    }
    println!(
        "{:<19} {:<34} {:<9} {:>7} {:>8} {:>15}  OUTCOME",
        "TIME", "MODEL", "ROUTE", "FIRST", "TOTAL", "TOKENS IN/OUT"
    );
    let ms = |v: &Value| {
        v.as_u64()
            .map(|n| format!("{n}ms"))
            .unwrap_or_else(|| "-".into())
    };
    for entry in &rows {
        let row = row_json(entry);
        let tokens = match (row["tokens_in"].as_u64(), row["tokens_out"].as_u64()) {
            (Some(i), Some(o)) => format!("{i}/{o}"),
            _ => "-".into(),
        };
        println!(
            "{:<19} {:<34} {:<9} {:>7} {:>8} {tokens:>15}  {}",
            row["time"].as_str().unwrap_or(""),
            row["model"].as_str().unwrap_or(""),
            row["route"].as_str().unwrap_or("-"),
            ms(&row["first_token_ms"]),
            ms(&row["total_ms"]),
            row["outcome"].as_str().unwrap_or(""),
        );
    }
    println!(
        "\nTimes are local ({}). Full log: {}",
        local::zone(now()),
        path.display()
    );
    Ok(())
}

/// Build a filter from the command-line values.
pub fn log_filter(
    model: Option<String>,
    provider: Option<String>,
    errors: bool,
    since: Option<String>,
) -> Result<LogFilter> {
    let since = match since {
        Some(text) => Some(
            parse_since(&text)
                .map_err(anyhow::Error::msg)?
                .resolve(now()),
        ),
        None => None,
    };
    Ok(LogFilter {
        model,
        provider,
        errors,
        since,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capped_uses_latest_recent_outcome() {
        let t = now();
        let log = vec![
            json!({"model": "gpt-a", "at": t - 100, "outcome": "ChatGPT plan limit reached"}),
            json!({"model": "openai/gpt-b", "at": t - 100, "outcome": "ChatGPT plan limit reached"}),
            json!({"model": "openai/gpt-b", "at": t - 10, "outcome": "ok"}),
            json!({"model": "kimi/k3", "at": t - CAPPED_SECONDS - 10, "outcome": "HTTP 429"}),
        ];
        let capped = capped(&log);
        assert!(capped.contains_key("openai/gpt-a"));
        assert!(!capped.contains_key("openai/gpt-b"));
        assert!(!capped.contains_key("kimi/k3"));
    }

    #[test]
    fn claude_entries_belong_to_anthropic() {
        let t = now();
        let log =
            vec![json!({"model": "claude-opus-5-5", "at": t - 5, "outcome": "HTTP 429 limit"})];
        let capped = capped_at(&log);
        let (until, error) = log_view(&log, &capped, "anthropic");
        assert_eq!(until, Some(t - 5 + CAPPED_SECONDS));
        assert_eq!(error.as_deref(), Some("HTTP 429 limit"));
        assert_eq!(log_view(&log, &capped, "kimi"), (None, None));
    }

    fn line(at: u64, model: &str, outcome: &str) -> String {
        json!({"at": at, "model": model, "transport": "http", "outcome": outcome,
               "usage": {"input_tokens": 1, "output_tokens": 2}})
        .to_string()
    }

    #[test]
    fn since_parses_ages_and_dates() {
        assert_eq!(parse_since("30m"), Ok(Since::Age(1800)));
        assert_eq!(parse_since("6h"), Ok(Since::Age(21600)));
        assert_eq!(parse_since("7d"), Ok(Since::Age(604800)));
        assert_eq!(parse_since("2026-11-14"), Ok(Since::Date(2026, 11, 14)));
        for bad in ["", "h", "5x", "2026-13-01", "2026-11", "yesterday", "-5m"] {
            assert!(parse_since(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn civil_dates_round_trip() {
        assert_eq!(local::civil(0), (1970, 1, 1));
        // 2026-11-14 is 20771 days after the epoch.
        assert_eq!(local::civil(20771), (2026, 11, 14));
        assert_eq!(local::civil(19782), (2024, 2, 29));
    }

    #[test]
    fn local_midnight_formats_as_midnight() {
        let at = local::midnight(2026, 11, 14);
        assert_eq!(&local::format(at)[..], "2026-11-14 00:00:00");
    }

    #[test]
    fn filters_combine() {
        let e = |m: &str, o: &str, at: u64| serde_json::from_str::<Value>(&line(at, m, o)).unwrap();
        let ok = e("zai/glm-5", "ok", 100);
        let bad = e("zai/glm-5", "HTTP 500", 200);
        let limit = e("openai/gpt-5", "HTTP 429", 300);
        let bare = e("gpt-5", "ok", 400);
        let f = |model: Option<&str>, provider: Option<&str>, errors: bool, since: Option<u64>| {
            LogFilter {
                model: model.map(Into::into),
                provider: provider.map(Into::into),
                errors,
                since,
            }
        };
        assert!(f(Some("zai/"), None, false, None).matches(&ok));
        assert!(!f(Some("zai/"), None, false, None).matches(&limit));
        assert!(f(Some("openai/gpt"), None, false, None).matches(&bare));
        assert!(f(None, Some("openai"), false, None).matches(&bare));
        assert!(!f(None, None, true, None).matches(&ok));
        assert!(f(None, None, true, None).matches(&bad));
        assert!(f(None, None, true, None).matches(&limit));
        assert!(f(None, Some("zai"), true, Some(150)).matches(&bad));
        assert!(!f(None, Some("zai"), true, Some(250)).matches(&bad));
    }

    #[test]
    fn tail_of_a_large_log_returns_the_last_rows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bridge.log");
        let mut text = String::new();
        for i in 0..50_000u64 {
            let outcome = if i % 1000 == 7 { "HTTP 429" } else { "ok" };
            text.push_str(&line(1_000_000 + i, &format!("zai/m{}", i % 3), outcome));
            text.push('\n');
            if i == 25_000 {
                text.push_str("not json\n");
            }
        }
        std::fs::write(&path, &text).unwrap();
        let last = tail_entries(&path, &LogFilter::default(), 20);
        let ats: Vec<u64> = last.iter().map(|e| e["at"].as_u64().unwrap()).collect();
        assert_eq!(ats, (1_049_980..1_050_000).collect::<Vec<_>>());
        // Row cap applies after filtering; an old match is found past many chunks.
        let errors = LogFilter {
            errors: true,
            ..Default::default()
        };
        let ats: Vec<u64> = tail_entries(&path, &errors, 3)
            .iter()
            .map(|e| e["at"].as_u64().unwrap())
            .collect();
        assert_eq!(ats, vec![1_047_007, 1_048_007, 1_049_007]);
        // A since bound stops the read and returns only newer rows.
        let since = LogFilter {
            since: Some(1_049_990),
            ..Default::default()
        };
        assert_eq!(tail_entries(&path, &since, 1000).len(), 10);
        // The whole log is reachable, including the first line.
        assert_eq!(
            tail_entries(&path, &LogFilter::default(), 100_000).len(),
            50_000
        );
    }
}
