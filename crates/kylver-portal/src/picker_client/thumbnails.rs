// SPDX-License-Identifier: MIT

use super::{OfferedCandidate, PortalCandidate, ThumbnailDirGuard, storage};
use crate::{
    request::RequestCancelToken,
    wayland_capture::{CaptureError, CaptureTarget, CapturedImage},
};
use futures_util::future::join_all;
use std::{future::Future, path::PathBuf, time::Duration};
use tokio::time::{Instant, timeout_at};
use tracing::debug;

pub(super) struct ThumbnailBatch<'a> {
    pub(super) thumb_dir: &'a ThumbnailDirGuard,
    pub(super) budget: Duration,
    pub(super) cancel_token: Option<&'a RequestCancelToken>,
}

impl ThumbnailBatch<'_> {
    pub(super) async fn populate<F, Fut>(self, offered: &mut [OfferedCandidate], capture_fn: F)
    where
        F: Fn(CaptureTarget, Duration) -> Fut,
        Fut: Future<Output = Result<CapturedImage, CaptureError>>,
    {
        let Self {
            thumb_dir,
            budget,
            cancel_token,
        } = self;
        if offered.is_empty() || budget.is_zero() {
            return;
        }
        if cancel_token.is_some_and(RequestCancelToken::is_cancelled) {
            return;
        }

        let deadline = Instant::now() + budget;
        let base_dir = thumb_dir.dir().to_path_buf();
        let futures: Vec<_> = offered
            .iter()
            .enumerate()
            .map(|(idx, item)| {
                let target = item.target.clone();
                let dir_for_task = base_dir.clone();
                let remaining = deadline.saturating_duration_since(Instant::now());
                let fut = capture_fn(target, remaining);
                capture_thumbnail(idx, dir_for_task, deadline, fut)
            })
            .collect();

        let captured = if let Some(token) = cancel_token {
            tokio::select! {
                biased;
                () = token.cancelled() => return,
                results = join_all(futures) => results,
            }
        } else {
            join_all(futures).await
        };

        for (idx, orig_w, orig_h, path) in captured.into_iter().flatten() {
            if let Some(entry) = offered.get_mut(idx) {
                apply_thumbnail(&mut entry.candidate, orig_w, orig_h, path);
            }
        }
    }
}

fn apply_thumbnail(candidate: &mut PortalCandidate, orig_w: u32, orig_h: u32, path: PathBuf) {
    if candidate.width == 0 {
        candidate.width = orig_w;
    }
    if candidate.height == 0 {
        candidate.height = orig_h;
    }
    candidate.thumbnail_path = Some(path.to_string_lossy().into_owned());
}

async fn capture_thumbnail(
    idx: usize,
    dir_for_task: PathBuf,
    deadline: Instant,
    fut: impl Future<Output = Result<CapturedImage, CaptureError>>,
) -> Option<(usize, u32, u32, PathBuf)> {
    let capture_and_write = async move {
        let img = fut.await?;
        let orig_w = img.width;
        let orig_h = img.height;
        let encode_res = tokio::task::spawn_blocking(move || {
            let thumb_png = img
                .to_picker_thumbnail()
                .and_then(|thumb| thumb.encode_png())
                .map_err(|err| err.to_string())?;
            storage::write_thumbnail_png_in(&dir_for_task, idx, &thumb_png)
                .map_err(|err| err.to_string())
        })
        .await;
        match encode_res {
            Ok(Ok(path)) => Ok::<(u32, u32, PathBuf), CaptureError>((orig_w, orig_h, path)),
            Ok(Err(msg)) => Err(CaptureError::ImageEncode(msg)),
            Err(join_err) => Err(CaptureError::ImageEncode(join_err.to_string())),
        }
    };
    match timeout_at(deadline, capture_and_write).await {
        Ok(Ok((orig_w, orig_h, path))) => Some((idx, orig_w, orig_h, path)),
        Ok(Err(err)) => {
            debug!(candidate_index = idx, error = %err, "picker thumbnail snapshot failed; using placeholder");
            None
        }
        Err(_) => {
            debug!(
                candidate_index = idx,
                "picker thumbnail exceeded budget; using placeholder"
            );
            None
        }
    }
}
