// SPDX-License-Identifier: MIT

use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CachedImageKind {
    Scanout,
    Staging,
    ForeignClient,
}

#[derive(Debug)]
pub(super) struct ImportedImageCaches<T> {
    scanout: HashMap<u64, T>,
    staging: HashMap<u64, T>,
    foreign_client: HashMap<u64, T>,
}

impl<T> Default for ImportedImageCaches<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> ImportedImageCaches<T> {
    pub(super) fn new() -> Self {
        Self {
            scanout: HashMap::new(),
            staging: HashMap::new(),
            foreign_client: HashMap::new(),
        }
    }

    pub(super) const fn map(&self, kind: CachedImageKind) -> &HashMap<u64, T> {
        match kind {
            CachedImageKind::Scanout => &self.scanout,
            CachedImageKind::Staging => &self.staging,
            CachedImageKind::ForeignClient => &self.foreign_client,
        }
    }

    pub(super) const fn map_mut(&mut self, kind: CachedImageKind) -> &mut HashMap<u64, T> {
        match kind {
            CachedImageKind::Scanout => &mut self.scanout,
            CachedImageKind::Staging => &mut self.staging,
            CachedImageKind::ForeignClient => &mut self.foreign_client,
        }
    }

    pub(super) fn get(&self, kind: CachedImageKind, key: u64) -> Option<&T> {
        self.map(kind).get(&key)
    }

    pub(super) fn get_mut(&mut self, kind: CachedImageKind, key: u64) -> Option<&mut T> {
        self.map_mut(kind).get_mut(&key)
    }

    pub(super) fn insert(&mut self, kind: CachedImageKind, key: u64, value: T) -> Option<T> {
        self.map_mut(kind).insert(key, value)
    }

    pub(super) fn remove(&mut self, kind: CachedImageKind, key: u64) -> Option<T> {
        self.map_mut(kind).remove(&key)
    }

    pub(super) fn len(&self, kind: CachedImageKind) -> usize {
        self.map(kind).len()
    }

    pub(super) fn drain(&mut self, kind: CachedImageKind) -> Vec<T> {
        self.map_mut(kind).drain().map(|(_, v)| v).collect()
    }

    pub(super) fn remove_keys(&mut self, kind: CachedImageKind, keys: &[u64]) -> Vec<T> {
        let map = self.map_mut(kind);
        let mut removed = Vec::new();
        for key in keys {
            if let Some(entry) = map.remove(key) {
                removed.push(entry);
            }
        }
        removed
    }
}
