use super::*;

#[test]
fn rotation_bounds_both_files_and_respects_busy_lock() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("logs");
    let line = "{\"message\":\"总览\"}\n".as_bytes();
    let size = line.len() as u64 * 2;
    for _ in 0..5 { append(root.path(), line, size).unwrap(); }
    let current = dir.join(CURRENT);
    let previous = dir.join(PREVIOUS);
    assert_eq!(fs::read(&current).unwrap(), line);
    assert_eq!(fs::read(&previous).unwrap(), line.repeat(2));
    append(root.path(), &line.repeat(3), size).unwrap();
    assert_eq!(fs::read(&current).unwrap(), line);
    let guard = File::options().read(true).write(true).open(dir.join("wiki.lock")).unwrap();
    guard.try_lock().unwrap();
    assert!(append(root.path(), line, size).is_err());
    drop(guard);
    fs::write(&current, line.repeat(4)).unwrap();
    fs::write(&previous, line.repeat(5)).unwrap();
    fs::write(dir.join("other"), "untouched").unwrap();
    append(root.path(), line, size).unwrap();
    assert_eq!(fs::read(&current).unwrap(), line);
    assert!(!previous.exists());
    assert_eq!(fs::read_to_string(dir.join("other")).unwrap(), "untouched");
}

#[test]
fn only_known_diagnostic_fields_reach_disk() {
    let root = tempfile::tempdir().unwrap();
    let stats = WikiGenerationStats {
        rounds: 3, calls: 3, repeated_rounds: 2, tool_errors: 1,
        recent_tools: vec!["read_lines", "private/path.rs"],
        finish_reason: Some("repeated_results".into()), failure_reason: Some("password=hidden".into()),
        ..Default::default()
    };
    record(root.path(), 7, Activity::Overview, Duration::from_secs(1), Status::Failed(Some("ai.wiki.provider_loop")), Some(&stats));
    record(root.path(), 8, Activity::Symbol, Duration::ZERO, Status::Failed(Some("secret=hidden")), None);
    let text = fs::read_to_string(root.path().join("logs").join(CURRENT)).unwrap();
    assert!(!text.contains("hidden") && !text.contains("private"));
    let rows: Vec<serde_json::Value> = text.lines().map(|s| serde_json::from_str(s).unwrap()).collect();
    assert_eq!(rows[0]["usage"]["recent_tools"], json!(["read_lines"]));
    assert_eq!(rows[0]["usage"]["repeated_rounds"], 2);
    assert_eq!(rows[0]["error"], "ai.wiki.provider_loop");
    assert_eq!(rows[0]["activity"], "overview");
    assert!(rows[1]["error"].is_null());
    assert_eq!(reason(Some("output_limit")), Some("output_limit"));
    let blocked = tempfile::tempdir().unwrap();
    fs::write(blocked.path().join("logs"), "untouched").unwrap();
    record(blocked.path(), 9, Activity::Plan, Duration::ZERO, Status::Panic, None);
    assert_eq!(fs::read_to_string(blocked.path().join("logs")).unwrap(), "untouched");
}
