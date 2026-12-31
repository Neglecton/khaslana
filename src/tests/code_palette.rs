use super::*;
use crate::DialogState;
use gpui::AppContext;
use khaslana::language::Language;
use khaslana::remote_workspace::RemoteLocation;
use khaslana::ui_i18n::{message_key, resolve_in, text_in, validate};
use khaslana::{BranchInfo, RemoteInfo, TagInfo};

fn branch(name: &str, kind: BranchKind) -> BranchInfo {
    BranchInfo {
        name: name.into(),
        kind,
        is_head: false,
        upstream: None,
        ahead: None,
        behind: None,
    }
}

#[test]
fn search_finds_settings_and_function_aliases_without_a_repository_or_index() {
    let entries = function_entries(None, false, None, true, None);
    let proxy = filter_entries(entries.clone(), "  PROXY  ");
    assert_eq!(proxy.len(), 1);
    assert_eq!(
        proxy[0].target,
        SearchTarget::Settings(SettingsCategory::Proxy)
    );
    assert_eq!(
        filter_entries(entries.clone(), "拣选")[0].target,
        SearchTarget::Feature(RepoTabId(0), messages::CHERRY_PICK_COMMIT.key, MainMode::History)
    );
    assert_eq!(
        filter_entries(entries, "MCP")[0].target,
        SearchTarget::AiSettings(AiSettingsTab::Mcp)
    );
}

#[test]
fn wiki_generation_search_targets_the_standalone_settings_page() {
    let entries = function_entries(None, false, None, false, None);
    for query in ["Wiki 生成设置", "章节拆分", "写作要求", "工具预算", "Chapter splitting", "Wiki prompts", "Generation budget"] {
        let results = filter_entries(entries.clone(), query);
        assert_eq!(results[0].target, SearchTarget::Settings(SettingsCategory::Wiki), "{query}");
        assert!(results[0].disabled_reason.is_none());
        assert!(!results.iter().any(|entry| entry.target == SearchTarget::Settings(SettingsCategory::Ai)));
    }
}

#[test]
fn ssh_search_opens_management_and_keeps_credential_search_separate() {
    let entries = function_entries(None, false, None, true, None);
    for query in ["SSH", "托管密钥", "主机信任", "指纹", "Ed25519", "known_hosts", "host fingerprint"] {
        let results = filter_entries(entries.clone(), query);
        assert_eq!(results[0].target, SearchTarget::Settings(SettingsCategory::Ssh), "{query}");
        assert!(results[0].disabled_reason.is_none());
    }
    assert_eq!(filter_entries(entries, "token")[0].target, SearchTarget::Settings(SettingsCategory::Credentials));
    for language in [Language::ZhCn, Language::En] {
        let keywords = text_in(language, messages::SETTINGS_SSH_KEYWORDS);
        assert!(keywords.contains("Ed25519") && keywords.contains("fingerprint"));
    }
}

#[test]
fn search_preserves_all_branches_and_disambiguates_repository_and_ref_kind() {
    let mut entries = Vec::new();
    let snapshot = RepositorySnapshot {
        branches: (0..120)
            .map(|index| branch(&format!("feature/{index}"), BranchKind::Local))
            .chain([branch("feature/1", BranchKind::Remote)])
            .collect(),
        tags: vec![TagInfo {
            name: "feature/1".into(),
        }],
        ..Default::default()
    };
    append_repository_entries(&mut entries, RepoTabId(1), "仓库甲", &snapshot);
    append_repository_entries(&mut entries, RepoTabId(2), "仓库乙", &snapshot);
    assert_eq!(filter_entries(entries.clone(), "feature").len(), 244);
    let results = filter_entries(entries, "feature/1 仓库乙 远端");
    assert_eq!(results.len(), 1);
    assert_eq!(
        results[0].target,
        SearchTarget::Branch(RepoTabId(2), "feature/1".into(), BranchKind::Remote)
    );
}

#[test]
fn exact_name_precedes_prefix_and_keyword_matches() {
    let entries = vec![
        SearchEntry::new(
            "设置",
            "仓库 main",
            "设置",
            "",
            SearchTarget::OpenRepository,
        ),
        SearchEntry::new(
            "main-feature",
            "",
            "本地分支",
            "",
            SearchTarget::CloneRepository,
        ),
        SearchEntry::new(
            "main",
            "",
            "本地分支",
            "",
            SearchTarget::Repository(RepoTabId(1)),
        ),
    ];
    let results = filter_entries(entries, "main");
    assert_eq!(
        results
            .iter()
            .map(|entry| entry.title.as_str())
            .collect::<Vec<_>>(),
        ["main", "main-feature", "设置"]
    );
}

#[test]
fn keyboard_navigation_skips_disabled_results_and_handles_empty_list() {
    let entries = function_entries(None, true, None, false, None);
    let available: Vec<_> = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.disabled_reason.is_none())
        .map(|(index, _)| index)
        .collect();
    for (position, index) in available.iter().enumerate() {
        assert_eq!(
            next_selection(&entries, Some(*index), true),
            available
                .get((position + 1).min(available.len() - 1))
                .copied()
        );
    }
    assert_eq!(next_selection(&[], None, true), None);
    assert_eq!(
        next_selection(&filter_entries(entries, "创建分支"), None, true),
        None
    );
}

#[test]
fn settings_remain_available_while_git_operations_are_busy() {
    let snapshot = RepositorySnapshot::default();
    let entries = function_entries(Some(RepoTabId(1)), true, Some(&snapshot), true, None);
    assert!(
        filter_entries(entries.clone(), "外观")[0]
            .disabled_reason
            .is_none()
    );
    assert!(
        filter_entries(entries.clone(), "工作区")[0]
            .disabled_reason
            .is_none()
    );
    assert_eq!(
        filter_entries(entries, "创建标签")[0].disabled_reason,
        Some(messages::AN_OPERATION_IS_IN_PROGRESS_PLEASE_WAIT)
    );
}

#[test]
fn empty_query_only_shows_settings_including_ai_settings() {
    let mut entries = function_entries(Some(RepoTabId(1)), false, None, true, None);
    append_repository_entries(
        &mut entries,
        RepoTabId(1),
        "仓库甲",
        &RepositorySnapshot {
            branches: vec![branch("main", BranchKind::Local)],
            ..Default::default()
        },
    );
    let results = filter_entries(entries, " \t ");
    assert!(!results.is_empty());
    assert!(results.iter().all(|entry| matches!(
        entry.target,
        SearchTarget::Settings(_) | SearchTarget::AiSettings(_)
    )));
    assert!(results.iter().any(|entry| matches!(entry.target, SearchTarget::AiSettings(_))));
}

#[test]
fn search_scope_defaults_to_current_and_scans_all_only_with_a_query() {
    let scope = SearchScope::default();
    assert!(scope.includes_repository(RepoTabId(1), Some(RepoTabId(1))));
    assert!(!scope.includes_repository(RepoTabId(2), Some(RepoTabId(1))));
    assert!(!scope.includes_repository(RepoTabId(1), None));
    assert!(!scope.scans_saved_repositories("main"));
    let scope = SearchScope::AllRepositories;
    assert!(scope.includes_repository(RepoTabId(2), Some(RepoTabId(1))));
    assert!(scope.scans_saved_repositories("main"));
    assert!(!scope.scans_saved_repositories(" \t "));
}

fn wiki_group(path: &str, count: usize) -> FileSymbolGroup {
    FileSymbolGroup {
        file_path: path.into(),
        module_slug: None,
        symbols: (0..count)
            .map(|i| khaslana::wiki::symbol_lens::FileSymbolLeaf {
                definition_id: i as i64,
                owner_id: None,
                qualified_name: format!("网络::Client::send{i}"),
                name: format!("send{i}"),
                label: "fn".into(),
                start_line: i as u32 + 1,
                end_line: i as u32 + 1,
                has_ai_note: false,
            })
            .collect(),
    }
}

#[test]
fn wiki_symbol_search_reuses_positive_and_negative_results_until_key_changes() {
    let mut cache = WikiSymbolCache::default();
    let tab = RepoTabId(1);
    let tree = [wiki_group("src/网络.rs", 2)];
    assert_eq!(cache.matches(tab, 1, " send1 ", &tree), &[(0, 1)]);
    // 同一代际传入空树作为探针，若重绘重新遍历就会丢掉上次的命中。
    assert_eq!(cache.matches(tab, 1, "SEND1", &[]), &[(0, 1)]);
    assert!(cache.matches(tab, 2, "send1", &[]).is_empty());
    assert!(cache.matches(tab, 2, "send1", &tree).is_empty());
    assert_eq!(cache.matches(RepoTabId(2), 2, "send1", &tree), &[(0, 1)]);
    assert_eq!(cache.matches(RepoTabId(2), 2, "send0", &tree), &[(0, 0)]);
}

#[test]
fn wiki_symbol_search_limits_hits_across_groups_and_scans_past_unmatched_files() {
    let mut cache = WikiSymbolCache::default();
    let tab = RepoTabId(1);
    let tree = [wiki_group("src/first.rs", 23), wiki_group("src/第二.rs", 3)];
    assert!(cache.matches(tab, 1, "  ", &tree).is_empty());
    assert_eq!(cache.matches(tab, 1, "第二.RS", &tree), &[(1, 0), (1, 1), (1, 2)]);
    let hits = cache.matches(tab, 1, "网络::CLIENT", &tree);
    assert_eq!(hits.len(), 24);
    assert_eq!(hits[0], (0, 0));
    assert_eq!(hits[23], (1, 0));
}

#[test]
fn remote_catalog_allows_only_supported_repository_commands() {
    let tab = RepoTabId(7);
    let snapshot = RepositorySnapshot {
        remotes: vec![RemoteInfo {
            name: "origin".into(),
            url: "ssh://host.invalid/repo".into(),
            credential_record_id: None,
        }],
        ..Default::default()
    };
    let remote = RemoteCommands::new(true, false, false, None, true, BranchBlockers::default());
    let entries = function_entries(Some(tab), false, Some(&snapshot), true, Some(&remote));
    let supported = [
        SearchTarget::Mode(tab, MainMode::Worktree),
        SearchTarget::Mode(tab, MainMode::History),
        SearchTarget::Pull(tab),
        SearchTarget::Push(tab),
        SearchTarget::Feature(tab, messages::COMMIT_CHANGES.key, MainMode::Worktree),
        SearchTarget::Feature(tab, messages::SWITCH_BRANCH.key, MainMode::Worktree),
        SearchTarget::Feature(tab, messages::REFRESH_REPOSITORY.key, MainMode::Worktree),
        SearchTarget::Feature(tab, messages::FETCH_REMOTE_UPDATES.key, MainMode::Worktree),
        SearchTarget::Feature(tab, messages::FILE_HISTORY.key, MainMode::Worktree),
    ];
    for target in &supported {
        assert!(entries.iter().any(|e| e.target == *target && e.disabled_reason.is_none()), "{target:?}");
    }
    for entry in &entries {
        let expected = match entry.target {
            SearchTarget::OpenRepository | SearchTarget::CloneRepository | SearchTarget::ConnectDevice => None,
            SearchTarget::Settings(SettingsCategory::Ai | SettingsCategory::Wiki | SettingsCategory::GitConfig | SettingsCategory::CodeIndex) => Some(workspace::UNSUPPORTED),
            SearchTarget::Settings(_) => None,
            _ if supported.contains(&entry.target) => None,
            _ => Some(workspace::UNSUPPORTED),
        };
        assert_eq!(entry.disabled_reason, expected, "{:?}", entry.target);
    }
    for query in ["reset", "amend", "cherry-pick", "rebase"] {
        let hits = filter_entries(entries.clone(), query);
        assert_eq!(next_selection(&hits, None, true), None, "{query}");
    }
    let local = function_entries(Some(tab), false, Some(&snapshot), true, None);
    let wiki = SearchTarget::Mode(tab, MainMode::Wiki);
    assert!(local.iter().any(|e| e.target == wiki && e.disabled_reason.is_none()));
    assert!(entries.iter().any(|e| e.target == wiki && e.disabled_reason == Some(workspace::UNSUPPORTED)));
    assert_eq!(SearchTarget::WikiPage(tab, "overview".into()).local_tab(), Some(tab));
    assert_eq!(SearchTarget::WikiSymbol(tab, "entry".into()).local_tab(), Some(tab));
    assert!(filter_entries(local, "cherry-pick").iter().any(|e| e.disabled_reason.is_none()));
}

#[test]
fn remote_shortcuts_follow_connection_and_write_guards() {
    use ShortcutAction::*;
    let online = RemoteCommands::new(true, false, false, None, true, BranchBlockers::default());
    let offline = RemoteCommands::new(false, true, false, None, true, BranchBlockers::default());
    for action in ShortcutAction::ALL {
        let (online_reason, offline_reason) = match action {
            OpenSettings | OpenCodeSearch => (None, None),
            Refresh | Fetch | Pull | Push | SwitchToWorktree | SwitchToHistory => (None, Some(workspace::OFFLINE)),
            _ => (Some(workspace::UNSUPPORTED), Some(workspace::UNSUPPORTED)),
        };
        assert_eq!(online.shortcut_reason(action), online_reason, "{action:?}");
        assert_eq!(offline.shortcut_reason(action), offline_reason, "{action:?}");
    }
    let busy = RemoteCommands::new(true, false, true, None, true, BranchBlockers::default());
    let conflict = RemoteCommands::new(true, false, false, Some(workspace::CONFLICT_HELP), true, BranchBlockers::default());
    let no_remote = RemoteCommands::new(true, false, false, None, false, BranchBlockers::default());
    for action in [Fetch, Pull, Push] {
        assert_eq!(busy.shortcut_reason(action), Some(workspace::BUSY));
        assert_eq!(conflict.shortcut_reason(action), Some(workspace::CONFLICT_HELP));
        assert_eq!(no_remote.shortcut_reason(action), Some(messages::THIS_REPOSITORY_HAS_NO_AVAILABLE_REMOTE));
    }
    assert_eq!(busy.shortcut_reason(Refresh), Some(workspace::BUSY));
    assert_eq!(busy.shortcut_reason(SwitchToHistory), None);
    assert_eq!(conflict.shortcut_reason(Refresh), None);
    assert_eq!(no_remote.shortcut_reason(Refresh), None);
}

#[test]
fn remote_shortcuts_and_commands_respect_individual_branch_blockers() {
    let tab = RepoTabId(7);
    let checkout = SearchTarget::Feature(tab, messages::SWITCH_BRANCH.key, MainMode::Worktree);
    let dirty = RemoteCommands::new(true, false, false, None, true, BranchBlockers {
        checkout: Some(workspace::DIRTY),
        pull: Some(workspace::DIRTY),
        push: None,
    });
    assert_eq!(dirty.function_reason(&checkout), Some(workspace::DIRTY));
    assert_eq!(dirty.function_reason(&SearchTarget::Pull(tab)), Some(workspace::DIRTY));
    assert_eq!(dirty.shortcut_reason(ShortcutAction::Pull), Some(workspace::DIRTY));
    assert_eq!(dirty.shortcut_reason(ShortcutAction::Fetch), None);
    assert_eq!(dirty.function_reason(&SearchTarget::Push(tab)), None);
    let limited = RemoteCommands::new(true, false, false, None, true, BranchBlockers {
        checkout: Some(NO_CHECKOUT_TARGET),
        pull: Some(workspace::UNSUPPORTED),
        push: Some(workspace::UNSUPPORTED),
    });
    assert_eq!(limited.function_reason(&checkout), Some(NO_CHECKOUT_TARGET));
    assert_eq!(limited.shortcut_reason(ShortcutAction::Fetch), None);
    assert_eq!(limited.shortcut_reason(ShortcutAction::Pull), Some(workspace::UNSUPPORTED));
    assert_eq!(limited.function_reason(&SearchTarget::Push(tab)), Some(workspace::UNSUPPORTED));
}

#[gpui::test]
fn device_dialog_and_host_verification_block_background_actions_even_without_a_remote_tab(
    cx: &mut gpui::TestAppContext,
) {
    cx.update(|cx| {
        let entity = cx.new(RepositoryView::in_memory_for_test);
        crate::register_shortcut_listeners(cx, entity.downgrade());
        for local in [false, true] {
            if local {
                entity.update(cx, |view, _| view.ensure_tab_for_path(PathBuf::from("D:/repos/local-only")));
            }
            for dialog in [DialogState::RemoteDevice, DialogState::VerifySshHost { challenge_id: 1 }] {
                entity.update(cx, |view, _| view.active_dialog = Some(dialog.clone()));
                cx.dispatch_action(&crate::ShortcutOpenSettings);
                cx.dispatch_action(&crate::ShortcutSwitchToHistory);
                cx.dispatch_action(&crate::ShortcutOpenSubmodule);
                cx.dispatch_action(&crate::RunWorkflowShortcut {
                    file: "local.json5".into(),
                    background: true,
                });
                entity.update(cx, |view, cx| {
                    assert_eq!(view.active_dialog, Some(dialog));
                    assert!(view.settings_center.is_none());
                    assert_eq!(view.main_mode, MainMode::Worktree);
                    assert!(view.feedbacks.is_empty());
                    view.active_dialog = None;
                    assert!(view.allow_workspace_shortcut(ShortcutAction::SwitchToWorkflow, cx));
                });
            }
        }
    });
}

#[gpui::test]
fn offline_palette_ignores_stale_remote_snapshot_and_keeps_local_switches(
    cx: &mut gpui::TestAppContext,
) {
    cx.update(|cx| {
        let entity = cx.new(RepositoryView::in_memory_for_test);
        crate::register_shortcut_listeners(cx, entity.downgrade());
        entity.update(cx, |view, cx| {
            let local = view.ensure_tab_for_path(PathBuf::from("D:/repos/local-only"));
            let remote = view.ensure_remote_tab(RemoteLocation {
                device_id: "device".into(),
                root: "D:/repos/local-only".into(),
            });
            view.snapshot = Some(RepositorySnapshot {
                branches: vec![branch("private-branch-on-device", BranchKind::Local)],
                ..Default::default()
            });
            assert!(view.repo_path.is_none());
            view.open_wiki_from_file("src/lib.rs".into(), None);
            assert_eq!(view.main_mode, MainMode::Worktree);
            assert!(view.wiki.pending_reverse_lookup.is_none());
            view.code_palette_search.set_value("private-branch-on-device");
            assert!(view.app_search_entries().is_empty());
            view.code_palette_search.set_value("local-only");
            let entries = view.app_search_entries();
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].target, SearchTarget::Repository(local));
            assert!(entries[0].disabled_reason.is_none());
            view.code_palette_search.set_value(text(workspace::CONNECT_DEVICE));
            assert!(view.app_search_entries().iter().any(|entry| {
                entry.target == SearchTarget::ConnectDevice && entry.disabled_reason.is_none()
            }));
            view.code_palette_search.set_value(text(messages::PUSH));
            assert!(view.app_search_entries().iter().any(|entry| {
                entry.target == SearchTarget::Push(remote) && entry.disabled_reason == Some(workspace::OFFLINE)
            }));
            for (action, reason) in [
                (ShortcutAction::Push, workspace::OFFLINE),
                (ShortcutAction::SwitchToWorkflow, workspace::UNSUPPORTED),
            ] {
                assert!(!view.allow_workspace_shortcut(action, cx));
                let warning = &view.feedbacks.back().unwrap().message;
                assert_eq!(message_key(warning).as_deref(), Some(reason.key));
                for language in [Language::ZhCn, Language::En] {
                    assert_eq!(resolve_in(language, warning), text_in(language, reason));
                }
            }
            assert_eq!(view.active_tab_id(), Some(remote));
            assert!(view.repository_load_queue.is_empty());
            view.feedbacks.clear();
        });
        for background in [true, false] {
            cx.dispatch_action(&crate::RunWorkflowShortcut { file: "local.json5".into(), background });
        }
        let view = entity.read(cx);
        assert_eq!(view.feedbacks.len(), 2);
        for warning in &view.feedbacks {
            assert_eq!(message_key(&warning.message).as_deref(), Some(workspace::UNSUPPORTED.key));
        }
        assert_eq!(view.main_mode, MainMode::Worktree);
    });
}

#[test]
fn remote_palette_resources_are_bilingual_and_have_distinct_keys() {
    validate(&[
        CONNECT_DESCRIPTION,
        NO_CHECKOUT_TARGET,
        REMOTE_WORKTREE_KEYWORDS,
        REMOTE_HISTORY_DESCRIPTION,
        REMOTE_SEARCH_HINT,
        LOCAL_REPOSITORIES,
        LOCAL_SWITCH_ONLY,
    ]).unwrap();
    let entries = function_entries(None, false, None, false, None);
    assert!(filter_entries(entries, "ssh").iter().any(|entry| {
        entry.target == SearchTarget::ConnectDevice && entry.disabled_reason.is_none()
    }));
}

#[test]
fn wiki_project_targets_route_to_entry_check_and_preserve_local_tab() {
    use crate::wiki_view::WikiEnterTarget;
    let tab = RepoTabId(7);
    let file = SearchTarget::WikiFile(tab, "docs/README.md".into());
    assert_eq!(file.local_tab(), Some(tab));
    assert!(matches!(file.wiki_entry(), Some((id, WikiEnterTarget::File(path))) if id == tab && path == "docs/README.md"));
    assert!(matches!(SearchTarget::WikiPage(tab, "intro".into()).wiki_entry(), Some((_, WikiEnterTarget::Page(slug))) if slug == "intro"));
    assert!(matches!(SearchTarget::WikiSymbol(tab, "Client::run".into()).wiki_entry(), Some((_, WikiEnterTarget::Symbol(qn))) if qn == "Client::run"));
    assert!(matches!(SearchTarget::Mode(tab, MainMode::Wiki).wiki_entry(), Some((_, WikiEnterTarget::Home))));
    assert!(SearchTarget::Mode(tab, MainMode::History).wiki_entry().is_none());
    assert!(SearchTarget::Repository(tab).wiki_entry().is_none());
}
