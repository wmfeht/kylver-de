// SPDX-License-Identifier: MIT

use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicUsize, Ordering},
};

use smithay::reexports::wayland_server::backend::{ClientId, ObjectId};

use super::{ToplevelIconState, decode::DecodedIconBuffer};

pub const MAX_ICON_BUFFERS: usize = 16;
pub const MAX_ICON_TOTAL_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_ICONS_PER_CLIENT: usize = 64;
pub const MAX_PENDING_BYTES_PER_CLIENT: usize = 8 * 1024 * 1024;
const TARGET_ICON_PX: u32 = 64;

#[derive(Debug, Clone)]
struct IconBufferEntry {
    buffer_id: ObjectId,
    decoded: DecodedIconBuffer,
}

#[derive(Debug)]
struct RetainedRgbaLease {
    counter: Arc<AtomicUsize>,
    bytes: usize,
}

impl Drop for RetainedRgbaLease {
    fn drop(&mut self) {
        self.counter.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedToplevelIcon {
    pub icon_name: Option<String>,
    pub best_rgba: Option<(u32, u32, Arc<[u8]>)>,
    pub best_size: Option<(u32, u32)>,
    pub content_hash: u64,
    pub png_hash: Option<u64>,
    _retained_lease: Option<Arc<RetainedRgbaLease>>,
}

#[derive(Debug, Default)]
struct IconBuilderState {
    icon_name: Option<String>,
    buffers: Vec<IconBufferEntry>,
    total_bytes: usize,
}

impl IconBuilderState {
    fn find_same_size_and_scale(&self, decoded: &DecodedIconBuffer) -> Option<usize> {
        self.buffers.iter().position(|entry| {
            entry.decoded.source_width == decoded.source_width
                && entry.decoded.scale == decoded.scale
        })
    }

    fn clear_buffers(&mut self) {
        self.buffers.clear();
        self.buffers.shrink_to_fit();
        self.icon_name = None;
        self.total_bytes = 0;
    }
}

#[derive(Debug, Default)]
struct BuilderQuotaCharge {
    client_id: Option<ClientId>,
    over_quota: bool,
    charged_bytes: usize,
}

impl BuilderQuotaCharge {
    fn update_bytes(
        &mut self,
        next_total: usize,
        state: &mut ToplevelIconState,
    ) -> Result<(), &'static str> {
        let Some(ref cid) = self.client_id else {
            return Ok(());
        };
        if next_total > self.charged_bytes {
            state.try_charge_pending_bytes(cid, next_total - self.charged_bytes)?;
        } else if next_total < self.charged_bytes {
            state.release_pending_bytes(cid, self.charged_bytes - next_total);
        }
        self.charged_bytes = next_total;
        Ok(())
    }
}

#[derive(Debug, Default)]
pub struct XdgToplevelIconUserData {
    builder: Mutex<IconBuilderState>,
    frozen: OnceLock<Option<Arc<ResolvedToplevelIcon>>>,
    quota: Mutex<BuilderQuotaCharge>,
}

impl XdgToplevelIconUserData {
    pub(super) fn for_client(client_id: ClientId, over_quota: bool) -> Self {
        Self {
            builder: Mutex::new(IconBuilderState::default()),
            frozen: OnceLock::new(),
            quota: Mutex::new(BuilderQuotaCharge {
                client_id: Some(client_id),
                over_quota,
                charged_bytes: 0,
            }),
        }
    }

    pub(super) fn is_over_quota(&self) -> bool {
        self.quota
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .over_quota
    }

    pub(super) fn is_immutable(&self) -> bool {
        self.frozen.get().is_some()
    }

    pub(super) fn set_icon_name(&self, icon_name: Option<String>) {
        self.builder
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .icon_name = icon_name;
    }

    fn release_charged_bytes(&self, state: &mut ToplevelIconState) {
        let (client_id, bytes) = {
            let mut quota = self
                .quota
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let bytes = std::mem::take(&mut quota.charged_bytes);
            (quota.client_id.clone(), bytes)
        };
        if bytes > 0
            && let Some(client_id) = client_id
        {
            state.release_pending_bytes(&client_id, bytes);
        }
    }

    pub(super) fn insert_buffer(
        &self,
        new_id: ObjectId,
        decoded: DecodedIconBuffer,
        state: &mut ToplevelIconState,
    ) -> Result<Option<ObjectId>, &'static str> {
        let new_bytes = decoded.rgba.len();
        let mut builder = self
            .builder
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let existing_idx = builder.find_same_size_and_scale(&decoded);
        let (old_bytes, old_buffer_id) = plan_buffer_replacement(&builder, existing_idx)?;
        let next_total = compute_next_total_bytes(builder.total_bytes, old_bytes, new_bytes)?;
        self.quota
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .update_bytes(next_total, state)?;

        let entry = IconBufferEntry {
            buffer_id: new_id,
            decoded,
        };
        match existing_idx {
            Some(idx) => builder.buffers[idx] = entry,
            None => builder.buffers.push(entry),
        }
        builder.total_bytes = next_total;
        Ok(old_buffer_id)
    }

    pub(super) fn freeze(
        &self,
        state: &mut ToplevelIconState,
    ) -> Option<Arc<ResolvedToplevelIcon>> {
        if self.is_over_quota() {
            return None;
        }
        if let Some(existing) = self.frozen.get() {
            return existing.clone();
        }
        let client_id = self
            .quota
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .client_id
            .clone();
        let retained_counter = client_id
            .as_ref()
            .map(|cid| state.retained_counter_for(cid));
        let resolved = self
            .frozen
            .get_or_init(|| {
                let mut builder = self
                    .builder
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let out = build_resolved_icon(&mut builder, retained_counter);
                builder.clear_buffers();
                out
            })
            .clone();
        self.release_charged_bytes(state);
        resolved
    }

    pub(super) fn on_destroy(&self, state: &mut ToplevelIconState) {
        self.release_charged_bytes(state);
        let (client_id, over_quota) = {
            let mut quota = self
                .quota
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (quota.client_id.take(), quota.over_quota)
        };
        if !over_quota && let Some(client_id) = client_id {
            state.release_icon_slot(&client_id);
        }
        self.builder
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear_buffers();
    }
}

fn plan_buffer_replacement(
    builder: &IconBuilderState,
    existing_idx: Option<usize>,
) -> Result<(usize, Option<ObjectId>), &'static str> {
    if let Some(idx) = existing_idx {
        return Ok((
            builder.buffers[idx].decoded.rgba.len(),
            Some(builder.buffers[idx].buffer_id.clone()),
        ));
    }
    if builder.buffers.len() >= MAX_ICON_BUFFERS {
        return Err("icon exceeded maximum number of attached buffers");
    }
    Ok((0, None))
}

fn compute_next_total_bytes(
    current_total: usize,
    old_bytes: usize,
    new_bytes: usize,
) -> Result<usize, &'static str> {
    let next_total = current_total
        .saturating_sub(old_bytes)
        .checked_add(new_bytes)
        .ok_or("icon buffer size overflow")?;
    if next_total > MAX_ICON_TOTAL_BYTES {
        return Err("icon exceeded maximum total pixel bytes");
    }
    Ok(next_total)
}

fn fnv1a_mix(hash: &mut u64, bytes: &[u8]) {
    for &byte in bytes {
        *hash ^= u64::from(byte);
        *hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
}

fn hash_icon_name(hash: &mut u64, icon_name: Option<&str>) {
    match icon_name {
        Some(name) => {
            fnv1a_mix(hash, &[1]);
            fnv1a_mix(hash, &(name.len() as u64).to_le_bytes());
            fnv1a_mix(hash, name.as_bytes());
        }
        None => fnv1a_mix(hash, &[0]),
    }
}

fn hash_decoded_buffer(hash: &mut u64, decoded: &DecodedIconBuffer) -> u64 {
    let mut png_hash: u64 = 0xcbf2_9ce4_8422_2325;
    fnv1a_mix(&mut png_hash, &decoded.width.to_le_bytes());
    fnv1a_mix(&mut png_hash, &decoded.height.to_le_bytes());
    fnv1a_mix(&mut png_hash, &decoded.rgba);
    fnv1a_mix(hash, &[1]);
    fnv1a_mix(hash, &decoded.width.to_le_bytes());
    fnv1a_mix(hash, &decoded.height.to_le_bytes());
    fnv1a_mix(hash, &decoded.scale.to_le_bytes());
    fnv1a_mix(hash, &decoded.rgba);
    png_hash
}

fn build_resolved_icon(
    builder: &mut IconBuilderState,
    retained_counter: Option<Arc<AtomicUsize>>,
) -> Option<Arc<ResolvedToplevelIcon>> {
    let best_idx = select_best_icon_buffer(&builder.buffers);
    if builder.icon_name.is_none() && best_idx.is_none() {
        return None;
    }
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    hash_icon_name(&mut hash, builder.icon_name.as_deref());
    let (best_rgba, best_size, png_hash, retained_lease) = match best_idx {
        Some(idx) => {
            let entry = builder.buffers.swap_remove(idx);
            let p_hash = hash_decoded_buffer(&mut hash, &entry.decoded);
            let rgba_len = entry.decoded.rgba.len();
            let lease = retained_counter.filter(|_| rgba_len > 0).map(|counter| {
                counter.fetch_add(rgba_len, Ordering::AcqRel);
                Arc::new(RetainedRgbaLease {
                    counter,
                    bytes: rgba_len,
                })
            });
            let dims = (entry.decoded.width, entry.decoded.height);
            (
                Some((dims.0, dims.1, entry.decoded.rgba)),
                Some(dims),
                Some(p_hash),
                lease,
            )
        }
        None => {
            fnv1a_mix(&mut hash, &[0]);
            (None, None, None, None)
        }
    };
    Some(Arc::new(ResolvedToplevelIcon {
        icon_name: builder.icon_name.clone(),
        best_rgba,
        best_size,
        content_hash: hash,
        png_hash,
        _retained_lease: retained_lease,
    }))
}

fn select_best_icon_buffer(buffers: &[IconBufferEntry]) -> Option<usize> {
    buffers
        .iter()
        .enumerate()
        .min_by_key(|(_, entry)| {
            let size = entry.decoded.source_width;
            let dist_rank = if size >= TARGET_ICON_PX {
                (0u8, size - TARGET_ICON_PX)
            } else {
                (1u8, TARGET_ICON_PX - size)
            };
            (dist_rank, std::cmp::Reverse(entry.decoded.scale))
        })
        .map(|(idx, _)| idx)
}
