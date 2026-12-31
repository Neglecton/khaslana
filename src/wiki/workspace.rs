//! Wiki 的读取基准。提交、索引及其使用期一起传递，标脏报告不能单独替换快照的提交。

use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::AtomicBool};

use super::agent::ensure_commit_snapshot_with_progress;
use super::cluster::build_cluster_graph;
use super::staleness::{compute_repo_staleness, resolve_current_head};
use super::store::WikiStore;
use super::project_tree::ProjectTree;
use super::symbol_lens::{FileSymbolGroup, list_project_symbols};
use super::{RepoClusterGraph, RepoStalenessReport, WikiPageRecord, WikiStateRecord, wiki_error};
use crate::code_index::{
    CommitSnapshotGuard, IndexProgress, commit_index_path, guard_commit_snapshot,
};
use crate::types::{Result, domain_ui_resources};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WikiHead {
    pub branch: String,
    pub oid: String,
    pub paused: bool,
}

impl WikiHead {
    pub fn read(repo_path: &Path) -> Result<Self> {
        let (branch, oid, paused) = resolve_current_head(repo_path)?;
        Ok(Self {
            branch,
            oid,
            paused,
        })
    }

    /// 排队期间可能发生切分支、同分支提交、变基，禁止把新源码用于此前确认的任务。
    pub fn verify(&self, repo_path: &Path) -> Result<()> {
        if self.paused || *self != Self::read(repo_path)? {
            return Err(workspace_changed());
        }
        Ok(())
    }
}

pub fn workspace_changed() -> crate::types::GitError {
    wiki_error(domain_ui_resources::WIKI_WORKSPACE_CHANGED, &[])
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WikiRevision {
    pub head: WikiHead,
    pub data_version: Option<u64>,
}

impl WikiRevision {
    pub fn read(repo_path: &Path, store: Option<&WikiStore>) -> Result<Self> {
        Ok(Self {
            head: WikiHead::read(repo_path)?,
            data_version: store.map(WikiStore::data_version).transpose()?,
        })
    }

    /// 写锁内核对库版本，避免已排队的重写覆盖另一实例刚同步或重建的大纲。
    pub fn verify(&self, repo_path: &Path, store: Option<&WikiStore>) -> Result<()> {
        self.head.verify(repo_path)?;
        if self.data_version != store.map(WikiStore::data_version).transpose()? {
            return Err(workspace_changed());
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct WikiSnapshot {
    pub commit_oid: String,
    pub db_path: PathBuf,
    pub generation: String,
    _guard: Arc<CommitSnapshotGuard>,
}

impl WikiSnapshot {
    pub fn is_current(&self) -> Result<bool> {
        Ok(crate::code_index::index_generation(&self.db_path)?.as_ref() == Some(&self.generation))
    }

    /// 已获准的读取不能因为 GC 或坏库静默升级为全量建库。
    pub fn existing(data_dir: &Path, repo_path: &Path, commit_oid: &str) -> Result<Self> {
        let (db_path, guard) = crate::code_index::existing_commit_snapshot(data_dir, repo_path, commit_oid)
            .ok_or_else(workspace_changed)?;
        // existing_commit_snapshot 已在使用锁内按 Ready 同一条件核对目标树和解析元数据。
        let generation = crate::code_index::index_generation(&db_path)?.ok_or_else(workspace_changed)?;
        Ok(Self { commit_oid: commit_oid.into(), db_path, generation, _guard: Arc::new(guard) })
    }

    pub fn prepare(
        data_dir: &Path,
        repo_path: &Path,
        commit_oid: &str,
        cancelled: &AtomicBool,
        queued: impl FnMut(usize),
        progress: impl FnMut(IndexProgress) + Send,
    ) -> Result<Option<Self>> {
        let path = commit_index_path(data_dir, repo_path, commit_oid)?;
        let guard = guard_commit_snapshot(&path)?;
        let db = ensure_commit_snapshot_with_progress(
            data_dir, repo_path, commit_oid, cancelled, queued, progress,
        )?;
        let Some(db_path) = db else { return Ok(None) };
        let generation = crate::code_index::index_generation(&db_path)?.ok_or_else(workspace_changed)?;
        Ok(Some(Self {
            generation,
            commit_oid: commit_oid.to_owned(),
            db_path,
            _guard: Arc::new(guard),
        }))
    }
}

#[derive(Clone, Debug)]
pub struct WikiWorkspace {
    pub catalog: super::catalog::WikiCatalog,
    pub plan_config: super::planning::PlanConfig,
    pub revision: WikiRevision,
    pub snapshot: Option<WikiSnapshot>,
    pub state: Option<WikiStateRecord>,
    pub cluster_graph: RepoClusterGraph,
    pub pages: Vec<WikiPageRecord>,
    pub symbol_tree: Vec<FileSymbolGroup>,
    pub project: Arc<ProjectTree>,
    pub project_preferences: Option<String>,
    pub has_symbol_notes: bool,
    pub report: RepoStalenessReport,
}

/// 调用方持有仓库写锁。没有大纲时也要保存仓库身份与语言。
pub fn ensure_symbol_wiki(
    store: &WikiStore,
    repo_path: &Path,
    head: &WikiHead,
    output: crate::language::Language,
    model: &str,
) -> Result<WikiStateRecord> {
    if let Some(state) = store.load_state()? { return Ok(state); }
    let state = WikiStateRecord {
        repo_path: repo_path.to_string_lossy().into_owned(),
        branch_name: head.branch.clone(),
        outline_commit_oid: head.oid.clone(),
        language: output.kit_locale().to_string(),
        model: model.to_owned(),
        updated_at_millis: super::now_unix_millis(),
        ..Default::default()
    };
    store.save_state(&state)?;
    Ok(state)
}

pub fn sync_branch(data_dir: &Path, repo_path: &Path, revision: &WikiRevision) -> Result<()> {
    let _lock =
        super::store::acquire_wiki_process_lock(&super::store::wiki_db_path(data_dir, repo_path))?;
    let store = WikiStore::open_if_exists(data_dir, repo_path)?.ok_or_else(workspace_changed)?;
    revision.verify(repo_path, Some(&store))?;
    let mut state = store.load_state()?.ok_or_else(workspace_changed)?;
    let head = &revision.head;
    let snapshot = WikiSnapshot::existing(data_dir, repo_path, &head.oid)?;
    let graph = build_cluster_graph(
        repo_path,
        &head.oid,
        Some(snapshot.db_path.as_path()),
    )?;
    head.verify(repo_path)?;
    state.branch_name = head.branch.clone();
    state.cluster_json = serde_json::to_string(&graph)
        .map_err(|err| crate::types::GitError::Message(err.to_string()))?;
    state.updated_at_millis = super::now_unix_millis();
    store.save_state(&state)
}

pub fn load_wiki_workspace_data(
    repo_path: &Path,
    data_dir: Option<&Path>,
    has_active_job: bool,
    on_progress: impl FnMut(IndexProgress) + Send,
) -> Result<WikiWorkspace> {
    let head = WikiHead::read(repo_path)?;
    let data_dir =
        data_dir.ok_or_else(|| wiki_error(domain_ui_resources::WIKI_DATA_DIR_UNAVAILABLE, &[]))?;
    let snapshot = WikiSnapshot::prepare(
        data_dir,
        repo_path,
        &head.oid,
        &AtomicBool::new(false),
        |_| {},
        on_progress,
    )?;
    assemble_workspace(repo_path, data_dir, has_active_job, head, snapshot)
}

/// UI 后台刷新只读就绪快照。入口负责异步探测、确认及构建。
pub fn load_existing_workspace(repo_path: &Path, data_dir: &Path, has_active_job: bool,
    head: WikiHead, snapshot: WikiSnapshot) -> Result<WikiWorkspace> {
    if head.oid != snapshot.commit_oid || head != WikiHead::read(repo_path)? { return Err(workspace_changed()); }
    assemble_workspace(repo_path, data_dir, has_active_job, head, Some(snapshot))
}

fn assemble_workspace(repo_path: &Path, data_dir: &Path, has_active_job: bool,
    head: WikiHead, snapshot: Option<WikiSnapshot>) -> Result<WikiWorkspace> {
    let db = snapshot.as_ref().map(|s| s.db_path.as_path());
    let mut store = WikiStore::open_if_exists(data_dir, repo_path)?;
    if let Some(s) = &mut store {
        s.recover_interrupted_generating(has_active_job)?;
    }
    let revision = WikiRevision {
        head,
        data_version: store.as_ref().map(WikiStore::data_version).transpose()?,
    };
    let state = store
        .as_ref()
        .map(WikiStore::load_state)
        .transpose()?
        .flatten();
    let pages = store
        .as_ref()
        .map(WikiStore::load_pages)
        .transpose()?
        .unwrap_or_default();
    let cluster_graph = match state
        .as_ref()
        .and_then(|st| serde_json::from_str::<RepoClusterGraph>(&st.cluster_json).ok())
        .filter(|g| g.commit_oid == revision.head.oid && !g.clusters.is_empty())
    {
        Some(graph) => graph,
        None => build_cluster_graph(repo_path, &revision.head.oid, db)?,
    };
    let mut symbol_tree = db
        .map(|db| list_project_symbols(db, store.as_ref()))
        .transpose()?
        .unwrap_or_default();
    // 笔记可能来自已删除的文件，或当前快照已降级，清除和导出入口仍应可用。
    let has_symbol_notes = if symbol_tree
        .iter()
        .any(|group| group.symbols.iter().any(|s| s.has_ai_note))
    {
        true
    } else if let Some(store) = &store {
        !store.list_ready_symbol_note_names()?.is_empty()
    } else {
        false
    };
    let catalog = store.as_ref().map(WikiStore::load_catalog).transpose()?.unwrap_or_default();
    let deps = store.as_ref().map(WikiStore::load_all_deps).transpose()?.unwrap_or_default();
    let project = Arc::new(ProjectTree::load(
        repo_path, &revision.head.oid, db, &mut symbol_tree, &pages, &deps, &catalog.review_required,
    )?);
    let report = if let (Some(_), Some(state)) = (&store, &state) {
        compute_repo_staleness(repo_path, data_dir, state, &pages, &deps)?
    } else {
        RepoStalenessReport::default()
    };
    if WikiHead::read(repo_path)? != revision.head || !snapshot.as_ref().map(WikiSnapshot::is_current).transpose()?.unwrap_or(true) {
        return Err(workspace_changed());
    }
    let config_json = store.as_ref().map(WikiStore::load_plan_config).transpose()?.flatten();
    let plan_config = config_json.as_deref().filter(|s| !s.is_empty()).or_else(||
        (!catalog.config_json.is_empty()).then_some(catalog.config_json.as_str()))
        .map(serde_json::from_str).transpose().map_err(|_| workspace_changed())?.unwrap_or_default();
    if revision.data_version != store.as_ref().map(WikiStore::data_version).transpose()? {
        return Err(workspace_changed());
    }
    Ok(WikiWorkspace {
        catalog,
        plan_config,
        revision,
        snapshot,
        state,
        cluster_graph,
        pages,
        symbol_tree,
        project,
        project_preferences: None,
        has_symbol_notes,
        report,
    })
}
