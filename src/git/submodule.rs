use crate::types::domain_ui_resources;
use std::path::Path;

use git2::build::CheckoutBuilder;
use git2::{Binding, BranchType, Oid, Repository, SubmoduleIgnore, SubmoduleStatus};

mod initial;
mod preflight;
#[cfg(test)]
#[path = "../tests/git/submodule_offline.rs"]
mod tests;

pub(super) use preflight::{check_index, check_stage_paths, for_each_status, local_source, preflight};

use super::GitService;
use crate::{
    GitError, OperationEvent, RepositorySnapshot, Result, SubmoduleInfo, SubmoduleRemoteSyncStatus,
    SubmoduleState,
};

impl GitService {
    pub fn submodules(&self, repo: &Repository) -> Result<Vec<SubmoduleInfo>> {
        let mut modules = Vec::new();
        for submodule in preflight::checked_modules(repo)? {
            let name = submodule.name()?.to_string();
            let status = repo.submodule_status(&name, SubmoduleIgnore::None)?;
            modules.push(SubmoduleInfo {
                name,
                path: submodule.path().to_path_buf(),
                url: submodule.url()?.map(str::to_string),
                branch: submodule.branch()?.map(str::to_string),
                head_id: submodule.head_id().map(|oid| oid.to_string()),
                index_id: submodule.index_id().map(|oid| oid.to_string()),
                workdir_id: submodule.workdir_id().map(|oid| oid.to_string()),
                status: submodule_state(status, submodule.index_id(), submodule.workdir_id()),
            });
        }
        modules.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(modules)
    }

    pub fn submodule_remote_sync_statuses(
        &self,
        repo: &Repository,
    ) -> Result<Vec<(String, SubmoduleRemoteSyncStatus)>> {
        let mut statuses = Vec::new();
        for submodule in preflight::checked_modules(repo)? {
            let name = submodule.name()?.to_string();
            let status = match self.submodule_remote_sync_status(repo, &submodule, &name) {
                Ok(status) => status,
                Err(err) if crate::ssh_host_trust::is_security_error(&err) => return Err(err),
                Err(err) => {
                    tracing::warn!("submodule remote sync status skipped: {err}");
                    SubmoduleRemoteSyncStatus::Unavailable(err.to_string())
                }
            };
            statuses.push((name, status));
        }
        statuses.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(statuses)
    }

    pub fn update_submodules(&self, repo: &mut Repository) -> Result<RepositorySnapshot> {
        self.progress
            .emit(OperationEvent::Started(crate::ui_i18n::text(domain_ui_resources::SYNCHRONIZING_RECORDED_SUBMODULE_REVISIONS).into()));
        self.update_submodules_recursive(repo)?;
        self.progress
            .emit(OperationEvent::Finished(crate::ui_i18n::text(domain_ui_resources::RECORDED_SUBMODULE_REVISIONS_SYNCHRONIZED).into()));
        self.snapshot_after_operation(repo)
    }

    pub fn update_submodules_to_remote_latest(
        &self,
        repo: &mut Repository,
    ) -> Result<RepositorySnapshot> {
        self.progress
            .emit(OperationEvent::Started(crate::ui_i18n::text(domain_ui_resources::UPDATING_SUBMODULES_TO_THE_LATEST_REMOTE_REVISIONS).into()));
        self.update_submodules_to_remote_latest_recursive(repo)?;
        self.progress
            .emit(OperationEvent::Finished(crate::ui_i18n::text(domain_ui_resources::SUBMODULES_UPDATED_TO_THE_LATEST_REMOTE_REVISIONS).into()));
        self.snapshot_after_operation(repo)
    }

    pub fn update_submodule_to_remote_latest(
        &self,
        repo: &mut Repository,
        name: &str,
    ) -> Result<RepositorySnapshot> {
        self.progress.emit(OperationEvent::Started(crate::ui_i18n::format(domain_ui_resources::UPDATING_SUBMODULE_TO_THE_LATEST_REMOTE_REVISION, &[("name", &format!("{}", name))])));
        super::preflight_worktree_write(repo)?;
        self.update_one_submodule_to_remote_latest(repo, name)?;
        self.progress.emit(OperationEvent::Finished(crate::ui_i18n::format(domain_ui_resources::SUBMODULE_UPDATED_TO_THE_LATEST_REMOTE_REVISION, &[("name", &format!("{}", name))])));
        self.snapshot_after_operation(repo)
    }

    pub(crate) fn update_submodules_recursive(&self, repo: &Repository) -> Result<()> {
        self.update_submodules_for_destination(repo, None)
    }

    pub(super) fn update_submodules_for_destination(
        &self,
        repo: &Repository,
        destination: Option<&Path>,
    ) -> Result<()> {
        super::checked_head(repo)?;
        self.update_submodules_in_repo(repo)?;
        for submodule in repo.submodules()? {
            let Ok(subrepo) = submodule.open() else {
                continue;
            };
            // 克隆时元数据先位于短临时路径，须在发布前校验移动后的各级 modules 目录。
            let child_dir = destination.map(|dir| dir.join("modules").join(submodule.path()));
            #[cfg(windows)]
            if let Some(dir) = &child_dir
                && super::open_directory::exceeds_git_path_limit(dir)
            {
                return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(
                    domain_ui_resources::REPOSITORY_PATH_TOO_LONG,
                    &[("detail", &dir.to_string_lossy())],
                )));
            }
            self.update_submodules_for_destination(&subrepo, child_dir.as_deref())?;
        }
        Ok(())
    }

    fn update_submodules_in_repo(&self, repo: &Repository) -> Result<()> {
        // 外部 Git 可能已更新 gitlink，获取子模块列表前先刷新句柄缓存中的索引。
        repo.index()?.read(true)?;
        for mut submodule in preflight::checked_modules(repo)? {
            let name = submodule.name()?.to_string();
            let path = submodule.path().to_path_buf();
            self.ensure_submodule_clean(repo, &name, &path)?;
            self.progress
                .emit(OperationEvent::Progress(crate::ui_i18n::format(domain_ui_resources::SYNCHRONIZING_SUBMODULE, &[("name", &format!("{}", name))])));
            self.checkout_submodule_recorded_commit(repo, &mut submodule, &name)?;
        }
        Ok(())
    }

    fn update_submodules_to_remote_latest_recursive(&self, repo: &Repository) -> Result<()> {
        super::checked_head(repo)?;
        let names = preflight::checked_modules(repo)?
            .into_iter()
            .map(|submodule| submodule.name().map(str::to_string).map_err(GitError::from))
            .collect::<Result<Vec<_>>>()?;
        for name in names {
            self.update_one_submodule_to_remote_latest(repo, &name)?;
        }
        Ok(())
    }

    fn update_one_submodule_to_remote_latest(&self, repo: &Repository, name: &str) -> Result<()> {
        let mut submodule = repo.find_submodule(name)?;
        let path = submodule.path().to_path_buf();
        self.ensure_submodule_clean(repo, name, &path)?;
        if submodule_needs_recorded_checkout(repo, name, &submodule)? {
            self.progress.emit(OperationEvent::Progress(crate::ui_i18n::format(domain_ui_resources::SYNCHRONIZING_THE_RECORDED_REVISION_OF_SUBMODULE, &[("name", &format!("{}", name))])));
            self.checkout_submodule_recorded_commit(repo, &mut submodule, name)?;
        } else {
            let child = submodule.open()?;
            super::open_config::check_other_worktrees(&child)?;
            super::open_config::check_resolved_branch(&child, &child.head()?)?;
            self.for_remote(repo, name).check_submodule_source(repo, &child, &submodule, name)?;
            submodule.init(true)?;
            submodule.sync()?;
        }
        drop(submodule);

        let subrepo = repo.find_submodule(name)?.open()?;
        self.ensure_submodule_repository_clean(&subrepo, &path)?;
        let target = self.fetch_submodule_remote_latest(repo, &subrepo, name)?;
        self.fast_forward_submodule_to(&subrepo, target, &path)?;
        self.update_submodules_to_remote_latest_recursive(&subrepo)
    }

    fn submodule_remote_sync_status(
        &self,
        repo: &Repository,
        submodule: &git2::Submodule<'_>,
        name: &str,
    ) -> Result<SubmoduleRemoteSyncStatus> {
        let parent_status = repo.submodule_status(name, SubmoduleIgnore::None)?;
        let state = submodule_state(parent_status, submodule.index_id(), submodule.workdir_id());
        if !state.initialized {
            return Ok(SubmoduleRemoteSyncStatus::Unavailable(
                crate::ui_i18n::text(domain_ui_resources::SUBMODULE_IS_NOT_INITIALIZED).to_string(),
            ));
        }
        if !state.checked_out {
            return Ok(SubmoduleRemoteSyncStatus::Unavailable(
                crate::ui_i18n::text(domain_ui_resources::SUBMODULE_IS_NOT_CHECKED_OUT).to_string(),
            ));
        }

        let subrepo = submodule.open()?;
        let head = subrepo.head()?;
        let current = head
            .target()
            .or_else(|| head.peel_to_commit().ok().map(|commit| commit.id()))
            .ok_or_else(|| GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::CANNOT_RESOLVE_CURRENT_HEAD_OF_SUBMODULE, &[("name", &format!("{}", name))])))?;
        let target = self.fetch_submodule_remote_latest(repo, &subrepo, name)?;
        let (ahead, behind) = subrepo.graph_ahead_behind(current, target)?;
        Ok(SubmoduleRemoteSyncStatus::from_ahead_behind(ahead, behind))
    }

    // init 和 sync 会改写两份配置，先按子仓库的 insteadOf 规则检查即将使用的来源。
    fn check_submodule_source(
        &self,
        repo: &Repository,
        child: &Repository,
        module: &git2::Submodule<'_>,
        name: &str,
    ) -> Result<String> {
        let url = initial::resolved_url(repo, module, name)?;
        let remote = child.remote_anonymous(&url)?;
        let actual = remote.url()?.to_owned();
        let format = if let Some(format) = preflight::local_source(&actual)? {
            format
        } else {
            // sync 前用匿名句柄探测新地址。系统代理按即将更新的跟踪远端名查找，
            // 避免漏掉子仓库 remote.<name>.proxy，或为了查询代理提前写入新地址。
            let scope = (self.proxy_settings.mode == crate::proxy::NetworkProxyMode::System)
                .then(|| recorded_fetch_remote(child)).transpose()?;
            self.probe_fetch_with_scope(remote, Some(repo), scope.as_ref(), |remote, _| {
                Ok(remote.object_format()?)
            })?
        };
        if format != child.object_format() {
            return Err(initial::mismatch(name));
        }
        Ok(actual)
    }

    fn checkout_submodule_recorded_commit(
        &self,
        repo: &Repository,
        submodule: &mut git2::Submodule<'_>,
        name: &str,
    ) -> Result<()> {
        let operation = self.for_remote(repo, name);
        if repo.submodule_status(name, SubmoduleIgnore::None)?.is_wd_uninitialized() {
            return operation.initialize_recorded_submodule(repo, submodule, name);
        }
        // 已有对象仍可直接离线检出。缺少记录提交时，先按子仓库的 insteadOf 验证来源。
        let child = submodule.open()?;
        super::open_config::check_other_worktrees(&child)?;
        super::open_config::check_detached(&child)?;
        let mut expected = None;
        if let Some(pin) = submodule.index_id() {
            match child.find_commit(pin) {
                Ok(_) => {}
                Err(err) if err.code() == git2::ErrorCode::NotFound => {
                    expected = Some(operation.check_submodule_source(repo, &child, submodule, name)?);
                }
                Err(err) => return Err(err.into()),
            }
        }
        drop(child);
        submodule.init(true)?;
        submodule.sync()?;
        if let Some(expected) = expected {
            // sync 可能改写跟踪远端和条件配置。用同步后的同一个句柄校验、选路、抓取，
            // 避免原生 update 再次查找另一地址却复用这里准备的代理和认证回调。
            let child = submodule.open()?;
            let remote = recorded_fetch_remote(&child)?;
            let actual = remote.url()?;
            if actual != expected {
                return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(
                    SUBMODULE_SOURCE_CHANGED, &[("name", name)],
                )));
            }
            operation.fetch_on_route(Some(repo), remote, &[], None, false)?;
        }

        update_submodule_offline(submodule)?;
        Ok(())
    }

    fn fetch_submodule_remote_latest(
        &self,
        parent_repo: &Repository,
        subrepo: &Repository,
        name: &str,
    ) -> Result<Oid> {
        let remote_name = submodule_remote_name(subrepo, name)?;
        let operation = self.for_remote(parent_repo, name);
        let remote = subrepo.find_remote(&remote_name)?;
        let actual = remote.url()?;
        if preflight::local_source(actual)?.is_some_and(|f| f != subrepo.object_format()) {
            return Err(initial::mismatch(name));
        }
        let branch_name = operation.submodule_target_branch(
            parent_repo,
            subrepo,
            name,
            &remote_name,
            &remote,
        )?;
        let refspec = format!("+refs/heads/{branch_name}:refs/remotes/{remote_name}/{branch_name}");
        operation.fetch_on_route(Some(parent_repo), remote, &[&refspec], Some("khaslana submodule fetch"), false)?;

        let remote_ref = format!("refs/remotes/{remote_name}/{branch_name}");
        let reference = subrepo.find_reference(&remote_ref).map_err(|err| {
            GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::REMOTE_BRANCH_NOT_FOUND_IN_SUBMODULE, &[("name", &format!("{}", name)), ("remote_ref", &format!("{}", remote_ref)), ("err", &format!("{}", err))]))
        })?;
        reference
            .target()
            .ok_or_else(|| GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_REMOTE_BRANCH_OF_SUBMODULE_IS_NOT_A_DIRECT_REFERENCE, &[("name", &format!("{}", name))])))
    }

    fn fast_forward_submodule_to(
        &self,
        subrepo: &Repository,
        target: Oid,
        path: &Path,
    ) -> Result<()> {
        let head = subrepo.head()?;
        let current = head
            .target()
            .or_else(|| head.peel_to_commit().ok().map(|commit| commit.id()))
            .ok_or_else(|| {
                GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::CANNOT_RESOLVE_CURRENT_HEAD_OF_SUBMODULE_2, &[("value0", &format!("{}", path.display()))]))
            })?;
        if current == target {
            return Ok(());
        }
        if !subrepo.graph_descendant_of(target, current)? {
            return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::SUBMODULE_CANNOT_FAST_FORWARD_TO_THE_LATEST_REMOTE_REVISION_RESOLVE_DIVERGENCE_OR_LOC, &[("value0", &format!("{}", path.display()))])));
        }

        // fetch 期间 HEAD 或配置可能改变，按实际快进目标再检查一次。
        if head.is_branch() {
            super::open_config::check_resolved_branch(subrepo, &head)?;
        } else {
            super::open_config::check_detached(subrepo)?;
        }
        let target_object = subrepo.find_object(target, None)?;
        let mut checkout = CheckoutBuilder::new();
        checkout.safe();
        super::worktree_compat::checkout_tree_preserving_locked_directories(
            subrepo,
            &target_object,
            &mut checkout,
        )?;

        if head.is_branch()
            && let Ok(refname) = head.name()
        {
            let refname = refname.to_string();
            let mut reference = subrepo.find_reference(&refname)?;
            reference.set_target(target, "khaslana submodule fast-forward")?;
            subrepo.set_head(&refname)?;
        } else {
            subrepo.set_head_detached(target)?;
        }
        Ok(())
    }

    fn ensure_submodule_clean(&self, repo: &Repository, name: &str, path: &Path) -> Result<()> {
        let status = repo.submodule_status(name, SubmoduleIgnore::None)?;
        if status.is_in_wd() && !status.is_wd_uninitialized() && !status.is_wd_deleted() {
            let child = repo.find_submodule(name)?.open()?;
            if child.object_format() != repo.object_format() {
                return Err(initial::mismatch(name));
            }
            super::checked_head(&child)?;
        }
        if submodule_has_local_workdir_changes(status) {
            return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::SUBMODULE_HAS_LOCAL_CHANGES_COMMIT_STASH_OR_DISCARD_THEM_IN_THE_SUBMODULE_BEFORE_UPDA, &[("value0", &format!("{}", path.display()))])));
        }
        Ok(())
    }

    fn ensure_submodule_repository_clean(&self, subrepo: &Repository, path: &Path) -> Result<()> {
        if subrepo.statuses(None)?.iter().any(|entry| {
            let status = entry.status();
            status.is_wt_modified()
                || status.is_wt_new()
                || status.is_wt_deleted()
                || status.is_wt_renamed()
                || status.is_wt_typechange()
                || status.is_index_modified()
                || status.is_index_new()
                || status.is_index_deleted()
                || status.is_index_renamed()
                || status.is_index_typechange()
                || status.is_conflicted()
        }) {
            return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::SUBMODULE_HAS_LOCAL_CHANGES_COMMIT_STASH_OR_DISCARD_THEM_IN_THE_SUBMODULE_BEFORE_UPDA, &[("value0", &format!("{}", path.display()))])));
        }
        Ok(())
    }

    fn submodule_target_branch(
        &self,
        parent_repo: &Repository,
        subrepo: &Repository,
        submodule_name: &str,
        remote_name: &str,
        remote: &git2::Remote<'_>,
    ) -> Result<String> {
        let submodule = parent_repo.find_submodule(submodule_name)?;
        if let Some(branch) = submodule.branch()? {
            if branch == "." {
                return parent_current_branch(parent_repo).ok_or_else(|| {
                    GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::SUBMODULE_HAS_BRANCH_BUT_THE_PARENT_REPOSITORY_IS_NOT_ON_A_LOCAL_BRANCH, &[("submodule_name", &format!("{}", submodule_name))]))
                });
            }
            return Ok(branch.to_string());
        }
        self.submodule_remote_head_branch(subrepo, submodule_name, remote_name, remote)
    }

    fn submodule_remote_head_branch(
        &self,
        subrepo: &Repository,
        submodule_name: &str,
        remote_name: &str,
        remote: &git2::Remote<'_>,
    ) -> Result<String> {
        if let Some(branch) = existing_remote_head_branch(subrepo, remote_name)? {
            return Ok(branch);
        }

        // 复制抓取句柄保留已展开的 URL；只有成功连接却未获知默认分支时才可回退。
        let branch = self.probe_fetch(remote.clone(), None, |remote, _| {
            Ok(remote.default_branch().ok().and_then(|buf| {
                buf.as_str().ok()?.strip_prefix("refs/heads/").map(str::to_owned)
            }))
        })?;
        if let Some(branch) = branch {
            return Ok(branch);
        }

        if let Some(branch) = fallback_remote_branch(subrepo, remote_name)? {
            return Ok(branch);
        }

        Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::SUBMODULE_HAS_NO_TRACKING_BRANCH_AND_ITS_REMOTE_DEFAULT_BRANCH_CANNOT_BE_DETERMINED, &[("submodule_name", &format!("{}", submodule_name))])))
    }
}

fn update_submodule_offline(
    submodule: &mut git2::Submodule<'_>,
) -> std::result::Result<(), git2::Error> {
    use libgit2_sys as raw;
    use std::ffi::{c_int, c_void};

    // libgit2 1.9.8 重新检查工作目录时，若子模块变成未初始化，已有 URL 即可触发
    // clone，绕过 allow_fetch。clone 会复制 fetch_opts，在创建传输前拒绝连接。
    extern "C" fn reject_connection(_: *mut raw::git_remote, _: c_int, _: *mut c_void) -> c_int {
        raw::GIT_EUSER as c_int
    }

    let mut options = unsafe { std::mem::zeroed() };
    let code = unsafe {
        raw::git_submodule_update_init_options(
            &mut options,
            raw::GIT_SUBMODULE_UPDATE_OPTIONS_VERSION,
        )
    };
    if code < 0 {
        return Err(git2::Error::last_error(code));
    }
    let mut checkout = CheckoutBuilder::new();
    checkout.safe();
    #[cfg(windows)]
    {
        options.checkout_opts =
            super::worktree_compat::checkout_options_preserving_locked_directories(&mut checkout)?;
    }
    #[cfg(not(windows))]
    unsafe {
        checkout.configure(&mut options.checkout_opts);
    }
    options.allow_fetch = 0;
    options.fetch_opts.callbacks.remote_ready = Some(reject_connection);
    let code = unsafe { raw::git_submodule_update(submodule.raw(), 0, &mut options) };
    if code < 0 {
        return Err(git2::Error::last_error(code));
    }
    Ok(())
}

fn submodule_state(
    status: SubmoduleStatus,
    index_id: Option<git2::Oid>,
    workdir_id: Option<git2::Oid>,
) -> SubmoduleState {
    let initialized = !status.is_wd_uninitialized();
    let checked_out = status.is_in_wd() && !status.is_wd_deleted() && workdir_id.is_some();
    let head_matches_index = index_id.is_some() && workdir_id.is_some() && index_id == workdir_id;
    SubmoduleState {
        initialized,
        checked_out,
        head_matches_index,
        workdir_modified: status.is_wd_wd_modified()
            || status.is_wd_added()
            || status.is_wd_deleted(),
        workdir_untracked: status.is_wd_untracked(),
    }
}

fn submodule_has_local_workdir_changes(status: SubmoduleStatus) -> bool {
    status.is_wd_wd_modified()
        || status.is_wd_untracked()
        || status.is_wd_added()
        || status.is_wd_deleted()
}

fn submodule_needs_recorded_checkout(
    repo: &Repository,
    name: &str,
    submodule: &git2::Submodule<'_>,
) -> Result<bool> {
    let status = repo.submodule_status(name, SubmoduleIgnore::None)?;
    Ok(status.is_wd_uninitialized()
        || !status.is_in_wd()
        || status.is_wd_deleted()
        || submodule.workdir_id().is_none())
}

pub(super) const SUBMODULE_SOURCE_CHANGED: crate::ui_i18n::UiMessage = crate::ui_i18n::UiMessage::new(
    "git.submodule_source_changed",
    "同步后子模块 {name} 的实际连接地址发生变化，已停止获取。请检查 Git 地址重写和条件配置。",
    "The connection address for submodule {name} changed during synchronization. Fetch stopped. Check Git URL rewrites and conditional includes.",
);

// 与 libgit2 1.9.8 的 git_submodule_sync / lookup_default_remote 保持一致：
// 记录版本更新优先跟随 HEAD 的上游，分离头或没有跟踪分支时使用 origin。
fn recorded_fetch_remote(child: &Repository) -> Result<git2::Remote<'_>> {
    let upstream = child.head().and_then(|head| {
        if !head.is_branch() {
            return child.find_remote("origin");
        }
        let tracking = child.branch_upstream_name(head.name()?)?;
        let name = child.branch_remote_name(tracking.as_str()?)?;
        child.find_remote(name.as_str()?)
    });
    match upstream {
        Err(err) if matches!(err.code(), git2::ErrorCode::NotFound | git2::ErrorCode::UnbornBranch) => {
            Ok(child.find_remote("origin")?)
        }
        result => Ok(result?),
    }
}

fn submodule_remote_name(subrepo: &Repository, submodule_name: &str) -> Result<String> {
    if subrepo.find_remote("origin").is_ok() {
        return Ok("origin".to_string());
    }
    let remotes = subrepo.remotes()?;
    let names = remotes.iter().flatten().flatten().collect::<Vec<_>>();
    if names.len() == 1 {
        return Ok(names[0].to_string());
    }
    Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::CANNOT_DETERMINE_THE_REMOTE_FOR_SUBMODULE_KEEP_ORIGIN_OR_CONFIGURE_ONLY_ONE_REMOTE, &[("submodule_name", &format!("{}", submodule_name))])))
}

fn parent_current_branch(repo: &Repository) -> Option<String> {
    let head = repo.head().ok()?;
    if !head.is_branch() {
        return None;
    }
    head.shorthand().ok().map(str::to_string)
}

fn existing_remote_head_branch(subrepo: &Repository, remote_name: &str) -> Result<Option<String>> {
    let remote_head = format!("refs/remotes/{remote_name}/HEAD");
    let remote_prefix = format!("refs/remotes/{remote_name}/");
    if let Ok(head) = subrepo.find_reference(&remote_head)
        && let Ok(Some(symbolic)) = head.symbolic_target()
        && let Some(branch) = symbolic.strip_prefix(&remote_prefix)
    {
        return Ok(Some(branch.to_string()));
    }
    Ok(None)
}

fn fallback_remote_branch(subrepo: &Repository, remote_name: &str) -> Result<Option<String>> {
    for candidate in ["main", "master"] {
        if subrepo
            .find_branch(&format!("{remote_name}/{candidate}"), BranchType::Remote)
            .is_ok()
        {
            return Ok(Some(candidate.to_string()));
        }
    }

    let remote_prefix = format!("{remote_name}/");
    let mut remote_branches = Vec::new();
    for branch in subrepo.branches(Some(BranchType::Remote))? {
        let (branch, _) = branch?;
        let Some(name) = branch.name()?.map(str::to_string) else {
            continue;
        };
        let Some(short) = name.strip_prefix(&remote_prefix) else {
            continue;
        };
        if short != "HEAD" {
            remote_branches.push(short.to_string());
        }
    }
    if remote_branches.len() == 1 {
        return Ok(Some(remote_branches.remove(0)));
    }

    Ok(None)
}
