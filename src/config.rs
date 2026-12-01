use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Main model ID; empty picks the first model in the catalog.
    pub model: String,
    /// Model for Claude Code's background work (titles, summaries); empty picks a small model.
    #[serde(alias = "small_model")]
    pub background: String,
    /// Default model for subagents that do not name one; empty leaves Claude Code's default.
    pub subagent: String,
    /// Model IDs that Claude Code's opus/sonnet/haiku aliases resolve to.
    pub aliases: Aliases,
    /// Relay Claude models to Anthropic on Claude Code's own sign-in; off until the user opts in.
    pub relay: bool,
    pub upstream_base_url: String,
    /// Context window Claude Code compacts against; 0 uses the catalog value.
    pub context_tokens: u64,
    /// `auto` (WebSocket with HTTP fallback) or `http`.
    pub transport: String,
    /// Claude model whose client-side handling Claude Code applies to other models.
    pub behaves_as: String,
    /// Turn on Claude Code's agent teams, so teammates can run on any model.
    pub teams: bool,
    /// Provider settings and user-defined providers, keyed by provider ID.
    pub providers: BTreeMap<String, ProviderConfig>,
    /// Models to try, in order, when a model fails before producing output.
    pub fallbacks: BTreeMap<String, Vec<String>>,
    /// Accepted from 0.1.0 configs and ignored.
    #[serde(rename = "provider", skip_serializing)]
    #[doc(hidden)]
    pub legacy_provider: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Aliases {
    pub opus: String,
    pub sonnet: String,
    pub haiku: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct ProviderConfig {
    pub name: String,
    /// `anthropic`, `openai-chat` or `openai-responses`; empty uses the built-in value.
    pub protocol: String,
    pub base_url: String,
    /// A key, `$ENV_VAR`, or `!command` printing the key.
    pub api_key: String,
    /// Model IDs to offer when the provider has no usable model list.
    pub models: Vec<String>,
    pub disabled: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            model: String::new(),
            background: String::new(),
            subagent: String::new(),
            aliases: Aliases::default(),
            relay: false,
            upstream_base_url: "https://api.openai.com/v1".to_owned(),
            context_tokens: 0,
            transport: "auto".to_owned(),
            behaves_as: "claude-opus-5-5".to_owned(),
            teams: false,
            providers: BTreeMap::new(),
            fallbacks: BTreeMap::new(),
            legacy_provider: None,
        }
    }
}

fn check_url(name: &str, value: &str) -> Result<()> {
    // URL parsing is local; HTTP also supports loopback and local servers.
    let url = reqwest::Url::parse(value)
        .with_context(|| format!("{name} must be an absolute HTTP or HTTPS URL"))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        bail!("{name} must be an absolute HTTP or HTTPS URL");
    }
    if !url.username().is_empty() || url.password().is_some() {
        bail!("{name} must not contain credentials");
    }
    if url.query().is_some() || url.fragment().is_some() {
        bail!("{name} must not contain a query or fragment");
    }
    Ok(())
}

/// Resolve local state without creating directories or reading credentials.
pub fn state_dir() -> Result<PathBuf> {
    resolve_state_dir(env::var_os("BYOM_HOME"), env::var_os("HOME"))
}

fn resolve_state_dir(state_home: Option<OsString>, home: Option<OsString>) -> Result<PathBuf> {
    if let Some(path) = state_home {
        if path.is_empty() {
            bail!("BYOM_HOME must not be empty");
        }
        return Ok(PathBuf::from(path));
    }
    let home = home
        .filter(|path| !path.is_empty())
        .context("cannot resolve state directory: set BYOM_HOME or HOME")?;
    Ok(PathBuf::from(home).join(".byom"))
}

/// Read only the local config.json. A missing file uses defaults; other errors do not.
pub fn load() -> Result<Config> {
    load_from_path(&state_dir()?.join("config.json"))
}

fn load_from_path(path: &Path) -> Result<Config> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Config::default()),
        Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
    };
    let value: serde_json::Value =
        serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))?;
    if !value.is_object() {
        bail!("configuration in {} must be a JSON object", path.display());
    }
    let config: Config =
        serde_json::from_value(value).with_context(|| format!("parsing {}", path.display()))?;
    config
        .validate()
        .with_context(|| format!("invalid configuration in {}", path.display()))?;
    Ok(config)
}

impl Config {
    pub fn validate(&self) -> Result<()> {
        let names = [
            &self.model,
            &self.background,
            &self.subagent,
            &self.aliases.opus,
            &self.aliases.sonnet,
            &self.aliases.haiku,
        ];
        if names.iter().any(|n| n.trim() != n.as_str()) {
            bail!("model names must not have surrounding whitespace");
        }
        if self
            .legacy_provider
            .as_deref()
            .is_some_and(|p| p != "openai")
        {
            bail!("provider must be openai");
        }
        if !matches!(self.transport.as_str(), "auto" | "http") {
            bail!("transport must be auto or http");
        }
        if self.behaves_as.trim().is_empty() {
            bail!("behaves_as must name a Claude model");
        }
        check_url("upstream_base_url", &self.upstream_base_url)?;
        for (id, provider) in &self.providers {
            if id.is_empty()
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            {
                bail!("provider ID {id:?} may contain only letters, digits, '-', '_' and '.'");
            }
            if !matches!(
                provider.protocol.as_str(),
                "" | "anthropic" | "openai-chat" | "openai-responses"
            ) {
                bail!("providers.{id}.protocol must be anthropic, openai-chat or openai-responses");
            }
            if !provider.base_url.is_empty() {
                check_url(&format!("providers.{id}.base_url"), &provider.base_url)?;
            }
        }
        Ok(())
    }
}

/// Read a setting by dotted path, such as `aliases.haiku` or `providers.zai.models`.
/// Split a dotted setting path; `fallbacks.<model ID>` keeps the model ID whole.
fn key_parts(key: &str) -> Vec<&str> {
    match key.strip_prefix("fallbacks.") {
        Some(model) => vec!["fallbacks", model],
        None => key.split('.').filter(|p| !p.is_empty()).collect(),
    }
}

/// Whether a setting name holds a secret.
fn is_secret_key(name: &str) -> bool {
    name == "api_key" || name == "token" || name.ends_with("_token") || name.ends_with("_key")
}

/// Show a secret as its first 3 and last 4 characters; short secrets only as "(set)".
/// `$VAR` and `!command` references are not secrets and print as written.
pub fn redact(secret: &str) -> String {
    let chars: Vec<char> = secret.chars().collect();
    if secret.is_empty() || secret.starts_with('$') || secret.starts_with('!') {
        secret.to_owned()
    } else if chars.len() < 12 {
        "(set)".into()
    } else {
        let head: String = chars[..3].iter().collect();
        let tail: String = chars[chars.len() - 4..].iter().collect();
        format!("{head}…{tail}")
    }
}

fn redact_value(value: &mut serde_json::Value) {
    use serde_json::Value;
    match value {
        Value::Object(map) => {
            for (name, v) in map.iter_mut() {
                match v {
                    Value::String(s) if is_secret_key(name) => *s = redact(s),
                    _ => redact_value(v),
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(redact_value),
        _ => {}
    }
}

const TOP_KEYS: [&str; 11] = [
    "model",
    "background",
    "subagent",
    "aliases",
    "relay",
    "upstream_base_url",
    "context_tokens",
    "transport",
    "behaves_as",
    "teams",
    "providers",
];
const PROVIDER_FIELDS: [&str; 6] = [
    "name", "protocol", "base_url", "api_key", "models", "disabled",
];
const ALIAS_FIELDS: [&str; 3] = ["opus", "sonnet", "haiku"];

/// Whether a path names a setting that exists in the schema, set or not.
fn is_known_key(parts: &[&str]) -> bool {
    match parts {
        [top] => TOP_KEYS.contains(top) || *top == "fallbacks",
        ["aliases", field] => ALIAS_FIELDS.contains(field),
        ["fallbacks", _] => true,
        ["providers", _] => true,
        ["providers", _, field] => PROVIDER_FIELDS.contains(field),
        _ => false,
    }
}

pub fn cli_get(key: &str, reveal: bool) -> Result<()> {
    let mut value = serde_json::to_value(load()?)?;
    let parts = key_parts(key);
    let found = parts.iter().try_fold(&value, |v, part| v.get(*part));
    let Some(found) = found else {
        if is_known_key(&parts) {
            eprintln!("(unset)");
            return Ok(());
        }
        bail!(
            "no setting {key:?}. Valid keys: {}, fallbacks.<model>. List them with: byom config keys",
            TOP_KEYS.join(", ")
        );
    };
    let secret = parts.last().is_some_and(|name| is_secret_key(name));
    let mut found = found.clone();
    if !reveal {
        if secret && let serde_json::Value::String(s) = &mut found {
            *s = redact(s);
        } else {
            redact_value(&mut found);
        }
    }
    value = found;
    match value {
        serde_json::Value::String(s) if s.is_empty() => eprintln!("(unset)"),
        serde_json::Value::String(s) => println!("{s}"),
        other => println!("{}", serde_json::to_string_pretty(&other)?),
    }
    Ok(())
}

/// Print every settable key with a one-line description and its current value.
pub fn cli_keys() -> Result<()> {
    let config = load()?;
    let value = serde_json::to_value(&config)?;
    let show = |parts: &[&str]| -> String {
        let leaf = parts.last().copied().unwrap_or("");
        match parts.iter().try_fold(&value, |v, p| v.get(*p)) {
            Some(serde_json::Value::String(s)) if s.is_empty() => "(unset)".into(),
            Some(serde_json::Value::String(s)) if is_secret_key(leaf) => redact(s),
            Some(serde_json::Value::String(s)) => s.clone(),
            Some(serde_json::Value::Array(a)) if a.is_empty() => "(unset)".into(),
            Some(serde_json::Value::Array(a)) => a
                .iter()
                .filter_map(|v| v.as_str())
                .collect::<Vec<_>>()
                .join(","),
            Some(other) => other.to_string(),
            None => "(unset)".into(),
        }
    };
    let rows: Vec<(String, String, &str)> = vec![
        ("model", "Main model; empty picks a default"),
        ("background", "Model for titles and summaries"),
        ("subagent", "Model for subagents that name none"),
        ("aliases.opus", "Model the opus alias resolves to"),
        ("aliases.sonnet", "Model the sonnet alias resolves to"),
        ("aliases.haiku", "Model the haiku alias resolves to"),
        (
            "relay",
            "Relay Claude models on Claude Code's sign-in (true/false)",
        ),
        ("upstream_base_url", "ChatGPT-compatible base URL"),
        (
            "context_tokens",
            "Compaction window; 0 uses the catalog value",
        ),
        ("transport", "ChatGPT transport: auto or http"),
        ("behaves_as", "Claude model whose handling other models get"),
        ("teams", "Turn on Claude Code agent teams (true/false)"),
    ]
    .into_iter()
    .map(|(k, d)| (k.to_owned(), show(&k.split('.').collect::<Vec<_>>()), d))
    .collect();
    let mut rows = rows;
    let provider_docs = [
        ("name", "Display name"),
        ("protocol", "anthropic, openai-chat or openai-responses"),
        ("base_url", "API base URL"),
        ("api_key", "Key, $ENV_VAR or !command"),
        ("models", "Models to offer, comma-separated"),
        ("disabled", "Hide this provider (true/false)"),
    ];
    for id in config.providers.keys() {
        for (field, doc) in provider_docs {
            let key = format!("providers.{id}.{field}");
            let shown = show(&["providers", id, field]);
            rows.push((key, shown, doc));
        }
    }
    for model in config.fallbacks.keys() {
        let shown = show(&["fallbacks", model]);
        rows.push((
            format!("fallbacks.{model}"),
            shown,
            "Models to try in order when this one fails",
        ));
    }
    // Description sits on its own line so rows stay narrow; long values are cut.
    for (key, shown, doc) in &rows {
        println!("{key}  {}", truncate(shown, 30));
        println!("    {doc}");
    }
    println!();
    println!("Also settable, once per provider or model:");
    for (field, doc) in provider_docs {
        println!("  providers.<id>.{field:<9} {doc}");
    }
    println!("  fallbacks.<model>        Models to try in order when this one fails");
    Ok(())
}

/// Cut `s` to `max` characters, ending in an ellipsis when shortened.
fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let head: String = s.chars().take(max - 1).collect();
    format!("{head}…")
}

/// Parse a command-line value for a setting: booleans and numbers where the schema expects
/// them, comma-separated lists for list settings, strings otherwise.
fn parse_value(key: &str, value: &str) -> serde_json::Value {
    use serde_json::Value;
    let leaf = key.rsplit('.').next().unwrap_or(key);
    if leaf == "models" || key.starts_with("fallbacks.") {
        return Value::Array(
            value
                .split(',')
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(|v| Value::String(v.into()))
                .collect(),
        );
    }
    match value {
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
        _ => value
            .parse::<u64>()
            .ok()
            .filter(|_| leaf == "context_tokens")
            .map(Value::from)
            .unwrap_or_else(|| Value::String(value.into())),
    }
}

/// The model IDs a setting must name, for settings that hold model IDs.
fn model_ids_in(key: &str, value: &str) -> Vec<String> {
    let parts = key_parts(key);
    match parts.as_slice() {
        ["model" | "background" | "subagent"] | ["aliases", "opus" | "sonnet" | "haiku"] => {
            vec![value.to_owned()]
        }
        ["fallbacks", model] => std::iter::once((*model).to_owned())
            .chain(
                value
                    .split(',')
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(str::to_owned),
            )
            .collect(),
        _ => Vec::new(),
    }
}

/// Roster IDs plus models named in config, as `provider/model`.
fn known_models(config: &Config, roster: &[crate::catalog::Entry]) -> Vec<String> {
    let mut known: Vec<String> = roster.iter().map(|e| e.id.clone()).collect();
    for provider in crate::providers::all(config) {
        known.extend(
            provider
                .models
                .iter()
                .map(|m| format!("{}/{m}", provider.id)),
        );
    }
    known.sort();
    known.dedup();
    known
}

/// Why a model ID is not allowed, or `None` when it is.
///
/// Allowed: a model of a configured provider (saved key, sign-in, config entry or a roster
/// for a local server) that is in that provider's list, when byom has one.
fn model_problem(config: &Config, roster: &[crate::catalog::Entry], id: &str) -> Option<String> {
    use crate::providers::{Auth, CLAUDE_PROVIDER};
    if id.is_empty() {
        return None;
    }
    let id = crate::providers::canonical(id);
    let (provider_id, name) = crate::providers::split(&id);
    let Some(provider) = crate::providers::find(config, provider_id) else {
        return Some(format!(
            "provider {provider_id:?} is not one byom knows or has configured"
        ));
    };
    let listed: Vec<&str> = provider
        .models
        .iter()
        .map(String::as_str)
        .chain(
            roster
                .iter()
                .filter(|e| e.provider == provider_id)
                .map(|e| crate::providers::split(&e.id).1),
        )
        .collect();
    let configured = config.providers.contains_key(provider_id)
        || crate::providers::api_key(config, &provider)
            .ok()
            .flatten()
            .is_some()
        || (provider.auth == Auth::ClaudeCode && config.relay)
        || (provider.auth == Auth::ChatGpt
            && crate::store::auth::get(provider_id)
                .ok()
                .flatten()
                .is_some())
        || (provider.auth == Auth::None && !listed.is_empty());
    if !configured {
        return Some(if provider_id == CLAUDE_PROVIDER {
            "Claude models are not available: turn on the relay (`byom config set relay true`) or save an Anthropic key (`byom login anthropic`)".to_owned()
        } else {
            format!("provider {provider_id:?} is not set up (`byom login {provider_id}`)")
        });
    }
    if !listed.is_empty() && !listed.contains(&name) {
        return Some(format!("{provider_id:?} has no model {name:?}"));
    }
    None
}

/// IDs in this setting that are not allowed, each with the reason.
fn unknown_models(
    config: &Config,
    roster: &[crate::catalog::Entry],
    key: &str,
    value: &str,
) -> Vec<(String, String)> {
    model_ids_in(key, value)
        .into_iter()
        .filter_map(|id| model_problem(config, roster, &id).map(|why| (id, why)))
        .collect()
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.to_lowercase().chars().collect();
    let b: Vec<char> = b.to_lowercase().chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let above = row[j + 1];
            row[j + 1] = (diagonal + usize::from(ca != cb))
                .min(above + 1)
                .min(row[j] + 1);
            diagonal = above;
        }
    }
    row[b.len()]
}

fn describe_unknown(id: &str, why: &str, known: &[String]) -> String {
    let limit = (id.chars().count() / 2).max(3);
    let mut near: Vec<(usize, &String)> = known
        .iter()
        .map(|k| {
            let name = k.split_once('/').map_or(k.as_str(), |(_, n)| n);
            (edit_distance(id, k).min(edit_distance(id, name)), k)
        })
        .filter(|(d, _)| *d <= limit)
        .collect();
    near.sort();
    let mut message = format!("{id:?} is not allowed: {why}.");
    if !near.is_empty() {
        let list: Vec<&str> = near.iter().take(3).map(|(_, k)| k.as_str()).collect();
        message.push_str(&format!(" Did you mean: {}?", list.join(", ")));
    }
    message
}

/// Set (or with `None`, remove) a setting, validating the result before writing.
pub fn cli_set(key: &str, value: Option<&str>, force: bool) -> Result<()> {
    use serde_json::{Map, Value};
    let path = state_dir()?.join("config.json");
    let mut root = match crate::store::read_private(&path)? {
        Some(bytes) => serde_json::from_slice::<Value>(&bytes).context("parsing config.json")?,
        None => Value::Object(Map::new()),
    };
    let parts = key_parts(key);
    let Some((last, parents)) = parts.split_last() else {
        bail!("empty setting name");
    };
    let mut node = &mut root;
    for part in parents {
        let map = node
            .as_object_mut()
            .context("setting path crosses a non-object value")?;
        node = map
            .entry(part.to_string())
            .or_insert_with(|| Value::Object(Map::new()));
    }
    let map = node
        .as_object_mut()
        .context("setting path crosses a non-object value")?;
    match value {
        Some(value) => {
            map.insert(last.to_string(), parse_value(key, value));
        }
        None => {
            map.remove(*last);
        }
    }
    let config: Config = serde_json::from_value(root.clone())
        .with_context(|| format!("{key:?} is not a valid setting"))?;
    config.validate()?;
    if let Some(value) = value {
        let bad = unknown_models(&config, &crate::catalog::roster_cached(), key, value);
        if !bad.is_empty() {
            let known = known_models(&config, &crate::catalog::roster_cached());
            let message = bad
                .iter()
                .map(|(id, why)| describe_unknown(id, why, &known))
                .collect::<Vec<_>>()
                .join("\n");
            let rule = "A model must be provider/model of a configured provider, and in its model list when byom has one.";
            let message = if crate::catalog::roster_cached().is_empty() {
                format!(
                    "{message}\n{rule}\nbyom has no model list yet; run `byom models --refresh` after signing in."
                )
            } else {
                format!("{message}\n{rule}\nRefresh the model list with `byom models --refresh`.")
            };
            if !force {
                bail!("{message}\nNothing was written. Use --force to write it anyway.");
            }
            eprintln!("warning: {message}\nWriting it anyway (--force).");
        }
    }
    crate::store::write_private(
        &path,
        format!("{}\n", serde_json::to_string_pretty(&root)?).as_bytes(),
    )?;
    match value {
        Some(value) if is_secret_key(key.rsplit('.').next().unwrap_or(key)) => {
            println!("{key} = {}", redact(value))
        }
        Some(value) => println!("{key} = {value}"),
        None => println!("{key} reset to default"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_json(json: &str) -> Result<Config> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("config.json");
        fs::write(&path, json)?;
        load_from_path(&path)
    }

    #[test]
    fn defaults_match_contract() {
        let config = Config::default();
        assert_eq!(config.model, "");
        assert!(!config.relay);
        assert!(!config.teams);
        assert_eq!(config.upstream_base_url, "https://api.openai.com/v1");
        assert_eq!(config.transport, "auto");
        config.validate().unwrap();
    }

    #[test]
    fn state_directory_override_and_fallback() {
        assert_eq!(
            resolve_state_dir(Some("/custom/state".into()), Some("/home/user".into())).unwrap(),
            PathBuf::from("/custom/state")
        );
        assert_eq!(
            resolve_state_dir(None, Some("/home/user".into())).unwrap(),
            PathBuf::from("/home/user/.byom")
        );
        assert!(resolve_state_dir(Some("".into()), Some("/home/user".into())).is_err());
        assert!(resolve_state_dir(None, None).is_err());
        assert!(resolve_state_dir(None, Some("".into())).is_err());
    }

    #[test]
    fn absent_file_defaults_without_creating_state() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("absent");
        assert_eq!(
            load_from_path(&state.join("config.json")).unwrap(),
            Config::default()
        );
        assert!(!state.exists());
    }

    #[test]
    fn partial_config_uses_defaults() {
        let config = read_json(r#"{"model":"custom-model"}"#).unwrap();
        assert_eq!(config.model, "custom-model");
        assert_eq!(read_json("{}").unwrap(), Config::default());
    }

    #[test]
    fn loads_complete_local_config() {
        let config = read_json(r#"{"model":"local","provider":"openai","upstream_base_url":"http://127.0.0.1:1234/v1","context_tokens":8192}"#).unwrap();
        assert_eq!(config.model, "local");
        assert_eq!(config.upstream_base_url, "http://127.0.0.1:1234/v1");
        assert_eq!(config.context_tokens, 8192);
    }

    #[test]
    fn rejects_malformed_unknown_and_invalid_settings() {
        for json in [
            "",
            "{",
            "null",
            "[]",
            r#"{"modle":"typo"}"#,
            r#"{"model":"  "}"#,
            r#"{"provider":"unsupported"}"#,
            r#"{"transport":"carrier-pigeon"}"#,
            r#"{"context_tokens":-1}"#,
            r#"{"context_tokens":"200000"}"#,
            r#"{"upstream_base_url":"/v1"}"#,
            r#"{"upstream_base_url":"ftp://example.com/v1"}"#,
            r#"{"upstream_base_url":"https://user:secret@example.com/v1"}"#,
            r#"{"upstream_base_url":"https://example.com/v1?key=secret"}"#,
            r#"{"upstream_base_url":"https://example.com/v1#fragment"}"#,
        ] {
            assert!(read_json(json).is_err(), "accepted {json:?}");
        }
    }

    #[test]
    fn cli_values_follow_the_schema() {
        assert_eq!(parse_value("relay", "false"), serde_json::json!(false));
        assert_eq!(
            parse_value("context_tokens", "128000"),
            serde_json::json!(128000)
        );
        assert_eq!(parse_value("model", "123"), serde_json::json!("123"));
        assert_eq!(
            parse_value("providers.zai.models", "glm-5, glm-4.7"),
            serde_json::json!(["glm-5", "glm-4.7"])
        );
        assert_eq!(
            parse_value("fallbacks.openai/gpt-6-astra", "openai/gpt-5.6-sol"),
            serde_json::json!(["openai/gpt-5.6-sol"])
        );
    }

    #[test]
    fn redaction_keeps_references_and_hides_keys() {
        assert_eq!(redact("sk-abcdefghijklmnop1234"), "sk-…1234");
        assert_eq!(redact("abcdefghijk"), "(set)");
        assert_eq!(redact("abcdefghijkl"), "abc…ijkl");
        assert_eq!(redact("$MY_KEY"), "$MY_KEY");
        assert_eq!(redact("!pass show k"), "!pass show k");
        assert_eq!(redact(""), "");
    }

    #[test]
    fn model_settings_are_found_by_key() {
        assert_eq!(model_ids_in("model", "a/b"), ["a/b"]);
        assert_eq!(
            model_ids_in("fallbacks.x/y", "a/b, c/d"),
            ["x/y", "a/b", "c/d"]
        );
        assert!(model_ids_in("relay", "true").is_empty());
        assert!(model_ids_in("providers.zai.models", "q").is_empty());
        assert_eq!(edit_distance("kitten", "sitting"), 3);
    }

    #[test]
    fn io_errors_do_not_fall_back() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load_from_path(dir.path()).is_err());
    }
}
