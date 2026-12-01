#!/usr/bin/env python3
"""PreToolUse hook: refuse a cloud model where path-rules.json says local only.

Reads the hook JSON on stdin. Exits 2 with a reason on stderr when the session cwd or a
path in the tool input is under a `local_only` folder and the model is not local.
Checked: the cwd, path inputs, Bash command tokens (heuristic, not a sandbox), and the
roots of Glob and Grep searches. Fails closed: any error, malformed config or malformed
input exits 2 (exit 1 would let the tool run).
The model comes from ANTHROPIC_MODEL (byom sets it at launch) or the hook's "model" field;
with neither it counts as cloud. It is local only when it and every model the session has
sent a request to are local. byom's bridge lists those in logs/sessions/<first 8 of the
session ID> before a request leaves, which is how a /model switch or a --model flag is seen.
That folder is guarded like a local-only folder.
In a Bash command, brace lists are expanded and checked. A command that holds a variable or a
substitution is refused when it runs at or above a local-only folder, or when any literal
path in it is in one, above one, or the start of one's name (~/va$X, cd ~; cat $X). A path
that comes entirely out of a substitution is not seen.
Rules: $BYOM_HOME/path-rules.json, else ~/.byom/path-rules.json. Standalone; needs only python3.
Not installed anywhere by byom; add it to a settings file yourself.
"""
import glob as globmod
import json, os, re, stat, sys, unicodedata

PATH_KEYS = ("file_path", "path", "notebook_path", "directory")
GLOB_CHARS = "*?[{"
DELIMS = r"[\s;|&<>()`=]+"


class Refuse(Exception):
    pass


def fold(path):
    if sys.platform != "darwin":
        return path
    return unicodedata.normalize("NFC", path).lower()  # APFS matches canonical equivalents


def resolve(path, cwd, home):
    if path == "~" or path.startswith("~/"):
        path = home + path[1:]
    if not os.path.isabs(path):
        path = os.path.join(cwd, path)
    return os.path.realpath(path)  # follows symlinks component by component


def under(path, folder):
    path, folder = fold(path), fold(folder)
    return path == folder or path.startswith(folder.rstrip("/") + "/")


def is_local(model, local_providers):
    if not model or model.startswith("claude"):
        return False
    return "/" in model and model.split("/", 1)[0] in local_providers


def expand_home(text, home):
    text = text.replace("${HOME}", home).replace("$HOME", home)
    return re.sub(
        r"(^|[^\w/.~*?\]$])~(?=/|$|[\s;|&<>)}:])", lambda m: m.group(1) + home, text
    )


def literal_root(pattern):
    parts = pattern.split("/")
    keep = []
    for part in parts:
        if any(c in part for c in GLOB_CHARS):
            break
        keep.append(part)
    return "/".join(keep) or ("/" if pattern.startswith("/") else ".")


BRACE = re.compile(r"(?<!\$)\{([^{}]*(?:,|\.\.)[^{}]*)\}")


def expand_braces(word, limit=64):
    """The words bash makes from a brace list or range, or None when there are too many
    or the form is not understood."""
    words = [word]
    for _ in range(8):
        grown = []
        for w in words:
            m = BRACE.search(w)
            if not m:
                grown.append(w)
                continue
            body = m.group(1)
            if "," in body:
                items = body.split(",")
            else:
                ends = body.split("..")
                if len(ends) != 2:
                    return None
                a, b = ends
                if re.fullmatch(r"-?\d+", a) and re.fullmatch(r"-?\d+", b):
                    a, b = int(a), int(b)
                    step = 1 if a <= b else -1
                    if abs(b - a) >= limit:
                        return None
                    items = [str(n) for n in range(a, b + step, step)]
                elif len(a) == 1 and len(b) == 1:
                    step = 1 if a <= b else -1
                    if abs(ord(b) - ord(a)) >= limit:
                        return None
                    items = [chr(n) for n in range(ord(a), ord(b) + step, step)]
                else:
                    return None
            grown.extend(w[:m.start()] + item + w[m.end():] for item in items)
            if len(grown) > limit:
                return None
        if grown == words:
            return words
        words = grown
    return None


def bash_tokens(command, home):
    text = expand_home(command.replace('"', "").replace("'", "").replace("\\", ""), home)
    text = re.sub(r"\S+", lambda m: " ".join(expand_braces(m.group(0)) or [m.group(0)]), text)
    return text, [t for t in re.split(DELIMS, text) if t]


READERS = {"grep", "egrep", "fgrep", "rg", "ag", "ack", "find", "ls", "tar", "rsync", "cp", "du", "tree"}
PATTERN_FIRST = {"grep", "egrep", "fgrep", "rg", "ag", "ack"}  # first plain argument is the pattern
VALUE_FLAGS = {  # the next word is the flag's value, not a path
    "-e", "-f", "-A", "-B", "-C", "-m", "-t", "-T", "-g", "-d", "-D", "-j", "-M",
    "--regexp", "--file", "--include", "--exclude", "--exclude-dir", "--type", "--type-not",
    "--glob", "--iglob", "--max-count", "--max-depth", "--context", "--after-context",
    "--before-context",
}
RG_VALUE_FLAGS = {
    "-E", "-r", "--encoding", "--replace", "--sort", "--sortr", "--pre", "--pre-glob",
    "--max-filesize", "--max-columns", "--threads", "--color", "--colors", "--engine",
    "--ignore-file", "--type-add", "--type-clear", "--path-separator", "--context-separator",
    "--field-match-separator", "--field-context-separator", "--dfa-size-limit",
    "--regex-size-limit", "--hostname-bin", "--hyperlink-format",
}
PATTERN_FLAGS = {"-e", "-f", "--regexp", "--file"}
RECURSIVE_FLAGS = {"grep": "rR", "egrep": "rR", "fgrep": "rR", "ls": "R", "cp": "rRa", "du": "", "tree": ""}
UNRESOLVED = re.compile(r"\$|`|\{[^}]*(,|\.\.)[^}]*\}")


def strings_in(value):
    if isinstance(value, str):
        yield value
    elif isinstance(value, dict):
        for k, v in value.items():
            yield from strings_in(k)
            yield from strings_in(v)
    elif isinstance(value, (list, tuple)):
        for v in value:
            yield from strings_in(v)


def is_recursive(name, args):
    if name in ("rg", "ag", "ack", "find", "tar", "rsync", "du", "tree"):
        return True
    letters = RECURSIVE_FLAGS.get(name, "")
    for a in args:
        if a.startswith("--"):
            if a in ("--recursive", "--dereference-recursive"):
                return True
        elif a.startswith("-") and any(c in letters for c in a[1:]):
            return True
    return False


def search_roots(name, args, cur, home, piped):
    """What a recursive reader walks: every plain argument that exists, and the current
    folder when no path is left after the flags, their values and the search pattern.
    `piped`: the command reads a pipe, which rg searches instead of the current folder."""
    plain, paths, value_next, pattern_given = [], [], False, False
    value_flags = VALUE_FLAGS | RG_VALUE_FLAGS if name == "rg" else VALUE_FLAGS
    for a in args:
        if a.startswith("-"):
            flag = a if a.startswith("--") else "-" + a[-1]
            value_next = name in PATTERN_FIRST and flag in value_flags
            pattern_given = pattern_given or (value_next and flag in PATTERN_FLAGS)
            continue
        plain.append(a)
        if value_next:
            value_next = False
        else:
            paths.append(a)
    if name in PATTERN_FIRST and not pattern_given:
        paths = paths[1:]
    if name == "find":  # paths come before the first expression
        paths = []
        for a in args:
            if a.startswith("-") or a == "!":
                break
            paths.append(a)
    found = [a for a in plain if os.path.exists(resolve(a, cur, home))]
    from_stdin = piped and name == "rg" and "--files" not in args
    if not from_stdin and not any(a in found for a in paths):
        found.append(".")
    return found


# A "/" that starts a path: not one inside a relative path or after a variable.
PATH_START = re.compile(r"(?<![\w.~*?\]$})])/[^\s;|&<>()`=$*?\[\]{},:]*")


def toward(path, roots):
    """Whether a literal path is in a local-only folder, above one, or the start of one's name."""
    forms = {os.path.normpath(path), os.path.realpath(path)}
    return any(under(p, r) or fold(r).startswith(fold(p)) for p in forms for _, r in roots)


def leads(text, cwd, roots):
    """A literal in the command that an unresolved part could extend into a local-only
    folder, or None."""
    if any(under(r, cwd) for _, r in roots):
        return "the current folder"
    for m in PATH_START.finditer(text):
        if toward(m.group(0), roots):
            return m.group(0)
    for t in re.split(DELIMS, text):
        lead = re.split(r"[$*?\[{]", t)[0]
        if not t.startswith("/") and ".." in lead.split("/") and toward(os.path.join(cwd, lead), roots):
            return t
    return None


def bash_checks(text, raw, cwd, home, roots):
    """Extra Bash targets: (label, path, ancestor). Raises Refuse on unresolvable forms."""
    targets = []
    exists = any(os.path.exists(r) for _, r in roots)
    if exists:
        if re.search(r"\\x[0-9a-fA-F]{2}|\\[0-7]{3}|\$'", raw):
            raise Refuse("escape sequences in a command can hide a path; refusing")
        hidden = next((w for w in text.split() if UNRESOLVED.search(w)), None)
        lead = hidden and leads(text, cwd, roots)
        if lead:
            raise Refuse(
                f"{hidden!r} has an unresolved variable, brace or substitution, and {lead} "
                "leads to a local-only folder; refusing"
            )
    cur, above = cwd, False
    parts = re.split(r"([;|&\n]+)", text)
    for n in range(0, len(parts), 2):
        seg, piped = parts[n], n > 0 and parts[n - 1].strip() in ("|", "|&")
        words = [w for w in re.split(DELIMS, seg) if w]
        if not words:
            continue
        if words[0] in ("cd", "pushd"):
            arg = next((w for w in words[1:] if not w.startswith("-")), "~")
            if arg in ("~", "") and len(words) == 1:
                arg = home
            cur = resolve(arg, cur, home)
            if any(under(r, cur) for _, r in roots):
                above = True
            continue
        if above:
            for w in words[1:]:
                if not (w.startswith(("-", "/", "~"))):
                    raise Refuse(f"relative argument {w!r} after cd to or above a local-only folder; refusing")
        if cur != cwd:  # after a cd, relative words start from its target
            targets.extend((w, resolve(w, cur, home), False) for w in words if not w.startswith("-"))
        for i, w in enumerate(words):
            name = os.path.basename(w)
            if name in READERS:
                args = words[i + 1:]
                if not is_recursive(name, args):
                    break
                for a in search_roots(name, args, cur, home, piped):
                    targets.append((a, resolve(a, cur, home), True))
                break
    return targets


def session_models(state, session):
    """Model IDs the bridge has sent this session's requests to; none without a bridge file."""
    name = session[:8]
    if not name or not re.fullmatch(r"[A-Za-z0-9_-]+", name):
        return []
    path = os.path.join(state, "logs", "sessions", name)
    try:
        info = os.lstat(path)
    except FileNotFoundError:
        return []
    if not stat.S_ISREG(info.st_mode) or info.st_size > 1 << 20:
        raise Refuse(f"{path} is not a plain session record")
    with open(path) as f:
        return [line.strip() for line in f if line.strip()]


def load_rules(state):
    try:
        with open(os.path.join(state, "path-rules.json")) as f:
            rules = json.load(f)
    except FileNotFoundError:
        return None
    if not isinstance(rules, dict) or set(rules) - {"local_only", "local_providers"}:
        raise Refuse("path-rules.json is malformed")
    folders = rules.get("local_only", [])
    providers = rules.get("local_providers", ["ollama", "lmstudio"])
    for name, value in (("local_only", folders), ("local_providers", providers)):
        if not isinstance(value, list) or not all(isinstance(v, str) for v in value):
            raise Refuse(f"{name} in path-rules.json must be a list of strings")
    for f in folders:
        f = f.strip()
        if not f or not (f.startswith("/") or f == "~" or f.startswith("~/")):
            raise Refuse(f"local_only entry {f!r} must be an absolute or ~/ path")
    return folders, providers


def main():
    home = os.path.expanduser("~")
    state = os.environ.get("BYOM_HOME") or os.path.join(home, ".byom")
    loaded = load_rules(state)
    if loaded is None:
        return 0
    folders, local_providers = loaded
    try:
        event = json.load(sys.stdin)
    except ValueError as e:
        raise Refuse(f"hook input is not JSON: {e}")
    if not isinstance(event, dict):
        raise Refuse("hook input is not an object")
    tool_input = event.get("tool_input")
    if tool_input is None:
        tool_input = {}
    cwd = event.get("cwd") or os.getcwd()
    seen = event.get("model") or ""
    if isinstance(seen, dict):
        seen = seen.get("id", "")
    tool = event.get("tool_name") or ""
    session = event.get("session_id") or ""
    if not (isinstance(tool_input, dict) and isinstance(cwd, str) and isinstance(seen, str)
            and isinstance(tool, str) and isinstance(session, str)):
        raise Refuse("hook input has fields of the wrong type")
    named = [m for m in (os.environ.get("ANTHROPIC_MODEL"), seen) if m]
    # The session record can only add models: without a named model the session is cloud.
    models = named + session_models(state, session)
    model = next((m for m in models if not is_local(m, local_providers)), "")
    if named and not model:
        return 0

    roots = [(f, resolve(f.strip(), cwd, home)) for f in folders]
    if roots:  # a cloud model must not edit the record of which models the session used
        records = os.path.join(state, "logs", "sessions")
        roots.append((records, resolve(records, cwd, home)))
    cwd = resolve(cwd, cwd, home)
    # (label, path, also_refuse_if_a_folder_is_under_it)
    targets = [(cwd, cwd, False)]
    for k in PATH_KEYS:
        v = tool_input.get(k)
        if v is not None and not isinstance(v, str):
            raise Refuse(f"tool_input.{k} is not a string")
        if v:
            targets.append((v, resolve(v, cwd, home), tool == "Grep" and k == "path"))
    if tool in ("Glob", "Grep"):
        base = resolve(tool_input.get("path") or cwd, cwd, home)
        if tool == "Grep" and not tool_input.get("path"):
            targets.append((base, base, True))
        key = "pattern" if tool == "Glob" else "glob"
        pat = tool_input.get(key)
        if pat is not None and not isinstance(pat, str):
            raise Refuse(f"tool_input.{key} is not a string")
        if pat:
            pat = expand_home(pat, home)
            root = resolve(literal_root(pat), base, home)
            targets.append((pat, root, "**" in pat))
    folder_forms = lambda: {f for folder, root in roots for f in (root, expand_home(folder.strip(), home))}
    for sv in strings_in(tool_input):
        sv = expand_home(sv, home)
        targets.append((sv, resolve(sv, cwd, home), False))
        for form in folder_forms():
            root = resolve(form, cwd, home)
            if re.search(re.escape(fold(form)) + r"(?=$|[/\s;|&<>()`}:,])", fold(sv)):
                targets.append((form, root, False))
    command = tool_input.get("command")
    if tool == "Bash" and command is not None:
        if not isinstance(command, str):
            raise Refuse("tool_input.command is not a string")
        text, tokens = bash_tokens(command, home)
        # The command as it reads with every variable and substitution empty: X../vault.
        bare = re.sub(r"\$\{\w*\}|\$\([^()]*\)|\$\w+|`[^`]*`", "", text)
        if bare != text:
            tokens += [t for t in re.split(DELIMS, bare) if t]
        targets.extend(bash_checks(text, command, cwd, home, roots))
        for t in tokens:
            targets.append((t, resolve(t, cwd, home), False))
            if any(c in t for c in "*?["):
                for m in globmod.glob(resolve(t, cwd, home))[:200]:
                    targets.append((t, resolve(m, cwd, home), False))
        # folder names containing spaces or quotes never survive tokenizing
        for folder, root in roots:
            for form in {root, expand_home(folder.strip(), home)}:
                pat = re.escape(fold(form)) + r"(?=$|[/\s;|&<>()`}:,])"
                if re.search(pat, fold(text)):
                    targets.append((form, root, False))

    for label, target, ancestor in targets:
        for folder, root in roots:
            if under(target, root) or (ancestor and under(root, target)):
                raise Refuse(
                    f"{label} is under {folder}, which is local-only; "
                    f"refusing cloud model {model or '(unknown)'}."
                )
    return 0


if __name__ == "__main__":
    try:
        code = main()
    except Refuse as e:
        print(f"byom-path-guard: {e}", file=sys.stderr)
        code = 2
    except BaseException as e:  # exit 1 is non-blocking; any failure must refuse
        print(f"byom-path-guard: internal error, refusing: {type(e).__name__}: {e}", file=sys.stderr)
        code = 2
    sys.exit(code)
