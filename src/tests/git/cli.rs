//! 库与应用测试共用同一套临时仓库及 Git CLI 环境隔离。

use std::fs;
use std::path::Path;

pub fn git_command(root: &Path) -> std::process::Command {
    let mut cmd = std::process::Command::new("git");
    #[cfg(windows)]
    {
        // 应用测试使用 Windows GUI 子系统，避免每条 Git 命令都新建控制台。
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    for (name, _) in std::env::vars_os() {
        if name
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            cmd.env_remove(name);
        }
    }
    cmd.current_dir(root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CEILING_DIRECTORIES", root.parent().unwrap())
        .env("LC_ALL", "C")
        .args(["-c", "core.hooksPath=/dev/null", "-c", "credential.helper="])
        .args([
            "-c",
            "user.name=Test User",
            "-c",
            "user.email=test@example.invalid",
        ])
        .stdin(std::process::Stdio::null());
    cmd
}

// Windows 临时目录可能是 8.3 短名。先展开已有目录，再按 Git 看到的路径构造边界样本。
#[cfg(windows)]
fn windows_git_path(path: &Path) -> String {
    let value = path.to_str().unwrap().replace('\\', "/");
    if let Some(unc) = value.strip_prefix("//?/UNC/") {
        format!("//{unc}")
    } else {
        value.strip_prefix("//?/").unwrap_or(&value).to_owned()
    }
}

#[cfg(windows)]
pub fn windows_path_length(path: &Path) -> usize {
    windows_git_path(path).chars().count()
}

pub fn git(root: &Path, args: &[&str]) -> String {
    let output = git_command(root).args(args).output().unwrap();
    assert!(
        output.status.success(),
        "git {args:?} @ {} ({}): {}",
        root.display(),
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

pub fn cli_init(root: &Path, format: &str) {
    git(
        root,
        &[
            "init",
            "--template=",
            "-b",
            "main",
            &format!("--object-format={format}"),
        ],
    );
    git(root, &["config", "--local", "core.autocrlf", "false"]);
    git(root, &["config", "--local", "user.name", "Test User"]);
    git(
        root,
        &["config", "--local", "user.email", "test@example.invalid"],
    );
}

pub fn tag_head(root: &Path, format: &str) -> String {
    fs::create_dir(root).unwrap();
    cli_init(root, format);
    git(root, &["commit", "--allow-empty", "-m", "initial"]);
    git(root, &["tag", "frozen"]);
    git(root, &["symbolic-ref", "HEAD", "refs/tags/frozen"]);
    let oid = git(root, &["rev-parse", "refs/heads/main"]);
    assert_eq!(git(root, &["rev-parse", "HEAD"]), oid);
    oid.trim().to_owned()
}

/// 三种短工作树分别只有独立 Git 目录、关联工作树目录或公共目录超限。
#[cfg(windows)]
pub fn long_metadata(root: &Path, format: &str) -> [std::path::PathBuf; 3] {
    fs::create_dir(root).unwrap();
    let base = windows_path_length(&fs::canonicalize(root).unwrap()) + 1;
    let sized = |length: usize| {
        // Git for Windows 的 fsck 子进程还对 GIT_DIR 有字节上限，保留一个多字节字符。
        root.join(format!("长{}", "a".repeat(length - base - 1)))
    };
    let separate = root.join("short");
    fs::create_dir(&separate).unwrap();
    git(
        &separate,
        &[
            "init",
            "--template=",
            "-b",
            "main",
            &format!("--object-format={format}"),
            &format!("--separate-git-dir={}", sized(180).display()),
        ],
    );
    git(&separate, &["config", "--local", "core.longpaths", "true"]);
    git(&separate, &["commit", "--allow-empty", "-m", "initial"]);

    let linked = root.join("linked");
    let main = sized(181 - "/.git/worktrees/linked".len());
    fs::create_dir(&main).unwrap();
    cli_init(&main, format);
    git(&main, &["config", "--local", "core.longpaths", "true"]);
    git(&main, &["commit", "--allow-empty", "-m", "initial"]);
    git(
        &main,
        &["worktree", "add", "--detach", linked.to_str().unwrap()],
    );

    // 单独隔离公共目录检查，移动关联工作树自己的元数据并更新 gitfile 与 commondir。
    let common = root.join("common");
    git(
        &separate,
        &["worktree", "add", "--detach", common.to_str().unwrap()],
    );
    let meta = root.join("meta");
    fs::rename(sized(180).join("worktrees/common"), &meta).unwrap();
    let native = |path: &Path| {
        let value = fs::canonicalize(path)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if let Some(unc) = value.strip_prefix("//?/UNC/") {
            format!("//{unc}")
        } else {
            value.strip_prefix("//?/").unwrap_or(&value).to_owned()
        }
    };
    fs::write(common.join(".git"), format!("gitdir: {}\n", native(&meta))).unwrap();
    fs::write(meta.join("commondir"), format!("{}\n", native(&sized(180)))).unwrap();

    for (work, git_dir, common_dir) in [
        (&separate, sized(180), sized(180)),
        (
            &linked,
            main.join(".git/worktrees/linked"),
            main.join(".git"),
        ),
        (&common, meta, sized(180)),
    ] {
        assert!(work.to_string_lossy().chars().count() < 162);
        assert_eq!(
            git(work, &["rev-parse", "--absolute-git-dir"]).trim(),
            native(&git_dir)
        );
        assert_eq!(
            git(
                work,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"]
            )
            .trim(),
            native(&common_dir)
        );
        assert_eq!(
            git(work, &["rev-parse", "--show-object-format"]).trim(),
            format
        );
        git(work, &["fsck", "--full"]);
    }
    [separate, linked, common]
}
