// SPDX-License-Identifier: MIT

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use kylver_services::launcher::{
    DisplayRow, LauncherProviderDiagnostics, LauncherSnapshot, ProviderRegistry, SearchContext,
    SearchFeatures,
};
use kylver_shell_core::{ShellAction, ShellDispatcher};

pub type SharedPendingRegistry = Arc<Mutex<Option<ProviderRegistry>>>;

pub(crate) struct AsyncSearchJob {
    pub(crate) registry: Arc<ProviderRegistry>,
    pub(crate) registry_generation: u64,
    pub(crate) query_generation: u64,
    pub(crate) snapshot: Arc<LauncherSnapshot>,
    pub(crate) scope: String,
    pub(crate) query: String,
    pub(crate) features: SearchFeatures,
    pub(crate) now_unix: u64,
    pub(crate) dispatcher: Option<ShellDispatcher>,
}

pub(crate) struct AsyncSearchResult {
    pub(crate) registry_generation: u64,
    pub(crate) query_generation: u64,
    pub(crate) query: String,
    pub(crate) rows: Vec<DisplayRow>,
    pub(crate) diagnostics: LauncherProviderDiagnostics,
}

struct WorkerSlot {
    pending: Option<AsyncSearchJob>,
    stop: bool,
}

pub(crate) struct AsyncSearchWorker {
    slot: Arc<(Mutex<WorkerSlot>, Condvar)>,
    rx: Receiver<AsyncSearchResult>,
    thread: Option<JoinHandle<()>>,
}

impl AsyncSearchWorker {
    pub(crate) fn spawn() -> Option<Self> {
        let slot = Arc::new((
            Mutex::new(WorkerSlot {
                pending: None,
                stop: false,
            }),
            Condvar::new(),
        ));
        let (tx, rx) = mpsc::channel();
        let slot_bg = Arc::clone(&slot);
        let thread = thread::Builder::new()
            .name("kylver-search".to_owned())
            .spawn(move || worker_loop(&slot_bg, &tx))
            .ok()?;
        Some(Self {
            slot,
            rx,
            thread: Some(thread),
        })
    }

    pub(crate) fn submit(&self, job: AsyncSearchJob) {
        let (mutex, cvar) = &*self.slot;
        let mut guard = mutex
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.pending = Some(job);
        cvar.notify_one();
    }

    pub(crate) fn drain_latest(&self) -> Option<AsyncSearchResult> {
        let mut latest = None;
        while let Ok(res) = self.rx.try_recv() {
            latest = Some(res);
        }
        latest
    }
}

impl Drop for AsyncSearchWorker {
    fn drop(&mut self) {
        let (mutex, cvar) = &*self.slot;
        {
            let mut guard = mutex
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.stop = true;
            guard.pending = None;
            cvar.notify_all();
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn worker_loop(slot: &(Mutex<WorkerSlot>, Condvar), tx: &Sender<AsyncSearchResult>) {
    let (mutex, cvar) = slot;
    loop {
        let job = {
            let mut guard = mutex
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            while guard.pending.is_none() && !guard.stop {
                guard = cvar
                    .wait(guard)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            if guard.stop {
                return;
            }
            guard.pending.take()
        };
        let Some(job) = job else {
            continue;
        };
        let ctx = SearchContext::new(&job.snapshot, &job.scope, &job.query, job.features)
            .with_snapshot_arc(Arc::clone(&job.snapshot))
            .with_now(job.now_unix)
            .with_generation(job.query_generation);
        let (rows, diagnostics) = job.registry.search_with_diagnostics(&ctx);
        let res = AsyncSearchResult {
            registry_generation: job.registry_generation,
            query_generation: job.query_generation,
            query: job.query,
            rows,
            diagnostics,
        };
        if tx.send(res).is_err() {
            return;
        }
        if let Some(dispatcher) = job.dispatcher {
            dispatcher.dispatch(ShellAction::RequestRedraw);
        }
    }
}
