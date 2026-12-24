use super::config_io::parse_leading_port;
use serde_json::Value;

/// Returns the arguments after `hook <client>` only when `command` runs our binary. Other tools use
/// the same subcommand (`rtk hook claude`), so matching on text alone would claim their hooks.
fn own_hook_args<'a>(command: &'a str, client: &str, bin: &str) -> Option<&'a str> {
    let (exe, args) = command.split_once(&format!(" hook {client}"))?;
    if !args.is_empty() && !args.starts_with(char::is_whitespace) {
        return None;
    }
    let exe = match exe.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        Some(quoted) if !quoted.contains('"') => quoted,
        None if !exe.contains([' ', '"']) => exe,
        _ => return None,
    };
    let name = exe.rsplit(['/', '\\']).next().unwrap_or(exe);
    (exe == bin || matches!(name, "0x1-memory" | "0x1-memory.exe")).then_some(args)
}

fn own_entry_args<'a>(entry: &'a Value, client: &str, bin: &str) -> Option<&'a str> {
    own_hook_args(entry.get("command")?.as_str()?, client, bin)
}

/// Removes our commands from an event's matcher groups, dropping a group only if that empties it.
pub(super) fn strip_own_hooks(groups: &mut Vec<Value>, client: &str, bin: &str) {
    groups.retain_mut(|group| {
        let Some(entries) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
            return true;
        };
        let before = entries.len();
        entries.retain(|entry| own_entry_args(entry, client, bin).is_none());
        entries.len() == before || !entries.is_empty()
    });
}

/// Whether any of our hooks are installed in `config`, and the port they post to.
pub(super) fn own_hook_status(config: &Value, client: &str, bin: &str) -> (bool, Option<u16>) {
    let own_args: Vec<&str> = config
        .get("hooks")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|events| events.values())
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(|group| group.get("hooks")?.as_array())
        .flatten()
        .filter_map(|entry| own_entry_args(entry, client, bin))
        .collect();
    let port = own_args
        .iter()
        .find_map(|args| parse_leading_port(args.split_once("--port ")?.1.trim_start()));
    (!own_args.is_empty(), port)
}

#[cfg(test)]
mod tests {
    use super::own_hook_args;

    #[test]
    fn recognizes_only_commands_that_run_our_binary() {
        let bin = "/opt/mem dev/custom-build";
        for own in [
            "\"/Users/me/.0x1-memory/bin/0x1-memory\" hook claude Stop --port 10101",
            "\"C:\\Program Files\\0x1-memory.exe\" hook claude Stop",
            "0x1-memory hook claude",
            "\"/opt/mem dev/custom-build\" hook claude Stop",
        ] {
            assert!(own_hook_args(own, "claude", bin).is_some(), "{own}");
        }
        for other in [
            "rtk hook claude",
            "\"/src/0x1-memory/bin/rtk\" hook claude",
            "\"/bin/0x1-memory\" hook claude-relay",
            "\"/bin/0x1-memory\" hook codex",
            "notify && /bin/0x1-memory hook claude Stop",
            "\"notify\" && \"/bin/0x1-memory\" hook claude Stop",
        ] {
            assert!(own_hook_args(other, "claude", bin).is_none(), "{other}");
        }
    }
}
