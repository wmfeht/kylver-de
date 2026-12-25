// SPDX-License-Identifier: MIT

use std::collections::{HashMap, VecDeque};
use std::num::NonZeroU32;

const MAX_CAPTURES: usize = 16;
const MAX_CAPTURE_CACHE_BYTES: usize = 64 * 1024 * 1024;

use kylver_protocol::automation::NameStatus;
use kylver_protocol::ipc::broker::live::{LiveDesktopSnapshot, LiveOutputInfo, LiveWindowInfo};

use crate::binding::{AtSpiSnapshot, BoundControl};
use crate::capture::Rect;

#[derive(Clone, Debug)]
pub struct BoundWindow {
    pub info: LiveWindowInfo,
    pub structural_revision: u64,
    pub output_epoch: u64,
}

#[derive(Clone, Debug)]
pub struct BoundControlEntry {
    pub window_id: u64,
    pub object_path: String,
    pub role: String,
    pub name: Option<String>,
    pub bounds_logical: [f64; 4],
}

#[derive(Clone, Debug)]
pub struct StoredMark {
    pub mark: NonZeroU32,
    pub control_ref: String,
    pub bounds_px: Rect,
    pub tag_bounds_px: Option<Rect>,
    pub bounds_logical: [f64; 4],
    pub role: String,
    pub name: Option<String>,
    pub name_status: NameStatus,
}

#[derive(Clone, Debug)]
pub struct StoredCapture {
    pub id: String,
    pub window_id: u64,
    pub origin_logical: [f64; 2],
    pub scale_120: u32,
    pub width: u32,
    pub height: u32,
    pub frame_seq: u64,
    pub structural_revision: u64,
    pub png: Vec<u8>,
    pub marks: Vec<StoredMark>,
}

#[derive(Default)]
pub struct LiveRefs {
    next_window: u64,
    next_output: u64,
    next_device: u64,
    next_control: u64,
    next_capture: u64,
    window_id_to_ref: HashMap<u64, String>,
    window_ref_to_info: HashMap<String, BoundWindow>,
    output_id_to_ref: HashMap<u64, String>,
    output_ref_to_info: HashMap<String, LiveOutputInfo>,
    device_id_to_ref: HashMap<String, String>,
    device_ref_to_id: HashMap<String, String>,
    current_default_device_id: Option<String>,
    controls: HashMap<String, BoundControlEntry>,
    captures: HashMap<String, StoredCapture>,
    capture_order: VecDeque<String>,
    capture_bytes: usize,
    last_snapshot: Option<LiveDesktopSnapshot>,
    last_atspi: Option<AtSpiSnapshot>,
}

impl LiveRefs {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn update_snapshot(&mut self, snapshot: &LiveDesktopSnapshot) {
        let mut next_win_map = HashMap::with_capacity(snapshot.windows.len());
        let mut next_win_info = HashMap::with_capacity(snapshot.windows.len());
        for window in &snapshot.windows {
            let token = self
                .window_id_to_ref
                .get(&window.id)
                .cloned()
                .unwrap_or_else(|| alloc_token(&mut self.next_window, 'w'));
            next_win_map.insert(window.id, token.clone());
            next_win_info.insert(
                token,
                BoundWindow {
                    info: window.clone(),
                    structural_revision: snapshot.structural_revision,
                    output_epoch: snapshot.output_epoch,
                },
            );
        }
        let mut next_out_map = HashMap::with_capacity(snapshot.outputs.len());
        let mut next_out_info = HashMap::with_capacity(snapshot.outputs.len());
        for output in &snapshot.outputs {
            let token = self
                .output_id_to_ref
                .get(&output.id)
                .cloned()
                .unwrap_or_else(|| alloc_token(&mut self.next_output, 'o'));
            next_out_map.insert(output.id, token.clone());
            next_out_info.insert(token, output.clone());
        }
        self.window_id_to_ref = next_win_map;
        self.window_ref_to_info = next_win_info;
        self.output_id_to_ref = next_out_map;
        self.output_ref_to_info = next_out_info;
        self.controls
            .retain(|_, entry| self.window_id_to_ref.contains_key(&entry.window_id));
        self.last_snapshot = Some(snapshot.clone());
    }

    pub fn window_ref(&self, window_id: u64) -> Option<&str> {
        self.window_id_to_ref.get(&window_id).map(String::as_str)
    }

    pub fn output_ref(&self, output_id: u64) -> Option<&str> {
        self.output_id_to_ref.get(&output_id).map(String::as_str)
    }

    pub fn resolve_window(&self, token: &str) -> Option<&BoundWindow> {
        self.window_ref_to_info.get(token)
    }

    pub fn resolve_output(&self, token: &str) -> Option<&LiveOutputInfo> {
        self.output_ref_to_info.get(token)
    }

    pub fn focused_window_ref(&self) -> Option<&str> {
        let focused = self.last_snapshot.as_ref()?.focused_window?;
        self.window_ref(focused)
    }

    pub fn last_snapshot(&self) -> Option<&LiveDesktopSnapshot> {
        self.last_snapshot.as_ref()
    }

    pub fn bind_default_device(&mut self, device_id: &str) -> String {
        let token = self
            .device_id_to_ref
            .get(device_id)
            .cloned()
            .unwrap_or_else(|| {
                let next = alloc_token(&mut self.next_device, 'd');
                self.device_id_to_ref
                    .insert(device_id.to_owned(), next.clone());
                self.device_ref_to_id
                    .insert(next.clone(), device_id.to_owned());
                next
            });
        self.current_default_device_id = Some(device_id.to_owned());
        token
    }

    pub fn resolve_device(&self, token: &str) -> Option<(&str, bool)> {
        let id = self.device_ref_to_id.get(token)?.as_str();
        let is_default = self.current_default_device_id.as_deref() == Some(id);
        Some((id, is_default))
    }

    pub fn bind_controls(&mut self, window_id: u64, controls: &[BoundControl]) -> Vec<String> {
        self.controls
            .retain(|_, entry| entry.window_id != window_id);
        let mut refs = Vec::with_capacity(controls.len());
        for control in controls {
            let token = alloc_token(&mut self.next_control, 'c');
            self.controls.insert(
                token.clone(),
                BoundControlEntry {
                    window_id,
                    object_path: control.object_path.clone(),
                    role: control.role.clone(),
                    name: control.name.clone(),
                    bounds_logical: control.bounds_logical,
                },
            );
            refs.push(token);
        }
        refs
    }

    pub fn resolve_control(&self, token: &str) -> Option<&BoundControlEntry> {
        self.controls.get(token)
    }

    pub fn store_atspi(&mut self, snapshot: AtSpiSnapshot) {
        self.last_atspi = Some(snapshot);
    }

    pub fn last_atspi(&self) -> Option<&AtSpiSnapshot> {
        self.last_atspi.as_ref()
    }

    pub fn alloc_capture_id(&mut self) -> String {
        self.next_capture += 1;
        self.next_capture.to_string()
    }

    pub fn store_capture(&mut self, capture: StoredCapture) {
        let incoming_bytes = capture.png.len();
        if let Some(prev) = self.captures.remove(&capture.id) {
            self.capture_bytes = self.capture_bytes.saturating_sub(prev.png.len());
            self.capture_order.retain(|id| id != &capture.id);
        }
        while self.needs_capture_eviction(incoming_bytes) {
            if let Some(oldest) = self.capture_order.pop_front()
                && let Some(removed) = self.captures.remove(&oldest)
            {
                self.capture_bytes = self.capture_bytes.saturating_sub(removed.png.len());
            }
        }
        self.capture_bytes = self.capture_bytes.saturating_add(incoming_bytes);
        self.capture_order.push_back(capture.id.clone());
        self.captures.insert(capture.id.clone(), capture);
    }

    fn needs_capture_eviction(&self, incoming_bytes: usize) -> bool {
        if self.capture_order.is_empty() {
            return false;
        }
        self.captures.len() >= MAX_CAPTURES
            || self.capture_bytes.saturating_add(incoming_bytes) > MAX_CAPTURE_CACHE_BYTES
    }

    pub fn get_capture(&self, id: &str) -> Option<&StoredCapture> {
        self.captures.get(id)
    }

    pub fn find_mark(
        &self,
        capture_id: &str,
        mark: NonZeroU32,
    ) -> Option<(&StoredCapture, &StoredMark)> {
        let capture = self.captures.get(capture_id)?;
        let entry = capture.marks.iter().find(|item| item.mark == mark)?;
        Some((capture, entry))
    }
}

fn alloc_token(counter: &mut u64, prefix: char) -> String {
    *counter += 1;
    format!("{prefix}{}", *counter)
}
