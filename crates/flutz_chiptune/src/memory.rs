use std::sync::Arc;

/// Enters a host-owned allocator scope on a worker. The returned guard is dropped on the
/// same worker after the job's machine and temporary data, including cancellation/error paths.
pub type WorkerMemoryBinder = Arc<dyn Fn() -> Box<dyn Send> + Send + Sync>;

/// Optional host allocator integration. With no hooks the engine uses the process allocator
/// normally; it never depends on a particular allocator or the player's memory runtime.
#[derive(Clone, Default)]
pub struct ChiptuneMemoryHooks {
    pub analysis: Option<WorkerMemoryBinder>,
    pub seek: Option<WorkerMemoryBinder>,
}
