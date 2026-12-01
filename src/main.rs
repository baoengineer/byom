use anyhow::Result;
use clap::{Parser, Subcommand};

/// Bring your own model: run Claude Code with every model you can sign in to.
#[derive(Parser)]
#[command(version, about, args_conflicts_with_subcommands = true)]
struct Cli {
    /// Print the guide Claude loads to use byom's models, then exit.
    #[arg(long)]
    skill: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Launch Claude Code with every signed-in model available (the default command).
    ///
    /// `byom run [model] [claude arguments]`: a first argument that is not a flag names the
    /// main model, such as openai/gpt-5.6-sol; the rest go to claude, as in
    /// `byom run --resume <id>`. Plain `byom --resume <id>` works too.
    Run {
        /// Optional model, then arguments for claude.
        #[arg(
            trailing_var_arg = true,
            allow_hyphen_values = true,
            value_name = "MODEL] [CLAUDE ARGS"
        )]
        args: Vec<String>,
    },
    /// Sign in to a provider: ChatGPT, a local Codex proxy (openai-codex), or save an API key.
    Login {
        /// Provider ID; omit to choose from a list.
        provider: Option<String>,
    },
    /// Remove a provider's saved sign-in or key.
    Logout {
        /// Provider ID, such as `openai` or `zai`; `byom auth` lists them.
        provider: String,
    },
    /// Show each provider's sign-in status.
    Auth,
    /// List available models.
    Models {
        /// Machine-readable roster with status, for scripts and Claude.
        #[arg(long)]
        json: bool,
        /// Only this provider's models.
        #[arg(long)]
        provider: Option<String>,
        /// Re-fetch model lists from providers first.
        #[arg(long)]
        refresh: bool,
        /// Include models hidden from /model.
        #[arg(long)]
        all: bool,
    },
    /// Edit settings in a terminal UI, or get/set them from scripts.
    Config {
        #[command(subcommand)]
        action: Option<ConfigAction>,
    },
    /// Check Claude Code, sign-ins, the relay, the bridge and each provider.
    Doctor {
        /// One JSON object on stdout: checks and a summary; exits 1 when a check fails.
        #[arg(long)]
        json: bool,
    },
    /// Exit 2 when the model is not local and the current folder or a path is listed in path-rules.json.
    CheckPaths {
        /// Model ID; defaults to ANTHROPIC_MODEL, then the configured model.
        #[arg(long)]
        model: Option<String>,
        /// Paths a tool is about to read.
        paths: Vec<std::path::PathBuf>,
        /// Say which model may read each path and which rule matched.
        #[arg(long)]
        explain: bool,
    },
    /// Show roles, aliases, fallbacks and local-only folders in one view.
    Routes {
        /// Machine-readable output.
        #[arg(long)]
        json: bool,
    },
    /// Report whether the bridge is running.
    Status {
        /// One JSON object on stdout: running, port, pid, providers, recent requests.
        #[arg(long)]
        json: bool,
    },
    /// Stop the running bridge; refuses while sessions are using it, unless --force.
    Stop {
        /// Stop even though open sessions would lose their connection.
        #[arg(long)]
        force: bool,
    },
    /// Replace the running bridge with this version's, as after an upgrade.
    Restart,
    /// Show recent requests from the bridge log.
    Logs {
        /// Number of requests to show.
        #[arg(short = 'n', long, default_value_t = 20)]
        lines: usize,
        /// Only this model ID or ID prefix, such as `zai/` or `openai/gpt-5`.
        #[arg(long)]
        model: Option<String>,
        /// Only requests to this provider ID.
        #[arg(long)]
        provider: Option<String>,
        /// Only failed requests and HTTP 429.
        #[arg(long)]
        errors: bool,
        /// Only requests since an age (30m, 6h, 24h, 7d) or a local date (YYYY-MM-DD).
        #[arg(long)]
        since: Option<String>,
        /// Print one JSON object per line instead of a table.
        #[arg(long)]
        json: bool,
    },
    /// Requests, errors, tokens and estimated cost from the request log.
    Usage {
        /// Time window: 24h, 7d or 30d.
        #[arg(long, default_value = "7d", value_parser = ["24h", "7d", "30d"])]
        window: String,
        /// Group rows by model, provider or day.
        #[arg(long, default_value = "model", value_parser = ["model", "provider", "day"])]
        by: String,
        /// Machine-readable output.
        #[arg(long)]
        json: bool,
    },
    #[command(hide = true, name = "auth-status")]
    AuthStatus,
    /// Internal loopback bridge process.
    #[command(hide = true)]
    Bridge {
        #[arg(long, default_value_t = 47391)]
        port: u16,
    },
}

#[derive(Subcommand)]
enum ConfigAction {
    /// Print a setting, such as `model` or `providers.zai.models`. API keys print redacted.
    Get {
        /// Setting path, such as `model`, `aliases.haiku` or `providers.zai.api_key`.
        /// A model ID with a slash stays whole: `fallbacks.zai/glm-5`.
        key: String,
        /// Print secrets as stored instead of redacted.
        #[arg(long)]
        reveal: bool,
    },
    /// Set a setting; lists take comma-separated values. Model IDs are checked.
    Set {
        /// Setting path, such as `model`, `aliases.haiku`, `providers.zai.api_key` or
        /// `fallbacks.zai/glm-5`. `byom config keys` lists them.
        key: String,
        /// New value. Lists, such as `providers.<id>.models` and `fallbacks.<model>`, take
        /// comma-separated values. An API key can be `$ENV_VAR` or `!command`.
        value: String,
        /// Write a model ID even when it is not a known model.
        #[arg(long)]
        force: bool,
    },
    /// Remove a setting, returning it to its default.
    Unset {
        /// Setting path, as for `set`, such as `model` or `fallbacks.zai/glm-5`.
        key: String,
    },
    /// List every settable key with a description and its current value.
    Keys,
    /// Print the config file path.
    Path,
}

/// `byom --resume <id>` and other claude flags mean `byom run --resume <id>`.
fn claude_flags_run(mut argv: Vec<String>) -> Vec<String> {
    let own = ["-h", "--help", "-V", "--version", "--skill"];
    if argv
        .get(1)
        .is_some_and(|a| a.starts_with('-') && !own.contains(&a.as_str()))
    {
        argv.insert(1, "run".into());
    }
    argv
}

/// A leading argument that is not a flag is the model; a leading `--` is dropped.
fn split_run(mut args: Vec<String>) -> (Option<String>, Vec<String>) {
    let model = match args.first() {
        Some(first) if !first.starts_with('-') => Some(args.remove(0)),
        _ => None,
    };
    if args.first().is_some_and(|a| a == "--") {
        args.remove(0);
    }
    (model, args)
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse_from(claude_flags_run(std::env::args().collect()));
    byom::store::migrate()?;
    if cli.skill {
        print!("{}", byom::skill::GUIDE);
        return Ok(());
    }
    match cli.command.unwrap_or(Command::Run { args: Vec::new() }) {
        Command::Run { args } => {
            let (model, args) = split_run(args);
            byom::launch::run(model, args).await
        }
        Command::Login { provider } => byom::accounts::login(provider).await,
        Command::Logout { provider } => byom::accounts::logout(provider).await,
        Command::Auth | Command::AuthStatus => byom::accounts::print_status(),
        Command::Models {
            json,
            provider,
            refresh,
            all,
        } => byom::roster::print(json, provider, refresh, all).await,
        Command::Config { action: None } => {
            let handle = tokio::runtime::Handle::current();
            tokio::task::spawn_blocking(move || byom::tui::run(handle)).await?
        }
        Command::Config {
            action: Some(action),
        } => match action {
            ConfigAction::Get { key, reveal } => byom::config::cli_get(&key, reveal),
            ConfigAction::Set { key, value, force } => {
                byom::config::cli_set(&key, Some(&value), force)
            }
            ConfigAction::Unset { key } => byom::config::cli_set(&key, None, false),
            ConfigAction::Keys => byom::config::cli_keys(),
            ConfigAction::Path => {
                println!("{}", byom::store::config_path()?.display());
                Ok(())
            }
        },
        Command::Doctor { json } => byom::doctor::run(json).await,
        Command::CheckPaths {
            model,
            paths,
            explain,
        } => byom::pathrules::run(model, paths, explain),
        Command::Routes { json } => byom::routes::run(json),
        Command::Status { json } => byom::launch::status(json).await,
        Command::Stop { force } => byom::launch::stop(force).await,
        Command::Restart => byom::launch::restart().await,
        Command::Logs {
            lines,
            model,
            provider,
            errors,
            since,
            json,
        } => {
            let filter = byom::roster::log_filter(model, provider, errors, since)?;
            byom::roster::print_logs(lines, &filter, json)
        }
        Command::Usage { window, by, json } => byom::usage::run(&window, &by, json),
        Command::Bridge { port } => byom::bridge::serve(port).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| a.to_string()).collect()
    }

    #[test]
    fn claude_flags_start_a_session() {
        assert_eq!(
            claude_flags_run(argv(&["byom", "--resume", "x"])),
            argv(&["byom", "run", "--resume", "x"])
        );
        assert_eq!(
            claude_flags_run(argv(&["byom", "-c"])),
            argv(&["byom", "run", "-c"])
        );
        assert_eq!(
            claude_flags_run(argv(&["byom", "--version"])),
            argv(&["byom", "--version"])
        );
        assert_eq!(
            claude_flags_run(argv(&["byom", "models"])),
            argv(&["byom", "models"])
        );
    }

    #[test]
    fn run_takes_an_optional_model_then_claude_arguments() {
        assert_eq!(
            split_run(argv(&["kimi/k3", "--resume", "x"])),
            (Some("kimi/k3".into()), argv(&["--resume", "x"]))
        );
        assert_eq!(
            split_run(argv(&["--resume", "x"])),
            (None, argv(&["--resume", "x"]))
        );
        assert_eq!(
            split_run(argv(&["--", "--continue"])),
            (None, argv(&["--continue"]))
        );
        assert_eq!(
            split_run(argv(&["kimi/k3", "--", "-p", "hi"])),
            (Some("kimi/k3".into()), argv(&["-p", "hi"]))
        );
        assert_eq!(split_run(Vec::new()), (None, Vec::new()));
    }

    #[test]
    fn run_accepts_claude_flags_without_a_separator() {
        let cli = Cli::parse_from(argv(&[
            "byom",
            "run",
            "openai/gpt-5.6-sol",
            "--resume",
            "x",
            "-p",
        ]));
        let Some(Command::Run { args }) = cli.command else {
            panic!("expected run")
        };
        assert_eq!(args, argv(&["openai/gpt-5.6-sol", "--resume", "x", "-p"]));
    }
}
