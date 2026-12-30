// SPDX-License-Identifier: MIT

use std::{
    collections::{HashMap, HashSet, hash_map::RandomState},
    fs::File,
    hash::{BuildHasher, Hasher},
    io::Read,
    sync::{
        PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};

use smithay::{
    reexports::{
        wayland_protocols::xdg::foreign::zv2::server::{
            zxdg_exported_v2::{self, ZxdgExportedV2},
            zxdg_exporter_v2::{self, ZxdgExporterV2},
            zxdg_imported_v2::{self, ZxdgImportedV2},
            zxdg_importer_v2::{self, ZxdgImporterV2},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
            backend::{ClientId, GlobalId},
            protocol::wl_surface::WlSurface,
        },
    },
    wayland::{
        compositor,
        shell::xdg::{XDG_TOPLEVEL_ROLE, XdgShellHandler, XdgToplevelSurfaceData},
    },
};

use crate::state::KylverState;

const MAX_PARENT_CHAIN_DEPTH: usize = 64;
const HANDLE_RANDOM_BYTES: usize = 24;
const ALPHANUMERIC: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
static FALLBACK_HANDLE_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Hash, PartialEq, Eq)]
struct ForeignHandle(String);

impl ForeignHandle {
    fn generate() -> Self {
        let mut bytes = [0u8; HANDLE_RANDOM_BYTES];
        if !fill_from_urandom(&mut bytes) {
            fill_from_fallback(&mut bytes);
        }
        let mut out = String::with_capacity(HANDLE_RANDOM_BYTES);
        for byte in bytes {
            out.push(ALPHANUMERIC[usize::from(byte) % ALPHANUMERIC.len()] as char);
        }
        Self(out)
    }

    fn as_str(&self) -> &str {
        &self.0
    }
}

fn fill_from_urandom(buf: &mut [u8]) -> bool {
    File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(buf))
        .is_ok()
}

fn fill_from_fallback(buf: &mut [u8]) {
    let seq = FALLBACK_HANDLE_COUNTER.fetch_add(1, Ordering::Relaxed);
    for (idx, chunk) in buf.chunks_mut(8).enumerate() {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u64(seq);
        hasher.write_usize(idx);
        let word = hasher.finish().to_le_bytes();
        chunk.copy_from_slice(&word[..chunk.len()]);
    }
}

#[derive(Debug)]
pub struct ExportedUserData {
    handle: ForeignHandle,
}

#[derive(Debug)]
pub struct ImportedUserData {
    handle: ForeignHandle,
}

#[derive(Debug)]
struct ExportedEntry {
    exported_surface: WlSurface,
    requested_child: Option<(WlSurface, ZxdgImportedV2)>,
    imported_by: HashSet<ZxdgImportedV2>,
}

#[derive(Debug)]
pub struct KylverXdgForeignState {
    exported: HashMap<ForeignHandle, ExportedEntry>,
    exporter: GlobalId,
    importer: GlobalId,
}

impl KylverXdgForeignState {
    pub fn new(display: &DisplayHandle) -> Self {
        let exporter = display.create_global::<KylverState, ZxdgExporterV2, _>(1, ());
        let importer = display.create_global::<KylverState, ZxdgImporterV2, _>(1, ());
        Self {
            exported: HashMap::new(),
            exporter,
            importer,
        }
    }

    #[must_use]
    pub fn exporter_global(&self) -> GlobalId {
        self.exporter.clone()
    }

    #[must_use]
    pub fn importer_global(&self) -> GlobalId {
        self.importer.clone()
    }
}

fn is_valid_foreign_parent(child: &WlSurface, parent: &WlSurface) -> bool {
    if !parent.is_alive() || *child == *parent {
        return false;
    }
    if !matches!(compositor::get_role(parent), Some(XDG_TOPLEVEL_ROLE)) {
        return false;
    }
    let mut current = Some(parent.clone());
    for _ in 0..MAX_PARENT_CHAIN_DEPTH {
        let Some(surface) = current.take() else {
            return true;
        };
        if surface == *child {
            return false;
        }
        // Inspect one SurfaceData mutex per hop so self-parents and cycles never re-lock child.
        current = compositor::with_states(&surface, |states| {
            states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .and_then(|data| {
                    data.lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .parent
                        .clone()
                })
        });
    }
    false
}

fn notify_parent_changed(state: &mut KylverState, child: &WlSurface) {
    let toplevel = state
        .xdg_shell_state()
        .toplevel_surfaces()
        .iter()
        .find(|toplevel| toplevel.wl_surface() == child)
        .cloned();
    if let Some(toplevel) = toplevel {
        XdgShellHandler::parent_changed(state, toplevel);
    }
}

fn clear_child_parent(child: &WlSurface, expected_parent: &WlSurface) -> bool {
    let mut changed = false;
    compositor::with_states(child, |states| {
        if let Some(data) = states.data_map.get::<XdgToplevelSurfaceData>() {
            let mut role = data.lock().unwrap_or_else(PoisonError::into_inner);
            if role.parent.as_ref() == Some(expected_parent) {
                role.parent = None;
                changed = true;
            }
        }
    });
    changed
}

fn invalidate_relationship(
    state: &mut KylverState,
    handle: &ForeignHandle,
    only_for: Option<&ZxdgImportedV2>,
) {
    let cleared = {
        let Some(entry) = state.xdg_foreign_state.exported.get_mut(handle) else {
            return;
        };
        let Some((child, requested_by)) = entry.requested_child.as_ref() else {
            return;
        };
        if only_for.is_some_and(|resource| resource != requested_by) {
            return;
        }
        let child = child.clone();
        let parent = entry.exported_surface.clone();
        entry.requested_child = None;
        (child, parent)
    };

    if clear_child_parent(&cleared.0, &cleared.1) {
        notify_parent_changed(state, &cleared.0);
    }
}

fn set_foreign_parent(
    state: &mut KylverState,
    resource: &ZxdgImportedV2,
    handle: &ForeignHandle,
    child: WlSurface,
) {
    let Some(parent) = state
        .xdg_foreign_state
        .exported
        .get(handle)
        .map(|entry| entry.exported_surface.clone())
    else {
        return;
    };

    if !is_valid_foreign_parent(&child, &parent) {
        resource.post_error(
            zxdg_imported_v2::Error::InvalidSurface,
            "invalid parent relationship",
        );
        return;
    }

    let mut changed = false;
    let mut has_toplevel = false;
    compositor::with_states(&child, |states| {
        if let Some(data) = states.data_map.get::<XdgToplevelSurfaceData>() {
            let mut role = data.lock().unwrap_or_else(PoisonError::into_inner);
            has_toplevel = true;
            changed = role.parent.as_ref() != Some(&parent);
            role.parent = Some(parent.clone());
        }
    });

    if let Some(entry) = state.xdg_foreign_state.exported.get_mut(handle)
        && has_toplevel
    {
        entry.requested_child = Some((child.clone(), resource.clone()));
    }

    if changed {
        notify_parent_changed(state, &child);
    }
}

impl GlobalDispatch<ZxdgExporterV2, ()> for KylverState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ZxdgExporterV2>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZxdgExporterV2, ()> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZxdgExporterV2,
        request: zxdg_exporter_v2::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let zxdg_exporter_v2::Request::ExportToplevel { id, surface } = request {
            let mut handle = ForeignHandle::generate();
            while state.xdg_foreign_state.exported.contains_key(&handle) {
                handle = ForeignHandle::generate();
            }
            let exported = data_init.init(
                id,
                ExportedUserData {
                    handle: handle.clone(),
                },
            );
            exported.handle(handle.as_str().to_owned());
            state.xdg_foreign_state.exported.insert(
                handle,
                ExportedEntry {
                    exported_surface: surface,
                    requested_child: None,
                    imported_by: HashSet::new(),
                },
            );
        }
    }
}

impl Dispatch<ZxdgExportedV2, ExportedUserData> for KylverState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ZxdgExportedV2,
        _request: zxdg_exported_v2::Request,
        _data: &ExportedUserData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &ZxdgExportedV2,
        data: &ExportedUserData,
    ) {
        invalidate_relationship(state, &data.handle, None);
        if let Some(entry) = state.xdg_foreign_state.exported.remove(&data.handle) {
            for imported in entry.imported_by {
                if imported.is_alive() {
                    imported.destroyed();
                }
            }
        }
    }
}

impl GlobalDispatch<ZxdgImporterV2, ()> for KylverState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ZxdgImporterV2>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZxdgImporterV2, ()> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZxdgImporterV2,
        request: zxdg_importer_v2::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let zxdg_importer_v2::Request::ImportToplevel { id, handle } = request {
            let key = ForeignHandle(handle);
            let imported = data_init.init(
                id,
                ImportedUserData {
                    handle: key.clone(),
                },
            );
            match state.xdg_foreign_state.exported.get_mut(&key) {
                Some(entry) if entry.exported_surface.is_alive() => {
                    entry.imported_by.insert(imported);
                }
                _ => {
                    imported.destroyed();
                }
            }
        }
    }
}

impl Dispatch<ZxdgImportedV2, ImportedUserData> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZxdgImportedV2,
        request: zxdg_imported_v2::Request,
        data: &ImportedUserData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if let zxdg_imported_v2::Request::SetParentOf { surface } = request {
            set_foreign_parent(state, resource, &data.handle, surface);
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ZxdgImportedV2,
        data: &ImportedUserData,
    ) {
        if let Some(entry) = state.xdg_foreign_state.exported.get_mut(&data.handle) {
            entry.imported_by.remove(resource);
        }
        invalidate_relationship(state, &data.handle, Some(resource));
    }
}
