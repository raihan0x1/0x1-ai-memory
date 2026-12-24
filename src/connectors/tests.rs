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
    // Keep system prompt prefix cache-stable: recall attaches as a synthetic message part, never output.system.
    assert!(oc_plugin.contains("output.parts.push("));
    assert!(oc_plugin.contains("synthetic: true"));
    assert!(!oc_plugin.contains("output.system.push(st.recall)"));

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

#[test]
fn all_connectors_enforce_cache_safe_recall_and_opencode_forwards_usage() {
    let tmp = tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::create_dir_all(home.join(".codex")).unwrap();
    std::fs::create_dir_all(home.join(".gemini/config")).unwrap();
    std::fs::create_dir_all(home.join(".config/opencode")).unwrap();

    let db = MemoryDb::open_in_memory().unwrap();
    let mgr = ConnectorManager::new(
        home.clone(),
        tmp.path().join("backups"),
        PathBuf::from("/usr/local/bin/0x1-memory"),
        10101,
    );
    for cid in ["claude-code", "codex", "antigravity", "opencode"] {
        assert!(mgr.connect(cid, &db).unwrap().connected);
    }

    // Claude Code, Codex, Antigravity wire lifecycle hooks (Turn End + tail-only prompt hooks)
    let claude_settings = std::fs::read_to_string(home.join(".claude/settings.json")).unwrap();
    for ev in ["SessionStart", "UserPromptSubmit", "Stop", "SessionEnd"] {
        assert!(claude_settings.contains(&format!("\"{ev}\"")));
    }
    let codex_hooks = std::fs::read_to_string(home.join(".codex/hooks.json")).unwrap();
    for ev in ["SessionStart", "UserPromptSubmit", "Stop", "SessionEnd"] {
        assert!(codex_hooks.contains(&format!("\"{ev}\"")));
    }
    let agy_hooks =
        std::fs::read_to_string(home.join(".gemini/config/plugins/0x1-memory/hooks.json")).unwrap();
    for ev in ["SessionStart", "PreInvocation", "Stop"] {
        assert!(agy_hooks.contains(&format!("\"{ev}\"")));
    }

    // Verify per-prompt Recall injection contract is strictly tail-only (never mutates system
    // prompt prefixes) for Claude Code, Codex, Antigravity, and OpenCode.
    let claude_recall = crate::hooks::format_context_injection(
        "claude-code",
        "UserPromptSubmit",
        "RECALL_PAYLOAD",
        1,
    );
    assert_eq!(
        claude_recall["hookSpecificOutput"]["hookEventName"].as_str(),
        Some("UserPromptSubmit")
    );
    assert_eq!(
        claude_recall["hookSpecificOutput"]["additionalContext"].as_str(),
        Some("RECALL_PAYLOAD")
    );
    assert!(claude_recall.get("systemPrompt").is_none());

    let codex_recall =
        crate::hooks::format_context_injection("codex", "UserPromptSubmit", "RECALL_PAYLOAD", 1);
    assert_eq!(
        codex_recall["hookSpecificOutput"]["hookEventName"].as_str(),
        Some("UserPromptSubmit")
    );
    assert_eq!(
        codex_recall["hookSpecificOutput"]["additionalContext"].as_str(),
        Some("RECALL_PAYLOAD")
    );
    assert!(codex_recall.get("systemMessage").is_none());

    let agy_recall =
        crate::hooks::format_context_injection("antigravity", "PreInvocation", "RECALL_PAYLOAD", 1);
    assert_eq!(
        agy_recall["injectSteps"][0]["systemMessage"]["systemMessage"].as_str(),
        Some("RECALL_PAYLOAD")
    );

    // OpenCode plugin upholds Cache-Safe Recall AND forwards in-band assistant usage on Turn End
    let oc_plugin =
        std::fs::read_to_string(home.join(".config/opencode/plugins/0x1-memory.js")).unwrap();
    assert!(oc_plugin.contains("output.parts.push("));
    assert!(oc_plugin.contains("synthetic: true"));
    assert!(!oc_plugin.contains("output.system.push(st.recall)"));
    assert!(oc_plugin.contains("ox1_usage_turns"));
    assert!(oc_plugin.contains("info.tokens"));
    assert!(oc_plugin.contains("info.cost"));

    // Behavioral verification via Node.js: simulated message.updated + session.idle forwards
    // deduplicated ox1_usage_turns and keeps experimental.chat.system.transform recall-free.
    let plugin_path = home.join(".config/opencode/plugins/0x1-memory.js");
    let harness = format!(
        r#"
        import {{ pathToFileURL }} from "node:url";
        const posted = [];
        globalThis.fetch = async (_url, opts) => {{
          const body = JSON.parse(opts.body);
          posted.push(body);
          if (body.hook_event_name === "SessionStart") {{
            return {{ ok: true, json: async () => ({{ additionalContext: "BRIEFING_V1" }}) }};
          }}
          if (body.hook_event_name === "UserPromptSubmit") {{
            return {{ ok: true, json: async () => ({{ additionalContext: "RECALL_TURN_1" }}) }};
          }}
          return {{ ok: true, json: async () => ({{}}) }};
        }};
        const mod = await import(pathToFileURL({path:?}).href);
        const hooks = await mod.default.server({{ directory: "/tmp/demo" }});

        // 1. System transform gets immutable briefing only
        const sysOut = {{ system: [] }};
        await hooks["experimental.chat.system.transform"]({{ sessionID: "s1" }}, sysOut);
        if (sysOut.system.length !== 1 || sysOut.system[0] !== "BRIEFING_V1") {{
          throw new Error("unexpected system transform: " + JSON.stringify(sysOut));
        }}

        // 2. chat.message attaches recall as synthetic tail part
        const msgOut = {{ parts: [{{ type: "text", text: "debug postgres timeout", messageID: "u1" }}] }};
        await hooks["chat.message"]({{ sessionID: "s1", messageID: "u1" }}, msgOut);
        if (msgOut.parts.length !== 2 || msgOut.parts[1].synthetic !== true || msgOut.parts[1].text !== "RECALL_TURN_1") {{
          throw new Error("unexpected chat.message parts: " + JSON.stringify(msgOut.parts));
        }}

        // 3. Repeated message.updated for same assistant msg_a1 deduplicates to final tokens
        await hooks.event({{ event: {{ type: "message.updated", properties: {{ info: {{ id: "msg_a1", sessionID: "s1", role: "assistant", modelID: "claude-sonnet-4-6", cost: 0.004, tokens: {{ input: 200, output: 40, reasoning: 0, cache: {{ read: 10000, write: 500 }} }} }} }} }} }});
        await hooks.event({{ event: {{ type: "message.updated", properties: {{ info: {{ id: "msg_a1", sessionID: "s1", role: "assistant", modelID: "claude-sonnet-4-6", cost: 0.012, tokens: {{ input: 200, output: 180, reasoning: 20, cache: {{ read: 10000, write: 500 }} }} }} }} }} }});
        await hooks.event({{ event: {{ type: "session.idle", properties: {{ sessionID: "s1" }} }} }});

        const stopPost = posted.find((p) => p.hook_event_name === "Stop");
        if (!stopPost || !Array.isArray(stopPost.ox1_usage_turns) || stopPost.ox1_usage_turns.length !== 1) {{
          throw new Error("missing ox1_usage_turns on Stop: " + JSON.stringify(stopPost));
        }}
        const u = stopPost.ox1_usage_turns[0];
        if (u.input_tokens !== 200 || u.output_tokens !== 180 || u.reasoning_tokens !== 20 || u.cache_read_tokens !== 10000 || u.cache_creation_tokens !== 500 || Math.abs(u.cost_usd - 0.012) > 1e-6 || u.model !== "claude-sonnet-4-6") {{
          throw new Error("unexpected usage delta: " + JSON.stringify(u));
        }}

        // 4. Subsequent SessionEnd without new assistant messages does NOT re-send msg_a1
        await hooks.event({{ event: {{ type: "session.deleted", properties: {{ info: {{ id: "s1" }} }} }} }});
        const endPost = posted.find((p) => p.hook_event_name === "SessionEnd");
        if (endPost?.ox1_usage_turns && endPost.ox1_usage_turns.length > 0) {{
          throw new Error("duplicate usage re-sent on SessionEnd: " + JSON.stringify(endPost));
        }}

        // 5. OpenCode 2.x setup(ctx) dual-shape verification: per-session cwd, cache-safe recall,
        //    tool execute.after result.output, and step.ended usage capture.
        if (typeof mod.default.setup !== "function") {{
          throw new Error("missing OpenCode 2.x setup(ctx) export");
        }}
        posted.length = 0;
        const v2SessionHooks = new Map();
        const v2ToolHooks = new Map();
        const v2Events = [
          {{ type: "session.created", data: {{ sessionID: "s2", location: {{ directory: "/tmp/repo-v2" }} }} }},
          {{ type: "session.step.started", data: {{ sessionID: "s2", assistantMessageID: "a2", model: {{ providerID: "anthropic", id: "claude-sonnet-4-6" }} }} }},
          {{ type: "session.step.ended", data: {{ sessionID: "s2", assistantMessageID: "a2", cost: 0.009, tokens: {{ input: 150, output: 90, reasoning: 10, cache: {{ read: 5000, write: 250 }} }} }} }},
          {{ type: "session.text.ended", data: {{ sessionID: "s2", text: "Fixed connection pool." }} }},
          {{ type: "session.execution.succeeded", data: {{ sessionID: "s2" }} }},
          {{ type: "session.deleted", data: {{ sessionID: "s2" }} }},
        ];
        const v2Disposed = [];
        let markEventsDone;
        const eventsDone = new Promise((resolve) => {{ markEventsDone = resolve; }});
        const disposeV2 = await mod.default.setup({{
          session: {{
            hook: async (name, fn) => {{
              v2SessionHooks.set(name, fn);
              return {{ dispose: () => v2Disposed.push("session:" + name) }};
            }},
            get: async () => ({{ location: {{ directory: "/tmp/repo-v2" }} }}),
          }},
          tool: {{
            hook: async (name, fn) => {{
              v2ToolHooks.set(name, fn);
              return {{ dispose: () => v2Disposed.push("tool:" + name) }};
            }},
          }},
          event: {{
            subscribe: () => ({{
              async *[Symbol.asyncIterator]() {{
                for (const ev of v2Events) yield ev;
                markEventsDone();
              }},
            }}),
          }},
        }});

        await v2SessionHooks.get("prompt")({{ sessionID: "s2", prompt: {{ text: "check pool timeout" }} }});
        const v2CtxEvent = {{
          sessionID: "s2",
          system: [{{ type: "text", text: "BASE_SYSTEM" }}],
          messages: [{{ role: "user", content: [{{ type: "text", text: "check pool timeout" }}] }}],
        }};
        await v2SessionHooks.get("context")(v2CtxEvent);
        if (v2CtxEvent.system.length !== 2 || v2CtxEvent.system[1].text !== "BRIEFING_V1") {{
          throw new Error("unexpected v2 system briefing: " + JSON.stringify(v2CtxEvent.system));
        }}
        const userParts = v2CtxEvent.messages[0].content;
        if (userParts.length !== 2 || userParts[1].text !== "RECALL_TURN_1") {{
          throw new Error("expected v2 recall on user message, not system: " + JSON.stringify(v2CtxEvent));
        }}

        await v2ToolHooks.get("execute.after")({{
          sessionID: "s2",
          tool: "bash",
          input: {{ command: "git status" }},
          status: "completed",
          result: {{ output: "clean tree" }},
        }});
        await eventsDone;
        await new Promise((r) => setTimeout(r, 10));
        await disposeV2();

        const v2ToolPost = posted.find((p) => p.hook_event_name === "PostToolUse" && p.sessionID === "s2");
        if (!v2ToolPost || v2ToolPost.tool_output !== "clean tree" || v2ToolPost.cwd !== "/tmp/repo-v2") {{
          throw new Error("unexpected v2 PostToolUse: " + JSON.stringify(v2ToolPost));
        }}
        const v2Stop = posted.find((p) => p.hook_event_name === "Stop" && p.sessionID === "s2");
        if (!v2Stop || v2Stop.cwd !== "/tmp/repo-v2" || v2Stop.last_assistant_message !== "Fixed connection pool." || v2Stop.ox1_usage_turns?.[0]?.output_tokens !== 90 || v2Stop.ox1_usage_turns?.[0]?.model !== "claude-sonnet-4-6") {{
          throw new Error("unexpected v2 Stop: " + JSON.stringify(v2Stop));
        }}
        const v2End = posted.find((p) => p.hook_event_name === "SessionEnd" && p.sessionID === "s2");
        if (!v2End || (v2End.ox1_usage_turns && v2End.ox1_usage_turns.length > 0)) {{
          throw new Error("unexpected v2 SessionEnd: " + JSON.stringify(v2End));
        }}
        if (v2Disposed.length !== 4) {{
          throw new Error("expected 4 v2 hook disposals, got: " + JSON.stringify(v2Disposed));
        }}
        "#,
        path = plugin_path.to_string_lossy()
    );
    if let Ok(output) = std::process::Command::new("node")
        .arg("--input-type=module")
        .arg("-e")
        .arg(&harness)
        .output()
    {
        assert!(
            output.status.success(),
            "OpenCode plugin behavioral check failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn connect_and_disconnect_keep_hooks_owned_by_other_tools() {
    for (cid, client, rel) in [
        ("claude-code", "claude", ".claude/settings.json"),
        ("codex", "codex", ".codex/hooks.json"),
    ] {
        let tmp = tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::create_dir_all(home.join(".codex")).unwrap();
        let path = home.join(rel);

        let own = format!("\"/old/path/0x1-memory\" hook {client} Stop --port 41777");
        let user_hooks = json!({
            // Same `hook <client>` subcommand, different tool (this is RTK's real command).
            "PreToolUse": [{ "matcher": "Bash", "hooks": [
                { "type": "command", "command": format!("rtk hook {client}") }
            ]}],
            // Mentions our name in a path or argument, and carries an unrelated --port.
            "PostToolUse": [{ "matcher": "Edit", "hooks": [
                { "type": "command", "command": "/src/0x1-memory/scripts/lint.sh" },
                { "type": "command", "command": format!("relay hook {client} --port 9999") }
            ]}],
            "Stop": [{ "hooks": [{ "type": "command", "command": "say done" }] }]
        });
        let mut initial = user_hooks.clone();
        // Our stale entry shares a matcher group with the user's hook.
        initial["Stop"][0]["hooks"]
            .as_array_mut()
            .unwrap()
            .insert(0, json!({ "type": "command", "command": own }));
        std::fs::write(&path, json!({ "hooks": initial }).to_string()).unwrap();

        let db = MemoryDb::open_in_memory().unwrap();
        let mgr = ConnectorManager::new(
            home.clone(),
            tmp.path().join("backups"),
            PathBuf::from("/usr/local/bin/0x1-memory"),
            10101,
        );
        let read_hooks = || -> serde_json::Value {
            serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(&path).unwrap())
                .unwrap()["hooks"]
                .take()
        };

        let connected = mgr.connect(cid, &db).unwrap();
        assert!(connected.connected, "{cid}: {}", connected.status_note);
        assert_eq!(connected.configured_port, Some(10101));
        let after_connect = read_hooks();
        for (event, groups) in user_hooks.as_object().unwrap() {
            assert_eq!(
                after_connect[event][0], groups[0],
                "{cid} connect changed the user's {event} group"
            );
        }
        assert!(!after_connect.to_string().contains("41777"));

        let disconnected = mgr.disconnect(cid, &db).unwrap();
        assert!(!disconnected.connected);
        assert_eq!(disconnected.configured_port, None);
        let mut after_disconnect = read_hooks();
        after_disconnect
            .as_object_mut()
            .unwrap()
            .retain(|_, groups| groups != &json!([]));
        assert_eq!(after_disconnect, user_hooks, "{cid} disconnect");
    }
}
