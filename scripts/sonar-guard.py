#!/usr/bin/env python3
"""Static SonarCloud guardrails for Rust, GitHub Actions, and install.sh."""

from __future__ import annotations

import pathlib
import re
import subprocess
import sys

RUST_MODE_RE = re.compile(
    r"\b(?:from_mode|set_mode)\s*\(\s*(0o[0-7_]+|0x[0-9a-fA-F_]+|[0-9]+)\s*\)"
)
ASYNC_FN_RE = re.compile(r"\basync\s+fn\b")
SPAWN_BLOCKING_RE = re.compile(r"\bspawn_blocking\s*\(")
BLOCKING_IN_ASYNC_RE = re.compile(
    r"\bstd::process::Command\b"
    r"|\bstd::thread::sleep\b"
    r"|\bstd::fs::(?!Permissions\b|Metadata\b|FileType\b|OpenOptions\b)[a-z_][a-z0-9_]*\b"
)
WORKFLOW_USES_RE = re.compile(r"^\s*(?:-\s*)?uses:\s*([^\s#]+)")
SHA_PIN_RE = re.compile(r"@[0-9a-f]{40}\b")
PERMISSIONS_RE = re.compile(r"(?m)^\s*permissions\s*:")
SECRET_TOKEN_RE = re.compile(
    r"\b(?:sk-(?:or-v1-|proj-|ant-api\d*-)?[A-Za-z0-9_-]{24,}|AIza[0-9A-Za-z_-]{30,}|ghp_[0-9A-Za-z]{30,})\b"
    r"|\bBearer\s+(?!<)[A-Za-z0-9._-]{28,}\b"
)
TAILSCALE_IP_RE = re.compile(r"\b100\.(?:6[4-9]|[7-9]\d|1[01]\d|12[0-7])\.\d{1,3}\.\d{1,3}\b")
BARE_ARCHIVE_SPAWN_RE = re.compile(
    r"""\bspawn(?:Sync)?\s*\(\s*['"](?:tar|unzip|powershell(?:\.exe)?)['"]"""
)
RAW_FETCH_RE = re.compile(r"\bfetch\s*\(")
MAX_RUST_COGNITIVE_COMPLEXITY = 15
CFG_TEST_RE = re.compile(r"#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]")
RUST_FN_RE = re.compile(r"\bfn\s+([A-Za-z_][A-Za-z0-9_]*)\b")
COMPLEXITY_TOKEN_RE = re.compile(r"\b(?:if|else|match|for|while|loop)\b|&&|\|\||=>|[;{}]")
CONTROL_FLOW_TOKENS = {"if", "match", "for", "while", "loop"}
LEGACY_COMPLEXITY_CAPS: dict[tuple[str, str], int] = {
    ("src/backup.rs", "create_backup"): 16,
    ("src/backup.rs", "serialize_bundle"): 16,
    ("src/backup.rs", "parse_portable_payload"): 24,
    ("src/config.rs", "from_map"): 17,
    ("src/config.rs", "apply_patch"): 26,
    ("src/connectors/claude.rs", "disconnect"): 22,
    ("src/connectors/codex.rs", "connect"): 17,
    ("src/connectors/codex.rs", "disconnect"): 23,
    ("src/connectors/config_io.rs", "strip_jsonc"): 47,
    ("src/connectors/config_io.rs", "skip_ws_and_comments"): 16,
    ("src/connectors/config_io.rs", "remove_opencode_mcp_jsonc"): 20,
    ("src/db/graph.rs", "memory_context"): 25,
    ("src/db/graph.rs", "compute_edges_for_nodes_locked"): 109,
    ("src/db/graph.rs", "compute_edges_for_focal_locked"): 53,
    ("src/db/memories.rs", "update_memory"): 17,
    ("src/db/memories.rs", "append_handoff_section"): 22,
    ("src/db/memories.rs", "build_briefing_locked"): 20,
    ("src/db/portable.rs", "export_portable_bundle_tx"): 45,
    ("src/db/portable.rs", "run_import_tx"): 131,
    ("src/db/search.rs", "ranked_memory_matches"): 72,
    ("src/db/sessions.rs", "summarize_raw_payload"): 29,
    ("src/distill.rs", "distill_session_pass"): 36,
    ("src/distill.rs", "run_periodic_maintenance"): 18,
    ("src/embed.rs", "embed_text"): 25,
    ("src/hooks.rs", "handle_hook"): 93,
    ("src/hooks.rs", "extract_cwd"): 22,
    ("src/main.rs", "run_start"): 16,
    ("src/main.rs", "run_serve"): 16,
    ("src/main.rs", "bind_with_handoff"): 19,
    ("src/main.rs", "run_setup"): 28,
    ("src/main.rs", "run_status"): 27,
    ("src/main.rs", "run_search"): 18,
    ("src/main.rs", "run_sync_cmd"): 44,
    ("src/mcp.rs", "execute_tool_call"): 27,
    ("src/sync/mod.rs", "init_sync_with_remote"): 24,
    ("src/sync/mod.rs", "update_sync_config_with_remote"): 21,
    ("src/sync/mod.rs", "run_sync_inner"): 99,
    ("src/sync/remote.rs", "ensure_git_repo_configured"): 21,
    ("src/sync/vault.rs", "materialize_vault_sync"): 27,
    ("src/sync/vault.rs", "read_vault_bundle_sync"): 33,
    ("src/sync/vault.rs", "verify_vault_at_paths"): 77,
}
GUARD_EXTS = {".rs", ".ts", ".tsx", ".mjs", ".js", ".py", ".sh", ".md", ".yml", ".yaml", ".json"}
LOCK_NAMES = {"Cargo.lock", "pnpm-lock.yaml", "package-lock.json"}


def line_number(src: str, pos: int) -> int:
    return src.count("\n", 0, pos) + 1


def skip_line_comment(src: str, idx: int, out: list[str]) -> int:
    n = len(src)
    while idx < n and src[idx] != "\n":
        out.append(" ")
        idx += 1
    return idx


def skip_block_comment(src: str, idx: int, out: list[str]) -> int:
    n = len(src)
    depth = 1
    out.append("  ")
    idx += 2
    while idx < n and depth > 0:
        pair = src[idx : idx + 2]
        if pair == "/*":
            depth += 1
            out.append("  ")
            idx += 2
        elif pair == "*/":
            depth -= 1
            out.append("  ")
            idx += 2
        else:
            out.append("\n" if src[idx] == "\n" else " ")
            idx += 1
    return idx


def match_raw_string_prefix(src: str, idx: int) -> tuple[int, str] | None:
    if idx > 0 and (src[idx - 1].isalnum() or src[idx - 1] == "_"):
        return None
    n = len(src)
    cursor = idx
    if src[cursor] in ("b", "c") and cursor + 1 < n and src[cursor + 1] == "r":
        cursor += 1
    elif src[cursor] != "r":
        return None

    cursor += 1
    hashes = 0
    while cursor < n and src[cursor] == "#":
        hashes += 1
        cursor += 1
    if cursor < n and src[cursor] == '"':
        return cursor + 1, '"' + ("#" * hashes)
    return None


def skip_raw_string(
    src: str, idx: int, content_start: int, end_seq: str, out: list[str]
) -> int:
    out.append(" " * (content_start - idx))
    cursor = content_start
    n = len(src)
    while cursor < n:
        if src.startswith(end_seq, cursor):
            out.append(" " * len(end_seq))
            return cursor + len(end_seq)
        out.append("\n" if src[cursor] == "\n" else " ")
        cursor += 1
    return cursor


def skip_quoted_string(src: str, idx: int, out: list[str]) -> int:
    n = len(src)
    out.append(" ")
    idx += 1
    while idx < n:
        ch = src[idx]
        if ch == "\\" and idx + 1 < n:
            out.append("\n" if src[idx + 1] == "\n" else "  ")
            idx += 2
        elif ch == '"':
            out.append(" ")
            return idx + 1
        else:
            out.append("\n" if ch == "\n" else " ")
            idx += 1
    return idx


def skip_char_literal(src: str, idx: int, out: list[str]) -> int | None:
    n = len(src)
    if idx + 2 >= n:
        return None
    if src[idx + 1] == "\\":
        cursor = idx + 2
        while cursor < n and src[cursor] not in ("'", "\n"):
            cursor += 1
        if cursor < n and src[cursor] == "'":
            out.append(" " * (cursor - idx + 1))
            return cursor + 1
        return None
    if src[idx + 2] == "'" and src[idx + 1] != "\n":
        out.append("   ")
        return idx + 3
    return None


def strip_rust_comments_and_strings(src: str) -> str:
    """Strip Rust comments and literals while keeping line numbers identical."""
    out: list[str] = []
    idx = 0
    n = len(src)
    while idx < n:
        ch = src[idx]
        nxt = src[idx + 1] if idx + 1 < n else ""
        if ch == "/" and nxt == "/":
            idx = skip_line_comment(src, idx, out)
            continue
        if ch == "/" and nxt == "*":
            idx = skip_block_comment(src, idx, out)
            continue
        raw = match_raw_string_prefix(src, idx) if ch in ("r", "b", "c") else None
        if raw is not None:
            idx = skip_raw_string(src, idx, raw[0], raw[1], out)
            continue
        if ch == '"':
            idx = skip_quoted_string(src, idx, out)
            continue
        if ch == "'":
            end_char = skip_char_literal(src, idx, out)
            if end_char is not None:
                idx = end_char
                continue
        out.append(ch)
        idx += 1
    return "".join(out)


def find_matching_delim(src: str, open_idx: int, open_ch: str, close_ch: str) -> int:
    depth = 0
    for idx in range(open_idx, len(src)):
        ch = src[idx]
        if ch == open_ch:
            depth += 1
        elif ch == close_ch:
            depth -= 1
            if depth == 0:
                return idx
    return len(src) - 1


def mask_spawn_blocking(body: str) -> str:
    masked = list(body)
    for match in SPAWN_BLOCKING_RE.finditer(body):
        open_paren = body.find("(", match.start())
        if open_paren == -1:
            continue
        end_paren = find_matching_delim(body, open_paren, "(", ")")
        for idx in range(open_paren, end_paren + 1):
            if masked[idx] != "\n":
                masked[idx] = " "
    return "".join(masked)


def check_rust_permissions(path: pathlib.Path, clean: str) -> list[str]:
    """Enforce rust:S2612: disallow world permissions or group-write in from_mode/set_mode."""
    errors: list[str] = []
    for match in RUST_MODE_RE.finditer(clean):
        val = int(match.group(1).replace("_", ""), 0)
        if (val & 0o007) != 0 or (val & 0o020) != 0:
            ln = line_number(clean, match.start())
            errors.append(
                f"{path}:{ln}: [rust:S2612] loose POSIX mode {match.group(1)} ({oct(val)}); use owner-only 0o700/0o600"
            )
    return errors


def check_rust_async_blocking(path: pathlib.Path, clean: str) -> list[str]:
    """Enforce rust:S7487: disallow blocking std::fs/std::process/std::thread::sleep in async fn."""
    errors: list[str] = []
    for match in ASYNC_FN_RE.finditer(clean):
        brace = clean.find("{", match.end())
        semi = clean.find(";", match.end())
        if brace == -1 or (semi != -1 and semi < brace):
            continue
        end = find_matching_delim(clean, brace, "{", "}")
        body_masked = mask_spawn_blocking(clean[brace : end + 1])
        for hit in BLOCKING_IN_ASYNC_RE.finditer(body_masked):
            ln = line_number(clean, brace + hit.start())
            errors.append(
                f"{path}:{ln}: [rust:S7487] blocking call `{hit.group(0)}` inside async fn; use tokio async API or spawn_blocking"
            )
    return errors


def check_workflows(wf_dir: pathlib.Path | None = None) -> list[str]:
    """Check third-party action SHA pinning, permissions, and cargo --locked in GitHub workflows."""
    errors: list[str] = []
    target_dir = pathlib.Path(".github/workflows") if wf_dir is None else wf_dir
    if not target_dir.is_dir():
        return errors
    paths = sorted(list(target_dir.glob("*.yml")) + list(target_dir.glob("*.yaml")))
    for path in paths:
        text = path.read_text(encoding="utf-8")
        if not PERMISSIONS_RE.search(text):
            errors.append(
                f"{path}:1: workflow must declare explicit top-level or job-level `permissions:`"
            )
        for idx, line in enumerate(text.splitlines(), start=1):
            stripped = line.lstrip()
            if stripped.startswith("#"):
                continue
            uses_m = WORKFLOW_USES_RE.match(line)
            if uses_m:
                target = uses_m.group(1)
                if not target.startswith("actions/") and not SHA_PIN_RE.search(target):
                    errors.append(
                        f"{path}:{idx}: third-party action `{target}` must be pinned to a 40-char commit SHA"
                    )
            if "cargo build" in line and "--release" in line and "--locked" not in line:
                errors.append(
                    f"{path}:{idx}: `cargo build --release` must pass `--locked`"
                )
    return errors


def check_installer(installer_path: pathlib.Path | None = None) -> list[str]:
    """Enforce HTTPS/TLS 1.2 flags on curl invocations in install.sh."""
    errors: list[str] = []
    installer = pathlib.Path("install.sh") if installer_path is None else installer_path
    if not installer.is_file():
        return errors
    for idx, line in enumerate(installer.read_text(encoding="utf-8").splitlines(), start=1):
        stripped = line.lstrip()
        if stripped.startswith("#"):
            continue
        if re.search(r"\bcurl\s", stripped) and (
            "--proto '=https'" not in stripped or "--tlsv1.2" not in stripped
        ):
            errors.append(
                f"{installer}:{idx}: curl invocation must include `--proto '=https' --tlsv1.2`"
            )
    return errors


def iter_repo_text_files() -> list[pathlib.Path]:
    try:
        out = subprocess.check_output(["git", "ls-files"], stderr=subprocess.DEVNULL, text=True)
        candidates = [pathlib.Path(line) for line in out.splitlines() if line]
    except (subprocess.SubprocessError, OSError):
        candidates = []
        for top in ("src", "tests", "docs", "ui/src", "scripts", "npm"):
            top_dir = pathlib.Path(top)
            if top_dir.is_dir():
                candidates.extend(sorted(top_dir.rglob("*")))
    return [
        p
        for p in candidates
        if p.is_file() and p.suffix in GUARD_EXTS and p.name not in LOCK_NAMES
    ]


def check_leaked_secrets(
    files: list[pathlib.Path] | None = None,
    private_patterns_path: pathlib.Path | None = None,
) -> list[str]:
    """Fail if real API keys, bearer tokens, Tailscale CGNAT IPs, or local private patterns appear."""
    errors: list[str] = []
    targets = iter_repo_text_files() if files is None else files

    priv_path = (
        pathlib.Path(".git/info/ox1-private-patterns")
        if private_patterns_path is None
        else private_patterns_path
    )
    private_res: list[tuple[str, re.Pattern[str]]] = []
    if priv_path.is_file():
        for raw_line in priv_path.read_text(encoding="utf-8").splitlines():
            pat = raw_line.strip()
            if pat and not pat.startswith("#"):
                private_res.append((pat, re.compile(pat, re.IGNORECASE)))

    for path in targets:
        text = path.read_text(encoding="utf-8", errors="ignore")
        for idx, line in enumerate(text.splitlines(), start=1):
            if "sonar-guard: allow-fixture" in line:
                continue
            secret_m = SECRET_TOKEN_RE.search(line)
            if secret_m and "1234567890" not in secret_m.group(0):
                errors.append(
                    f"{path}:{idx}: possible leaked secret/bearer token; scrub before committing"
                )
            if TAILSCALE_IP_RE.search(line):
                errors.append(
                    f"{path}:{idx}: private Tailscale CGNAT IP literal; keep infra IPs out of public repo"
                )
            for label, pat_re in private_res:
                if pat_re.search(line):
                    errors.append(
                        f"{path}:{idx}: matched private pattern `{label}` from {priv_path.name}"
                    )
    return errors


def check_launcher_and_api(root: pathlib.Path | None = None) -> list[str]:
    """Enforce fixed system binary resolution in npm launcher and same-origin API fetches in UI."""
    errors: list[str] = []
    base = pathlib.Path(".") if root is None else root

    launcher = base / "npm/bin/0x1-memory.mjs"
    if launcher.is_file():
        launcher_text = launcher.read_text(encoding="utf-8")
        if "resolveSystemBin" not in launcher_text:
            errors.append(f"{launcher}:1: launcher must resolve archive tools via resolveSystemBin")
        for idx, line in enumerate(launcher_text.splitlines(), start=1):
            if BARE_ARCHIVE_SPAWN_RE.search(line):
                errors.append(
                    f"{launcher}:{idx}: bare archive tool spawn; use resolveSystemBin fixed system paths"
                )

    api_ts = base / "ui/src/api.ts"
    if api_ts.is_file():
        api_text = api_ts.read_text(encoding="utf-8")
        if "resolveSameOriginApiUrl" not in api_text or "fetch(target" not in api_text:
            errors.append(
                f"{api_ts}:1: UI fetch calls must route through resolveSameOriginApiUrl"
            )

    pages_dir = base / "ui/src/pages"
    if pages_dir.is_dir():
        for page in sorted(pages_dir.glob("*.tsx")):
            for idx, line in enumerate(page.read_text(encoding="utf-8").splitlines(), start=1):
                if RAW_FETCH_RE.search(line):
                    errors.append(
                        f"{page}:{idx}: direct fetch() in UI page; route requests through ui/src/api.ts"
                    )
    return errors


def mask_cfg_test_blocks(clean: str) -> str:
    chars = list(clean)
    for match in CFG_TEST_RE.finditer(clean):
        brace = clean.find("{", match.end())
        semi = clean.find(";", match.end())
        if brace != -1 and (semi == -1 or brace < semi):
            end = find_matching_delim(clean, brace, "{", "}")
            for idx in range(match.start(), end + 1):
                if chars[idx] != "\n":
                    chars[idx] = " "
    return "".join(chars)


def _consume_complexity_token(
    tok: str,
    next_tok: str | None,
    stack: list[int],
    pending_nest: bool,
    last_bool_op: str | None,
) -> tuple[int, bool, str | None, int]:
    if tok == "{":
        stack.append(int(bool(stack) and pending_nest))
        return 0, False, None, 1
    if tok == "}":
        if stack:
            stack.pop()
        return 0, False, None, 1
    if tok in (";", "=>"):
        return 0, False, None, 1
    if tok == "else":
        step = 2 if next_tok == "if" else 1
        return 1, True, None, step
    if tok in CONTROL_FLOW_TOKENS:
        return 1 + sum(stack), True, None, 1
    return int(tok != last_bool_op), pending_nest, tok, 1


def rust_fn_cognitive_complexity(body: str) -> int:
    """Estimate Sonar-style cognitive complexity (rust:S3776) over a Rust fn body."""
    score = 0
    stack: list[int] = []
    pending_nest = False
    last_bool_op: str | None = None
    tokens = [m.group(0) for m in COMPLEXITY_TOKEN_RE.finditer(body)]
    idx = 0
    while idx < len(tokens):
        next_tok = tokens[idx + 1] if idx + 1 < len(tokens) else None
        delta, pending_nest, last_bool_op, step = _consume_complexity_token(
            tokens[idx], next_tok, stack, pending_nest, last_bool_op
        )
        score += delta
        idx += step
    return score


def check_rust_cognitive_complexity(
    path: pathlib.Path,
    clean: str,
    max_complexity: int = MAX_RUST_COGNITIVE_COMPLEXITY,
    legacy_caps: dict[tuple[str, str], int] | None = None,
) -> list[str]:
    """Enforce rust:S3776 cognitive complexity <= 15 on src/ functions with legacy ratchet."""
    if not path.as_posix().startswith("src/"):
        return []
    caps = LEGACY_COMPLEXITY_CAPS if legacy_caps is None else legacy_caps
    masked = mask_cfg_test_blocks(clean)
    errors: list[str] = []
    pos = 0
    while True:
        match = RUST_FN_RE.search(masked, pos)
        if not match:
            break
        brace = masked.find("{", match.end())
        semi = masked.find(";", match.end())
        if brace == -1 or (semi != -1 and semi < brace):
            pos = match.end()
            continue
        end = find_matching_delim(masked, brace, "{", "}")
        fn_name = match.group(1)
        score = rust_fn_cognitive_complexity(masked[brace : end + 1])
        cap = caps.get((path.as_posix(), fn_name), max_complexity)
        if score > cap:
            ln = line_number(masked, match.start())
            errors.append(
                f"{path}:{ln}: [rust:S3776] `{fn_name}` cognitive complexity {score} exceeds cap {cap}; extract helpers"
            )
        pos = end + 1
    return errors


def main() -> int:
    errors: list[str] = []
    rust_files = sorted(
        list(pathlib.Path("src").rglob("*.rs")) + list(pathlib.Path("tests").rglob("*.rs"))
    )
    for path in rust_files:
        clean = strip_rust_comments_and_strings(path.read_text(encoding="utf-8"))
        errors.extend(check_rust_permissions(path, clean))
        errors.extend(check_rust_async_blocking(path, clean))
        errors.extend(check_rust_cognitive_complexity(path, clean))
    errors.extend(check_workflows())
    errors.extend(check_installer())
    errors.extend(check_leaked_secrets())
    errors.extend(check_launcher_and_api())

    if errors:
        print("Sonar static guardrail violations:", file=sys.stderr)
        for err in errors:
            print(f"  - {err}", file=sys.stderr)
        return 1

    print("Sonar static guardrails passed.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
