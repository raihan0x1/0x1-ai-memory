use super::config_io::parse_jsonc;
use super::opencode::opencode_plugin_script;
use super::*;
use std::collections::HashSet;
use tempfile::tempdir;

#[test]
fn connect_and_disconnect_all_clients_idempotently_in_sandbox() {
    let tmp = tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::create_dir_all(home.join(".codex")).unwrap();
    std::fs::create_dir_all(home.join(".gemini/config")).unwrap();
    std::fs::create_dir_all(home.join(".config/opencode")).unwrap();
    std::fs::write(
        home.join(".codex/config.toml"),
        "# keep my comment\nmodel = \"gpt-5\"\n",
    )
    .unwrap();
    std::fs::write(
        home.join(".config/opencode/opencode.jsonc"),
        "{\n  // preserve opencode comment\n  \"$schema\": \"https://opencode.ai/config.json\",\n  \"theme\": \"tokyonight\"\n}\n",
    )
    .unwrap();

    let db = MemoryDb::open_in_memory().unwrap();
    let mgr = ConnectorManager::new(
        home.clone(),
        tmp.path().join("backups"),
        PathBuf::from("/usr/local/bin/0x1-memory"),
        10101,
    );

    // Connect Claude Code twice (idempotent, no duplicate hooks)
    let c1 = mgr.connect("claude-code", &db).unwrap();
    assert!(c1.connected);
    let c2 = mgr.connect("claude-code", &db).unwrap();
    assert!(c2.connected);
    let settings_raw = std::fs::read_to_string(home.join(".claude/settings.json")).unwrap();
    assert_eq!(settings_raw.matches("hook claude SessionStart").count(), 1);

    // Connect Codex (preserves TOML comments and uses Codex `timeoutSec` schema!)
    let codex = mgr.connect("codex", &db).unwrap();
    assert!(codex.connected);
    assert!(codex.needs_manual_step);
    let toml_raw = std::fs::read_to_string(home.join(".codex/config.toml")).unwrap();
    assert!(toml_raw.contains("# keep my comment"));
    assert!(toml_raw.contains("[mcp_servers.0x1_memory]"));
    let codex_hooks_raw = std::fs::read_to_string(home.join(".codex/hooks.json")).unwrap();
    assert!(codex_hooks_raw.contains("\"timeoutSec\": 10"));
    for tool in [
        "Bash",
        "local_shell",
        "shell_command",
        "exec_command",
        "apply_patch",
        "Edit",
        "Write",
    ] {
        assert!(
            codex_hooks_raw.contains(tool),
            "missing {tool} in Codex PostToolUse matcher"
        );
    }

    // Connect Antigravity (atomic plugin)
    let agy = mgr.connect("antigravity", &db).unwrap();
    assert!(agy.connected);
    assert!(
        home.join(".gemini/config/plugins/0x1-memory/hooks.json")
            .exists()
    );

    // Connect OpenCode twice (preserves JSONC comment + writes stateless plugin)
    let oc1 = mgr.connect("opencode", &db).unwrap();
    assert!(oc1.connected);
    let oc2 = mgr.connect("opencode", &db).unwrap();
    assert!(oc2.connected);
    let oc_cfg = std::fs::read_to_string(home.join(".config/opencode/opencode.jsonc")).unwrap();
    assert!(oc_cfg.contains("// preserve opencode comment"));
    assert!(oc_cfg.contains("\"theme\": \"tokyonight\""));
    assert!(oc_cfg.contains("http://127.0.0.1:10101/mcp"));
    let oc_plugin =
        std::fs::read_to_string(home.join(".config/opencode/plugins/0x1-memory.js")).unwrap();
    assert!(oc_plugin.contains("http://127.0.0.1:10101/v1/hooks/opencode"));

    // Disconnect all cleanly
    assert!(!mgr.disconnect("claude-code", &db).unwrap().connected);
    assert!(!mgr.disconnect("codex", &db).unwrap().connected);
    assert!(!mgr.disconnect("antigravity", &db).unwrap().connected);
    assert!(!mgr.disconnect("opencode", &db).unwrap().connected);
    assert!(!home.join(".config/opencode/plugins/0x1-memory.js").exists());
    let oc_after = std::fs::read_to_string(home.join(".config/opencode/opencode.jsonc")).unwrap();
    assert!(oc_after.contains("// preserve opencode comment"));
    assert!(!oc_after.contains("0x1-memory"));

    // Regression test: never silently clobber corrupt JSON or TOML configs
    std::fs::write(home.join(".claude.json"), "{ // invalid jsonc").unwrap();
    assert!(mgr.connect("claude-code", &db).is_err());
    assert_eq!(
        std::fs::read_to_string(home.join(".claude.json")).unwrap(),
        "{ // invalid jsonc"
    );
    std::fs::write(home.join(".codex/config.toml"), "[broken =").unwrap();
    assert!(mgr.connect("codex", &db).is_err());
    assert_eq!(
        std::fs::read_to_string(home.join(".codex/config.toml")).unwrap(),
        "[broken ="
    );
}

#[test]
fn detects_port_mismatch_and_clears_it_after_reconnect() {
    let tmp = tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::create_dir_all(home.join(".codex")).unwrap();
    std::fs::create_dir_all(home.join(".gemini/config")).unwrap();
    std::fs::create_dir_all(home.join(".config/opencode")).unwrap();

    let db = MemoryDb::open_in_memory().unwrap();
    let old_mgr = ConnectorManager::new(
        home.clone(),
        tmp.path().join("backups"),
        PathBuf::from("/usr/local/bin/0x1-memory"),
        41777,
    );
    for cid in ["claude-code", "codex", "antigravity", "opencode"] {
        assert!(old_mgr.connect(cid, &db).unwrap().connected);
    }

    let new_mgr = ConnectorManager::new(
        home,
        tmp.path().join("backups"),
        PathBuf::from("/usr/local/bin/0x1-memory"),
        10101,
    );
    let inspected = new_mgr.inspect_all(&db).unwrap();
    for cid in ["claude-code", "codex", "antigravity", "opencode"] {
        let conn = inspected.iter().find(|c| c.client_id == cid).unwrap();
        assert!(
            !conn.connected,
            "{cid} should not appear connected on wrong port"
        );
        assert!(conn.port_mismatch, "{cid} should flag port_mismatch");
        assert_eq!(conn.configured_port, Some(41777));
        assert!(conn.status_note.contains("41777"));
        assert!(conn.status_note.contains("10101"));
    }

    for cid in ["claude-code", "codex", "antigravity", "opencode"] {
        let fixed = new_mgr.connect(cid, &db).unwrap();
        assert!(fixed.connected);
        assert!(!fixed.port_mismatch);
        assert_eq!(fixed.configured_port, Some(10101));
    }
}

#[test]
fn opencode_connect_preserves_existing_mcp_servers_comments_and_trailing_commas() {
    let tmp = tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(home.join(".config/opencode")).unwrap();
    std::fs::write(
        home.join(".config/opencode/opencode.jsonc"),
        "{\n  // root comment\n  \"mcp\": {\n    \"context7\": { \"type\": \"remote\", \"url\": \"https://mcp.context7.com/mcp\", } // keep comment\n  },\n}\n",
    )
    .unwrap();

    let db = MemoryDb::open_in_memory().unwrap();
    let mgr = ConnectorManager::new(
        home.clone(),
        tmp.path().join("backups"),
        PathBuf::from("/usr/local/bin/0x1-memory"),
        10101,
    );
    assert!(mgr.connect("opencode", &db).unwrap().connected);
    let after = std::fs::read_to_string(home.join(".config/opencode/opencode.jsonc")).unwrap();
    assert!(after.contains("// root comment"));
    assert!(after.contains("// keep comment"));
    let parsed = parse_jsonc(&after).unwrap();
    assert!(parsed["mcp"]["context7"]["url"].as_str().is_some());
    assert_eq!(
        parsed["mcp"]["0x1-memory"]["url"],
        "http://127.0.0.1:10101/mcp"
    );

    // Disconnect removes 0x1-memory while keeping context7 & comments
    assert!(!mgr.disconnect("opencode", &db).unwrap().connected);
    let disconnected =
        std::fs::read_to_string(home.join(".config/opencode/opencode.jsonc")).unwrap();
    assert!(disconnected.contains("// keep comment"));
    let parsed_after = parse_jsonc(&disconnected).unwrap();
    assert!(parsed_after["mcp"]["context7"].is_object());
    assert!(parsed_after["mcp"].get("0x1-memory").is_none());

    // Generated OpenCode plugin passes `node --check` when Node.js is available
    if let Ok(status) = std::process::Command::new("node")
        .arg("--input-type=module")
        .arg("--check")
        .arg("-")
        .stdin(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            use std::io::Write;
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(opencode_plugin_script(10101).as_bytes())?;
            }
            child.wait()
        })
    {
        assert!(
            status.success(),
            "generated OpenCode plugin JS failed syntax check"
        );
    }
}

#[test]
fn flags_half_configured_port_mismatch_and_keeps_fresh_onboarding() {
    let tmp = tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();

    let db = MemoryDb::open_in_memory().unwrap();
    let mgr = ConnectorManager::new(
        home.clone(),
        tmp.path().join("backups"),
        PathBuf::from("/usr/local/bin/0x1-memory"),
        10101,
    );

    // A fresh machine with no wired client must NOT skip Onboarding, even after inspect_all.
    assert!(!mgr.has_explicit_client_config());
    mgr.inspect_all(&db).unwrap();
    assert!(
        !db.seed_onboarding_if_existing(mgr.has_explicit_client_config())
            .unwrap()
    );
    assert!(!db.get_settings().unwrap().onboarding_completed);

    // Half-configured Claude Code (only MCP entry on old port, no hooks) still flags Port Mismatch
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::write(
        home.join(".claude.json"),
        r#"{"mcpServers":{"0x1-memory":{"type":"http","url":"http://127.0.0.1:41777/mcp"}}}"#,
    )
    .unwrap();
    let claude = mgr
        .inspect_all(&db)
        .unwrap()
        .into_iter()
        .find(|c| c.client_id == "claude-code")
        .unwrap();
    assert!(!claude.connected);
    assert!(claude.port_mismatch);
    assert_eq!(claude.configured_port, Some(41777));
    assert!(mgr.has_explicit_client_config());
}

#[test]
fn adapter_registry_has_unique_ids_and_previews_all_clients() {
    let tmp = tempdir().unwrap();
    let db = MemoryDb::open_in_memory().unwrap();
    let mgr = ConnectorManager::new(
        tmp.path().join("home"),
        tmp.path().join("backups"),
        PathBuf::from("/usr/local/bin/0x1-memory"),
        10101,
    );

    let mut ids = HashSet::new();
    let empty_hb = ClientHeartbeatMap::new();
    for adapter in ADAPTERS {
        let id = adapter.id();
        assert!(ids.insert(id), "duplicate adapter id: {id}");
        let preview = mgr.preview_connect(id).unwrap();
        assert_eq!(preview.client_id, id);
        let inspected = adapter.inspect(&mgr, &empty_hb);
        assert_eq!(inspected.client_id, id);
    }

    assert_eq!(ADAPTERS.len(), 4);
    assert!(mgr.preview_connect("unknown-client").is_err());
    assert!(mgr.connect("unknown-client", &db).is_err());
    assert!(mgr.disconnect("unknown-client", &db).is_err());
}
