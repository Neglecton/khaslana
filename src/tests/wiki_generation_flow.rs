//! 从目标提交和临时设置库出发，走桌面应用实际使用的规划、发布、正文生成链路。
use super::*;
use khaslana::code_index::{IndexAvailability, ensure_wiki_index};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::time::Instant;

#[path = "wiki_generation_flow/review.rs"]
mod review_flow;

fn reply(listener: &TcpListener, make: impl FnOnce(&Value) -> Value) {
    reply_with_finish(listener, None, make);
}

fn reply_with_finish(listener: &TcpListener, finish: Option<&str>, make: impl FnOnce(&Value) -> Value) {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => panic!("{e}"),
        }
    };
    stream.set_nonblocking(false).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut input = BufReader::new(&stream);
    let mut size = 0;
    for line in input.by_ref().lines() {
        let line = line.unwrap();
        if line.is_empty() { break; }
        if let Some((k, v)) = line.split_once(':') && k.eq_ignore_ascii_case("content-length") {
            size = v.trim().parse().unwrap();
        }
    }
    let mut bytes = vec![0; size];
    input.read_exact(&mut bytes).unwrap();
    let request: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(!request.to_string().contains("UNCOMMITTED"));
    let answer = make(&request);
    let finish = finish.unwrap_or(if answer.get("tool_calls").is_some() { "tool_calls" } else { "stop" });
    let delta = json!({"choices":[{"delta":answer,"finish_reason":finish}]});
    let sse = format!("data: {delta}\n\ndata: [DONE]\n\n");
    write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}", sse.len()).unwrap();
}

fn reply_to_plan(listener: &TcpListener, path: &str, instructions: &str, plan: Value) {
    reply(listener, |body| {
        let task: Value = serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
        assert_eq!(task["instructions"], instructions);
        assert!(body["tools"].as_array().unwrap().iter().any(|v| v["function"]["name"] == "read_lines"));
        let arguments = json!({"path": path, "start": 1, "end": 1});
        json!({"tool_calls":[{"index":0, "id":"entry", "type":"function",
            "function":{"name":"read_lines", "arguments":arguments.to_string()}}]})
    });
    reply(listener, |body| {
        assert!(body["messages"].as_array().unwrap().iter().any(|v| v["role"] == "tool" && v["tool_call_id"] == "entry"));
        json!({"content":"Found the entry point."})
    });
    reply(listener, |body| {
        assert!(body["tools"].as_array().is_none_or(Vec::is_empty));
        json!({"content":plan.to_string()})
    });
}

fn planning_repo(dir: &Path) -> (PathBuf, Arc<khaslana::AppStorage>, WikiLoadedPayload) {
    let path = dir.join("repo");
    let data = dir.join("data");
    let repo = git2::Repository::init(&path).unwrap();
    let sig = git2::Signature::now("Test", "wiki@example.invalid").unwrap();
    let mut tree = repo.treebuilder(None).unwrap();
    tree.insert("main.rs", repo.blob(b"fn main() { Menu::new(); }\n").unwrap(), 0o100644).unwrap();
    let tree = repo.find_tree(tree.write().unwrap()).unwrap();
    let oid = repo.commit(Some("HEAD"), &sig, &sig, "fixture", &tree, &[]).unwrap().to_string();
    let storage = Arc::new(khaslana::AppStorage::open(data.join("app.sqlite3")).unwrap());
    ensure_wiki_index(&data, &path, &oid, true, &AtomicBool::new(false), &mut |_| {}).unwrap();
    let snapshot = WikiSnapshot::existing(&data, &path, &oid).unwrap();
    let workspace = khaslana::wiki::workspace::load_existing_workspace(&path, &data, false, WikiHead::read(&path).unwrap(), snapshot).unwrap();
    (path, storage, workspace)
}

fn install_fixture(view: &mut RepositoryView, cx: &mut Context<RepositoryView>, fixture: (PathBuf, Arc<khaslana::AppStorage>, WikiLoadedPayload)) {
    let (path, storage, workspace) = fixture;
    view.storage = storage;
    let tab_id = view.ensure_tab_for_path(path);
    view.main_mode = MainMode::Wiki;
    view.wiki.loading = true;
    view.handle_ui_event(UiEvent::WikiLoaded { tab_id, repo_key: view.active_wiki_repo_key().unwrap(),
        generation: view.wiki.load_generation, payload: Box::new(workspace) }, cx);
    view.open_plan_settings();
}

fn wait_for_plan(view: &mut RepositoryView, cx: &mut Context<RepositoryView>) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while view.active_wiki_job().is_some() || view.wiki.loading {
        view.drain_pending_events(cx);
        assert!(Instant::now() < deadline, "Wiki job did not finish");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[gpui::test]
fn first_save_then_preview_and_apply_without_reopening_wiki(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = planning_repo(dir.path());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let settings = AiProviderSettings { enabled: true, api_key: "local-test".into(), model: "local".into(),
        base_url: format!("http://{}", listener.local_addr().unwrap()), request_timeout_secs: 5, ..Default::default() };
    cx.update(|cx| {
        gpui_kit::init(cx);
        let entity = cx.new(RepositoryView::in_memory_for_test);
        entity.update(cx, |view, cx| {
            install_fixture(view, cx, fixture);
            let config = PlanConfig { instructions: "按客户端菜单分组".into(), roots: vec!["main.rs".into()],
                depth: 3, include_tests: true, ..Default::default() };
            view.save_wiki_plan_config(config.clone());
            assert!(view.active_wiki_job().is_some());
            wait_for_plan(view, cx);
            assert_eq!(view.wiki.plan_config, config, "{:?}", view.wiki.error);
            assert!(view.wiki.ready_to_write() && view.wiki.knowledge.open);
            assert!(view.wiki.pages.is_empty() && view.wiki.catalog.nodes.is_empty());
            assert!(view.wiki.revision.as_ref().unwrap().data_version.is_some());
            assert!(view.active_dialog.is_none());
            assert!(view.wiki.knowledge.saved && view.wiki.knowledge.error.is_none());
            let saved_version = view.wiki.revision.clone();
            let invalid = PlanConfig { roots: vec!["missing-dir".into()], ..config.clone() };
            view.save_wiki_plan_config(invalid);
            wait_for_plan(view, cx);
            assert!(view.wiki.knowledge.error.is_some() && !view.wiki.knowledge.preview_failed);
            assert_eq!(view.wiki.plan_config, config);
            assert_eq!(view.wiki.revision, saved_version);
            view.ai_settings = settings;
            view.ai_settings.enabled = false;
            view.request_wiki_plan(config.clone());
            assert!(view.active_wiki_job().is_none() && view.active_dialog.is_none());
            assert_eq!(view.wiki.error.as_deref().and_then(khaslana::ui_i18n::message_key).as_deref(),
                Some(khaslana::types::domain_ui_resources::WIKI_AI_NOT_CONFIGURED.key));
            view.ai_settings.enabled = true;
            let server = std::thread::spawn(move || reply_to_plan(&listener, "main.rs", "按客户端菜单分组",
                json!({"strategy":"menu", "reason":"按客户端入口组织",
                    "items":[{"title":"菜单", "files":["main.rs"], "template":"screen"}]})));
            view.request_wiki_plan(config.clone());
            assert!(view.active_dialog.is_none());
            assert!(view.active_wiki_job().is_some_and(|job| job.kind == WikiJobKind::Plan));
            wait_for_plan(view, cx);
            assert!(view.wiki.plan_preview.is_some(), "{:?}", view.wiki.error);
            server.join().unwrap();
            assert!(view.wiki.catalog.nodes.is_empty());
            view.ai_settings.model = "different-model".into();
            view.apply_wiki_plan(false);
            assert!(view.active_wiki_job().is_none() && view.wiki.plan_preview.is_some());
            assert_eq!(view.wiki.error.as_deref().and_then(khaslana::ui_i18n::message_key).as_deref(), Some(EXPIRED.key));
            view.ai_settings.model = "local".into();
            view.apply_wiki_plan(false);
            wait_for_plan(view, cx);
            assert_eq!(view.wiki.catalog.strategy, "menu", "{:?}", view.wiki.error);
            assert_eq!(view.wiki.plan_config, config);
            assert!(view.wiki.plan_preview.is_none() && !view.wiki.knowledge.open);
        });
    });
}

#[gpui::test]
fn chapter_split_previews_only_new_children_then_generates_pages_independently(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = planning_repo(dir.path());
    let path = fixture.0.clone();
    let data = dir.path().join("data");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let settings = AiProviderSettings { enabled: true, api_key: "local-test".into(), model: "local".into(),
        base_url: format!("http://{}", listener.local_addr().unwrap()), request_timeout_secs: 5, ..Default::default() };
    cx.update(|cx| {
        gpui_kit::init(cx);
        let entity = cx.new(RepositoryView::in_memory_for_test);
        entity.update(cx, |view, cx| {
            install_fixture(view, cx, fixture);
            view.ai_settings = settings;
            let server = std::thread::spawn(move || {
                reply_to_plan(&listener, "main.rs", "", json!({"strategy":"domain","items":[
                    {"title":"Wiki","files":["main.rs"]}, {"title":"Unrelated page","files":["main.rs"]}]}));
                reply(&listener, |_| json!({"content":"{\"items\":[]}"}));
                reply(&listener, |_| json!({"content":"ORIGINAL_BODY [main](klado-src://main.rs#L1)"}));
                listener
            });
            view.request_wiki_plan(PlanConfig::default());
            wait_for_plan(view, cx);
            view.apply_wiki_plan(false);
            wait_for_plan(view, cx);
            let parent = view.wiki.pages.iter().find(|p| p.title == "Wiki").unwrap().slug.clone();
            view.wiki_start_single_page(parent.clone(), false);
            wait_for_plan(view, cx);
            let listener = server.join().unwrap();
            let prior = WikiStore::open(&data, &path).unwrap();
            let original = prior.load_pages().unwrap();
            assert!(original.iter().any(|p| p.markdown.contains("ORIGINAL_BODY")));
            let old_deps = prior.load_all_deps().unwrap();
            drop(prior);
            view.open_plan_settings();
            let saved = PlanConfig { instructions: "Saved preference".into(), depth: 5, ..Default::default() };
            view.save_wiki_plan_config(saved.clone());
            wait_for_plan(view, cx);
            let before = view.wiki.catalog.clone();
            let server = std::thread::spawn(move || {
                reply_to_plan(&listener, "main.rs", "Saved preference", json!({"items":[
                    {"title":"Citations","summary":"Validate source lines","files":["main.rs"]},
                    {"title":"Export","summary":"Render offline pages","files":["main.rs"]}]}));
                reply(&listener, |body| {
                    let input = body["messages"].to_string();
                    assert!(input.contains("Citations") && input.contains("Export"));
                    assert!(!input.contains("ORIGINAL_BODY") && !input.contains("Unrelated page"));
                    json!({"content":"## Collaboration\n\n[Shared entry](klado-src://main.rs#L1)"})
                });
                reply(&listener, |_| json!({"content":"{\"items\":[]}"}));
                reply(&listener, |body| {
                    let input = body["messages"].to_string();
                    assert!(input.contains("Citations") && !input.contains("Unrelated page") && !input.contains("Shared entry"));
                    json!({"content":"## Citations\n\n[Check lines](klado-src://main.rs#L1)"})
                });
            });
            view.wiki.knowledge.split_slug = Some(parent.clone());
            view.request_wiki_split(parent.clone());
            wait_for_plan(view, cx);
            let preview = view.wiki.plan_preview.as_ref().expect("chapter preview");
            assert_eq!(preview.diff.added.len(), 2);
            assert_eq!(view.wiki.catalog, before);
            assert_eq!(WikiStore::open(&data, &path).unwrap().load_catalog().unwrap(), before);
            view.apply_wiki_plan(false);
            wait_for_plan(view, cx);
            assert_eq!(view.wiki.plan_config, saved);
            assert_eq!(view.wiki.catalog.page_ids[&parent], before.page_ids[&parent]);
            let store = WikiStore::open(&data, &path).unwrap();
            let loaded = store.load_pages().unwrap();
            assert_eq!(store.load_all_deps().unwrap(), old_deps);
            for old in &original { assert!(loaded.contains(old)); }
            assert_eq!(serde_json::from_str::<PlanConfig>(&store.load_plan_config().unwrap().unwrap()).unwrap(), saved);
            let children = store.load_catalog().unwrap().chapter_context(&parent).unwrap().children;
            assert_eq!(children.len(), 2);
            let first = children[0].0.clone();
            let second = children[1].0.clone();
            drop(store);
            view.wiki_start_single_page(parent.clone(), false);
            wait_for_plan(view, cx);
            view.wiki_start_single_page(first.clone(), false);
            wait_for_plan(view, cx);
            server.join().unwrap();
            let store = WikiStore::open(&data, &path).unwrap();
            let catalog = store.load_catalog().unwrap();
            let pages = store.load_pages().unwrap();
            let lookup = |slug: &str| pages.iter().find(|p| p.slug == slug).unwrap();
            assert!(lookup(&parent).markdown.contains("Collaboration"));
            assert!(lookup(&first).markdown.contains("Check lines"));
            assert_eq!(lookup(&second).status, WikiPageStatus::Pending);
            assert!(catalog.reading_markdown(lookup(&parent), &pages).contains(&format!("klado-wiki://{second}")));
            assert!(catalog.reading_markdown(lookup(&first), &pages).contains(&format!("klado-wiki://{parent}")));
        });
    });
}

#[test]
fn local_preview_apply_generate_reload_and_cancel() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    let data = dir.path().join("data");
    let repo = git2::Repository::init(&root).unwrap();
    let sig = git2::Signature::now("Test", "wiki@example.invalid").unwrap();
    let mut tree = repo.treebuilder(None).unwrap();
    tree.insert("lib.rs", repo.blob(b"pub fn entry() {}\n").unwrap(), 0o100644).unwrap();
    let tree = repo.find_tree(tree.write().unwrap()).unwrap();
    let oid = repo.commit(Some("HEAD"), &sig, &sig, "fixture", &tree, &[]).unwrap().to_string();
    std::fs::write(root.join("lib.rs"), "// UNCOMMITTED").unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    assert_eq!(ensure_wiki_index(&data, &root, &oid, false, &cancel, &mut |_| {}).unwrap(), IndexAvailability::NeedsConfirmation);
    assert_eq!(ensure_wiki_index(&data, &root, &oid, true, &cancel, &mut |_| {}).unwrap(), IndexAvailability::Ready);
    let snapshot = WikiSnapshot::existing(&data, &root, &oid).unwrap();
    let revision = WikiRevision::read(&root, None).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let settings = AiProviderSettings {
        enabled: true, api_key: "local-test".into(), model: "local".into(),
        base_url: format!("http://{}", listener.local_addr().unwrap()),
        request_timeout_secs: 5, ..Default::default()
    };
    let server = std::thread::spawn(move || {
        reply_to_plan(&listener, "lib.rs", "", json!({"strategy":"architecture", "reason":"Local entry",
            "items":[{"title":"Entry point", "files":["lib.rs"], "template":"architecture"}]}));
        reply(&listener, |body| {
            assert!(body["tools"].as_array().is_some_and(|items| items.iter().any(|v| v["function"]["name"] == "query_xml")));
            json!({"content":"# Local entry\n\n[entry](klado-src://lib.rs#L1-L1)"})
        });
        reply(&listener, |body| {
            assert!(!body["messages"].to_string().contains("klado-wiki://"));
            assert!(body["messages"].to_string().contains("Entry point → lib.rs"));
            json!({"content":"## Architecture\n\n`[entry](klado-src://lib.rs#L1-L1)`\n\n## Workflow\n\n1. Read the input.\n2. Return the result."})
        });
        reply(&listener, |_| json!({"content":"Terms"}));
        for retry in [false, true] {
            reply_with_finish(&listener, Some("length"), |body| {
                assert_eq!(body["tools"].is_null(), retry);
                json!({"content":"INCOMPLETE"})
            });
        }
    });
    let key = khaslana::wiki::normalize_repo_path_key(&root);
    let config = PlanConfig { strategy: "architecture".into(), ..Default::default() };
    let execution = Execution { prefs: Default::default(), snapshot: snapshot.clone(), roots: hard_roots(&config), cancel: cancel.clone() };
    let base_url = settings.base_url.clone();
    let client = ChatClient::new(settings, None);
    let languages = TaskLanguages::default();
    let (progress, events) = async_channel::unbounded();
    let Some(WikiGenerationEvent::Preview { source, preview, .. }) = execution.preview(&root, &data, key.clone(), RepoTabId(1), 1, revision.clone(), config, None, None, languages, "local".into(), &client, &progress).unwrap() else { panic!() };
    assert_eq!(preview.evidence_count, 1);
    assert_eq!(preview.reason, "Local entry");
    let mut stages = Vec::new();
    let mut job = ActiveWikiJob::new(1, WikiJobKind::Plan, "", 1, oid.clone());
    while let Ok(UiEvent::WikiJobProgress { repo_key, job_id, current_target, done, total, phase_message,
        delta_content, reset_preview, plan_step, stream_chars }) = events.try_recv()
    {
        assert_eq!(repo_key, key);
        assert!(delta_content.is_none());
        if let Some(step) = plan_step {
            assert_eq!(total, 1);
            if stages.last() != Some(&step) { stages.push(step); }
        }
        job.update_progress_ex(job_id, current_target, done, total, phase_message, delta_content,
            reset_preview, plan_step, stream_chars);
    }
    assert_eq!(stages, [0, 1, 2, 3]);
    assert_eq!(job.recent_queries.len(), 1);
    let query = khaslana::ui_i18n::resolve_in(Language::En, &job.recent_queries[0]);
    assert!(query.contains("read_lines") && !query.contains("fn entry"));
    assert!(job.received_chars > 0 && job.preview().is_none());
    assert_eq!(khaslana::ui_i18n::message_key(&job.phase_message).as_deref(), Some("ai.wiki.request_status"));
    assert!(!khaslana::wiki::store::wiki_db_path(&data, &root).exists());
    let slug = preview.new_pages.iter().find(|p| p.kind == WikiPageKind::Module).unwrap().slug.clone();
    let _lock = khaslana::wiki::store::acquire_wiki_write_lock(&data, &root).unwrap();
    execution.publish(&root, &data, &source, &preview).unwrap();
    assert!(execution.publish(&root, &data, &source, &preview).is_err());
    let service = khaslana::GitService::new(Arc::new(khaslana::PromptCredentialProvider::memory_only(|_| Ok(None))), Arc::new(khaslana::NoopProgress));
    let (tx, _rx) = async_channel::unbounded();
    super::super::jobs::run_batch_pages_job(&execution, &root, &key, &data, 1, &revision.head, vec![(slug.clone(), false)], HashMap::new(),
        &service, &client, "local", languages, &cancel, &tx).unwrap();
    // 已发布的总览在第二次重写连续触顶时仍可阅读，且目录没有被写进模型正文。
    for job in 2..=3 {
        super::super::jobs::run_batch_pages_job(&execution, &root, &key, &data, job, &revision.head,
            vec![("overview".into(), false)], HashMap::new(), &service, &client, "local", languages, &cancel, &tx).unwrap();
    }
    server.join().unwrap();
    drop(_lock);
    let loaded = khaslana::wiki::workspace::load_existing_workspace(&root, &data, false, revision.head.clone(), snapshot).unwrap();
    assert!(loaded.catalog.page_ids.contains_key(&slug));
    let guide = loaded.pages.iter().find(|p| p.slug == "overview").unwrap();
    assert_eq!(guide.status, WikiPageStatus::Ready, "{}", guide.error_message);
    assert!(guide.markdown.contains("## Architecture") && !guide.markdown.contains("INCOMPLETE"));
    assert_eq!(guide.verified_citations.len(), 1);
    assert_eq!(guide.verified_citations[0].file_path, "lib.rs");
    assert!(!guide.markdown.contains("`[entry]"));
    assert!(!guide.markdown.contains("klado-wiki://") && !guide.error_message.is_empty());
    assert!(loaded.catalog.reading_markdown(guide, &loaded.pages).contains(&format!("[Entry point](klado-wiki://{slug})")));
    let page = loaded.pages.iter().find(|p| p.slug == slug).unwrap();
    assert_eq!(page.status, WikiPageStatus::Ready, "{}", page.error_message);
    assert_eq!(page.base_commit_oid, oid);
    assert_eq!(page.verified_citations.len(), 1);
    assert!(page.markdown.contains("Local entry"));
    let log = std::fs::read_to_string(data.join("logs/wiki.jsonl")).unwrap();
    let records: Vec<Value> = log.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    assert!(records.iter().any(|record| record["activity"] == "overview" && record["status"] == "failed"
        && record["usage"]["failure"] == "output_limit" && record["usage"]["retries"] == 1));
    for activity in ["plan", "page", "overview"] {
        assert!(records.iter().any(|record| record["activity"] == activity && record["status"] == "success"));
    }
    // 同时检查 Windows JSON 转义路径与统一使用正斜杠的仓库键。
    let unescaped = log.replace("\\\\", "\\");
    for private in ["lib.rs", "pub fn entry", "UNCOMMITTED", "local-test", base_url.as_str(), "Local entry", "Entry point",
        "Found the entry point.", "klado-src://", key.as_str(), root.to_string_lossy().as_ref(), data.to_string_lossy().as_ref()] {
        assert!(!unescaped.contains(private));
    }
    let mut store = WikiStore::open(&data, &root).unwrap();
    let before = store.load_catalog().unwrap();
    let file = store.prepare_file_page("lib.rs", "en").unwrap();
    assert_eq!(store.prepare_file_page("lib.rs", "en").unwrap(), file);
    assert!(store.prepare_file_page("../outside", "en").is_err());
    let after = store.load_catalog().unwrap();
    assert_eq!(after.revision, before.revision);
    assert_eq!(after.nodes, before.nodes);
    assert!(after.unlisted_slugs().contains(&file));
    assert_eq!(after.specs[&file].roots, vec!["lib.rs"]);
    execution.verify(&root, &revision.head).unwrap();
    cancel.store(true, Ordering::Release);
    assert!(execution.verify(&root, &revision.head).is_err());
    assert_eq!(std::fs::read_to_string(root.join("lib.rs")).unwrap(), "// UNCOMMITTED");
}
