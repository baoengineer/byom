# Configuration

Settings live in `~/.byom/config.json` (or `$BYOM_HOME/config.json`). Edit them in `byom config`, with `byom config set/get/unset <key> [value]`, or by hand:

```json
{
  "model": "openai/gpt-5.6-sol",
  "background": "groq/llama-3.3-70b-versatile",
  "subagent": "",
  "aliases": { "opus": "openai/gpt-6-astra" },
  "relay": false,
  "fallbacks": { "openai/gpt-6-astra": ["openai/gpt-5.6-sol", "kimi/k3"] },
  "providers": { "openrouter": { "models": ["qwen/qwen3-coder"] } }
}
```

| Setting | Meaning |
|---|---|
| `model` | Main model. Empty keeps Claude Code's default when Claude models are available, or picks the first available model |
| `background` | Model for titles and summaries; overrides `aliases.haiku` |
| `subagent` | Model for subagents that don't name one |
| `aliases` | What agents asking for `opus`, `sonnet` or `haiku` get |
| `relay` | Relay Claude models on Claude Code's own sign-in (default `false`; see [Claude models](../README.md#claude-models)) |
| `fallbacks` | Models to try, in order, when a model fails before answering (plan cap, outage, missing key) |
| `providers.<id>` | `name`, `api_key`, `base_url`, `protocol` (`anthropic` or `openai-chat`), `models`, `disabled` |
| `context_tokens` | Compaction window for the whole session. `0` uses the main model's catalog value when no Claude model is available, and Claude Code's own per-model windows when one is |
| `transport` | ChatGPT plan transport: `auto` (WebSocket) or `http` |
| `teams` | Turn on Claude Code's agent teams, so teammates can run on any model (default `false`) |
| `behaves_as` | Claude model whose handling Claude Code applies to other models (default `claude-opus-5-5`) |

## Reading and writing settings

- `byom config keys` lists every settable key with its current value, and a one-line description under each. Values longer than 30 characters are cut with an ellipsis; `config get` shows them in full.
- `byom config get <key>` prints one setting. API keys and tokens print as the first 3 and last 4 characters (`sk-…1234`), or `(set)` when shorter than 12 characters. `$VAR` and `!command` references print as written. `--reveal` prints the stored value.
- An unset key prints nothing on stdout and `(unset)` on stderr, exit 0. An unknown key lists the valid ones and exits 1.
- `byom config set <key> <value>` checks model IDs for `model`, `background`, `subagent`, `aliases.*` and `fallbacks.*`. An ID must name a model of a configured provider (a saved key, sign-in, `providers.<id>` entry or relay for Claude) and, when byom has a model list for that provider (roster or `providers.<id>.models`), be in it. A bad ID prints the reason, up to three close matches and `byom models --refresh` as the way to update the list, exits 1 and writes nothing. `--force` writes it anyway with a warning.
- A model ID containing a slash stays whole in a key: `byom config set fallbacks.zai/glm-5 zai/glm-5-air,kimi/k3`.
- `byom logout <provider>` names an unknown provider and lists the valid ones.

## Credentials

`byom login <provider>` stores credentials in `~/.byom/auth.json`, readable only by you. In config, a provider's `api_key` can instead name an environment variable (`$MY_KEY`) or a command whose output is the key (`!pass show my-key`). A command runs through `sh -c` when byom first needs that key, when it refreshes the model catalog, and in `byom doctor`.

## OpenAI Codex through CLIProxyAPI

byom has two routes to OpenAI models, and you pick one by model ID. byom never moves a request from one to the other.

| ID | Models appear as | Sign-in |
|---|---|---|
| `openai` | `openai/<model>` | byom's own Sign in with ChatGPT (`byom login openai`) |
| `openai-codex` | `openai-codex/<model>` | A local [CLIProxyAPI](https://github.com/router-for-me/CLIProxyAPI) holds the Codex sign-in; byom holds only the proxy's client key |

Use `openai-codex` where a workspace permits Codex but not the ChatGPT plan sign-in for other apps. CLIProxyAPI signs in with the Codex CLI's own client and refreshes the token. It serves Anthropic Messages, so byom forwards requests to it as it does for any Anthropic-compatible provider, and Claude Code keeps running the tools. Whether that sign-in is allowed is decided by OpenAI and your workspace.

First-time setup:

```sh
brew install cliproxyapi                 # other systems: see the CLIProxyAPI README
$EDITOR "$(brew --prefix)/etc/cliproxyapi.conf"
#   server.host: "127.0.0.1"             keep the proxy on this machine
#   access.api-keys: ["<one long random key>"]   the client key byom will use
cliproxyapi -codex-login                 # OpenAI's consent page; -codex-device-login without a browser
brew services start cliproxyapi          # or run cliproxyapi in a terminal
byom login openai-codex                  # paste the client key
byom models --provider openai-codex
```

Older CLIProxyAPI configs name the same settings `host` and `api-keys` at the top level.

`byom login openai-codex` checks the proxy before it saves anything, and says which of these it found:

| State | What you see | What to do |
|---|---|---|
| Not installed | "CLIProxyAPI is not installed" and the steps above | Install it |
| Installed, stopped | "installed but not running at `<address>`" | `brew services start cliproxyapi` |
| Key rejected | "rejected the client key (HTTP 401)"; no key is saved | Use an entry from the proxy's `access.api-keys`, not an OpenAI key |
| No Codex sign-in | "accepts the key but serves no models" | `cliproxyapi -codex-login`, then `byom models --refresh` |
| Ready | The model IDs the proxy serves | `byom run openai-codex/<model>` |

`byom doctor` reports the same states, and `byom models` shows the provider's models as `offline` while the proxy is stopped.

Models come from the proxy's `/v1/models`, so the list is what its sign-ins serve. If the proxy also holds other sign-ins, their models are listed under `openai-codex` too. To offer only some, or one the proxy does not list, name them in `providers.openai-codex.models`.

The proxy is expected at `http://127.0.0.1:8317`. For another address:

```sh
byom config set providers.openai-codex.base_url http://127.0.0.1:9000
```

The client key can also come from config instead of `byom login`: `byom config set providers.openai-codex.api_key '$CLIPROXY_KEY'`.

During a session:

- When OpenAI or the workspace refuses the Codex sign-in, the request fails with "Codex access was denied (HTTP 401 or 403)" and the reason the proxy passed on. Pick another model in `/model`, such as an `openai/<model>`.
- When the proxy is stopped, the request fails at once with "No model server is running at `<address>`" and the command to start it.
- When the proxy no longer accepts the client key, the request fails with "rejected byom's client key" and `byom login openai-codex`.

## Custom providers

Any Anthropic- or OpenAI-compatible endpoint works:

```sh
byom config set providers.mybox.protocol openai-chat     # or anthropic
byom config set providers.mybox.base_url http://10.0.0.5:8000/v1
byom config set providers.mybox.api_key '$MYBOX_KEY'
byom config set providers.mybox.models "qwen3-coder, glm-5"
```

Models then appear as `mybox/<model>`.

## Local-only folders

`path-rules.json` in the byom state directory (`~/.byom/`) lists folders that must use a local model only:

```json
{ "local_only": ["~/notes", "/work/client"], "local_providers": ["ollama", "lmstudio"] }
```

`local_providers` is optional and must be a list; entries match a provider ID exactly. `local_only` entries must be absolute or start with `~/`. Providers on a loopback address count as local too in byom (the hook does not apply that rule, so it refuses more). `openai-codex` is the exception: CLIProxyAPI listens on loopback but sends requests on to OpenAI, so it is local only when `local_providers` names it. A missing file means no rules; a malformed file is an error.

- `byom run` refuses to start when the current folder is listed and any model the session can reach is not local: the main, background, subagent, opus and sonnet slots, `--model` and `--fallback-model` flags passed to Claude Code, and the `fallbacks` of each. A slot left unset while Claude models are available runs Claude Code's own default, which is a cloud model, so set `background`, `aliases.opus` and `aliases.sonnet` to local models or turn Claude models off.
- `byom check-paths [--model ID] [paths...]` exits 2 when the model (default `ANTHROPIC_MODEL`) or one of its `fallbacks` is not local and the current folder or a path is under a listed folder. It also exits 2 when it cannot decide: the current folder cannot be read, or `HOME` is unset. With `--explain` it prints `allowed: <model> may read <path>` and the rule that matched (or that none did); a refusal also names the rule.
- `byom routes [--json]` prints Roles, Aliases, Fallbacks and Local-only folders, then the config.json and path-rules.json paths it read. Unset slots show the model a session would pick, marked `(auto)`; they read `(Claude Code default)` only when Claude models are available and launch leaves the slot to Claude Code, and `(no model available)` when launch would fail. A model is marked `unknown model` when its provider has no such model, `provider not signed in` or `provider offline` when the provider cannot serve it. A malformed path-rules.json gives one line naming the file, the parse error with line and column, and the fix; the rest still prints and the exit code is 1. `--json` gives `roles`, `aliases`, `fallbacks`, `local_only`, `local_providers` (null when path-rules.json is malformed), `problems` and `sources`.
- `contrib/byom-path-guard.py` is a standalone PreToolUse hook doing the same check on the tool's path inputs. byom does not install it; add it to a Claude Code settings file yourself. It also scans Bash commands for listed paths (`~`, `$HOME`, relative) and Glob and Grep search roots. That scan is a heuristic, not a sandbox. It fails closed: any error exits 2. With no model set, both sides treat the model as cloud.
  - The hook's input does not name the model, so the hook asks byom: before a request leaves, the bridge writes the model ID to `logs/sessions/<first 8 of the session ID>` in the state directory, and the hook refuses unless `ANTHROPIC_MODEL` and every model listed there are local. A `/model` switch, a `--model` flag, a cloud background model or a fallback is seen on the next tool call. The file only adds models: a session with no `ANTHROPIC_MODEL` stays cloud. The hook guards `logs/sessions/` like a listed folder, so a cloud model cannot edit its own record through a path. Files unchanged for 30 days are removed when the bridge starts.
  - A recursive search with no path (`rg word`, `grep -rn word`, `find -name x`) counts as a search of the current folder, so it is refused at or above a listed folder.
  - In a Bash command, brace lists are expanded and checked. Variables are not followed. A command that holds a variable or a `$(...)` substitution is refused when it runs at or above a listed folder, or when any literal path in it is in a listed folder, above one, or the start of one's name (`cat ~/va$X`, `X=~; cat $X/vault/a`, `cat ../$X`). Elsewhere it runs, so a path that comes entirely out of a substitution is not seen. Comparison is case-insensitive on macOS. `contrib/test-path-guard.sh` tests both.

### byom doctor

`byom doctor [--json]` checks Claude Code, the config file, the bridge, each provider and `path-rules.json`.

Text output lists checks under headings. Each line starts with `ok`, `--` (note) or `FAIL`. Every `FAIL` is followed by an indented `fix:` line. The last line is `N ok, N notes, N failed`. Exit code 1 when any check fails.

Provider checks request the provider's model list:

| Answer | Result |
| --- | --- |
| HTTP 401 or 403 | fail: key rejected, with the URL |
| HTTP 5xx | fail: provider error with the code, and the URL |
| no answer | fail: not reachable at the URL |
| anything else | ok |

A local provider (Ollama, LM Studio) named in `config.json` that is not running prints a note, `not running at <url>`. When no sign-in or key exists, doctor starts with `No provider is set up yet` and the next two commands: `byom login`, then `byom`.

With `--json`, stdout is one object and nothing else:

```json
{"ok": false,
 "checks": [{"group": "Providers", "name": "zai", "status": "fail", "detail": "...", "fix": "..."}],
 "summary": {"ok": 3, "notes": 1, "failed": 1}}
```

`status` is `ok`, `note` or `fail`. `fix` is `null` when there is none.

### byom status

`byom status` prints the bridge version and port when it runs. When it does not, it prints `byom is not running. Start a session with: byom` and exits 1.

`byom status --json` prints one object and exits 0 when the bridge runs, 1 when not:

```json
{"running": true, "port": 47391, "pid": null,
 "providers": [{"id": "zai", "ready": true, "capped_until": null, "last_error": null}],
 "recent_requests": 0}
```

- `pid` is always `null`: the bridge does not record its process ID.
- `ready` is whether the provider has a sign-in or key (local servers: whether they accept connections).
- `capped_until` is a Unix time, five hours after the latest plan or rate limit in the request log; `null` when none.
- `last_error` is the outcome of the provider's latest logged request when it was not `ok`.
- `recent_requests` counts requests logged in the last ten minutes.

### byom models

With no signed-in provider, `byom models` ends with: No provider is signed in yet. Run `byom login` to add one. With `--provider <id>` the hint is judged against all providers, not the filtered list.
