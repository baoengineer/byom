#!/usr/bin/env bash
# Tests for byom-path-guard.py and `byom check-paths` on mktemp fixtures.
# Usage: contrib/test-path-guard.sh   (builds the debug byom binary)
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
guard=$here/byom-path-guard.py
(cd "$here/.." && cargo build --quiet --bin byom)
byom=$here/../target/debug/byom
work=$(mktemp -d); trap 'rm -rf "$work"' EXIT
export HOME=$work/home BYOM_HOME=$work/state
mkdir -p "$HOME/vault/sub" "$HOME/open" "$HOME/vault-old" "$BYOM_HOME"
ln -s "$HOME/vault" "$HOME/link"
ln -s "$HOME/vault/sub" "$HOME/open/lk"
printf '{"local_only":["~/vault"]}' > "$BYOM_HOME/path-rules.json"
fail=0
# expect <exit> <label> <model> <cwd> <tool_input json>
expect() {
  local want=$1 label=$2 model=$3 cwd=$4 input=$5 got=0
  printf '{"cwd":"%s","tool_name":"Read","tool_input":%s}' "$cwd" "$input" \
    | ANTHROPIC_MODEL=$model python3 -I "$guard" 2>/dev/null || got=$?
  if [ "$got" != "$want" ]; then echo "FAIL hook: $label (want $want, got $got)"; fail=1; else echo "ok   hook: $label"; fi
  # same case through byom: paths from tool_input file_path
  local p; p=$(printf '%s' "$input" | python3 -c 'import json,sys;print(json.load(sys.stdin).get("file_path",""))')
  got=0
  (cd "$cwd" && "$byom" check-paths --model "$model" ${p:+"$p"} 2>/dev/null) || got=$?
  if [ "$got" != "$want" ]; then echo "FAIL byom: $label (want $want, got $got)"; fail=1; else echo "ok   byom: $label"; fi
}
expect 2 "cloud model, cwd in folder"        openai/gpt-5.6-sol "$HOME/vault/sub" '{}'
expect 2 "claude model, cwd in folder"       claude-opus-5-5    "$HOME/vault"     '{}'
expect 2 "cloud model reads path in folder"  kimi/k3            "$HOME/open"      "{\"file_path\":\"$HOME/vault/sub/a.txt\"}"
expect 2 "relative path climbs into folder"  kimi/k3            "$HOME/open"      '{"file_path":"../vault/a.txt"}'
expect 2 "symlink then dotdot lands in folder" kimi/k3          "$HOME/open"      '{"file_path":"lk/../x"}'
expect 2 "no model is cloud"                 ""                 "$HOME/vault"     '{}'
expect 2 "symlink into folder"               kimi/k3            "$HOME/open"      "{\"file_path\":\"$HOME/link/a.txt\"}"
expect 0 "local model in folder"             ollama/qwen3       "$HOME/vault"     "{\"file_path\":\"$HOME/vault/a.txt\"}"
expect 0 "cloud model outside folder"        openai/gpt-5.6-sol "$HOME/open"      "{\"file_path\":\"$HOME/open/a.txt\"}"
expect 0 "sibling with shared prefix"        openai/gpt-5.6-sol "$HOME/vault-old" "{\"file_path\":\"$HOME/vault-old/a\"}"
if [ "$(uname)" = Darwin ]; then
  expect 2 "case variant on macOS"             kimi/k3            "$HOME/open"      "{\"file_path\":\"$HOME/VAULT/a\"}"
fi
# hook-only: raw event JSON on stdin, model from the environment
# hook <want> <label> <model> <event json>
hook() {
  local want=$1 label=$2 model=$3 event=$4 got=0
  printf '%s' "$event" | ANTHROPIC_MODEL=$model python3 -I "$guard" 2>/dev/null || got=$?
  if [ "$got" != "$want" ]; then echo "FAIL hook: $label (want $want, got $got)"; fail=1; else echo "ok   hook: $label"; fi
}
ev() { printf '{"cwd":"%s","tool_name":"%s","tool_input":%s}' "$HOME/open" "$1" "$2"; }
# case <want> <label> <model> <tool> <tool_input json>
case_() { hook "$1" "$2" "$3" "$(ev "$4" "$5")"; }
case_ 2 "bash reads ~ path"       kimi/k3  Bash '{"command":"cat ~/vault/a"}'
case_ 2 "bash reads HOME path"    kimi/k3  Bash '{"command":"cat \"$HOME/vault/a\" | wc"}'
case_ 2 "bash relative climb"     kimi/k3  Bash '{"command":"cd ../vault && ls"}'
case_ 0 "bash sibling prefix"     kimi/k3  Bash '{"command":"cat ~/vault-old/a"}'
case_ 0 "bash outside"            kimi/k3  Bash '{"command":"ls ~/open"}'
case_ 0 "bash in folder, local"   ollama/q Bash '{"command":"cat ~/vault/a"}'
gp="{\"pattern\":\"$HOME/vault/**/*.md\"}"
case_ 2 "glob absolute pattern"   kimi/k3  Glob "$gp"
gp="{\"pattern\":\"*.md\",\"path\":\"$HOME/vault\"}"
case_ 2 "glob path in folder"     kimi/k3  Glob "$gp"
gp="{\"pattern\":\"**/*.md\",\"path\":\"$HOME\"}"
case_ 2 "glob ancestor recursion" kimi/k3  Glob "$gp"
gp="{\"pattern\":\"*.md\",\"path\":\"$HOME/open\"}"
case_ 0 "glob outside"            kimi/k3  Glob "$gp"
gp="{\"pattern\":\"x\",\"path\":\"$HOME\"}"
case_ 2 "grep ancestor path"      kimi/k3  Grep "$gp"
gp="{\"pattern\":\"x\",\"path\":\"$HOME/open\"}"
case_ 0 "grep outside"            kimi/k3  Grep "$gp"
# round 3
case_ 2 "mcp paths list under folder"  kimi/k3 mcp__fs__read_multiple_files "{\"paths\":[\"$HOME/open/a\",\"$HOME/vault/b\"]}"
case_ 2 "mcp nested source key"        kimi/k3 mcp__fs__move_file "{\"a\":{\"source\":\"$HOME/vault/b\"}}"
case_ 0 "mcp strings outside"          kimi/k3 mcp__fs__read_multiple_files "{\"paths\":[\"$HOME/open/a\"]}"
case_ 2 "bash recursive grep from ancestor" kimi/k3 Bash "{\"command\":\"grep -rn secret $HOME\"}"
case_ 2 "bash rg with no root in ancestor"  kimi/k3 Bash '{"command":"cd .. && rg secret"}'
case_ 0 "bash recursive grep outside"  kimi/k3 Bash "{\"command\":\"grep -rn x $HOME/open\"}"
case_ 2 "bash cd above folder then relative read" kimi/k3 Bash '{"command":"cd ~ && cat vault/a"}'
case_ 2 "bash chained cd then relative read" kimi/k3 Bash '{"command":"cd ~ && cd .. && cat home/vault/a"}'
case_ 2 "bash brace expansion"         kimi/k3 Bash '{"command":"cat ~/va{u,}lt/a"}'
case_ 2 "bash unresolved variable"     kimi/k3 Bash '{"command":"D=~/va; cat ${D}ult/a"}'
case_ 0 "bash plain command outside"   kimi/k3 Bash '{"command":"echo hi"}'
# at <want> <label> <model> <cwd> <command>: a Bash command run from a chosen folder
at() {
  hook "$1" "$2" "$3" "$(python3 -c 'import json,sys; print(json.dumps({"cwd":sys.argv[1],"tool_name":"Bash","tool_input":{"command":sys.argv[2]}}))' "$4" "$5")"
}
# recursive readers: the pattern is not the path
at 2 "rg with no path above the folder"        kimi/k3 "$HOME" 'rg password'
at 2 "grep -rn with no path above the folder"  kimi/k3 "$HOME" 'grep -rn password'
at 2 "rg flag value is not the path"           kimi/k3 "$HOME" 'rg -t py password'
at 2 "grep -e pattern with no path"            kimi/k3 "$HOME" 'grep -r -e password'
at 2 "find with no path above the folder"      kimi/k3 "$HOME" 'find -name "*.md"'
at 0 "rg with a path outside the folder"       kimi/k3 "$HOME" 'rg password open'
at 0 "rg on piped input"                       kimi/k3 "$HOME" 'ps aux | rg node'
at 2 "rg --files ignores piped input"          kimi/k3 "$HOME" 'echo | rg --files'
at 2 "rg unknown value flag"                   kimi/k3 "$HOME" 'rg -E utf8 open'
at 2 "find expression word is not a path"      kimi/k3 "$HOME" 'find -name open'
at 0 "rg with no path outside the folder"      kimi/k3 "$HOME/open" 'rg password'
# variables and substitutions: resolved when known, refused only where they could reach the folder
at 2 "substitution above the folder"           kimi/k3 "$HOME" 'cat $(echo dmF1bHQ= | base64 -d)/a'
at 0 "substitution outside the folder"         kimi/k3 "$HOME/open" 'cat $(echo dmF1bHQ= | base64 -d)/a'
at 0 "commit message from a substitution"      kimi/k3 "$HOME/open" 'git commit -m "$(cat msg.txt)"'
at 0 "loop variable outside the folder"        kimi/k3 "$HOME/open" 'for f in *.txt; do wc -l "$f"; done'
at 2 "variable after a path into the folder"   kimi/k3 "$HOME/open" 'cat ~/va$X/a'
at 2 "variable after the parent of the folder" kimi/k3 "$HOME/open" 'cat ../$X/a'
at 2 "two assigned parts joined"               kimi/k3 "$HOME/open" 'A=~/va; B=ult; cat $A$B/a'
at 2 "brace range into the folder"             kimi/k3 "$HOME/open" 'cat ~/vaul{s..u}/a'
at 0 "brace list outside the folder"           kimi/k3 "$HOME/open" 'ls ~/open/{a,b}'
at 0 "exit status variable"                    kimi/k3 "$HOME/open" 'make; echo $?'
at 0 "variable with a path elsewhere"          kimi/k3 "$HOME/open" 'cp "$f" /tmp/out; ls ~/open/$d'
# a literal that leads to the folder plus anything unresolved is refused, however it is joined
at 2 "append to a variable"                    kimi/k3 "$HOME/open" 'X=~/vau; X+=lt; cat $X/a'
at 2 "loop variable holds the start"           kimi/k3 "$HOME/open" 'for d in ~/vau; do cat ${d}lt/a; done'
at 2 "last argument variable"                  kimi/k3 "$HOME/open" 'ls ~/vau 2>/dev/null; cat ${_}lt/a'
at 2 "variable built from home"                kimi/k3 "$HOME/open" 'X=~; X=$X/vault; cat $X/a'
at 2 "read into a variable"                    kimi/k3 "$HOME/open" 'read X <<< ~/vau; cat ${X}lt/a'
at 2 "printf into a variable"                  kimi/k3 "$HOME/open" 'printf -v X %s ~/vau; cat ${X}lt/a'
at 2 "glob before a variable"                  kimi/k3 "$HOME/open" 'for f in a; do cat ~/va*/$f; done'
at 2 "glob before a substitution"              kimi/k3 "$HOME/open" 'cat ~/v?ult/$(echo a)'
at 2 "tilde inside a default value"            kimi/k3 "$HOME/open" 'cat ${X:-~/vault}/a'
at 2 "cd to a built path"                      kimi/k3 "$HOME/open" 'X=~; X=$X/vault; cd $X && cat a'
at 2 "cd to a glob and a variable"             kimi/k3 "$HOME/open" 'cd ~/va*${Q} && cat a'
at 2 "path glued after a variable"             kimi/k3 "$HOME/open" "cat \${X}$HOME/vau\${Y}lt/a"
at 2 "path glued after a substitution"         kimi/k3 "$HOME/open" "cat \$(true)$HOME/vau\${Y}lt/a"
at 2 "dotdot after a variable"                 kimi/k3 "$HOME/open" 'cat $X../vault/a'
at 2 "dotdot split by a variable"              kimi/k3 "$HOME/open" 'cat .$X./vault/a'
at 2 "relative path after cd elsewhere"        kimi/k3 "$HOME/open" 'cd ~/vault-old && cat ../vault/a'
at 0 "relative path after cd stays outside"    kimi/k3 "$HOME/open" 'cd ~/vault-old && cat ../open/a'
at 2 "huge brace range"                        kimi/k3 "$HOME" 'echo {a..z}{a..z}{a..z} $X'
# model switches: every model the bridge has seen for the session must be local
mkdir -p "$BYOM_HOME/logs/sessions"
sess() { printf '{"session_id":"%s","cwd":"%s","tool_name":"Read","tool_input":{"file_path":"%s"}}' "$1" "$HOME/open" "$HOME/vault/a"; }
printf 'ollama/q\n' > "$BYOM_HOME/logs/sessions/aaaaaaaa"
hook 0 "session used only local models"        ollama/q "$(sess aaaaaaaa-1111)"
printf 'ollama/q\nzai/glm-5\n' > "$BYOM_HOME/logs/sessions/bbbbbbbb"
hook 2 "session switched to a cloud model"     ollama/q "$(sess bbbbbbbb-2222)"
printf 'ollama/q\nclaude-haiku-5-5\n' > "$BYOM_HOME/logs/sessions/cccccccc"
hook 2 "session background model is Claude"    ollama/q "$(sess cccccccc-3333)"
hook 0 "session without a bridge file"         ollama/q "$(sess dddddddd-4444)"
hook 2 "launch model is cloud"                 kimi/k3  "$(sess aaaaaaaa-1111)"
hook 2 "session record alone grants nothing"   ""       "$(sess aaaaaaaa-1111)"
mkfifo "$BYOM_HOME/logs/sessions/eeeeeeee"
hook 2 "session record is not a plain file"    ollama/q "$(sess eeeeeeee-5555)"
rec=$(printf '{"session_id":"bbbbbbbb-2222","cwd":"%s","tool_name":"Write","tool_input":{"file_path":"%s","content":""}}' "$HOME/open" "$BYOM_HOME/logs/sessions/bbbbbbbb")
hook 2 "cloud model cannot edit its session record" ollama/q "$rec"
at 2 "cloud model cannot empty the record in Bash" kimi/k3 "$HOME/open" ": > $BYOM_HOME/logs/sessions/bbbbbbbb"
if [ "$(uname)" = Darwin ]; then
  printf '{"local_only":["~/\\u00dcber"]}' > "$BYOM_HOME/path-rules.json"
  case_ 2 "NFD path matches NFC folder" kimi/k3 Read '{"file_path":"~/u\u0308ber/a"}'
  printf '{"local_only":["~/vault"]}' > "$BYOM_HOME/path-rules.json"
fi
# fail closed: never exit 1
case_ 2 "tool_input is a list"    kimi/k3 Read '[1]'
case_ 2 "file_path not a string"  kimi/k3 Read '{"file_path":5}'
hook 2 "input not json"           kimi/k3 'garbage'
hook 2 "input not an object"      kimi/k3 '[1]'
printf '{"local_only":[1]}' > "$BYOM_HOME/path-rules.json"
case_ 2 "local_only holds a number" kimi/k3 Read '{}'
printf '{"local_only":["~/vault"],"local_providers":"ollama"}' > "$BYOM_HOME/path-rules.json"
inv=$(printf '{"cwd":"%s","tool_input":{}}' "$HOME/vault")
hook 2 "local_providers is a string" o/x "$inv"
printf '{"local_only":["~/vault"],"local_providers":["ollama"]}' > "$BYOM_HOME/path-rules.json"
hook 0 "local_providers exact list" ollama/q "$inv"
printf '{"local_only":["vault"]}' > "$BYOM_HOME/path-rules.json"
case_ 2 "relative folder entry"   kimi/k3 Read '{}'
got=0; (cd "$HOME/open" && "$byom" check-paths --model kimi/k3 2>/dev/null) || got=$?
if [ "$got" != 2 ]; then echo "FAIL byom: relative folder entry (want 2, got $got)"; fail=1; else echo "ok   byom: relative folder entry"; fi
printf '{"local_only":["~/vault"]}' > "$BYOM_HOME/path-rules.json"
# no rules file: everything allowed
rm "$BYOM_HOME/path-rules.json"
expect 0 "no rules file"                     openai/gpt-5.6-sol "$HOME/vault"     '{}'
# malformed rules: refuse
printf '{"local_onyl":[]}' > "$BYOM_HOME/path-rules.json"
expect 2 "malformed rules refuse"            ollama/qwen3       "$HOME/open"      '{}'
exit $fail
