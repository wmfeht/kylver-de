// SPDX-License-Identifier: MIT

//! Bounded synchronous bridge to async service operations.

use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::thread;
use std::time::Duration;

use kylver_luau::{HostError, HostResult};

use super::{DEFAULT_BRIDGE_OP_TIMEOUT, LOG_TARGET, RealHostBridge};

impl RealHostBridge {
    pub(super) fn try_block_on<F>(&self, fut: F) -> HostResult<F::Output>
    where
        F: Future + Send,
        F::Output: Send,
    {
        self.try_block_on_timeout(DEFAULT_BRIDGE_OP_TIMEOUT, "host_op", fut)
    }

    pub(super) fn try_block_on_timeout<F>(
        &self,
        timeout: Duration,
        op_name: &str,
        fut: F,
    ) -> HostResult<F::Output>
    where
        F: Future + Send,
        F::Output: Send,
    {
        let handle = self.hub.runtime_handle();
        let outcome = if tokio::runtime::Handle::try_current().is_ok() {
            thread::scope(|scope| {
                scope
                    .spawn(move || {
                        catch_unwind(AssertUnwindSafe(|| {
                            handle.block_on(async move { tokio::time::timeout(timeout, fut).await })
                        }))
                    })
                    .join()
                    .unwrap_or_else(Err)
            })
        } else {
            catch_unwind(AssertUnwindSafe(|| {
                handle.block_on(async move { tokio::time::timeout(timeout, fut).await })
            }))
        };
        match outcome {
            Ok(Ok(val)) => Ok(val),
            Ok(Err(_elapsed)) => {
                tracing::warn!(target: LOG_TARGET,
                    operation = op_name,
                    timeout_ms = timeout.as_millis(),
                    "synchronous host bridge operation timed out"
                );
                Err(HostError::OperationFailed(format!(
                    "{op_name} timed out after {}ms",
                    timeout.as_millis()
                )))
            }
            Err(payload) => {
                let detail = panic_payload_message(payload.as_ref());
                tracing::error!(target: LOG_TARGET,
                    operation = op_name,
                    panic = %detail,
                    "isolated panic inside async host bridge operation"
                );
                Err(HostError::OperationFailed(format!(
                    "host operation panicked: {detail}"
                )))
            }
        }
    }
}

pub(super) fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(msg) = payload.downcast_ref::<&str>() {
        (*msg).to_owned()
    } else if let Some(msg) = payload.downcast_ref::<String>() {
        msg.clone()
    } else {
        "unknown panic payload".to_owned()
    }
}
