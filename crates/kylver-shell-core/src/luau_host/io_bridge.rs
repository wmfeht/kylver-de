// SPDX-License-Identifier: MIT

//! Offline policy and bounded service translation for process and HTTP requests.

use std::time::Duration;

use kylver_luau::{
    HostError, HostResult, HttpRequest, HttpResponse, ProcessRunOutput, ProcessRunRequest,
    ProcessSpawnRequest,
};
use kylver_services::io_host;
use kylver_services::io_host::{HttpHostRequest, ProcessRunSpec, ProcessSpawnSpec};

use super::{DEFAULT_BRIDGE_OP_TIMEOUT, RealHostBridge, service_err_to_host};

const MAX_WIDGET_PROCESS_TIMEOUT_MS: u64 = 15_000;
const PROCESS_REAP_GRACE_MS: u64 = 750;
const MIN_WIDGET_HTTP_TIMEOUT_MS: u64 = 100;
const MAX_WIDGET_HTTP_TIMEOUT_MS: u64 = 15_000;
const HTTP_TIMEOUT_GRACE_MS: u64 = 500;

fn clamped_process_timeout_ms(requested: Option<u64>) -> u64 {
    requested
        .unwrap_or(io_host::DEFAULT_PROCESS_TIMEOUT_MS)
        .clamp(1, MAX_WIDGET_PROCESS_TIMEOUT_MS)
}

fn clamped_http_timeout_ms(requested: Option<u64>) -> u64 {
    requested
        .unwrap_or(DEFAULT_BRIDGE_OP_TIMEOUT.as_millis() as u64)
        .clamp(MIN_WIDGET_HTTP_TIMEOUT_MS, MAX_WIDGET_HTTP_TIMEOUT_MS)
}

impl RealHostBridge {
    pub(super) fn run_process(&self, request: ProcessRunRequest) -> HostResult<ProcessRunOutput> {
        if self.offline_io_sandbox {
            return Err(HostError::Unsupported(
                "process_run disabled in offline sandbox".to_owned(),
            ));
        }
        let timeout_ms = clamped_process_timeout_ms(request.timeout_ms);
        let spec = ProcessRunSpec {
            program: request.program,
            args: request.args,
            stdin: request.stdin,
            timeout_ms: Some(timeout_ms),
            cwd: request.cwd,
            env: request.env,
        };
        let outer_timeout = Duration::from_millis(timeout_ms.saturating_add(PROCESS_REAP_GRACE_MS));
        let result = self
            .try_block_on_timeout(outer_timeout, "process.run", io_host::process_run(spec))?
            .map_err(service_err_to_host)?;
        Ok(ProcessRunOutput {
            exit_code: result.exit_code,
            stdout: result.stdout,
            stderr: result.stderr,
            timed_out: result.timed_out,
        })
    }

    pub(super) fn spawn_process(&self, request: ProcessSpawnRequest) -> HostResult<u32> {
        if self.offline_io_sandbox {
            return Err(HostError::Unsupported(
                "process_spawn disabled in offline sandbox".to_owned(),
            ));
        }
        let spec = ProcessSpawnSpec {
            program: request.program,
            args: request.args,
            cwd: request.cwd,
            env: request.env,
        };
        io_host::process_spawn_detached(&spec).map_err(service_err_to_host)
    }

    pub(super) fn fetch_http(&self, request: HttpRequest) -> HostResult<HttpResponse> {
        if self.offline_io_sandbox {
            return Err(HostError::Unsupported(
                "http_get disabled in offline sandbox".to_owned(),
            ));
        }
        let rt = self.hub.runtime_handle();
        let timeout_ms = clamped_http_timeout_ms(request.timeout_ms);
        let req = HttpHostRequest {
            url: request.url,
            headers: request.headers,
            timeout_ms: Some(timeout_ms),
        };
        let outer_timeout = Duration::from_millis(timeout_ms.saturating_add(HTTP_TIMEOUT_GRACE_MS));
        let resp = self
            .try_block_on_timeout(outer_timeout, "http.get", async move {
                io_host::http_get(&rt, req).await
            })?
            .map_err(service_err_to_host)?;
        Ok(HttpResponse {
            status: resp.status,
            body: resp.body,
            headers: resp.headers,
        })
    }

    pub(super) fn download_cached(&self, url: &str, ttl_secs: u64) -> HostResult<String> {
        if self.offline_io_sandbox {
            return Err(HostError::Unsupported(
                "http_download_cached disabled in offline sandbox".to_owned(),
            ));
        }
        let rt = self.hub.runtime_handle();
        let cache_dir = self.cache_dir.clone();
        let url_owned = url.to_owned();
        let path = self
            .try_block_on_timeout(
                DEFAULT_BRIDGE_OP_TIMEOUT,
                "http.download_cached",
                async move {
                    io_host::http_download_cached(&rt, &cache_dir, &url_owned, ttl_secs).await
                },
            )?
            .map_err(service_err_to_host)?;
        Ok(path.to_string_lossy().into_owned())
    }
}
