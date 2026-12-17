// SPDX-License-Identifier: MIT

use std::any::Any;
use std::panic::{self, AssertUnwindSafe};
use std::sync::{Mutex, mpsc};
use std::thread::{self, JoinHandle};

type Job<T> = Box<dyn FnOnce(&mut T) + Send>;

/// Owns a `!Send` value on a dedicated worker thread so it can be used as a `tear_host::Host::App`.
/// Panics inside closures are forwarded verbatim to the caller thread.
pub struct LocalBox<T: 'static> {
    tx: Mutex<Option<mpsc::Sender<Job<T>>>>,
    handle: Mutex<Option<JoinHandle<()>>>,
}

impl<T: 'static> LocalBox<T> {
    pub fn new<E: Send + 'static>(
        init: impl FnOnce() -> Result<T, E> + Send + 'static,
    ) -> Result<Self, E> {
        let (tx, rx) = mpsc::channel::<Job<T>>();
        let (init_tx, init_rx) =
            mpsc::sync_channel::<Result<Result<(), E>, Box<dyn Any + Send>>>(1);
        let handle = thread::spawn(move || {
            let res = panic::catch_unwind(AssertUnwindSafe(init));
            let mut value = match res {
                Ok(Ok(v)) => {
                    let _ = init_tx.send(Ok(Ok(())));
                    v
                }
                Ok(Err(e)) => {
                    let _ = init_tx.send(Ok(Err(e)));
                    return;
                }
                Err(payload) => {
                    let _ = init_tx.send(Err(payload));
                    return;
                }
            };
            while let Ok(job) = rx.recv() {
                job(&mut value);
            }
        });
        match init_rx.recv().expect("local worker exited before init") {
            Ok(Ok(())) => Ok(Self {
                tx: Mutex::new(Some(tx)),
                handle: Mutex::new(Some(handle)),
            }),
            Ok(Err(e)) => {
                let _ = handle.join();
                Err(e)
            }
            Err(payload) => {
                let _ = handle.join();
                panic::resume_unwind(payload);
            }
        }
    }

    pub fn exec<R: Send + 'static>(&self, f: impl FnOnce(&mut T) -> R + Send + 'static) -> R {
        let (reply_tx, reply_rx) = mpsc::sync_channel::<Result<R, Box<dyn Any + Send>>>(1);
        let job: Job<T> = Box::new(move |value| {
            let res = panic::catch_unwind(AssertUnwindSafe(|| f(value)));
            let _ = reply_tx.send(res);
        });
        {
            let guard = self.tx.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .as_ref()
                .expect("local worker already dropped")
                .send(job)
                .expect("local worker thread exited unexpectedly");
        }
        match reply_rx.recv().expect("local worker disconnected") {
            Ok(r) => r,
            Err(payload) => panic::resume_unwind(payload),
        }
    }
}

impl<T: 'static> Drop for LocalBox<T> {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.tx.lock() {
            let _ = guard.take();
        }
        if let Ok(mut guard) = self.handle.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
    }
}
