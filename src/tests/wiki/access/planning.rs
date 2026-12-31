use super::*;
use crate::GitService;
use std::sync::atomic::AtomicUsize;

fn tools(root: &Path, oid: &str, policy: WikiAccessPolicy) -> CommitReadOnlyTools {
    let mut tools = CommitReadOnlyTools::new(root.to_owned(), oid.to_owned(), None, None,
        CommitToolsConfig { max_result_chars: 6000, block_sensitive_paths: false });
    tools.set_wiki_policy(policy);
    tools.configure_wiki_tools(Language::En);
    tools.configure_planning();
    tools
}

fn ask(tools: &mut CommitReadOnlyTools, service: &GitService, repo: &git2::Repository, name: &str, args: Value) -> Result<Value> {
    let raw = tools.dispatch_in(service, repo, name, &args.to_string(), &AtomicBool::new(false), Language::En)?;
    Ok(serde_json::from_str(&raw).unwrap())
}

#[test]
fn planning_tree_shows_only_ancestors_and_safe_direct_children_at_the_bound_commit() {
    let (dir, repo, service) = init_repo();
    for file in ["app/other.rs", "outside/private.rs", "app/ui/.env", "app/ui/bad`.rs", "app/ui/main.gen.rs",
        "app/ui/vendor/lib.rs", "app/ui/generated/index.rs", "app/ui/empty/id_rsa", "app/ui/sub/router.rs"] {
        write_file(dir.path(), file, "not_visible\n");
    }
    write_file(dir.path(), "app/ui/main.rs", "first\napp/ui/vendor/lib.rs\noutside/private.rs\nlet token = \"not_visible\";\nlast\n");
    let oid = commit_all(&repo, "base").to_string();
    write_file(dir.path(), "app/ui/main.rs", "modified\n");
    write_file(dir.path(), "app/ui/later.rs", "later\n");
    commit_all(&repo, "later");
    let policy = scoped(&["app/ui"]);
    let mut executor = tools(dir.path(), &oid, policy.clone());
    let schemas = executor.configure_planning();
    assert_eq!(schemas.len(), 4);
    let tree = schemas.iter().find(|s| s.name == "get_file_tree").unwrap();
    for key in ["path", "path_prefix", "cursor", "limit"] { assert!(tree.parameters["properties"][key].is_object()); }
    assert!(tree.parameters["properties"].get("offset").is_none());
    let mut query = |name, args| ask(&mut executor, &service, &repo, name, args);
    for (args, child) in [(json!({}), "app"), (json!({"path":"app"}), "app/ui")] {
        let page = query("get_file_tree", args).unwrap();
        assert_eq!(page["results"], json!([{"path":child,"kind":"directory"}]));
    }
    let first = query("get_file_tree", json!({"path_prefix":"app/ui/", "limit":1})).unwrap();
    assert_eq!(first["results"], json!([{"path":"app/ui/main.rs", "kind":"file"}]));
    let last = query("get_file_tree", json!({"path_prefix":"app/ui/", "cursor":first["next_cursor"]})).unwrap();
    assert_eq!(last["results"], json!([{"path":"app/ui/sub", "kind":"directory"}]));
    assert_eq!(last["has_more"], false);
    let files = query("search_files", json!({})).unwrap();
    assert_eq!(files["results"], json!([{"path":"app/ui/main.rs","kind":"file"},{"path":"app/ui/sub/router.rs","kind":"file"}]));
    assert!(policy.evidence().is_empty());
    for path in ["app/other.rs", "app/ui/.env", "app/ui/bad`.rs", "app/ui/main.gen.rs", "app/ui/vendor/lib.rs", "app/ui/../other.rs"] {
        assert!(query("read_lines", json!({"path":path})).is_err(), "{path}");
    }
    for args in [json!({"path_prefix":"outside"}), json!({"path_prefix":"app/ui/vendor"}),
        json!({"path":"app/ui", "path_prefix":"app"}), json!({"offset":100000}), json!({"path_prefix":42})] {
        assert!(query("get_file_tree", args).is_err());
    }
    for name in ["get_project_context", "find_references", "search_code", "query_json", "check_index_coverage", "trace_path"] {
        assert!(query(name, json!({})).is_err());
    }
    let lines = query("read_lines", json!({"path":"app/ui/main.rs"})).unwrap();
    assert_eq!(lines["target_commit"], oid);
    assert_eq!(lines["results"].as_array().unwrap().len(), 5, "{lines}");
    assert_eq!(lines["results"][0]["line"], "first");
    assert_eq!(lines["results"][1]["line"], "app/ui/vendor/lib.rs");
    assert_eq!(lines["results"][2]["line"], "outside/private.rs");
    assert_eq!(lines["results"][3]["line"], "let token = \"not_visible\";");
    assert_eq!(lines["results"][4]["start_line"], 5);
    let matches = query("search_text", json!({"query":"token"})).unwrap();
    assert_eq!(matches["results"][0]["line"], lines["results"][3]["line"]);
    assert_eq!(matches["results"][0]["start_line"], 4);
    executor.set_wiki_policy(scoped(&["app/other.rs"]));
    assert!(ask(&mut executor, &service, &repo, "read_lines", json!({"path":"app/ui/main.rs"})).is_err());
    executor.set_wiki_policy(scoped(&["../invalid"]));
    assert!(ask(&mut executor, &service, &repo, "get_file_tree", json!({})).is_err());
}

#[test]
fn planning_bounds_tree_and_text_scans_and_resumes_without_replaying_earlier_directories() {
    let (dir, repo, service) = init_repo();
    let ordinary = repo.blob(b"ordinary\n").unwrap();
    let target = repo.blob(b"needle one\nneedle two\n").unwrap();
    let mut subtree = repo.treebuilder(None).unwrap();
    for i in 0..4100 {
        subtree.insert(format!("item{i:04}.txt"), if i == 64 { target } else { ordinary }, 0o100644).unwrap();
    }
    subtree.insert("link.txt", target, 0o120000).unwrap();
    subtree.insert("tail.txt", target, 0o100755).unwrap();
    let mut root = repo.treebuilder(None).unwrap();
    root.insert("src", subtree.write().unwrap(), 0o040000).unwrap();
    root.insert("link.txt", target, 0o120000).unwrap();
    let tree = repo.find_tree(root.write().unwrap()).unwrap();
    let sig = repo.signature().unwrap();
    let oid = repo.commit(Some("HEAD"), &sig, &sig, "bulk", &tree, &[]).unwrap().to_string();
    let checks = Arc::new(AtomicUsize::new(0));
    let count = checks.clone();
    let policy = scoped(&[]).with_guard(Arc::new(move || { count.fetch_add(1, Ordering::Relaxed); true }));
    let mut executor = tools(dir.path(), &oid, policy.clone());
    let mut query = |name, args| ask(&mut executor, &service, &repo, name, args);
    let tree = query("get_file_tree", json!({})).unwrap();
    assert_eq!(tree["results"], json!([{"path":"src","kind":"directory"}]));
    checks.store(0, Ordering::Relaxed);
    let first = query("search_files", json!({"query":"tail"})).unwrap();
    assert_eq!(first["results"], json!([]));
    assert_eq!(first["coverage_gaps"], json!(["scan_limit"]));
    let full_scan = checks.swap(0, Ordering::Relaxed);
    assert_eq!(query("search_files", json!({"query":"tail"})).unwrap(), first);
    assert!(checks.swap(0, Ordering::Relaxed) < full_scan);
    let rest = query("search_files", json!({"query":"tail", "cursor":first["next_cursor"]})).unwrap();
    assert_eq!(rest["results"], json!([{"path":"src/tail.txt","kind":"file"}]));
    assert!(checks.swap(0, Ordering::Relaxed) < full_scan);
    assert!(query("search_files", json!({"query":"link", "cursor":first["next_cursor"]})).is_err());
    assert!(query("search_text", json!({"query":"tail", "cursor":first["next_cursor"]})).is_err());
    let lines = query("read_lines", json!({"path":"src/link.txt"})).unwrap();
    assert_eq!(lines["results"], json!([]));
    let first = query("search_text", json!({"query":"needle"})).unwrap();
    assert_eq!(first["results"], json!([]));
    assert_eq!(first["coverage_gaps"], json!(["scan_limit"]));
    let hit = query("search_text", json!({"query":"needle","limit":1,"cursor":first["next_cursor"]})).unwrap();
    assert_eq!(hit["results"][0]["line"], "needle one");
    assert_eq!(policy.evidence(), [("src/item0064.txt".into(), 1, 1)]);
    let next = query("search_text", json!({"query":"needle","cursor":hit["next_cursor"]})).unwrap();
    assert_eq!(next["results"][0]["line"], "needle two");
    policy.cancel_flag().store(true, Ordering::Release);
    assert!(query("search_files", json!({"query":"tail"})).is_err());
}

#[test]
fn planning_budget_trim_and_cursor_cover_every_file_once() {
    let (dir, repo, service) = init_repo();
    let paths = (0..23).map(|i| format!("src/group{}/item{i:02}.rs", i / 8)).collect::<Vec<_>>();
    for path in &paths { write_file(dir.path(), path, "hello\n"); }
    let oid = commit_all(&repo, "groups").to_string();
    let mut executor = tools(dir.path(), &oid, scoped(&["src"]));
    executor.set_wiki_result_limit(460);
    let mut args = json!({"path_prefix":"src"});
    let mut files = Vec::new();
    for _ in 0..paths.len() {
        let result = ask(&mut executor, &service, &repo, "search_files", args.clone()).unwrap();
        assert!(result.to_string().chars().count() <= 460);
        files.extend(result["results"].as_array().unwrap().iter().map(|row| row["path"].as_str().unwrap().to_owned()));
        if result["has_more"] == false { break; }
        args["cursor"] = result["next_cursor"].clone();
    }
    assert_eq!(files, paths);
}

#[test]
fn planning_index_checks_each_definition_neighbor_and_call_site_before_paging() {
    let (dir, repo, service) = init_repo();
    let data = tempfile::tempdir().unwrap();
    write_file(dir.path(), "app/source.rs", "pub fn entry() {}\npub fn visit() {}\npub fn visitNext() {}\npub fn forged() {}\npub fn generated() {}\npub fn token() { let password = 42; }\n");
    write_file(dir.path(), "app/generated/code.rs", "pub fn generated_code() {}\n");
    write_file(dir.path(), "other/private.rs", "pub fn hidden() {}\n");
    let oid = commit_all(&repo, "index").to_string();
    let db = crate::code_index::commit_index_path(data.path(), dir.path(), &oid).unwrap();
    let cancelled = AtomicBool::new(false);
    assert!(crate::code_index::ensure_commit_index(dir.path(), &oid, &db, &cancelled).unwrap());
    let mut executor = CommitReadOnlyTools::new(dir.path().to_owned(), oid, Some(db.clone()), Some(data.path().to_owned()),
        CommitToolsConfig { max_result_chars:6000, block_sensitive_paths:false });
    executor.set_wiki_policy(scoped(&["app"]));
    executor.configure_wiki_tools(Language::ZhCn);
    assert_eq!(executor.configure_planning().len(), 7);
    let mut query = |name, args| ask(&mut executor, &service, &repo, name, args);
    let result = query("search_symbols", json!({"query":"visit", "limit":1})).unwrap();
    assert_eq!(result["results"][0]["name"], "visit");
    let next = query("search_symbols", json!({"query":"visit", "cursor":result["next_cursor"]})).unwrap();
    assert_eq!(next["results"][0]["name"], "visitNext");
    assert_eq!(next["has_more"], false);
    let detail = query("get_symbol_detail", json!({"name":result["results"][0]["qualified_name"]})).unwrap();
    assert_eq!(detail["results"][0]["source"]["lines"][0], "pub fn visit() {}");
    let names = query("search_symbols", json!({"query":"token"})).unwrap();
    assert_eq!(names["results"][0]["name"], "token");
    let detail = query("get_symbol_detail", json!({"name":"token"})).unwrap();
    assert_eq!(detail["results"][0]["source"]["lines"][0], "pub fn token() { let password = 42; }");
    // 模拟快照误含生成文件和越权调用点。即使元数据代际未变，不能仅凭索引存在就披露。
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute("UPDATE nodes SET file_path='app/generated/code.rs' WHERE name='generated' AND label='Function'", []).unwrap();
    for to in ["hidden", "generated", "forged", "visit", "visitNext"] {
        let caller = if to == "forged" { "other/private.rs" } else { "app/source.rs" };
        let props = json!({"call_sites":{"file_path":caller, "lines":[1]}});
        assert_eq!(conn.execute("INSERT INTO edges(source_id,target_id,type,properties)
            SELECT a.id,b.id,'CALLS',?2 FROM nodes a,nodes b WHERE a.name='entry' AND b.name=?1
            AND a.label='Function' AND b.label='Function'", rusqlite::params![to, props.to_string()]).unwrap(), 1);
    }
    for name in ["hidden", "generated"] {
        let result = query("search_symbols", json!({"query":name})).unwrap();
        assert_eq!(result["results"], json!([]));
        let detail = query("get_symbol_detail", json!({"name":name})).unwrap();
        assert_eq!(detail["results"], json!([]));
    }
    let first = query("trace_path", json!({"function_name":"entry", "limit":1})).unwrap();
    assert_eq!(first["results"][0]["name"], "visit");
    assert_eq!(first["results"][0]["call_sites"]["file_path"], "app/source.rs");
    let last = query("trace_path", json!({"function_name":"entry", "cursor":first["next_cursor"]})).unwrap();
    assert_eq!(last["results"][0]["name"], "visitNext");
    assert_eq!(last["has_more"], false);
    assert!(query("trace_path", json!({"function_name":"entry", "depth":5})).is_err());
    conn.execute("UPDATE meta SET value='changed' WHERE key='generation'", []).unwrap();
    assert!(query("search_symbols", json!({"query":"visit"})).is_err());
}
