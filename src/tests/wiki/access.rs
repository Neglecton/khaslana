use super::*;
use crate::ai::commit_tools::{CommitReadOnlyTools, CommitToolsConfig};
use crate::git::test_support::git_test_support::{commit_all, init_repo, write_file};
use crate::language::Language;
use serde_json::{Value, json};

#[path = "access/planning.rs"]
mod planning;

fn scoped(roots: &[&str]) -> WikiAccessPolicy {
    WikiAccessPolicy::new(roots.iter().map(|s| s.to_string()).collect(), Arc::default())
}

fn run(repo: &git2::Repository, oid: &str, policy: &WikiAccessPolicy, name: &str, args: Value) -> Value {
    let result = dispatch(repo, oid, policy, &AtomicBool::new(false), None, name, &args.to_string(), 6000).unwrap();
    serde_json::from_str(&result).unwrap()
}

#[test]
fn policy_intersection_guard_and_evidence_stay_in_scope() {
    let authorized = Arc::new(AtomicBool::new(true));
    let flag = authorized.clone();
    let policy = scoped(&["app/", "lib/prod"]).with_guard(Arc::new(move || flag.load(Ordering::Acquire)));
    let page = policy.narrowed(&["app/public".into(), "lib".into()]);
    assert!(page.allows("app\\public\\main.rs") && page.allows("lib/prod/a.rs"));
    for path in ["app2/private", "app/../app/public/a", "app/public/.env", "app/public/key.pem", "app/public/%2e%2e/a", "C:/app/public", "//server/path", "lib/prod/.git/config"] {
        assert!(!page.allows(path), "{path}");
    }
    assert!(!page.narrowed(&["other".into()]).allows("app/public/main.rs"));
    assert!(!scoped(&["../bad"]).allows("main.rs"));
    assert!(!scoped(&[]).is_restricted());
    page.record_evidence("app/public/main.rs", 2, 4);
    policy.record_evidence("app/other.rs", 1, 2);
    assert_eq!(page.evidence(), [("app/public/main.rs".to_owned(), 2, 4)]);
    assert_eq!(policy.evidence().len(), 2);
    authorized.store(false, Ordering::Release);
    assert!(page.check().is_err() && policy.check().is_err());
}

#[test]
fn links_and_context_stay_in_scope_at_the_pinned_commit() {
    let (dir, repo, _) = init_repo();
    let guide = "# Guide\n\n[menu](docs/menu.md#lookup)\n[bad](../private.md)\n[external](https://elsewhere.invalid/secret)\n| sample | password |\n";
    write_file(dir.path(), "app/AGENTS.md", guide);
    write_file(dir.path(), "app/docs/menu.md", "# Other\nHIDDEN\n# Lookup\nORDER_0100/query\n[back](../AGENTS.md)\n# End\nHIDDEN\n");
    write_file(dir.path(), "app/src/OrderController.java", "class OrderController {}\n");
    write_file(dir.path(), "private.md", "HIDDEN");
    let oid = commit_all(&repo, "base").to_string();
    write_file(dir.path(), "app/docs/menu.md", "# Lookup\nCHANGED\n");
    commit_all(&repo, "later");
    let policy = scoped(&["app"]);
    let result = project_context(dir.path(), &oid, &policy).unwrap();
    assert!(result.contains("ORDER_0100/query") && result.contains("OrderController.java"), "{result}");
    let context: Value = serde_json::from_str(&result).unwrap();
    assert_eq!(context["documents"][0]["excerpt"], guide);
    for value in ["HIDDEN", "CHANGED"] { assert!(!result.contains(value), "{result}"); }
    assert_eq!(policy.evidence().len(), 2);
    let source = project_context(dir.path(), &oid, &scoped(&["app/src"])).unwrap();
    assert!(source.contains("no_project_notes") && source.contains("OrderController.java"));
}

#[test]
fn structured_queries_preserve_custom_fields_and_search_aliases_read_raw_lines() {
    let (dir, repo, _) = init_repo();
    write_file(dir.path(), "app/map.xml", "<routes>\n<route action=\"ORDER_0100/query\" class=\"OrderLookup\" method=\"handleSearch\" password=\"MARKER\"/>\n<custom href=\"https://example.org/\">A &amp; B<![CDATA[ <value>]]></custom>\n</routes>");
    write_file(dir.path(), "app/routes.json", "{\n\"routes\":[{\"handler\":\"OrderLookup\",\"password\":\"MARKER\",\"anything\":\"MARKER\"}],\n\"data\":[437, true, null, \"custom value\"]}\n");
    write_file(dir.path(), "app/bad.xml", "<!DOCTYPE x [<!ENTITY a SYSTEM 'file:///MARKER'>]><x>&a;</x>");
    write_file(dir.path(), "app/bad.json", "{\"method\":\"MARKER\nunsupported\"}");
    write_file(dir.path(), "app/query.sql", "SELECT item FROM orders WHERE code = 'MARKER' AND id=437\n");
    write_file(dir.path(), "app/form.jsp", "<input name='customer' value='MARKER'>\n");
    write_file(dir.path(), "app/keys.rs", "let token = \"MARKER\";\n-----BEGIN PRIVATE KEY-----\nMARKER\n-----END PRIVATE KEY-----\n");
    write_file(dir.path(), "app/fields.md", "# Order\n| schema | table | column | type | sample |\n| --- | --- | --- | --- | --- |\n| prod | orders | code | varchar | MARKER |\n| test | orders | code | int | MARKER |\n");
    let oid = commit_all(&repo, "config").to_string();
    let policy = scoped(&["app"]);
    let xml = run(&repo, &oid, &policy, "query_xml", json!({"path":"app/map.xml","node":"route","attribute":"action","value":"ORDER_0100/query"}));
    assert_eq!(xml["results"][0]["attributes"]["method"], "handleSearch", "{xml}");
    assert_eq!(xml["results"][0]["attributes"]["password"], "MARKER");
    let custom = run(&repo, &oid, &policy, "query_xml", json!({"path":"app/map.xml","node":"custom"}));
    assert_eq!(custom["results"][0]["attributes"]["href"], "https://example.org/");
    assert_eq!(custom["results"][1]["text"], "A & B <value>");
    let json = run(&repo, &oid, &policy, "query_json", json!({"path":"app/routes.json","key_path":"routes[*].handler"}));
    assert_eq!(json["results"][0]["start_line"], 2);
    assert_eq!(json["results"][0]["mapping"], "OrderLookup");
    let matches = run(&repo, &oid, &policy, "query_json", json!({"path":"app/routes.json", "query":"MARKER"}));
    assert_eq!(matches["total"], 2);
    let data = run(&repo, &oid, &policy, "query_json", json!({"path":"app/routes.json", "key_path":"data[*]"}));
    let values = data["results"].as_array().unwrap().iter().map(|row| row.get("mapping").unwrap().clone()).collect::<Vec<_>>();
    assert_eq!(Value::Array(values), json!([437, true, null, "custom value"]));
    for (tool, path) in [("query_xml", "app/bad.xml"), ("query_json", "app/bad.json")] {
        let bad = run(&repo, &oid, &policy, tool, json!({"path":path}));
        assert_eq!(bad["status"], "partial");
        assert_eq!(bad["results"], json!([]));
    }
    for tool in ["search_code", "search_text", "find_references"] {
        let hits = run(&repo, &oid, &policy, tool, json!({"query":"MARKER"}));
        let rows = hits["results"].as_array().unwrap();
        for file in ["map.xml", "routes.json", "bad.xml", "bad.json", "query.sql", "form.jsp", "keys.rs", "fields.md"] {
            assert!(rows.iter().any(|row| row["path"] == format!("app/{file}") && row["line"].as_str().unwrap().contains("MARKER")), "{tool} {file} {hits}");
        }
    }
    let fields = run(&repo, &oid, &policy, "search_document", json!({"path":"app/fields.md","table":"orders","schema":"prod","column":"code","fields":["type", "sample"]}));
    assert_eq!(fields["results"][0]["fields"], json!({"type":"varchar", "sample":"MARKER"}));
    let rows = run(&repo, &oid, &policy, "search_document", json!({"path":"app/fields.md","section":"Order","query":"MARKER"}));
    assert_eq!(rows["results"][0]["line"], "| prod | orders | code | varchar | MARKER |");
    assert_eq!(rows["results"][0]["start_line"], 4);
}

#[test]
fn paging_filters_before_counting_and_binds_cursor_to_commit_scope_and_query() {
    let (dir, repo, service) = init_repo();
    write_file(dir.path(), "a/other.rs", "needle\n" );
    write_file(dir.path(), "app/.env", "needle\n");
    write_file(dir.path(), "app/one.rs", "needle\nneedle\nneedle\n");
    write_file(dir.path(), "app/two.rs", "needle\n");
    let oid = commit_all(&repo, "search").to_string();
    let policy = scoped(&["app"]);
    let mut executor = CommitReadOnlyTools::new(dir.path().to_owned(), oid.clone(), None, None,
        CommitToolsConfig { max_result_chars:6000, block_sensitive_paths:false });
    executor.set_wiki_policy(policy.clone());
    let schemas = executor.configure_wiki_tools(Language::En);
    assert_eq!(schemas.len(), 9);
    assert!(!schemas.iter().any(|schema| schema.name == "search_code"));
    let cancelled = AtomicBool::new(false);
    let first = executor.dispatch_in(&service, &repo, "search_code", r#"{"query":"needle","limit":1}"#, &cancelled, Language::En).unwrap();
    let first: Value = serde_json::from_str(&first).unwrap();
    assert_eq!(first["results"][0]["path"], "app/one.rs");
    assert_eq!(policy.evidence(), [("app/one.rs".into(), 1, 1)]);
    let second = run(&repo, &oid, &policy, "search_text", json!({"query":"needle","cursor":first["next_cursor"]}));
    assert_eq!(second["total"], 4);
    assert_eq!(second["results"][0]["start_line"], 2);
    let tree = run(&repo, &oid, &policy, "get_file_tree", json!({"path":"app","limit":1}));
    assert_eq!(tree["results"][0]["path"], "app/one.rs");
    let files = run(&repo, &oid, &policy, "search_files", json!({}));
    assert_eq!(files["total"], 2);
    for args in [json!({"query":"other","cursor":first["next_cursor"]}), json!({"query":"needle","path_prefix":"../a"})] {
        assert!(executor.dispatch_in(&service, &repo, "search_text", &args.to_string(), &cancelled, Language::En).is_err());
    }
    let args = json!({"query":"needle","cursor":first["next_cursor"]}).to_string();
    assert!(dispatch(&repo, &oid, &scoped(&[]), &cancelled, None, "search_text", &args, 6000).is_err());
    write_file(dir.path(), "app/one.rs", "changed\n");
    let other = commit_all(&repo, "change").to_string();
    assert!(dispatch(&repo, &other, &policy, &cancelled, None, "search_text", &args, 6000).is_err());
    executor.set_wiki_result_limit(256);
    let tiny = executor.dispatch_in(&service, &repo, "read_lines", r#"{"path":"app/one.rs"}"#, &cancelled, Language::En).unwrap();
    assert!(tiny.chars().count() <= 256 && serde_json::from_str::<Value>(&tiny).is_ok());
    cancelled.store(true, Ordering::Release);
    assert!(executor.dispatch_in(&service, &repo, "search_files", "{}", &cancelled, Language::En).is_err());
}

#[test]
fn bounded_scan_resumes_after_one_thousand_files_without_exposing_links() {
    let (_dir, repo, _) = init_repo();
    let ordinary = repo.blob(b"none\n").unwrap();
    let target = repo.blob(b"needle\n").unwrap();
    let mut tree = repo.treebuilder(None).unwrap();
    for i in 0..1000 {
        tree.insert(format!("item{i:04}.txt"), ordinary, 0o100644).unwrap();
    }
    tree.insert("link.txt", target, 0o120000).unwrap();
    tree.insert("last.txt", target, 0o100644).unwrap();
    let tree = repo.find_tree(tree.write().unwrap()).unwrap();
    let sig = repo.signature().unwrap();
    let oid = repo.commit(Some("HEAD"), &sig, &sig, "bulk", &tree, &[]).unwrap().to_string();
    let policy = scoped(&[]);
    let first = run(&repo, &oid, &policy, "search_text", json!({"query":"needle"}));
    assert_eq!(first["status"], "partial");
    assert_eq!(first["results"], json!([]));
    assert!(first["next_cursor"].is_string());
    let rest = run(&repo, &oid, &policy, "search_text", json!({"query":"needle", "cursor":first["next_cursor"]}));
    assert_eq!(rest["results"][0]["path"], "last.txt");
    assert_eq!(rest["results"].as_array().unwrap().len(), 1);
    assert_eq!(policy.evidence(), [("last.txt".into(), 1, 1)]);
}

#[test]
fn mixed_encodings_and_large_dictionary_preserve_original_lines() {
    let (dir, repo, _) = init_repo();
    for (name, enc, sample) in [("route.jsp", encoding_rs::GBK, "简体中文订单查询交易编号页面菜单"),
        ("route.txt", encoding_rs::BIG5, "繁體中文訂單查詢交易編號頁面選單")] {
        let text = format!("first\r\n{}\r\n", sample.repeat(10));
        let (bytes, _, errors) = enc.encode(&text);
        assert!(!errors);
        std::fs::write(dir.path().join(name), bytes).unwrap();
    }
    let mut dictionary = String::from("schema,table,column,type,sample\n");
    dictionary.push_str(&"prod,orders,padding,int,IGNORED\n".repeat(34000));
    dictionary.push_str("prod,orders,order_id,int,IGNORED\n");
    assert!(dictionary.len() > 1024 * 1024);
    write_file(dir.path(), "dict.csv", &dictionary);
    let oid = commit_all(&repo, "mixed").to_string();
    let policy = scoped(&[]);
    for query in ["订单查询", "訂單查詢"] {
        let result = run(&repo, &oid, &policy, "search_text", json!({"query":query}));
        assert_eq!(result["results"][0]["start_line"], 2, "{result}");
    }
    let ordinary = run(&repo, &oid, &policy, "read_lines", json!({"path":"dict.csv"}));
    assert!(ordinary.to_string().contains("file_too_large"));
    let result = run(&repo, &oid, &policy, "search_document", json!({"path":"dict.csv","column":"order_id"}));
    assert_eq!(result["results"][0]["start_line"], 34002, "{result}");
    assert_eq!(result["results"][0]["fields"]["sample"], "IGNORED");
}

#[test]
fn protected_snapshot_queries_never_build_or_cross_a_hidden_hop() {
    let (dir, repo, service) = init_repo();
    let data = tempfile::tempdir().unwrap();
    write_file(dir.path(), "outside/hidden.rs", "pub fn hidden() {}\n");
    write_file(dir.path(), "app/inside.rs", "pub fn entry() {}\npub fn indirectly() {}\npub fn safe() {}\n/// customer email and password\npub fn token() { let value = 437; }\n");
    let oid = commit_all(&repo, "index").to_string();
    let db = crate::code_index::commit_index_path(data.path(), dir.path(), &oid).unwrap();
    let cancelled = AtomicBool::new(false);
    let mut executor = CommitReadOnlyTools::new(dir.path().to_owned(), oid.clone(), Some(db.clone()), Some(data.path().to_owned()),
        CommitToolsConfig { max_result_chars:6000, block_sensitive_paths:false });
    executor.set_wiki_policy(scoped(&["app"]));
    assert_eq!(executor.configure_wiki_tools(Language::En).len(), 13);
    let mut query = |name, args: Value| executor.dispatch_in(&service, &repo, name, &args.to_string(), &cancelled, Language::En);
    assert!(query("search_symbols", json!({"query":"entry"})).is_err());
    assert!(!db.exists());
    assert!(crate::code_index::ensure_commit_index(dir.path(), &oid, &db, &cancelled).unwrap());
    let conn = rusqlite::Connection::open(&db).unwrap();
    for (from, to, path) in [("entry", "hidden", "app/inside.rs"), ("hidden", "indirectly", "outside/hidden.rs"), ("entry", "safe", "app/inside.rs")] {
        let props = json!({"strategy":"unique_name","call_sites":{"file_path":path,"lines":[1],"count":1}});
        let inserted = conn.execute("INSERT INTO edges(source_id,target_id,type,properties)
            SELECT a.id,b.id,'CALLS',?3 FROM nodes a,nodes b WHERE a.name=?1 AND b.name=?2
            AND a.label='Function' AND b.label='Function'", rusqlite::params![from, to, props.to_string()]).unwrap();
        assert_eq!(inserted, 1);
    }
    // 手工增边后旧计数标记的快照必须被拒绝，修正夹具元数据后才能只读复用。
    assert!(query("search_symbols", json!({"query":"entry"})).is_err());
    conn.execute("UPDATE meta SET value=json_set(value, '$[2]', (SELECT count(*) FROM edges),
        '$[3]', (SELECT count(*) FROM edges WHERE type='CALLS')) WHERE key='counts'", []).unwrap();
    drop(conn);
    for (tool, args) in [("trace_path", json!({"function_name":"entry","depth":3})), ("get_symbol_detail", json!({"name":"entry"}))] {
        let output = query(tool, args).unwrap();
        assert!(!output.contains("hidden") && !output.contains("indirectly"), "{output}");
        let data: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(data["callees_total"], 1);
        assert_eq!(data["callees"][0]["strategy"], "unique_name");
    }
    for (tool, args, total) in [("search_symbols", json!({"query":"hidden"}), 0), ("check_index_coverage", json!({"scopes":["."]}), 1)] {
        let output = query(tool, args).unwrap();
        assert!(!output.contains("outside"));
        assert_eq!(serde_json::from_str::<Value>(&output).unwrap()["total"], total);
    }
    let symbols = query("search_symbols", json!({"query":"token"})).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&symbols).unwrap()["results"][0]["name"], "token");
    let detail = query("get_symbol_detail", json!({"name":"token"})).unwrap();
    let detail: Value = serde_json::from_str(&detail).unwrap();
    assert_eq!(detail["source"]["lines"][0], "pub fn token() { let value = 437; }");
    let refs = query("find_references", json!({"query":"safe"})).unwrap();
    assert!(refs.contains("static_index") && refs.contains("text_candidate"));
    // 相同路径上的新索引不能被在途模型请求继续读取。
    let conn = rusqlite::Connection::open(&db).unwrap();
    assert_eq!(conn.execute("UPDATE meta SET value='different' WHERE key='generation'", []).unwrap(), 1);
    drop(conn);
    assert!(query("search_symbols", json!({"query":"entry"})).is_err());
}

#[test]
fn read_and_search_preserve_original_lines_and_reject_unauthorized_files() {
    let (dir, repo, _) = init_repo();
    let fixtures = [
        ("app/Cargo.toml", "[package]\nname = \"MARKER\"\n\n[redacted]\n"),
        ("app/settings.yml", "  password: MARKER\n"),
        ("app/.env.example", "TOKEN=MARKER\n"),
        ("app/config.json", "{  \"z\": 11, \"a\": \"MARKER\", \"path\": \"outside/source.rs\" }\n"),
        ("app/form.xml", "<input name='customer' value='MARKER'/>"),
        ("app/query.sql", "SELECT name FROM orders WHERE code = 'MARKER' AND id = 437;\n"),
        ("app/data.csv", "customer,phone\n\"MARKER, foo\",12345678901\n"),
        ("app/guide.md", "# Help\n客户 | 样本 MARKER\n"),
    ];
    for (path, body) in fixtures { write_file(dir.path(), path, body); }
    for path in ["app/.env", "app/key.pem", "outside/source.rs"] { write_file(dir.path(), path, "MARKER_DENIED"); }
    let oid = commit_all(&repo, "ordinary files").to_string();
    let policy = scoped(&["app"]);
    let hits = run(&repo, &oid, &policy, "search_text", json!({"query":"MARKER"}));
    assert_eq!(hits["total"], fixtures.len());
    for (path, body) in fixtures {
        let lines = run(&repo, &oid, &policy, "read_lines", json!({"path":path}));
        assert_eq!(lines["status"], "ok", "{path} {lines}");
        assert!(lines.get("projection").is_none());
        let actual = lines["results"].as_array().unwrap().iter().map(|row| row["line"].as_str().unwrap()).collect::<Vec<_>>();
        assert_eq!(actual, body.lines().collect::<Vec<_>>(), "{path}");
        let hit = hits["results"].as_array().unwrap().iter().find(|row| row["path"] == path).unwrap();
        assert_eq!(hit["line"], body.lines().find(|line| line.contains("MARKER")).unwrap());
    }
    for path in ["app/.env", "app/key.pem", "outside/source.rs"] {
        let args = json!({"path":path}).to_string();
        assert!(dispatch(&repo, &oid, &policy, &AtomicBool::new(false), None, "read_lines", &args, 6000).is_err());
    }
    for path in ["app/guide.md", "app/data.csv"] {
        let doc = run(&repo, &oid, &policy, "search_document", json!({"path":path, "query":"MARKER"}));
        assert!(doc["results"][0]["line"].as_str().unwrap().contains("MARKER"));
    }
}
