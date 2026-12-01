# Changelog

## 0.5.0

- `byom doctor` groups checks under headings, ends with `N ok, N notes, N failed`, and prints a `fix:` line under every failure. A provider check says whether the key was rejected (HTTP 401/403), the provider errored (5xx) or the address was not reachable, with the URL tried; configured local servers (Ollama, LM Studio) that are not running show a note. With no provider set up it opens with the next two commands. `byom doctor --json` and `byom status --json` print one JSON object, with the same exit codes. `byom status` says "byom is not running. Start a session with: byom"; `byom models` with no signed-in provider ends with a `byom login` hint.
- `byom config`: `get` and `set` redact API keys (`sk-…1234`; `--reveal` on `get` prints them), `set` refuses unknown model IDs with "did you mean" suggestions (`--force` overrides), `config keys` lists every setting, unset keys print `(unset)` on stderr, and `byom logout <unknown>` lists providers (a malformed config.json no longer blocks logout), and `config keys` fits 80 columns.
- `byom logs` shows the local date and time of each request and takes filters that combine: `--model <id or prefix>`, `--provider <id>`, `--errors` (failed requests and HTTP 429), `--since <30m|6h|24h|7d|YYYY-MM-DD>`. `-n` caps the rows after filtering. `--json` prints one JSON object per line. The log is read from the end, so a large log is fast. `byom models --provider <unknown>` names the unknown provider and lists the known ones.
- `byom usage [--window 24h|7d|30d] [--by model|provider|day] [--json]` prints requests, errors, 429s, tokens in, cache reads, tokens out and an estimated cost from the request log, with totals. Subscription providers show `plan` instead of a cost, and `-` means the price is unknown. The Usage tab in `byom config` shows the same columns, counts failed requests apart from successful ones, and prices cache reads as input.
- `byom routes` shows roles, aliases, fallbacks and local-only folders in one view, marking models that no signed-in provider serves (`--json` for scripts). `byom check-paths --explain` says which model may read each path and which rule matched, or which rule refused it.
- Local-only folders are enforced in more places. `byom run` now checks every model the session can reach: slots left to Claude Code's default (a Claude model), `--model` and `--fallback-model` flags, and each model's `fallbacks`. `openai-codex` no longer counts as local for being on a loopback address. `byom check-paths` exits 2, not 1, when the current folder is gone or `HOME` is unset. The path guard hook learns the session's real models from the bridge (`logs/sessions/`), so it sees a `/model` switch; it treats `rg word` with no path as a search of the current folder; and it no longer refuses every command that contains `$`: brace lists are expanded and checked, and a command with a variable or substitution is refused only when it runs at or above a listed folder or names a path that leads to one.
- `byom usage` prices Claude models per token when they run on an Anthropic API key, instead of showing `plan`. `byom routes` shows Claude models as `provider not signed in` when the relay is on but Claude Code is signed out.

## 0.4.3

- `openai-codex` provider: a second, separate route to OpenAI models through an optional local [CLIProxyAPI](https://github.com/router-for-me/CLIProxyAPI), next to `openai` (Sign in with ChatGPT). The proxy holds the Codex sign-in and refreshes it; byom holds only the proxy's client key and forwards Anthropic Messages to it, so Claude Code keeps running the tools. `byom login openai-codex` checks the proxy at `http://127.0.0.1:8317` (or `providers.openai-codex.base_url`) before saving the key and says what to do when the proxy is not installed, stopped, rejects the key or has no Codex sign-in. Models are the IDs the proxy serves and appear in `/model` as `openai-codex/<model>`. `byom doctor` and `byom models` report a stopped proxy. An authorization refusal from OpenAI or the workspace is shown with its reason, and byom never moves a request from one OpenAI route to the other. Setup: [docs/CONFIGURATION.md](docs/CONFIGURATION.md#openai-codex-through-cliproxyapi).

## 0.4.2

- Security: jsonwebtoken 10.4, which byom uses to check the ChatGPT sign-in token, fixes a type confusion that could let a malformed token pass validation.
- Requests to OpenRouter name byom as the app (`HTTP-Referer`, `X-Title`).
- Install with Homebrew: `brew install baoengineer/tap/byom`.

## 0.4.1

- Claude Code's tool search stays on when the main model is Claude, so Claude requests list MCP tools on demand instead of all at once (about half the prompt in a measured headless call). Other providers never receive the tool search tools.
- `byom models` lists ChatGPT models added to your account after the cached roster was built.
- The request log records cache writes as well as cache reads.
- `byom stop` refuses while sessions are using the bridge (requests in the last ten minutes) unless `--force`, since stopping it leaves open sessions with "connection refused". `byom restart` replaces the bridge in place, for upgrades.
- Claude Code's flags pass straight through: `byom --resume <id>`, `byom -c`, `byom -p "..."`, and `byom run <model> --continue` without `--`.
- A local model server that isn't running (Ollama, LM Studio) shows as `offline` in `byom models`, is left out of the session, and fails at once with a clear error that Claude Code does not retry.
- byom's per-model agents get Claude Code's built-in tools only, without MCP tools, which keeps each request to another provider much smaller.
- When OpenAI closes the WebSocket before a response has produced anything, byom reconnects once and resends the turn instead of returning an API error to Claude Code.
- With Claude models available, a non-Claude main model no longer pins the session's compaction window to its own size, which made Claude models compact over and over after switching in `/model`.

## 0.4.0

Renamed to byom, and the Claude relay is opt-in.

- byoclaude is now byom ("bring your own model"): the binary, crate, `~/.byom` (copied from `~/.byoclaude` on first run), `BYOM_HOME`, `BYOM_PORT`, the `x-byom-key` header and `byom:` agent names.
- The Claude relay is off by default. Turn it on with `byom config set relay true`; the README explains Anthropic's terms first. A saved Anthropic API key now makes Claude models available without the relay, and a signed-in Claude Code's own credential takes precedence over it.
- Security: API keys are re-read on every request, so `logout` and new keys apply to a running bridge; requests carrying keys do not follow redirects; providers other than the Claude relay receive only an allowlist of headers; pasted keys are stored as typed and never run.
- Chat Completions providers: a stream cut off before finishing is an error instead of a finished turn, and parallel tool calls no longer merge.
- Non-object JSON bodies get a 400 instead of failing the request handler.
- Teams: `byom config set teams true` turns on Claude Code's agent teams, and each teammate can run on a different provider through its byom agent. byom sessions keep teammates in-process so they reach the bridge.
- 0.3.0 was tagged briefly and withdrawn; its panels feature was removed before release.

## 0.2.0

Multi-provider sessions.

- Routes by model ID: `claude-*` to Anthropic, `provider/model` to that provider.
- Claude relay: with Claude Code signed in, Claude models keep working unmodified on Claude Code's own sign-in, and every other model is added alongside (`relay` setting).
- Providers: Z.ai, Kimi For Coding, Moonshot, MiniMax, DeepSeek, OpenRouter, Ollama, LM Studio (Anthropic protocol); Groq, Mistral, Gemini, Cerebras, Together, xAI (Chat Completions); custom Anthropic- or OpenAI-compatible providers.
- Session plugin: a byoclaude skill and one subagent per model, so Claude can delegate to other models; `byoclaude --skill`.
- Roles: main, background and subagent models, and `opus`/`sonnet`/`haiku` alias remapping.
- Fallback chains when a model fails before answering.
- Commands: `login [provider]`, `logout`, `auth`, `models --json`, `doctor`, `logs`, `config get/set/unset/path`; bare `byoclaude` runs.
- `byoclaude config` is a tabbed home: Models, Providers, Roles, Usage.
- State moves to `~/.byoclaude` with a provider-keyed `auth.json`; 0.1.0 state migrates automatically.

## 0.1.0

First public release.

- Sign in with ChatGPT (OAuth with PKCE, dynamic client registration, rotating refresh tokens); no API keys.
- Local bridge serving the Anthropic Messages API from the OpenAI Responses API, tolerant of unknown request fields.
- Claude Code integration: model picker rows with `behavesAs`, real context windows, separate background model.
- Reasoning shown as thinking and carried across turns as encrypted reasoning.
- WebSocket transport with per-session continuation, a warm spare connection, and HTTP fallback.
- Web search, images, PDFs, non-streaming requests, token counting and `/v1/models`.
- Errors mapped to Anthropic error types; plan limits are not retried.
- `byoclaude config` terminal UI; `run`, `login`, `models`, `status`, `stop`, `auth-status` commands.
- End-to-end harness driving the real Claude Code against a local mock of OpenAI.
