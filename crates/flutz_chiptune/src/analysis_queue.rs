//! Background loop analysis for one opened file: a single worker thread analyses queued
//! subsongs and sends each result back to the engine.
//!
//! The engine queues every subsong without a saved result when the file opens. The current
//! subsong is moved to the front; if the worker is busy with another subsong, that job is
//! cancelled and queued again right after it. Leaving a subsong never cancels its analysis.
//! Reanalyze forces a fresh analysis of one subsong; Rescan replaces the whole queue.

use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Condvar, Mutex, MutexGuard, PoisonError,
    },
    thread::{self, JoinHandle},
};

use crate::{
    analysis::{analyze_subsong_worker, AnalysisResult},
    engine::{AnalysisKey, EngineError},
    loop_state::StoredAnalysis,
    WorkerMemoryBinder,
};

#[derive(Clone)]
pub(crate) enum AnalysisJob {
    /// Full analysis from the subsong start.
    Analyze,
    /// A saved analysis whose loop-start state did not restore: fast-forward to rebuild it.
    Restore(StoredAnalysis),
}

/// A finished job; `fresh` is true for [`AnalysisJob::Analyze`], false for a saved analysis
/// restored by [`AnalysisJob::Restore`].
pub(crate) struct JobResult {
    pub key: AnalysisKey,
    pub fresh: bool,
    pub result: Result<AnalysisResult, EngineError>,
}

struct Running {
    key: AnalysisKey,
    job: AnalysisJob,
    cancelled: Arc<AtomicBool>,
}

#[derive(Default)]
struct Queue {
    pending: VecDeque<(AnalysisKey, AnalysisJob)>,
    running: Option<Running>,
    shutdown: bool,
}

type Shared = Arc<(Mutex<Queue>, Condvar)>;

fn lock(shared: &Shared) -> MutexGuard<'_, Queue> {
    shared.0.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) struct AnalysisQueue {
    shared: Shared,
    results: mpsc::Receiver<JobResult>,
    worker: Option<JoinHandle<()>>,
}

impl AnalysisQueue {
    pub(crate) fn new(bytes: Arc<[u8]>, memory: Option<WorkerMemoryBinder>) -> Self {
        let shared: Shared = Arc::default();
        let (sender, results) = mpsc::channel();
        let worker_shared = Arc::clone(&shared);
        let worker = thread::spawn(move || run_worker(&bytes, &worker_shared, &sender, memory));
        Self {
            shared,
            results,
            worker: Some(worker),
        }
    }

    /// Queues `key` behind the jobs already waiting, unless it is queued or running.
    pub(crate) fn enqueue(&self, key: AnalysisKey, job: AnalysisJob) {
        let mut queue = lock(&self.shared);
        let running = queue.running.as_ref().is_some_and(|run| run.key == key);
        if running || queue.pending.iter().any(|(queued, _)| *queued == key) {
            return;
        }
        queue.pending.push_back((key, job));
        self.shared.1.notify_one();
    }

    /// Makes `key` the next job. A different running job is cancelled and queued right after
    /// it, so its subsong is still analysed. A running restore of `key` does not satisfy a
    /// fresh [`AnalysisJob::Analyze`] request; the analysis runs after it.
    pub(crate) fn prioritize(&self, key: AnalysisKey, job: AnalysisJob) {
        let mut queue = lock(&self.shared);
        if queue.running.as_ref().is_some_and(|run| {
            run.key == key
                && (matches!(run.job, AnalysisJob::Analyze)
                    || matches!(job, AnalysisJob::Restore(_)))
                && !run.cancelled.load(Ordering::Relaxed)
        }) {
            return;
        }
        queue.pending.retain(|(queued, _)| *queued != key);
        if let Some(run) = &queue.running {
            if run.key != key
                && matches!(run.job, AnalysisJob::Analyze)
                && !run.cancelled.load(Ordering::Relaxed)
            {
                run.cancelled.store(true, Ordering::Relaxed);
                let preempted = (run.key, run.job.clone());
                queue.pending.retain(|(queued, _)| *queued != preempted.0);
                queue.pending.push_front(preempted);
            }
        }
        queue.pending.push_front((key, job));
        self.shared.1.notify_one();
    }

    /// Drops every waiting job, cancels a running analysis and queues `jobs` in order.
    pub(crate) fn replace_all(&self, jobs: impl IntoIterator<Item = (AnalysisKey, AnalysisJob)>) {
        let mut queue = lock(&self.shared);
        if let Some(run) = &queue.running {
            if matches!(run.job, AnalysisJob::Analyze) {
                run.cancelled.store(true, Ordering::Relaxed);
            }
        }
        queue.pending.clear();
        queue.pending.extend(jobs);
        self.shared.1.notify_one();
    }

    /// Jobs waiting or running.
    pub(crate) fn remaining(&self) -> usize {
        let queue = lock(&self.shared);
        queue.pending.len()
            + usize::from(
                queue
                    .running
                    .as_ref()
                    .is_some_and(|run| !run.cancelled.load(Ordering::Relaxed)),
            )
    }

    pub(crate) fn try_recv(&self) -> Option<JobResult> {
        self.results.try_recv().ok()
    }

    /// Blocks for the next result.
    pub(crate) fn recv(&self) -> Result<JobResult, EngineError> {
        self.results
            .recv()
            .map_err(|_| EngineError::AnalysisWorkerPanicked)
    }
}

impl Drop for AnalysisQueue {
    fn drop(&mut self) {
        {
            let mut queue = lock(&self.shared);
            queue.shutdown = true;
            queue.pending.clear();
            if let Some(run) = &queue.running {
                run.cancelled.store(true, Ordering::Relaxed);
            }
            self.shared.1.notify_one();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn run_worker(
    bytes: &[u8],
    shared: &Shared,
    sender: &mpsc::Sender<JobResult>,
    memory: Option<WorkerMemoryBinder>,
) {
    loop {
        let _memory = memory.as_ref().map(|bind| bind());
        let (key, job, cancelled) = {
            let mut queue = lock(shared);
            loop {
                if queue.shutdown {
                    return;
                }
                if let Some((key, job)) = queue.pending.pop_front() {
                    let cancelled = Arc::new(AtomicBool::new(false));
                    queue.running = Some(Running {
                        key,
                        job: job.clone(),
                        cancelled: Arc::clone(&cancelled),
                    });
                    break (key, job, cancelled);
                }
                queue = shared.1.wait(queue).unwrap_or_else(PoisonError::into_inner);
            }
        };
        let fresh = matches!(job, AnalysisJob::Analyze);
        let result = match &job {
            AnalysisJob::Analyze => {
                analyze_subsong_worker(bytes, key.region, key.song, key.stop_on_silence, &cancelled)
            }
            AnalysisJob::Restore(stored) => {
                crate::loop_state::restore_result(bytes, key.song, stored, &cancelled)
            }
        };
        drop(job);
        {
            let mut queue = lock(shared);
            queue.running = None;
            // A job that finished just as it was preempted was also queued again.
            if fresh && result.is_ok() {
                queue.pending.retain(|(queued, _)| *queued != key);
            }
        }
        if sender.send(JobResult { key, fresh, result }).is_err() {
            return;
        }
    }
}
