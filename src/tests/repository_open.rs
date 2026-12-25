use std::fs;
use std::path::Path;
use std::sync::Arc;

use git2::{ObjectFormat, Repository, RepositoryInitOptions};
use gpui::AppContext;
use khaslana::language::Language;
use khaslana::types::domain_ui_resources as messages;
use khaslana::ui_i18n::{message_key, resolve_in};
use tempfile::TempDir;

use crate::repository_operations::feedback_messages;
use crate::{DialogState, MAX_CONCURRENT_REPO_LOADS, RepositoryView, UiEvent};

#[path = "git/cli.rs"]
mod cli;

impl RepositoryView {
    pub(crate) fn in_memory_for_test(cx: &mut gpui::Context<Self>) -> Self {
        let storage = Arc::new(khaslana::AppStorage::open_in_memory().unwrap());
        Self::from_storage(cx, (storage, None, None), Default::default())
    }
}

fn init(path: &Path, format: ObjectFormat, bare: bool) {
    let mut options = RepositoryInitOptions::new();
    options
        .initial_head("main")
        .external_template(false)
        .object_format(format)
        .bare(bare);
    let repo = Repository::init_opts(path, &options).unwrap();
    assert_eq!(repo.object_format(), format);
    assert_eq!(repo.is_bare(), bare);
}

#[gpui::test]
fn sha256_core_open_actions_preserve_errors_before_recording_a_worktree(
    cx: &mut gpui::TestAppContext,
) {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    let previous = root.join("previous");
    init(&previous, ObjectFormat::Sha1, false);
    #[cfg(not(windows))]
    let ordinary = root.join("ordinary");
    #[cfg(not(windows))]
    fs::create_dir(&ordinary).unwrap();
    #[cfg(not(windows))]
    let mut samples = vec![(ordinary, feedback_messages::NOT_REPOSITORY)];
    #[cfg(windows)]
    let mut samples = Vec::new();
    for format in [ObjectFormat::Sha1, ObjectFormat::Sha256] {
        let bare = root.join(format!("bare-{}", format.str()));
        init(&bare, format, true);
        samples.push((bare, messages::A_BARE_REPOSITORY_HAS_NO_WORKING_TREE));
        let conflict = root.join(format!("conflict-{}", format.str()));
        init(&conflict, format, false);
        let config = conflict.join(".git/config");
        let original = fs::read_to_string(&config).unwrap();
        fs::write(
            config,
            format!("[extensions]\nobjectformat=unknown\n{original}"),
        )
        .unwrap();
        samples.push((conflict, messages::INCONSISTENT_OBJECT_FORMAT));
        let invalid = root.join(format!("invalid-{}", format.str()));
        cli::tag_head(&invalid, format.str());
        samples.push((invalid, messages::INVALID_HEAD_REFERENCE));
        #[cfg(windows)]
        for work in cli::long_metadata(&root.join(format.str()), format.str()) {
            samples.push((work, messages::REPOSITORY_PATH_TOO_LONG));
        }
    }
    #[cfg(windows)]
    for length in [163, 186] {
        let short = root.join("short");
        init(&short, ObjectFormat::Sha1, false);
        let length = length - cli::windows_path_length(root) - 1;
        let long = root.join("长".repeat(length));
        fs::rename(&short, &long).unwrap();
        samples.push((long, messages::REPOSITORY_PATH_TOO_LONG));
    }
    let mut failures = Vec::new();
    cx.update(|cx| {
        for (path, expected) in &samples {
            let storage = Arc::new(khaslana::AppStorage::open_in_memory().unwrap());
            let entity = cx.new(|cx| {
                RepositoryView::from_storage(cx, (storage.clone(), None, None), Default::default())
            });
            entity.update(cx, |view, cx| {
                // 让成功的请求停留在真实加载队列，等待断言标签、会话和请求身份。
                view.active_repository_loads = MAX_CONCURRENT_REPO_LOADS;
                let old_tab = view.ensure_tab_for_path(previous.clone());
                storage.upsert_recent_repo(&previous).unwrap();
                let recents = storage.load_recent_repos().unwrap();
                let session = storage.load_session_state().unwrap();
                assert_eq!(
                    session.as_ref().unwrap().active_repo_path.as_ref(),
                    Some(&previous)
                );
                view.open_repo(path.clone(), cx);
                let key = view.last_error.as_deref().and_then(message_key);
                let persisted = storage.load_recent_repos().unwrap() != recents;
                let changed_session = storage.load_session_state().unwrap() != session;
                if key.as_deref() != Some(expected.key)
                    || persisted
                    || changed_session
                    || view.tabs.len() != 1
                    || view.active_tab != Some(old_tab)
                    || !view.repository_load_queue.is_empty()
                {
                    failures.push((
                        path.clone(),
                        key,
                        persisted,
                        changed_session,
                        view.tabs.len(),
                        view.repository_load_queue.len(),
                    ));
                    return;
                }
                assert_eq!(
                    message_key(&view.status).as_deref(),
                    Some(feedback_messages::OPEN_FAILED.key)
                );
                let error = view.last_error.as_deref().unwrap();
                assert_eq!(view.feedbacks.len(), 1);
                assert_eq!(view.feedbacks[0].message, error);
                assert!(matches!(view.feedbacks[0].kind, crate::AppToastKind::Error));
                for language in [Language::ZhCn, Language::En] {
                    let rendered = resolve_in(language, error);
                    if expected.key == messages::REPOSITORY_PATH_TOO_LONG.key {
                        let raw = Repository::open(path).err().unwrap();
                        assert!(rendered.contains(raw.message()));
                        assert!(rendered.contains(if language == Language::ZhCn {
                            "缩短"
                        } else {
                            "Shorten"
                        }));
                    } else {
                        assert_eq!(rendered, khaslana::ui_i18n::text_in(language, *expected));
                    }
                }
            });
        }
    });
    assert!(failures.is_empty(), "{failures:?}");
}

#[cfg(windows)]
#[gpui::test]
fn folder_selection_initializes_empty_directory_and_opens_repository(
    cx: &mut gpui::TestAppContext,
) {
    for format in [ObjectFormat::Sha1, ObjectFormat::Sha256] {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("new-repository");
        fs::create_dir(&path).unwrap();
        fs::write(path.join("keep.txt"), "preserve").unwrap();
        let storage = Arc::new(khaslana::AppStorage::open_in_memory().unwrap());

        cx.update(|cx| {
            let entity = cx.new(|cx| {
                RepositoryView::from_storage(cx, (storage.clone(), None, None), Default::default())
            });
            entity.update(cx, |view, cx| {
                view.handle_ui_event(
                    UiEvent::OpenRepositoryFolderSelected {
                        path: Some(path.clone()),
                    },
                    cx,
                );

                let next_directory_event = |view: &RepositoryView| loop {
                    match view.rx.try_recv() {
                        Ok(event @ UiEvent::DirectoryChecked(_)) => break event,
                        Ok(UiEvent::BackgroundTaskPanicked { message }) => panic!("{message}"),
                        Ok(_) => {}
                        Err(_) => std::thread::sleep(std::time::Duration::from_millis(1)),
                    }
                };

                view.handle_ui_event(next_directory_event(view), cx);
                let request_id = match view.active_dialog {
                    Some(DialogState::ConfirmInitDirectory { request_id, path: ref dialog_path }) => {
                        assert_eq!(dialog_path, &path);
                        request_id
                    }
                    ref other => panic!("expected initialization dialog, got {other:?}"),
                };
                assert!(!path.join(".git").exists());
                assert!(view.tabs.is_empty());
                assert!(storage.load_recent_repos().unwrap().is_empty());

                view.directory_requests.select_init_format(request_id, format);
                view.confirm_init_directory(request_id);
                view.handle_ui_event(next_directory_event(view), cx);

                let repo = Repository::open(&path).unwrap();
                assert_eq!(repo.object_format(), format);
                assert_eq!(fs::read_to_string(path.join("keep.txt")).unwrap(), "preserve");
                assert!(view.tabs.iter().any(|tab| tab.path_key().as_deref()
                    == Some(&crate::normalize_repo_path(&path))));
                assert_eq!(view.active_tab, view.tabs.last().map(|tab| tab.id));
                let recents = storage.load_recent_repos().unwrap();
                assert_eq!(recents.len(), 1);
                // Windows 临时目录可能使用 8.3 短名，Git 返回的是展开后的路径。
                assert_eq!(recents[0].0.canonicalize().unwrap(), path.canonicalize().unwrap());
            });
        });
    }
}

#[cfg(windows)]
#[gpui::test]
fn folder_selection_cancel_keeps_directory_uninitialized(
    cx: &mut gpui::TestAppContext,
) {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("cancelled-repository");
    fs::create_dir(&path).unwrap();
    let storage = Arc::new(khaslana::AppStorage::open_in_memory().unwrap());

    cx.update(|cx| {
        let entity = cx.new(|cx| {
            RepositoryView::from_storage(cx, (storage.clone(), None, None), Default::default())
        });
        entity.update(cx, |view, cx| {
            view.handle_ui_event(
                UiEvent::OpenRepositoryFolderSelected {
                    path: Some(path.clone()),
                },
                cx,
            );
            let checked = loop {
                match view.rx.try_recv() {
                    Ok(event @ UiEvent::DirectoryChecked(_)) => break event,
                    Ok(UiEvent::BackgroundTaskPanicked { message }) => panic!("{message}"),
                    Ok(_) => {}
                    Err(_) => std::thread::sleep(std::time::Duration::from_millis(1)),
                }
            };
            view.handle_ui_event(checked, cx);
            assert!(matches!(view.active_dialog, Some(DialogState::ConfirmInitDirectory { .. })));
            view.close_dialog();
            assert!(view.active_dialog.is_none());
            assert!(!path.join(".git").exists());
            assert!(view.tabs.is_empty());
            assert!(storage.load_recent_repos().unwrap().is_empty());
        });
    });
}

#[gpui::test]
fn sha256_core_open_restore_skips_tag_head_and_keeps_detached_commit(
    cx: &mut gpui::TestAppContext,
) {
    let mut failures = Vec::new();
    for format in ["sha1", "sha256"] {
        let dir = TempDir::new().unwrap();
        let invalid = dir.path().join("invalid");
        let detached = dir.path().join("detached");
        let oid = cli::tag_head(&invalid, format);
        cli::git(&invalid, &["worktree", "add", "--detach", detached.to_str().unwrap(), &oid]);
        let storage = Arc::new(khaslana::AppStorage::open_in_memory().unwrap());
        storage.save_session_state(&crate::SessionState {
            repo_paths: vec![invalid.clone(), detached.clone()],
            active_repo_path: Some(invalid.clone()),
        }).unwrap();
        cx.update(|cx| {
            let view = cx.new(|cx| {
                RepositoryView::from_storage(cx, (storage.clone(), None, None), Default::default())
            });
            view.update(cx, |view, _| {
                view.active_repository_loads = MAX_CONCURRENT_REPO_LOADS;
                view.restore_session();
                let session = storage.load_session_state().unwrap().unwrap();
                let queued: Vec<_> = view.repository_load_queue.iter().map(|r| &r.path).collect();
                if view.tabs.len() != 1 || queued != [&detached]
                    || view.repo_path.as_ref() != Some(&detached)
                    || session.repo_paths != [detached.clone()]
                    || session.active_repo_path.as_ref() != Some(&detached)
                {
                    failures.push((format, view.tabs.len(), queued.len(), session.repo_paths));
                }
                assert!(storage.load_recent_repos().unwrap().is_empty());
            });
        });
        assert_eq!(cli::git(&invalid, &["symbolic-ref", "HEAD"]).trim(), "refs/tags/frozen");
        assert_eq!(cli::git(&detached, &["rev-parse", "HEAD"]).trim(), oid);
    }
    assert!(failures.is_empty(), "{failures:?}");
}

#[gpui::test]
fn sha256_core_open_queued_failure_belongs_to_its_load(cx: &mut gpui::TestAppContext) {
    use std::time::{Duration, Instant};

    for format in [ObjectFormat::Sha1, ObjectFormat::Sha256] {
        let dir = TempDir::new().unwrap();
        let work = dir.path().join("work");
        init(&work, format, false);
        let storage = Arc::new(khaslana::AppStorage::open_in_memory().unwrap());
        cx.update(|cx| {
            let entity = cx.new(|cx| RepositoryView::from_storage(cx, (storage, None, None), Default::default()));
            entity.update(cx, |view, cx| {
                // 模拟预检成功后、任务出队前配置发生变化。保留真实执行器和结果队列。
                view.active_repository_loads = MAX_CONCURRENT_REPO_LOADS;
                view.open_repo(work.clone(), cx);
                let tab = view.active_tab.unwrap();
                let first = view.repository_load_id;
                let config = work.join(".git/config");
                let valid = fs::read_to_string(&config).unwrap();
                fs::write(&config, format!("[extensions]\nobjectformat=unknown\n{valid}")).unwrap();
                view.active_repository_loads = 0;
                view.start_queued_repository_loads();
                let events = |view: &RepositoryView, expected| {
                    let start = Instant::now();
                    let mut pending = Vec::new();
                    loop {
                        assert!(start.elapsed() < Duration::from_secs(10), "加载没有收尾");
                        let Ok(event) = view.rx.try_recv() else {
                            std::thread::sleep(Duration::from_millis(1));
                            continue;
                        };
                        if let UiEvent::BackgroundTaskPanicked { message } = &event {
                            panic!("{message}");
                        }
                        let finished = matches!(event, UiEvent::RepositoryLoadFinished { tab_id, load_id } if tab_id == tab && load_id == expected);
                        pending.push(event);
                        if finished {
                            return pending;
                        }
                    }
                };
                let stale = events(view, first);
                view.refresh();
                let current = view.repository_load_id;
                assert_ne!(first, current);
                let status = view.status.clone();
                for event in stale {
                    view.handle_ui_event(event, cx);
                }
                assert!(view.busy);
                assert!(view.last_error.is_none());
                assert_eq!(view.status, status);
                assert!(view.feedbacks.is_empty());
                assert_eq!(view.active_repository_loads, 1);
                for event in events(view, current) {
                    view.handle_ui_event(event, cx);
                }
                assert!(!view.busy);
                assert_eq!(view.active_repository_loads, 0);
                let error = view.last_error.as_deref().unwrap();
                assert_eq!(message_key(error).as_deref(), Some(messages::INCONSISTENT_OBJECT_FORMAT.key));
                assert_eq!(view.feedbacks.len(), 1);
                assert_eq!(view.feedbacks[0].message, error);
                assert!(view.snapshot.is_none());
            });
        });
    }
}

#[gpui::test]
fn sha256_core_open_retry_and_restore_record_only_real_worktrees(cx: &mut gpui::TestAppContext) {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    for format in [ObjectFormat::Sha1, ObjectFormat::Sha256] {
        let work = root.join(format!("work-{}", format.str()));
        init(&work, format, false);
        let bare = root.join(format!("bare-{}", format.str()));
        init(&bare, format, true);
        let config = work.join(".git/config");
        let valid = fs::read_to_string(&config).unwrap();
        let storage = Arc::new(khaslana::AppStorage::open_in_memory().unwrap());
        cx.update(|cx| {
            let view = cx.new(|cx| {
                RepositoryView::from_storage(cx, (storage.clone(), None, None), Default::default())
            });
            view.update(cx, |view, cx| {
                view.active_repository_loads = MAX_CONCURRENT_REPO_LOADS;
                fs::write(
                    &config,
                    format!("[extensions]\nobjectformat=unknown\n{valid}"),
                )
                .unwrap();
                view.open_repo(work.clone(), cx);
                assert!(view.tabs.is_empty());
                assert!(storage.load_session_state().unwrap().is_none());
                assert!(storage.load_recent_repos().unwrap().is_empty());
                fs::write(&config, &valid).unwrap();
                view.open_repo(work.clone(), cx);
                assert!(view.last_error.is_none());
                assert_eq!(view.tabs.len(), 1);
                assert_eq!(view.repository_load_queue.len(), 1);
                assert_eq!(view.repository_load_queue[0].path, work);
                assert_eq!(
                    view.repository_load_queue[0].tab_id,
                    view.active_tab.unwrap()
                );
                let recents = storage.load_recent_repos().unwrap();
                assert_eq!(recents.len(), 1);
                assert_eq!(recents[0].0, work);
                let session = storage.load_session_state().unwrap().unwrap();
                assert_eq!(session.repo_paths, [work.clone()]);
                assert_eq!(session.active_repo_path.as_ref(), Some(&work));
                // 旧会话可能已经记入裸仓库。恢复时须复用打开守卫，不能重新排队或保存它。
                storage
                    .save_session_state(&crate::SessionState {
                        repo_paths: vec![work.clone(), bare.clone()],
                        active_repo_path: Some(bare.clone()),
                    })
                    .unwrap();
                let restored = cx.new(|cx| {
                    RepositoryView::from_storage(
                        cx,
                        (storage.clone(), None, None),
                        Default::default(),
                    )
                });
                restored.update(cx, |restored, _| {
                    restored.active_repository_loads = MAX_CONCURRENT_REPO_LOADS;
                    restored.restore_session();
                    assert_eq!(restored.tabs.len(), 1);
                    assert_eq!(restored.repo_path.as_ref(), Some(&work));
                    assert_eq!(restored.repository_load_queue.len(), 1);
                    assert_eq!(restored.repository_load_queue[0].path, work);
                    assert_eq!(storage.load_session_state().unwrap().unwrap(), session);
                    assert_eq!(storage.load_recent_repos().unwrap(), recents);
                });
            });
        });
    }
}
