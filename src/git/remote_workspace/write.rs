use std::collections::BTreeSet;

use crate::types::{ChangeState, GitError};

use super::super::{validate_branch_name, worktree_compat};
use super::status::{RemoteRevision, State, Status};
use super::{
    Git, RemoteExecutor, Result, check_path, check_remote, checked, domain, error, line, messages,
};

#[derive(Clone, Debug)]
pub enum WriteAction {
    Stage(Vec<String>),
    Unstage(Vec<String>),
    Commit(String),
    Checkout(String),
    Fetch(String),
    Pull {
        remote: String,
        branch: String,
    },
    Push {
        remote: String,
        local: String,
        branch: String,
    },
}

fn branch_name(name: &str) -> Result<()> {
    if name.contains('\0') || matches!(name, "@" | "HEAD") {
        return Err(GitError::InvalidBranchName(name.to_owned()));
    }
    validate_branch_name(name)
}

fn guard(git: &Git<'_>, state: &State) -> Result<()> {
    if state.status.lossy {
        return Err(error(messages::ENCODING));
    }
    let conflicts = state.status.conflicts();
    if !conflicts.is_empty() {
        return Err(GitError::Conflicts(conflicts));
    }
    if state.busy() {
        return Err(error(messages::BUSY));
    }
    // 不接受伪装成当前分支的标签、远端跟踪引用或悬空符号链。
    let symbolic = git.optional(&["symbolic-ref", "--no-recurse", "--quiet", "HEAD"])?;
    let actual = symbolic.as_deref().map(line).transpose()?;
    let expected = state
        .status
        .head
        .as_ref()
        .map(|name| format!("refs/heads/{name}"));
    if actual != expected.as_deref() {
        return Err(error(domain::INVALID_HEAD_REFERENCE));
    }
    if let Some(head) = &state.status.head {
        branch_name(head)?;
        if state.status.commit.is_none()
            && git
                .optional(&[
                    "symbolic-ref",
                    "--quiet",
                    "--no-recurse",
                    &format!("refs/heads/{head}"),
                ])?
                .is_some()
        {
            return Err(error(domain::INVALID_HEAD_REFERENCE));
        }
    }
    Ok(())
}

fn require_clean(status: &Status) -> Result<()> {
    if status.files.is_empty() {
        Ok(())
    } else {
        Err(error(messages::DIRTY))
    }
}

fn require_local(state: &State, branch: &str) -> Result<()> {
    branch_name(branch)?;
    if state.revision.refs.local(branch).is_none() {
        return Err(error(messages::LOCAL));
    }
    Ok(())
}

fn require_remote(state: &State, remote: &str) -> Result<()> {
    check_remote(remote)?;
    // Git 也接受任意 URL 或文件系统路径作为远端参数。仅允许当前快照列出的名称。
    if !state.remotes.iter().any(|r| r.name == remote) {
        return Err(error(messages::REMOTE));
    }
    Ok(())
}

pub(super) fn pathspec(status: &Status, paths: &[String], stage: bool) -> Result<Vec<u8>> {
    if paths.is_empty() {
        return Err(error(messages::PATH));
    }
    let mut selected = BTreeSet::new();
    for path in paths {
        check_path(path)?;
        let entry = status
            .files
            .get(path)
            .ok_or_else(|| error(messages::PATH))?;
        let change = if stage {
            &entry.change.unstaged
        } else {
            &entry.change.staged
        };
        let Some(change) = change else {
            return Err(error(messages::PATH));
        };
        selected.insert(path.as_str());
        if *change == ChangeState::Renamed {
            let old = entry
                .old_path
                .as_deref()
                .ok_or_else(|| error(messages::PATH))?;
            check_path(old)?;
            selected.insert(old);
        }
    }
    // literal pathspec 仍递归匹配目录。反过来，添加子文件也会移除索引中
    // 同名的父文件。文件与目录互换时必须显式选择两端，包括重命名的旧路径。
    let mut changed = BTreeSet::new();
    for (name, entry) in &status.files {
        changed.insert(name.as_str());
        if let Some(old) = &entry.old_path {
            changed.insert(old.as_str());
        }
    }
    let mut input = Vec::new();
    for &path in &selected {
        let prefix = format!("{path}/");
        if path.match_indices('/').any(|(i, _)| {
            changed.contains(&path[..i]) && !selected.contains(&path[..i])
        }) || changed
            .range(prefix.as_str()..)
            .take_while(|name| name.starts_with(&prefix))
            .any(|name| !selected.contains(name))
        {
            return Err(error(messages::PATH));
        }
        input.extend_from_slice(path.as_bytes());
        input.push(0);
    }
    Ok(input)
}

fn change_index(git: &Git<'_>, status: &Status, paths: &[String], stage: bool) -> Result<()> {
    let input = pathspec(status, paths, stage)?;
    if stage {
        let mut files = Vec::new();
        for path in paths {
            let entry = &status.files[path];
            // porcelain 中的两个对象 ID 都可能是父仓库记录的旧值，并不标识
            // 子模块当前检出的提交。首版不代用户暂存无法核实的 gitlink。
            if entry.submodule {
                return Err(error(messages::SUBMODULE));
            }
            if entry.change.unstaged != Some(ChangeState::Deleted) {
                if !entry.hash_file {
                    return Err(error(messages::SPECIAL));
                }
                files.push(path.as_str());
            }
        }
        if git.regular_files(&files)?.contains(&false) {
            return Err(error(messages::SPECIAL));
        }
    }
    let mut args = vec!["--literal-pathspecs"];
    if stage {
        args.extend(["add", "--all"]);
    } else {
        // 只带路径的 reset 永不写工作树。未出生分支由 Git 按空树恢复所选索引项。
        args.extend(["reset", "--quiet", "--no-refresh"]);
    }
    args.extend(["--pathspec-from-file=-", "--pathspec-file-nul"]);
    if !stage && let Some(commit) = &status.commit {
        args.push(commit);
    }
    git.input(&args, &input)?;
    Ok(())
}

fn fetch(git: &Git<'_>, state: &State, remote: &str, branch: &str) -> Result<()> {
    require_remote(state, remote)?;
    let prefix = format!("refs/remotes/{remote}/");
    let target = format!("{prefix}{branch}");
    // 通配获取也要拒绝指向本地分支或其他远端的符号引用，避免更新错误的引用。
    if state.revision.refs.0.iter().any(|(name, entry)| {
        entry.symbolic.as_deref().is_some_and(|resolved| {
            name == &target
                || (branch == "*" && name.starts_with(&prefix) && !resolved.starts_with(&prefix))
        })
    }) {
        return Err(error(messages::REMOTE));
    }
    // 不让配置中的镜像、清理或额外 fetch 映射改写本地分支。只更新所选远端的跟踪引用。
    let spec = format!("refs/heads/{branch}:{target}");
    git.run(&[
        "fetch",
        "--no-recurse-submodules",
        "--no-prune",
        "--no-prune-tags",
        "--no-tags",
        "--no-write-fetch-head",
        "--refmap=",
        "--",
        remote,
        &spec,
    ])?;
    Ok(())
}

fn is_ancestor(git: &Git<'_>, from: &str, to: &str) -> Result<bool> {
    let result = git.raw(&["merge-base", "--is-ancestor", from, to], &[])?;
    if result.status == 1 {
        return Ok(false);
    }
    checked(result)?;
    Ok(true)
}

fn pull(git: &Git<'_>, state: &State, remote: &str, branch: &str) -> Result<()> {
    branch_name(branch)?;
    require_clean(&state.status)?;
    let head = state
        .status
        .head
        .as_deref()
        .ok_or_else(|| error(messages::LOCAL))?;
    require_local(state, head)?;
    let from = state
        .status
        .commit
        .as_deref()
        .ok_or_else(|| error(messages::LOCAL))?;
    fetch(git, state, remote, branch)?;
    // 网络等待期间可能已切换工作树、暂存或开始变基。先重新检查，再按验证过的
    // OID 快进，不读取可能被另一进程替换的 FETCH_HEAD。
    let current = State::read(git)?;
    let target = format!("refs/remotes/{remote}/{branch}");
    if !current.revision.after_fetch(&state.revision, &target) {
        return Err(error(messages::STALE));
    }
    guard(git, &current)?;
    require_clean(&current.status)?;
    let to = &current
        .revision
        .refs
        .0
        .get(&target)
        .filter(|r| r.symbolic.is_none())
        .ok_or_else(|| error(messages::REMOTE))?
        .oid;
    if from == to {
        return Ok(());
    }
    if !is_ancestor(git, from, to)? {
        if is_ancestor(git, to, from)? {
            return Ok(());
        }
        return Err(error(messages::NOT_FF));
    }
    worktree_compat::remote_fast_forward(git, to)
}

// push 成功后 Git 也会按 fetch 映射更新本机跟踪引用，--no-force 只约束上游。
// 只接受保留分支名并落在所选远端命名空间内的映射，拒绝会解引用到别处的目标。
fn guard_push_tracking(git: &Git<'_>, remote: &str, branch: &str) -> Result<()> {
    let key = format!("remote.{remote}.fetch");
    let Some(raw) = git.optional(&["config", "--null", "--get-all", &key])? else {
        return Ok(());
    };
    let prefix = format!("refs/remotes/{remote}/");
    let pushed = format!("refs/heads/{branch}");
    for spec in super::records(&raw)? {
        let spec = super::text(spec)?;
        let Some((source, dest)) = spec.split_once(':') else { continue };
        if dest.is_empty() { continue; }
        let source = source.strip_prefix('+').unwrap_or(source);
        // 只排除确定不匹配本次目标的完整引用（如 refs/tags/*）。宽泛的 refs/*、
        // 非标准简写和确实匹配的分支映射仍须通过下面的命名空间检查。
        if source.starts_with("refs/") {
            let matches = match source.split_once('*') {
                Some((start, end)) => pushed.strip_prefix(start).is_some_and(|s| s.ends_with(end)),
                None => source == pushed,
            };
            if !matches {
                continue;
            }
        }
        let Some(name) = source.strip_prefix("refs/heads/") else {
            return Err(error(messages::UNSAFE_TRACKING));
        };
        if dest.strip_prefix(&prefix) != Some(name) {
            return Err(error(messages::UNSAFE_TRACKING));
        }
    }
    // for-each-ref 不列出悬空的符号引用，因此在真正的更新目标上再向 Git 查询一次。
    let target = format!("{prefix}{branch}");
    if git.optional(&["symbolic-ref", "--quiet", "--no-recurse", &target])?.is_some() {
        return Err(error(messages::UNSAFE_TRACKING));
    }
    Ok(())
}

pub fn push_after_commit(
    exec: &dyn RemoteExecutor,
    root: &str,
    before: &RemoteRevision,
    action: &WriteAction,
) -> Result<()> {
    let WriteAction::Push { local, .. } = action else {
        return Err(error(messages::STALE));
    };
    let git = Git::new(exec, root)?;
    let after = State::read(&git)?.revision;
    after.verify_commit(&git, before, local)?;
    write(exec, root, &after, action)
}

pub fn write(
    exec: &dyn RemoteExecutor,
    root: &str,
    expected: &RemoteRevision,
    action: &WriteAction,
) -> Result<()> {
    let git = Git::new(exec, root)?;
    let state = State::read(&git)?;
    if &state.revision != expected {
        return Err(error(messages::STALE));
    }
    guard(&git, &state)?;
    match action {
        WriteAction::Stage(paths) => change_index(&git, &state.status, paths, true),
        WriteAction::Unstage(paths) => change_index(&git, &state.status, paths, false),
        WriteAction::Commit(message) => {
            if message.trim().is_empty() || message.contains('\0') {
                return Err(GitError::EmptyCommitMessage);
            }
            if !state
                .status
                .files
                .values()
                .any(|entry| entry.change.staged.is_some())
            {
                return Err(GitError::EmptyCommit);
            }
            git.input(
                &["commit", "--cleanup=verbatim", "--file=-"],
                message.as_bytes(),
            )?;
            Ok(())
        }
        WriteAction::Checkout(branch) => {
            require_clean(&state.status)?;
            require_local(&state, branch)?;
            worktree_compat::remote_switch(&git, branch)
        }
        WriteAction::Fetch(remote) => fetch(&git, &state, remote, "*"),
        WriteAction::Pull { remote, branch } => pull(&git, &state, remote, branch),
        WriteAction::Push {
            remote,
            local,
            branch,
        } => {
            require_remote(&state, remote)?;
            require_local(&state, local)?;
            branch_name(branch)?;
            guard_push_tracking(&git, remote, branch)?;
            let spec = format!("refs/heads/{local}:refs/heads/{branch}");
            git.run(&[
                "-c",
                &format!("remote.{remote}.mirror=false"),
                "push",
                "--no-force",
                "--no-follow-tags",
                "--recurse-submodules=no",
                "--set-upstream",
                "--porcelain",
                "--",
                remote,
                &spec,
            ])?;
            Ok(())
        }
    }
}
