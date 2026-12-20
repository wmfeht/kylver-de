// SPDX-License-Identifier: MIT

//! Simulated CTM property writes and blob ownership for failover tests.

use std::{
    cell::RefCell,
    collections::HashSet,
    fs::File,
    io,
    num::NonZeroU32,
    os::fd::{AsFd, BorrowedFd},
};

use smithay::reexports::drm::{
    Device as BasicDrmDevice,
    control::{Device as ControlDevice, ResourceHandle, crtc, property},
};

#[derive(Default)]
pub(super) struct MockDrmState {
    next_blob_id: u64,
    pub(super) live_blobs: HashSet<u64>,
    pub(super) set_calls: Vec<(u32, u32, u64)>,
    pub(super) fail_set_property: bool,
    pub(super) fail_nonzero_set_property: bool,
}

impl MockDrmState {
    fn rejects_nonzero(&self, value: property::RawValue) -> bool {
        self.fail_nonzero_set_property && value != 0
    }
}

pub(super) struct MockDrmDevice {
    dummy_fd: File,
    pub(super) state: RefCell<MockDrmState>,
}

impl MockDrmDevice {
    pub(super) fn new() -> Self {
        Self {
            dummy_fd: File::open("/dev/null").expect("open /dev/null for mock DRM fd"),
            state: RefCell::new(MockDrmState {
                next_blob_id: 200,
                ..MockDrmState::default()
            }),
        }
    }
}

impl AsFd for MockDrmDevice {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.dummy_fd.as_fd()
    }
}

impl BasicDrmDevice for MockDrmDevice {}

impl ControlDevice for MockDrmDevice {
    fn set_property<T: ResourceHandle>(
        &self,
        handle: T,
        prop: property::Handle,
        value: property::RawValue,
    ) -> io::Result<()> {
        let mut st = self.state.borrow_mut();
        st.set_calls.push((handle.into(), prop.into(), value));
        if st.fail_set_property || st.rejects_nonzero(value) {
            return Err(io::Error::other("simulated kernel CTM rejection"));
        }
        Ok(())
    }

    fn create_property_blob<T>(&self, _data: &T) -> io::Result<property::Value<'static>> {
        let mut st = self.state.borrow_mut();
        let id = st.next_blob_id;
        st.next_blob_id += 1;
        st.live_blobs.insert(id);
        Ok(property::Value::Blob(id))
    }

    fn destroy_property_blob(&self, blob: u64) -> io::Result<()> {
        let mut st = self.state.borrow_mut();
        st.live_blobs.remove(&blob);
        Ok(())
    }
}

pub(super) fn test_crtc() -> crtc::Handle {
    crtc::Handle::from(NonZeroU32::new(51).expect("non-zero crtc"))
}

pub(super) fn test_prop() -> property::Handle {
    property::Handle::from(NonZeroU32::new(88).expect("non-zero prop"))
}
