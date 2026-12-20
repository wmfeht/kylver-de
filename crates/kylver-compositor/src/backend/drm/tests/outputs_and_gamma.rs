// SPDX-License-Identifier: MIT

use std::{cell::RefCell, collections::HashSet, io};

use smithay::reexports::drm::{
    Device,
    control::{Device as ControlDevice, ResourceHandle},
};

use super::super::gamma::{DrmGammaController, GammaDevice, LegacySetGamma};
use super::*;
use crate::gamma_control::GammaLut;

#[derive(Default)]
struct FakeGammaDrmState {
    next_blob_id: u64,
    live_blobs: HashSet<u64>,
    created_blobs: Vec<(u64, usize)>,
    destroyed_blobs: Vec<u64>,
    set_prop_calls: Vec<(u32, u32, u64)>,
    legacy_set_gamma_calls: Vec<(u32, [Vec<u16>; 3])>,
    fail_set_property: bool,
    fail_legacy_set_gamma: bool,
}

struct FakeGammaDrmDevice {
    device: UnsupportedDrmDevice,
    state: RefCell<FakeGammaDrmState>,
}

impl FakeGammaDrmDevice {
    fn new() -> Self {
        Self {
            device: UnsupportedDrmDevice::new(),
            state: RefCell::new(FakeGammaDrmState {
                next_blob_id: 200,
                ..FakeGammaDrmState::default()
            }),
        }
    }
}

impl AsFd for FakeGammaDrmDevice {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.device.as_fd()
    }
}

impl Device for FakeGammaDrmDevice {}

impl ControlDevice for FakeGammaDrmDevice {
    fn create_property_blob<T>(&self, data: &T) -> io::Result<property::Value<'static>> {
        let mut st = self.state.borrow_mut();
        let id = st.next_blob_id;
        st.next_blob_id += 1;
        st.live_blobs.insert(id);
        st.created_blobs.push((id, std::mem::size_of_val(data)));
        Ok(property::Value::Blob(id))
    }

    fn set_property<T: ResourceHandle>(
        &self,
        handle: T,
        prop: property::Handle,
        id: property::RawValue,
    ) -> io::Result<()> {
        let mut st = self.state.borrow_mut();
        st.set_prop_calls.push((handle.into(), prop.into(), id));
        if st.fail_set_property {
            return Err(io::Error::other("simulated GAMMA_LUT set_property error"));
        }
        Ok(())
    }

    fn destroy_property_blob(&self, id: u64) -> io::Result<()> {
        let mut st = self.state.borrow_mut();
        st.live_blobs.remove(&id);
        st.destroyed_blobs.push(id);
        Ok(())
    }
}

impl GammaDevice for FakeGammaDrmDevice {
    const SET_GAMMA: LegacySetGamma<Self> = |drm, crtc, red, green, blue| {
        let mut st = drm.state.borrow_mut();
        st.legacy_set_gamma_calls
            .push((crtc.into(), [red.to_vec(), green.to_vec(), blue.to_vec()]));
        if st.fail_legacy_set_gamma {
            return Err(io::Error::other("simulated legacy set_gamma error"));
        }
        Ok(())
    };
}

#[test]
fn drm_gamma_controller_blob_lifecycle_dedup_and_zero_leak_error_cleanup() {
    let drm = FakeGammaDrmDevice::new();
    let crtc = test_crtc(42);
    let prop = property::Handle::from(NonZeroU32::new(88).expect("non-zero prop"));
    let mut ctrl = DrmGammaController::from_probed_for_test(Some(prop), 256);
    assert!(ctrl.supported());
    assert_eq!(ctrl.gamma_size(), 256);

    // 1. Applying a 256-entry LUT creates an exact 2048-byte DRM blob (`256 * 8`), NOT a
    //    24-byte Vec header, and commits it via `set_property`.
    let lut_a = GammaLut::identity(256);
    assert_eq!(
        (
            ctrl.apply_lut(&drm, crtc, &lut_a).expect("apply lut_a"),
            ctrl.active_blob_id(),
            drm.state.borrow().created_blobs.clone(),
            drm.state.borrow().live_blobs.len(),
        ),
        (true, Some(200), vec![(200, 256 * 8)], 1)
    );

    // 2. Identical LUT is deduplicated with ZERO ioctls.
    assert_eq!(drm.state.borrow().set_prop_calls, [(42, 88, 200)]);
    assert_eq!(
        (
            ctrl.apply_lut(&drm, crtc, &lut_a).expect("dedup lut_a"),
            drm.state.borrow().set_prop_calls.len(),
            drm.state.borrow().created_blobs.len(),
        ),
        (true, 1, 1)
    );

    // 3. Replacing with a new LUT creates blob 201, commits it, and destroys old blob 200.
    let mut lut_b = GammaLut::identity(256);
    lut_b.blue[255] = 0x8000;
    assert_eq!(
        (
            ctrl.apply_lut(&drm, crtc, &lut_b).expect("apply lut_b"),
            ctrl.active_blob_id(),
            drm.state.borrow().destroyed_blobs.clone(),
            drm.state.borrow().live_blobs.len(),
            drm.state.borrow().live_blobs.contains(&201),
        ),
        (true, Some(201), vec![200], 1, true)
    );

    // 4. Simulated `set_property` failure MUST destroy newly created blob 202 immediately
    //    (zero leak), preserve previous `active_blob` 201, and invalidate dedup cache so a
    //    subsequent retry of `lut_b` re-commits cleanly once the error clears.
    drm.state.borrow_mut().fail_set_property = true;
    let mut lut_c = GammaLut::identity(256);
    lut_c.green[128] = 0x4000;
    assert_eq!(
        (
            ctrl.apply_lut(&drm, crtc, &lut_c).is_err(),
            ctrl.active_blob_id(),
            drm.state.borrow().destroyed_blobs.clone(),
            drm.state.borrow().live_blobs.len(),
            drm.state.borrow().live_blobs.contains(&201),
        ),
        (true, Some(201), vec![200, 202], 1, true)
    );

    // 5. `reset()` destroys active blob 201 EVEN when `set_property(0)` fails (zero leak).
    ctrl.reset(&drm, crtc);
    assert_eq!(ctrl.active_blob_id(), None);
    assert!(
        drm.state.borrow().live_blobs.is_empty(),
        "all GAMMA_LUT blobs must be destroyed on reset even under set_property errors"
    );
    assert_eq!(drm.state.borrow().destroyed_blobs, vec![200, 202, 201]);

    // 6. Length mismatch returns Err without issuing any DRM ioctl.
    drm.state.borrow_mut().fail_set_property = false;
    let wrong_len = GammaLut::identity(128);
    assert!(ctrl.apply_lut(&drm, crtc, &wrong_len).is_err());
}

#[test]
fn drm_gamma_controller_mark_cleared_atomically_destroys_blob_without_ioctl() {
    let drm = FakeGammaDrmDevice::new();
    let crtc = test_crtc(44);
    let prop = property::Handle::from(NonZeroU32::new(89).expect("non-zero prop"));
    let mut ctrl = DrmGammaController::from_probed_for_test(Some(prop), 256);

    let mut lut = GammaLut::identity(256);
    lut.blue[255] = 0x8000;
    assert!(ctrl.apply_lut(&drm, crtc, &lut).expect("apply lut"));
    assert_eq!(ctrl.active_blob_id(), Some(200));
    assert_eq!(drm.state.borrow().set_prop_calls.len(), 1);

    // Unified HDR atomic modeset clears `GAMMA_LUT = 0` atomically: `mark_cleared_atomically`
    // must destroy owned blob 200 without issuing any legacy `set_property` ioctl.
    ctrl.mark_cleared_atomically(&drm, crtc);
    assert_eq!(ctrl.active_blob_id(), None);
    {
        let st = drm.state.borrow();
        assert_eq!(st.set_prop_calls.len(), 1);
        assert!(st.live_blobs.is_empty());
        assert_eq!(st.destroyed_blobs, vec![200]);
    }

    // Re-applying the same LUT after returning to SDR must re-create a blob and commit.
    assert!(ctrl.apply_lut(&drm, crtc, &lut).expect("reapply lut"));
    assert_eq!(ctrl.active_blob_id(), Some(201));
    assert_eq!(drm.state.borrow().set_prop_calls.len(), 2);
}

#[test]
fn drm_gamma_controller_falls_back_to_legacy_set_gamma_and_resets_to_identity() {
    let drm = FakeGammaDrmDevice::new();
    let crtc = test_crtc(43);
    let mut ctrl = DrmGammaController::from_probed_for_test(None, 256);
    assert!(ctrl.supported());

    let mut warm = GammaLut::identity(256);
    warm.red[255] = 0xE000;
    warm.green[255] = 0xC000;
    warm.blue[255] = 0xA000;
    let expected = [warm.red.clone(), warm.green.clone(), warm.blue.clone()];
    assert!(
        ctrl.apply_lut(&drm, crtc, &warm)
            .expect("apply legacy gamma")
    );
    assert!(drm.state.borrow().created_blobs.is_empty());
    assert_eq!(
        drm.state.borrow().legacy_set_gamma_calls,
        [(43, expected.clone())]
    );

    // Deduplicated on repeat.
    assert!(
        ctrl.apply_lut(&drm, crtc, &warm)
            .expect("dedup legacy gamma")
    );
    assert_eq!(drm.state.borrow().legacy_set_gamma_calls.len(), 1);

    // Reset restores the full identity ramp on every channel.
    ctrl.reset(&drm, crtc);
    let identity = GammaLut::identity(256);
    assert_eq!(
        drm.state.borrow().legacy_set_gamma_calls,
        [
            (43, expected),
            (43, [identity.red, identity.green, identity.blue])
        ]
    );
}

fn make_pending_output_change(
    name: &str,
    enabled: bool,
    mirror_of: Option<&str>,
    tearing: kylver_gpu::TearingPolicy,
) -> crate::monitors::PendingOutputChange {
    crate::monitors::PendingOutputChange {
        name: name.to_owned(),
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 180,
        transform: 1,
        x: 1920,
        y: 0,
        enabled,
        mirror_of: mirror_of.map(str::to_owned),
        vrr: VrrMode::Off,
        tearing,
        hdr: false,
    }
}

#[test]
fn plan_drm_output_change_dispatch_targets_exact_output_and_handles_overflow_and_mirror() {
    use kylver_core::OutputId;

    use super::{
        DrmOutputChangeDispatchPlan, DrmOutputDispatchSlot, plan_drm_output_change_dispatch,
    };
    use crate::monitors::PendingOutputChange;

    let slot = |id, name: &str, active, scale_120| DrmOutputDispatchSlot {
        output_id: OutputId(id),
        name: name.to_owned(),
        has_crtc_slot: active,
        enabled: active,
        scale_120,
        transform: 0,
        mirror_of: None,
    };
    let slots = vec![
        slot(1, "DP-1", true, 120),
        slot(2, "HDMI-A-1", true, 180),
        slot(3, "DP-2", false, 120),
    ];
    let expected_update = |disable_crtc, mirror_of| DrmOutputChangeDispatchPlan::UpdateSlot {
        output_id: OutputId(2),
        disable_crtc,
        enable_crtc: false,
        scale_120: 180,
        transform: 1,
        mirror_of,
        tearing_policy: kylver_gpu::TearingPolicy::Fullscreen,
    };

    // 1. Disabling HDMI-A-1 targets ONLY OutputId(2) and clears mirror_of.
    let disable_hdmi = make_pending_output_change(
        "HDMI-A-1",
        false,
        Some("DP-1"),
        kylver_gpu::TearingPolicy::Fullscreen,
    );
    assert_eq!(
        plan_drm_output_change_dispatch(&slots, &disable_hdmi),
        expected_update(true, None)
    );

    // 2. Enabling mirror HDMI-A-1 -> DP-1 resolves OutputId(1) without touching DP-1.
    let mirror_hdmi = PendingOutputChange {
        enabled: true,
        ..disable_hdmi
    };
    assert_eq!(
        plan_drm_output_change_dispatch(&slots, &mirror_hdmi),
        expected_update(false, Some(OutputId(1)))
    );

    // 3. Overflow DP-2 triggers PromoteOverflow; unknown connector returns UnknownOutput.
    let enable_overflow =
        make_pending_output_change("DP-2", true, None, kylver_gpu::TearingPolicy::Always);
    assert_eq!(
        plan_drm_output_change_dispatch(&slots, &enable_overflow),
        DrmOutputChangeDispatchPlan::PromoteOverflow {
            output_id: OutputId(3)
        }
    );
    let unknown = PendingOutputChange {
        name: "VGA-1".to_owned(),
        ..enable_overflow
    };
    assert_eq!(
        plan_drm_output_change_dispatch(&slots, &unknown),
        DrmOutputChangeDispatchPlan::UnknownOutput
    );
}

#[test]
fn order_pending_output_changes_places_disables_before_enables_stably() {
    use super::order_pending_output_changes;

    let make = |name, enabled| {
        make_pending_output_change(name, enabled, None, kylver_gpu::TearingPolicy::Off)
    };
    let mut batch = vec![
        make("DP-1", true),
        make("DP-2", true),
        make("HDMI-A-1", false),
        make("DP-3", false),
    ];

    order_pending_output_changes(&mut batch);

    let ordered: Vec<(&str, bool)> = batch.iter().map(|c| (c.name.as_str(), c.enabled)).collect();
    assert_eq!(
        ordered,
        vec![
            ("HDMI-A-1", false),
            ("DP-3", false),
            ("DP-1", true),
            ("DP-2", true),
        ],
        "disables must execute before enables while preserving relative order within each group"
    );
}

#[test]
fn reconcile_disabled_slots_rescues_last_disabled_slot_and_demotes_crtc_mismatch() {
    use std::collections::HashMap;

    use super::{
        ConnectorCrtcCandidate, DisabledSlotReconcileAction, allocate_connector_crtcs,
        classify_disabled_slot_reconcile_action,
    };

    let c1 = test_crtc(1);
    let c2 = test_crtc(2);
    let dp1 = test_connector(101);
    let hdmi1 = test_connector(102);

    // 1. Last active monitor (`dp1`) disconnects; remaining disabled `hdmi1` (holding `c2`) is
    //    rescued by `allocate_connector_crtcs` onto `c2` -> `RescueInPlace`.
    let rescued_same_crtc: HashMap<_, _> = allocate_connector_crtcs(
        &[ConnectorCrtcCandidate {
            connector: hdmi1,
            name: "HDMI-A-1".to_owned(),
            possible_crtcs: vec![c2],
        }],
        &[],
    )
    .into_iter()
    .collect();
    assert_eq!(
        classify_disabled_slot_reconcile_action(hdmi1, c2, &rescued_same_crtc),
        DisabledSlotReconcileAction::RescueInPlace
    );

    // 2. Last active monitor (`dp1`) disconnects; remaining disabled `hdmi1` (holding `c2`) is
    //    rescued onto freed `c1` (different CRTC!) -> `DemoteToOverflow` so Step 3 recreates
    //    its `DrmSurface` cleanly on `c1`.
    let rescued_new_crtc: HashMap<_, _> = allocate_connector_crtcs(
        &[ConnectorCrtcCandidate {
            connector: hdmi1,
            name: "HDMI-A-1".to_owned(),
            possible_crtcs: vec![c1, c2],
        }],
        &[],
    )
    .into_iter()
    .collect();
    assert_eq!(rescued_new_crtc.get(&hdmi1), Some(&c1));
    assert_eq!(
        classify_disabled_slot_reconcile_action(hdmi1, c2, &rescued_new_crtc),
        DisabledSlotReconcileAction::DemoteToOverflow
    );

    // 3. Another active connector (`dp1`) claims disabled `hdmi1`'s CRTC `c2` ->
    //    `DemoteToOverflow`.
    let claimed_by_other = HashMap::from([(dp1, c2)]);
    assert_eq!(
        classify_disabled_slot_reconcile_action(hdmi1, c2, &claimed_by_other),
        DisabledSlotReconcileAction::DemoteToOverflow
    );

    // 4. Another active connector drives `c1` while disabled `hdmi1` remains unallocated on
    //    `c2` -> `KeepDisabled`.
    let keep_disabled = HashMap::from([(dp1, c1)]);
    assert_eq!(
        classify_disabled_slot_reconcile_action(hdmi1, c2, &keep_disabled),
        DisabledSlotReconcileAction::KeepDisabled
    );
}

#[test]
fn probe_plane_fb_damage_clips_prop_falls_back_cleanly_when_unsupported() {
    let dev = UnsupportedDrmDevice::new();
    let primary = plane::Handle::from(NonZeroU32::new(31).expect("non-zero plane"));
    assert_eq!(
        probe_plane_fb_damage_clips_prop(&dev, primary),
        None,
        "probing FB_DAMAGE_CLIPS on a driver/plane without support must fall back cleanly to None"
    );
}
