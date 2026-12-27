use super::remote::validate_sync_remote_with_api_base;
use super::vault::collect_vault_record_files;
use super::*;
use crate::models::{NewMemoryInput, UpdateMemoryInput};
use crate::project::ProjectIdentity;
use std::sync::Mutex;
use tempfile::tempdir;

fn proj(id: &str, name: &str, remote: Option<&str>, root: &str) -> ProjectIdentity {
    ProjectIdentity {
        id: id.into(),
        name: name.into(),
        remote_url: remote.map(Into::into),
        root_path: root.into(),
        branch: Some("main".into()),
    }
}

async fn run_git_test(args: &[&str]) {
    let out = tokio::process::Command::new("git")
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .await
        .unwrap();
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

#[derive(Default)]
struct MockRemotePort {
    calls: Mutex<Vec<Vec<String>>>,
}

impl GitRemotePort for MockRemotePort {
    fn validate_remote<'a>(
        &'a self,
        _remote_url: &'a str,
    ) -> BoxFuture<'a, Result<RemoteVisibility>> {
        Box::pin(async { Ok(RemoteVisibility::VerifiedPrivate) })
    }

    fn run_git<'a>(
        &'a self,
        _cwd: &'a Path,
        args: &'a [&'a str],
    ) -> BoxFuture<'a, Result<(bool, String, String)>> {
        let owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
        self.calls.lock().unwrap().push(owned.clone());
        let resp = match owned.first().map(String::as_str) {
            Some("config") if owned.get(1).map(String::as_str) == Some("--get") => {
                (true, "0x1-memory\n".into(), String::new())
            }
            Some("remote") if owned.get(1).map(String::as_str) == Some("get-url") => {
                (false, String::new(), String::new())
            }
            Some("ls-remote") => (true, String::new(), String::new()),
            Some("status") => (true, "M memories/global/mem_1.json\n".into(), String::new()),
            Some("rev-parse") => (true, "abc123\n".into(), String::new()),
            _ => (true, String::new(), String::new()),
        };
        Box::pin(async move { Ok(resp) })
    }
}

#[tokio::test]
async fn rejects_gist_and_public_github_repo_and_allows_private_via_mock_api() {
    use axum::{Router, extract::Path as AxumPath, http::StatusCode, routing::get};

    assert!(parse_github_owner_repo("https://gist.github.com/user/abc").is_err());
    assert_eq!(
        parse_github_owner_repo("git@github.com:Alice/Vault.git").unwrap(),
        Some(("Alice".into(), "Vault".into()))
    );
    assert_eq!(
        parse_github_owner_repo("https://github.com/Alice/Vault.git").unwrap(),
        Some(("Alice".into(), "Vault".into()))
    );
    assert_eq!(parse_github_owner_repo("/tmp/bare.git").unwrap(), None);

    let router = Router::new().route(
        "/repos/{owner}/{repo}",
        get(
            |AxumPath((owner, repo)): AxumPath<(String, String)>| async move {
                match (owner.as_str(), repo.as_str()) {
                    ("alice", "public-vault") => (
                        StatusCode::OK,
                        axum::Json(serde_json::json!({ "private": false })),
                    ),
                    ("alice", "private-vault") => (
                        StatusCode::OK,
                        axum::Json(serde_json::json!({ "private": true })),
                    ),
                    _ => (StatusCode::NOT_FOUND, axum::Json(serde_json::json!({}))),
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let base = format!("http://{addr}");

    assert!(
        validate_sync_remote_with_api_base("https://github.com/alice/public-vault.git", &base)
            .await
            .is_err()
    );
    assert_eq!(
        validate_sync_remote_with_api_base("git@github.com:alice/private-vault.git", &base)
            .await
            .unwrap(),
        RemoteVisibility::VerifiedPrivate
    );
    if std::env::var("GITHUB_TOKEN").is_err() && std::env::var("GH_TOKEN").is_err() {
        assert_eq!(
            validate_sync_remote_with_api_base("https://github.com/alice/unauth-private", &base)
                .await
                .unwrap(),
            RemoteVisibility::PrivateAssumedUnauthenticated
        );
    }
    server.abort();
}

#[test]
fn rejects_age_key_inside_vault_directory() {
    let tmp = tempdir().unwrap();
    let vault = tmp.path().join("vault");
    std::fs::create_dir_all(&vault).unwrap();

    assert!(ensure_key_outside_vault(&vault.join("sync.age.key"), &vault).is_err());
    assert!(ensure_key_outside_vault(&vault.join("sub/../k.key"), &vault).is_err());
    assert!(generate_age_key(&vault.join("inside.key"), &vault, false).is_err());
    assert!(ensure_key_outside_vault(&tmp.path().join("sync.age.key"), &vault).is_ok());
}

#[tokio::test]
async fn vault_sync_with_mock_remote_executes_push_flow_without_git_cli() {
    let tmp = tempdir().unwrap();
    let paths = AppPaths::from_dir(tmp.path().join("data"));
    let db = tokio::task::spawn_blocking({
        let p = paths.clone();
        move || -> MemoryDb {
            let db = MemoryDb::open(&p.db_path).unwrap();
            db.create_memory(
                NewMemoryInput {
                    scope: Some("global".into()),
                    project_id: None,
                    session_id: None,
                    source_client: Some("codex".into()),
                    memory_type: "decision".into(),
                    title: "Mock remote port memory".into(),
                    summary: "Verify VaultSync works without spawning git CLI".into(),
                    content: "Details".into(),
                    files: None,
                    tags: None,
                    status: None,
                    supersedes_id: None,
                },
                None,
            )
            .unwrap();
            db
        }
    })
    .await
    .unwrap();

    let mock = Arc::new(MockRemotePort::default());
    let sync = VaultSync::with_remote(mock.clone());
    let init_res = sync
        .init(
            &db,
            &paths,
            SyncInitOptions {
                remote_url: Some("https://github.com/alice/private-vault.git".into()),
                vault_dir: None,
                branch: "main".into(),
                encryption_enabled: false,
                key_file: None,
                include_recall_stats: false,
            },
        )
        .await
        .unwrap();
    assert_eq!(init_res.remote_visibility, "verified_private");

    let report = sync
        .run(&db, &paths, SyncRunOptions::default())
        .await
        .unwrap();
    assert!(report.pushed);
    assert_eq!(report.files_written, 1);
    assert!(report.git_committed);
    assert!(report.git_pushed);

    let recorded = mock.calls.lock().unwrap();
    assert!(recorded.iter().any(|args| args == &["add", "-A"]));
    assert!(
        recorded
            .iter()
            .any(|args| args == &["push", "-u", "origin", "main"])
    );
}

#[tokio::test]
async fn two_laptop_git_bare_repo_sync_tombstones_lww_and_local_only_gate() {
    let tmp = tempdir().unwrap();
    let bare = tmp.path().join("remote.git");
    let bare_str = bare.to_string_lossy().to_string();
    run_git_test(&["init", "--bare", "-b", "main", &bare_str]).await;

    let dir_a = tmp.path().join("laptop-a");
    let dir_b = tmp.path().join("laptop-b");
    let paths_a = AppPaths::from_dir(dir_a.clone());
    let paths_b = AppPaths::from_dir(dir_b.clone());
    let (db_a, db_b) = tokio::task::spawn_blocking(move || {
        let a = MemoryDb::open(&paths_a.db_path).unwrap();
        let b = MemoryDb::open(&paths_b.db_path).unwrap();
        (a, b)
    })
    .await
    .unwrap();
    let paths_a = AppPaths::from_dir(dir_a);
    let paths_b = AppPaths::from_dir(dir_b);

    let (m1, m2) = tokio::task::spawn_blocking({
        let db_a = db_a.clone();
        move || {
            db_a.upsert_project(&proj(
                "proj_shared",
                "shared",
                Some("github.com/u/shared"),
                "/Users/a/shared",
            ))
            .unwrap();
            db_a.upsert_project(&proj(
                "proj_local_a",
                "local-a",
                Some("github.com/u/local-a"),
                "/Users/a/local-a",
            ))
            .unwrap();
            db_a.set_project_privacy("proj_local_a", "local_only")
                .unwrap();

            let m1 = db_a
                .create_memory(
                    NewMemoryInput {
                        scope: Some("project".into()),
                        project_id: Some("proj_shared".into()),
                        session_id: None,
                        source_client: Some("claude-code".into()),
                        memory_type: "decision".into(),
                        title: "M1 delete target".into(),
                        summary: "Will be tombstoned".into(),
                        content: "Body 1".into(),
                        files: None,
                        tags: None,
                        status: None,
                        supersedes_id: None,
                    },
                    None,
                )
                .unwrap();
            let m2 = db_a
                .create_memory(
                    NewMemoryInput {
                        scope: Some("project".into()),
                        project_id: Some("proj_shared".into()),
                        session_id: None,
                        source_client: Some("codex".into()),
                        memory_type: "architecture".into(),
                        title: "M2 conflict test".into(),
                        summary: "Summary v1".into(),
                        content: "Initial body".into(),
                        files: None,
                        tags: None,
                        status: None,
                        supersedes_id: None,
                    },
                    None,
                )
                .unwrap();
            db_a.create_memory(
                NewMemoryInput {
                    scope: Some("project".into()),
                    project_id: Some("proj_local_a".into()),
                    session_id: None,
                    source_client: Some("codex".into()),
                    memory_type: "pattern".into(),
                    title: "Private local_only memory".into(),
                    summary: "Never leaves laptop A".into(),
                    content: "Secret local only body".into(),
                    files: None,
                    tags: None,
                    status: None,
                    supersedes_id: None,
                },
                None,
            )
            .unwrap();
            (m1, m2)
        }
    })
    .await
    .unwrap();

    init_sync(
        &db_a,
        &paths_a,
        SyncInitOptions {
            remote_url: Some(bare_str.clone()),
            vault_dir: None,
            branch: "main".into(),
            encryption_enabled: false,
            key_file: None,
            include_recall_stats: false,
        },
    )
    .await
    .unwrap();
    let rep_a1 = run_sync(&db_a, &paths_a, SyncRunOptions::default())
        .await
        .unwrap();
    assert!(rep_a1.git_pushed);

    init_sync(
        &db_b,
        &paths_b,
        SyncInitOptions {
            remote_url: Some(bare_str.clone()),
            vault_dir: None,
            branch: "main".into(),
            encryption_enabled: false,
            key_file: None,
            include_recall_stats: false,
        },
    )
    .await
    .unwrap();
    let rep_b1 = run_sync(&db_b, &paths_b, SyncRunOptions::default())
        .await
        .unwrap();
    assert_eq!(rep_b1.import_report.unwrap().memories_inserted, 2);

    // Laptop A deletes M1 (tombstone) & creates M3; Laptop B edits M2 & creates M4 offline.
    // Also ensure deterministic LWW ordering on M2: A edits M2 first, then B edits M2 later.
    let (m3, m4) = tokio::task::spawn_blocking({
        let db_a = db_a.clone();
        let db_b = db_b.clone();
        let m1_id = m1.id.clone();
        let m2_id = m2.id.clone();
        move || {
            db_a.delete_memory(&m1_id).unwrap();
            db_a.update_memory(
                &m2_id,
                UpdateMemoryInput {
                    status: None,
                    title: Some("M2 from A (older)".into()),
                    summary: None,
                    content: None,
                    files: None,
                    tags: None,
                    superseded_by: None,
                    dismiss_correction_by: None,
                },
            )
            .unwrap();
            let m3 = db_a
                .create_memory(
                    NewMemoryInput {
                        scope: Some("global".into()),
                        project_id: None,
                        session_id: None,
                        source_client: Some("antigravity".into()),
                        memory_type: "preference".into(),
                        title: "M3 from laptop A".into(),
                        summary: "Parallel insert A".into(),
                        content: "No conflict".into(),
                        files: None,
                        tags: None,
                        status: None,
                        supersedes_id: None,
                    },
                    None,
                )
                .unwrap();
            std::thread::sleep(std::time::Duration::from_millis(20));
            db_b.update_memory(
                &m2_id,
                UpdateMemoryInput {
                    status: Some("pinned".into()),
                    title: Some("M2 from B (newer wins)".into()),
                    summary: None,
                    content: None,
                    files: None,
                    tags: None,
                    superseded_by: None,
                    dismiss_correction_by: None,
                },
            )
            .unwrap();
            let m4 = db_b
                .create_memory(
                    NewMemoryInput {
                        scope: Some("global".into()),
                        project_id: None,
                        session_id: None,
                        source_client: Some("opencode".into()),
                        memory_type: "preference".into(),
                        title: "M4 from laptop B".into(),
                        summary: "Parallel insert B".into(),
                        content: "No conflict".into(),
                        files: None,
                        tags: None,
                        status: None,
                        supersedes_id: None,
                    },
                    None,
                )
                .unwrap();
            (m3, m4)
        }
    })
    .await
    .unwrap();

    run_sync(&db_a, &paths_a, SyncRunOptions::default())
        .await
        .unwrap();
    // B pushes & pulls against A's tombstone + M2 older edit -> LWW conflict auto-resolves cleanly!
    run_sync(&db_b, &paths_b, SyncRunOptions::default())
        .await
        .unwrap();
    // A pulls B's M4 & newer M2.
    run_sync(&db_a, &paths_a, SyncRunOptions::default())
        .await
        .unwrap();

    tokio::task::spawn_blocking({
        let db_a = db_a.clone();
        let db_b = db_b.clone();
        let m1_id = m1.id.clone();
        let m2_id = m2.id.clone();
        let m3_id = m3.id.clone();
        let m4_id = m4.id.clone();
        move || {
            // Tombstone prevented resurrection on BOTH laptops!
            assert!(
                db_a.get_memories_by_ids(std::slice::from_ref(&m1_id))
                    .unwrap()
                    .is_empty()
            );
            assert!(
                db_b.get_memories_by_ids(std::slice::from_ref(&m1_id))
                    .unwrap()
                    .is_empty()
            );

            // Both parallel global memories and newer M2 present on BOTH laptops!
            let a_m2 = db_a
                .get_memories_by_ids(std::slice::from_ref(&m2_id))
                .unwrap();
            let b_m2 = db_b
                .get_memories_by_ids(std::slice::from_ref(&m2_id))
                .unwrap();
            assert_eq!(a_m2[0].title, "M2 from B (newer wins)");
            assert_eq!(b_m2[0].title, "M2 from B (newer wins)");
            assert_eq!(db_b.get_memories_by_ids(&[m3_id]).unwrap().len(), 1);
            assert_eq!(db_a.get_memories_by_ids(&[m4_id]).unwrap().len(), 1);

            // Toggle proj_shared on Laptop A to local_only -> pruning removes it from vault!
            db_a.set_project_privacy("proj_shared", "local_only")
                .unwrap();
        }
    })
    .await
    .unwrap();

    let prune_rep = run_sync(&db_a, &paths_a, SyncRunOptions::default())
        .await
        .unwrap();
    assert!(prune_rep.files_removed >= 2);
    let leaked_proj_exists = tokio::fs::try_exists(
        paths_a
            .default_vault_dir()
            .join("projects/proj_shared.json"),
    )
    .await
    .unwrap();
    assert!(!leaked_proj_exists);
}

#[tokio::test]
async fn phase3_age_e2ee_sync_dirty_tracking_and_verify() {
    let tmp = tempdir().unwrap();
    let bare = tmp.path().join("remote-e2ee.git");
    let bare_str = bare.to_string_lossy().to_string();
    run_git_test(&["init", "--bare", "-b", "main", &bare_str]).await;

    let dir_a = tmp.path().join("laptop-a");
    let dir_b = tmp.path().join("laptop-b");
    let dir_c = tmp.path().join("laptop-c-wrong-key");
    let paths_a = AppPaths::from_dir(dir_a);
    let paths_b = AppPaths::from_dir(dir_b);
    let paths_c = AppPaths::from_dir(dir_c);

    let (db_a, db_b, db_c) = tokio::task::spawn_blocking({
        let pa = paths_a.clone();
        let pb = paths_b.clone();
        let pc = paths_c.clone();
        move || {
            let a = MemoryDb::open(&pa.db_path).unwrap();
            let b = MemoryDb::open(&pb.db_path).unwrap();
            let c = MemoryDb::open(&pc.db_path).unwrap();
            a.create_memory(
                NewMemoryInput {
                    scope: Some("global".into()),
                    project_id: None,
                    session_id: None,
                    source_client: Some("opencode".into()),
                    memory_type: "decision".into(),
                    title: "Encrypted E2EE Sentinel Title".into(),
                    summary: "Confidential architecture summary".into(),
                    content: "Confidential E2EE payload text".into(),
                    files: None,
                    tags: None,
                    status: None,
                    supersedes_id: None,
                },
                None,
            )
            .unwrap();
            (a, b, c)
        }
    })
    .await
    .unwrap();

    let init_a = init_sync(
        &db_a,
        &paths_a,
        SyncInitOptions {
            remote_url: Some(bare_str.clone()),
            vault_dir: None,
            branch: "main".into(),
            encryption_enabled: true,
            key_file: None,
            include_recall_stats: false,
        },
    )
    .await
    .unwrap();
    let gen_key = init_a.generated_key.unwrap();

    let push1 = run_sync(&db_a, &paths_a, SyncRunOptions::default())
        .await
        .unwrap();
    assert_eq!(push1.files_written, 1);
    assert!(push1.encrypted);

    // Verify raw file on disk contains ciphertext and zero plaintext.
    let mut mem_files = Vec::new();
    let vault_a = paths_a.default_vault_dir();
    tokio::task::spawn_blocking({
        let vault_a = vault_a.clone();
        move || {
            collect_vault_record_files(&vault_a.join("memories"), &vault_a, &mut mem_files)
                .unwrap();
            assert_eq!(mem_files.len(), 1);
            assert!(mem_files[0].to_string_lossy().ends_with(".json.age"));
            let cipher_bytes = std::fs::read(vault_a.join(&mem_files[0])).unwrap();
            let lossy = String::from_utf8_lossy(&cipher_bytes);
            assert!(!lossy.contains("Encrypted E2EE Sentinel Title"));
            assert!(!lossy.contains("Confidential E2EE payload text"));
        }
    })
    .await
    .unwrap();

    // Second no-op sync must write 0 files & make 0 Git commits (dirty-hash tracking!).
    let push2 = run_sync(&db_a, &paths_a, SyncRunOptions::default())
        .await
        .unwrap();
    assert_eq!(push2.files_written, 0);
    assert_eq!(push2.files_unchanged, 1);
    assert!(!push2.git_committed);

    let verify_ok = verify_vault(&db_a, &paths_a).await.unwrap();
    assert!(verify_ok.ok, "issues: {:?}", verify_ok.issues);
    assert!(verify_ok.encrypted);
    assert_eq!(verify_ok.memories_checked, 1);

    // Laptop B imports shared secret key and decrypts synced memories cleanly.
    tokio::task::spawn_blocking({
        let kb = paths_b.default_sync_key_path();
        let vb = paths_b.default_vault_dir();
        let sec = gen_key.secret_key.clone();
        move || {
            import_age_key(&kb, &vb, &sec).unwrap();
        }
    })
    .await
    .unwrap();

    init_sync(
        &db_b,
        &paths_b,
        SyncInitOptions {
            remote_url: Some(bare_str.clone()),
            vault_dir: None,
            branch: "main".into(),
            encryption_enabled: true,
            key_file: None,
            include_recall_stats: false,
        },
    )
    .await
    .unwrap();
    let sync_b = run_sync(&db_b, &paths_b, SyncRunOptions::default())
        .await
        .unwrap();
    assert_eq!(sync_b.import_report.unwrap().memories_inserted, 1);

    // Laptop C generates a DIFFERENT key -> pulling encrypted vault must fail clearly!
    init_sync(
        &db_c,
        &paths_c,
        SyncInitOptions {
            remote_url: Some(bare_str),
            vault_dir: None,
            branch: "main".into(),
            encryption_enabled: true,
            key_file: None,
            include_recall_stats: false,
        },
    )
    .await
    .unwrap();
    assert!(
        run_sync(&db_c, &paths_c, SyncRunOptions::default())
            .await
            .is_err()
    );

    // Disabling encryption and trying to push into an encrypted vault must fail cleanly!
    update_sync_config(
        &db_a,
        &paths_a,
        SyncConfigPatch {
            enabled: None,
            vault_dir: None,
            remote_url: None,
            branch: None,
            include_recall_stats: None,
            encryption_enabled: Some(false),
            encryption_key_path: None,
        },
    )
    .await
    .unwrap();
    assert!(
        run_sync(
            &db_a,
            &paths_a,
            SyncRunOptions {
                pull: false,
                push: true,
                dry_run: false,
                remap_projects: HashMap::new(),
            }
        )
        .await
        .is_err()
    );

    // Stray plaintext leak inside encrypted vault fails verify_vault!
    tokio::fs::write(
        vault_a.join("memories/global/mem_leak.json"),
        b"{\"title\":\"oops\"}",
    )
    .await
    .unwrap();
    let verify_leaked = verify_vault(&db_a, &paths_a).await.unwrap();
    assert!(!verify_leaked.ok);
}
