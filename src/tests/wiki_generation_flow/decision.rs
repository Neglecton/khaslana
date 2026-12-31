use super::*;

#[test]
fn only_the_reviewed_page_and_its_actual_source_versions_suppress_suggestions() {
    let dir = tempfile::tempdir().unwrap();
    let repo = git2::Repository::init(dir.path()).unwrap();
    let storage = khaslana::AppStorage::open_in_memory().unwrap();
    let make_tree = |helper: &[u8], other: &[u8]| {
        let mut tree = repo.treebuilder(None).unwrap();
        for (name, text) in [("main.rs", b"entry".as_slice()), ("helper.rs", helper), ("other.rs", other)] {
            tree.insert(name, repo.blob(text).unwrap(), 0o100644).unwrap();
        }
        repo.find_tree(tree.write().unwrap()).unwrap()
    };
    let before = make_tree(b"helper", b"other");
    let unrelated = make_tree(b"helper", b"changed");
    let changed = make_tree(b"helper v2", b"changed");
    let mut catalog = WikiCatalog::default();
    catalog.page_ids.insert("page".into(), "id".into());
    let mut spec = PageSpec { title: "Original".into(), summary: "Read and write".into(),
        evidence: vec!["main.rs".into()], template: "feature".into(), ..Default::default() };
    let files = BTreeSet::from(["main.rs".into(), "helper.rs".into()]);
    let record = Decision { fingerprint: fingerprint(&spec, &files, &before).unwrap(), files };
    storage.set_meta_value(&key("repo", &catalog, "page").unwrap(), &serde_json::to_string(&record).unwrap()).unwrap();
    let check = |repo: &str, catalog: &WikiCatalog, spec: &PageSpec, tree: &git2::Tree<'_>| lookup(&storage, repo, catalog, "page", spec,
        &WikiAccessPolicy::default(), tree).unwrap();
    spec.title = "Renamed".into();
    catalog.revision += 1;
    assert_eq!(check("repo", &catalog, &spec, &unrelated), Some(true));
    assert_eq!(check("repo", &catalog, &spec, &changed), Some(false));
    assert_eq!(check("another", &catalog, &spec, &before), None);
    spec.summary = "New responsibilities".into();
    assert_eq!(check("repo", &catalog, &spec, &before), Some(false));
    catalog.page_ids.insert("page".into(), "new identity".into());
    assert_eq!(check("repo", &catalog, &spec, &before), None);
}
