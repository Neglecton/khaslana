use super::*;

fn request(url: &str, allowed_types: CredentialType) -> CredentialRequest {
    CredentialRequest {
        url: url.to_string(),
        username_from_url: Some("git".to_string()),
        allowed_types,
        repo_path: None,
        remote_name: None,
        operation_id: None,
    }
}

fn https_credential(scope: CredentialScope, secret: &str) -> GitCredential {
    GitCredential::UserPass {
        username: "git".to_string(),
        secret: secret.to_string(),
        display_name: None,
        save_to_keyring: true,
        scope,
    }
}

fn ssh_credential(scope: CredentialScope, key_path: &str) -> GitCredential {
    GitCredential::SshPassphrase {
        username: "git".to_string(),
        private_key_path: Some(key_path.to_string()),
        passphrase: Some("phrase".to_string()),
        display_name: None,
        save_to_keyring: true,
        scope,
    }
}

fn credential_record(display_name: Option<String>) -> CredentialRecord {
    CredentialRecord {
        id: "id".to_string(),
        display_name,
        scope: CredentialScope::RemoteUrl,
        kind: StoredCredentialKind::HttpsUserPass,
        host: "https://example.com".to_string(),
        remote_url: "https://example.com/team/repo.git".to_string(),
        username: "git".to_string(),
        key_path: None,
        managed_key_id: None,
        created_at: 1,
        updated_at: 1,
        last_used: Some(1),
    }
}

#[test]
fn remote_url_scope_wins_over_host_scope() {
    let store = MemoryCredentialStore::new();
    let req = request(
        "https://example.com/team/repo.git",
        CredentialType::USER_PASS_PLAINTEXT,
    );
    store
        .save(&req, &https_credential(CredentialScope::Host, "host"))
        .unwrap();
    store
        .save(
            &req,
            &https_credential(CredentialScope::RemoteUrl, "remote"),
        )
        .unwrap();

    let credential = store.get(&req).unwrap().unwrap();
    assert!(matches!(
        credential,
        GitCredential::UserPass { secret, .. } if secret == "remote"
    ));
}

#[test]
fn remote_url_scope_ignores_username_in_callback_url() {
    let store = MemoryCredentialStore::new();
    let saved_req = request(
        "https://example.com/team/repo.git",
        CredentialType::USER_PASS_PLAINTEXT,
    );
    let callback_req = request(
        "https://git@example.com/team/repo.git",
        CredentialType::USER_PASS_PLAINTEXT,
    );
    store
        .save(
            &saved_req,
            &https_credential(CredentialScope::RemoteUrl, "remote"),
        )
        .unwrap();

    let credential = store.get(&callback_req).unwrap().unwrap();
    assert!(matches!(
        credential,
        GitCredential::UserPass { secret, .. } if secret == "remote"
    ));
}

#[test]
fn https_and_ssh_same_host_do_not_cross_reuse() {
    let store = MemoryCredentialStore::new();
    let https_req = request(
        "https://example.com/team/repo.git",
        CredentialType::USER_PASS_PLAINTEXT,
    );
    let ssh_req = request("git@example.com:team/repo.git", CredentialType::SSH_KEY);
    store
        .save(
            &https_req,
            &https_credential(CredentialScope::Host, "https"),
        )
        .unwrap();
    store
        .save(
            &ssh_req,
            &ssh_credential(CredentialScope::Host, "C:/Users/me/.ssh/id_ed25519"),
        )
        .unwrap();

    assert!(matches!(
        store.get(&https_req).unwrap().unwrap(),
        GitCredential::UserPass { .. }
    ));
    assert!(matches!(
        store.get(&ssh_req).unwrap().unwrap(),
        GitCredential::SshPassphrase { .. }
    ));
}

#[test]
fn host_scope_uses_most_recent_last_used() {
    let store = MemoryCredentialStore::new();
    let req_a = request(
        "https://example.com/team/a.git",
        CredentialType::USER_PASS_PLAINTEXT,
    );
    let req_b = request(
        "https://example.com/team/b.git",
        CredentialType::USER_PASS_PLAINTEXT,
    );
    store
        .save(&req_a, &https_credential(CredentialScope::Host, "old"))
        .unwrap();
    store
        .save(&req_b, &https_credential(CredentialScope::Host, "new"))
        .unwrap();
    let credential = store.get(&req_a).unwrap().unwrap();
    assert!(matches!(
        credential,
        GitCredential::UserPass { secret, .. } if secret == "new"
    ));
}

#[test]
fn touch_record_makes_host_scope_credential_preferred() {
    let store = MemoryCredentialStore::new();
    let req_a = request(
        "https://example.com/team/a.git",
        CredentialType::USER_PASS_PLAINTEXT,
    );
    let req_b = request(
        "https://example.com/team/b.git",
        CredentialType::USER_PASS_PLAINTEXT,
    );
    let old = store
        .save_record(&req_a, &https_credential(CredentialScope::Host, "old"))
        .unwrap();
    store
        .save_record(&req_b, &https_credential(CredentialScope::Host, "new"))
        .unwrap();

    store.touch_record(&old.id).unwrap();

    let credential = store.get(&req_b).unwrap().unwrap();
    assert!(matches!(
        credential,
        GitCredential::UserPass { secret, .. } if secret == "old"
    ));
}

#[test]
fn rejected_record_is_not_reused() {
    let store = MemoryCredentialStore::new();
    let req = request(
        "https://example.com/team/repo.git",
        CredentialType::USER_PASS_PLAINTEXT,
    );
    let record = store
        .save_record(
            &req,
            &https_credential(CredentialScope::RemoteUrl, "secret"),
        )
        .unwrap();
    let stored = store.get_stored(&req, &[record.id]).unwrap();
    assert!(stored.is_none());
}

#[test]
fn credential_record_url_compatibility_matches_protocol_family() {
    let https = CredentialRecord {
        id: "https".to_string(),
        display_name: None,
        scope: CredentialScope::RemoteUrl,
        kind: StoredCredentialKind::HttpsUserPass,
        host: "https://example.com".to_string(),
        remote_url: "https://example.com/team/repo.git".to_string(),
        username: "git".to_string(),
        key_path: None,
        managed_key_id: None,
        created_at: 1,
        updated_at: 1,
        last_used: Some(1),
    };
    let ssh = CredentialRecord {
        id: "ssh".to_string(),
        display_name: None,
        scope: CredentialScope::Host,
        kind: StoredCredentialKind::SshKey,
        host: "ssh://example.com".to_string(),
        remote_url: "git@example.com:team/repo.git".to_string(),
        username: "git".to_string(),
        key_path: Some("C:/Users/me/.ssh/id_ed25519".to_string()),
        managed_key_id: None,
        created_at: 1,
        updated_at: 1,
        last_used: Some(1),
    };

    assert!(credential_record_is_compatible_with_url(
        &https,
        "https://example.com/other/repo.git"
    ));
    assert!(!credential_record_is_compatible_with_url(
        &https,
        "git@example.com:other/repo.git"
    ));
    assert!(credential_record_matches_remote_url(
        &ssh,
        "git@example.com:other/repo.git"
    ));
    assert!(!credential_record_matches_remote_url(
        &ssh,
        "https://example.com/other/repo.git"
    ));
}

#[test]
fn update_record_remote_url_rebinds_remote_url_scope_record() {
    let store = MemoryCredentialStore::new();
    let req = request(
        "https://example.com/team/repo.git",
        CredentialType::USER_PASS_PLAINTEXT,
    );
    let record = store
        .save_record(
            &req,
            &https_credential(CredentialScope::RemoteUrl, "secret"),
        )
        .unwrap();

    let updated = store
        .update_record_remote_url(&record.id, "https://other.example/new/repo.git")
        .unwrap();

    assert_eq!(updated.remote_url, "https://other.example/new/repo.git");
    assert_eq!(updated.host, "https://other.example");
    assert!(!credential_record_matches_remote_url(
        &updated,
        "https://example.com/team/repo.git"
    ));
    assert!(credential_record_matches_remote_url(
        &updated,
        "https://other.example/new/repo.git"
    ));
    assert!(store.credential_for_record(&record.id).unwrap().is_some());
}

#[test]
fn delete_record_removes_index_and_secret() {
    let store = MemoryCredentialStore::new();
    let req = request(
        "https://example.com/team/repo.git",
        CredentialType::USER_PASS_PLAINTEXT,
    );
    let record = store
        .save_record(
            &req,
            &https_credential(CredentialScope::RemoteUrl, "secret"),
        )
        .unwrap();
    store.delete_record(&record.id).unwrap();
    assert!(store.get(&req).unwrap().is_none());
    assert!(store.list_records().unwrap().is_empty());
}

#[test]
fn credential_index_does_not_serialize_secrets() {
    let record = credential_record(Some("Example PAT".to_string()));
    let index = CredentialIndex {
        records: vec![record],
    };
    let json = serde_json::to_string(&index).unwrap();
    assert!(json.contains("Example PAT"));
    assert!(!json.contains("password"));
    assert!(!json.contains("token"));
    assert!(!json.contains("secret"));
}

#[test]
fn credential_record_json_without_display_name_is_compatible() {
    let json = r#"{
        "id":"id",
        "scope":"RemoteUrl",
        "kind":"HttpsUserPass",
        "host":"https://example.com",
        "remote_url":"https://example.com/team/repo.git",
        "username":"git",
        "key_path":null,
        "created_at":1,
        "updated_at":1,
        "last_used":1
    }"#;

    let record: CredentialRecord = serde_json::from_str(json).unwrap();
    assert_eq!(record.display_name, None);
    assert_eq!(credential_record_label(&record), "HTTPS 仅此远端 git");
}

#[test]
fn display_name_is_saved_and_used_as_record_label() {
    let store = MemoryCredentialStore::new();
    let req = request(
        "https://example.com/team/repo.git",
        CredentialType::USER_PASS_PLAINTEXT,
    );
    let credential = GitCredential::UserPass {
        username: "git".to_string(),
        secret: "secret".to_string(),
        display_name: Some("Example PAT".to_string()),
        save_to_keyring: true,
        scope: CredentialScope::RemoteUrl,
    };

    let record = store.save_record(&req, &credential).unwrap();

    assert_eq!(record.display_name.as_deref(), Some("Example PAT"));
    assert_eq!(credential_record_label(&record), "Example PAT");
    let json = serde_json::to_string(&CredentialIndex {
        records: vec![record],
    })
    .unwrap();
    assert!(json.contains("Example PAT"));
    assert!(!json.contains("secret"));
}

#[test]
fn blank_display_name_falls_back_to_generated_label() {
    let store = MemoryCredentialStore::new();
    let req = request(
        "https://example.com/team/repo.git",
        CredentialType::USER_PASS_PLAINTEXT,
    );
    let credential = GitCredential::UserPass {
        username: "git".to_string(),
        secret: "secret".to_string(),
        display_name: Some("   ".to_string()),
        save_to_keyring: true,
        scope: CredentialScope::RemoteUrl,
    };

    let record = store.save_record(&req, &credential).unwrap();

    assert_eq!(record.display_name, None);
    assert_eq!(credential_record_label(&record), "HTTPS 仅此远端 git");
}

#[test]
fn saving_same_record_with_name_updates_display_name() {
    let store = MemoryCredentialStore::new();
    let req = request(
        "https://example.com/team/repo.git",
        CredentialType::USER_PASS_PLAINTEXT,
    );
    let first = GitCredential::UserPass {
        username: "git".to_string(),
        secret: "old".to_string(),
        display_name: Some("Old name".to_string()),
        save_to_keyring: true,
        scope: CredentialScope::RemoteUrl,
    };
    let second = GitCredential::UserPass {
        username: "git".to_string(),
        secret: "new".to_string(),
        display_name: Some("New name".to_string()),
        save_to_keyring: true,
        scope: CredentialScope::RemoteUrl,
    };

    let first = store.save_record(&req, &first).unwrap();
    let second = store.save_record(&req, &second).unwrap();

    assert_eq!(first.id, second.id);
    assert_eq!(second.display_name.as_deref(), Some("New name"));
}

#[test]
fn old_storage_format_parses_for_migration() {
    let credential = GitCredential::from_old_storage(
        "git".to_string(),
        "ssh:C:/id:phrase".to_string(),
        CredentialType::SSH_KEY,
        CredentialScope::RemoteUrl,
    )
    .unwrap();
    assert!(matches!(
        credential,
        GitCredential::SshPassphrase {
            private_key_path: Some(path),
            passphrase: Some(passphrase),
            ..
        } if path == "C:/id" && passphrase == "phrase"
    ));
}

#[test]
fn host_key_distinguishes_protocol_families() {
    let https = remote_metadata("https://example.com/team/repo.git").unwrap();
    let ssh = remote_metadata("git@example.com:team/repo.git").unwrap();
    assert_eq!(https.host_key, "https://example.com");
    assert_eq!(ssh.host_key, "ssh://example.com");
    assert_ne!(https.host_key, ssh.host_key);
}

#[test]
fn ssh_host_scope_matches_aliases_and_scp_by_host_and_port() {
    for (saved, host_key, same, other_host, other_port) in [
        (
            "git+ssh://git@ONE.test:2222/repo",
            "ssh://one.test:2222",
            "SSH+GIT://alice@one.test:2222/other",
            "git+ssh://git@two.test:2222/repo",
            "git+ssh://git@one.test/repo",
        ),
        (
            "git@[2001:DB8::1]:team/@other.test:repo",
            "ssh://[2001:db8::1]",
            "ssh://git@[2001:db8::1]:22/other",
            "git@[2001:db8::2]:repo",
            "ssh+git://git@[2001:db8::1]:2222/repo",
        ),
    ] {
        let store = MemoryCredentialStore::new();
        let record = store
            .save_record(
                &request(saved, CredentialType::SSH_KEY),
                &ssh_credential(CredentialScope::Host, "fixture-key"),
            )
            .unwrap();
        assert_eq!(record.host, host_key);
        for (url, matches) in [(same, true), (other_host, false), (other_port, false)] {
            assert_eq!(credential_record_matches_remote_url(&record, url), matches, "{url}");
            let found = store.get(&request(url, CredentialType::SSH_KEY)).unwrap();
            assert_eq!(found.is_some(), matches, "{url}");
        }
    }
    assert_eq!(
        remote_host_key("ssh+git://git@[2001:db8::1]:2222/repo").as_deref(),
        Some("ssh://[2001:db8::1]:2222")
    );
}

#[test]
fn legacy_ssh_host_keys_are_bound_to_the_saved_remote_and_repaired_on_save() {
    for (saved, legacy_key, same, different) in [
        ("git+ssh://one.test/a", "ssh://git+ssh", "git@one.test:b", "ssh://git+ssh/b"),
        ("ssh+git://two.test/a", "ssh://ssh+git", "ssh://two.test/b", "ssh://ssh+git/b"),
        ("git@[2001:db8::1]:a", "ssh://[2001", "ssh://[2001:db8::1]/b", "git@[2001:db8::2]:b"),
        ("ssh://one.test:22/a", "ssh://one.test:22", "git@one.test:b", "ssh://one.test:2222/b"),
    ] {
        let store = MemoryCredentialStore::new();
        let req = request(saved, CredentialType::SSH_KEY);
        let credential = ssh_credential(CredentialScope::Host, "fixture-key");
        let mut record = store.save_record(&req, &credential).unwrap();
        // 模拟旧索引，尤其是协议别名恰好与另一台主机同名的情况。
        record.host = legacy_key.into();
        store.index.lock().unwrap()[0] = record.clone();
        for (url, matches) in [(same, true), (different, false)] {
            assert_eq!(credential_record_matches_remote_url(&record, url), matches, "{url}");
            let found = store.get(&request(url, CredentialType::USERNAME)).unwrap();
            assert_eq!(found.is_some(), matches, "{url}");
        }
        let updated = store.save_record(&req, &credential).unwrap();
        assert_eq!(updated.id, record.id);
        assert_eq!(updated.host, remote_host_key(same).unwrap());
    }
}

#[test]
fn invalid_ssh_origins_do_not_fall_back_to_scp_or_a_cached_host_key() {
    let target = "ssh://one.test/repo";
    for url in [
        "git+ssh://one.test:0/a",
        "ssh://one.test:bad/a",
        "git@[2001:db8::1:a",
        "git://one.test/a",
        "C:/repo",
    ] {
        assert!(remote_host_key(url).is_none(), "{url}");
        let record = CredentialRecord {
            kind: StoredCredentialKind::SshKey,
            scope: CredentialScope::Host,
            host: "ssh://one.test".into(),
            remote_url: url.into(),
            ..credential_record(None)
        };
        assert!(!credential_record_matches_remote_url(&record, target), "{url}");
    }
}

#[test]
fn credential_test_checks_protocol_host_and_port_before_reusing_secrets() {
    use StoredCredentialKind::{HttpsUserPass, SshKey};
    let expected = "https://user@example.test/group/repo";
    assert!(same_credential_target(HttpsUserPass, expected, "https://EXAMPLE.test:443/new"));
    for target in ["https://other.test/repo", "http://example.test/repo", "https://example.test:8443/repo",
                   "https://example.test@other.test/repo", "file:///repo", "ssh://example.test/repo"] {
        assert!(!same_credential_target(HttpsUserPass, expected, target));
    }
    let ssh = "git@example.test:group/repo";
    assert!(same_credential_target(SshKey, ssh, "git+ssh://git@EXAMPLE.test:22/other"));
    for target in ["ssh://other.test/repo", "git@other.test:group/@example.test:repo",
                   "ssh://example.test:2222/repo", "https://example.test/repo", "C:/repo"] {
        assert!(!same_credential_target(SshKey, ssh, target));
    }
    crate::ui_i18n::validate(&[CREDENTIAL_TARGET_CHANGED]).unwrap();
}

#[test]
fn credential_test_rejects_cross_host_insteadof_before_loading_secret() {
    use crate::language::Language;
    const CHILD: &str = "KLADO_CREDENTIAL_REWRITE_TEST";
    if std::env::var_os(CHILD).is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .env(CHILD, "1")
            .args(["--exact", "credentials::tests::credential_test_rejects_cross_host_insteadof_before_loading_secret"])
            .status().unwrap();
        assert!(status.success());
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(".gitconfig"), concat!(
        "[url \"https://name:hidden@127.0.0.1:1/\"]\n\tinsteadOf = https://example.com/\n",
        "[url \"ssh://git@127.0.0.1:1/\"]\n\tinsteadOf = git@example.com:\n",
    )).unwrap();
    // libgit2 搜索路径是进程级配置，只在本例的独立子进程中使用。
    unsafe { git2::opts::set_search_path(git2::ConfigLevel::Global, dir.path()).unwrap(); }
    let store = MemoryCredentialStore::new();
    let mut record = credential_record(None);
    for (kind, url) in [
        (StoredCredentialKind::HttpsUserPass, "https://example.com/team/repo"),
        (StoredCredentialKind::SshKey, "git@example.com:team/repo"),
    ] {
        record.kind = kind;
        record.remote_url = url.into();
        record.host = remote_host_key(url).unwrap();
        let error = test_credential_connection(&store, &record).unwrap_err();
        assert!(error.is_message(CREDENTIAL_TARGET_CHANGED.key));
        for language in [Language::ZhCn, Language::En] {
            let text = error.display_in(language);
            assert!(text.contains(crate::ui_i18n::text_in(language, CREDENTIAL_TARGET_CHANGED)));
            assert!(!text.contains("hidden"));
        }
    }
}

#[test]
fn ssh_username_prefers_remote_url_identity() {
    assert_eq!(
        ssh_username_from_remote_url("git@github.com:owner/repo.git").as_deref(),
        Some("git")
    );
    assert_eq!(
        ssh_username_from_remote_url("ssh://alice@example.com/repo").as_deref(),
        Some("alice")
    );
}

#[test]
fn saved_ssh_credential_handles_username_then_key_requests() {
    let store = MemoryCredentialStore::new();
    let url = "ssh://example.com/team/repo.git";
    let key_request = request(url, CredentialType::SSH_KEY);
    let credential = ssh_credential(CredentialScope::RemoteUrl, "C:/keys/id_rsa");
    store.save(&key_request, &credential).unwrap();

    let mut username_request = request(url, CredentialType::USERNAME);
    username_request.username_from_url = None;
    let saved = store.get(&username_request).unwrap().expect("用户名阶段也应匹配 SSH 凭据");
    let username = to_git_credential(&username_request, saved).unwrap();
    assert_eq!(username.credtype(), CredentialType::USERNAME.bits() as i32);

    let saved = store.get(&key_request).unwrap().expect("下一轮仍应匹配同一私钥");
    let key = to_git_credential(&key_request, saved).unwrap();
    assert_eq!(key.credtype(), CredentialType::SSH_KEY.bits() as i32);
}

#[test]
fn system_git_success_does_not_mask_builtin_ssh_failure() {
    let error = ssh_credential_test_result(
        GitError::Message("failed to set hostkey preference".into()),
        Ok(()),
    ).unwrap_err().to_string();
    assert!(error.contains("failed to set hostkey preference"));
    assert!(error.contains("系统 Git/OpenSSH 复核成功"));
    assert!(error.contains("应用内推送和拉取仍无法使用"));
}

#[test]
fn ssh_connection_test_allows_username_exchange_but_not_key_retry() {
    let mut attempted = false;
    let credential = ssh_credential(CredentialScope::Host, "C:/keys/id_rsa");
    let username_request = request("ssh://example.com/repo.git", CredentialType::USERNAME);
    let username = credential_for_connection_test(
        &username_request, credential.clone(), &mut attempted,
    ).unwrap();
    assert_eq!(username.credtype(), CredentialType::USERNAME.bits() as i32);
    assert!(!attempted);

    let key_request = request("ssh://example.com/repo.git", CredentialType::SSH_KEY);
    let key = credential_for_connection_test(
        &key_request, credential.clone(), &mut attempted,
    ).unwrap();
    assert_eq!(key.credtype(), CredentialType::SSH_KEY.bits() as i32);
    assert!(attempted);
    assert!(credential_for_connection_test(&key_request, credential, &mut attempted).is_err());
}

#[test]
fn ssh_test_retains_both_backend_failures() {
    let error = ssh_credential_test_result(
        GitError::Message("内置连接失败".into()),
        Err(GitError::Message("系统认证失败".into())),
    ).unwrap_err().to_string();
    assert!(error.contains("内置连接失败"));
    assert!(error.contains("系统认证失败"));
}

#[test]
fn gitee_refresh_payload_json_roundtrip() {
    let payload = GiteeRefreshPayload {
        refresh_token: "rt-abc".to_string(),
        expires_at: 1_700_000_000,
    };
    let json = serde_json::to_string(&payload).unwrap();
    let parsed: GiteeRefreshPayload = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed, payload);
}

#[test]
fn gitee_refresh_keyring_service_names_record() {
    // 服务名必须带记录 id：不同 Gitee 凭据记录的续期材料互不串档。
    let service = gitee_refresh_keyring_service("rec-123");
    assert!(service.starts_with(KEYRING_SERVICE_PREFIX));
    assert!(service.contains(":gitee-refresh:rec-123"));
    assert_ne!(
        gitee_refresh_keyring_service("rec-123"),
        gitee_refresh_keyring_service("rec-456")
    );
}

#[test]
fn memory_store_update_secret_replaces_and_validates() {
    let store = MemoryCredentialStore::new();
    let req = request(
        "https://gitee.com/team/repo.git",
        CredentialType::USER_PASS_PLAINTEXT,
    );
    let record = store
        .save_record(&req, &https_credential(CredentialScope::Host, "old-token"))
        .unwrap();

    store.update_secret(&record.id, "new-token").unwrap();
    let updated = store.credential_for_record(&record.id).unwrap().unwrap();
    assert!(
        matches!(
            &updated,
            GitCredential::UserPass { secret, .. } if secret == "new-token"
        ),
        "update_secret 后凭据本体应返回新令牌"
    );

    // 不存在的记录：报错而非静默成功
    assert!(store.update_secret("missing-id", "x").is_err());
}

#[test]
fn system_git_ssh_command_uses_selected_key_and_strict_host_check() {
    let credential = ssh_credential(CredentialScope::Host, "C:/Users/me/.ssh/id_ed25519");
    let command = git_ssh_command_for_credential(&credential).unwrap();
    // 路径用单引号包裹（' 本身以 '\'' 转义），防止 $()、反引号等 shell 展开。
    assert!(command.contains("-i 'C:/Users/me/.ssh/id_ed25519'"));
    assert!(command.contains("IdentitiesOnly=yes"));
    assert!(command.contains("BatchMode=yes"));
    assert!(command.contains("StrictHostKeyChecking=yes"));
}

#[test]
fn system_git_ssh_command_escapes_single_quotes_in_key_path() {
    let credential = ssh_credential(CredentialScope::Host, "C:/odd'name/key");
    let command = git_ssh_command_for_credential(&credential).unwrap();
    // 单引号路径内的 ' 必须转义为 '\''，否则会提前闭合引号。
    assert!(command.contains("-i 'C:/odd'\\''name/key'"));
}

#[test]
fn http_and_https_remotes_get_scheme_distinct_host_keys() {
    // host_key 必须带协议：https 保存的凭据不能明文重放给同域 http。
    let https = remote_metadata("https://git.internal.example/team/repo.git").unwrap();
    let http = remote_metadata("http://git.internal.example/team/repo.git").unwrap();
    assert_eq!(https.host_key, "https://git.internal.example");
    assert_eq!(http.host_key, "http://git.internal.example");
    assert_ne!(https.host_key, http.host_key);
}
#[test]
fn klado_keyring_migration_preserves_existing_new_value_and_moves_legacy_value() {
    use keyring_core::api::CredentialStoreApi;

    let store = keyring_core::mock::Store::new().unwrap();
    let previous = store.build("khaslana.git.credential:fixture", "user", None).unwrap();
    let entry = store.build("klado.git.credential:fixture", "user", None).unwrap();
    previous.set_password("old fixture").unwrap();

    assert_eq!(super::read_migrated_password(&entry, &previous).unwrap().as_deref(), Some("old fixture"));
    assert_eq!(entry.get_password().unwrap(), "old fixture");
    assert!(matches!(previous.get_password(), Err(keyring_core::Error::NoEntry)));

    entry.set_password("new fixture").unwrap();
    previous.set_password("stale fixture").unwrap();
    assert_eq!(super::read_migrated_password(&entry, &previous).unwrap().as_deref(), Some("new fixture"));
}
