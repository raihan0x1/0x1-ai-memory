use crate::config::write_atomic_file;
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::path::Path;

pub(super) fn read_json(path: &Path) -> Result<Value> {
    let raw = std::fs::read_to_string(path)?;
    Ok(serde_json::from_str(&raw)?)
}

/// Returns empty JSON object only when file doesn't exist or is blank; fails safely on corrupt JSON.
pub(super) fn read_json_or_empty(path: &Path) -> Result<Value> {
    if !path.exists() {
        return Ok(json!({}));
    }
    let raw = std::fs::read_to_string(path)?;
    if raw.trim().is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_str(&raw).with_context(|| {
        format!(
            "Refusing to overwrite invalid JSON in {} (fix syntax or comments first)",
            path.display()
        )
    })
}

pub(super) fn write_json(path: &Path, val: &Value) -> Result<()> {
    let pretty = serde_json::to_string_pretty(val)?;
    write_atomic_file(path, &format!("{pretty}\n"))
}

pub(super) fn ensure_object(val: &mut Value) {
    if !val.is_object() {
        *val = json!({});
    }
}

pub(super) struct PortStatus {
    pub(super) configured_port: Option<u16>,
    pub(super) mismatch: bool,
}

pub(super) fn parse_leading_port(s: &str) -> Option<u16> {
    let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse().ok()
    }
}

pub(super) fn extract_url_port(url: &str) -> Option<u16> {
    let lower = url.to_ascii_lowercase();
    for host in ["127.0.0.1:", "localhost:", "[::1]:"] {
        if let Some((_, rest)) = lower.split_once(host) {
            return parse_leading_port(rest);
        }
    }
    None
}

pub(super) fn extract_hook_port(raw: &str, marker: &str) -> Option<u16> {
    let (_, after_marker) = raw.split_once(marker)?;
    let (_, after_flag) = after_marker.split_once("--port ")?;
    parse_leading_port(after_flag.trim_start())
}

pub(super) fn evaluate_port_status(
    expected: u16,
    mcp_port: Option<u16>,
    hook_port: Option<u16>,
) -> PortStatus {
    for port in [mcp_port, hook_port].into_iter().flatten() {
        if port != expected {
            return PortStatus {
                configured_port: Some(port),
                mismatch: true,
            };
        }
    }
    PortStatus {
        configured_port: mcp_port.or(hook_port),
        mismatch: false,
    }
}

pub(super) fn port_mismatch_note(configured_port: Option<u16>, active_port: u16) -> String {
    match configured_port {
        Some(p) => format!(
            "Port mismatch: configured for :{p}, Daemon running on :{active_port} — reconnect to update."
        ),
        None => format!(
            "Port mismatch: configured port differs from Daemon :{active_port} — reconnect to update."
        ),
    }
}

pub(super) fn has_opencode_binary() -> bool {
    for candidate in ["/opt/homebrew/bin/opencode", "/usr/local/bin/opencode"] {
        if Path::new(candidate).is_file() {
            return true;
        }
    }
    std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|dir| dir.join("opencode").is_file()))
        .unwrap_or(false)
}

/// Strips `//` line comments, `/* */` block comments, and trailing commas outside JSON strings.
pub(super) fn strip_jsonc(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut no_comments = Vec::with_capacity(len);
    let mut i = 0;
    let mut in_str = false;
    while i < len {
        let b = bytes[i];
        if in_str {
            no_comments.push(b);
            if b == b'\\' && i + 1 < len {
                i += 1;
                no_comments.push(bytes[i]);
            } else if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_str = true;
            no_comments.push(b);
            i += 1;
        } else if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
        } else if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] == b'\n' {
                    no_comments.push(b'\n');
                }
                i += 1;
            }
            i = (i + 2).min(len);
        } else {
            no_comments.push(b);
            i += 1;
        }
    }

    let mut out = Vec::with_capacity(no_comments.len());
    let mut j = 0;
    let nlen = no_comments.len();
    in_str = false;
    while j < nlen {
        let b = no_comments[j];
        if in_str {
            out.push(b);
            if b == b'\\' && j + 1 < nlen {
                j += 1;
                out.push(no_comments[j]);
            } else if b == b'"' {
                in_str = false;
            }
            j += 1;
            continue;
        }
        if b == b'"' {
            in_str = true;
            out.push(b);
            j += 1;
        } else if b == b',' {
            let mut k = j + 1;
            while k < nlen && no_comments[k].is_ascii_whitespace() {
                k += 1;
            }
            if k < nlen && matches!(no_comments[k], b'}' | b']') {
                j += 1;
                continue;
            }
            out.push(b);
            j += 1;
        } else {
            out.push(b);
            j += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(super) fn parse_jsonc(raw: &str) -> Result<Value> {
    let stripped = strip_jsonc(raw);
    Ok(serde_json::from_str(&stripped)?)
}

fn skip_ws_and_comments(b: &[u8], mut i: usize) -> usize {
    let len = b.len();
    while i < len {
        let ch = b[i];
        if ch.is_ascii_whitespace() {
            i += 1;
        } else if ch == b'/' && i + 1 < len && b[i + 1] == b'/' {
            i += 2;
            while i < len && b[i] != b'\n' {
                i += 1;
            }
        } else if ch == b'/' && i + 1 < len && b[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(b[i] == b'*' && b[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
        } else {
            break;
        }
    }
    i
}

fn scan_string_end(b: &[u8], start: usize) -> Option<usize> {
    if b.get(start) != Some(&b'"') {
        return None;
    }
    let mut i = start + 1;
    while i < b.len() {
        if b[i] == b'\\' {
            i += 2;
        } else if b[i] == b'"' {
            return Some(i + 1);
        } else {
            i += 1;
        }
    }
    None
}

fn scan_balanced(b: &[u8], start: usize, open: u8, close: u8) -> Option<usize> {
    if b.get(start) != Some(&open) {
        return None;
    }
    let mut i = start + 1;
    let mut depth = 1usize;
    while i < b.len() {
        let next = skip_ws_and_comments(b, i);
        if next >= b.len() {
            return None;
        }
        i = next;
        let ch = b[i];
        if ch == b'"' {
            i = scan_string_end(b, i)?;
        } else if ch == open {
            depth += 1;
            i += 1;
        } else if ch == close {
            depth -= 1;
            i += 1;
            if depth == 0 {
                return Some(i);
            }
        } else {
            i += 1;
        }
    }
    None
}

fn scan_value_end(b: &[u8], start: usize) -> Option<usize> {
    match b.get(start).copied()? {
        b'{' => scan_balanced(b, start, b'{', b'}'),
        b'[' => scan_balanced(b, start, b'[', b']'),
        b'"' => scan_string_end(b, start),
        _ => {
            let mut i = start;
            while i < b.len() {
                let ch = b[i];
                if ch.is_ascii_whitespace()
                    || matches!(ch, b',' | b'}' | b']')
                    || (ch == b'/' && i + 1 < b.len() && matches!(b[i + 1], b'/' | b'*'))
                {
                    break;
                }
                i += 1;
            }
            (i > start).then_some(i)
        }
    }
}

fn find_object_key(
    raw: &str,
    open: usize,
    close: usize,
    target: &str,
) -> Option<(usize, usize, usize)> {
    let b = raw.as_bytes();
    let mut i = open + 1;
    while i < close {
        i = skip_ws_and_comments(b, i);
        if i >= close {
            break;
        }
        if b[i] == b',' {
            i += 1;
            continue;
        }
        if b[i] != b'"' {
            return None;
        }
        let key_start = i;
        let key_end = scan_string_end(b, key_start)?;
        let decoded: String = serde_json::from_str(raw.get(key_start..key_end)?).ok()?;
        let colon = skip_ws_and_comments(b, key_end);
        if colon >= close || b[colon] != b':' {
            return None;
        }
        let val_start = skip_ws_and_comments(b, colon + 1);
        if val_start >= close {
            return None;
        }
        let val_end = scan_value_end(b, val_start)?;
        if decoded == target {
            return Some((key_start, val_start, val_end));
        }
        i = val_end;
    }
    None
}

fn last_code_byte_in_range(b: &[u8], start: usize, end: usize) -> Option<(usize, u8)> {
    let mut i = start;
    let mut last = None;
    while i < end {
        let next = skip_ws_and_comments(b, i);
        if next >= end {
            break;
        }
        i = next;
        if b[i] == b'"' {
            let str_end = scan_string_end(b, i)?.min(end);
            if str_end > i {
                last = Some((str_end - 1, b[str_end - 1]));
            }
            i = str_end;
        } else {
            last = Some((i, b[i]));
            i += 1;
        }
    }
    last
}

fn indent_json_object(val: &Value, extra_indent: &str) -> Result<String> {
    let pretty = serde_json::to_string_pretty(val)?;
    let mut lines = pretty.lines();
    let mut out = String::new();
    if let Some(first) = lines.next() {
        out.push_str(first);
    }
    for line in lines {
        out.push('\n');
        out.push_str(extra_indent);
        out.push_str(line);
    }
    Ok(out)
}

fn insert_object_member(
    raw: &str,
    obj_open: usize,
    obj_close: usize,
    member_text: &str,
    close_indent: &str,
) -> Option<String> {
    let b = raw.as_bytes();
    let last_code = last_code_byte_in_range(b, obj_open + 1, obj_close);
    let prefix_before_close = raw.get(..obj_close)?;
    let close_line_start = prefix_before_close
        .rfind('\n')
        .map(|pos| pos + 1)
        .unwrap_or(obj_close);

    let mut out = String::with_capacity(raw.len() + member_text.len() + 16);
    match last_code {
        Some((comma_anchor, last_ch)) if last_ch != b',' => {
            out.push_str(raw.get(..comma_anchor + 1)?);
            out.push(',');
            out.push_str(raw.get(comma_anchor + 1..close_line_start)?);
        }
        _ => {
            out.push_str(raw.get(..close_line_start)?);
        }
    }
    while out.ends_with([' ', '\t']) {
        out.pop();
    }
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(member_text);
    out.push('\n');
    let close_part = raw.get(close_line_start..)?;
    if !close_part.starts_with([' ', '\t', '}']) {
        out.push_str(close_indent);
    }
    out.push_str(close_part);
    Some(out)
}

/// Inserts or updates `mcp["0x1-memory"]` while preserving existing JSONC comments and user keys.
pub(super) fn upsert_opencode_mcp_jsonc(raw: &str, entry_json: &Value) -> Result<String> {
    if raw.trim().is_empty() {
        let initial = json!({
            "$schema": "https://opencode.ai/config.json",
            "mcp": {
                "0x1-memory": entry_json
            }
        });
        return Ok(format!("{}\n", serde_json::to_string_pretty(&initial)?));
    }

    let parsed = parse_jsonc(raw)?;
    if !parsed.is_object() {
        bail!("OpenCode config root must be a JSON object");
    }

    let b = raw.as_bytes();
    let root_open = skip_ws_and_comments(b, 0);
    if b.get(root_open) != Some(&b'{') {
        bail!("OpenCode config root must be a JSON object");
    }
    let root_end = scan_balanced(b, root_open, b'{', b'}')
        .context("Unterminated root object in OpenCode config")?;
    let root_close = root_end - 1;

    let entry_block = indent_json_object(entry_json, "    ")?;
    if let Some((_, mcp_val_start, mcp_val_end)) =
        find_object_key(raw, root_open, root_close, "mcp")
    {
        if b.get(mcp_val_start) != Some(&b'{') {
            bail!("Existing `mcp` field in OpenCode config is not an object");
        }
        let mcp_close = mcp_val_end - 1;
        if let Some((_, existing_val_start, existing_val_end)) =
            find_object_key(raw, mcp_val_start, mcp_close, "0x1-memory")
        {
            let mut out = String::with_capacity(raw.len() + entry_block.len());
            out.push_str(raw.get(..existing_val_start).unwrap_or_default());
            out.push_str(&entry_block);
            out.push_str(raw.get(existing_val_end..).unwrap_or_default());
            return Ok(out);
        }
        let member = format!("    \"0x1-memory\": {entry_block}");
        return insert_object_member(raw, mcp_val_start, mcp_close, &member, "  ")
            .context("Failed to insert `mcp[\"0x1-memory\"]` into OpenCode config");
    }

    let mcp_member = format!("  \"mcp\": {{\n    \"0x1-memory\": {entry_block}\n  }}");
    insert_object_member(raw, root_open, root_close, &mcp_member, "")
        .context("Failed to insert `mcp` block into OpenCode config")
}

/// Removes `mcp["0x1-memory"]` cleanly while preserving surrounding JSONC comments and user keys.
pub(super) fn remove_opencode_mcp_jsonc(raw: &str) -> Result<String> {
    if raw.trim().is_empty() {
        return Ok(raw.to_string());
    }
    let parsed = parse_jsonc(raw)?;
    if !parsed.is_object() {
        bail!("OpenCode config root must be a JSON object");
    }
    let b = raw.as_bytes();
    let root_open = skip_ws_and_comments(b, 0);
    if b.get(root_open) != Some(&b'{') {
        return Ok(raw.to_string());
    }
    let root_end = scan_balanced(b, root_open, b'{', b'}')
        .context("Unterminated root object in OpenCode config")?;
    let root_close = root_end - 1;

    let Some((_, mcp_val_start, mcp_val_end)) = find_object_key(raw, root_open, root_close, "mcp")
    else {
        return Ok(raw.to_string());
    };
    if b.get(mcp_val_start) != Some(&b'{') {
        return Ok(raw.to_string());
    }
    let mcp_close = mcp_val_end - 1;
    let Some((key_start, _, val_end)) =
        find_object_key(raw, mcp_val_start, mcp_close, "0x1-memory")
    else {
        return Ok(raw.to_string());
    };

    let mut del_start = key_start;
    while del_start > 0 && matches!(b[del_start - 1], b' ' | b'\t') {
        del_start -= 1;
    }

    let after_val = skip_ws_and_comments(b, val_end);
    let has_trailing_comma = after_val < mcp_close && b[after_val] == b',';
    let mut del_end = if has_trailing_comma {
        after_val + 1
    } else {
        val_end
    };
    let mut look = del_end;
    while look < b.len() && matches!(b[look], b' ' | b'\t') {
        look += 1;
    }
    if look < b.len() && b[look] == b'\r' {
        look += 1;
    }
    if look < b.len() && b[look] == b'\n' {
        del_end = look + 1;
    }

    let prev_comma = (!has_trailing_comma)
        .then(|| last_code_byte_in_range(b, mcp_val_start + 1, del_start))
        .flatten()
        .and_then(|(idx, ch)| (ch == b',').then_some(idx));

    let mut out = String::with_capacity(raw.len());
    if let Some(comma_idx) = prev_comma {
        out.push_str(raw.get(..comma_idx).unwrap_or_default());
        out.push_str(raw.get(comma_idx + 1..del_start).unwrap_or_default());
    } else {
        out.push_str(raw.get(..del_start).unwrap_or_default());
    }
    out.push_str(raw.get(del_end..).unwrap_or_default());
    parse_jsonc(&out)?;
    Ok(out)
}
