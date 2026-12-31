use super::*;
use crate::wiki::catalog::{CatalogNode, PageSpec, WikiCatalog};
use crate::wiki::export::export_wiki_markdown_site;
use crate::wiki::planning::{PlanConfig, SplitEvidence, SplitProposal};
use crate::wiki::workspace::WikiHead;
use crate::wiki::store::WIKI_SCHEMA_VERSION;
use rusqlite::{Connection, params};
use std::fs;

#[test]
fn catalog_and_export_messages_have_matching_bilingual_templates() {
    use crate::wiki::catalog::{INVALID_CATALOG, INVALID_EVIDENCE, INVALID_SCOPE, UNKNOWN_VERSION};
    let mut messages = crate::wiki::export::EXPORT_MESSAGES.to_vec();
    use crate::wiki::catalog::{GUIDE_CHAPTER, GUIDE_CONTENT, MODULE_GUIDE};
    messages.extend([UNKNOWN_VERSION, INVALID_CATALOG, INVALID_EVIDENCE, INVALID_SCOPE, MODULE_GUIDE, GUIDE_CHAPTER, GUIDE_CONTENT]);
    crate::ui_i18n::validate(&messages).unwrap();
}

#[test]
fn overview_uses_live_mounted_pages_in_tree_order_without_changing_the_draft() {
    let mut overview = sample_page("overview", WikiPageKind::Overview, "base", &[]);
    overview.markdown = "# Intro".into();
    overview.language = "zh-CN".into();
    let mut catalog = WikiCatalog::default();
    catalog.nodes = vec![node("Home", None, Some("overview")), node("Group", None, None),
        node("Nested", Some("Group"), None), node("Moved [page]", Some("Nested"), Some("a")),
        node("Outside", None, Some("outside")), node("Missing", None, Some("missing"))];
    catalog.config_json = r#"{"restrict":true,"roots":["src"]}"#.into();
    let spec = PageSpec { roots: vec!["src".into()], summary: "One line\n[forged](https://example.invalid)".into(), ..Default::default() };
    catalog.specs.insert("a".into(), spec.clone());
    let mut pages = vec![overview.clone(), pending("old"), pending("outside"), pending("a")];
    for i in 0..500 {
        let slug = format!("page-{i}");
        catalog.nodes.push(node(&format!("Title {i}"), Some("Group"), Some(&slug)));
        catalog.specs.insert(slug.clone(), PageSpec { summary: "responsibility".into(), ..spec.clone() });
        pages.push(pending(&slug));
    }
    pages.reverse();
    let text = catalog.reading_markdown(&overview, &pages);
    assert!(text.contains("## 模块导航") && text.contains("### Group / Nested"));
    assert!(text.contains("| 章节 | 主要内容 |\n| --- | --- |"));
    assert!(text.contains(r"| [Moved \[page\]](klado-wiki://a) | One line \[forged\]"));
    let links: Vec<_> = pulldown_cmark::Parser::new_ext(&text, pulldown_cmark::Options::ENABLE_TABLES).filter_map(|event| match event {
        pulldown_cmark::Event::Start(pulldown_cmark::Tag::Link { dest_url, .. }) => Some(dest_url.into_string()),
        _ => None,
    }).collect();
    assert_eq!(links.len(), 501);
    assert_eq!(links[0], "klado-wiki://a");
    for i in 0..500 { assert_eq!(links[i + 1], format!("klado-wiki://page-{i}")); }
    assert_eq!(overview.markdown, "# Intro");
    assert_eq!(catalog.reading_markdown(&pages[0], &pages), "");
    catalog.nodes[3].title = "Edited".into();
    overview.language = "en".into();
    let updated = catalog.reading_markdown(&overview, &pages);
    assert!(updated.contains("## Module guide") && updated.contains("[Edited](klado-wiki://a)"));
    assert!(!updated.contains("Moved"));
}

#[test]
fn legacy_overview_restores_only_standalone_source_links_and_renders_topics() {
    let mut page = sample_page("overview", WikiPageKind::Overview, "base", &[]);
    page.prompt_version = 4;
    page.markdown = concat!("从 `[main](klado-src://src/main.rs#L5422-L5581)` 进入。\n\n",
        "`[hidden](klado-src://outside.rs#L1)` `[secret](klado-src://src/.env#L1)` ",
        "`[external](https://example.invalid)` `[file](klado-src://src/lib.rs)`\n\n",
        "[原标签 `[main](klado-src://src/main.rs#L9)`](klado-wiki://chapter)\n\n",
        "```md\n`[example](klado-src://src/test.rs#L3)`\n```").into();
    let mut catalog = WikiCatalog { config_json: r#"{"restrict":true,"roots":["src"]}"#.into(), ..Default::default() };
    catalog.nodes = vec![node("应用入口", None, None), node("启动", Some("应用入口"), Some("chapter"))];
    catalog.specs.insert("chapter".into(), PageSpec { roots: vec!["src".into()], summary: "核实应用启动与窗口装配。".into(), ..Default::default() });
    let targets = [pending("chapter")];
    let body = catalog.reading_markdown(&page, &targets);
    assert!(body.starts_with("从 [main](klado-src://src/main.rs#L5422-L5581) 进入。"));
    for label in ["hidden", "secret", "external", "file", "example"] { assert!(body.contains(&format!("`[{label}]"))); }
    assert!(body.contains("原标签 `[main]"));
    assert!(body.contains("### 应用入口\n\n| 章节 | 主要内容 |"));
    assert!(body.contains("| [启动](klado-wiki://chapter) | 应用启动与窗口装配 |"));
    assert!(page.markdown.starts_with("从 `[main]"));
    assert_eq!(catalog.specs["chapter"].summary, "核实应用启动与窗口装配。");
    page.prompt_version = crate::wiki::WIKI_OVERVIEW_SOURCE_LINKS_VERSION;
    assert!(catalog.reading_markdown(&page, &targets).starts_with(&page.markdown));
}

#[test]
fn chapter_context_follows_the_current_branch_and_direct_group_after_moves() {
    let mut catalog = WikiCatalog {
        nodes: vec![node("Home", None, Some("overview")), node("Root", None, Some("root")),
            node("Other", None, Some("other")), node("Group", Some("Root"), None),
            node("Nested", Some("Group"), None), node("Before", Some("Nested"), Some("before")),
            node("Child", Some("Nested"), Some("child")), node("After", Some("Nested"), Some("after")),
            node("Peer", Some("Root"), Some("peer")), node("Inner", Some("Child"), None),
            node("Leaf", Some("Inner"), Some("leaf"))],
        ..Default::default()
    };
    catalog.page_ids.insert("file-x".into(), "permanent-file-id".into());
    catalog.specs.insert("file-x".into(), PageSpec { template: "file".into(), ..Default::default() });
    for slug in ["overview", "file-x", "unknown", "other"] {
        let context = catalog.chapter_context(slug).unwrap();
        assert!(!context.is_parent && context.parent.is_none() && context.children.is_empty() && context.siblings.is_empty());
    }
    let root = catalog.chapter_context("root").unwrap();
    assert!(root.is_parent && root.parent.is_none() && root.siblings.is_empty());
    assert_eq!(root.children.iter().map(|(slug, _)| slug.as_str()).collect::<Vec<_>>(), ["before", "child", "after", "peer"]);
    let child = catalog.chapter_context("child").unwrap();
    assert_eq!(child.parent, Some(("root".into(), "Root".into())));
    assert!(child.is_parent);
    assert_eq!(child.children, [("leaf".to_owned(), "Leaf".to_owned())]);
    assert_eq!(child.siblings, [("before".to_owned(), "Before".to_owned()), ("after".to_owned(), "After".to_owned())]);
    assert_eq!(catalog.chapter_context("leaf").unwrap().parent, Some(("child".into(), "Child".into())));

    catalog.nodes[6].parent = Some("Other".into());
    catalog.nodes[6].title = "Renamed".into();
    let moved = catalog.chapter_context("child").unwrap();
    assert_eq!(moved.parent, Some(("other".into(), "Other".into())));
    assert!(moved.siblings.is_empty());
    assert_eq!(catalog.chapter_context("other").unwrap().children, [("child".to_owned(), "Renamed".to_owned())]);
    assert_eq!(catalog.chapter_context("leaf").unwrap().parent, Some(("child".into(), "Renamed".into())));
}

#[test]
fn chapter_navigation_keeps_only_local_links_and_honors_the_supplied_page_set() {
    let catalog = WikiCatalog {
        nodes: vec![node("Home", None, Some("overview")), node("Domain", Some("Home"), None),
            node("Parent [one]", Some("Domain"), Some("parent")), node("Layer", Some("Parent [one]"), None),
            node("Subgroup", Some("Layer"), None), node("Child", Some("Subgroup"), Some("child")),
            node("Draft", Some("Subgroup"), Some("draft")), node("Leaf", Some("Child"), Some("leaf")),
            node("Unrelated", None, Some("unrelated"))],
        ..Default::default()
    };
    let overview = sample_page("overview", WikiPageKind::Overview, "base", &[]);
    let mut parent = sample_page("parent", WikiPageKind::Module, "base", &[]);
    parent.language = "en".into();
    let child = sample_page("child", WikiPageKind::Module, "base", &[]);
    let mut leaf = sample_page("leaf", WikiPageKind::Module, "base", &[]);
    leaf.parent_slug = Some("unrelated".into());
    let draft = pending("draft");
    let other = sample_page("unrelated", WikiPageKind::Module, "base", &[]);
    let pages = [&draft, &leaf, &other, &child, &parent, &overview];
    let home = catalog.reading_markdown(&overview, pages);
    assert!(home.contains("### Domain") && home.contains(r"[Parent \[one\]](klado-wiki://parent)"));
    assert!(home.contains("klado-wiki://unrelated"));
    assert!(!home.contains("klado-wiki://child") && !home.contains("klado-wiki://draft") && !home.contains("### Layer"));
    let body = catalog.reading_markdown(&parent, pages);
    assert!(body.starts_with(&parent.markdown) && body.contains("## Module guide"));
    assert!(body.contains("### Layer / Subgroup\n\n| Chapter | What you'll find |"));
    assert!(body.contains("[Child](klado-wiki://child)") && body.contains("[Draft](klado-wiki://draft)"));
    assert!(!body.contains("klado-wiki://leaf") && !body.contains("klado-wiki://unrelated"));
    let middle = catalog.reading_markdown(&child, pages);
    assert!(middle.contains(r"[Parent \[one\]](klado-wiki://parent)") && middle.contains("## 模块导航"));
    assert!(middle.contains("[Leaf](klado-wiki://leaf)") && !middle.contains("klado-wiki://draft"));
    let bottom = catalog.reading_markdown(&leaf, pages);
    assert!(bottom.contains("[Child](klado-wiki://child)"));
    assert_eq!(bottom.matches("klado-wiki://").count(), 1);
    assert!(!bottom.contains("## 模块导航"));
    assert_eq!(catalog.reading_markdown(&draft, pages), "");
    assert_eq!(catalog.reading_markdown(&other, pages), other.markdown);
    assert_eq!(catalog.reading_markdown(&child, [&child, &draft]), child.markdown);
    let selected = catalog.reading_markdown(&parent, [&parent, &child]);
    assert!(selected.contains("klado-wiki://child") && !selected.contains("Draft"));
    assert_eq!(catalog.reading_markdown(&parent, [&parent, &leaf]), parent.markdown);
}

#[test]
fn empty_module_parents_offer_navigation_without_marking_failed_or_pending_pages_ready() {
    let catalog = WikiCatalog {
        nodes: vec![node("Home", None, Some("overview")), node("Root", None, Some("root")),
            node("Parent", Some("Root"), Some("parent")), node("Group", Some("Parent"), None),
            node("Child", Some("Group"), Some("child"))],
        ..Default::default()
    };
    let mut overview = pending("overview");
    overview.kind = WikiPageKind::Overview;
    let root = sample_page("root", WikiPageKind::Module, "base", &[]);
    let child = pending("child");
    for status in [WikiPageStatus::Failed, WikiPageStatus::Pending] {
        let mut parent = pending("parent");
        parent.status = status;
        let original = parent.clone();
        let pages = [&overview, &root, &parent, &child];
        let body = catalog.reading_markdown(&parent, pages);
        assert!(body.starts_with("## 模块导航") && body.contains("### Group"));
        assert!(body.contains("[Child](klado-wiki://child)"));
        assert_eq!(parent, original);
        assert_eq!(catalog.reading_markdown(&parent, [&root]), "");
        assert_eq!(catalog.reading_markdown(&overview, pages), "");
        assert_eq!(catalog.reading_markdown(&child, pages), "");
        assert_eq!(catalog.reading_markdown(&root, [&root]), root.markdown);
    }
}

#[test]
fn chapter_links_respect_scopes_page_identity_and_invalid_hierarchies() {
    let mut catalog = WikiCatalog {
        config_json: r#"{"restrict":true,"roots":["src"]}"#.into(),
        nodes: vec![node("Parent", None, Some("parent")), node("Area", Some("Parent"), Some("area")),
            node("First", Some("Area"), Some("first")), node("Duplicate", Some("Area"), Some("alias")),
            node("Self", Some("Area"), Some("self")), node("Wrong scope", Some("Area"), Some("other")),
            node("Outside", Some("Area"), Some("outside")), node("Unknown scope", Some("Area"), Some("unknown")),
            node("Invalid", Some("Area"), Some("bad)")), node("Same title", Some("Area"), Some("second"))],
        ..Default::default()
    };
    catalog.nodes[9].title = "First".into();
    for (slug, root) in [("parent", "src"), ("area", "src/ui"), ("first", "src/ui/a"), ("alias", "src/ui"),
        ("self", "src/ui"), ("other", "src/ui2"), ("outside", "other"), ("bad)", "src/ui"), ("second", "src/ui")] {
        catalog.specs.insert(slug.into(), PageSpec { roots: vec![root.into()], ..Default::default() });
    }
    for (slug, id) in [("area", "id-1"), ("self", "id-1"), ("first", "id-2"), ("alias", "id-2")] {
        catalog.page_ids.insert(slug.into(), id.into());
    }
    let page = sample_page("area", WikiPageKind::Module, "base", &[]);
    let pages: Vec<_> = catalog.nodes.iter().filter_map(|node| node.slug.as_deref().map(pending)).collect();
    let context = catalog.chapter_context("area").unwrap();
    assert!(context.parent.is_none());
    assert_eq!(context.children, [("first".to_owned(), "First".to_owned()), ("second".to_owned(), "First".to_owned())]);
    let body = catalog.reading_markdown(&page, &pages);
    assert_eq!(body.matches("klado-wiki://").count(), 2);
    assert!(body.contains("[First](klado-wiki://first)") && body.contains("[First](klado-wiki://second)"));
    let first = catalog.chapter_context("first").unwrap();
    assert!(first.siblings.is_empty() && first.parent.is_none());
    catalog.generated_roots.insert("area".into(), vec!["src/ui/a".into()]);
    let previous = catalog.reading_markdown(&page, &pages);
    assert!(previous.contains("klado-wiki://first") && !previous.contains("klado-wiki://second"));
    catalog.generated_roots.insert("first".into(), vec!["src".into()]);
    assert_eq!(catalog.reading_markdown(&page, &pages), page.markdown);
    catalog.generated_roots.clear();
    catalog.config_json = r#"{"restrict":true,"roots":[]}"#.into();
    assert!(catalog.chapter_context("area").is_err());
    assert_eq!(catalog.reading_markdown(&page, &pages), page.markdown);
    catalog.config_json.clear();
    catalog.nodes[0].parent = Some("Area".into());
    assert!(catalog.chapter_context("area").is_err());
    assert_eq!(catalog.reading_markdown(&page, &pages), page.markdown);
}

#[test]
fn wide_chapter_groups_limit_neighbors_without_truncating_the_child_guide() {
    let mut catalog = WikiCatalog { nodes: vec![node("Root", None, Some("root"))], ..Default::default() };
    let mut pages = Vec::new();
    for i in 0..500 {
        let slug = format!("part-{i}");
        catalog.nodes.push(node(&slug, Some("Root"), Some(&slug)));
        pages.push(pending(&slug));
    }
    let root = sample_page("root", WikiPageKind::Module, "base", &[]);
    assert_eq!(catalog.chapter_context("root").unwrap().children.len(), 500);
    let body = catalog.reading_markdown(&root, &pages);
    assert_eq!(body.matches("klado-wiki://").count(), 500);
    let middle = catalog.chapter_context("part-250").unwrap();
    assert_eq!(middle.siblings.iter().map(|(slug, _)| slug.as_str()).collect::<Vec<_>>(),
        ["part-248", "part-249", "part-251", "part-252"]);
    assert_eq!(catalog.chapter_context("part-0").unwrap().siblings.len(), 4);
    assert_eq!(catalog.chapter_context("part-499").unwrap().siblings.len(), 4);
    let leaf = sample_page("part-250", WikiPageKind::Module, "base", &[]);
    let one_target = std::iter::once(&root).chain(std::iter::from_fn(|| panic!("叶子页不应继续收集其它目标")));
    assert_eq!(catalog.reading_markdown(&leaf, one_target).matches("klado-wiki://").count(), 1);
}

#[test]
fn overview_evidence_samples_different_groups_and_omits_unmounted_pages() {
    let mut catalog = WikiCatalog::default();
    for root in ["first", "second"] {
        catalog.nodes.push(node(root, None, None));
        for n in 0..200 {
            let slug = format!("{root}-{n}");
            catalog.nodes.push(node(&slug, Some(root), Some(&slug)));
            catalog.specs.insert(slug.clone(), PageSpec { evidence: vec![format!("src/{slug}.rs")], ..Default::default() });
        }
    }
    catalog.specs.insert("old".into(), PageSpec { evidence: vec!["old.rs".into()], ..Default::default() });
    let topics = catalog.overview_topics().unwrap();
    assert_eq!(topics[0].0, "first-0");
    assert_eq!(topics[1].0, "second-0");
    assert!(topics.len() < 400 && topics.iter().all(|(_, path)| path != "old.rs"));
}

#[test]
fn exported_overview_links_only_to_exported_chapters() {
    let (root, repo, _) = init_repo();
    let data = tempfile::tempdir().unwrap();
    write_file(root.path(), "src/a.rs", "first\n");
    let base = commit_all(&repo, "base");
    let st = state(root.path(), &base);
    let mut store = WikiStore::open(data.path(), root.path()).unwrap();
    let mut overview = sample_page("overview", WikiPageKind::Overview, &base, &[]);
    overview.markdown = "# Intro".into();
    let pages = [overview, sample_page("chapter", WikiPageKind::Module, &base, &[]), pending("draft")];
    store.replace_outline_pages(&st, &pages, &[]).unwrap();
    let summary = export_wiki_markdown_site(root.path(), data.path(), data.path()).unwrap();
    let doc = fs::read_to_string(summary.output_dir.join("pages/overview.md")).unwrap();
    assert!(doc.contains("](./chapter.md)"), "{doc}");
    assert!(!doc.contains("draft.md") && !doc.contains("klado-wiki:"));
}

#[test]
fn export_rewrites_chapter_links_without_adding_unavailable_targets_or_changing_the_store() {
    let (root, repo, _) = init_repo();
    let data = tempfile::tempdir().unwrap();
    write_file(root.path(), "src/main.rs", "fn main() {}\n");
    let base = commit_all(&repo, "base");
    let st = state(root.path(), &base);
    let mut store = WikiStore::open(data.path(), root.path()).unwrap();
    let pages = [sample_page("overview", WikiPageKind::Overview, &base, &[]),
        sample_page("parent", WikiPageKind::Module, &base, &[]),
        sample_page("child", WikiPageKind::Module, &base, &[]), pending("draft")];
    store.replace_outline_pages(&st, &pages, &[]).unwrap();
    let mut catalog = store.load_catalog().unwrap();
    catalog.nodes = vec![node("Home", None, Some("overview")), node("Parent", None, Some("parent")),
        node("Group", Some("Parent"), None), node("Renamed", Some("Group"), Some("child")),
        node("Not ready", Some("Group"), Some("draft"))];
    store.apply_catalog(&st, &catalog, &[], &[]).unwrap();
    let before = store.load_pages().unwrap();
    let summary = export_wiki_markdown_site(root.path(), data.path(), data.path()).unwrap();
    assert_eq!(summary.page_count, 3);
    let dir = summary.output_dir.join("pages");
    let overview = fs::read_to_string(dir.join("overview.md")).unwrap();
    let parent = fs::read_to_string(dir.join("parent.md")).unwrap();
    let child = fs::read_to_string(dir.join("child.md")).unwrap();
    assert!(overview.contains("[Parent](./parent.md)") && !overview.contains("child.md"));
    assert!(parent.contains("[Renamed](./child.md)") && child.contains("[Parent](./parent.md)"));
    assert!(!dir.join("draft.md").exists());
    for body in [&overview, &parent, &child] {
        assert!(!body.contains("Not ready") && !body.contains("draft.md") && !body.contains("klado-wiki:"));
    }
    assert_eq!(store.load_pages().unwrap(), before);
}

#[test]
fn applied_tree_exports_only_direct_extras_and_verified_worktree_links() {
    let (root, repo, _) = init_repo();
    let data = tempfile::tempdir().unwrap();
    write_file(root.path(), "src/a.rs", "first\nsecond\n");
    write_file(root.path(), "src/b.rs", "first\nsecond\n");
    let base = commit_all(&repo, "base");
    let st = state(root.path(), &base);
    let mut store = WikiStore::open(data.path(), root.path()).unwrap();
    let mut pages = vec![sample_page("a", WikiPageKind::Module, &base, &[]),
        sample_page("b", WikiPageKind::Module, &base, &[]),
        sample_page("c", WikiPageKind::Module, &base, &[]), pending("pending")];
    pages[0].title = "Same".into();
    pages[1].title = "Same".into();
    pages[0].markdown = "[b](klado-wiki://b)\n\n[old](klado-src://src/a.rs#L2)\n\n[ok](klado-src://src/b.rs#L2)\n\n[bad](klado-src://.env.production#L1)\n\npassword=example_text\n\n[x](klado-src://../outside.txt#L1)".into();
    pages[1].markdown = "[c](klado-wiki://c)".into();
    pages[2].markdown = "NOT_LINKED".into();
    store.replace_outline_pages(&st, &pages, &[]).unwrap();
    let mut catalog = store.load_catalog().unwrap();
    catalog.nodes = vec![node("Group", None, None), node("Layer", Some("Group"), None),
        node("Alias", Some("Layer"), Some("a")), node("Pending", Some("Group"), Some("pending"))];
    store.apply_catalog(&st, &catalog, &[], &[]).unwrap();
    write_file(root.path(), "src/a.rs", "first\nmutate\n");
    let summary = export_wiki_markdown_site(root.path(), data.path(), &root.path().join("docs")).unwrap();
    assert_eq!(summary.page_count, 2);
    let site = summary.output_dir;
    let readme = fs::read_to_string(site.join("README.md")).unwrap();
    assert!(readme.contains("- Group\n  - Layer\n    - [Alias](pages/a.md)"), "{readme}");
    assert!(readme.contains("待生成") && readme.contains("附加文档") && readme.contains(&base));
    assert!(!site.join("pages/c.md").exists());
    let main = fs::read_to_string(site.join("pages/a.md")).unwrap();
    assert!(main.contains(&base) && main.contains("src/a.rs:L2") && !main.contains("src/a.rs#L2"), "{main}");
    assert!(main.contains("../../../src/b.rs#L2"), "{main}");
    assert!(main.contains("[b](./b.md)"));
    assert!(main.contains("password=example_text"));
    for forbidden in [".env", "outside.txt", "klado-src:"] {
        assert!(!main.contains(forbidden), "{main}");
    }
    let extra = fs::read_to_string(site.join("pages/b.md")).unwrap();
    assert!(!extra.contains("c.md") && !extra.contains("klado-wiki:"));
}

#[test]
fn restricted_replan_never_exports_old_body_via_links() {
    let (root, repo, _) = init_repo();
    let data = tempfile::tempdir().unwrap();
    write_file(root.path(), "ui/a.js", "app();\n");
    let base = commit_all(&repo, "base");
    let st = state(root.path(), &base);
    let mut store = WikiStore::open(data.path(), root.path()).unwrap();
    let mut old = sample_page("old", WikiPageKind::Module, &base, &[]);
    old.markdown = "OUTSIDE_BACKEND".into();
    store.replace_outline_pages(&st, &[old], &[]).unwrap();
    let mut draft = store.load_catalog().unwrap();
    draft.config_json = r#"{"restrict":true,"roots":["ui"]}"#.into();
    draft.nodes = vec![node("UI", None, Some("ui"))];
    store.apply_catalog(&st, &draft, &[pending("ui")], &[]).unwrap();
    let mut page = sample_page("ui", WikiPageKind::Module, &base, &[]);
    page.markdown = "[prior](klado-wiki://old)".into();
    store.save_page_with_evidence(&page, &[], &[("ui/a.js".into(), 1, 1)], &base, root.path()).unwrap();
    let summary = export_wiki_markdown_site(root.path(), data.path(), data.path()).unwrap();
    assert_eq!(summary.page_count, 1);
    assert!(!summary.output_dir.join("pages/old.md").exists());
    assert!(store.load_catalog().unwrap().review_required.contains("old"));
    let body = fs::read_to_string(summary.output_dir.join("pages/ui.md")).unwrap();
    assert!(!body.contains("old.md") && !body.contains("OUTSIDE_BACKEND"));
}

#[test]
fn symbol_only_export_and_ambiguous_note_lookup_keep_definition_identity() {
    let (root, repo, _) = init_repo();
    let data = tempfile::tempdir().unwrap();
    write_file(root.path(), "a.rs", "fn run() {}\n");
    write_file(root.path(), "b.rs", "fn run() { todo!() }\n");
    let commit = commit_all(&repo, "two definitions");
    let tree = repo.head().unwrap().peel_to_tree().unwrap();
    let store = WikiStore::open(data.path(), root.path()).unwrap();
    let note = |file: &str| WikiSymbolNoteRecord {
        qualified_name: "run".into(), symbol_name: "run".into(), symbol_kind: "Function".into(),
        file_path: file.into(), start_line: 1, end_line: 1,
        blob_oid: tree.get_path(Path::new(file)).unwrap().id().to_string(),
        module_slug: String::new(), base_commit_oid: commit.clone(), language: "en".into(),
        model: String::new(), prompt_version: 1, status: WikiPageStatus::Ready,
        markdown: format!("notes for {file}"), verified_citations: vec![], invalid_citations: vec![],
        error_message: String::new(), generated_at_millis: 1, updated_at_millis: 1,
    };
    store.save_symbol_note(&note("a.rs")).unwrap();
    let summary = export_wiki_markdown_site(root.path(), data.path(), data.path()).unwrap();
    assert_eq!((summary.page_count, summary.symbol_note_count), (0, 1));
    assert!(fs::read_to_string(summary.output_dir.join("symbols/run.md")).unwrap().contains(&commit));
    store.save_symbol_note(&note("b.rs")).unwrap();
    assert!(store.load_catalog().unwrap().nodes.is_empty());
    assert!(store.load_symbol_note("run").unwrap().is_none());
    assert_eq!(store.load_ready_symbol_notes().unwrap().len(), 2);
    for path in ["a.rs", "b.rs"] {
        let hit = store.load_symbol_note_for_definition("run", path, "Function", 1, 1, &commit).unwrap();
        assert_eq!(hit, Some(note(path)));
    }
}

#[test]
fn mixed_encoding_and_large_dictionary_evidence_preserve_original_lines() {
    let (root, repo, _) = init_repo();
    let data = tempfile::tempdir().unwrap();
    for (name, encoding, text) in [
        ("a.txt", encoding_rs::GBK, "简体中文订单查询交易编号页面菜单"),
        ("b.txt", encoding_rs::BIG5, "繁體中文訂單查詢交易編號頁面選單"),
        ("c.txt", encoding_rs::UTF_8, "中文订单"),
    ] {
        let content = format!("first\r\n{text}\r\nlast\r\n");
        let (bytes, _, lossy) = encoding.encode(&content);
        assert!(!lossy);
        fs::write(root.path().join(name), bytes).unwrap();
    }
    write_file(root.path(), "dict.md", &format!("header\n订单\n{}", "x".repeat(3 * 1024 * 1024)));
    let commit = commit_all(&repo, "mixed encodings");
    let st = state(root.path(), &commit);
    let mut store = WikiStore::open(data.path(), root.path()).unwrap();
    store.replace_outline_pages(&st, &[pending("a")], &[]).unwrap();
    let mut page = sample_page("a", WikiPageKind::Module, &commit, &[]);
    page.markdown = "[dict](klado-src://dict.md#L2)".into();
    let evidence = ["a.txt", "b.txt", "c.txt", "dict.md"].map(|path| (path.into(), 2, 2));
    store.save_page_with_evidence(&page, &[], &evidence, &commit, root.path()).unwrap();
    let deps = store.load_all_deps().unwrap();
    assert_eq!(deps["a"].len(), 4);
    assert!(deps["a"].iter().all(|d| d.start_line == 2 && d.end_line == 2));
    let summary = export_wiki_markdown_site(root.path(), data.path(), root.path()).unwrap();
    let doc = fs::read_to_string(summary.output_dir.join("pages/a.md")).unwrap();
    assert!(doc.contains("dict.md:L2") && !doc.contains("dict.md#L2"));
}

fn state(repo: &Path, commit: &str) -> WikiStateRecord {
    WikiStateRecord {
        repo_path: repo.to_string_lossy().into_owned(), outline_commit_oid: commit.into(),
        language: "zh-CN".into(), ..Default::default()
    }
}

fn node(id: &str, parent: Option<&str>, slug: Option<&str>) -> CatalogNode {
    CatalogNode { id: id.into(), parent: parent.map(String::from), title: id.into(), slug: slug.map(String::from) }
}

fn pending(slug: &str) -> WikiPageRecord {
    let mut page = sample_page(slug, WikiPageKind::Module, "", &[]);
    page.status = WikiPageStatus::Pending;
    page.markdown.clear();
    page
}

fn v2(db: &Path, repo: &Path) -> Connection {
    let conn = Connection::open(db).unwrap();
    conn.execute_batch(include_str!("../../wiki/store/legacy.sql")).unwrap();
    conn.execute_batch(
        "CREATE TABLE wiki_meta(id INTEGER PRIMARY KEY, repo_path TEXT NOT NULL, data_version INTEGER NOT NULL);
         INSERT INTO wiki_pages(slug,parent_slug,order_index,title,kind,status,language,base_commit_oid,markdown,updated_at_millis)
         VALUES ('overview',NULL,0,'Overview','overview','ready','zh-CN','abc','old needle',1),
                ('a','b',1,'A','module','ready','zh-CN','abc','body A',1),
                ('b','a',2,'B','module','pending','zh-CN','','',1),
                ('c','missing',3,'C','module','pending','zh-CN','','',1);
         INSERT INTO wiki_pages_fts SELECT slug,title,summary,markdown FROM wiki_pages;
         INSERT INTO wiki_page_deps(page_slug,dep_kind,dep_key,file_path,start_line,end_line,blob_oid)
         VALUES ('a','cited_file','config.xml','config.xml',2,2,'blob');
         INSERT INTO wiki_symbol_notes(qualified_name,symbol_name,symbol_kind,file_path,status,markdown,updated_at_millis)
         VALUES ('A::run','run','method','a.rs','ready','original note',1);
         CREATE TRIGGER wiki_state_version_UPDATE AFTER UPDATE ON wiki_state BEGIN
            UPDATE wiki_meta SET data_version = data_version + 1; END;
         PRAGMA user_version = 2;",
    ).unwrap();
    conn.execute("INSERT INTO wiki_meta VALUES(1,?1,17)", [crate::wiki::normalize_repo_path_key(repo)]).unwrap();
    conn.execute(
        "INSERT INTO wiki_state(id,repo_path,branch_name,outline_commit_oid,language,ai_authorized,updated_at_millis)
         VALUES(1,?1,'main','abc','zh-CN',1,0)", [repo.to_string_lossy().as_ref()],
    ).unwrap();
    conn
}

#[test]
fn migration_is_atomic_repairs_cycles_and_blocks_v2_writers() {
    let data = tempfile::tempdir().unwrap();
    let repo = data.path().join("repo");
    let db = data.path().join("wiki.db");
    let old = v2(&db, &repo);
    // 在已有表改名后制造 DDL 冲突，迁移失败不得留下半套新表或修改授权。
    old.execute_batch("CREATE TABLE wiki_nodes(id);").unwrap();
    assert!(WikiStore::open_at_path(&db, &repo).is_err());
    assert_eq!(old.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
    assert_eq!(old.query_row("SELECT ai_authorized FROM wiki_state", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    old.execute_batch("DROP TABLE wiki_nodes").unwrap();
    let mut store = WikiStore::open_at_path(&db, &repo).unwrap();
    let mut catalog = store.load_catalog().unwrap();
    assert_eq!(catalog.repaired_nodes.len(), 3);
    assert!(catalog.nodes.iter().all(|n| n.parent.is_none()));
    assert_eq!(catalog.page_ids.len(), 4);
    assert_eq!(catalog.page_ids.values().collect::<HashSet<_>>().len(), 4);
    let st = store.load_state().unwrap().unwrap();
    assert!(!st.ai_authorized);
    assert_eq!(st.language, "zh-CN");
    catalog.nodes.retain(|n| n.slug.as_deref() != Some("a"));
    store.apply_catalog(&st, &catalog, &[], &[]).unwrap();
    let saved = store.load_catalog().unwrap();
    assert!(saved.unlisted_slugs().contains("a"));
    for sql in [
        "DELETE FROM wiki_pages", "DELETE FROM wiki_pages_fts", "DELETE FROM wiki_page_deps",
        "UPDATE wiki_pages SET markdown='bad' WHERE slug='a'",
        "INSERT OR REPLACE INTO wiki_pages(slug,title) VALUES('a','bad')",
        "UPDATE wiki_symbol_notes SET markdown='bad'", "DELETE FROM wiki_symbol_notes",
        "UPDATE wiki_state SET ai_authorized=1", "DELETE FROM wiki_state",
        "UPDATE wiki_documents SET slug='replacement' WHERE slug='a'",
        "DELETE FROM wiki_aliases WHERE slug='a'",
    ] {
        assert!(old.execute_batch(sql).is_err(), "{sql}");
    }
    // 旧版计划任务先 UPSERT 仓库状态再删除整表，写保护需回滚整个事务。
    assert!(old.execute_batch(
        "BEGIN IMMEDIATE;
         UPDATE wiki_state SET branch_name = 'stale';
         INSERT INTO wiki_state(id,repo_path,branch_name,outline_commit_oid,language,updated_at_millis)
         VALUES(1,'other','bad','bad','en',2) ON CONFLICT(id) DO UPDATE SET branch_name=excluded.branch_name;
         DELETE FROM wiki_pages; COMMIT;",
    ).is_err());
    assert!(old.is_autocommit());
    assert_eq!(store.load_state().unwrap().unwrap().branch_name, "main");
    assert_eq!(old.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0)).unwrap(), WIKI_SCHEMA_VERSION);
    drop(store);
    let reopened = WikiStore::open_at_path(&db, &repo).unwrap();
    assert_eq!(reopened.load_catalog().unwrap(), saved);
    assert_eq!(reopened.load_all_deps().unwrap()["a"][0].blob_oid, "blob");
    assert_eq!(reopened.load_symbol_note("A::run").unwrap().unwrap().markdown, "original note");
    assert_eq!(reopened.search_pages("needle", 5).unwrap()[0].slug, "overview");
    assert_eq!(reopened.search_pages("body A", 5).unwrap()[0].slug, "a");
}

#[test]
fn future_schema_refuses_writes_reopen_and_clear() {
    let data = tempfile::tempdir().unwrap();
    let repo = data.path().join("repo");
    let st = state(&repo, "");
    let store = WikiStore::open(data.path(), &repo).unwrap();
    store.save_state(&st).unwrap();
    let db = store.db_path().to_owned();
    Connection::open(&db).unwrap().pragma_update(None, "user_version", 99).unwrap();
    assert!(store.save_state(&st).is_err());
    drop(store);
    assert!(WikiStore::open(data.path(), &repo).is_err());
    assert!(clear_repo_wiki_data(data.path(), &repo, None).is_err());
    assert!(db.exists());
}

#[test]
fn catalog_is_optimistic_and_never_reuses_an_unmounted_slug() {
    let data = tempfile::tempdir().unwrap();
    let repo = data.path().join("repo");
    let st = state(&repo, "abc");
    let mut store = WikiStore::open(data.path(), &repo).unwrap();
    let mut draft = WikiCatalog {
        nodes: vec![node("one", None, Some("a"))], ..Default::default()
    };
    store.apply_catalog(&st, &draft, &[pending("a")], &[]).unwrap();
    assert!(store.apply_catalog(&st, &draft, &[], &[]).is_err());
    draft = store.load_catalog().unwrap();
    let id = draft.page_ids["a"].clone();
    draft.nodes.push(node("double", None, Some("a")));
    assert!(store.apply_catalog(&st, &draft, &[], &[]).is_err());
    draft.nodes.clear();
    store.apply_catalog(&st, &draft, &[], &[]).unwrap();
    draft = store.load_catalog().unwrap();
    assert!(draft.unlisted_slugs().contains("a"));
    draft.nodes.push(node("again", None, Some("a")));
    assert!(store.apply_catalog(&st, &draft, &[pending("a")], &[]).is_err());
    store.apply_catalog(&st, &draft, &[], &[]).unwrap();
    draft = store.load_catalog().unwrap();
    assert_eq!(draft.page_ids["a"], id);
    let mut other = WikiStore::open(data.path(), &repo).unwrap();
    other.save_plan_config(r#"{"strategy":"menu"}"#).unwrap();
    assert_eq!(store.load_plan_config().unwrap().as_deref(), Some(r#"{"strategy":"menu"}"#));
    assert_eq!(store.load_catalog().unwrap().revision, draft.revision);
    assert!(store.apply_catalog(&st, &draft, &[], &[]).is_err());
    assert!(other.save_plan_config(r#"{"restrict":true,"roots":[]}"#).is_err());
}

fn split_fixture(root: &Path, repo: &git2::Repository, data: &Path) -> (WikiStore, WikiHead, PlanConfig) {
    write_file(root, "src/lib.rs", "pub mod api;\n");
    let base = commit_all(repo, "base");
    let mut store = WikiStore::open(data, root).unwrap();
    let mut st = state(root, &base);
    st.language = "en".into();
    st.glossary_summary = "shared terms".into();
    let catalog = WikiCatalog {
        nodes: vec![node("Alpha", None, Some("a")), node("Beta", None, Some("b"))],
        strategy: "domain".into(), config_json: r#"{"depth":1,"restrict":true,"roots":["src"]}"#.into(),
        ..Default::default()
    };
    store.apply_catalog(&st, &catalog, &[pending("a"), pending("b")], &[]).unwrap();
    let page = sample_page("a", WikiPageKind::Module, &base, &[]);
    store.save_page_with_evidence(&page, &[], &[("src/lib.rs".into(), 1, 1)], &base, root).unwrap();
    let config = PlanConfig { strategy: "menu".into(), depth: 3, restrict: true, roots: vec!["src".into()], ..Default::default() };
    store.save_plan_config(&serde_json::to_string(&config).unwrap()).unwrap();
    write_file(root, "src/lib.rs", "pub mod api;\npub mod db;\n");
    commit_all(repo, "new sources");
    (store, WikiHead::read(root).unwrap(), config)
}

fn suggestion(repo: &git2::Repository, catalog: &WikiCatalog, config: &PlanConfig, slug: &str, count: usize) -> SplitProposal {
    let tree = repo.head().unwrap().peel_to_tree().unwrap();
    let policy = crate::wiki::access::WikiAccessPolicy::default();
    let mut evidence = SplitEvidence::default();
    evidence.observe(&tree, &policy, "read_lines", r#"{"results":[{"path":"src/lib.rs"}]}"#);
    let items: Vec<_> = (0..count).map(|i| serde_json::json!({
        "title":format!("{slug}-{i}"), "summary":"Entry", "files":["src/lib.rs"]
    })).collect();
    let raw = serde_json::json!({"reason":"Parent covers shared steps", "items":items});
    evidence.proposal(&raw.to_string(), slug, catalog, config, &policy).unwrap().unwrap()
}

#[test]
fn selected_splits_share_one_transaction_and_preserve_documents_preferences_and_baseline() {
    let (root, repo, _) = init_repo();
    let data = tempfile::tempdir().unwrap();
    let (mut store, head, config) = split_fixture(root.path(), &repo, data.path());
    let old = store.load_catalog().unwrap();
    let state = store.load_state().unwrap().unwrap();
    let pages = store.load_pages().unwrap();
    let deps = store.load_all_deps().unwrap();
    let saved = store.load_plan_config().unwrap();
    let selected = [suggestion(&repo, &old, &config, "b", 2), suggestion(&repo, &old, &config, "a", 2)];
    assert!(store.apply_split_proposals(root.path(), &head, &config, &[]).unwrap().is_empty());
    assert!(store.apply_split_proposals(root.path(), &head, &config, &[selected[0].clone(), selected[0].clone()]).is_err());
    // 第一组已写入后才让第二组失败，所有文档、目录、状态和版本都应回滚。
    let raw = Connection::open(store.db_path()).unwrap();
    raw.execute_batch("CREATE TRIGGER fail_second_split BEFORE INSERT ON wiki_documents
        WHEN NEW.title = 'a-0' BEGIN SELECT RAISE(ABORT, 'test'); END;").unwrap();
    assert!(store.apply_split_proposals(root.path(), &head, &config, &selected).is_err());
    assert_eq!(store.load_catalog().unwrap(), old);
    assert_eq!(store.load_pages().unwrap(), pages);
    assert_eq!(store.load_state().unwrap().unwrap(), state);
    raw.execute_batch("DROP TRIGGER fail_second_split;").unwrap();
    let added = store.apply_split_proposals(root.path(), &head, &config, &selected).unwrap();
    let current = store.load_catalog().unwrap();
    assert_eq!(added.len(), 4);
    assert_eq!(current.revision, old.revision + 1);
    assert!(current.nodes.starts_with(&old.nodes));
    assert_eq!(current.nodes.len(), old.nodes.len() + added.len());
    assert_eq!(current.strategy, old.strategy);
    assert_eq!(current.planned_commit_oid, old.planned_commit_oid);
    assert_ne!(current.planned_commit_oid, head.oid);
    assert_eq!(serde_json::from_str::<PlanConfig>(&current.config_json).unwrap().depth, 2);
    assert_eq!(store.load_plan_config().unwrap(), saved);
    assert_eq!(store.load_all_deps().unwrap(), deps);
    let after = store.load_state().unwrap().unwrap();
    assert_eq!(after.outline_commit_oid, state.outline_commit_oid);
    assert_eq!(after.glossary_summary, state.glossary_summary);
    assert_eq!(serde_json::from_str::<Vec<CatalogNode>>(&after.outline_json).unwrap(), current.nodes);
    let all = store.load_pages().unwrap();
    for page in &pages {
        assert!(all.contains(page));
        let slug = &page.slug;
        assert_eq!(current.page_ids[slug], old.page_ids[slug]);
        assert_eq!(current.specs[slug], old.specs[slug]);
        assert_eq!(current.spec_revisions[slug], old.spec_revisions[slug]);
        assert_eq!(current.content_versions[slug], old.content_versions[slug]);
    }
    for (i, slug) in added.iter().enumerate() {
        let child = &current.nodes[old.nodes.len() + i];
        assert_eq!(child.slug.as_ref(), Some(slug));
        assert_eq!(child.parent.as_deref(), Some(if i < 2 { "Beta" } else { "Alpha" }));
        assert_eq!(current.specs[slug], selected[i / 2].children()[i % 2]);
        let page = all.iter().find(|p| &p.slug == slug).unwrap();
        assert_eq!(page.status, WikiPageStatus::Pending);
        assert_eq!(page.language, state.language);
        assert!(page.markdown.is_empty() && page.base_commit_oid.is_empty() && page.owned_files.is_empty());
    }
    assert!(store.apply_split_proposals(root.path(), &head, &config, &selected).is_err());
    assert_eq!(store.load_catalog().unwrap(), current);
}

#[test]
fn split_batch_rejects_combined_overflow_changed_specs_config_data_and_head() {
    let (root, repo, _) = init_repo();
    let data = tempfile::tempdir().unwrap();
    let (mut store, head, config) = split_fixture(root.path(), &repo, data.path());
    let old = store.load_catalog().unwrap();
    let first = suggestion(&repo, &old, &config, "a", 2);
    let overflow = suggestion(&repo, &old, &config, "b", 509);
    assert!(store.apply_split_proposals(root.path(), &head, &config, &[first.clone(), overflow]).is_err());
    let mut fake = old.clone();
    fake.specs.get_mut("b").unwrap().summary = "different".into();
    let stale = suggestion(&repo, &fake, &config, "b", 2);
    assert!(store.apply_split_proposals(root.path(), &head, &config, &[first.clone(), stale]).is_err());
    let changed = PlanConfig { depth: 2, ..config.clone() };
    assert!(store.apply_split_proposals(root.path(), &head, &changed, std::slice::from_ref(&first)).is_err());
    assert_eq!(store.load_catalog().unwrap(), old);
    store.save_plan_config(&serde_json::to_string(&changed).unwrap()).unwrap();
    let newer = store.load_catalog().unwrap();
    assert_eq!(newer.revision, old.revision);
    assert!(newer.data_version > old.data_version);
    assert!(store.apply_split_proposals(root.path(), &head, &config, &[first]).is_err());
    let proposal = suggestion(&repo, &newer, &changed, "b", 2);
    write_file(root.path(), "src/lib.rs", "fn changed() {}\n");
    commit_all(&repo, "different blob");
    assert!(store.apply_split_proposals(root.path(), &head, &changed, std::slice::from_ref(&proposal)).is_err());
    let latest = WikiHead::read(root.path()).unwrap();
    assert!(store.apply_split_proposals(root.path(), &latest, &changed, &[proposal]).is_err());
    assert_eq!(store.load_catalog().unwrap(), newer);
}

#[test]
fn first_plan_config_reloads_without_authorization_or_publishing_a_catalog() {
    let (root, repo, _) = init_repo();
    let data = tempfile::tempdir().unwrap();
    write_file(root.path(), "src/lib.rs", "pub fn entry() {}\n");
    commit_all(&repo, "base");
    let config = PlanConfig {
        strategy: "custom".into(), instructions: "按入口组织".into(),
        roots: vec!["src".into()], restrict: true, depth: 2, show_overview: false,
        include_common: false, include_tests: true, include_ops: true,
    };
    let raw = serde_json::to_string(&config).unwrap();
    let mut store = WikiStore::open(data.path(), root.path()).unwrap();
    let mut catalog = store.load_catalog().unwrap();
    store.save_plan_config(&raw).unwrap();
    let version = store.data_version().unwrap();
    assert!(version > catalog.data_version);
    store.save_plan_config(&raw).unwrap();
    assert_eq!(store.data_version().unwrap(), version);
    drop(store);

    let loaded = crate::wiki::workspace::load_wiki_workspace_data(root.path(), Some(data.path()), false, |_| {}).unwrap();
    assert_eq!(loaded.plan_config, config);
    assert_eq!(loaded.revision.data_version, Some(version));
    assert!(loaded.state.is_none() && loaded.pages.is_empty());
    catalog.data_version = version;
    assert_eq!(loaded.catalog, catalog);
}

#[test]
fn stale_connection_cannot_overwrite_a_newer_plan_config() {
    let data = tempfile::tempdir().unwrap();
    let repo = data.path().join("repo");
    let mut stale = WikiStore::open(data.path(), &repo).unwrap();
    let mut writer = WikiStore::open(data.path(), &repo).unwrap();
    let saved = r#"{"strategy":"menu"}"#;
    writer.save_plan_config(saved).unwrap();
    let version = writer.data_version().unwrap();
    let err = stale.save_plan_config(r#"{"strategy":"domain"}"#).unwrap_err();
    assert!(err.is_message(domain_ui_resources::WIKI_WORKSPACE_CHANGED.key));
    assert_eq!(writer.load_plan_config().unwrap().as_deref(), Some(saved));
    assert_eq!(writer.data_version().unwrap(), version);
}

#[test]
fn invalid_plan_config_preserves_previous_preferences_and_version() {
    let data = tempfile::tempdir().unwrap();
    let repo = data.path().join("repo");
    let mut store = WikiStore::open(data.path(), &repo).unwrap();
    let saved = r#"{"strategy":"menu"}"#;
    store.save_plan_config(saved).unwrap();
    let version = store.data_version().unwrap();
    for invalid in [
        r#"{"depth":"4"}"#, r#"{"include_tests":1}"#, r#"{"unexpected":true}"#,
        r#"{"strategy":"unknown"}"#, r#"{"strategy":"custom","instructions":"  "}"#,
        r#"{"depth":0}"#, r#"{"depth":9}"#, r#"{"restrict":true,"roots":["../src"]}"#,
    ] {
        assert!(store.save_plan_config(invalid).is_err(), "{invalid}");
        assert_eq!(store.load_plan_config().unwrap().as_deref(), Some(saved));
        assert_eq!(store.data_version().unwrap(), version);
    }
}

#[test]
fn saving_preferences_leaves_applied_catalog_intact_until_next_confirmation() {
    let data = tempfile::tempdir().unwrap();
    let repo = data.path().join("repo");
    let mut store = WikiStore::open(data.path(), &repo).unwrap();
    let st = state(&repo, "abc");
    let draft = WikiCatalog {
        strategy: "architecture".into(), config_json: r#"{"strategy":"architecture"}"#.into(),
        nodes: vec![node("one", None, Some("a"))], ..Default::default()
    };
    store.apply_catalog(&st, &draft, &[pending("a")], &[]).unwrap();
    let applied = store.load_catalog().unwrap();
    let pages = store.load_pages().unwrap();
    let saved = r#"{"strategy":"menu","restrict":true,"roots":["src"]}"#;
    store.save_plan_config(saved).unwrap();
    assert_eq!(store.load_plan_config().unwrap().as_deref(), Some(saved));
    assert_eq!(store.load_state().unwrap().as_ref(), Some(&st));
    assert_eq!(store.load_pages().unwrap(), pages);
    let mut next = store.load_catalog().unwrap();
    assert!(next.data_version > applied.data_version);
    assert_eq!(next, WikiCatalog { data_version: next.data_version, ..applied });

    next.strategy = "workflow".into();
    next.config_json = r#"{"strategy":"workflow"}"#.into();
    store.apply_catalog(&st, &next, &[], &[]).unwrap();
    assert_eq!(store.load_plan_config().unwrap().as_deref(), Some(next.config_json.as_str()));
    assert_eq!(store.load_catalog().unwrap().config_json, next.config_json);
}

#[test]
fn rebuilt_snapshot_hides_old_relationship_and_rejects_late_publication() {
    let (root, repo, _) = init_repo();
    let data = tempfile::tempdir().unwrap();
    write_file(root.path(), "lib.rs", "pub fn entry() {}\n");
    let commit = commit_all(&repo, "baseline");
    let db = commit_index_path(data.path(), root.path(), &commit).unwrap();
    assert!(ensure_commit_index(root.path(), &commit, &db, &AtomicBool::new(false)).unwrap());
    let generation = crate::code_index::index_generation(&db).unwrap().unwrap();
    let mut store = WikiStore::open(data.path(), root.path()).unwrap();
    store.replace_outline_pages(&state(root.path(), &commit), &[pending("a")], &[]).unwrap();
    store.expect_index_generation(&db, &generation).unwrap();
    let mut page = sample_page("a", WikiPageKind::Module, &commit, &[]);
    let evidence = [("lib.rs".into(), 1, 1)];
    store.save_page_with_evidence(&page, &[], &evidence, &commit, root.path()).unwrap();
    assert_eq!(store.find_page_slugs_for_symbol_or_file("", "lib.rs").unwrap(), ["a"]);
    let version = store.data_version().unwrap();
    Connection::open(&db).unwrap().execute("UPDATE meta SET value = 'next' WHERE key = 'generation'", []).unwrap();
    page.markdown = "late result".into();
    assert!(store.save_page_with_evidence(&page, &[], &evidence, &commit, root.path()).is_err());
    assert_eq!(store.data_version().unwrap(), version);
    assert!(store.load_catalog().unwrap().review_required.contains("a"));
    assert!(store.find_page_slugs_for_symbol_or_file("", "lib.rs").unwrap().is_empty());
    assert!(!store.load_pages().unwrap()[0].markdown.contains("late result"));
    assert_eq!(store.load_all_deps().unwrap()["a"].len(), 1);
}

#[test]
fn loop_notice_cannot_replace_good_content_and_legacy_notice_is_quarantined_on_read() {
    let (root, repo, _) = init_repo();
    let data = tempfile::tempdir().unwrap();
    write_file(root.path(), "main.rs", "fn main() {}\n");
    let base = commit_all(&repo, "base");
    let mut store = WikiStore::open(data.path(), root.path()).unwrap();
    let mut page = sample_page("overview", WikiPageKind::Overview, &base, &[]);
    page.markdown = "# 客户端\n\nToken 服务和客户资料表。".into();
    store.replace_outline_pages(&state(root.path(), &base), &[page.clone()], &[]).unwrap();
    let before = store.load_catalog().unwrap().content_versions;
    let mut stopped = page.clone();
    stopped.markdown = "这一轮在发给模型之前已被停止：Agent 连续 9 次调用了同一个工具。模型陷入了重复。".into();
    assert!(store.save_page_result(&stopped, &[]).unwrap_err().is_message("ai.wiki.provider_loop"));
    assert_eq!(store.load_pages().unwrap()[0].markdown, page.markdown);
    assert_eq!(store.load_catalog().unwrap().content_versions, before);
    let raw = Connection::open(store.db_path()).unwrap();
    raw.execute("UPDATE wiki_documents SET markdown=?1 WHERE slug='overview'", [&stopped.markdown]).unwrap();
    let loaded = store.load_pages().unwrap().remove(0);
    assert_eq!(loaded.status, WikiPageStatus::Failed);
    assert!(loaded.markdown.is_empty());
    assert_eq!(crate::ui_i18n::message_key(&loaded.error_message).as_deref(), Some("ai.wiki.provider_loop"));
    assert_eq!(raw.query_row("SELECT markdown FROM wiki_documents WHERE slug='overview'", [], |row| row.get::<_,String>(0)).unwrap(), stopped.markdown);
}

#[test]
fn observed_mapping_and_spec_revisions_survive_failed_rewrites() {
    let (root, repo, _) = init_repo();
    let data = tempfile::tempdir().unwrap();
    write_file(root.path(), "route.xml", "<xml>\n<route id='a'/>\n</xml>\n");
    write_file(root.path(), "App.java", "class App {}\n");
    let base = commit_all(&repo, "base");
    let st = state(root.path(), &base);
    let mut store = WikiStore::open(data.path(), root.path()).unwrap();
    let mut draft = store.load_catalog().unwrap();
    draft.nodes.push(node("entry", None, Some("a")));
    draft.specs.insert("a".into(), PageSpec { template: "feature".into(), title: "Orders".into(),
        evidence: vec!["App.java".into()], ..Default::default() });
    store.apply_catalog(&st, &draft, &[pending("a")], &[]).unwrap();
    assert!(store.load_all_deps().unwrap().is_empty());
    let mut page = store.load_pages().unwrap().remove(0);
    page.status = WikiPageStatus::Ready;
    page.base_commit_oid = base.clone();
    page.markdown = "[App](klado-src://App.java#L1)".into();
    let dep = WikiPageDep { page_slug: "a".into(), dep_kind: WikiDepKind::CitedFile,
        dep_key: "App.java".into(), file_path: "App.java".into(), start_line: 1, end_line: 1, blob_oid: String::new() };
    let evidence = [("route.xml".into(), 2, 2), ("route.xml".into(), 2, 2)];
    store.save_page_with_evidence(&page, &[dep], &evidence, &base, root.path()).unwrap();
    let deps = store.load_all_deps().unwrap();
    assert_eq!(deps["a"].len(), 2);
    assert!(deps["a"].iter().all(|d| !d.blob_oid.is_empty()));
    draft = store.load_catalog().unwrap();
    draft.nodes[0].title = "alias".into();
    store.apply_catalog(&st, &draft, &[], &[]).unwrap();
    draft = store.load_catalog().unwrap();
    assert!(draft.changed_specs.is_empty());
    assert_eq!(store.search_pages("alias", 1).unwrap()[0].slug, "a");
    draft.specs.get_mut("a").unwrap().template = "screen".into();
    store.apply_catalog(&st, &draft, &[], &[]).unwrap();
    draft = store.load_catalog().unwrap();
    assert!(draft.changed_specs.contains("a"));
    assert_eq!(draft.content_versions["a"], 1);
    draft.specs.get_mut("a").unwrap().roots = vec!["App.java".into()];
    assert!(store.apply_catalog(&st, &draft, &[], &[]).is_err());
    write_file(root.path(), "route.xml", "<xml>\n<route id='b'/>\n</xml>\n");
    let head = commit_all(&repo, "change one mapping");
    page.base_commit_oid = head.clone();
    page.markdown = "replacement".into();
    assert!(store.save_page_with_evidence(&page, &[], &[("route.xml".into(), 99, 99)], &head, root.path()).is_err());
    let raw = Connection::open(store.db_path()).unwrap();
    raw.execute_batch("CREATE TRIGGER fail_publish BEFORE INSERT ON wiki_dependencies BEGIN SELECT RAISE(ABORT,'test'); END;").unwrap();
    assert!(store.save_page_with_evidence(&page, &[], &evidence, &head, root.path()).is_err());
    raw.execute_batch("DROP TRIGGER fail_publish;").unwrap();
    store.update_page_status("a", WikiPageStatus::Failed, "offline").unwrap();
    let pages = store.load_pages().unwrap();
    assert_eq!(pages[0].base_commit_oid, base);
    assert!(pages[0].markdown.contains("App.java"));
    assert_eq!(store.load_all_deps().unwrap(), deps);
    assert!(store.search_pages("replacement", 1).unwrap().is_empty());
    let report = compute_repo_staleness(root.path(), data.path(), &st, &pages, &deps).unwrap();
    assert!(matches!(report.pages["a"], PageStaleness::Direct { .. }));
    store.save_page_with_evidence(&page, &[], &evidence, &head, root.path()).unwrap();
    let current = store.load_catalog().unwrap();
    assert_eq!(current.content_versions["a"], 2);
    assert!(!current.changed_specs.contains("a"));
    assert_eq!(store.load_pages().unwrap()[0].base_commit_oid, head);
    assert_eq!(raw.query_row("SELECT count(*) FROM wiki_dependencies WHERE content_version = ?1 AND observed = 1",
        params![2], |r| r.get::<_, i64>(0)).unwrap(), 1);
}
