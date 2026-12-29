use std::{fs, path::Path};

use super::update_submodule_offline;
use crate::git::test_support::git_test_support as git_support;

#[test]
fn final_update_checks_out_local_pin_but_rejects_implicit_clone() {
    let (dir, repo, _) = git_support::init_repo();
    // libgit2 在 clone 失败后会按相对路径清理，避免与当前目录的已有路径重名。
    let name = dir.path().file_name().unwrap().to_str().unwrap();
    assert!(!Path::new(name).exists());
    let workdir = dir.path().join(name);
    let source = dir.path().join("source");
    let url = git_support::path_url(&source);
    let mut module = repo.submodule(&url, Path::new(name), false).unwrap();
    let child = module.open().unwrap();
    git_support::configure_user(&child);
    git_support::write_file(&workdir, "file", "pinned");
    let pin = git_support::commit_all(&child, "pin");
    module.add_finalize().unwrap();
    git_support::write_file(&workdir, "file", "newer");
    git_support::commit_all(&child, "advance");
    drop(child);

    module.reload(true).unwrap();
    update_submodule_offline(&mut module).unwrap();
    assert_eq!(module.open().unwrap().head().unwrap().target(), Some(pin));
    git_support::assert_file_text(&workdir, "file", "pinned");

    // 模拟前置检查后子仓库被移走，保留已配置的 file:// 地址和空工作目录。
    fs::rename(&workdir, &source).unwrap();
    fs::create_dir(&workdir).unwrap();
    let status = repo.submodule_status(name, git2::SubmoduleIgnore::None).unwrap();
    assert!(status.is_wd_uninitialized());
    let error = update_submodule_offline(&mut module).unwrap_err();
    assert_eq!(error.code(), git2::ErrorCode::User);
    assert!(!workdir.join("file").exists());
}
