//! `byom routes`: roles, aliases, fallbacks and local-only folders on one screen.
use std::collections::HashMap;
use std::path::Path;

use anyhow::Result;
use serde_json::{Value, json};

use crate::catalog::Entry;
use crate::config::Config;
use crate::launch::Plan;
use crate::pathrules::PathRules;
use crate::providers::{Auth, Provider};

const DEFAULT: &str = "(Claude Code default)";
const NONE: &str = "(no model available)";
const READY: &str = "ready";

/// Whether the provider has a usable sign-in, key or running server. `claude`: Claude models
/// are usable in a session, through the relay on Claude Code's sign-in or an Anthropic key.
fn provider_status(config: &Config, provider: &Provider, claude: bool) -> &'static str {
    let has_key = || {
        crate::providers::api_key(config, provider)
            .ok()
            .flatten()
            .is_some()
    };
    let signed_in = match provider.auth {
        Auth::ClaudeCode => claude,
        Auth::ChatGpt => crate::store::auth::get(&provider.id)
            .ok()
            .flatten()
            .is_some(),
        // The offline check comes first so a `!command` key runs once.
        Auth::ApiKey if crate::providers::offline(provider) => {
            return if has_key() {
                "provider offline"
            } else {
                "provider not signed in"
            };
        }
        Auth::ApiKey => has_key(),
        Auth::None => {
            return if crate::providers::reachable(provider) {
                READY
            } else {
                "provider offline"
            };
        }
    };
    if signed_in {
        READY
    } else {
        "provider not signed in"
    }
}

type Cache = HashMap<String, &'static str>;

/// Status of one model ID: `ready`, `unknown model`, `provider not signed in` or `provider offline`.
fn model_status(
    config: &Config,
    roster: &[Entry],
    cache: &mut Cache,
    model: &str,
    claude: bool,
) -> &'static str {
    let model = crate::providers::canonical(model);
    let (id, name) = crate::providers::split(&model);
    let Some(provider) = crate::providers::find(config, id) else {
        return "unknown model";
    };
    // Resolve each provider once: a key command or server probe can be slow.
    let status = *cache
        .entry(provider.id.clone())
        .or_insert_with(|| provider_status(config, &provider, claude));
    if status != READY || crate::providers::is_claude(&model) {
        return status;
    }
    let configured = config.providers.get(id).map(|c| &c.models);
    let mut known = provider
        .models
        .iter()
        .chain(configured.into_iter().flatten())
        .map(String::as_str)
        .chain(
            roster
                .iter()
                .filter(|e| e.provider == id)
                .map(|e| crate::providers::split(&e.id).1),
        )
        .peekable();
    // A provider with no known model list cannot disprove a name.
    if known.peek().is_none() || known.any(|m| m == name) {
        READY
    } else {
        "unknown model"
    }
}

fn entry(
    config: &Config,
    roster: &[Entry],
    cache: &mut Cache,
    model: &str,
    auto: bool,
    claude: bool,
) -> Value {
    let model = model.trim();
    if model.is_empty() {
        return json!({"model": null, "provider": null, "status": READY});
    }
    let model = crate::providers::canonical(model);
    json!({
        "model": model,
        "provider": crate::providers::split(&model).0,
        "status": model_status(config, roster, cache, &model, claude),
        "auto": auto,
    })
}

/// The model a slot runs on at launch: the plan's pick, and whether the plan chose it.
fn slot(
    set: &str,
    planned: Option<&Plan>,
    from_plan: impl Fn(&Plan) -> &Option<String>,
) -> (String, bool) {
    match planned {
        Some(p) => {
            let value = from_plan(p).clone().unwrap_or_default();
            let auto = set.trim().is_empty() && !value.is_empty();
            (value, auto)
        }
        None => (set.to_owned(), false),
    }
}

/// The routing picture as JSON; `Err` carries the path-rules problem and the rules used instead.
pub fn build(
    config: &Config,
    roster: &[Entry],
    rules: &std::result::Result<PathRules, String>,
    paths: (&Path, &Path),
    launch: &std::result::Result<Plan, String>,
) -> Value {
    let mut cache = Cache::new();
    let planned = launch.as_ref().ok();
    // The plan knows whether Claude Code is signed in or an Anthropic key is set.
    let claude = planned.is_some_and(|p| p.claude);
    let mut one = |set: &str, f: fn(&Plan) -> &Option<String>| {
        let (model, auto) = slot(set, planned, f);
        entry(config, roster, &mut cache, &model, auto, claude)
    };
    // Launch sets the haiku alias and the background role to the same model.
    let roles = json!({
        "main": one(&config.model, |p| &p.model),
        "background": one(&config.background, |p| &p.background),
        "subagent": one(&config.subagent, |p| &p.subagent),
    });
    let aliases = json!({
        "opus": one(&config.aliases.opus, |p| &p.opus),
        "sonnet": one(&config.aliases.sonnet, |p| &p.sonnet),
        "haiku": one(&config.aliases.haiku, |p| &p.background),
    });
    let mut fallbacks = serde_json::Map::new();
    for (model, then) in &config.fallbacks {
        let then: Vec<Value> = then
            .iter()
            .map(|m| entry(config, roster, &mut cache, m, false, claude))
            .collect();
        let head = entry(config, roster, &mut cache, model, false, claude);
        fallbacks.insert(
            model.clone(),
            json!({"status": head["status"], "then": then}),
        );
    }
    let mut problems: Vec<String> = Vec::new();
    if let Err(why) = launch {
        problems.push(format!("launch: {why}"));
    }
    for (slot, v) in roles.as_object().into_iter().flatten() {
        note(&mut problems, &format!("role {slot}"), v);
    }
    for (slot, v) in aliases.as_object().into_iter().flatten() {
        note(&mut problems, &format!("alias {slot}"), v);
    }
    for (model, v) in &fallbacks {
        if v["status"] != READY {
            problems.push(format!(
                "fallback {model}: {}",
                v["status"].as_str().unwrap_or("")
            ));
        }
        for t in v["then"].as_array().into_iter().flatten() {
            note(&mut problems, &format!("fallback {model}"), t);
        }
    }
    let local_only: Vec<Value> = match rules {
        Ok(r) => r
            .local_only
            .iter()
            .map(|p| json!({"path": p, "allowed": "local models only"}))
            .collect(),
        Err(problem) => {
            problems.push(problem.clone());
            Vec::new()
        }
    };
    json!({
        "roles": roles,
        "aliases": aliases,
        "fallbacks": fallbacks,
        "local_only": local_only,
        "local_providers": rules.as_ref().map(|r| json!(r.local_providers)).unwrap_or(Value::Null),
        "launch_error": launch.as_ref().err(),
        "problems": problems,
        "sources": {"config": paths.0, "path_rules": paths.1},
    })
}

fn note(problems: &mut Vec<String>, slot: &str, v: &Value) {
    if v["status"] != READY {
        problems.push(format!(
            "{slot}: {}: {}",
            v["model"].as_str().unwrap_or(""),
            v["status"].as_str().unwrap_or("")
        ));
    }
}

fn mark(v: &Value) -> String {
    match v["status"].as_str() {
        Some(READY) | None => String::new(),
        Some(s) => format!(" ({s})"),
    }
}

fn unset(view: &Value) -> &'static str {
    if view["launch_error"].is_null() {
        DEFAULT
    } else {
        NONE
    }
}

fn auto(v: &Value) -> &'static str {
    if v["auto"] == true { " (auto)" } else { "" }
}

fn describe(view: &Value, v: &Value) -> String {
    match v["model"].as_str() {
        None => unset(view).to_owned(),
        Some(m) => format!(
            "{m} ({}){}{}",
            v["provider"].as_str().unwrap_or(""),
            status_tail(v),
            auto(v)
        ),
    }
}

fn status_tail(v: &Value) -> String {
    match v["status"].as_str() {
        Some(READY) => " ready".to_owned(),
        Some(s) => format!(" {s}"),
        None => String::new(),
    }
}

/// The plain-text screen for a view built by `build`.
pub fn render(view: &Value) -> String {
    let mut out = String::new();
    out.push_str("Roles\n");
    for slot in ["main", "background", "subagent"] {
        out.push_str(&format!(
            "  {slot:<11} {}\n",
            describe(view, &view["roles"][slot])
        ));
    }
    out.push_str("\nAliases\n");
    for slot in ["opus", "sonnet", "haiku"] {
        let v = &view["aliases"][slot];
        let text = match v["model"].as_str() {
            None => unset(view).to_owned(),
            Some(m) => format!("{m}{}{}", mark(v), auto(v)),
        };
        out.push_str(&format!("  {slot:<11} {text}\n"));
    }
    out.push_str("\nFallbacks\n");
    match view["fallbacks"].as_object().filter(|m| !m.is_empty()) {
        None => out.push_str("  (none)\n"),
        Some(map) => {
            for (model, v) in map {
                let mut line = format!("{model}{}", mark(v));
                for t in v["then"].as_array().into_iter().flatten() {
                    line.push_str(&format!(
                        " -> {}{}",
                        t["model"].as_str().unwrap_or(""),
                        mark(t)
                    ));
                }
                out.push_str(&format!("  {line}\n"));
            }
        }
    }
    out.push_str("\nLocal-only folders\n");
    match view["local_only"].as_array().filter(|a| !a.is_empty()) {
        None if view["local_providers"].is_null() => {}
        None => out.push_str("  (none)\n"),
        Some(list) => {
            let providers: Vec<&str> = view["local_providers"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let tail = if providers.is_empty() {
                "loopback".to_owned()
            } else {
                format!("{}, loopback", providers.join(", "))
            };
            for f in list {
                out.push_str(&format!(
                    "  {}  {} ({tail})\n",
                    f["path"].as_str().unwrap_or(""),
                    f["allowed"].as_str().unwrap_or(""),
                ));
            }
        }
    }
    for p in view["problems"].as_array().into_iter().flatten() {
        let p = p.as_str().unwrap_or("");
        if p.contains("fix the file or remove it") {
            out.push_str(&format!("  {p}\n"));
        }
    }
    out.push_str(&format!(
        "\nFrom {} and {}\n",
        view["sources"]["config"].as_str().unwrap_or(""),
        view["sources"]["path_rules"].as_str().unwrap_or("")
    ));
    out
}

/// `byom routes [--json]`; exits 1 when path-rules.json is malformed, after printing the rest.
pub fn run(json_output: bool) -> Result<()> {
    let config = crate::config::load()?;
    let roster = crate::catalog::roster_cached();
    let config_path = crate::store::config_path()?;
    let rules_path = crate::pathrules::rules_path()?;
    let rules = crate::pathrules::load_from(&rules_path)
        .map_err(|e| crate::pathrules::describe_error(&rules_path, &e));
    let launch = crate::launch::current_plan(&config).map_err(|e| format!("{e:#}"));
    let view = build(
        &config,
        &roster,
        &rules,
        (&config_path, &rules_path),
        &launch,
    );
    if json_output {
        println!("{}", serde_json::to_string_pretty(&view)?);
    } else {
        print!("{}", render(&view));
    }
    if rules.is_err() {
        std::process::exit(1);
    }
    Ok(())
}
