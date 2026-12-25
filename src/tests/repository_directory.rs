use super::*;

#[test]
fn repeated_directories_are_queued_once_and_results_cannot_cross_requests() {
    let a = PathBuf::from(r"D:\A");
    let b = PathBuf::from(r"D:\B");
    let mut requests = DirectoryRequests::default();
    requests.enqueue(vec![a.clone(), b.clone(), a.clone()]);
    let (first, path) = requests.begin().unwrap();
    assert!(requests.matches(first, &a));
    assert!(!requests.matches(first, &b));
    assert_eq!(path, a);
    assert!(requests.begin().is_none());
    requests.next();
    assert_eq!(requests.pending_paths(), [b.clone()]);
    let (second, _) = requests.begin().unwrap();
    assert!(!requests.matches(first, &b));
    assert!(requests.matches(second, &b));
    requests.next();
    assert!(!requests.has_pending());
}

#[test]
fn sha256_init_selection_is_bound_to_the_pending_directory() {
    use git2::ObjectFormat::{Sha1, Sha256};
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let mut requests = DirectoryRequests::default();
    requests.enqueue(vec![a.path().into(), b.path().into()]);
    let (id, path) = requests.begin().unwrap();
    requests.ready = Some(Arc::new(GitService::inspect_directory(&path).unwrap()));
    requests.checking = false;
    assert_eq!(requests.init_format(), Sha1);
    requests.select_init_format(id, Sha256);
    assert_eq!(requests.init_format(), Sha256);
    requests.next();
    let (second, path) = requests.begin().unwrap();
    requests.ready = Some(Arc::new(GitService::inspect_directory(&path).unwrap()));
    requests.checking = false;
    requests.select_init_format(id, Sha256);
    assert_eq!(requests.init_format(), Sha1);
    requests.select_init_format(second, Sha256);
    requests.begin().unwrap();
    requests.select_init_format(second, Sha1);
    assert_eq!(requests.init_format(), Sha256);
    assert!(!a.path().join(".git").exists());
    assert!(!b.path().join(".git").exists());
}

#[test]
fn cancelled_confirmation_cannot_initialize_this_or_a_later_directory() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_path_buf();
    let mut requests = DirectoryRequests::default();
    requests.enqueue(vec![path.clone()]);
    let (id, _) = requests.begin().unwrap();
    requests.checking = false;
    requests.ready = Some(Arc::new(GitService::inspect_directory(&path).unwrap()));
    assert!(requests.awaiting_confirmation(id));
    requests.next();
    assert!(!requests.awaiting_confirmation(id));
    assert!(!path.join(".git").exists());
    requests.enqueue(vec![path]);
    let (later, _) = requests.begin().unwrap();
    assert_ne!(later, id);
    assert!(!requests.awaiting_confirmation(id));
}
