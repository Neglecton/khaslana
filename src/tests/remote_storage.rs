use super::*;
use crate::language::Language;
use crate::ssh_keys::ManagedSshKey;
use crate::storage::SessionState;

fn device(id: &str) -> DeviceProfile {
    DeviceProfile {
        id: id.into(),
        name: format!("设备 {id}"),
        host: "build.example.test".into(),
        port: 22,
        username: "dev".into(),
        auth: DeviceAuth::Password,
        remember: true,
        use_proxy: true,
    }
}

fn remote(id: &str, root: &str) -> RemoteLocation {
    RemoteLocation { device_id: id.into(), root: root.into() }
}

#[test]
fn v10_session_migrates_and_mixed_order_and_selection_survive_reopen() {
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("session.sqlite3");
    Connection::open(&db).unwrap().execute_batch(
        "CREATE TABLE schema_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
         INSERT INTO schema_meta VALUES ('schema_version', '10');
         CREATE TABLE session_state (id INTEGER PRIMARY KEY, active_repo_path TEXT, updated_at INTEGER NOT NULL);
         CREATE TABLE session_repositories (position INTEGER NOT NULL, path TEXT NOT NULL UNIQUE);
         INSERT INTO session_state VALUES (1, 'C:/old', 1);
         INSERT INTO session_repositories VALUES (1, 'C:/old'), (0, 'C:/first');",
    ).unwrap();
    let storage = AppStorage::open(&db).unwrap();
    let old = WorkspaceLocation::Local("C:/old".into());
    let first = WorkspaceLocation::Local("C:/first".into());
    assert_eq!(
        storage.load_workspace_session().unwrap(),
        Some(WorkspaceSession { tabs: vec![first.clone(), old.clone()], active: Some(old.clone()) })
    );
    assert!(storage.list_devices().unwrap().is_empty());
    assert!(storage.load_remote_recent().unwrap().is_empty());
    storage.save_device(&device("a")).unwrap();
    storage.save_device(&device("b")).unwrap();
    let a = WorkspaceLocation::Remote(remote("a", "/服务/Repo/"));
    let b = WorkspaceLocation::Remote(remote("b", "/服务/Repo/"));
    let mut mixed = WorkspaceSession { tabs: vec![a, old, b.clone(), first.clone()], active: Some(b) };
    storage.save_workspace_session(&mixed).unwrap();
    drop(storage);
    let storage = AppStorage::open(&db).unwrap();
    assert_eq!(storage.load_workspace_session().unwrap(), Some(mixed.clone()));
    assert_eq!(
        storage.load_session_state().unwrap(),
        Some(SessionState { repo_paths: vec!["C:/old".into(), "C:/first".into()], active_repo_path: None })
    );
    mixed.active = Some(first.clone());
    storage.save_workspace_session(&mixed).unwrap();
    assert_eq!(storage.load_workspace_session().unwrap(), Some(mixed));
    assert_eq!(storage.load_session_state().unwrap().unwrap().active_repo_path, Some("C:/first".into()));

    // 本机旧入口写入后，再次启动不能复活旧的远程标签。
    storage
        .save_session_state(&SessionState {
            repo_paths: vec!["C:/first".into()],
            active_repo_path: Some("C:/first".into()),
        })
        .unwrap();
    assert_eq!(
        storage.load_workspace_session().unwrap(),
        Some(WorkspaceSession { tabs: vec![first.clone()], active: Some(first) })
    );
    storage.save_session_state(&SessionState::default()).unwrap();
    assert_eq!(storage.load_workspace_session().unwrap(), None);
}

#[test]
fn remote_encodings_survive_reopen_and_are_scoped_to_device_and_worktree() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("encodings.sqlite3");
    let storage = AppStorage::open(&db).unwrap();
    storage.save_device(&device("a")).unwrap();
    storage.save_device(&device("b")).unwrap();
    let a = remote("a", "/服务/Repo");
    let lower = remote("a", "/服务/repo");
    let b = remote("b", "/服务/Repo");
    storage.save_remote_diff_encoding(&a, DiffEncodingChoice::Utf8).unwrap();
    storage.save_remote_diff_encoding(&a, DiffEncodingChoice::Big5).unwrap();
    storage.save_remote_diff_encoding(&lower, DiffEncodingChoice::Utf8).unwrap();
    storage.save_remote_diff_encoding(&b, DiffEncodingChoice::Gb18030).unwrap();
    storage.save_device(&DeviceProfile { name: "更名".into(), ..device("a") }).unwrap();
    drop(storage);

    let storage = AppStorage::open(&db).unwrap();
    let prefs = storage.load_remote_diff_encodings().unwrap();
    assert_eq!(prefs[&a], DiffEncodingChoice::Big5);
    assert_eq!(prefs[&lower], DiffEncodingChoice::Utf8);
    assert_eq!(prefs[&b], DiffEncodingChoice::Gb18030);
    assert!(storage.load_diff_encoding_preferences().unwrap().repositories.is_empty());
    storage.save_remote_diff_encoding(&lower, DiffEncodingChoice::Auto).unwrap();
    assert!(!storage.load_remote_diff_encodings().unwrap().contains_key(&lower));
    storage.delete_device("a").unwrap();
    assert!(storage.save_remote_diff_encoding(&a, DiffEncodingChoice::Utf8).is_err());
    assert_eq!(storage.load_remote_diff_encodings().unwrap(), HashMap::from([(b, DiffEncodingChoice::Gb18030)]));
}

#[test]
fn endpoint_change_requires_a_new_id_and_metadata_edits_keep_associations() {
    let storage = AppStorage::open_in_memory().unwrap();
    let mut profile = device("one");
    let root = remote("one", "/repo");
    let tab = WorkspaceLocation::Remote(root.clone());
    let state = WorkspaceSession { tabs: vec![tab.clone()], active: Some(tab) };
    storage.save_device(&profile).unwrap();
    storage.upsert_remote_recent(&root).unwrap();
    storage.save_workspace_session(&state).unwrap();
    assert_eq!(storage.load_session_state().unwrap(), None);
    for changed in [
        DeviceProfile { host: "other.example.test".into(), ..profile.clone() },
        DeviceProfile { port: 2222, ..profile.clone() },
        DeviceProfile { username: "Dev".into(), ..profile.clone() },
    ] {
        assert!(!profile.same_endpoint(&changed));
        let err = storage.save_device(&changed).unwrap_err();
        assert!(err.is_message(NEW_DEVICE_REQUIRED.key));
        assert_eq!(storage.list_devices().unwrap(), vec![profile.clone()]);
    }
    profile.name = "新名称".into();
    profile.host.make_ascii_uppercase();
    profile.auth = DeviceAuth::PrivateKey { path: "C:/external/key".into(), managed_key_id: None };
    profile.remember = false;
    storage.save_device(&profile).unwrap();
    assert_eq!(storage.list_devices().unwrap(), vec![profile]);
    storage.save_device(&DeviceProfile { port: 2222, ..device("two") }).unwrap();
    assert_eq!(storage.load_workspace_session().unwrap(), Some(state));
    assert_eq!(storage.load_remote_recent().unwrap()[0].0, root);
    storage.delete_device("one").unwrap();
    assert!(storage.load_remote_recent().unwrap().is_empty());
    assert_eq!(storage.load_workspace_session().unwrap(), None);
    assert_eq!(storage.list_devices().unwrap()[0].id, "two");
}

#[test]
fn recent_and_tab_cleanup_is_scoped_to_the_device_and_preserves_local_data() {
    let storage = AppStorage::open_in_memory().unwrap();
    storage.save_device(&device("a")).unwrap();
    storage.save_device(&device("b")).unwrap();
    let a = remote("a", "/Repo");
    let b = remote("b", "/Repo");
    let lower = remote("a", "/repo");
    let local = PathBuf::from("C:/work");
    storage.upsert_recent_repo(&local).unwrap();
    let local_recent = storage.load_recent_repos().unwrap();
    for location in [&a, &b, &lower, &a] {
        storage.upsert_remote_recent(location).unwrap();
    }
    let recent = storage.load_remote_recent().unwrap();
    assert_eq!(recent.iter().map(|(loc, _)| loc).collect::<Vec<_>>(), [&a, &lower, &b]);
    assert!(recent.iter().all(|(_, time)| *time > 0));
    let local_tab = WorkspaceLocation::Local(local.clone());
    let other_tab = WorkspaceLocation::Remote(b.clone());
    let active = WorkspaceLocation::Remote(a);
    storage
        .save_workspace_session(&WorkspaceSession {
            tabs: vec![
                active.clone(),
                other_tab.clone(),
                WorkspaceLocation::Remote(lower),
                local_tab.clone(),
            ],
            active: Some(active),
        })
        .unwrap();
    storage.delete_device("a").unwrap();
    storage.delete_device("a").unwrap();
    assert_eq!(
        storage.load_workspace_session().unwrap(),
        Some(WorkspaceSession { tabs: vec![other_tab, local_tab], active: None })
    );
    assert_eq!(
        storage.load_session_state().unwrap(),
        Some(SessionState { repo_paths: vec![local], active_repo_path: None })
    );
    assert_eq!(storage.load_recent_repos().unwrap(), local_recent);
    assert_eq!(storage.load_remote_recent().unwrap(), vec![recent[2].clone()]);
}

#[test]
fn stale_remote_writes_fail_without_overwriting_either_session_table() {
    let storage = AppStorage::open_in_memory().unwrap();
    storage.save_device(&device("kept")).unwrap();
    let local = WorkspaceLocation::Local("C:/old".into());
    let state = WorkspaceSession {
        tabs: vec![local.clone(), WorkspaceLocation::Remote(remote("kept", "/repo"))],
        active: Some(local),
    };
    storage.save_workspace_session(&state).unwrap();
    let local_state = storage.load_session_state().unwrap();
    for stale in [remote("removed", "/repo"), remote("kept", ""), remote("kept", "/bad\0path")] {
        assert!(storage.upsert_remote_recent(&stale).unwrap_err().is_message(INVALID_LOCATION.key));
        let bad = WorkspaceSession {
            tabs: vec![WorkspaceLocation::Local("C:/new".into()), WorkspaceLocation::Remote(stale)],
            active: None,
        };
        assert!(storage.save_workspace_session(&bad).unwrap_err().is_message(INVALID_LOCATION.key));
        assert_eq!(storage.load_workspace_session().unwrap(), Some(state.clone()));
        assert_eq!(storage.load_session_state().unwrap(), local_state);
    }
    assert!(storage.load_remote_recent().unwrap().is_empty());

    let identity = PathBuf::from(remote("kept", "/repo").key());
    assert!(storage.upsert_recent_repo(&identity).is_err());
    assert!(storage.load_recent_repos().unwrap().is_empty());
    assert!(
        storage
            .save_session_state(&SessionState { repo_paths: vec![identity], active_repo_path: None })
            .is_err()
    );
    assert_eq!(storage.load_workspace_session().unwrap(), Some(state));
}

fn insert_test_key(storage: &AppStorage) -> &'static str {
    // 只在临时 SQLite 中插入模拟元数据，不创建或打开私钥。
    let id = "0123456789abcdef0123456789abcdef";
    storage
        .insert_managed_ssh_key(&ManagedSshKey {
            id: id.into(),
            display_name: "test".into(),
            comment: String::new(),
            public_key: String::new(),
            fingerprint: String::new(),
            encrypted: true,
            created_at: 1,
        })
        .unwrap();
    id
}

#[test]
fn managed_key_migration_preserves_id_only_profiles_and_rebases_explicit_paths() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("old.sqlite3");
    let target = temp.path().join("moved").join("new.sqlite3");
    let storage = AppStorage::open(&source).unwrap();
    let id = insert_test_key(&storage);
    let mut by_id = device("id");
    by_id.auth = DeviceAuth::PrivateKey { path: PathBuf::new(), managed_key_id: Some(id.into()) };
    let mut by_path = device("path");
    by_path.auth = DeviceAuth::PrivateKey {
        path: storage.managed_ssh_root().unwrap().join(id).join("id_ed25519"),
        managed_key_id: None,
    };
    storage.save_device(&by_id).unwrap();
    storage.save_device(&by_path).unwrap();
    drop(storage);
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    std::fs::copy(source, &target).unwrap();
    let moved = AppStorage::open(target).unwrap();
    by_path.auth = DeviceAuth::PrivateKey {
        path: moved.managed_ssh_root().unwrap().join(id).join("id_ed25519"),
        managed_key_id: Some(id.into()),
    };
    assert_eq!(moved.list_devices().unwrap(), vec![by_id, by_path]);
}

#[test]
fn managed_key_guard_runs_before_file_deletion_for_id_and_path_references() {
    let temp = tempfile::tempdir().unwrap();
    let storage = AppStorage::open(temp.path().join("keys.sqlite3")).unwrap();
    let id = insert_test_key(&storage);
    let path = storage.managed_ssh_root().unwrap().join(id).join("id_ed25519");
    for managed_key_id in [Some(id.to_owned()), None] {
        let mut profile = device("work");
        profile.auth = DeviceAuth::PrivateKey { path: path.clone(), managed_key_id };
        storage.save_device(&profile).unwrap();
        assert_eq!(
            storage.list_devices().unwrap()[0].auth,
            DeviceAuth::PrivateKey { path: path.clone(), managed_key_id: Some(id.into()) }
        );
        let err = storage.delete_managed_ssh_key(id, || panic!("仍被引用时不能触发删除回调")).unwrap_err();
        assert!(err.is_message(DEVICE_KEY_REFERENCED.key));
        storage.delete_device("work").unwrap();
    }
    let mut legacy = device("legacy");
    legacy.auth = DeviceAuth::PrivateKey {
        path: PathBuf::from("old/ssh/keys").join(id).join("id_ed25519"),
        managed_key_id: None,
    };
    storage.save_device(&legacy).unwrap();
    assert!(storage.delete_managed_ssh_key(id, || panic!("仅路径引用也应受保护")).is_err());
    storage.delete_device("legacy").unwrap();
    storage.delete_managed_ssh_key(id, || Ok(())).unwrap();
    let mut stale = device("work");
    stale.auth = DeviceAuth::PrivateKey { path, managed_key_id: Some(id.into()) };
    assert!(storage.save_device(&stale).unwrap_err().is_message(ssh_keys::MISSING.key));
    assert!(storage.list_devices().unwrap().is_empty());
}

#[test]
fn old_devices_follow_proxy_by_default_and_manual_choice_survives_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("v11.sqlite3");
    Connection::open(&db).unwrap().execute_batch(
        "CREATE TABLE remote_devices (id TEXT PRIMARY KEY, name TEXT, host TEXT, port INTEGER,
         username TEXT, key_path TEXT, managed_key_id TEXT, remember INTEGER);
         INSERT INTO remote_devices VALUES ('a', '设备 a', 'build.example.test', 22, 'dev', NULL, NULL, 1);",
    ).unwrap();
    let storage = AppStorage::open(&db).unwrap();
    let mut profile = device("a");
    assert_eq!(storage.list_devices().unwrap(), [profile.clone()]);
    let mut legacy = serde_json::to_value(&profile).unwrap();
    legacy.as_object_mut().unwrap().remove("use_proxy");
    assert_eq!(serde_json::from_value::<DeviceProfile>(legacy).unwrap(), profile);
    profile.use_proxy = false;
    storage.save_device(&profile).unwrap();
    drop(storage);
    assert_eq!(AppStorage::open(&db).unwrap().list_devices().unwrap(), [profile]);
}

#[test]
fn device_storage_is_metadata_only_and_keyring_names_are_distinct() {
    let storage = AppStorage::open_in_memory().unwrap();
    storage.save_device(&device("id")).unwrap();
    let conn = storage.lock_conn().unwrap();
    let columns = conn
        .prepare("PRAGMA table_info(remote_devices)")
        .unwrap()
        .query_map([], |row| row.get::<_, String>(1))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(columns, ["id", "name", "host", "port", "username", "key_path", "managed_key_id", "remember", "use_proxy"]);
    // 仅验证纯命名函数，不初始化系统凭据库。
    let name = crate::credentials::device_service("id").unwrap();
    assert!(name.starts_with("klado.ssh.device:"));
    assert!(!name.eq_ignore_ascii_case(&crate::credentials::device_service("ID").unwrap()));
    for id in ["", " ", "bad\0id"] {
        assert!(crate::credentials::device_service(id).is_err());
    }
}

#[test]
fn storage_and_device_secret_errors_have_stable_bilingual_messages() {
    let mut messages = vec![INVALID_DEVICE, NEW_DEVICE_REQUIRED, INVALID_LOCATION, DEVICE_KEY_REFERENCED];
    messages.extend_from_slice(crate::credentials::DEVICE_MESSAGES);
    crate::ui_i18n::validate(&messages).unwrap();
    for message in messages {
        let err = error(message);
        assert!(err.is_message(message.key));
        assert!(err.display_in(Language::ZhCn).contains(message.zh));
        assert!(err.display_in(Language::En).contains(message.en));
    }
}
