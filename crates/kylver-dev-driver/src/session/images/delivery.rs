// SPDX-License-Identifier: MIT

use std::collections::VecDeque;
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::time::{Duration, Instant};

use base64::prelude::*;
use kylver_protocol::automation::{
    Delivery, ImageDescriptor, ImageSource, MAX_INLINE_PNG_BYTES, command::ImageRead,
};
use serde_json::{Value, json};

use super::{Code, Failure, Response};

const LEASE: Duration = Duration::from_secs(30);
const KEEP: usize = 4;

struct Handle {
    id: String,
    png: Vec<u8>,
    created: Instant,
}

struct Export {
    cancel: Sender<()>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Export {
    fn drop(&mut self) {
        let _ = self.cancel.send(());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[derive(Default)]
pub(super) struct DeliveryStore {
    handles: VecDeque<Handle>,
    exports: Vec<Export>,
}

fn private_runtime() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    let metadata = dir.symlink_metadata().ok()?;
    (dir.is_absolute()
        && metadata.is_dir()
        && metadata.uid() == rustix::process::getuid().as_raw()
        && metadata.mode() & 0o777 == 0o700)
        .then_some(dir)
}

pub(crate) fn modes(grants: &[String]) -> Vec<Delivery> {
    if !grants.iter().any(|g| g == "capture") {
        return Vec::new();
    }
    let mut modes = vec![Delivery::Handle, Delivery::Inline];
    if private_runtime().is_some() {
        modes.push(Delivery::File);
    }
    modes
}

impl DeliveryStore {
    pub(super) fn deliver(
        &mut self,
        mode: Delivery,
        id: &str,
        png: Vec<u8>,
        response: impl FnOnce(ImageDescriptor) -> Response,
    ) -> Result<Value, Failure> {
        let bytes = png.len();
        let checked = |source| -> Result<Value, Failure> {
            let result = response(ImageDescriptor {
                mime: "image/png".to_owned(),
                bytes,
                source,
            })?;
            super::check_size(&result)?;
            Ok(result)
        };
        match mode {
            Delivery::Inline => checked(inline(&png)?),
            Delivery::File => {
                let (source, export) = self.export(&png).map_err(|_| Code::Unavailable)?;
                let result = checked(source)?;
                self.exports.push(export);
                Ok(result)
            }
            Delivery::Handle => {
                let id = format!("p{id}");
                let result = checked(ImageSource::Handle { handle: id.clone() })?;
                if self.handles.len() >= KEEP {
                    self.handles.pop_front();
                }
                self.handles.push_back(Handle {
                    id,
                    png,
                    created: Instant::now(),
                });
                Ok(result)
            }
        }
    }

    fn export(&mut self, png: &[u8]) -> std::io::Result<(ImageSource, Export)> {
        self.exports
            .retain(|e| e.worker.as_ref().is_some_and(|w| !w.is_finished()));
        if self.exports.len() >= KEEP {
            return Err(std::io::ErrorKind::WouldBlock.into());
        }
        let dir = private_runtime().ok_or(std::io::ErrorKind::PermissionDenied)?;
        let mut file = tempfile::Builder::new()
            .suffix(".png")
            .permissions(std::fs::Permissions::from_mode(0o600))
            .tempfile_in(dir)?;
        file.write_all(png)?;
        file.flush()?;
        let path = file
            .path()
            .to_str()
            .ok_or(std::io::ErrorKind::InvalidData)?
            .to_owned();
        let (cancel, receiver) = mpsc::channel();
        let worker = std::thread::Builder::new().spawn(move || {
            let _ = receiver.recv_timeout(LEASE);
            drop(file);
        })?;
        let export = Export {
            cancel,
            worker: Some(worker),
        };
        let source = ImageSource::File {
            path,
            expires_in_s: LEASE.as_secs(),
        };
        Ok((source, export))
    }

    pub(super) fn png_bytes(&self, handle: &str) -> Option<&[u8]> {
        self.handles
            .iter()
            .find(|h| h.id == handle && h.created.elapsed() < LEASE)
            .map(|h| h.png.as_slice())
    }

    pub(super) fn read(&mut self, request: ImageRead) -> Response {
        self.handles.retain(|h| h.created.elapsed() < LEASE);
        let handle = self
            .handles
            .iter()
            .find(|h| h.id == request.handle)
            .ok_or(Code::StaleCapture)?;
        let size = request.max_bytes.unwrap_or(MAX_INLINE_PNG_BYTES);
        if size == 0 || size > MAX_INLINE_PNG_BYTES || request.offset > handle.png.len() {
            return Err(Code::InvalidArgument);
        }
        let end = (request.offset + size).min(handle.png.len());
        Ok(
            json!({"encoding":"base64","data":BASE64_STANDARD.encode(&handle.png[request.offset..end]),
            "offset":request.offset,"bytes":end-request.offset,"next_offset":(end<handle.png.len()).then_some(end)}),
        )
    }
}

fn inline(png: &[u8]) -> Result<ImageSource, Failure> {
    if png.len() > MAX_INLINE_PNG_BYTES {
        return Err(Failure::Size {
            bytes: png.len(),
            limit: MAX_INLINE_PNG_BYTES,
        });
    }
    Ok(ImageSource::Inline {
        encoding: "base64".into(),
        data: BASE64_STANDARD.encode(png),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_oversized_reply_preserves_handles_and_removes_staged_file() {
        let mut store = DeliveryStore::default();
        for n in 0..KEEP {
            assert!(
                store
                    .deliver(Delivery::Handle, &n.to_string(), vec![1], |image| {
                        Ok(json!({"image": image}))
                    })
                    .is_ok()
            );
        }
        let map = json!({"marks": [{"name": "x".repeat(kylver_protocol::automation::MAX_REPLY_BYTES - 850)}]});
        assert!(super::super::check_size(&map).is_ok());
        let mut path = None;
        for mode in [Delivery::File, Delivery::Handle] {
            let result = store.deliver(mode, "overflow", vec![2], |image| {
                if let ImageSource::File { path: file, .. } = &image.source {
                    path = Some(PathBuf::from(file));
                }
                Ok(json!({"image": image, "control_map": map}))
            });
            assert!(matches!(result, Err(Failure::Size { .. })));
        }
        assert!(!path.expect("staged file").exists());
        assert!(store.exports.is_empty());
        assert_eq!(store.handles.len(), KEEP);
        assert!(
            store
                .read(ImageRead {
                    handle: "p0".into(),
                    offset: 0,
                    max_bytes: None
                })
                .is_ok()
        );
    }

    #[test]
    fn image_inline_boundary_is_exact() {
        let png = vec![0; 49153];
        let Ok(ImageSource::Inline { data, .. }) = inline(&png[..49152]) else {
            panic!("within limit")
        };
        assert_eq!(data.len(), 65536);
        assert!(matches!(
            inline(&png),
            Err(Failure::Size {
                bytes: 49153,
                limit: 49152
            })
        ));
    }
}
