#!/usr/bin/env bash
# Drive the installed Claude Code through `byom run openai-codex/<model>` against a scripted
# stand-in for CLIProxyAPI (examples/mock_cliproxy.rs). Needs no Codex sign-in.
# Covers: proxy stopped, key rejected, key accepted, model discovery, a streamed tool call
# and its result, and an authorization denial.
# Requires: cargo, python3, and Claude Code (`claude`) on PATH.
# Usage: tests/e2e/codex_proxy.sh
#   BYOM_BIN=/path/to/byom tests/e2e/codex_proxy.sh   test that binary, such as the installed one
set -uo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd)
(cd "$root" && cargo build --quiet --release --bin byom --example mock_cliproxy) || exit 1
bin=${BYOM_BIN:-$root/target/release/byom}
mock=$root/target/release/examples/mock_cliproxy
work=$(mktemp -d)
home=$work/home
mkdir -m 700 "$home"
mock_port=$((47900 + RANDOM % 90))
bridge_port=$((mock_port + 1))
base=http://127.0.0.1:$mock_port
cleanup() {
  BYOM_HOME=$home BYOM_PORT=$bridge_port "$bin" stop --force > /dev/null 2>&1 || true
  [ -n "${mock_pid:-}" ] && kill "$mock_pid" 2>/dev/null || true
}
trap cleanup EXIT

umask 077
echo "{\"providers\":{\"openai-codex\":{\"base_url\":\"$base\"}}}" > "$home/config.json"
mkdir -m 700 "$home/cache"
export BYOM_HOME=$home BYOM_PORT=$bridge_port
# Isolate from the user's Claude Code config: no hooks, MCP servers, or session history.
mkdir "$work/project" "$work/claude-config"
export CLAUDE_CONFIG_DIR=$work/claude-config
cd "$work/project" || exit 1

echo "binary: $bin ($("$bin" --version))"
printf %s mock-client-key | "$bin" login openai-codex > "$work/login-stopped.out" 2>&1
echo $? > "$work/login-stopped.code"

MOCK_LOG=$work/mock.log "$mock" "$mock_port" > "$work/mock.out" 2>&1 &
mock_pid=$!
sleep 0.5

printf %s wrong-key | "$bin" login openai-codex > "$work/login-rejected.out" 2>&1
echo $? > "$work/login-rejected.code"
cp "$home/auth.json" "$work/auth-after-rejected.json" 2>/dev/null || echo '{}' > "$work/auth-after-rejected.json"

printf %s mock-client-key | "$bin" login openai-codex > "$work/login-ok.out" 2>&1
echo $? > "$work/login-ok.code"

"$bin" auth > "$work/auth.out" 2>&1
"$bin" login < /dev/null > "$work/login-list.out" 2>&1
"$bin" models --provider openai-codex --refresh > "$work/models.out" 2>&1
"$bin" doctor > "$work/doctor.out" 2>&1

"$bin" run openai-codex/gpt-mock-codex -- \
  -p "Run the marker check." --allowedTools Bash --output-format stream-json --verbose \
  < /dev/null > "$work/claude.jsonl" 2> "$work/claude.err"

"$bin" run openai-codex/gpt-mock-denied -- \
  -p "Say hi." --output-format stream-json --verbose \
  < /dev/null > "$work/denied.jsonl" 2>> "$work/claude.err"

kill "$mock_pid" 2>/dev/null; wait "$mock_pid" 2>/dev/null; mock_pid=
"$bin" models --provider openai-codex > "$work/models-stopped.out" 2>&1
"$bin" doctor > "$work/doctor-stopped.out" 2>&1
"$bin" run openai-codex/gpt-mock-codex -- \
  -p "Say hi." --output-format stream-json --verbose \
  < /dev/null > "$work/stopped.jsonl" 2>> "$work/claude.err"

python3 - "$work" "$base" <<'PY'
import json, sys
work, base = sys.argv[1], sys.argv[2]
read = lambda name: open(f"{work}/{name}").read()
code = lambda name: int(read(name).strip())
lines = lambda name: [json.loads(l) for l in open(f"{work}/{name}") if l.startswith("{")]

events = lines("claude.jsonl")
blocks = [b for e in events if e.get("type") == "assistant" for b in e["message"]["content"]]
results = [e for e in events if e.get("type") == "user"]
final = next((e for e in events if e.get("type") == "result"), {})
mock = lines("mock.log")
turns = [m for m in mock if m["path"] == "/v1/messages" and m["model"] == "gpt-mock-codex"]
bridge = lines("home/logs/bridge.log")
# The doctor line for the provider, as "ok openai-codex: ..." or "FAIL openai-codex: ...".
doctor = lambda name: next((" ".join(l.split()) for l in read(name).splitlines() if " openai-codex: " in l), "")
auth = json.loads(read("home/auth.json"))

checks = {
    "stopped: login fails and says how to start the proxy":
        code("login-stopped.code") != 0 and base in read("login-stopped.out")
        and "byom login openai-codex" in read("login-stopped.out"),
    "rejected: login fails and names access.api-keys":
        code("login-rejected.code") != 0 and "rejected the client key" in read("login-rejected.out")
        and "access.api-keys" in read("login-rejected.out"),
    "rejected: no key saved": "openai-codex" not in json.loads(read("auth-after-rejected.json")),
    "accepted: login saves the client key": code("login-ok.code") == 0
        and auth.get("openai-codex", {}).get("key") == "mock-client-key",
    "accepted: login lists the proxy's models": "openai-codex/gpt-mock-codex" in read("login-ok.out"),
    "auth lists openai and openai-codex": any(l.startswith("openai ") for l in read("auth.out").splitlines())
        and any(l.startswith("openai-codex ") for l in read("auth.out").splitlines()),
    "login names both providers": "openai, openai-codex" in read("login-list.out"),
    "models discovered from the proxy": all(f"openai-codex/{m}" in read("models.out")
        for m in ("gpt-mock-codex", "gpt-mock-mini", "gpt-mock-denied")),
    "doctor: proxy ok": doctor("doctor.out").startswith("ok openai-codex: client key accepted"),
    "tool call streamed to Claude Code": any(b["type"] == "tool_use" and b["name"] == "Bash"
        and b["input"].get("command") == "echo codex-mock-ok" for b in blocks),
    "tool ran": any("codex-mock-ok" in json.dumps(e) for e in results),
    "tool result returned to the proxy": any(t["tool_output_seen"] for t in turns),
    "final answer": final.get("result") == "Codex mock done." and not final.get("is_error"),
    "requests were streamed": bool(turns) and all(t["stream"] is True for t in turns),
    "proxy got the client key, not the bridge key": bool(turns) and all(t["key_ok"] and not t["bridge_key_forwarded"] for t in turns),
    "logged as openai-codex over the anthropic route": any(b.get("model") == "openai-codex/gpt-mock-codex"
        and b.get("transport") == "anthropic" and b.get("outcome") == "ok" for b in bridge),
    "denial surfaced with the upstream reason": "Codex access was denied (HTTP 403)" in read("denied.jsonl")
        and "Workspace policy does not allow Codex through this client" in read("denied.jsonl"),
    "denial did not fall back to another route": not any(b.get("model", "").startswith("openai/") for b in bridge),
    "stopped: models show offline": "offline" in read("models-stopped.out"),
    "stopped: doctor fails and names the address": doctor("doctor-stopped.out").startswith("FAIL openai-codex:")
        and base in doctor("doctor-stopped.out"),
    "stopped: request says the proxy is not running": "No model server is running at" in read("stopped.jsonl")
        and "Start CLIProxyAPI" in read("stopped.jsonl"),
}
for name, ok in checks.items():
    print(("PASS " if ok else "FAIL ") + name)
print("work:", work)
sys.exit(0 if all(checks.values()) else 1)
PY
