use khaslana::types::domain_ui_resources;
use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use rayon::{ThreadPool, ThreadPoolBuilder};

use crate::UiEvent;

#[derive(Clone)]
pub(crate) struct TaskExecutor {
    short_pool: Arc<ThreadPool>,
    long_pool: Arc<ThreadPool>,
    ai_pool: Arc<ThreadPool>,
    wiki_pool: Arc<ThreadPool>,
    index_pool: Arc<ThreadPool>,
    external_pool: Arc<ThreadPool>,
    remote_pool: Arc<ThreadPool>,
    event_tx: async_channel::Sender<UiEvent>,
}

impl TaskExecutor {
    pub(crate) fn new(event_tx: async_channel::Sender<UiEvent>) -> Self {
        let short_threads = std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(4)
            .clamp(2, 4);
        let long_threads = 2;
        // AI 评审 agent 走独立线程池：单任务可达分钟级（120 轮流式 + 重试），
        // 且允许并发。若复用 long 池（2 线程），两个评审就会把
        // fetch/push/clone 等网络 Git 操作饿死在队列里。池大小直接引用
        // 并发上限常量，避免两处硬编码脱钩（只改其一会让任务在队列里排队）。
        let ai_threads = crate::MAX_CONCURRENT_AI_REVIEWS;
        // 代码索引同理：全量索引可达分钟级 CPU 密集，独占单线程串行化
        // （提取阶段内部再用 scoped threads 并行，不占其他池）。
        Self {
            short_pool: Arc::new(build_pool("khaslana-short", short_threads)),
            long_pool: Arc::new(build_pool("khaslana-long", long_threads)),
            ai_pool: Arc::new(build_pool("khaslana-ai", ai_threads)),
            // Code Wiki 使用独立 1 线程池：绝不与 AI 评审抢占并发槽位，同时天然串行限流。
            wiki_pool: Arc::new(build_pool("khaslana-wiki", 1)),
            index_pool: khaslana::code_index::index_task_pool(),
            external_pool: Arc::new(build_pool("khaslana-external", 2)),
            remote_pool: Arc::new(build_pool("klado-ssh", 2)),
            event_tx,
        }
    }

    pub(crate) fn spawn<F>(&self, kind: TaskKind, task: F)
    where
        F: FnOnce() + Send + 'static,
    {
        // rayon 会捕获并吞掉任务 panic：既不回发任何 UiEvent，也不复位 busy/
        // 加载标志，对应 tab 的状态机会永久卡死。这里统一包一层 catch_unwind，
        // panic 时向 UI 发事件兜底复位并提示。
        let tx = self.event_tx.clone();
        let wrapped = move || {
            // 主机信任身份属于本次实际运行的任务；结束和 panic 都使排队弹窗失效。
            let _host_trust_scope = khaslana::ssh_host_trust::HostTrustOperationScope::enter(None);
            if let Err(payload) = catch_unwind(AssertUnwindSafe(task)) {
                let message = panic_message(payload);
                tracing::error!(target: "khaslana::tasks", "后台任务 panic：{message}");
                // try_send：rayon 池线程不能阻塞等待异步 send。
                let _ = tx.try_send(UiEvent::BackgroundTaskPanicked { message });
            }
        };
        match kind {
            TaskKind::Short => self.short_pool.spawn(wrapped),
            TaskKind::Long => self.long_pool.spawn(wrapped),
            TaskKind::Ai => self.ai_pool.spawn(wrapped),
            TaskKind::Wiki => self.wiki_pool.spawn(wrapped),
            TaskKind::Index => self.index_pool.spawn(wrapped),
            TaskKind::External => self.external_pool.spawn(wrapped),
            TaskKind::Remote => self.remote_pool.spawn(wrapped),
        }
    }
}

/// 从 catch_unwind 的 payload 提取可读的 panic 信息。
/// `pub(crate)`：ai_view 的评审任务第二层兜底复用同一提取逻辑。
pub(crate) fn panic_message(payload: Box<dyn Any + Send>) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        khaslana::ui_i18n::text(domain_ui_resources::UNKNOWN_REASON).to_string()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TaskKind {
    Short,
    Long,
    /// 分钟级 AI agent 任务（评审循环），独占 ai 池，不与网络 Git 操作抢线程。
    Ai,
    /// Code Wiki 后台生成队列：独立单线程串行执行，不与 AI 评审争抢线程池。
    Wiki,
    /// 代码索引构建：CPU 密集可达分钟级，独占单线程串行化
    /// （同仓库互斥由 UI 层守卫；提取阶段内部 scoped threads 并行）。
    Index,
    /// MCP/JS 可能持续几十秒，不占用网络 Git 的 long 池。
    External,
    /// SSH 握手、主机确认及设备端 Git 等待不能占用本机 Git 的短任务池。
    Remote,
}

fn build_pool(name: &'static str, threads: usize) -> ThreadPool {
    ThreadPoolBuilder::new()
        .num_threads(threads)
        .thread_name(move |index| format!("{name}-{index}"))
        .build()
        .expect("failed to build Khaslana task pool")
}

#[cfg(test)]
#[path = "tests/tasks.rs"]
mod tests;
