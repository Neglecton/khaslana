use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::AtomicBool;

use crate::code_index::{commit_index_path, ensure_commit_index, prune_commit_snapshots};
use crate::git::test_support::git_test_support::{init_repo, write_file};
use crate::types::domain_ui_resources;

use super::citations::{
    format_source_uri, format_symbol_uri, parse_source_uri, parse_symbol_uri, percent_decode_uri,
    percent_encode_uri, verify_and_sanitize_markdown,
};
use super::cluster::{build_cluster_graph, build_directory_fallback_graph, file_stem_root};
use super::staleness::{compute_repo_staleness, compute_symbol_note_staleness};
use super::store::{WikiStore, acquire_wiki_process_lock, clear_repo_wiki_data, wiki_db_path};
use super::symbol_lens::{
    build_symbol_lens, list_file_symbols_tree, list_symbols_in_file, search_wiki_omni,
};
use super::{
    ClusterMode, PageStaleness, WikiDepKind, WikiPageDep, WikiPageKind, WikiPageRecord,
    WikiPageStatus, WikiStateRecord, WikiSymbolNoteRecord, is_sensitive_path, is_test_path,
    is_vendor_or_generated_path, now_unix_millis,
};

mod export_safety;
mod snapshot_safety;
mod engine_safety;
mod workspace;
mod catalog_store;

fn commit_all(repo: &git2::Repository, message: &str) -> String {
    let mut index = repo.index().unwrap();
    index
        .add_all(["*"], git2::IndexAddOption::DEFAULT, None)
        .unwrap();
    index.write().unwrap();
    let tree_id = index.write_tree().unwrap();
    let tree = repo.find_tree(tree_id).unwrap();
    let sig = git2::Signature::now("Tester", "tester@example.com").unwrap();
    let parent = repo
        .head()
        .ok()
        .and_then(|head| head.peel_to_commit().ok());
    let parents: Vec<&git2::Commit<'_>> = parent.iter().collect();
    let oid = repo
        .commit(Some("HEAD"), &sig, &sig, message, &tree, &parents)
        .unwrap();
    oid.to_string()
}

fn sample_page(slug: &str, kind: WikiPageKind, commit_oid: &str, owned: &[&str]) -> WikiPageRecord {
    WikiPageRecord {
        slug: slug.to_string(),
        parent_slug: None,
        order_index: if kind == WikiPageKind::Overview { 0 } else { 1 },
        title: format!("Title {slug}"),
        kind,
        summary: format!("Summary for {slug}"),
        cluster_ids: vec![format!("cluster-{slug}")],
        owned_files: owned.iter().map(|s| (*s).to_string()).collect(),
        focus_symbols: Vec::new(),
        status: WikiPageStatus::Ready,
        base_commit_oid: commit_oid.to_string(),
        language: "zh-CN".to_string(),
        model: "test-model".to_string(),
        prompt_version: 1,
        markdown: format!("# {slug}\n\nDetails about TaskExecutor in src/tasks.rs."),
        verified_citations: Vec::new(),
        invalid_citations: Vec::new(),
        error_message: String::new(),
        generated_at_millis: now_unix_millis(),
        updated_at_millis: now_unix_millis(),
    }
}

#[test]
fn sensitive_test_and_vendor_path_filters_work() {
    assert!(is_sensitive_path(".env"));
    assert!(is_sensitive_path("config/.env.production"));
    assert!(!is_sensitive_path(".env.example"));
    assert!(is_sensitive_path("keys/id_rsa"));
    assert!(!is_sensitive_path("keys/id_rsa.pub"));
    assert!(is_sensitive_path("certs/server.pem"));
    assert!(is_sensitive_path("gcp/service-account.json"));
    // 源码文件 `src/credentials.rs` 不应被误判为敏感凭据文件。
    assert!(!is_sensitive_path("src/credentials.rs"));

    assert!(is_test_path("src/tests/wiki/mod.rs"));
    assert!(is_test_path("pkg/order_test.go"));
    assert!(!is_test_path("src/tasks.rs"));

    assert!(is_vendor_or_generated_path("vendor/foo/bar.go"));
    assert!(is_vendor_or_generated_path("proto/api.pb.rs"));
    assert!(!is_vendor_or_generated_path("src/wiki/cluster.rs"));
    assert_eq!(file_stem_root("src/repository_actions.rs"), "repository");
    assert_eq!(file_stem_root("src/TaskExecutor.ts"), "task");
}

#[test]
fn clustering_is_deterministic_filters_tests_and_falls_back_for_non_ast_repos() {
    let (repo_dir, repo, _service) = init_repo();
    let data = tempfile::tempdir().unwrap();

    // 构造具备跨模块调用、测试文件与 vendor 目录的真实 Rust 仓库。
    write_file(
        repo_dir.path(),
        "src/core/engine.rs",
        "pub struct Engine;\nimpl Engine {\n    pub fn run(&self) { crate::worker::execute(); }\n    pub fn stop(&self) {}\n}\n",
    );
    write_file(
        repo_dir.path(),
        "src/core/state.rs",
        "pub struct AppState { pub ready: bool }\npub fn init_state() -> AppState { AppState { ready: true } }\n",
    );
    write_file(
        repo_dir.path(),
        "src/core/config.rs",
        "pub struct Config { pub timeout: u64 }\npub fn default_config() -> Config { Config { timeout: 30 } }\n",
    );
    write_file(
        repo_dir.path(),
        "src/worker/runner.rs",
        "pub fn execute() { helper(); }\nfn helper() {}\npub fn schedule() { execute(); }\n",
    );
    write_file(
        repo_dir.path(),
        "src/worker/pool.rs",
        "pub struct WorkerPool;\nimpl WorkerPool { pub fn spawn(&self) { super::runner::execute(); } }\n",
    );
    write_file(
        repo_dir.path(),
        "src/worker/queue.rs",
        "pub struct JobQueue;\nimpl JobQueue { pub fn push(&self) {} pub fn pop(&self) {} }\n",
    );
    write_file(
        repo_dir.path(),
        "tests/worker_test.rs",
        "fn test_many_calls() { execute(); execute(); execute(); }\n",
    );
    write_file(
        repo_dir.path(),
        "vendor/third.rs",
        "pub fn third_party_fn() {}\n",
    );

    let commit_oid = commit_all(&repo, "initial");
    let db_path = commit_index_path(data.path(), repo_dir.path(), &commit_oid).unwrap();
    let cancelled = AtomicBool::new(false);
    assert!(ensure_commit_index(repo_dir.path(), &commit_oid, &db_path, &cancelled).unwrap());

    let graph1 = build_cluster_graph(repo_dir.path(), &commit_oid, Some(&db_path)).unwrap();
    let graph2 = build_cluster_graph(repo_dir.path(), &commit_oid, Some(&db_path)).unwrap();
    assert_eq!(graph1, graph2, "相同输入必须产出完全一致的聚类骨架");
    assert_eq!(graph1.mode, ClusterMode::CodeGraph);
    assert!(graph1.clusters.len() >= 2);
    // vendor 目录文件不得混入生产聚类文件集合。
    assert!(
        graph1
            .clusters
            .iter()
            .all(|c| !c.all_files.iter().any(|f| f.starts_with("vendor/")))
    );

    // 验证纯目录降级路径。
    let fallback = build_directory_fallback_graph(&repo, &commit_oid, Some("fallback")).unwrap();
    assert_eq!(fallback.mode, ClusterMode::DirectoryFallback);
    assert!(!fallback.clusters.is_empty());
}

#[test]
fn citations_verify_lines_percent_encode_block_secrets_and_degrade_in_place() {
    let (repo_dir, repo, service) = init_repo();
    let data = tempfile::tempdir().unwrap();

    write_file(
        repo_dir.path(),
        "src/my module.rs",
        "pub struct TaskExecutor;\r\nimpl TaskExecutor {\r\n    pub fn spawn(&self) {}\r\n}\r\n",
    );
    write_file(repo_dir.path(), ".env", "API_KEY=super_secret\n");
    let commit_oid = commit_all(&repo, "add source and secret");

    let db_path = commit_index_path(data.path(), repo_dir.path(), &commit_oid).unwrap();
    let cancelled = AtomicBool::new(false);
    assert!(ensure_commit_index(repo_dir.path(), &commit_oid, &db_path, &cancelled).unwrap());

    // 百分号编码往返验证（含空格、泛型和中文）。
    let encoded = percent_encode_uri("src/my module.rs", true);
    assert_eq!(percent_decode_uri(&encoded), "src/my module.rs");
    let src_uri = format_source_uri("src/my module.rs", Some(1), Some(3));
    let parsed_src = parse_source_uri(&src_uri).unwrap();
    assert_eq!(parsed_src.file_path, "src/my module.rs");
    assert_eq!(parsed_src.start_line, Some(1));
    assert_eq!(parsed_src.end_line, Some(3));

    let sym_uri = format_symbol_uri("Vec<String>::push");
    assert_eq!(
        parse_symbol_uri(&sym_uri).as_deref(),
        Some("Vec<String>::push")
    );

    let md = format!(
        "Valid source: [executor]({src_uri})\n\
         Valid symbol: [TaskExecutor](klado-sym://TaskExecutor)\n\
         Clamped end: [clamped](klado-src://src/my%20module.rs#L2-L99)\n\
         Bad line: [oops](klado-src://src/my%20module.rs#L99)\n\
         Secret: [env](klado-src://.env#L1)\n\
         Bad proto: [xss](javascript:alert(1))\n\
         External: [docs](https://example.com/guide)\n\
         Internal wiki: [overview](klado-wiki://overview)\n"
    );

    let outcome = verify_and_sanitize_markdown(
        &service,
        &repo,
        &commit_oid,
        Some(&db_path),
        "task-scheduler",
        &["src/my module.rs".into(), ".env".into()],
        &md,
    )
    .unwrap();

    // 有效源码、符号与钳制结束行应被保留；敏感路径/越界/恶意协议必须原地降级。
    assert!(outcome.sanitized_markdown.contains(&src_uri));
    assert!(
        outcome
            .sanitized_markdown
            .contains("klado-src://src/my%20module.rs#L2-L4")
    );
    assert!(outcome.sanitized_markdown.contains("klado-wiki://overview"));
    assert!(outcome.sanitized_markdown.contains("`oops`"));
    assert!(outcome.sanitized_markdown.contains("`env`"));
    assert!(outcome.sanitized_markdown.contains("`xss`"));
    assert!(!outcome.sanitized_markdown.contains("javascript:"));
    assert!(
        outcome
            .sanitized_markdown
            .contains("docs (https://example.com/guide)")
    );
    assert!(outcome.verified.len() >= 2);
    assert!(outcome.invalid.len() >= 3);
    // `.env` 不得进入 `deps`。
    assert!(outcome.deps.iter().all(|d| d.file_path != ".env"));
}

#[test]
fn staleness_distinguishes_hunk_direct_touched_indirect_and_base_unavailable() {
    let (repo_dir, repo, _service) = init_repo();
    let data = tempfile::tempdir().unwrap();

    // Commit 1：100 行的大文件 + 被调用模块。
    let mut big_lines: Vec<String> = (1..=80).map(|i| format!("// line {i}")).collect();
    big_lines.push("pub fn critical_entry() { crate::callee::leaf_op(); }".into());
    for i in 82..=100 {
        big_lines.push(format!("// tail {i}"));
    }
    write_file(repo_dir.path(), "src/big.rs", &(big_lines.join("\n") + "\n"));
    write_file(
        repo_dir.path(),
        "src/callee.rs",
        "pub fn leaf_op() { let _x = 1; }\n",
    );
    let base_oid = commit_all(&repo, "base commit");

    // 仅为 base 提交建立快照（模拟生成页时的快照；后续绝不再建 HEAD 快照）。
    let base_db = commit_index_path(data.path(), repo_dir.path(), &base_oid).unwrap();
    let cancelled = AtomicBool::new(false);
    assert!(ensure_commit_index(repo_dir.path(), &base_oid, &base_db, &cancelled).unwrap());

    // 查出 critical_entry 的真实 qualified_name。
    let cands = crate::code_index::find_symbol_candidates(&base_db, "critical_entry").unwrap();
    let entry_qn = cands[0].qualified_name.clone();

    // Commit 2：仅改 `src/big.rs` 第 2 行（远离第 81 行引文区间）且改动 `src/callee.rs`（触发 critical_entry 的 1 跳间接影响）。
    big_lines[1] = "// line 2 edited".into();
    write_file(repo_dir.path(), "src/big.rs", &(big_lines.join("\n") + "\n"));
    write_file(
        repo_dir.path(),
        "src/callee.rs",
        "pub fn leaf_op() { let _x = 2; }\n",
    );
    let _head_oid = commit_all(&repo, "small edit far from citation + callee changed");

    let state = WikiStateRecord {
        repo_path: repo_dir.path().to_string_lossy().into_owned(),
        branch_name: "master".into(),
        outline_commit_oid: base_oid.clone(),
        language: "zh-CN".into(),
        ai_authorized: true,
        ..Default::default()
    };

    // 页面 A：仅 owned `src/big.rs` + 引用区间 L81-L81（未命中第 2 行 hunk）→ 应降级为 Touched！
    let page_touched = sample_page("touched-page", WikiPageKind::Module, &base_oid, &["src/big.rs"]);
    // 页面 B：引用区间 L1-L5（命中第 2 行 hunk）→ Direct！
    let page_direct = sample_page("direct-page", WikiPageKind::Module, &base_oid, &["src/big.rs"]);
    // 页面 C：引用符号 `critical_entry`（其调用的 `src/callee.rs::leaf_op` 改动）→ Indirect！
    let page_indirect = sample_page("indirect-page", WikiPageKind::Module, &base_oid, &[]);
    // 页面 D：基准提交哈希不存在 → BaseUnavailable！
    let page_lost = sample_page(
        "lost-page",
        WikiPageKind::Module,
        "1111111111111111111111111111111111111111",
        &[],
    );

    let mut deps: HashMap<String, Vec<WikiPageDep>> = HashMap::new();
    deps.insert(
        "touched-page".into(),
        vec![
            WikiPageDep {
                page_slug: "touched-page".into(),
                dep_kind: WikiDepKind::OwnedFile,
                dep_key: "src/big.rs".into(),
                file_path: "src/big.rs".into(),
                start_line: 0,
                end_line: 0,
                blob_oid: String::new(),
            },
            WikiPageDep {
                page_slug: "touched-page".into(),
                dep_kind: WikiDepKind::CitedFile,
                dep_key: "src/big.rs".into(),
                file_path: "src/big.rs".into(),
                start_line: 81,
                end_line: 81,
                blob_oid: String::new(),
            },
        ],
    );
    deps.insert(
        "direct-page".into(),
        vec![WikiPageDep {
            page_slug: "direct-page".into(),
            dep_kind: WikiDepKind::CitedFile,
            dep_key: "src/big.rs".into(),
            file_path: "src/big.rs".into(),
            start_line: 1,
            end_line: 5,
            blob_oid: String::new(),
        }],
    );
    deps.insert(
        "indirect-page".into(),
        vec![WikiPageDep {
            page_slug: "indirect-page".into(),
            dep_kind: WikiDepKind::CitedSymbol,
            dep_key: entry_qn.clone(),
            file_path: "src/big.rs".into(),
            start_line: 81,
            end_line: 81,
            blob_oid: String::new(),
        }],
    );

    let report = compute_repo_staleness(
        repo_dir.path(),
        data.path(),
        &state,
        &[page_touched, page_direct, page_indirect, page_lost],
        &deps,
    )
    .unwrap();

    assert!(matches!(
        report.pages.get("touched-page"),
        Some(PageStaleness::Touched { .. })
    ));
    assert!(!report.pages["touched-page"].is_actionable_stale());

    assert!(matches!(
        report.pages.get("direct-page"),
        Some(PageStaleness::Direct { .. })
    ));
    assert!(report.pages["direct-page"].is_actionable_stale());

    assert!(matches!(
        report.pages.get("indirect-page"),
        Some(PageStaleness::Indirect { symbols }) if symbols.contains(&entry_qn)
    ));

    assert!(matches!(
        report.pages.get("lost-page"),
        Some(PageStaleness::BaseUnavailable { .. })
    ));

    // 单符号笔记按需懒标脏验证：区间外保持 Fresh，区间内判 Direct。
    let note_fresh = WikiSymbolNoteRecord {
        qualified_name: entry_qn.clone(),
        symbol_name: "critical_entry".into(),
        symbol_kind: "Function".into(),
        file_path: "src/big.rs".into(),
        start_line: 81,
        end_line: 81,
        blob_oid: String::new(),
        module_slug: "overview".into(),
        base_commit_oid: base_oid.clone(),
        language: "zh-CN".into(),
        model: "m".into(),
        prompt_version: 1,
        status: WikiPageStatus::Ready,
        markdown: "doc".into(),
        verified_citations: Vec::new(),
        invalid_citations: Vec::new(),
        error_message: String::new(),
        generated_at_millis: 1,
        updated_at_millis: 1,
    };
    assert_eq!(
        compute_symbol_note_staleness(repo_dir.path(), &note_fresh).unwrap(),
        PageStaleness::Fresh
    );
    let mut note_hit = note_fresh;
    note_hit.start_line = 1;
    note_hit.end_line = 3;
    assert!(matches!(
        compute_symbol_note_staleness(repo_dir.path(), &note_hit).unwrap(),
        PageStaleness::Direct { .. }
    ));
}

#[test]
fn store_persists_fts_prevents_hash_collision_recovers_safely_and_prunes_snapshots() {
    let data = tempfile::tempdir().unwrap();
    let repo_a = data.path().join("repo-a");
    let repo_b = data.path().join("repo-b");
    std::fs::create_dir_all(&repo_a).unwrap();
    std::fs::create_dir_all(&repo_b).unwrap();

    let mut store = WikiStore::open(data.path(), &repo_a).unwrap();
    let st = WikiStateRecord {
        repo_path: repo_a.to_string_lossy().into_owned(),
        branch_name: "main".into(),
        outline_commit_oid: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
        language: "zh-CN".into(),
        ai_authorized: true,
        model: "gpt".into(),
        glossary_summary: "terms".into(),
        cluster_json: "{}".into(),
        outline_json: "{}".into(),
        updated_at_millis: now_unix_millis(),
    };
    let mut generating_with_body = sample_page(
        "overview",
        WikiPageKind::Overview,
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        &["src/tasks.rs"],
    );
    generating_with_body.status = WikiPageStatus::Generating;

    let mut generating_empty = sample_page("empty", WikiPageKind::Module, "", &[]);
    generating_empty.status = WikiPageStatus::Generating;
    generating_empty.markdown.clear();

    store
        .replace_outline_pages(&st, &[generating_with_body, generating_empty], &[])
        .unwrap();

    // 1. 哈希碰撞防护：用另一路径打开同一 db 文件必须拒绝。
    let db_path = wiki_db_path(data.path(), &repo_a);
    let collision_err = WikiStore::open_at_path(&db_path, &repo_b)
        .err()
        .expect("路径不一致应被防碰撞守卫拒绝");
    assert_eq!(
        collision_err.message_key(),
        Some(domain_ui_resources::WIKI_DB_REPO_MISMATCH.key)
    );

    // 2. 有进程内活跃任务时不得自愈；无活跃任务且持锁空时才自愈。
    assert_eq!(store.recover_interrupted_generating(true).unwrap(), 0);
    {
        let _lock = acquire_wiki_process_lock(&db_path).unwrap();
        // 另一任务持有跨进程锁时同样不得误自愈。
        assert_eq!(store.recover_interrupted_generating(false).unwrap(), 0);
    }
    assert_eq!(store.recover_interrupted_generating(false).unwrap(), 2);
    let pages = store.load_pages().unwrap();
    assert_eq!(pages[0].status, WikiPageStatus::Ready);
    assert_eq!(pages[1].status, WikiPageStatus::Pending);

    // 3. FTS5 + 中文回退检索验证。
    let hits = store.search_pages("TaskExecutor", 10).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].slug, "overview");

    // 4. 受保护提交集合只含 outline 与 wiki_pages，不含零散 symbol_notes。
    let protected = store.protected_snapshot_commits().unwrap();
    assert!(protected.contains("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"));
    assert!(protected.contains("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"));
    drop(store);

    // 5. 仅有同名占位文件的目录不属于已验证快照，不得参与回收。
    let snap_root = data
        .path()
        .join("code-index-snapshots")
        .join(crate::ai::review_store::repo_key(&repo_a.to_string_lossy()));
    for oid in [
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        "cccccccccccccccccccccccccccccccccccccccc",
        "dddddddddddddddddddddddddddddddddddddddd",
    ] {
        let dir = snap_root.join(oid);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("index.db"), b"stub").unwrap();
    }
    let removed = prune_commit_snapshots(data.path(), &repo_a, &protected, 2);
    assert_eq!(removed, 0);
    assert!(snap_root.join("cccccccccccccccccccccccccccccccccccccccc/index.db").exists());
    assert!(snap_root.join("dddddddddddddddddddddddddddddddddddddddd/index.db").exists());
    assert!(snap_root.join("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").exists());
    assert!(snap_root.join("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb").exists());

    // 6. 清除本仓库 Wiki 数据应删掉 wiki.db。
    clear_repo_wiki_data(data.path(), &repo_a, None).unwrap();
    assert!(!db_path.exists());
}

#[test]
fn symbol_lens_and_omni_search_assemble_members_calls_and_module_excerpt() {
    let (repo_dir, repo, _service) = init_repo();
    let data = tempfile::tempdir().unwrap();

    write_file(
        repo_dir.path(),
        "src/tasks.rs",
        "/// 统一后台调度器。\npub struct TaskExecutor;\nimpl TaskExecutor {\n    pub fn spawn(&self) { dispatch_inner(); }\n}\nfn dispatch_inner() {}\n",
    );
    write_file(
        repo_dir.path(),
        "src/app.rs",
        "pub fn boot(exec: &crate::tasks::TaskExecutor) { exec.spawn(); }\n",
    );
    let commit_oid = commit_all(&repo, "tasks and boot");
    let db_path = commit_index_path(data.path(), repo_dir.path(), &commit_oid).unwrap();
    let cancelled = AtomicBool::new(false);
    assert!(ensure_commit_index(repo_dir.path(), &commit_oid, &db_path, &cancelled).unwrap());

    let mut wiki_store = WikiStore::open(data.path(), repo_dir.path()).unwrap();
    let st = WikiStateRecord {
        repo_path: repo_dir.path().to_string_lossy().into_owned(),
        branch_name: "master".into(),
        outline_commit_oid: commit_oid.clone(),
        language: "zh-CN".into(),
        ai_authorized: false,
        ..Default::default()
    };
    let page = sample_page("task-scheduler", WikiPageKind::Module, &commit_oid, &["src/tasks.rs"]);
    let deps = vec![WikiPageDep {
        page_slug: "task-scheduler".into(),
        dep_kind: WikiDepKind::OwnedFile,
        dep_key: "src/tasks.rs".into(),
        file_path: "src/tasks.rs".into(),
        start_line: 0,
        end_line: 0,
        blob_oid: String::new(),
    }];
    wiki_store.replace_outline_pages(&st, &[page], &deps).unwrap();

    // 0 Token 组装 `TaskExecutor` 的 Symbol Wiki Lens。
    let lens = build_symbol_lens(
        repo_dir.path(),
        &commit_oid,
        &db_path,
        Some(&wiki_store),
        "TaskExecutor",
    )
    .unwrap();
    assert_eq!(lens.name, "TaskExecutor");
    assert_eq!(lens.file_path, "src/tasks.rs");
    assert_eq!(lens.module_slug.as_deref(), Some("task-scheduler"));
    assert!(lens.module_excerpt.as_deref().unwrap_or("").contains("TaskExecutor"));
    assert!(!lens.source_lines.is_empty());

    // 文件内符号与左侧符号树查询。
    let file_syms = list_symbols_in_file(&db_path, "src/tasks.rs", &HashSet::new()).unwrap();
    assert!(file_syms.iter().any(|s| s.name == "TaskExecutor"));
    let tree = list_file_symbols_tree(&db_path, Some(&wiki_store), false, 50).unwrap();
    assert!(tree.iter().any(|g| g.file_path == "src/tasks.rs"));

    // 全维本地搜索同时命中符号、Wiki 章节与文件。
    let omni = search_wiki_omni(Some(&db_path), Some(&wiki_store), "TaskExecutor", 10).unwrap();
    assert!(!omni.symbols.is_empty());
    assert!(!omni.pages.is_empty());
    let omni_file = search_wiki_omni(Some(&db_path), Some(&wiki_store), "tasks.rs", 10).unwrap();
    assert!(omni_file.files.iter().any(|f| f.file_path == "src/tasks.rs"));
    let _ = Path::new("ok");
}

#[test]
fn outline_normalization_handles_fences_chinese_slugs_cycles_and_hallucinations() {
    let (repo_dir, repo, _service) = init_repo();
    let data = tempfile::tempdir().unwrap();
    write_file(
        repo_dir.path(),
        "src/tasks.rs",
        "pub struct TaskExecutor;\nimpl TaskExecutor { pub fn spawn(&self) {} }\n",
    );
    write_file(repo_dir.path(), ".env", "SECRET=1\n");
    let commit_oid = commit_all(&repo, "init");
    let db_path = commit_index_path(data.path(), repo_dir.path(), &commit_oid).unwrap();
    let cancelled = AtomicBool::new(false);
    assert!(ensure_commit_index(repo_dir.path(), &commit_oid, &db_path, &cancelled).unwrap());
    let graph = build_cluster_graph(repo_dir.path(), &commit_oid, Some(&db_path)).unwrap();

    // 刻意构造：带 markdown 围栏 + 全中文 slug + parent 成环 + 幻觉文件/符号 + 敏感文件 .env。
    let raw = r#"说明文字
```json
{
  "project_summary": "测试项目",
  "pages": [
    {
      "slug": "总览",
      "parent_slug": null,
      "title": "项目总览",
      "kind": "overview",
      "summary": "总览摘要",
      "cluster_ids": [],
      "owned_files": ["src/tasks.rs", "src/not_exists.rs", ".env"],
      "focus_symbols": ["TaskExecutor", "GhostSymbol"]
    },
    {
      "slug": "任务模块",
      "parent_slug": "子模块",
      "title": "任务调度",
      "kind": "flow",
      "summary": "应被规范化为 module",
      "cluster_ids": [],
      "owned_files": ["src/tasks.rs"],
      "focus_symbols": []
    },
    {
      "slug": "子模块",
      "parent_slug": "任务模块",
      "title": "二级节点",
      "kind": "module",
      "summary": "环父节点应被断开",
      "cluster_ids": [],
      "owned_files": [],
      "focus_symbols": []
    }
  ]
}
```
收尾文字"#;

    let (summary, pages) = super::prompt::parse_and_normalize_outline(
        raw,
        &repo,
        &commit_oid,
        Some(&db_path),
        &graph,
        crate::language::Language::ZhCn,
    )
    .unwrap();

    assert_eq!(summary, "测试项目");
    assert_eq!(pages.len(), 3);
    assert_eq!(pages[0].slug, "overview");
    assert_eq!(pages[0].kind, WikiPageKind::Overview);
    assert_eq!(pages[0].owned_files, vec!["src/tasks.rs".to_string()]);
    assert!(pages[0].focus_symbols.iter().all(|s| !s.contains("GhostSymbol")));
    assert_eq!(pages[1].slug, "module-1");
    assert_eq!(pages[1].kind, WikiPageKind::Module);
    assert_eq!(pages[2].slug, "module-2");
    // 互为父节点的环必须被断开，二者均不得残留环形 parent。
    assert!(pages[1].parent_slug.is_none());
    assert!(pages[2].parent_slug.is_none());
}

#[test]
fn commit_tools_block_sensitive_paths_and_agent_generates_outline_page_and_symbol_note() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::time::{Duration, Instant};

    let (repo_dir, repo, service) = init_repo();
    let data = tempfile::tempdir().unwrap();
    write_file(
        repo_dir.path(),
        "src/tasks.rs",
        "pub struct TaskExecutor;\nimpl TaskExecutor {\n    pub fn spawn(&self) {}\n}\n",
    );
    write_file(repo_dir.path(), ".env", "TOKEN=top_secret\n");
    let commit_oid = commit_all(&repo, "tasks and env");
    let db_path = commit_index_path(data.path(), repo_dir.path(), &commit_oid).unwrap();
    let cancelled = AtomicBool::new(false);
    assert!(ensure_commit_index(repo_dir.path(), &commit_oid, &db_path, &cancelled).unwrap());

    // 1. 验证 CommitReadOnlyTools 严格拒绝敏感文件 .env，并正常读取源码。
    let mut tools = crate::ai::commit_tools::CommitReadOnlyTools::new(
        repo_dir.path().to_path_buf(),
        commit_oid.clone(),
        Some(db_path.clone()),
        Some(data.path().to_path_buf()),
        crate::ai::commit_tools::CommitToolsConfig {
            max_result_chars: 6_000,
            block_sensitive_paths: true,
        },
    );
    let err = tools
        .dispatch_in(
            &service,
            &repo,
            "read_lines",
            r#"{"path":".env","start":1,"end":5}"#,
            &cancelled,
            crate::language::Language::ZhCn,
        )
        .unwrap_err();
    assert!(err.to_string().contains("敏感路径"));

    let ok_src = tools
        .dispatch_in(
            &service,
            &repo,
            "read_lines",
            r#"{"path":"src/tasks.rs","start":1,"end":4}"#,
            &cancelled,
            crate::language::Language::ZhCn,
        )
        .unwrap();
    assert!(ok_src.contains("TaskExecutor"));

    // 2. 启动本地回环 Mock SSE 服务，依次响应：
    //    (a) 大纲规划首次非法 JSON → 触发自纠重试；(b) 大纲合法 JSON；
    //    (c) 总览页正文（含真实与幻觉引文）；(d) 术语表提炼短请求；(e) 单符号深度解读。
    let sse = |content: &str| {
        let chunk = serde_json::json!({
            "choices": [{ "delta": { "content": content }, "finish_reason": serde_json::Value::Null }]
        });
        let end = serde_json::json!({
            "choices": [{ "delta": {}, "finish_reason": "stop" }]
        });
        format!("data: {chunk}\n\ndata: {end}\n\ndata: [DONE]\n\n")
    };
    let outline_json = r#"{"project_summary":"Demo","pages":[{"slug":"overview","parent_slug":null,"title":"项目总览","kind":"overview","summary":"总览","cluster_ids":[],"owned_files":["src/tasks.rs"],"focus_symbols":[]}]}"#;
    let responses = vec![
        sse("not json at all"),
        sse(outline_json),
        sse("# 项目总览\n\n核心调度见 [TaskExecutor](klado-src://src/tasks.rs#L1-L4) 与 [无效](klado-src://src/nope.rs#L1)。"),
        sse("- TaskExecutor: 后台任务调度器"),
        sse("`TaskExecutor` 负责统一隔离调度，见 [spawn](klado-src://src/tasks.rs#L3)。"),
    ];

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    listener.set_nonblocking(true).unwrap();
    let server = std::thread::spawn(move || {
        for body in responses {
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
            let mut buf = Vec::new();
            let header_end = loop {
                let mut tmp = [0u8; 4096];
                let n = stream.read(&mut tmp).unwrap();
                buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break pos + 4;
                }
            };
            let headers = std::str::from_utf8(&buf[..header_end]).unwrap();
            let len = headers
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().unwrap())
                })
                .unwrap_or(0);
            while buf.len() < header_end + len {
                let mut tmp = [0u8; 4096];
                let n = stream.read(&mut tmp).unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .unwrap();
        }
    });

    let settings = crate::ai::AiProviderSettings {
        enabled: true,
        api_type: crate::ai::AiApiType::ChatCompletions,
        base_url,
        model: "mock-wiki".into(),
        api_key: "sk-test".into(),
        temperature: 0.2,
        max_tokens: 4096,
        request_timeout_secs: 15,
        reasoning_effort: None,
    };
    let client = crate::ai::ChatClient::new(settings, None);
    let graph = build_cluster_graph(repo_dir.path(), &commit_oid, Some(&db_path)).unwrap();
    let languages = crate::language::TaskLanguages {
        system: crate::language::Language::ZhCn,
        output: crate::language::Language::ZhCn,
    };

    // 规划大纲（含第 1 次失败自纠重试）。
    let (proj_summary, pages) = super::agent::plan_wiki_outline(
        repo_dir.path(),
        &commit_oid,
        Some(&db_path),
        &graph,
        &client,
        languages,
        &cancelled,
    )
    .unwrap()
    .expect("应成功规划大纲");
    assert_eq!(proj_summary, "Demo");
    assert_eq!(pages.len(), 1);

    // 生成总览页 + 独立术语表 + 引文校验降级。
    let generated = super::agent::generate_wiki_page(
        repo_dir.path(),
        &commit_oid,
        Some(&db_path),
        Some(data.path()),
        &pages[0],
        &[],
        &pages,
        &graph,
        "",
        None,
        &service,
        &client,
        "mock-wiki",
        languages,
        &cancelled,
        |_| {},
    )
    .unwrap()
    .expect("应成功生成总览页");
    assert_eq!(generated.page.status, WikiPageStatus::Ready);
    assert!(generated.page.markdown.contains("klado-src://src/tasks.rs#L1-L4"));
    assert!(generated.page.markdown.contains("`无效`"));
    assert_eq!(generated.page.verified_citations.len(), 1);
    assert_eq!(generated.page.invalid_citations.len(), 1);
    assert!(
        generated
            .glossary_summary
            .as_deref()
            .unwrap_or("")
            .contains("TaskExecutor")
    );

    // 单符号 4 轮紧预算 AI 深度解读。
    let lens = build_symbol_lens(repo_dir.path(), &commit_oid, &db_path, None, "TaskExecutor").unwrap();
    let note = super::agent::generate_symbol_note(
        repo_dir.path(),
        &commit_oid,
        Some(&db_path),
        Some(data.path()),
        &lens,
        generated.glossary_summary.as_deref().unwrap_or(""),
        &service,
        &client,
        "mock-wiki",
        languages,
        &cancelled,
        |_| {},
    )
    .unwrap()
    .expect("应成功生成单符号解读");
    assert_eq!(note.status, WikiPageStatus::Ready);
    assert_eq!(note.verified_citations.len(), 1);

    server.join().unwrap();
}

#[test]
fn incremental_diff_blocks_secrets_extracts_real_hunks_and_citations_preserve_inline_code() {
    let (repo_dir, repo, service) = init_repo();
    let data = tempfile::tempdir().unwrap();

    // 构造 90 行源码文件，确保后续改动发生在第 40 行之后，同时包含敏感文件。
    let mut lines: Vec<String> = (1..=90).map(|i| format!("// line {i}")).collect();
    lines[79] = "pub fn target_line_80() -> i32 { 1 }".into();
    write_file(repo_dir.path(), "src/deep.rs", &(lines.join("\n") + "\n"));
    write_file(repo_dir.path(), ".env.production", "DB_PASS=old_secret\n");
    let old_oid = commit_all(&repo, "c1");

    lines[79] = "pub fn target_line_80() -> i32 { 42 }".into();
    write_file(repo_dir.path(), "src/deep.rs", &(lines.join("\n") + "\n"));
    write_file(repo_dir.path(), ".env.production", "DB_PASS=leaked_super_secret\n");
    write_file(repo_dir.path(), "keys/id_rsa", "-----BEGIN RSA PRIVATE KEY-----\n");
    let new_oid = commit_all(&repo, "c2");

    // 1. `owned_files` 为空（总览页模式）时绝不能泄露 `.env.production` 或 `id_rsa`。
    let overview_diff = super::agent::build_incremental_diff_summary(
        &service,
        &repo,
        &old_oid,
        &new_oid,
        &[],
        &[],
        None,
    )
    .expect("非敏感文件改动应产出摘要");
    assert!(overview_diff.contains("src/deep.rs"));
    assert!(!overview_diff.contains(".env.production"));
    assert!(!overview_diff.contains("id_rsa"));
    assert!(!overview_diff.contains("leaked_super_secret"));

    // 2. 模块页模式必须提取第 80 行真实 Hunk，且即便 `owned_files` 误含敏感路径也必须拦截。
    let module_diff = super::agent::build_incremental_diff_summary(
        &service,
        &repo,
        &old_oid,
        &new_oid,
        &["src/deep.rs".into(), ".env.production".into()],
        &[],
        None,
    )
    .expect("应提取出模块真实 Hunk");
    assert!(module_diff.contains("@@"));
    assert!(module_diff.contains("+pub fn target_line_80() -> i32 { 42 }"));
    assert!(!module_diff.contains("leaked_super_secret"));

    // 3. 引文规范化保留内联代码反引号、含下标方括号与表格单元格转义，`::` 不被编码为 `%3A`。
    assert_eq!(
        format_symbol_uri("khaslana::tasks::TaskExecutor"),
        "klado-sym://khaslana::tasks::TaskExecutor"
    );
    let db_path = commit_index_path(data.path(), repo_dir.path(), &new_oid).unwrap();
    let cancelled = AtomicBool::new(false);
    assert!(ensure_commit_index(repo_dir.path(), &new_oid, &db_path, &cancelled).unwrap());

    let md = "Clamp with brackets: [`ops[0]`](klado-src://src/deep.rs#L78-L999)\n\n\
              | Col A | Col B |\n\
              | --- | --- |\n\
              | [bad\\|pipe](javascript:alert(1)) | [ext\\|doc](https://a.com/guide) |\n";
    let verified = verify_and_sanitize_markdown(
        &service,
        &repo,
        &new_oid,
        Some(&db_path),
        "deep-mod",
        &["src/deep.rs".into()],
        md,
    )
    .unwrap();
    assert!(
        verified
            .sanitized_markdown
            .contains("[`ops[0]`](klado-src://src/deep.rs#L78-L90)"),
        "改写目标 URI 时必须原样保留行内反引号与下标方括号: {}",
        verified.sanitized_markdown
    );
    assert!(verified.sanitized_markdown.contains("`bad\\|pipe`"));
    assert!(verified.sanitized_markdown.contains("ext\\|doc (https://a.com/guide)"));
}

#[test]
fn omni_search_escapes_like_wildcards_and_skips_huge_vendor_files_before_limit() {
    let (repo_dir, repo, _service) = init_repo();
    let data = tempfile::tempdir().unwrap();

    // 在 vendor 生成文件塞入大量符号使其 COUNT(*) 排第一，验证不会把 limit=1 的生产文件结果挤空。
    let mut huge_vendor = String::new();
    for i in 0..20 {
        huge_vendor.push_str(&format!("pub fn gen_fn_{i}() {{}}\n"));
    }
    write_file(repo_dir.path(), "vendor/huge.pb.rs", &huge_vendor);
    write_file(repo_dir.path(), "src/my_task.rs", "pub fn run_my_task() {}\n");
    write_file(repo_dir.path(), "src/myxtask.rs", "pub fn run_other() {}\n");
    let oid = commit_all(&repo, "vendor and underscore");

    let db_path = commit_index_path(data.path(), repo_dir.path(), &oid).unwrap();
    let cancelled = AtomicBool::new(false);
    assert!(ensure_commit_index(repo_dir.path(), &oid, &db_path, &cancelled).unwrap());

    let mut store = WikiStore::open(data.path(), repo_dir.path()).unwrap();
    let st = WikiStateRecord {
        repo_path: repo_dir.path().to_string_lossy().into_owned(),
        branch_name: "master".into(),
        outline_commit_oid: oid.clone(),
        language: "zh-CN".into(),
        ..Default::default()
    };
    let p1 = sample_page("p-under", WikiPageKind::Module, &oid, &["src/my_task.rs"]);
    let mut p2 = sample_page("p-other", WikiPageKind::Module, &oid, &["src/myxtask.rs"]);
    p2.order_index = 2;
    p2.title = "myxtask doc".into();
    p2.markdown = "myxtask body".into();
    store.replace_outline_pages(&st, &[p1, p2], &[]).unwrap();

    // 1. limit=1 空查询仍能越过 `vendor/huge.pb.rs` 返回真实生产源码文件。
    let top1 = search_wiki_omni(Some(&db_path), Some(&store), "", 1).unwrap();
    assert_eq!(top1.files.len(), 1);
    assert!(!top1.files[0].file_path.starts_with("vendor/"));

    // 2. `_` 不得充当 SQL LIKE 单字符通配符误匹配 `myxtask`。
    let exact = search_wiki_omni(Some(&db_path), Some(&store), "my_task", 5).unwrap();
    assert_eq!(exact.files.len(), 1);
    assert_eq!(exact.files[0].file_path, "src/my_task.rs");
    assert!(exact.pages.iter().all(|p| p.slug != "p-other"));

    // 3. 轻量目录预载 `load_page_catalog` 顺序返回所有章节摘要（供 Ctrl+P 预载）。
    let catalog = store.load_page_catalog().unwrap();
    assert_eq!(catalog.len(), 2);
    assert_eq!(catalog[0].slug, "p-under");
}

#[test]
fn incremental_diff_includes_cited_files_and_indirect_1hop_neighbors() {
    let (repo_dir, repo, service) = init_repo();
    let data = tempfile::tempdir().unwrap();

    // `src/core.rs` 归属当前模块；`src/shared.rs` 为跨模块引文文件；`src/caller.rs` 在 1 跳调用链上调用 `core_entry`。
    write_file(
        repo_dir.path(),
        "src/core.rs",
        "pub fn core_entry() -> i32 { 1 }\n",
    );
    write_file(
        repo_dir.path(),
        "src/shared.rs",
        "pub fn shared_helper() -> i32 { 10 }\n",
    );
    write_file(
        repo_dir.path(),
        "src/caller.rs",
        "use crate::core::core_entry;\npub fn invoke_core() -> i32 { core_entry() + 1 }\n",
    );
    let old_oid = commit_all(&repo, "base");

    let old_db = commit_index_path(data.path(), repo_dir.path(), &old_oid).unwrap();
    let cancelled = AtomicBool::new(false);
    assert!(ensure_commit_index(repo_dir.path(), &old_oid, &old_db, &cancelled).unwrap());
    let core_qn = crate::code_index::find_symbol_candidates(&old_db, "core_entry")
        .unwrap()
        .into_iter()
        .next()
        .expect("应索引 core_entry")
        .qualified_name;

    // 仅改动跨模块引用文件与 1 跳调用方文件，模块自身 `owned_files` (`src/core.rs`) 不变。
    write_file(
        repo_dir.path(),
        "src/shared.rs",
        "pub fn shared_helper() -> i32 { 20 }\n",
    );
    write_file(
        repo_dir.path(),
        "src/caller.rs",
        "use crate::core::core_entry;\npub fn invoke_core() -> i32 { core_entry() + 99 }\n",
    );
    let new_oid = commit_all(&repo, "change cited and indirect caller");

    let deps = vec![
        WikiPageDep {
            page_slug: "core-mod".into(),
            dep_kind: WikiDepKind::CitedFile,
            dep_key: "src/shared.rs".into(),
            file_path: "src/shared.rs".into(),
            start_line: 1,
            end_line: 1,
            blob_oid: String::new(),
        },
        WikiPageDep {
            page_slug: "core-mod".into(),
            dep_kind: WikiDepKind::CitedSymbol,
            dep_key: core_qn,
            file_path: "src/core.rs".into(),
            start_line: 1,
            end_line: 1,
            blob_oid: String::new(),
        },
    ];

    let summary = super::agent::build_incremental_diff_summary(
        &service,
        &repo,
        &old_oid,
        &new_oid,
        &["src/core.rs".into()],
        &deps,
        Some(&old_db),
    )
    .expect("跨模块引文与 1 跳间接调用方变更均应命中增量 Diff 摘要");
    assert!(summary.contains("src/shared.rs"), "应包含跨模块 CitedFile 变更: {summary}");
    assert!(summary.contains("+pub fn shared_helper() -> i32 { 20 }"));
    assert!(summary.contains("[indirect-1hop] src/caller.rs"), "应标记并包含 1 跳间接调用方变更: {summary}");
    assert!(summary.contains("+pub fn invoke_core() -> i32 { core_entry() + 99 }"));
}

#[test]
fn vendor_filter_hub_dampening_prompt_skeleton_and_all_files_normalization() {
    // 1. 源码根下的重名业务目录（src/target, crates/core/src/build, src/gen）不应被误杀，
    //    而根级或包级构建产物目录与绝对第三方目录仍被正确排除。
    assert!(!is_vendor_or_generated_path("src/target/mod.rs"));
    assert!(!is_vendor_or_generated_path("crates/core/src/build/plan.rs"));
    assert!(!is_vendor_or_generated_path("src/gen/id.rs"));
    assert!(is_vendor_or_generated_path("target/debug/klado.exe"));
    assert!(is_vendor_or_generated_path("packages/web/dist/index.js"));
    assert!(is_vendor_or_generated_path("build/output.rs"));
    assert!(is_vendor_or_generated_path("src/vendor/third.rs"));

    // 2. Hub Dampening：高入度公共底座文件耦合权明显低于低入度业务私有文件。
    let private_w = super::cluster::dampened_coupling_weight(2, 3);
    let hub_w = super::cluster::dampened_coupling_weight(2, 24);
    assert!(
        hub_w < private_w / 2,
        "高入度公共底座应显著降权: private={private_w}, hub={hub_w}"
    );

    // 3. 大纲规范化必须把 `cluster.all_files`（超过 top_files 15 项之后的文件）全部纳入 `owned_files`，
    //    同时 `page_generation_messages` 为 Overview/Module 使用差异化 System Prompt 并注入符号定位与依赖样本符号。
    let (repo_dir, repo, _service) = init_repo();
    let mut all_files = Vec::new();
    for i in 0..18 {
        let rel = format!("src/mod_a/file_{i:02}.rs");
        write_file(repo_dir.path(), &rel, &format!("pub fn f_{i}() {{}}\n"));
        all_files.push(rel);
    }
    let oid = commit_all(&repo, "18 files in one cluster");

    let mut symbol_locations = std::collections::BTreeMap::new();
    symbol_locations.insert(
        "demo.src.mod_a.file_00.f_0".into(),
        "src/mod_a/file_00.rs:L1-L1".into(),
    );
    let cluster = super::ModuleCluster {
        id: "cluster-mod-a".into(),
        suggested_name: "src/mod_a".into(),
        file_count: all_files.len(),
        symbol_count: 18,
        top_files: all_files.iter().take(15).cloned().collect(),
        all_files: all_files.clone(),
        entry_symbols: vec!["demo.src.mod_a.file_00.f_0".into()],
        symbol_locations,
        outbound_deps: vec![super::ModuleDepEdge {
            target_cluster_id: "cluster-core".into(),
            edge_count: 7,
            sample_symbols: vec!["dispatch".into(), "execute".into()],
        }],
        ..Default::default()
    };
    let graph = super::RepoClusterGraph {
        commit_oid: oid.clone(),
        clusters: vec![cluster],
        ..Default::default()
    };

    let raw_outline = r#"{
        "project_summary": "Demo",
        "pages": [
            {"slug": "overview", "title": "总览", "kind": "overview", "summary": "s", "cluster_ids": []},
            {"slug": "mod-a", "title": "模块 A", "kind": "module", "summary": "m", "cluster_ids": ["cluster-mod-a"]}
        ]
    }"#;
    let (_, pages) = super::prompt::parse_and_normalize_outline(
        raw_outline,
        &repo,
        &oid,
        None,
        &graph,
        crate::language::Language::ZhCn,
    )
    .unwrap();
    assert_eq!(
        pages[1].owned_files.len(),
        18,
        "第 16~18 个文件必须全部归属到模块页"
    );

    let langs = crate::language::TaskLanguages {
        system: crate::language::Language::ZhCn,
        output: crate::language::Language::ZhCn,
    };
    let overview_msgs = super::prompt::page_generation_messages(
        &pages[0],
        &pages,
        &graph,
        "",
        &[("README.md".into(), "# Demo Project".into())],
        Some("DEEP_GRAPH_MARKER"),
        None,
        langs,
    );
    let module_msgs = super::prompt::page_generation_messages(
        &pages[1],
        &pages,
        &graph,
        "",
        &[],
        Some("- demo.src.mod_a.file_00.f_0 (src/mod_a/file_00.rs:L1-L1)\n  -> demo.src.core.dispatch (src/core.rs:L10-L30)"),
        None,
        langs,
    );
    fn msg_text(m: &crate::ai::client::AgentChatMessage) -> &str {
        match m {
            crate::ai::client::AgentChatMessage::System(s)
            | crate::ai::client::AgentChatMessage::User(s) => s.as_str(),
            _ => "",
        }
    }
    assert_ne!(msg_text(&overview_msgs[0]), msg_text(&module_msgs[0]), "Overview 与 Module 应使用差异化 System Prompt");
    assert!(msg_text(&overview_msgs[1]).contains("# Demo Project"), "Overview 应预喂 README 元信息");
    for excluded in ["DEEP_GRAPH_MARKER", "Multi-Hop Downstream", "via: dispatch", "klado-wiki://", "Wiki Directory"] {
        assert!(!msg_text(&overview_msgs[1]).contains(excluded), "{excluded}");
    }
    let mod_user = msg_text(&module_msgs[1]);
    assert!(mod_user.contains("src/mod_a/file_00.rs:L1-L1"), "模块骨架应包含符号行号定位");
    assert!(mod_user.contains("via: dispatch, execute"), "模块骨架应包含依赖样本符号");
    assert!(mod_user.contains("下游调用图线索") && mod_user.contains("demo.src.core.dispatch"));
    assert!(!mod_user.contains("Wiki Directory") && !mod_user.contains("klado-wiki://"));
    assert!(!mod_user.contains("trace_path"));
}

#[test]
fn chapter_roles_share_the_preview_and_override_writing_preferences_in_both_languages() {
    use crate::ai::client::AgentChatMessage;
    use crate::language::{Language, TaskLanguages};
    use super::preferences::WikiPrompt;
    use super::prompt::{page_generation_messages_with_options, wiki_system_prompt};

    let page = sample_page("wiki", WikiPageKind::Module, "base", &["src/wiki.rs"]);
    let mut options = super::agent::WikiGenerationOptions { template: "api".into(), ..Default::default() };
    options.preferences.page.max_rounds = 37;
    options.preferences.prompts.insert("module".into(), WikiPrompt::Replace("CUSTOM_MODULE".into()));
    options.preferences.prompts.insert("incremental".into(), WikiPrompt::Append("CUSTOM_UPDATE".into()));
    for (system, output, parent, leaf, template, budget) in [
        (Language::ZhCn, Language::En, "父页只写整体机制", "叶子页深入解释本功能", "路由", "37 轮"),
        (Language::En, Language::ZhCn, "Parent chapter", "Leaf chapter", "routes", "37 rounds"),
    ] {
        let languages = TaskLanguages { system, output };
        let preview = wiki_system_prompt(&options.preferences, "incremental", languages, "api", false);
        assert!(preview.contains(parent) && preview.contains(leaf));
        for is_parent in [true, false] {
            options.chapter.is_parent = is_parent;
            let messages = page_generation_messages_with_options(&options, &page, true, &Default::default(), "", &[],
                None, Some(("OLD_BODY", "RECENT_CHANGE")), languages);
            let AgentChatMessage::System(rules) = &messages[0] else { panic!() };
            let (role, other) = if is_parent { (parent, leaf) } else { (leaf, parent) };
            assert!(!rules.contains(other));
            for expected in [role, "CUSTOM_MODULE", "CUSTOM_UPDATE", template, budget, "400000", "klado-src://",
                "klado-wiki://", "has_more", languages.output_instruction()]
            {
                assert!(rules.contains(expected) && preview.contains(expected), "{expected}");
            }
            assert!(rules.find(role).unwrap() > rules.find("CUSTOM_UPDATE").unwrap());
            let AgentChatMessage::User(identity) = &messages[1] else { panic!() };
            assert!(!identity.contains("OLD_BODY") && !identity.contains("RECENT_CHANGE"));
        }
        for slot in ["symbol", "overview"] {
            let other = wiki_system_prompt(&options.preferences, slot, languages, "api", false);
            assert!(!other.contains(parent) && !other.contains(leaf) && !other.contains("CUSTOM_MODULE"));
        }
    }
}

#[test]
fn chapter_context_bounds_large_inputs_and_only_links_to_the_relevant_tree_neighbors() {
    use crate::ai::client::AgentChatMessage;
    use super::prompt::{join_wiki_context, page_generation_messages_with_options};

    let mut page = sample_page("wiki", WikiPageKind::Module, "base", &["src/wiki.rs"]);
    page.summary = format!("{}SUMMARY_END", "实".repeat(5_000));
    page.focus_symbols = vec!["entry".into(), "x".repeat(10_000)];
    let mut options = super::agent::WikiGenerationOptions::default();
    options.chapter.parent = Some(("root".into(), "Parent title".into()));
    options.chapter.siblings = vec![("next".into(), "Next title".into()), ("wiki".into(), "SELF".into()),
        ("bad/slug".into(), "INVALID".into()), ("next".into(), "DUPLICATE".into())];
    options.chapter.children = (0..500).map(|n| (format!("child-{n}"), format!("Topic {}TITLE_END", "字".repeat(200)))).collect();
    let old = format!("OLD_BODY {}OLD_END", "旧".repeat(80_000));
    let diff = format!("RECENT_CHANGE {}DIFF_END", "改".repeat(40_000));
    let downstream = format!("LOCAL_EXECUTION {}GRAPH_END", "x".repeat(40_000));
    for parent in [true, false] {
        options.chapter.is_parent = parent;
        let messages = join_wiki_context(page_generation_messages_with_options(&options, &page, true,
            &Default::default(), "GLOSSARY", &[], Some(&downstream), Some((&old, &diff)), Default::default()));
        let AgentChatMessage::System(rules) = &messages[0] else { panic!() };
        let AgentChatMessage::User(input) = &messages[1] else { panic!() };
        assert!(!rules.contains("覆盖完整下游调用链") && !rules.contains("full downstream call-chain"));
        assert!(input.contains("src/wiki.rs") && input.contains("entry") && input.contains("RECENT_CHANGE"));
        for forbidden in ["SUMMARY_END", "TITLE_END", "child-499", "OLD_END", "DIFF_END", "GRAPH_END",
            "Wiki Directory", "SELF", "INVALID", "DUPLICATE", "trace_path"]
        {
            assert!(!input.contains(forbidden), "{forbidden}");
        }
        if parent {
            assert!(input.contains("klado-wiki://child-0") && input.contains("Topic"));
            assert!(input.chars().count() < 8_000);
            for forbidden in ["Parent title", "Next title", "LOCAL_EXECUTION", "GLOSSARY", "OLD_BODY"] {
                assert!(!input.contains(forbidden), "{forbidden}");
            }
        } else {
            assert!(input.contains("klado-wiki://root") && input.contains("klado-wiki://next"));
            assert_eq!(input.matches("klado-wiki://").count(), 2);
            assert!(input.contains("LOCAL_EXECUTION") && input.contains("GLOSSARY") && input.contains("OLD_BODY"));
        }
    }
}

#[test]
fn large_overview_does_not_replay_the_directory_or_full_previous_document() {
    let overview = sample_page("overview", WikiPageKind::Overview, "base", &[]);
    let chapters = (0..500).map(|n| sample_page(&format!("large-catalog-{n}"), WikiPageKind::Module, "base", &[]))
        .collect::<Vec<_>>();
    let existing = format!("Intro {}OLD_END", "段".repeat(10_000));
    let diff = format!("Changes {}DIFF_END", "x".repeat(24_000));
    let langs = crate::language::TaskLanguages::default();
    let messages = super::prompt::page_generation_messages(&overview, &chapters, &Default::default(), "OLD_GLOSSARY",
        &[], Some("DEEP_GRAPH"), Some((&existing, &diff)), langs);
    let crate::ai::client::AgentChatMessage::User(input) = &messages[1] else { panic!() };
    assert!(input.contains("Intro") && input.contains("Changes") && input.chars().count() < 6_000);
    for marker in ["large-catalog-", "OLD_END", "DIFF_END", "DEEP_GRAPH", "OLD_GLOSSARY"] {
        assert!(!input.contains(marker));
    }
    let glossary = super::prompt::glossary_summary_prompts("Brief", &chapters, langs);
    assert!(glossary[1].content.len() < 4_200 && !glossary[1].content.contains("large-catalog-499"));
}

#[test]
fn wiki_ai_budget_aligned_with_review_and_downstream_tree_handles_multihop_cycles_and_secrets() {
    // 1. 页面与单符号预算统一对齐 AI 评审高上限。
    assert_eq!(super::agent::WIKI_PAGE_MAX_TOOL_ROUNDS, 120);
    assert_eq!(super::agent::WIKI_PAGE_MAX_TOOL_CALLS, 120);
    assert_eq!(super::agent::WIKI_PAGE_MAX_TOTAL_TOOL_CHARS, 400_000);
    assert_eq!(super::agent::SYMBOL_NOTE_MAX_TOOL_ROUNDS, 120);
    assert_eq!(super::agent::SYMBOL_NOTE_MAX_TOOL_CALLS, 120);
    assert_eq!(super::agent::SYMBOL_NOTE_MAX_TOTAL_TOOL_CHARS, 400_000);

    // 2. 构造多跳调用图（含跨模块 3 跳、菱形共享节点、递归环、敏感目标与敏感调用点）。
    let (repo_dir, repo, _service) = init_repo();
    let data = tempfile::tempdir().unwrap();
    write_file(
        repo_dir.path(),
        "src/entry.rs",
        "pub fn top_entry() {}\npub fn branch_a() {}\npub fn branch_b() {}\n",
    );
    write_file(
        repo_dir.path(),
        "src/worker.rs",
        "pub fn shared_step() {}\npub fn leaf_store() {}\npub fn cycle_x() {}\npub fn cycle_y() {}\n",
    );
    write_file(
        repo_dir.path(),
        "src/.env.secret.rs",
        "pub fn secret_callee() {}\n",
    );
    let oid = commit_all(&repo, "downstream topology");
    let db = commit_index_path(data.path(), repo_dir.path(), &oid).unwrap();
    let cancelled = AtomicBool::new(false);
    assert!(ensure_commit_index(repo_dir.path(), &oid, &db, &cancelled).unwrap());

    let conn = rusqlite::Connection::open(&db).unwrap();
    for (from, to, site_path) in [
        ("top_entry", "branch_a", "src/entry.rs"),
        ("top_entry", "branch_b", "src/entry.rs"),
        ("top_entry", "secret_callee", "src/entry.rs"),
        ("branch_a", "shared_step", "src/entry.rs"),
        ("branch_b", "shared_step", "src/entry.rs"),
        ("shared_step", "leaf_store", "src/worker.rs"),
        ("branch_a", "cycle_x", "src/entry.rs"),
        ("cycle_x", "cycle_y", "src/worker.rs"),
        ("cycle_y", "cycle_x", "src/worker.rs"),
        // 通过敏感调用点指向普通符号的边同样必须过滤。
        ("branch_b", "cycle_y", "keys/id_rsa"),
    ] {
        let props = serde_json::json!({
            "call_sites": {"file_path": site_path, "count": 1, "lines": [1], "truncated": false}
        });
        assert_eq!(
            conn.execute(
                "INSERT INTO edges(source_id, target_id, type, properties)
                 SELECT a.id, b.id, 'CALLS', ?3 FROM nodes a, nodes b WHERE a.name = ?1 AND b.name = ?2",
                rusqlite::params![from, to, props.to_string()],
            )
            .unwrap(),
            1
        );
    }
    drop(conn);

    // 3. 单符号多跳下游展开：完整到达 leaf_store（3 跳），折叠 shared_step，破环 cycle_x，拦截敏感路径。
    let lens = build_symbol_lens(repo_dir.path(), &oid, &db, None, "top_entry").unwrap();
    let sym_tree = super::downstream::build_symbol_downstream_summary(&db, &lens);
    assert_eq!(sym_tree.root_count, 1);
    assert!(sym_tree.max_depth_reached >= 3, "应追踪至少 3 跳下游: {sym_tree:?}");
    assert!(!sym_tree.truncated);
    assert!(sym_tree.formatted_markdown.contains("leaf_store"), "应展开至叶子函数: {}", sym_tree.formatted_markdown);
    assert!(sym_tree.formatted_markdown.contains("[see above]"), "菱形共享子树应折叠防膨胀: {}", sym_tree.formatted_markdown);
    assert!(sym_tree.formatted_markdown.contains("[recursive cycle]"), "互调环应标注破环: {}", sym_tree.formatted_markdown);
    assert!(!sym_tree.formatted_markdown.contains("secret_callee"), "敏感目标绝不能进入下游调用树");
    assert!(!sym_tree.formatted_markdown.contains(".env.secret"), "敏感路径绝不能泄露");
    assert!(sym_tree.involved_files.iter().all(|f| !f.contains(".env.secret")));

    // 4. 节点上限截断保护：max_nodes = 3 时正确截断并标出 truncated = true。
    let bounded = super::downstream::build_downstream_tree(
        &db,
        &[lens.qualified_name.clone()],
        false,
        8,
        3,
        10_000,
    );
    assert!(bounded.truncated, "触及节点上限应标记 truncated");
    assert_eq!(bounded.total_nodes, 3);
    assert!(!bounded.formatted_markdown.contains("trace_path"), "索引截断不能要求章节补齐其他分支");

    // 5. 模块页即使 focus_symbols 为空，也能从 owned_files 自动选出高出度入口并展开跨文件下游链路。
    let module_page = sample_page("entry-mod", WikiPageKind::Module, &oid, &["src/entry.rs"]);
    let page_tree = super::downstream::build_page_downstream_summary(
        &db,
        &module_page,
        &super::RepoClusterGraph::default(),
    );
    assert!(page_tree.total_nodes >= 4);
    assert!(page_tree.formatted_markdown.contains("leaf_store"));
    assert!(page_tree.involved_files.contains(&"src/worker.rs".to_string()));

    // 6. 单符号 Prompt 正确嵌入多跳下游拓扑。
    let sym_msgs = super::prompt::symbol_note_messages(
        &lens,
        "",
        Some(&sym_tree.formatted_markdown),
        crate::language::TaskLanguages {
            system: crate::language::Language::ZhCn,
            output: crate::language::Language::ZhCn,
        },
    );
    let sym_user = match &sym_msgs[1] {
        crate::ai::client::AgentChatMessage::User(s) => s.as_str(),
        _ => "",
    };
    assert!(sym_user.contains("Multi-Hop Downstream Call Topology"));
    assert!(sym_user.contains("leaf_store"));
}

#[test]
fn snapshot_incremental_reuse_by_blob_oid_and_progress_callback() {
    let (repo_dir, repo, _service) = init_repo();
    let data = tempfile::tempdir().unwrap();

    for i in 0..10 {
        write_file(
            repo_dir.path(),
            &format!("src/mod_{i}.rs"),
            &format!("pub fn func_{i}() -> i32 {{ {i} }}\n"),
        );
    }
    write_file(
        repo_dir.path(),
        "src/caller.rs",
        "use crate::mod_0::func_0;\npub fn call_zero() -> i32 { func_0() }\n",
    );
    let oid1 = commit_all(&repo, "initial 11 files");

    let db1 = commit_index_path(data.path(), repo_dir.path(), &oid1).unwrap();
    let cancelled = AtomicBool::new(false);
    let mut progress_events_1 = Vec::new();
    assert!(
        crate::code_index::ensure_commit_index_with_progress(
            repo_dir.path(),
            &oid1,
            &db1,
            &cancelled,
            &mut |p| progress_events_1.push(p),
        )
        .unwrap()
    );
    assert!(
        progress_events_1.iter().any(|p| p.total > 0 && p.done == p.total),
        "首次建库应上报完整解析进度"
    );

    // 仅修改 1 个文件并新增 1 个文件，其余 10 个文件 blob_oid 保持不变。
    write_file(
        repo_dir.path(),
        "src/mod_0.rs",
        "pub fn func_0() -> i32 { 100 }\npub fn func_0_extra() -> i32 { 200 }\n",
    );
    write_file(
        repo_dir.path(),
        "src/new_file.rs",
        "pub fn brand_new_fn() -> i32 { 7 }\n",
    );
    let oid2 = commit_all(&repo, "modify 1 add 1");
    let db2 = commit_index_path(data.path(), repo_dir.path(), &oid2).unwrap();

    let mut progress_events_2 = Vec::new();
    assert!(
        crate::code_index::ensure_commit_index_with_progress(
            repo_dir.path(),
            &oid2,
            &db2,
            &cancelled,
            &mut |p| progress_events_2.push(p),
        )
        .unwrap()
    );

    // 验证新快照复用了 10 个未变动文件且所有新旧符号和调用链均完整准确。
    let store2 = crate::code_index::open_read_only_if_exists(&db2)
        .unwrap()
        .expect("新快照库应可只读打开");
    let reused: usize = store2
        .connection()
        .query_row("SELECT value FROM meta WHERE key = 'reused_files'", [], |r| {
            r.get::<_, String>(0)
        })
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(reused, 10, "应按 blob_oid 精确复用 10 个未变动文件");
    assert!(
        !crate::code_index::find_symbol_candidates(&db2, "func_0_extra")
            .unwrap()
            .is_empty(),
        "修改文件中的新增符号应入库"
    );
    assert!(
        !crate::code_index::find_symbol_candidates(&db2, "brand_new_fn")
            .unwrap()
            .is_empty(),
        "新增文件的符号应入库"
    );
    assert!(
        !crate::code_index::find_symbol_candidates(&db2, "func_9")
            .unwrap()
            .is_empty(),
        "复用文件的符号应完整保留"
    );
    let callers = crate::code_index::impacted_symbols_for_files(
        &db2,
        &["src/mod_0.rs".to_string()],
        1,
    )
    .unwrap();
    assert!(
        callers.callers.iter().any(|c| c.name == "call_zero"),
        "未改动的调用方文件仍应保持到修改文件的 CALLS 边"
    );
}

#[test]
fn export_offline_markdown_site_rewrites_links_and_generates_mermaid() {
    let (repo_dir, _repo, _service) = init_repo();
    let out_external = tempfile::tempdir().unwrap();
    let out_inside = repo_dir.path().join("docs/wiki-export");

    let state = WikiStateRecord {
        repo_path: repo_dir.path().to_string_lossy().into_owned(),
        branch_name: "main".into(),
        outline_commit_oid: "1234567890abcdef".into(),
        language: "zh-CN".into(),
        ai_authorized: true,
        model: "gpt-test".into(),
        ..Default::default()
    };
    let mut overview = sample_page("overview", WikiPageKind::Overview, "1234567890abcdef", &[]);
    overview.title = "项目总览".into();
    overview.markdown = "查看 [任务模块](klado-wiki://tasks)、[调度器](klado-sym://khaslana::tasks::TaskExecutor) 与 [源码](klado-src://src/tasks.rs#L10-L20)。".into();

    let mut tasks_page = sample_page("tasks", WikiPageKind::Module, "1234567890abcdef", &["src/tasks.rs"]);
    tasks_page.title = "任务调度".into();
    tasks_page.cluster_ids = vec!["cluster-tasks".into()];
    tasks_page.markdown = "返回 [项目总览](klado-wiki://overview) 或查阅 [核心循环](klado-src://src/tasks.rs#L42)。".into();

    let sym_note = WikiSymbolNoteRecord {
        qualified_name: "khaslana::tasks::TaskExecutor".into(),
        symbol_name: "TaskExecutor".into(),
        symbol_kind: "Struct".into(),
        file_path: "src/tasks.rs".into(),
        start_line: 10,
        end_line: 30,
        blob_oid: String::new(),
        module_slug: "tasks".into(),
        base_commit_oid: "1234567890abcdef".into(),
        language: "zh-CN".into(),
        model: "gpt-test".into(),
        prompt_version: 1,
        status: WikiPageStatus::Ready,
        markdown: "属于 [任务调度](klado-wiki://tasks) 核心结构。".into(),
        verified_citations: Vec::new(),
        invalid_citations: Vec::new(),
        error_message: String::new(),
        generated_at_millis: 1,
        updated_at_millis: 1,
    };

    let graph = super::RepoClusterGraph {
        commit_oid: "1234567890abcdef".into(),
        clusters: vec![
            super::ModuleCluster {
                id: "cluster-tasks".into(),
                suggested_name: "tasks".into(),
                outbound_deps: vec![super::ModuleDepEdge {
                    target_cluster_id: "cluster-git".into(),
                    edge_count: 5,
                    sample_symbols: vec!["run".into()],
                }],
                ..Default::default()
            },
            super::ModuleCluster {
                id: "cluster-git".into(),
                suggested_name: "git".into(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    // 1. 导出到仓库外部目录：`klado-src://` 转为源码定位标注防死链，其余转为相对 Markdown 链接。
    let summary_ext = super::export::export_wiki_records_to_dir(
        repo_dir.path(),
        &state,
        &[overview.clone(), tasks_page.clone()],
        &[sym_note.clone()],
        Some(&graph),
        out_external.path(),
    )
    .unwrap();
    assert_eq!(summary_ext.page_count, 2);
    assert_eq!(summary_ext.symbol_note_count, 1);

    let readme = std::fs::read_to_string(summary_ext.output_dir.join("README.md")).unwrap();
    assert!(readme.contains("[项目总览](pages/overview.md)"));
    assert!(readme.contains("```mermaid"));
    assert!(readme.contains("graph LR"));

    let overview_md = std::fs::read_to_string(summary_ext.output_dir.join("pages/overview.md")).unwrap();
    assert!(overview_md.contains("[任务模块](./tasks.md)"));
    assert!(overview_md.contains("../symbols/khaslana-tasks-taskexecutor.md"));
    assert!(overview_md.contains("`源码` (`src/tasks.rs:L10-L20`)"));
    assert!(!overview_md.contains("klado-"));

    // 2. 导出到仓库内部子目录：`klado-src://` 自动生成相对仓库根的有效相对链接。
    let summary_inside = super::export::export_wiki_records_to_dir(
        repo_dir.path(),
        &state,
        &[overview, tasks_page],
        &[sym_note],
        Some(&graph),
        &out_inside,
    )
    .unwrap();
    let inside_overview = std::fs::read_to_string(summary_inside.output_dir.join("pages/overview.md")).unwrap();
    assert!(
        inside_overview.contains("[源码](../../../../src/tasks.rs#L10-L20)"),
        "导出至仓库内部目录时应计算精确相对路径: {inside_overview}"
    );
}
