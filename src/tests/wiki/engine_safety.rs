use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};

use crate::ai::commit_tools::{CommitReadOnlyTools, CommitToolsConfig};
use crate::code_index::{commit_index_path, ensure_commit_index};
use crate::git::test_support::git_test_support::{cli_repo, commit_all, init_repo, write_file};
use crate::language::{Language, TaskLanguages};
use crate::wiki::citations::verify_and_sanitize_markdown;
use crate::wiki::cluster::{build_cluster_graph, build_directory_fallback_graph};
use crate::wiki::prompt::parse_and_normalize_outline;
use crate::wiki::staleness::compute_symbol_note_staleness;
use crate::wiki::symbol_lens::build_symbol_lens;
use crate::wiki::{PageStaleness, WikiPageStatus, WikiSymbolNoteRecord};

fn tools(
    root: &Path,
    oid: &str,
    db: Option<&Path>,
    data: &Path,
    block: bool,
) -> CommitReadOnlyTools {
    CommitReadOnlyTools::new(
        root.to_owned(),
        oid.to_owned(),
        db.map(Path::to_owned),
        Some(data.to_owned()),
        CommitToolsConfig {
            max_result_chars: 6000,
            block_sensitive_paths: block,
        },
    )
}

#[test]
fn coverage_filters_explicit_paths_discovery_issues_and_scopes_before_paging() {
    let (dir, repo, service) = init_repo();
    let data = tempfile::tempdir().unwrap();
    for path in [
        ".env",
        ".env.example",
        ".git-credentials",
        "src/.env.local",
        "src/main.rs",
    ] {
        write_file(dir.path(), path, "fn main() {}\n");
    }
    let oid = commit_all(&repo, "coverage").to_string();
    let db = commit_index_path(data.path(), dir.path(), &oid).unwrap();
    let cancelled = AtomicBool::new(false);
    let query = |block, args: Value| -> Value {
        let text = tools(dir.path(), &oid, Some(&db), data.path(), block)
            .dispatch_in(
                &service,
                &repo,
                "check_index_coverage",
                &args.to_string(),
                &cancelled,
                Language::En,
            )
            .unwrap();
        serde_json::from_str(&text).unwrap()
    };
    let args = json!({"scopes":["."], "paths":["absent.pem", "src\\.env.local"]});
    let raw = query(false, args.clone());
    assert!(raw.to_string().contains(".git-credentials"));
    assert!(raw.to_string().contains("absent.pem"));
    let visible = query(true, args);
    assert_eq!(visible["total"], 2);
    assert_eq!(visible["results"][0]["path"], ".env.example");
    assert_eq!(visible["results"][1]["path"], "src/main.rs");
    let first = query(true, json!({"scopes":["."], "limit":1}));
    assert_eq!(first["results"][0]["path"], ".env.example");
    assert_eq!(first["next_offset"], 1);
    let mut small = CommitReadOnlyTools::new(
        dir.path().to_owned(),
        oid.clone(),
        Some(db.clone()),
        None,
        CommitToolsConfig {
            max_result_chars: first.to_string().chars().count() + 8,
            block_sensitive_paths: true,
        },
    );
    let bounded = small
        .dispatch_in(
            &service,
            &repo,
            "check_index_coverage",
            r#"{"scopes":["."]}"#,
            &cancelled,
            Language::En,
        )
        .unwrap();
    let bounded: Value = serde_json::from_str(&bounded).unwrap();
    assert_eq!(bounded["next_offset"], 1);
    assert_eq!(bounded["has_more"], true);
    let last = query(true, json!({"scopes":["."], "limit":1, "offset":1}));
    assert_eq!(last["results"][0]["path"], "src/main.rs");
    assert_eq!(last["has_more"], false);
    assert!(last["next_offset"].is_null());
    assert_eq!(
        query(true, json!({"paths":[".env", "missing.key"]}))["total"],
        0
    );
}

#[test]
fn index_tools_and_lens_guard_roots_neighbors_call_sites_members_and_outline_symbols() {
    let (dir, repo, service) = init_repo();
    let data = tempfile::tempdir().unwrap();
    write_file(
        dir.path(),
        "src/.env.hidden.rs",
        "pub fn hiddenmarker() {}\n",
    );
    write_file(
        dir.path(),
        "src/public.rs",
        "pub struct SafeType;\npub fn entry() {}\npub fn nested() {}\npub fn visible() {}\n",
    );
    let oid = commit_all(&repo, "symbols").to_string();
    let db = commit_index_path(data.path(), dir.path(), &oid).unwrap();
    let cancelled = AtomicBool::new(false);
    assert!(ensure_commit_index(dir.path(), &oid, &db, &cancelled).unwrap());
    // 独立构造调用点路径与两端定义均不同的边，避免测试依赖特定语言的调用解析启发式。
    let conn = rusqlite::Connection::open(&db).unwrap();
    for (from, to, kind, path) in [
        ("entry", "hiddenmarker", "CALLS", "src/public.rs"),
        ("hiddenmarker", "entry", "CALLS", "src/.env.hidden.rs"),
        ("entry", "nested", "CALLS", "keys/private.pem"),
        ("nested", "entry", "CALLS", "keys/private.pem"),
        ("entry", "visible", "CALLS", "src/public.rs"),
        (
            "SafeType",
            "hiddenmarker",
            "DEFINES_METHOD",
            "src/public.rs",
        ),
    ] {
        let props =
            json!({"call_sites":{"file_path":path,"count":1,"lines":[37],"truncated":false}});
        assert_eq!(
            conn.execute(
                "INSERT INTO edges(source_id,target_id,type,properties)
             SELECT a.id,b.id,?3,?4 FROM nodes a, nodes b WHERE a.name=?1 AND b.name=?2",
                rusqlite::params![from, to, kind, props.to_string()],
            )
            .unwrap(),
            1
        );
    }
    // 手工增边必须同步 edges、CALLS 计数，否则快照完整性校验会重建并丢弃夹具中的边。
    conn.execute("UPDATE meta SET value=json_set(value, '$[2]', (SELECT count(*) FROM edges),
        '$[3]', (SELECT count(*) FROM edges WHERE type='CALLS')) WHERE key='counts'", []).unwrap();
    drop(conn);
    let run = |block, name, args: Value| {
        tools(dir.path(), &oid, Some(&db), data.path(), block).dispatch_in(
            &service,
            &repo,
            name,
            &args.to_string(),
            &cancelled,
            Language::En,
        )
    };
    let trace = json!({"function_name":"entry", "depth":1});
    let raw = run(false, "trace_path", trace.clone()).unwrap();
    assert!(raw.contains("keys/private.pem") && raw.contains("hiddenmarker"));
    let safe = run(true, "trace_path", trace).unwrap();
    for forbidden in ["hiddenmarker", ".env.hidden", "private.pem", "nested"] {
        assert!(!safe.contains(forbidden), "{safe}");
    }
    let safe: Value = serde_json::from_str(&safe).unwrap();
    assert_eq!(safe["callers_total"], 0);
    assert_eq!(safe["callees_total"], 1);
    assert_eq!(safe["callees"][0]["name"], "visible");
    assert_eq!(safe["callees"][0]["call_sites"]["lines"], json!([37]));
    // get_symbol_detail 补回 1 跳上下游调用后，同样必须严格过滤敏感邻居与敏感调用点。
    let safe_detail = run(true, "get_symbol_detail", json!({"name":"entry"})).unwrap();
    for forbidden in ["hiddenmarker", ".env.hidden", "private.pem", "nested"] {
        assert!(!safe_detail.contains(forbidden), "{safe_detail}");
    }
    let safe_detail: Value = serde_json::from_str(&safe_detail).unwrap();
    assert_eq!(safe_detail["callers_total"], 0);
    assert_eq!(safe_detail["callees_total"], 1);
    assert_eq!(safe_detail["callees"][0]["name"], "visible");
    for (tool, args) in [
        ("get_symbol_detail", json!({"name":"hiddenmarker"})),
        (
            "trace_path",
            json!({"function_name":"hiddenmarker", "direction":"inbound"}),
        ),
    ] {
        let error = run(true, tool, args).unwrap_err().to_string();
        assert!(!error.contains(".env.hidden"));
    }
    let search = run(true, "search_symbols", json!({"query":"hiddenmarker"})).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&search).unwrap()["total"], 0);
    assert!(!search.contains("hiddenmarker"));
    let lens = build_symbol_lens(dir.path(), &oid, &db, None, "entry").unwrap();
    assert!(lens.callers.is_empty());
    assert_eq!(lens.callees.len(), 1);
    assert_eq!(lens.callees[0].name, "visible");
    let container = build_symbol_lens(dir.path(), &oid, &db, None, "SafeType").unwrap();
    assert!(container.members.is_empty());
    let (_, pages) = parse_and_normalize_outline(
        r#"{"pages":[{"kind":"overview","focus_symbols":["hiddenmarker","visible"]}]}"#,
        &repo,
        &oid,
        Some(&db),
        &Default::default(),
        Language::En,
    )
    .unwrap();
    assert_eq!(pages[0].focus_symbols.len(), 1);
    assert!(pages[0].focus_symbols[0].ends_with("visible"));
}

#[test]
fn bounded_directory_walk_and_disabled_tools_do_not_rebuild_a_snapshot() {
    let (dir, repo, service) = init_repo();
    let data = tempfile::tempdir().unwrap();
    // 复用单个 blob 构建大树，不写两千个工作区文件。
    let blob = repo.blob(b"file\n").unwrap();
    let mut builder = repo.treebuilder(None).unwrap();
    for i in 0..2005 {
        builder
            .insert(format!("item{i:04}.txt"), blob, 0o100644)
            .unwrap();
    }
    let tree = repo.find_tree(builder.write().unwrap()).unwrap();
    let sig = repo.signature().unwrap();
    let oid = repo
        .commit(Some("HEAD"), &sig, &sig, "large", &tree, &[])
        .unwrap()
        .to_string();
    let graph = build_directory_fallback_graph(&repo, &oid, None).unwrap();
    assert_eq!(graph.total_files, 2000);
    assert_eq!(
        graph
            .clusters
            .iter()
            .map(|c| c.all_files.len())
            .sum::<usize>(),
        2000
    );
    let mut executor = tools(dir.path(), &oid, None, data.path(), true);
    let schemas = executor.configure_wiki_tools(Language::En);
    assert_eq!(
        schemas.iter().map(|s| s.name).collect::<Vec<_>>(),
        ["read_lines", "get_file_tree", "search_code"]
    );
    let cancelled = AtomicBool::new(false);
    for name in [
        "search_symbols",
        "get_symbol_detail",
        "trace_path",
        "check_index_coverage",
    ] {
        assert!(
            executor
                .dispatch_in(&service, &repo, name, "{}", &cancelled, Language::En)
                .is_err()
        );
    }
    assert!(!data.path().join("code-index-snapshots").exists());
    assert!(
        executor
            .dispatch_in(
                &service,
                &repo,
                "read_lines",
                r#"{"path":"item0000.txt"}"#,
                &cancelled,
                Language::En
            )
            .unwrap()
            .contains("file")
    );
}

#[test]
fn sha256_snapshot_sources_citations_and_literal_symbol_path_staleness() {
    let (dir, repo, service) = cli_repo("sha256");
    let data = tempfile::tempdir().unwrap();
    let path = "src/f[1].rs";
    write_file(dir.path(), path, "pub fn tracked() {}\n\nfn other() {}\n");
    let oid = commit_all(&repo, "base").to_string();
    let db = commit_index_path(data.path(), dir.path(), &oid).unwrap();
    let cancelled = AtomicBool::new(false);
    let detail = tools(dir.path(), &oid, Some(&db), data.path(), true)
        .dispatch_in(
            &service,
            &repo,
            "get_symbol_detail",
            r#"{"name":"tracked"}"#,
            &cancelled,
            Language::En,
        )
        .unwrap();
    assert!(detail.contains("pub fn tracked()"));
    let lens = build_symbol_lens(dir.path(), &oid, &db, None, "tracked").unwrap();
    assert_eq!(lens.source_lines, ["pub fn tracked() {}"]);
    let graph = build_directory_fallback_graph(&repo, &oid, None).unwrap();
    assert!(build_directory_fallback_graph(&repo, &oid[..40], None).is_err());
    let (_, pages) = parse_and_normalize_outline(
        r#"{"pages":[{"kind":"overview","owned_files":["src/f[1].rs"]}]}"#,
        &repo,
        &oid,
        Some(&db),
        &graph,
        Language::En,
    )
    .unwrap();
    assert_eq!(pages[0].owned_files, [path]);
    let verified = verify_and_sanitize_markdown(
        &service,
        &repo,
        &oid,
        Some(&db),
        "overview",
        &pages[0].owned_files,
        "[tracked](klado-src://src/f%5B1%5D.rs#L1)",
    )
    .unwrap();
    assert_eq!(verified.verified.len(), 1);
    assert!(verified.deps.iter().all(|d| d.blob_oid.len() == 64));
    let note = WikiSymbolNoteRecord {
        qualified_name: lens.qualified_name,
        symbol_name: lens.name,
        symbol_kind: lens.label,
        file_path: path.into(),
        start_line: 1,
        end_line: 1,
        base_commit_oid: oid,
        status: WikiPageStatus::Ready,
        blob_oid: String::new(),
        module_slug: String::new(),
        language: "en".into(),
        model: String::new(),
        prompt_version: 1,
        markdown: String::new(),
        verified_citations: vec![],
        invalid_citations: vec![],
        error_message: String::new(),
        generated_at_millis: 0,
        updated_at_millis: 0,
    };
    write_file(dir.path(), path, "pub fn tracked() {}\n\nfn changed() {}\n");
    write_file(dir.path(), "src/f1.rs", "fn unrelated() {}\n");
    commit_all(&repo, "other changes");
    assert_eq!(
        compute_symbol_note_staleness(dir.path(), &note).unwrap(),
        PageStaleness::Fresh
    );
    write_file(
        dir.path(),
        path,
        "pub fn tracked() { changed(); }\n\nfn changed() {}\n",
    );
    commit_all(&repo, "edit symbol");
    assert!(matches!(
        compute_symbol_note_staleness(dir.path(), &note).unwrap(),
        PageStaleness::Direct { .. }
    ));
    std::fs::rename(dir.path().join(path), dir.path().join("src/moved.rs")).unwrap();
    let mut index = repo.index().unwrap();
    index.remove_path(Path::new(path)).unwrap();
    index.write().unwrap();
    commit_all(&repo, "move symbol");
    assert!(matches!(
        compute_symbol_note_staleness(dir.path(), &note).unwrap(),
        PageStaleness::Direct { .. }
    ));
}

#[test]
fn lazily_created_snapshot_stays_protected_until_executor_is_dropped() {
    let (dir, repo, service) = init_repo();
    let data = tempfile::tempdir().unwrap();
    write_file(dir.path(), "entry.rs", "pub fn entry() {}\n");
    let oid = commit_all(&repo, "lazy snapshot").to_string();
    let mut executor = tools(dir.path(), &oid, None, data.path(), true);
    let cancelled = AtomicBool::new(false);
    let prune = || {
        crate::code_index::prune_commit_snapshots(data.path(), dir.path(), &Default::default(), 0)
    };
    for _ in 0..2 {
        let found = executor
            .dispatch_in(
                &service,
                &repo,
                "search_symbols",
                r#"{"query":"entry"}"#,
                &cancelled,
                Language::En,
            )
            .unwrap();
        assert!(found.contains("entry.rs"));
        assert_eq!(prune(), 0);
    }
    drop(executor);
    assert_eq!(prune(), 1);
}

#[test]
fn sparse_cluster_merges_preserve_ties_and_reassign_neighbors() {
    let (dir, repo, _) = init_repo();
    let data = tempfile::tempdir().unwrap();
    // 16 个同大小词根组，尾部两组依次合并。最后两个孤立文件须按已并入文件的归属继续计分。
    for i in 0..16 {
        for j in 0..2 {
            write_file(
                dir.path(),
                &format!("src/group{i:02}_{j}.rs"),
                &format!("pub fn func{i:02}_{j}() {{}}\n"),
            );
        }
    }
    write_file(dir.path(), "src/x.rs", "pub fn lone_x() {}\n");
    write_file(dir.path(), "src/y.rs", "pub fn lone_y() {}\n");
    let oid = commit_all(&repo, "clusters").to_string();
    let db = commit_index_path(data.path(), dir.path(), &oid).unwrap();
    assert!(ensure_commit_index(dir.path(), &oid, &db, &AtomicBool::new(false)).unwrap());
    let conn = rusqlite::Connection::open(&db).unwrap();
    for (from, to) in [
        ("lone_x", "func03_0"),
        ("lone_y", "lone_x"),
        ("func15_0", "func02_0"),
        ("func15_1", "func01_0"),
        ("func14_0", "func15_0"),
    ] {
        assert_eq!(
            conn.execute(
                "INSERT INTO edges(source_id,target_id,type) SELECT a.id,b.id,'CALLS'
             FROM nodes a, nodes b WHERE a.name=?1 AND b.name=?2",
                [from, to],
            )
            .unwrap(),
            1
        );
    }
    drop(conn);
    let graph = build_cluster_graph(dir.path(), &oid, Some(&db)).unwrap();
    assert_eq!(graph.clusters.len(), 14);
    let owner = |file: &str| {
        graph
            .clusters
            .iter()
            .find(|c| c.all_files.iter().any(|f| f == file))
            .unwrap()
            .suggested_name
            .clone()
    };
    assert_eq!(owner("src/group15_1.rs"), "src/group01");
    assert_eq!(owner("src/group14_1.rs"), "src/group01");
    assert_eq!(owner("src/x.rs"), "src/group03");
    assert_eq!(owner("src/y.rs"), "src/group03");
}

#[test]
fn parent_generation_skips_downstream_evidence_and_still_verifies_source_citations() {
    use crate::ai::agent_loop::wiki_runtime::{answer, mock};
    use crate::wiki::agent::{WikiGenerationOptions, generate_wiki_page_with_options};
    use crate::wiki::{WIKI_PROMPT_VERSION, WikiPageKind};

    let (dir, repo, service) = init_repo();
    let data = tempfile::tempdir().unwrap();
    write_file(dir.path(), "src/shared.rs", "pub fn entry() { export_impl(); }\npub fn export_impl() {}\n");
    let oid = commit_all(&repo, "chapter").to_string();
    let db = commit_index_path(data.path(), dir.path(), &oid).unwrap();
    let cancelled = AtomicBool::new(false);
    assert!(ensure_commit_index(dir.path(), &oid, &db, &cancelled).unwrap());
    let graph = build_directory_fallback_graph(&repo, &oid, None).unwrap();
    let page = super::sample_page("wiki", WikiPageKind::Module, &oid, &["src/shared.rs"]);
    let unrelated = super::sample_page("unmounted-page", WikiPageKind::Module, &oid, &[]);
    let tree = crate::wiki::downstream::build_page_downstream_summary(&db, &page, &graph);
    assert!(tree.formatted_markdown.contains("export_impl"));
    let mut options = WikiGenerationOptions::default();
    options.chapter.is_parent = true;
    options.chapter.children.push(("export".into(), "Export topic".into()));
    let (client, server) = mock(vec![answer("[Entry](klado-src://src/shared.rs#L1) to [Export](klado-wiki://export)")]);
    let generated = generate_wiki_page_with_options(&options, dir.path(), &oid, Some(&db), Some(data.path()),
        &page, &[], &[unrelated], &graph, "", None, &service, &client, "mock",
        TaskLanguages { system: Language::En, output: Language::En }, &cancelled, |_| {}).unwrap().unwrap();
    let sent = server.join().unwrap();
    let request = sent[0]["messages"].to_string();
    assert!(request.contains("Parent chapter") && request.contains("klado-wiki://export"));
    for excluded in ["unmounted-page", "export_impl", "Downstream Call Tree"] {
        assert!(!request.contains(excluded), "{excluded}");
    }
    assert_eq!(generated.page.prompt_version, WIKI_PROMPT_VERSION);
    assert_eq!(generated.page.verified_citations.len(), 1);
    assert!(generated.page.markdown.contains("klado-wiki://export"));
    assert_eq!(options.policy.evidence(), vec![("src/shared.rs".to_string(), 1, 1)]);
}

#[test]
fn restricted_or_incompatible_chapters_keep_the_role_without_replaying_old_page_data() {
    use crate::ai::agent_loop::wiki_runtime::{answer, mock};
    use crate::wiki::access::WikiAccessPolicy;
    use crate::wiki::agent::{WikiGenerationOptions, generate_wiki_page_with_options};
    use crate::wiki::{WikiDepKind, WikiPageDep, WikiPageKind};
    use std::sync::Arc;

    let (dir, repo, service) = init_repo();
    write_file(dir.path(), "web/main.rs", "fn old_implementation() {}\n");
    let base = commit_all(&repo, "old").to_string();
    write_file(dir.path(), "web/main.rs", "fn entry() {}\n");
    let oid = commit_all(&repo, "new").to_string();
    let mut graph = build_directory_fallback_graph(&repo, &oid, None).unwrap();
    let mut page = super::sample_page("wiki", WikiPageKind::Module, &base, &["web/main.rs"]);
    page.summary = "LEGACY_SUMMARY".into();
    page.focus_symbols.push("LEGACY_SYMBOL".into());
    page.markdown = "LEGACY_BODY".into();
    page.cluster_ids = vec![graph.clusters[0].id.clone()];
    graph.clusters[0].coverage_note = "LEGACY_SKELETON".into();
    let other = super::sample_page("legacy-page", WikiPageKind::Module, &base, &[]);
    let dep = WikiPageDep {
        page_slug: page.slug.clone(), dep_kind: WikiDepKind::CitedFile, dep_key: "keys/private.pem".into(),
        file_path: "keys/private.pem".into(), start_line: 1, end_line: 1, blob_oid: String::new(),
    };
    for restricted in [true, false] {
        for is_parent in [true, false] {
            let cancelled = Arc::new(AtomicBool::new(false));
            let mut options = WikiGenerationOptions::default();
            let deps = if restricted {
                options.policy = WikiAccessPolicy::new(vec!["web".into()], cancelled.clone());
                &[][..]
            } else { std::slice::from_ref(&dep) };
            options.chapter.is_parent = is_parent;
            options.chapter.parent = Some(("old-parent".into(), "LEGACY_PARENT".into()));
            options.chapter.siblings.push(("old-peer".into(), "LEGACY_PEER".into()));
            options.chapter.children.push(("old-child".into(), "LEGACY_CHILD".into()));
            let (client, server) = mock(vec![answer("[Entry](klado-src://web/main.rs#L1)")]);
            let result = generate_wiki_page_with_options(&options, dir.path(), &oid, None, None, &page, deps,
                std::slice::from_ref(&other), &graph, "LEGACY_GLOSSARY", Some(&base), &service, &client, "mock",
                TaskLanguages { system: Language::ZhCn, output: Language::En }, &cancelled, |_| {}).unwrap().unwrap();
            assert_eq!(result.page.verified_citations.len(), 1);
            let sent = server.join().unwrap();
            let request = sent[0]["messages"].to_string();
            assert!(request.contains(if is_parent { "父页只写整体机制" } else { "叶子页深入解释本功能" }));
            assert!(request.contains("web/main.rs"));
            for excluded in ["LEGACY_", "legacy-page", "private.pem", "old_implementation", "klado-wiki://old-"] {
                assert!(!request.contains(excluded), "{excluded}");
            }
        }
    }
}

#[test]
fn cancel_during_glossary_discards_an_already_generated_overview() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::time::{Duration, Instant};

    let (dir, repo, service) = init_repo();
    write_file(dir.path(), "main.rs", "fn main() {}\n");
    let oid = commit_all(&repo, "overview").to_string();
    let graph = build_directory_fallback_graph(&repo, &oid, None).unwrap();
    let (_, pages) = parse_and_normalize_outline(
        r#"{"pages":[{"kind":"overview"}]}"#,
        &repo,
        &oid,
        None,
        &graph,
        Language::En,
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = crate::ai::ChatClient::new(
        crate::ai::AiProviderSettings {
            enabled: true,
            api_type: crate::ai::AiApiType::ChatCompletions,
            base_url: format!("http://{}", listener.local_addr().unwrap()),
            model: "local-test".into(),
            api_key: "test".into(),
            request_timeout_secs: 10,
            ..Default::default()
        },
        None,
    );
    let cancelled = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for (index, content) in ["# Overview", "Glossary"].into_iter().enumerate() {
                let deadline = Instant::now() + Duration::from_secs(10);
                let mut stream = loop {
                    match listener.accept() {
                        Ok((s, _)) => break s,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            assert!(Instant::now() < deadline);
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(e) => panic!("{e}"),
                    }
                };
                stream.set_nonblocking(false).unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut reader = BufReader::new(&stream);
                let mut length = 0;
                for line in reader.by_ref().lines() {
                    let line = line.unwrap();
                    if line.is_empty() { break; }
                    if let Some((key, value)) = line.split_once(':') && key.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse::<usize>().unwrap();
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let request: Value = serde_json::from_slice(&body).unwrap();
                if index == 0 {
                    assert_eq!(request["tools"].as_array().unwrap().len(), 9);
                } else {
                    assert!(request["tools"].is_null());
                    cancelled.store(true, Ordering::Release);
                }
                let chunk = json!({"choices":[{"delta":{"content":content},"finish_reason":null}]});
                let stop = json!({"choices":[{"delta":{},"finish_reason":"stop"}]});
                let answer = format!("data: {chunk}\n\ndata: {stop}\n\ndata: [DONE]\n\n");
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}", answer.len()).unwrap();
            }
        });
        let result = crate::wiki::agent::generate_wiki_page(
            dir.path(),
            &oid,
            None,
            None,
            &pages[0],
            &[],
            &pages,
            &graph,
            "",
            None,
            &service,
            &client,
            "local-test",
            TaskLanguages {
                system: Language::En,
                output: Language::En,
            },
            &cancelled,
            |_| {},
        )
        .unwrap();
        assert!(cancelled.load(Ordering::Acquire));
        assert!(result.is_none());
    });
}
