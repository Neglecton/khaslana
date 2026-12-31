use super::*;
use crate::git::test_support::git_test_support::{commit_all, init_repo, write_file};
use crate::ui_i18n::{resolve_in, validate};
use serde_json::Value;

use crate::ai::agent_loop::wiki_runtime::{answer, mock, response};
use std::sync::{Arc, Mutex};

fn evidence() -> Evidence {
    let mut evidence = Evidence::default();
    evidence.files.insert("src/lib.rs".into(), "blob".into());
    evidence
}

fn proposal(strategy: &str, path: &str) -> Value {
    json!({"strategy":strategy,"reason":"来自本地入口",
        "items":[{"title":"工作区","children":[{"title":"暂存","page_title":"暂存文件",
            "summary":"核对暂存入口","files":[path]}]}]})
}

fn call(name: &str, args: Value) -> String {
    response(json!({"tool_calls":[{"index":0,"id":"call_1","type":"function",
        "function":{"name":name,"arguments":args.to_string()}}]}), "tool_calls")
}

fn read(path: &str) -> String {
    call("read_lines", json!({"path":path,"start":1,"end":5}))
}

fn preview(path: &Path, commit: &str, old: &WikiCatalog, pages: &[WikiPageRecord], config: &PlanConfig,
    options: &WikiGenerationOptions, responses: Vec<String>) -> (PlanPreview, Vec<Value>) {
    let (client, server) = mock(responses);
    let result = plan_catalog(path, commit, None, &RepoClusterGraph::default(), old, pages, config,
        &client, TaskLanguages::default(), options, &AtomicBool::new(false)).unwrap().unwrap();
    (result, server.join().unwrap())
}

fn first_plan(path: &Path, commit: &str, file: &str) -> PlanPreview {
    preview(path, commit, &WikiCatalog::default(), &[], &PlanConfig::default(), &WikiGenerationOptions::default(),
        vec![read(file), answer("notes"), answer(&proposal("architecture", file).to_string())]).0
}

#[test]
fn defaults_strategies_templates_and_language_contracts() {
    let config: PlanConfig = serde_json::from_str("{}").unwrap();
    assert_eq!(config, PlanConfig::default());
    assert_eq!(config.depth, 4);
    assert!(config.show_overview && config.include_common && !config.include_ops && !config.include_tests);
    assert_eq!(config.strategy, "auto");
    assert!(config.roots.is_empty() && !config.restrict);
    validate(msg::ALL).unwrap();
    let policy = WikiAccessPolicy::default();
    for strategy in STRATEGIES {
        let mut config = PlanConfig { strategy: strategy.into(), ..Default::default() };
        if strategy == "custom" {
            assert!(config.validate().is_err());
            config.instructions = "  按实际流程  ".into();
        }
        config.validate().unwrap();
        let raw = proposal(strategy, "src/lib.rs").to_string();
        assert!(contract::parse(&raw, &evidence(), &config, &policy, false).is_ok());
        assert!(contract::parse(&proposal("auto", "src/lib.rs").to_string(), &evidence(), &config, &policy, false).is_err());
    }
    for template in ["overview", "screen", "feature", "api", "workflow", "domain", "architecture", "file"] {
        assert_ne!(template_focus(template, Language::En), template_focus(template, Language::ZhCn));
    }
    let languages = TaskLanguages { system: Language::En, output: Language::ZhCn };
    let mut options = WikiGenerationOptions::default();
    options.preferences.prompts.insert("outline".into(), crate::wiki::preferences::WikiPrompt::Replace("My outline".into()));
    let messages = prompt::messages(&config, languages, &options).unwrap();
    let AgentChatMessage::System(system) = &messages[0] else { panic!() };
    assert!(system.contains("My outline") && system.contains("children") && system.contains("Simplified Chinese"));
    assert_ne!(outline_contract(Language::En), outline_contract(Language::ZhCn));
}

#[test]
fn new_plan_keeps_document_on_a_branch_and_separate_child_evidence() {
    let (dir, repo, _) = init_repo();
    for path in ["entry.rs", "citations.rs", "export.rs"] { write_file(dir.path(), path, &format!("// {path}")); }
    let commit = commit_all(&repo, "domain").to_string();
    let plan = json!({"items":[{"title":"Wiki","files":["entry.rs"],"children":[
        {"title":"Citations","files":["citations.rs"]}, {"title":"Export","files":["export.rs"]}
    ]}]});
    let (draft, sent) = preview(dir.path(), &commit, &Default::default(), &[], &Default::default(), &Default::default(),
        vec![read("entry.rs"), read("citations.rs"), read("export.rs"), answer("ok"), answer(&plan.to_string())]);
    let nodes = draft.catalog.depth_first().unwrap();
    assert_eq!(nodes.len(), 4);
    let parent = nodes[1].1;
    assert!(parent.slug.is_some());
    for (i, file) in [(2, "citations.rs"), (3, "export.rs")] {
        let child = nodes[i].1;
        assert_eq!(child.parent.as_ref(), Some(&parent.id));
        assert_eq!(draft.catalog.specs[child.slug.as_ref().unwrap()].evidence, [file]);
    }
    assert!(sent[0]["messages"][0]["content"].as_str().unwrap().contains("父页"));
    assert!(outline_contract(Language::En).contains("parent document"));
}

#[test]
fn split_is_bound_to_one_leaf_and_preserves_existing_pages_and_specs() {
    let (dir, repo, _) = init_repo();
    write_file(dir.path(), "lib.rs", "pub mod wiki;");
    let commit = commit_all(&repo, "wiki").to_string();
    let mut initial = first_plan(dir.path(), &commit, "lib.rs");
    let slug = initial.new_pages[1].slug.clone();
    let pages = &mut initial.new_pages;
    let old = &mut initial.catalog;
    for page in &mut *pages {
        old.page_ids.insert(page.slug.clone(), format!("persistent-{}", page.slug));
        page.markdown = "OLD_BODY_NEVER_SENT".into();
        page.status = WikiPageStatus::Ready;
    }
    let config = PlanConfig::default();
    let options = WikiGenerationOptions::default();
    let split = |responses, cfg: &PlanConfig, selected: &str| {
        let (client, server) = mock(responses);
        let draft = plan_chapter_split(dir.path(), &commit, None, old, pages, cfg, selected,
            &client, TaskLanguages::default(), &options, &AtomicBool::new(false));
        (draft, server.join().unwrap())
    };
    let plan = json!({"items":[{"title":"Read","files":["lib.rs"]},{"title":"Write","files":["lib.rs"]}]});
    let (result, sent) = split(vec![read("lib.rs"), answer("notes"), answer(&plan.to_string())], &config, &slug);
    let mut preview = result.unwrap().unwrap();
    assert_eq!(preview.split_slug.as_ref(), Some(&slug));
    assert_eq!(preview.new_pages.len(), 2);
    assert_eq!(preview.catalog.page_ids, old.page_ids);
    assert!(preview.catalog.nodes.starts_with(&old.nodes) && preview.diff.removed.is_empty());
    assert_eq!(preview.catalog.specs[&slug], old.specs[&slug]);
    assert_eq!(preview.catalog.strategy, old.strategy);
    assert!(preview.new_pages.iter().all(|p| p.status == WikiPageStatus::Pending && p.markdown.is_empty()));
    let parent = old.nodes.iter().find(|n| n.slug.as_ref() == Some(&slug)).unwrap();
    assert!(preview.catalog.nodes[old.nodes.len()..].iter().all(|n| n.parent.as_ref() == Some(&parent.id)));
    for request in sent {
        let input = request["messages"].to_string();
        assert!(input.contains("entry_hints") && !input.contains("OLD_BODY_NEVER_SENT") && !input.contains(&slug));
    }
    preview.validate_source(dir.path(), &commit, old, pages, &config).unwrap();
    preview.split_slug = None;
    assert!(preview.validate_source(dir.path(), &commit, old, pages, &config).is_err());
    assert!(split(vec![], &config, "overview").0.is_err());
    assert!(split(vec![], &PlanConfig { depth: 2, ..config.clone() }, &slug).0.is_err());
    assert!(split(vec![], &PlanConfig { restrict: true, roots: vec!["other".into()], ..config.clone() }, &slug).0.is_err());
    for bad in [json!({"items":[]}), json!({"items":[{"title":"A","files":["lib.rs"]}]}),
        json!({"items":[{"title":"A","files":["lib.rs"]},{"title":"a","files":["lib.rs"]}]})] {
        assert!(split(vec![read("lib.rs"), answer("notes"), answer(&bad.to_string())], &config, &slug).0.is_err());
    }
}

#[test]
fn manual_split_still_accepts_the_original_protocol_and_publishes_a_sealed_preview() {
    let (dir, repo, _) = init_repo();
    let data = tempfile::tempdir().unwrap();
    write_file(dir.path(), "lib.rs", "pub mod wiki;\n");
    let commit = commit_all(&repo, "manual").to_string();
    let initial = first_plan(dir.path(), &commit, "lib.rs");
    let slug = &initial.new_pages[1].slug;
    let mut store = crate::wiki::store::WikiStore::open(data.path(), dir.path()).unwrap();
    let state = crate::wiki::WikiStateRecord {
        repo_path: dir.path().to_string_lossy().into_owned(), outline_commit_oid: commit.clone(), ..Default::default()
    };
    store.apply_catalog(&state, &initial.catalog, &initial.new_pages, &[]).unwrap();
    store.save_plan_config(r#"{"strategy":"workflow"}"#).unwrap();
    let old = store.load_catalog().unwrap();
    let pages = store.load_pages().unwrap();
    let config = PlanConfig { strategy: "workflow".into(), ..Default::default() };
    let raw = r#"{"items":[{"title":"Read","files":["lib.rs"]},{"title":"Write","files":["lib.rs"]}]}"#;
    let (client, server) = mock(vec![read("lib.rs"), answer("ok"), answer(raw)]);
    let preview = plan_chapter_split(dir.path(), &commit, None, &old, &pages, &config, slug, &client,
        TaskLanguages::default(), &Default::default(), &AtomicBool::new(false)).unwrap().unwrap();
    server.join().unwrap();
    preview.validate_source(dir.path(), &commit, &old, &pages, &config).unwrap();
    let mut changed = preview.clone();
    changed.new_pages[0].title = "forged".into();
    assert!(store.apply_chapter_split(&changed).is_err());
    store.apply_chapter_split(&preview).unwrap();
    let saved = store.load_catalog().unwrap();
    assert_eq!(saved.nodes, preview.catalog.nodes);
    assert_eq!(saved.page_ids[slug], old.page_ids[slug]);
    assert_eq!(store.load_plan_config().unwrap().as_deref(), Some(r#"{"strategy":"workflow"}"#));
    assert!(store.apply_chapter_split(&preview).is_err());
}

fn split_catalog() -> WikiCatalog {
    let mut catalog = WikiCatalog { config_json: r#"{"restrict":true,"roots":["src"]}"#.into(), ..Default::default() };
    for (id, parent, slug) in [
        ("group", None, None), ("entry", Some("group"), Some("entry")),
        ("nested", Some("root"), None), ("leaf", Some("nested"), Some("leaf")), ("root", None, Some("root")),
    ] {
        catalog.nodes.push(CatalogNode {
            id: id.into(), title: id.into(), parent: parent.map(String::from), slug: slug.map(String::from),
        });
        if let Some(slug) = slug {
            catalog.page_ids.insert(slug.into(), format!("id-{slug}"));
            catalog.specs.insert(slug.into(), PageSpec {
                title: slug.into(), template: "feature".into(), roots: vec!["src/wiki".into()], ..Default::default()
            });
        }
    }
    catalog
}

#[test]
fn automatic_capacity_counts_groups_for_depth_but_only_documents_for_recursion() {
    let mut catalog = split_catalog();
    let config = PlanConfig::default();
    let policy = WikiAccessPolicy::default();
    let capacity = |slug, catalog: &WikiCatalog, recursive| split_capacity(slug, catalog, &config, &policy, recursive).unwrap();
    assert_eq!(capacity("entry", &catalog, false), MAX_NODES - 5);
    assert_eq!(capacity("leaf", &catalog, false), 0);
    assert_eq!(capacity("leaf", &catalog, true), MAX_NODES - 5);
    assert_eq!(capacity("root", &catalog, true), 0);
    assert_eq!(capacity("unlisted", &catalog, true), 0);
    let shallow = PlanConfig { depth: 3, ..Default::default() };
    assert_eq!(split_capacity("leaf", &catalog, &shallow, &policy, true).unwrap(), 0);
    let outside = PlanConfig { restrict: true, roots: vec!["src/other".into()], ..Default::default() };
    assert_eq!(split_capacity("entry", &catalog, &outside, &policy, true).unwrap(), 0);
    let narrower = policy.narrowed(&["src/wiki/file.rs".into()]);
    assert_eq!(split_capacity("entry", &catalog, &config, &narrower, true).unwrap(), 0);
    for template in ["overview", "file", "symbol", "feature"] {
        catalog.specs.get_mut("entry").unwrap().template = template.into();
        assert_eq!(capacity("entry", &catalog, true) > 0, template == "feature");
    }
    for index in catalog.nodes.len()..MAX_NODES - 1 {
        let name = format!("extra-{index}");
        catalog.nodes.push(CatalogNode { id: name.clone(), title: name.clone(), slug: Some(name), parent: None });
    }
    assert_eq!(capacity("entry", &catalog, true), 0);
    catalog.nodes.pop();
    assert_eq!(capacity("entry", &catalog, true), 2);
}

#[test]
fn automatic_suggestion_requires_direct_children_and_every_file_in_the_observed_scope() {
    let (dir, repo, _) = init_repo();
    for file in ["src/wiki/a.rs", "src/wiki/b.rs", "src/wiki/unseen.rs", "src/wiki2/other.rs"] {
        write_file(dir.path(), file, "fn run() {}\n");
    }
    commit_all(&repo, "fixture");
    let tree = repo.head().unwrap().peel_to_tree().unwrap();
    let catalog = split_catalog();
    let config = PlanConfig::default();
    let policy = WikiAccessPolicy::default();
    let valid = json!({"reason":"入口保留读写协作说明", "items":[
        {"title":"Read", "summary":"Read data", "files":["src/wiki/a.rs"]},
        {"title":"Write", "summary":"Write data", "files":["src/wiki/b.rs"]}
    ]});
    let parse = |raw: &str| {
        let mut evidence = SplitEvidence::default();
        evidence.observe(&tree, &policy, "read_lines", r#"{"results":[{"path":"src/wiki/a.rs"},{"file_path":"src/wiki/b.rs"},{"path":"src/wiki2/other.rs"},{"path":"src/wiki/missing.rs"}]}"#);
        evidence.proposal(raw, "entry", &catalog, &config, &policy).unwrap()
    };
    let raw = valid.to_string();
    let proposal = parse(&format!("```json\n{raw}\n```")).unwrap();
    assert_eq!(proposal.slug(), "entry");
    assert_eq!(proposal.reason(), "入口保留读写协作说明");
    assert_eq!(proposal.children().len(), 2);
    assert_eq!(proposal.children()[0].roots, ["src/wiki"]);
    assert_eq!(proposal.children()[1].evidence, ["src/wiki/b.rs"]);
    assert!(SplitEvidence::default().proposal(&raw, "entry", &catalog, &config, &policy).unwrap().is_none());
    for bad in ["malformed".into(), r#"{"items":[]}"#.into(), raw.replace("\"reason\":", "\"reason\":\"x\",\"reason\":"),
        json!({"items":valid["items"]}).to_string(), json!({"reason":"why", "items":[valid["items"][0]]}).to_string(),
        raw.replace("\"Write\"", "\"read\""), raw.replace("\"Read\"", "\"entry\""), raw.replace("Write data", " "),
    ] { assert!(parse(&bad).is_none(), "{bad}"); }
    for field in ["template", "page_title", "reuse", "slug", "expand", "children"] {
        let mut bad = valid.clone();
        bad["items"][0][field] = Value::Null;
        assert!(parse(&bad.to_string()).is_none(), "{field}");
    }
    for path in ["src/wiki/unseen.rs", "src/wiki/missing.rs", "src/wiki2/other.rs", "../escape.rs", "src/wiki/.env", ""] {
        let mut bad = valid.clone();
        bad["items"][1]["files"] = json!(["src/wiki/b.rs", path]);
        assert!(parse(&bad.to_string()).is_none(), "{path}");
    }
    let mut mixed = SplitEvidence::default();
    mixed.observe(&tree, &policy, "read_lines", r#"{"results":[{"path":"src/wiki/a.rs"},{"path":"src/wiki/b.rs"}]}"#);
    write_file(dir.path(), "src/wiki/b.rs", "fn changed() {}\n");
    commit_all(&repo, "new tree");
    let changed = repo.head().unwrap().peel_to_tree().unwrap();
    mixed.observe(&changed, &policy, "read_lines", r#"{"results":[{"path":"src/wiki/b.rs"}]}"#);
    assert!(mixed.proposal(&raw, "entry", &catalog, &config, &policy).unwrap().is_none());
}

#[test]
fn preserving_identity_spec_opt_in_and_rechecking_versions() {
    let (dir, repo, _) = init_repo();
    write_file(dir.path(), "lib.rs", "pub mod checkout;");
    let commit = commit_all(&repo, "fixture").to_string();
    let first = first_plan(dir.path(), &commit, "lib.rs");
    let mut old = first.catalog;
    let mut pages = first.new_pages;
    let slug = pages[1].slug.clone();
    pages[1].markdown = "OldMarkdownOnly".into();
    pages[1].status = WikiPageStatus::Ready;
    old.page_ids.insert(slug.clone(), "immutable-page".into());
    old.page_ids.insert("overview".into(), "immutable-overview".into());
    old.spec_revisions.insert(slug.clone(), 9);
    old.data_version = 11;
    old.revision = 8;
    let config = PlanConfig { show_overview: false, ..Default::default() };
    let policy = WikiAccessPolicy::default();
    let mut preview = PlanPreview::begin(dir.path(), WikiHead::read(dir.path()).unwrap(), &old, &pages, &config, Language::ZhCn, &policy, None).unwrap();
    let tree = repo.head().unwrap().peel_to_tree().unwrap();
    let mut evidence = Evidence::default();
    evidence.observe(&tree, &policy, "read_lines", r#"{"results":[{"path":"lib.rs"}]}"#);
    evidence.offer_pages(&tree, &old, &pages, &policy, "test", &AtomicBool::new(false)).unwrap();
    let data = prompt::final_request(&evidence, Language::ZhCn, 4096);
    assert!(!data.contains("OldMarkdownOnly") && !data.contains("immutable-page"));
    let reference = evidence.references.keys().next().unwrap();
    assert_eq!(evidence.references[reference].title, "暂存文件");
    let raw = json!({"strategy":"architecture","reason":"重排",
        "items":[{"title":"已改名","reuse":reference,"page_title":"新标题","files":null}]}).to_string();
    let plan = contract::parse(&raw, &evidence, &config, &policy, false).unwrap_or_else(|e| panic!("{}", e.kind));
    preview.finish(plan, evidence, Language::ZhCn).unwrap();
    assert_eq!(preview.catalog.revision, 8);
    assert_eq!(preview.catalog.data_version, 11);
    assert_eq!(preview.catalog.page_ids, old.page_ids);
    assert_eq!(preview.catalog.specs, old.specs);
    assert!(preview.new_pages.is_empty());
    assert_eq!(preview.diff.removed, ["overview"]);
    assert_eq!(preview.diff.renamed, [slug.clone()]);
    assert_eq!(preview.diff.moved, [slug.clone()]);
    assert_eq!(preview.catalog.nodes[0].id, old.nodes.iter().find(|n| n.slug.as_ref() == Some(&slug)).unwrap().id);
    assert!(preview.select_spec_changes(&BTreeSet::from(["unknown".into()])).is_err());
    preview.select_spec_changes(&BTreeSet::from([slug.clone()])).unwrap();
    assert_eq!(preview.catalog.specs[&slug].title, "新标题");
    assert!(preview.catalog.changed_specs.contains(&slug));
    preview.validate_source(dir.path(), &commit, &old, &pages, &config).unwrap();
    preview.select_spec_changes(&BTreeSet::new()).unwrap();
    assert_eq!(preview.catalog.specs, old.specs);
    assert_eq!(preview.catalog.changed_specs, old.changed_specs);
    assert_eq!(pages[1].markdown, "OldMarkdownOnly");
    let mut changed = old.clone();
    changed.spec_revisions.insert(slug.clone(), 10);
    assert!(preview.validate_source(dir.path(), &commit, &changed, &pages, &config).is_err());
    assert!(preview.validate_source(dir.path(), &commit, &old, &pages, &PlanConfig::default()).is_err());
    pages[1].markdown = "newer".into();
    assert!(preview.validate_source(dir.path(), &commit, &old, &pages, &config).is_err());
    pages[1].markdown = "OldMarkdownOnly".into();
    preview.catalog.nodes.clear();
    assert!(preview.validate_source(dir.path(), &commit, &old, &pages, &config).is_err());
}

#[test]
fn narrowed_scope_never_relabels_old_content_or_claims_existing_slugs() {
    let (dir, repo, _) = init_repo();
    write_file(dir.path(), "src/lib.rs", "pub mod checkout;");
    write_file(dir.path(), "legacy/hidden.rs", "pub mod other;");
    let commit = commit_all(&repo, "fixture").to_string();
    let initial = first_plan(dir.path(), &commit, "src/lib.rs");
    let mut old = initial.catalog;
    let mut pages = initial.new_pages;
    for (i, page) in pages.iter_mut().enumerate() {
        page.markdown = "LegacyOnly".into();
        page.status = WikiPageStatus::Ready;
        old.page_ids.insert(page.slug.clone(), format!("known-{i}"));
        old.generated_roots.insert(page.slug.clone(), Vec::new());
    }
    let config = PlanConfig { restrict: true, roots: vec!["src".into()], ..Default::default() };
    let (preview, requests) = preview(dir.path(), &commit, &old, &pages, &config, &WikiGenerationOptions::default(),
        vec![read("src/lib.rs"), answer("notes"), answer(&proposal("architecture", "src/lib.rs").to_string())]);
    let data = json!(requests).to_string();
    assert!(!data.contains("LegacyOnly") && !data.contains("hidden.rs") && !data.contains("known-"));
    assert_eq!(preview.new_pages.len(), 1);
    assert!(!old.page_ids.contains_key(&preview.new_pages[0].slug));
    assert_eq!(preview.catalog.page_ids, old.page_ids);
    assert_eq!(preview.catalog.specs["overview"], old.specs["overview"]);
    assert_eq!(preview.catalog.unlisted_slugs().len(), 2);
    assert_eq!(preview.diff.removed.len(), 2);
    assert!(preview.new_pages[0].markdown.is_empty());
}


#[test]
fn planning_text_is_not_a_path_or_content_filter() {
    let policy = WikiAccessPolicy::new(vec!["src".into()], Default::default());
    let mut config = PlanConfig::default();
    config.instructions = "说明客户数据、token 与 /api/users 的关系".into();
    let messages = prompt::messages(&config, TaskLanguages::default(), &WikiGenerationOptions::default()).unwrap();
    let AgentChatMessage::User(payload) = &messages[1] else { panic!() };
    assert_eq!(serde_json::from_str::<Value>(payload).unwrap()["instructions"], config.instructions);
    for text in ["API /api/orders", "客户样本与令牌", "token = value", "src/lib.rs -> Result<T>", "https://example.org/docs", "SELECT * FROM users"] {
        let mut raw = proposal("architecture", "src/lib.rs");
        raw["reason"] = json!(text);
        raw["items"][0]["title"] = json!(text);
        let result = contract::parse(&raw.to_string(), &evidence(), &config, &policy, false).unwrap_or_else(|err| panic!("{}", err.kind));
        assert_eq!(result.reason, text);
        assert_eq!(result.nodes[0].title, text);
    }
    for path in ["src/.env", "other/lib.rs", "../src/lib.rs"] {
        let raw = proposal("architecture", path);
        assert!(contract::parse(&raw.to_string(), &evidence(), &config, &policy, false).is_err());
    }
}

#[path = "planning_flow.rs"]
mod flow;
