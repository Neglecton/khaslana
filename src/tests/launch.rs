use super::*;

#[test]
fn directories_and_restart_arguments_keep_each_path_intact() {
    let paths = [r"D:\仓库 & 示例\a b", r"\\server\share\second"];
    let input = [
        RESTART_AFTER,
        "42",
        OPEN_DIRECTORY,
        paths[0],
        OPEN_DIRECTORY,
        paths[1],
    ];
    let args = parse(input.into_iter().map(OsString::from)).unwrap();
    assert_eq!(args.parent, Some(42));
    assert_eq!(args.directories, paths.map(PathBuf::from));
}

#[test]
fn ordinary_launch_and_migration_do_not_fabricate_a_directory() {
    for input in [vec![], vec!["--complete-klado-migration"]] {
        let args = parse(input.into_iter().map(OsString::from)).unwrap();
        assert!(args.directories.is_empty());
        assert!(args.parent.is_none());
    }
}

#[test]
fn malformed_arguments_cannot_open_the_current_directory_or_wait_for_self() {
    for input in [
        vec![OPEN_DIRECTORY],
        vec![OPEN_DIRECTORY, ""],
        vec![OPEN_DIRECTORY, ".."],
        vec![RESTART_AFTER, "0"],
        vec![RESTART_AFTER, "invalid"],
    ] {
        assert_eq!(
            parse(input.into_iter().map(OsString::from)).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }
    assert!(parse([RESTART_AFTER.into(), std::process::id().to_string().into()].into_iter()).is_err());
}
