use super::*;

#[test]
fn nested_catalog_normalizes_structure_but_rejects_untrusted_fields_and_paths() {
    let config = PlanConfig { depth: 1, ..Default::default() };
    let policy = WikiAccessPolicy::new(vec!["src".into()], Arc::default());
    let evidence = evidence();
    let parse = |raw: &str| contract::parse(raw, &evidence, &config, &policy, false);
    let valid = json!({"items":[{"title":"empty","children":[]},{"title":"Group","children":[
        {"title":"  Test\npage  ","template":null,"files":["src/lib.rs", "./src/lib.rs", "src/unknown.rs"]}
    ]}]});
    let raw = valid.to_string();
    for text in [raw.clone(), format!("<think>notes</think>\n```json\n{raw}\n```"),format!("Proposed tree\n```json\n{raw}\n```")] {
        let plan = parse(&text).unwrap_or_else(|err| panic!("{}", err.kind));
        assert_eq!((plan.nodes.len(), plan.lifted, plan.skipped), (1, 1, 1));
        let Some(contract::Page::New(spec)) = &plan.nodes[0].page else { panic!() };
        assert_eq!(spec.evidence, ["src/lib.rs"]);
        assert_eq!(spec.title, "Test page");
        assert_eq!(spec.template, "feature");
        assert_eq!(spec.roots, ["src"]);
    }
    for text in [format!("{raw} extra"), raw[..raw.len()-1].into(), format!("```json\n{raw}\n```\n```json\n{raw}\n```"),
        raw.replace("\"items\":", "\"items\":[],\"items\":"), raw.replace("\"files\":", "\"files\":[],\"files\":"),
        json!({"items":[["Title"]]}).to_string(), json!({"items":[{"title":"Empty"}]}).to_string(),
        json!({"items":vec![json!({"title":"a","files":["src/lib.rs"]});513]}).to_string(),
    ] { assert!(parse(&text).is_err()); }
    for field in ["commit", "slug", "node_id", "page_id", "expected_spec_revision", "allowed_roots", "parent", "key"] {
        let mut data = valid.clone();
        data["items"][1]["children"][0][field] = json!("forged");
        assert!(parse(&data.to_string()).is_err());
    }
    for path in ["src/../other.rs", "src/.env", "../secret", "/etc/passwd", "wrong/file.rs", "src/vendor/a.rs"] {
        assert!(parse(&raw.replace("src/unknown.rs", path)).is_err());
    }
    for depth in [0, 9] { assert!(PlanConfig { depth, ..Default::default() }.validate().is_err()); }
    for template in ["overview", "unknown"] {
        assert!(parse(&raw.replace("null", &json!(template).to_string())).is_err());
    }
}

#[test]
fn multi_round_exploration_uses_only_commit_and_real_tool_evidence() {
    let (dir, repo, _) = init_repo();
    write_file(dir.path(), "src/lib.rs", "pub mod checkout;\n");
    write_file(dir.path(), "src/unseen.rs", "fn unrelated() {}\n");
    write_file(dir.path(), "other/hidden.rs", "fn forbidden() {}\n");
    write_file(dir.path(), "src/.env", "API_KEY=not_visible\n");
    let commit = commit_all(&repo, "fixture").to_string();
    write_file(dir.path(), "src/lib.rs", "WorktreeOnly\n");
    let mut config = PlanConfig { restrict: true, ..Default::default() };
    for root in ["", "src/..", "src2/../src", "src/.env", "src/keys.pem", "/src", "D:/src", "src%2f..", "absent", "vendor"] {
        config.roots = vec![root.into()];
        assert!(config.validate_for_commit(dir.path(), &commit, &WikiAccessPolicy::default()).is_err(), "{root}");
    }
    config.roots = vec!["src".into()];
    let actions = Arc::new(Mutex::new(Vec::new()));
    let capture = actions.clone();
    let options = WikiGenerationOptions { activity: Some(Arc::new(move |event| capture.lock().unwrap().push(event))), ..Default::default() };
    let (draft, sent) = preview(dir.path(), &commit, &WikiCatalog::default(), &[], &config, &options, vec![
        call("get_file_tree", json!({})), read("src/lib.rs"), answer("Module notes"),
        answer(&proposal("architecture", "src/unseen.rs").to_string()), answer(&proposal("architecture", "src/lib.rs").to_string()),
    ]);
    assert_eq!(draft.evidence_count, 1);
    assert_eq!(draft.new_pages.len(), 2);
    assert!(draft.new_pages.iter().all(|p| p.status == WikiPageStatus::Pending && p.markdown.is_empty()));
    assert!(draft.initial_deps.is_empty());
    assert!(draft.catalog.specs.values().all(|spec| spec.roots == ["src"]));
    assert!(resolve_in(Language::En, &draft.summary).contains("Added 2"));
    assert!(resolve_in(Language::ZhCn, &draft.summary).contains("新增 2"));
    assert!(sent[..3].iter().all(|request| request["tools"].as_array().unwrap().len() == 4));
    assert!(sent[3..].iter().all(|request| request["tools"].is_null()));
    assert!(sent[2].to_string().contains("pub mod checkout"));
    assert!(!sent[4].to_string().contains("pub mod checkout"));
    for marker in ["WorktreeOnly", "src/unseen.rs", "hidden.rs", "not_visible"] { assert!(!json!(sent).to_string().contains(marker)); }
    let stats = options.stats();
    assert_eq!((stats.rounds, stats.calls, stats.retries), (2, 2, 1));
    let events = actions.lock().unwrap();
    assert!(events.iter().any(|e| matches!(e, WikiPlanActivity::ToolActivity(s) if s.contains("src/lib.rs"))));
    let stages = events.iter().filter_map(|e| match e { WikiPlanActivity::Stage { step, .. } => Some(*step), _ => None }).collect::<Vec<_>>();
    assert_eq!(stages, [0, 1, 2, 2, 3]);
    assert_eq!(std::fs::read_to_string(dir.path().join("src/lib.rs")).unwrap(), "WorktreeOnly\n");
}

#[test]
fn indexed_planning_resolves_symbols_using_the_selected_snapshot() {
    let (dir, repo, _) = init_repo();
    let data = tempfile::tempdir().unwrap();
    write_file(dir.path(), "source.rs", "pub fn launch_application() {}\n");
    let commit = commit_all(&repo, "index").to_string();
    let db = crate::code_index::commit_index_path(data.path(), dir.path(), &commit).unwrap();
    let cancel = AtomicBool::new(false);
    assert!(crate::code_index::ensure_commit_index(dir.path(), &commit, &db, &cancel).unwrap());
    let (client, server) = mock(vec![call("search_symbols", json!({"query":"launch_"})), answer("notes"),
        answer(&proposal("architecture", "source.rs").to_string())]);
    let draft = plan_catalog(dir.path(), &commit, Some(&db), &RepoClusterGraph::default(), &WikiCatalog::default(),
        &[], &PlanConfig::default(), &client, TaskLanguages::default(), &WikiGenerationOptions::default(), &cancel).unwrap().unwrap();
    let sent = server.join().unwrap();
    assert_eq!(sent[0]["tools"].as_array().unwrap().len(), 7);
    assert!(sent[1].to_string().contains("launch_application"));
    assert_eq!(draft.evidence_count, 1);
}

#[test]
fn over_fifty_thousand_paths_do_not_force_batches_or_hide_late_modules() {
    let (dir, repo, _) = init_repo();
    // 501 份相同子树，共 50,100 个文件。无需写出海量工作区文件或重复 Blob。
    let blob = repo.blob(b"pub fn feature_entry() {}\n").unwrap();
    let mut module = repo.treebuilder(None).unwrap();
    for i in 0..100 { module.insert(format!("file{i:02}.rs"), blob, 0o100644).unwrap(); }
    let module = module.write().unwrap();
    let mut root = repo.treebuilder(None).unwrap();
    for i in 0..501 { root.insert(format!("module{i:03}"), module, 0o040000).unwrap(); }
    let tree = repo.find_tree(root.write().unwrap()).unwrap();
    let sig = repo.signature().unwrap();
    let commit = repo.commit(Some("HEAD"), &sig, &sig, "large", &tree, &[]).unwrap().to_string();
    let mut options = WikiGenerationOptions::default();
    options.preferences.page.max_rounds = 1;
    let file = "module500/file99.rs";
    let (draft, sent) = preview(dir.path(), &commit, &WikiCatalog::default(), &[], &PlanConfig::default(), &options, vec![
        call("search_files", json!({"path_prefix":"module500","query":"file99.rs"})),
        answer(&json!({"items":[{"title":"Core","expand":[file]}]}).to_string()),
        answer(&json!({"items":[{"title":"Entry","files":[file]}]}).to_string()),
    ]);
    assert_eq!(sent.len(), 3);
    assert_eq!(options.stats().calls, 1);
    assert_eq!(draft.catalog.nodes[2].parent.as_ref(), Some(&draft.catalog.nodes[1].id));
    assert_eq!(draft.source.evidence.keys().collect::<Vec<_>>(), [file]);
    assert!(sent.iter().all(|request| request.to_string().len() < 20_000 && !request.to_string().contains("module000")));
    assert!(!sent[0].to_string().contains(file));
    assert!(sent[2]["tools"].is_null());
    draft.validate_source(dir.path(), &commit, &WikiCatalog::default(), &[], &PlanConfig::default()).unwrap();
}

#[test]
fn truncated_catalog_switches_to_groups_without_replaying_code_or_accepting_other_topics() {
    let (dir, repo, _) = init_repo();
    write_file(dir.path(), "app.rs", "fn app_only() {}\n");
    write_file(dir.path(), "api.rs", "fn api_only() {}\n");
    let commit = commit_all(&repo, "groups").to_string();
    let options = WikiGenerationOptions::default();
    let group = json!({"items":[{"title":"App","expand":["app.rs"]},{"title":"Api","expand":["api.rs"]}]});
    let app = json!({"items":[{"title":"App entry","files":["app.rs"]}]}).to_string();
    let api = json!({"items":[{"title":"Api entry","files":["api.rs"]}]}).to_string();
    let (draft, sent) = preview(dir.path(), &commit, &WikiCatalog::default(), &[], &PlanConfig::default(), &options, vec![
        read("app.rs"), read("api.rs"), answer("notes"), response(json!({"content":"{\"items\":["}), "length"),
        answer(&group.to_string()), answer(&api), answer(&app), answer(&api),
    ]);
    assert_eq!(options.stats().retries, 2);
    assert_eq!(draft.catalog.nodes.len(), 5);
    assert_eq!(draft.catalog.nodes[2].title, "App entry");
    assert_eq!(draft.catalog.nodes[4].title, "Api entry");
    assert!(sent[4]["messages"][0]["content"].as_str().unwrap().contains(text_in(TaskLanguages::default().system, msg::SHORTEN)));
    assert!(sent[4..].iter().all(|request| request["tools"].is_null() && !request.to_string().contains("app_only")));
    assert!(!sent[5].to_string().contains("api.rs"));
}

#[test]
fn missing_evidence_cancel_and_revocation_never_start_another_request() {
    let (dir, repo, _) = init_repo();
    write_file(dir.path(), "lib.rs", "pub fn entry() {}\n");
    let commit = commit_all(&repo, "fixture").to_string();
    for case in ["unverified", "cancel", "revoked", "head_changed"] {
        let cancel = Arc::new(AtomicBool::new(false));
        let revoked = Arc::new(AtomicBool::new(false));
        let stop = if case == "revoked" { revoked.clone() } else { cancel.clone() };
        let path = dir.path().to_owned();
        let options = WikiGenerationOptions {
            policy: WikiAccessPolicy::new(Vec::new(), revoked),
            activity: Some(Arc::new(move |event| {
                if matches!(event, WikiPlanActivity::ToolActivity(_)) {
                    if case == "head_changed" {
                        let changed = GitService::open_repository(&path).unwrap();
                        write_file(&path, "next.rs", "fn next() {}\n");
                        commit_all(&changed, "changed");
                    } else { stop.store(true, Ordering::Release); }
                }
            })), ..Default::default()
        };
        let reply = if case == "unverified" { answer(&proposal("architecture", "lib.rs").to_string()) } else { read("lib.rs") };
        let (client, server) = mock(vec![reply]);
        let result = plan_catalog(dir.path(), &commit, None, &RepoClusterGraph::default(), &WikiCatalog::default(), &[],
            &PlanConfig::default(), &client, TaskLanguages::default(), &options, &cancel);
        if case == "cancel" { assert!(matches!(result, Ok(None))); }
        else if case == "unverified" { assert!(result.is_err_and(|err| err.is_message(msg::NO_EVIDENCE.key))); }
        else { assert!(result.is_err()); }
        assert_eq!(server.join().unwrap().len(), 1);
        assert_eq!(options.stats().requests, 1);
    }
}
