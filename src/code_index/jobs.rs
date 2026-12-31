//! GUI TaskExecutor 与 MCP 共用索引专用任务池，仓库任务独立排队和退避。

use crate::types::domain_ui_resources;
use rayon::{ThreadPool, ThreadPoolBuilder};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{
    Arc, Condvar, Mutex, OnceLock,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

pub fn index_task_pool() -> Arc<ThreadPool> {
    static POOL: OnceLock<Arc<ThreadPool>> = OnceLock::new();
    Arc::clone(POOL.get_or_init(|| {
        Arc::new(
            ThreadPoolBuilder::new()
                .num_threads(2)
                .thread_name(|index| format!("khaslana-index-{index}"))
                .build()
                .expect("无法创建索引任务池"),
        )
    }))
}

/// 多仓库共用计算池，避免每个仓库各自创建一组 CPU 工作线程。
pub(super) fn compute_pool() -> &'static ThreadPool {
    static POOL: OnceLock<ThreadPool> = OnceLock::new();
    POOL.get_or_init(|| ThreadPoolBuilder::new()
        .num_threads(worker_count())
        .thread_name(|index| format!("khaslana-index-compute-{index}"))
        .build().expect("无法创建索引计算池"))
}

pub(super) fn worker_count() -> usize {
    // 每个解析器可能持有语法树和缓冲；按解析内存预算限制高核心机器的并发。
    std::thread::available_parallelism().map_or(2, |count| count.get())
        .saturating_sub(1).clamp(1, 32)
}

/// GUI、MCP 和提交快照按数据库身份互斥，不阻塞其他仓库。
pub(crate) fn database_lock(path: &std::path::Path) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, std::sync::Weak<Mutex<()>>>>> = OnceLock::new();
    let absolute = std::fs::canonicalize(path).unwrap_or_else(|_| {
        let parent = path.parent().and_then(|parent| std::fs::canonicalize(parent).ok());
        parent.map_or_else(|| path.to_path_buf(), |parent| parent.join(path.file_name().unwrap_or_default()))
    });
    let key = absolute.to_string_lossy().replace('\\', "/");
    #[cfg(windows)]
    let key = key.to_lowercase();
    let mut locks = LOCKS.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap_or_else(|error| error.into_inner());
    locks.retain(|_, lock| lock.strong_count() > 0);
    if let Some(lock) = locks.get(&key).and_then(std::sync::Weak::upgrade) { return lock; }
    let lock = Arc::new(Mutex::new(()));
    locks.insert(key, Arc::downgrade(&lock));
    lock
}

/// 独立 MCP 进程与 GUI 共用系统文件锁；锁文件保留，句柄关闭或进程退出即解锁。
/// 不能锁数据库本身：旧 schema 重建会替换数据库文件，导致锁身份分裂。
pub(crate) fn database_process_lock(path: &std::path::Path) -> crate::types::Result<std::fs::File> {
    let absolute = std::fs::canonicalize(path).unwrap_or_else(|_| {
        let parent = path.parent().and_then(|parent| std::fs::canonicalize(parent).ok());
        parent.map_or_else(|| path.to_path_buf(), |parent| parent.join(path.file_name().unwrap_or_default()))
    });
    let mut name = absolute.file_name().unwrap_or_default().to_os_string();
    name.push(".lock");
    let file = std::fs::File::options().read(true).write(true).create(true).truncate(false)
        .open(absolute.with_file_name(name)).map_err(|error| crate::types::GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::FAILED_TO_OPEN_THE_INDEX_WRITE_LOCK, &[("error", &format!("{}", error))])))?;
    file.try_lock().map_err(|error| match error {
        std::fs::TryLockError::WouldBlock => crate::types::GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THIS_REPOSITORY_IS_BEING_INDEXED_BY_ANOTHER_PROCESS_RETRY_LATER, &[])),
        std::fs::TryLockError::Error(error) => crate::types::GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::FAILED_TO_ACQUIRE_THE_INDEX_WRITE_LOCK, &[("error", &format!("{}", error))])),
    })?;
    Ok(file)
}

// 仓库锁位于可清理的目标库目录之外。完整规范路径决定锁身份，短目录键只用于找库。
use std::path::{Path, PathBuf};
use std::fs::{self, File};
use crate::types::Result as IndexResult;
use super::{IndexProgress, reuse};

fn repository_lock_path(data: &Path, root: &Path) -> IndexResult<PathBuf> {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(reuse::identity(root)?.as_bytes());
    let key: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    Ok(data.join("code-index-locks").join(format!("{key}.lock")))
}

pub(super) fn locked(path: &Path) -> IndexResult<bool> {
    if !reuse::regular(path, false)? { return Ok(false); }
    match File::open(path)?.try_lock_shared() {
        Ok(()) => Ok(false),
        Err(fs::TryLockError::WouldBlock) => Ok(true),
        Err(fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

pub(super) fn building(data: &Path, root: &Path) -> IndexResult<bool> {
    let path = repository_lock_path(data, root)?;
    if !reuse::regular(path.parent().unwrap(), true)? { return Ok(false); }
    locked(&path)
}

#[derive(Default)]
struct Broadcast {
    last: Mutex<(u64, Option<IndexProgress>)>,
}

fn broadcast(path: &Path) -> Arc<Broadcast> {
    static ACTIVE: OnceLock<Mutex<HashMap<PathBuf, std::sync::Weak<Broadcast>>>> = OnceLock::new();
    let mut active = ACTIVE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    active.retain(|_, channel| channel.strong_count() > 0);
    if let Some(channel) = active.get(path).and_then(std::sync::Weak::upgrade) { return channel; }
    let channel = Arc::new(Broadcast::default());
    active.insert(path.into(), Arc::downgrade(&channel));
    channel
}

pub(super) struct RepositoryLease {
    _writer: File,
    channel: Arc<Broadcast>,
    subscriptions: PathBuf,
}

impl RepositoryLease {
    pub fn publish(&self, progress: &IndexProgress) {
        let mut state = self.channel.last.lock().unwrap_or_else(|e| e.into_inner());
        state.0 += 1;
        state.1 = Some(progress.clone());
    }

    // 其他进程的等待者也持有目标订阅锁。进程退出时自动解除，不遗留虚假计数。
    pub fn subscribed(&self) -> bool {
        File::options().read(true).write(true).open(&self.subscriptions)
            .is_ok_and(|file| matches!(file.try_lock(), Err(fs::TryLockError::WouldBlock)))
    }
}

fn lock_file(path: &Path) -> IndexResult<File> {
    reuse::regular(path, false)?;
    Ok(File::options().read(true).write(true).create(true).truncate(false).open(path)?)
}

pub(super) fn wait_turn() {
    // 在 Rayon 调用方协助运行排队工作，等待期间不占用计算池或持有 SQLite 事务。
    if !matches!(rayon::yield_now(), Some(rayon::Yield::Executed)) {
        std::thread::park_timeout(Duration::from_millis(15));
    }
}

pub(super) fn repository_lock(
    data: &Path, root: &Path, target: &str, cancel: &AtomicBool,
    progress: &mut (dyn FnMut(IndexProgress) + Send), wait: bool,
) -> IndexResult<Option<RepositoryLease>> {
    let path = repository_lock_path(data, root)?;
    let parent = path.parent().unwrap();
    if !reuse::regular(parent, true)? { fs::create_dir_all(parent)?; }
    let file = lock_file(&path)?;
    let subscriptions = path.with_extension(format!("{target}.readers"));
    let channel = broadcast(&subscriptions);
    let mut reader = None;
    let mut seen = 0;
    while !cancel.load(Ordering::Relaxed) {
        match file.try_lock() {
            Ok(()) => {
                *channel.last.lock().unwrap_or_else(|e| e.into_inner()) = (0, None);
                return Ok(Some(RepositoryLease { _writer: file, subscriptions, channel }));
            }
            Err(fs::TryLockError::Error(error)) => return Err(error.into()),
            Err(fs::TryLockError::WouldBlock) if !wait => return Err(reuse::failure(
                domain_ui_resources::THIS_REPOSITORY_IS_BEING_INDEXED_BY_ANOTHER_PROCESS_RETRY_LATER)),
            Err(fs::TryLockError::WouldBlock) => {}
        }
        if reader.is_none() {
            let listener = lock_file(&subscriptions)?;
            match listener.try_lock_shared() {
                Ok(()) => reader = Some(listener),
                Err(fs::TryLockError::Error(error)) => return Err(error.into()),
                Err(fs::TryLockError::WouldBlock) => {}
            }
        }
        let (sequence, last) = channel.last.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if sequence != seen && let Some(event) = last { progress(event); }
        seen = sequence;
        wait_turn();
    }
    Ok(None)
}

/// 只删除本仓库的工作区索引，锁本身保留，不能递归删除未知文件或快照。
pub fn remove_workspace_index(repo_path: &Path, db_path: &Path) -> IndexResult<()> {
    let data = reuse::data_dir(db_path, repo_path)?.ok_or_else(|| reuse::failure(reuse::MISMATCH))?;
    let parent = db_path.parent().unwrap();
    if !reuse::regular(parent.parent().unwrap(), true)? || !reuse::regular(parent, true)?
        || !reuse::regular(db_path, false)? { return Ok(()); }
    let _lease = repository_lock(&data, repo_path, "workspace", &AtomicBool::new(false), &mut |_| {}, false)?;
    let lock = database_lock(db_path);
    let _thread = lock.try_lock().map_err(|_| reuse::failure(
        domain_ui_resources::THIS_REPOSITORY_IS_BEING_INDEXED_WAIT_FOR_THE_CURRENT_TASK_TO_FINISH))?;
    let _writer = database_process_lock(db_path)?;
    if let Some(store) = reuse::read_store(db_path)? {
        let name: String = store.conn.query_row("SELECT value FROM meta WHERE key='repo_path'", [], |r| r.get(0))
            .map_err(reuse::database_error)?;
        if reuse::identity(Path::new(&name))? != reuse::identity(repo_path)? { return Err(reuse::failure(reuse::MISMATCH)); }
    }
    for name in ["index.db", "index.db-wal", "index.db-shm", "index.db-journal"] {
        let path = parent.join(name);
        if reuse::regular(&path, false)? { fs::remove_file(path)?; }
    }
    Ok(())
}

#[derive(Default)]
struct JobState {
    active: bool,
    running: bool,
    retry_at: Option<Instant>,
    failures: u32,
    last_error: Option<String>,
    cancel: Arc<AtomicBool>,
}

#[derive(Clone, Default)]
pub(super) struct IndexCoordinator {
    states: Arc<(Mutex<HashMap<String, JobState>>, Condvar)>,
    stopped: Arc<AtomicBool>,
}

impl IndexCoordinator {
    pub fn schedule<F>(&self, key: String, force: bool, task: F) -> bool
    where
        F: FnOnce(Arc<AtomicBool>) -> std::result::Result<(), String> + Send + 'static,
    {
        if self.stopped.load(Ordering::Relaxed) {
            return false;
        }
        let cancel = {
            let mut states = self.states.0.lock().unwrap_or_else(|e| e.into_inner());
            if self.stopped.load(Ordering::Relaxed) {
                return false;
            }
            let state = states.entry(key.clone()).or_default();
            if state.active || (!force && state.retry_at.is_some_and(|time| time > Instant::now()))
            {
                return false;
            }
            state.active = true;
            state.running = false;
            state.cancel = Arc::new(AtomicBool::new(false));
            Arc::clone(&state.cancel)
        };
        let coordinator = self.clone();
        index_task_pool().spawn(move || {
            if let Some(state) = coordinator
                .states
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_mut(&key)
            {
                state.running = true;
            }
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if cancel.load(Ordering::Relaxed) || coordinator.stopped.load(Ordering::Relaxed) {
                    return Err(crate::ui_i18n::text(domain_ui_resources::INDEXING_TASK_CANCELLED).into());
                }
                task(cancel)
            }))
            .unwrap_or_else(|payload| {
                Err(payload
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| {
                        payload
                            .downcast_ref::<&str>()
                            .map(|message| message.to_string())
                    })
                    .unwrap_or_else(|| crate::ui_i18n::text(domain_ui_resources::INDEXING_TASK_TERMINATED_UNEXPECTEDLY).into()))
            });
            let mut states = coordinator
                .states
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(state) = states.get_mut(&key) {
                state.active = false;
                state.running = false;
                match result {
                    Ok(()) => {
                        state.failures = 0;
                        state.last_error = None;
                        state.retry_at = Some(Instant::now() + Duration::from_secs(2));
                    }
                    Err(error) => {
                        state.failures = state.failures.saturating_add(1);
                        state.last_error = Some(error);
                        state.retry_at =
                            Some(Instant::now() + Duration::from_secs(1 << state.failures.min(5)));
                    }
                }
            }
            coordinator.states.1.notify_all();
        });
        true
    }

    #[cfg(test)]
    pub fn wait(&self, key: &str) {
        let states = self.states.0.lock().unwrap_or_else(|e| e.into_inner());
        drop(
            self.states
                .1
                .wait_while(states, |states| {
                    states.get(key).is_some_and(|state| state.active)
                })
                .unwrap_or_else(|e| e.into_inner()),
        );
    }

    pub fn wait_timeout(&self, key: &str, timeout: Duration) -> bool {
        let states = self.states.0.lock().unwrap_or_else(|e| e.into_inner());
        let (states, _) = self.states.1.wait_timeout_while(states, timeout,
            |states| states.get(key).is_some_and(|state| state.active))
            .unwrap_or_else(|e| e.into_inner());
        !states.get(key).is_some_and(|state| state.active)
    }

    pub fn status(&self, key: &str) -> Value {
        let states = self.states.0.lock().unwrap_or_else(|e| e.into_inner());
        match states.get(key) {
            Some(state) => {
                json!({ "active": state.active, "phase": if state.running { "running" } else if state.active { "queued" } else { "idle" },
                "failures": state.failures, "last_error": state.last_error,
                "retry_after_ms": state.retry_at.map(|time| time.saturating_duration_since(Instant::now()).as_millis() as u64).unwrap_or(0) })
            }
            None => json!({ "active": false, "phase": "idle", "failures": 0, "retry_after_ms": 0 }),
        }
    }

    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
        for state in self
            .states
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
        {
            state.cancel.store(true, Ordering::Relaxed);
        }
    }

    #[cfg(test)]
    pub(super) fn expire_delay(&self, key: &str) {
        if let Some(state) = self
            .states
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get_mut(key)
        {
            state.retry_at = None;
        }
    }
}

#[cfg(test)]
#[path = "../tests/code_index_process_lock.rs"]
mod process_lock_tests;
