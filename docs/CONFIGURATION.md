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
