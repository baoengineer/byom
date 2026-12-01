//! Folders that must use a local model only, read from `path-rules.json` in the byom state dir:
//! `{"local_only": ["~/notes", "/work/client"], "local_providers": ["ollama", "lmstudio"]}`.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::config::Config;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct PathRules {
    /// Folders; a path equal to or under one is covered. `~` expands to the home directory.
    pub local_only: Vec<String>,
    /// Provider IDs that count as local. Providers on a loopback address count too, except a
    /// local proxy that forwards to a cloud service.
    pub local_providers: Vec<String>,
}

impl Default for PathRules {
    fn default() -> Self {
        Self {
            local_only: Vec::new(),
            local_providers: vec!["ollama".into(), "lmstudio".into()],
        }
    }
}

pub fn rules_path() -> Result<PathBuf> {
    Ok(crate::store::home()?.join("path-rules.json"))
}

/// A missing file means no rules; a malformed one is an error, so a typo never opens a folder.
pub fn load() -> Result<PathRules> {
    load_from(&rules_path()?)
}

pub fn load_from(path: &Path) -> Result<PathRules> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(PathRules::default()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let rules: PathRules =
        serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))?;
    if rules.local_only.iter().any(|f| f.trim().is_empty()) {
        bail!("local_only in {} has an empty folder", path.display());
    }
    if let Some(f) = rules.local_only.iter().find(|f| {
        let f = f.trim();
        !(f.starts_with('/') || f == "~" || f.starts_with("~/"))
    }) {
        bail!(
            "local_only entry {f:?} in {} is relative; use an absolute or ~/ path",
            path.display()
        );
    }
    Ok(rules)
}

/// Absolute path with every symlink followed in order, so `link/..` is the link target's parent.
/// Components that do not exist are kept as written.
fn resolve(path: &Path, cwd: &Path, home: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    let joined = if text == "~" {
        home.to_path_buf()
    } else if let Some(rest) = text.strip_prefix("~/") {
        home.join(rest)
    } else if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    let mut pending: VecDeque<OsString> = joined
        .components()
        .map(|c| c.as_os_str().to_owned())
        .collect();
    let mut out = PathBuf::new();
    let mut hops = 0;
    while let Some(part) = pending.pop_front() {
        let part_path = Path::new(&part);
        match part_path.components().next() {
            Some(Component::RootDir | Component::Prefix(_)) => out = PathBuf::from(&part),
            Some(Component::ParentDir) => {
                out.pop();
            }
            Some(Component::CurDir) | None => {}
            Some(_) => {
                let next = out.join(&part);
                let link = fs::symlink_metadata(&next)
                    .ok()
                    .filter(|m| m.file_type().is_symlink());
                match link.and_then(|_| fs::read_link(&next).ok()) {
                    Some(target) if hops < 40 => {
                        hops += 1;
                        for c in target.components().rev() {
                            pending.push_front(c.as_os_str().to_owned());
                        }
                    }
                    _ => out = next,
                }
            }
        }
    }
    out
}

/// macOS volumes are case-insensitive by default; compare folded there.
fn fold(path: PathBuf) -> PathBuf {
    if cfg!(target_os = "macos") {
        {
            use unicode_normalization::UnicodeNormalization;
            PathBuf::from(
                path.to_string_lossy()
                    .nfc()
                    .collect::<String>()
                    .to_lowercase(),
            )
        }
    } else {
        path
    }
}

impl PathRules {
    /// The listed folder that covers `path`, if any.
    pub fn covering(&self, path: &Path, cwd: &Path, home: &Path) -> Option<String> {
        let target = fold(resolve(path, cwd, home));
        self.local_only
            .iter()
            .find(|folder| target.starts_with(fold(resolve(Path::new(folder.trim()), cwd, home))))
            .cloned()
    }

    /// Whether a model ID runs on this machine.
    pub fn is_local(&self, config: &Config, model: &str) -> bool {
        let (provider, _) = crate::providers::split(model);
        if crate::providers::is_claude(model) {
            return false;
        }
        if self.local_providers.iter().any(|p| p == provider) {
            return true;
        }
        // CLIProxyAPI listens on loopback but sends every request on to OpenAI.
        if provider == crate::codexproxy::ID {
            return false;
        }
        crate::providers::find(config, provider)
            .and_then(|p| reqwest::Url::parse(&p.base_url).ok())
            .and_then(|u| u.host_str().map(crate::providers::is_local_host))
            .unwrap_or(false)
    }

    /// The home directory `~` expands to. An error when folders are listed and HOME is unset,
    /// since `~` entries and paths would then match nothing.
    pub fn home(&self) -> Result<PathBuf> {
        match std::env::var_os("HOME").filter(|h| !h.is_empty()) {
            Some(home) => Ok(PathBuf::from(home)),
            None if self.local_only.is_empty() => Ok(PathBuf::new()),
            None => bail!("HOME is not set, so local-only folders cannot be resolved"),
        }
    }

    /// The models with each one's configured fallbacks after it, since a failed request moves
    /// on to them.
    pub fn with_fallbacks(config: &Config, models: &[String]) -> Vec<String> {
        let mut out = Vec::new();
        for model in models {
            out.push(model.clone());
            if let Some(then) = config.fallbacks.get(model) {
                out.extend(then.iter().map(|m| crate::providers::canonical(m)));
            }
        }
        out
    }

    /// Refuse when any model is not local and cwd or a path is under a listed folder.
    pub fn check(
        &self,
        config: &Config,
        models: &[&str],
        cwd: &Path,
        paths: &[PathBuf],
        home: &Path,
    ) -> Result<()> {
        let hit = std::iter::once(cwd)
            .chain(paths.iter().map(PathBuf::as_path))
            .find_map(|p| self.covering(p, cwd, home).map(|f| (p, f)));
        let Some((path, folder)) = hit else {
            return Ok(());
        };
        if models.is_empty() {
            bail!(
                "{} is under {folder}, which is local-only; no model is set, so it counts as cloud. Pass --model with a local model such as ollama/<name>.",
                path.display()
            );
        }
        if let Some(model) = models.iter().find(|m| !self.is_local(config, m)) {
            bail!(
                "{} is under {folder}, which is local-only; refusing cloud model {model}. Use a local model such as ollama/<name>.",
                path.display()
            );
        }
        Ok(())
    }
}

/// One line for a path-rules.json problem: the file, the parse error with line and column, the fix.
pub fn describe_error(path: &Path, error: &anyhow::Error) -> String {
    let cause = match error
        .chain()
        .find_map(|e| e.downcast_ref::<serde_json::Error>())
    {
        Some(parse) => format!("{}: {parse}", path.display()),
        None => format!("{error:#}"),
    };
    format!("{cause}; fix the file or remove it")
}

/// `byom check-paths`: exit nonzero (2, the hook refusal code) when the rule is violated.
pub fn run(model: Option<String>, paths: Vec<PathBuf>, explain: bool) -> Result<()> {
    let refuse = |e: anyhow::Error| -> ! {
        eprintln!("byom: {e:#}");
        std::process::exit(2)
    };
    let config = crate::config::load().unwrap_or_else(|e| refuse(e));
    let rules = load().unwrap_or_else(|e| refuse(e));
    // Exit 1 would let a hook's tool call run, so every failure here refuses.
    let cwd = std::env::current_dir()
        .unwrap_or_else(|e| refuse(anyhow::anyhow!("cannot read the current folder: {e}")));
    let home = rules.home().unwrap_or_else(|e| refuse(e));
    let model = model
        .or_else(|| std::env::var("ANTHROPIC_MODEL").ok())
        .filter(|m| !m.is_empty())
        .or_else(|| (!config.model.is_empty()).then(|| config.model.clone()))
        .map(|m| crate::providers::canonical(&m));
    let chain = PathRules::with_fallbacks(&config, &model.clone().into_iter().collect::<Vec<_>>());
    let models: Vec<&str> = chain.iter().map(String::as_str).collect();
    let source = rules_path()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    rules
        .check(&config, &models, &cwd, &paths, &home)
        .unwrap_or_else(|e| {
            if explain {
                let rule = std::iter::once(cwd.as_path())
                    .chain(paths.iter().map(PathBuf::as_path))
                    .find_map(|p| rules.covering(p, &cwd, &home))
                    .unwrap_or_default();
                refuse(anyhow::anyhow!(
                    "{e} Rule: local_only entry {rule} in {source}."
                ))
            }
            refuse(e)
        });
    if explain {
        print!(
            "{}",
            explain_allowed(&rules, model.as_deref(), &cwd, &paths, &home, &source)
        );
    }
    Ok(())
}

/// The `allowed:` lines for `check-paths --explain`, one per path (or the current folder).
pub fn explain_allowed(
    rules: &PathRules,
    model: Option<&str>,
    cwd: &Path,
    paths: &[PathBuf],
    home: &Path,
    source: &str,
) -> String {
    let model = model.unwrap_or("(no model set)");
    let targets: Vec<&Path> = if paths.is_empty() {
        vec![cwd]
    } else {
        paths.iter().map(PathBuf::as_path).collect()
    };
    targets
        .into_iter()
        .map(|p| match rules.covering(p, cwd, home) {
            Some(rule) => format!(
                "allowed: {model} may read {} (local_only entry {rule} in {source} covers it, and the model is local)\n",
                p.display()
            ),
            None => format!(
                "allowed: {model} may read {} (no local_only rule covers it)\n",
                p.display()
            ),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(folders: &[&str]) -> PathRules {
        PathRules {
            local_only: folders.iter().map(|f| f.to_string()).collect(),
            ..PathRules::default()
        }
    }

    #[test]
    fn covers_folder_children_but_not_siblings() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        fs::create_dir_all(home.join("vault/sub")).unwrap();
        fs::create_dir_all(home.join("vault-old")).unwrap();
        let r = rules(&["~/vault"]);
        let cwd = home.join("elsewhere");
        assert!(r.covering(&home.join("vault"), &cwd, &home).is_some());
        assert!(
            r.covering(&home.join("vault/sub/new.txt"), &cwd, &home)
                .is_some()
        );
        assert!(r.covering(&home.join("vault-old"), &cwd, &home).is_none());
        assert!(
            r.covering(&home.join("vault/../vault-old/x"), &cwd, &home)
                .is_none()
        );
        assert!(
            r.covering(Path::new("../vault/a"), &home.join("elsewhere"), &home)
                .is_some()
        );
    }

    #[test]
    fn symlink_into_a_listed_folder_is_covered() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        fs::create_dir_all(home.join("vault")).unwrap();
        std::os::unix::fs::symlink(home.join("vault"), home.join("link")).unwrap();
        let r = rules(&["~/vault"]);
        assert!(r.covering(&home.join("link/a.txt"), &home, &home).is_some());
    }

    #[test]
    fn symlink_followed_before_dotdot() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        fs::create_dir_all(home.join("vault/sub")).unwrap();
        fs::create_dir_all(home.join("open")).unwrap();
        std::os::unix::fs::symlink(home.join("vault/sub"), home.join("open/lk")).unwrap();
        let r = rules(&["~/vault"]);
        assert!(
            r.covering(Path::new("open/lk/../x"), &home, &home)
                .is_some()
        );
        assert!(r.covering(Path::new("open/../x"), &home, &home).is_none());
    }

    #[test]
    fn no_model_counts_as_cloud() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        fs::create_dir_all(home.join("vault")).unwrap();
        let r = rules(&["~/vault"]);
        let c = Config::default();
        assert!(r.check(&c, &[], &home.join("vault"), &[], &home).is_err());
        assert!(r.check(&c, &[], &home, &[], &home).is_ok());
    }

    #[test]
    fn relative_folder_entry_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("path-rules.json");
        fs::write(&p, r#"{"local_only":["vault"]}"#).unwrap();
        assert!(load_from(&p).is_err());
        fs::write(&p, r#"{"local_only":["~/vault","/abs"]}"#).unwrap();
        assert!(load_from(&p).is_ok());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn case_variant_is_covered_on_macos() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        fs::create_dir_all(home.join("vault")).unwrap();
        let r = rules(&["~/vault"]);
        assert!(r.covering(&home.join("VAULT/a"), &home, &home).is_some());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn nfd_variant_is_covered_on_macos() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let r = rules(&["~/\u{dc}ber"]);
        assert!(
            r.covering(&home.join("u\u{308}ber/a"), &home, &home)
                .is_some()
        );
    }

    #[test]
    fn cloud_model_refused_local_allowed() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        fs::create_dir_all(home.join("vault")).unwrap();
        fs::create_dir_all(home.join("open")).unwrap();
        let r = rules(&["~/vault"]);
        let c = Config::default();
        let inside = home.join("vault");
        let outside = home.join("open");
        assert!(
            r.check(&c, &["openai/gpt-5.6-sol"], &inside, &[], &home)
                .is_err()
        );
        assert!(
            r.check(&c, &["claude-opus-5-5"], &inside, &[], &home)
                .is_err()
        );
        assert!(r.check(&c, &["ollama/qwen3"], &inside, &[], &home).is_ok());
        assert!(
            r.check(&c, &["openai/gpt-5.6-sol"], &outside, &[], &home)
                .is_ok()
        );
        let read = [inside.join("secret.txt")];
        assert!(r.check(&c, &["kimi/k3"], &outside, &read, &home).is_err());
        assert!(
            r.check(&c, &["ollama/qwen3", "zai/glm-5.3"], &inside, &[], &home)
                .is_err()
        );
    }

    #[test]
    fn loopback_custom_provider_is_local() {
        let mut c = Config::default();
        c.providers.insert(
            "mine".into(),
            crate::config::ProviderConfig {
                protocol: "openai-chat".into(),
                base_url: "http://127.0.0.1:9000/v1".into(),
                ..Default::default()
            },
        );
        assert!(PathRules::default().is_local(&c, "mine/x"));
        assert!(!PathRules::default().is_local(&c, "groq/x"));
    }

    #[test]
    fn codex_proxy_on_loopback_is_not_local() {
        let c = Config::default();
        assert!(!PathRules::default().is_local(&c, "openai-codex/gpt-5.3-codex"));
        let listed = PathRules {
            local_providers: vec!["openai-codex".into()],
            ..PathRules::default()
        };
        assert!(listed.is_local(&c, "openai-codex/gpt-5.3-codex"));
    }

    #[test]
    fn fallbacks_are_checked_with_their_model() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        fs::create_dir_all(home.join("vault")).unwrap();
        let r = rules(&["~/vault"]);
        let mut c = Config::default();
        c.fallbacks
            .insert("ollama/qwen3".into(), vec!["zai/glm-5.3".into()]);
        let chain = PathRules::with_fallbacks(&c, &["ollama/qwen3".to_owned()]);
        assert_eq!(chain, ["ollama/qwen3", "zai/glm-5.3"]);
        let models: Vec<&str> = chain.iter().map(String::as_str).collect();
        assert!(
            r.check(&c, &models, &home.join("vault"), &[], &home)
                .is_err()
        );
    }

    #[test]
    fn file_loading() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("path-rules.json");
        assert_eq!(load_from(&p).unwrap(), PathRules::default());
        fs::write(&p, r#"{"local_only":["~/a"]}"#).unwrap();
        assert_eq!(load_from(&p).unwrap().local_only, vec!["~/a"]);
        fs::write(&p, r#"{"local_onyl":["~/a"]}"#).unwrap();
        assert!(load_from(&p).is_err());
        fs::write(&p, r#"{"local_only":[" "]}"#).unwrap();
        assert!(load_from(&p).is_err());
    }
}
