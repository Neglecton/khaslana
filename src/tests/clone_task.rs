use super::*;
use khaslana::OperationEvent;

#[gpui::test]
fn sha256_transport_clone_cancel_and_retry_isolate_late_events(cx: &mut gpui::TestAppContext) {
    use gpui::AppContext;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clone");
    let sentinel = path.join("external");
    cx.update(|cx| {
        let view = cx.new(RepositoryView::in_memory_for_test);
        view.update(cx, |view, cx| {
            let task = |id| CloneTask {
                id, path: path.clone(), url: String::new(), options: Default::default(),
                phase: ClonePhase::Running, cancelled: false, cancel_flag: Arc::default(),
                error: None, progress_message: String::new(), received_objects: 0, total_objects: 0,
            };
            view.clone_task = Some(task(1));
            view.cancel_clone();
            view.handle_clone_finished(1, Default::default(), cx);
            assert!(view.clone_task.is_none());
            assert!(view.tabs.is_empty());
            assert!(view.storage.load_recent_repos().unwrap().is_empty());
            view.clone_task = Some(task(2));
            view.handle_clone_failed(1, "old".into(), true, cx);
            view.handle_clone_finished(1, Default::default(), cx);
            assert_eq!(view.clone_task.as_ref().unwrap().id, 2);
            std::fs::create_dir(&path).unwrap();
            std::fs::write(&sentinel, "keep").unwrap();
            view.handle_clone_failed(2, "failed".into(), false, cx);
            view.handle_clone_finished(2, Default::default(), cx);
            view.retry_clone();
            assert_eq!(view.clone_task.as_ref().unwrap().phase, ClonePhase::Failed);
            view.dismiss_failed_clone();
            assert!(view.tabs.is_empty());
            assert_eq!(std::fs::read(&sentinel).unwrap(), b"keep");
        });
    });
}

#[test]
fn clone_progress_emitter_keeps_numbers_and_task_identity() {
    let (tx, rx) = async_channel::unbounded();
    let emitter = CloneProgressEmitter { tx, task_id: 7 };

    emitter.emit(OperationEvent::TransferProgress { received_objects: 3, total_objects: 10 });
    match rx.recv_blocking().unwrap() {
        UiEvent::CloneProgress { task_id, message, done, total } => {
            assert_eq!(task_id, 7);
            assert_eq!((done, total), (3, 10));
            // 文案与数字分离：译文含对象计数，业务不依赖译文反解析。
            let resolved = khaslana::ui_i18n::resolve(&message);
            assert!(resolved.contains("3/10"), "进度文案应含对象计数：{resolved}");
        }
        other => panic!("期望 CloneProgress，实际 {other:?}"),
    }

    // 阶段文案（检出/子模块）没有确定态数字，进度条回到空轨道。
    emitter.emit(OperationEvent::Progress("checkout".into()));
    match rx.recv_blocking().unwrap() {
        UiEvent::CloneProgress { task_id, done, total, .. } => {
            assert_eq!(task_id, 7);
            assert_eq!((done, total), (0, 0));
        }
        other => panic!("期望 CloneProgress，实际 {other:?}"),
    }
}
