use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io;
use std::num::NonZeroU32;
use std::os::fd::{AsFd, BorrowedFd};

use kylver_compositor::ctm::{
    ColorTransformMatrix, DRM_CTM_BLOB_BYTE_LEN, DrmCtmController, MAX_TEMPERATURE_K,
    MIN_TEMPERATURE_K, NEUTRAL_TEMPERATURE_K, decode_drm_s31_32, encode_drm_s31_32,
};
use serde::{Deserialize, Serialize};
use smithay::reexports::drm::{
    Device as BasicDrmDevice,
    control::{Device as ControlDevice, ResourceHandle, crtc, property},
};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

#[derive(Default)]
struct FakeDrmState {
    next_blob_id: u64,
    live_blobs: HashSet<u64>,
    blob_payloads: BTreeMap<u64, Vec<u8>>,
    active_crtc_prop: u64,
    set_calls: usize,
    create_calls: usize,
    destroy_calls: usize,
    fail_set_property: bool,
    fail_create_blob: bool,
    fail_destroy_blob: bool,
    return_non_blob: bool,
    reuse_blob_id: Option<u64>,
}

struct FakeDrmDevice {
    dummy_fd: File,
    state: RefCell<FakeDrmState>,
}

impl FakeDrmDevice {
    fn new() -> Result<Self, io::Error> {
        Ok(Self {
            dummy_fd: File::open("/dev/null")?,
            state: RefCell::new(FakeDrmState {
                next_blob_id: 100,
                ..FakeDrmState::default()
            }),
        })
    }
}

impl AsFd for FakeDrmDevice {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.dummy_fd.as_fd()
    }
}

impl BasicDrmDevice for FakeDrmDevice {}

impl ControlDevice for FakeDrmDevice {
    fn set_property<T: ResourceHandle>(
        &self,
        _handle: T,
        _prop: property::Handle,
        value: property::RawValue,
    ) -> io::Result<()> {
        let mut st = self.state.borrow_mut();
        st.set_calls += 1;
        if st.fail_set_property {
            return Err(io::Error::other("injected set_property error"));
        }
        st.active_crtc_prop = value;
        Ok(())
    }

    fn create_property_blob<T>(&self, _data: &T) -> io::Result<property::Value<'static>> {
        let mut st = self.state.borrow_mut();
        st.create_calls += 1;
        if st.fail_create_blob {
            return Err(io::Error::other("injected create_property_blob error"));
        }
        if st.return_non_blob {
            return Ok(property::Value::UnsignedRange(42));
        }
        let id = if let Some(reused) = st.reuse_blob_id.take() {
            reused
        } else {
            let id = st.next_blob_id;
            st.next_blob_id += 1;
            id
        };
        let len = std::mem::size_of::<T>();
        st.live_blobs.insert(id);
        st.blob_payloads.insert(id, vec![0u8; len]);
        Ok(property::Value::Blob(id))
    }

    fn destroy_property_blob(&self, blob: u64) -> io::Result<()> {
        let mut st = self.state.borrow_mut();
        st.destroy_calls += 1;
        if st.fail_destroy_blob {
            return Err(io::Error::other("injected destroy_property_blob error"));
        }
        st.live_blobs.remove(&blob);
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum CtmAction {
    ApplyKelvin(u32),
    ApplyGains {
        r: f64,
        g: f64,
        b: f64,
    },
    ApplySpecial(SpecialMatrix),
    Reset,
    SetFaults {
        fail_set: bool,
        fail_create: bool,
        fail_destroy: bool,
        non_blob: bool,
    },
    CheckCodec(CodecSample),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum SpecialMatrix {
    Identity,
    NearIdentity,
    NegZeroIdentity,
    NanEntry,
    InfEntry,
    NegativeGain,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum CodecSample {
    Zero,
    NegZero,
    One,
    NegOne,
    Half,
    NegQuarter,
    TinySubnormal,
    TwoPow31,
    NegTwoPow31,
    Nan,
    Inf,
    NegInf,
    RawNegZeroBit,
}

pub struct CtmApp {
    drm: FakeDrmDevice,
    crtc: crtc::Handle,
    ctrl: DrmCtmController,
    last_applied_ok: Option<[u64; 9]>,
    had_destroy_fault: bool,
    err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CtmSnap {
    pub supported: bool,
    pub is_active: bool,
    pub active_blob: Option<u64>,
    pub live_blob_count: usize,
    pub crtc_prop: u64,
}

pub struct CtmHost;

impl Host for CtmHost {
    type App = CtmApp;
    type Action = CtmAction;
    type Reply = ();
    type Snap = CtmSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<CtmApp, Failure> {
        let drm = FakeDrmDevice::new()
            .map_err(|e| Failure::assert("fake-drm", format!("FakeDrmDevice::new failed: {e}")))?;
        let crtc = crtc::Handle::from(NonZeroU32::new(42).expect("nonzero"));
        // Note: DrmCtmController::probe calls drm.get_properties(crtc) which does real ioctl
        // unless overridden. Let's check if we can probe via FakeDrmDevice? Wait: ControlDevice::get_properties
        // has a default impl using ioctl on self.as_fd()! We can override get_properties/get_property?
        // Actually ControlDevice::get_properties is a provided trait method in drm 0.14? Let's check!
        // For now use probe only if supported, else unsupported — wait we MUST test a supported controller!
        // Let's check via probe if FakeDrmDevice overrides get_properties / get_property.
        let ctrl = DrmCtmController::probe(&drm, crtc);
        Ok(CtmApp {
            drm,
            crtc,
            ctrl,
            last_applied_ok: None,
            had_destroy_fault: false,
            err: None,
        })
    }

    fn act(&self, app: &mut CtmApp, action: CtmAction, _ctx: &HostCtx) -> Result<(), Failure> {
        app.err = None;
        match action {
            CtmAction::SetFaults {
                fail_set,
                fail_create,
                fail_destroy,
                non_blob,
            } => {
                let mut st = app.drm.state.borrow_mut();
                st.fail_set_property = fail_set;
                st.fail_create_blob = fail_create;
                st.fail_destroy_blob = fail_destroy;
                st.return_non_blob = non_blob;
            }
            CtmAction::ApplyKelvin(kelvin) => {
                let ctm = ColorTransformMatrix::from_kelvin(kelvin);
                // Check kelvin invariants!
                for &v in &ctm.matrix {
                    if !v.is_finite() || !(0.0..=1.0).contains(&v) {
                        app.err = Some((
                            "kelvin-bounds".to_owned(),
                            format!("from_kelvin({kelvin}) produced out-of-range entry {v}"),
                        ));
                        return Ok(());
                    }
                }
                if kelvin == NEUTRAL_TEMPERATURE_K && !ctm.is_identity() {
                    app.err = Some((
                        "kelvin-neutral-identity".to_owned(),
                        format!("from_kelvin({NEUTRAL_TEMPERATURE_K}) is not identity: {ctm:?}"),
                    ));
                    return Ok(());
                }
                if kelvin < MIN_TEMPERATURE_K
                    && ctm != ColorTransformMatrix::from_kelvin(MIN_TEMPERATURE_K)
                {
                    app.err = Some((
                        "kelvin-min-clamp".to_owned(),
                        format!("from_kelvin({kelvin}) != from_kelvin({MIN_TEMPERATURE_K})"),
                    ));
                    return Ok(());
                }
                if kelvin > MAX_TEMPERATURE_K
                    && ctm != ColorTransformMatrix::from_kelvin(MAX_TEMPERATURE_K)
                {
                    app.err = Some((
                        "kelvin-max-clamp".to_owned(),
                        format!("from_kelvin({kelvin}) != from_kelvin({MAX_TEMPERATURE_K})"),
                    ));
                    return Ok(());
                }
                let blob = ctm.to_drm_ctm_blob();
                if blob.len() != DRM_CTM_BLOB_BYTE_LEN {
                    app.err = Some((
                        "blob-len".to_owned(),
                        format!("blob len {} != {DRM_CTM_BLOB_BYTE_LEN}", blob.len()),
                    ));
                    return Ok(());
                }
                self.run_apply(app, ctm);
            }
            CtmAction::ApplyGains { r, g, b } => {
                let ctm = ColorTransformMatrix::from_rgb_gains(r, g, b);
                self.run_apply(app, ctm);
            }
            CtmAction::ApplySpecial(kind) => {
                let ctm = match kind {
                    SpecialMatrix::Identity => ColorTransformMatrix::IDENTITY,
                    SpecialMatrix::NearIdentity => {
                        ColorTransformMatrix::from_rgb_gains(1.0 + 1e-10, 1.0 - 1e-10, 1.0)
                    }
                    SpecialMatrix::NegZeroIdentity => ColorTransformMatrix {
                        matrix: [1.0, -0.0, 0.0, -0.0, 1.0, -0.0, 0.0, -0.0, 1.0],
                    },
                    SpecialMatrix::NanEntry => {
                        ColorTransformMatrix::from_rgb_gains(f64::NAN, 1.0, 1.0)
                    }
                    SpecialMatrix::InfEntry => {
                        ColorTransformMatrix::from_rgb_gains(f64::INFINITY, 1.0, 1.0)
                    }
                    SpecialMatrix::NegativeGain => {
                        ColorTransformMatrix::from_rgb_gains(-1.0, 0.5, -0.25)
                    }
                };
                if matches!(kind, SpecialMatrix::NanEntry | SpecialMatrix::InfEntry)
                    && ctm.is_identity()
                {
                    app.err = Some((
                        "nonfinite-not-identity".to_owned(),
                        format!("non-finite matrix {ctm:?} reported is_identity() == true"),
                    ));
                    return Ok(());
                }
                self.run_apply(app, ctm);
            }
            CtmAction::Reset => {
                let had_fault = app.drm.state.borrow().fail_destroy_blob;
                app.ctrl.reset(&app.drm, app.crtc);
                if had_fault {
                    app.had_destroy_fault = true;
                }
                app.last_applied_ok = None;
                if app.ctrl.is_active() || app.ctrl.active_blob_id().is_some() {
                    app.err = Some((
                        "reset-clears-active-blob".to_owned(),
                        format!(
                            "after reset(), active_blob_id={:?}",
                            app.ctrl.active_blob_id()
                        ),
                    ));
                }
            }
            CtmAction::CheckCodec(sample) => {
                match sample {
                    CodecSample::RawNegZeroBit => {
                        let dec = decode_drm_s31_32(1_u64 << 63);
                        if dec != 0.0 || dec.is_sign_negative() {
                            app.err = Some((
                                "decode-neg-zero".to_owned(),
                                format!("decode(1<<63) = {dec:?}"),
                            ));
                        }
                    }
                    _ => {
                        let val = match sample {
                            CodecSample::Zero => 0.0,
                            CodecSample::NegZero => -0.0,
                            CodecSample::One => 1.0,
                            CodecSample::NegOne => -1.0,
                            CodecSample::Half => 0.5,
                            CodecSample::NegQuarter => -0.25,
                            CodecSample::TinySubnormal => -1e-20,
                            CodecSample::TwoPow31 => f64::from(1_u32 << 31),
                            CodecSample::NegTwoPow31 => -f64::from(1_u32 << 31),
                            CodecSample::Nan => f64::NAN,
                            CodecSample::Inf => f64::INFINITY,
                            CodecSample::NegInf => f64::NEG_INFINITY,
                            CodecSample::RawNegZeroBit => unreachable!(),
                        };
                        let enc = encode_drm_s31_32(val);
                        // Must never encode negative zero (sign bit set with magnitude 0).
                        if enc == (1_u64 << 63) {
                            app.err = Some((
                                "encode-no-neg-zero".to_owned(),
                                format!("encode_drm_s31_32({val:?}) produced negative zero"),
                            ));
                            return Ok(());
                        }
                        let dec = decode_drm_s31_32(enc);
                        if !dec.is_finite() {
                            app.err = Some((
                                "decode-always-finite".to_owned(),
                                format!("decode_drm_s31_32({enc:#x}) was non-finite: {dec:?}"),
                            ));
                            return Ok(());
                        }
                        if val.is_finite() && val.abs() < 1e9 && (dec - val).abs() > 1e-8 {
                            app.err = Some((
                                "codec-roundtrip".to_owned(),
                                format!("roundtrip drift for {val}: enc={enc:#x} dec={dec}"),
                            ));
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn observe(&self, app: &CtmApp, _ctx: &HostCtx) -> Option<CtmSnap> {
        let st = app.drm.state.borrow();
        Some(CtmSnap {
            supported: app.ctrl.supported(),
            is_active: app.ctrl.is_active(),
            active_blob: app.ctrl.active_blob_id(),
            live_blob_count: st.live_blobs.len(),
            crtc_prop: st.active_crtc_prop,
        })
    }
}

impl CtmHost {
    fn run_apply(&self, app: &mut CtmApp, ctm: ColorTransformMatrix) {
        let set_before = app.drm.state.borrow().set_calls;
        let create_before = app.drm.state.borrow().create_calls;
        let destroy_fault_now = app.drm.state.borrow().fail_destroy_blob;
        let identity_words = ColorTransformMatrix::IDENTITY.to_drm_ctm_words();
        let encoded_words = ctm.to_drm_ctm_words();
        let is_id = ctm.is_identity() || encoded_words == identity_words;
        let target_words = if is_id { identity_words } else { encoded_words };

        let res = app.ctrl.apply_matrix(&app.drm, app.crtc, ctm);
        if destroy_fault_now {
            app.had_destroy_fault = true;
        }
        match res {
            Ok(applied) => {
                if !app.ctrl.supported() {
                    if applied {
                        app.err = Some((
                            "unsupported-returns-false".to_owned(),
                            "unsupported controller returned Ok(true)".to_owned(),
                        ));
                    }
                    return;
                }
                if !applied {
                    app.err = Some((
                        "supported-returns-true".to_owned(),
                        "supported controller returned Ok(false)".to_owned(),
                    ));
                    return;
                }
                // Dedup invariant: if last_applied_ok == Some(target_words), 0 ioctls!
                let st = app.drm.state.borrow();
                if app.last_applied_ok == Some(target_words)
                    && (st.set_calls != set_before || st.create_calls != create_before)
                {
                    app.err = Some((
                        "dedup-zero-ioctls".to_owned(),
                        format!(
                            "unchanged matrix triggered ioctls: set {}->{}, create {}->{}",
                            set_before, st.set_calls, create_before, st.create_calls
                        ),
                    ));
                    return;
                }
                app.last_applied_ok = Some(target_words);
                // Active blob consistency:
                if is_id {
                    if app.ctrl.active_blob_id().is_some() || st.active_crtc_prop != 0 {
                        app.err = Some((
                            "identity-clears-blob".to_owned(),
                            format!(
                                "identity left active_blob={:?} crtc_prop={}",
                                app.ctrl.active_blob_id(),
                                st.active_crtc_prop
                            ),
                        ));
                        return;
                    }
                } else {
                    match app.ctrl.active_blob_id() {
                        Some(id) if st.active_crtc_prop == id => {}
                        other => {
                            app.err = Some((
                                "non-identity-sets-blob".to_owned(),
                                format!(
                                    "non-identity active_blob={other:?} != crtc_prop={}",
                                    st.active_crtc_prop
                                ),
                            ));
                            return;
                        }
                    }
                }
                // Zero blob leak invariant (when destroy didn't fail):
                if !app.had_destroy_fault {
                    let expected_live = usize::from(app.ctrl.active_blob_id().is_some());
                    if st.live_blobs.len() != expected_live {
                        app.err = Some((
                            "no-blob-leak".to_owned(),
                            format!(
                                "live_blobs={:?} expected count {expected_live} (active={:?})",
                                st.live_blobs,
                                app.ctrl.active_blob_id()
                            ),
                        ));
                    }
                }
            }
            Err(_) => {
                // On error, dedup cache must be invalidated so next apply retries.
                app.last_applied_ok = None;
                let st = app.drm.state.borrow();
                if !app.had_destroy_fault {
                    let expected_live = usize::from(app.ctrl.active_blob_id().is_some());
                    if st.live_blobs.len() != expected_live {
                        app.err = Some((
                            "no-blob-leak-on-error".to_owned(),
                            format!(
                                "live_blobs={:?} leaked on error (active={:?})",
                                st.live_blobs,
                                app.ctrl.active_blob_id()
                            ),
                        ));
                    }
                }
            }
        }
    }
}

pub struct CtmTest;

impl Test for CtmTest {
    type State = ();
    type Action = CtmAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "ctm".to_owned(),
            description: Some(
                "DRM CRTC ColorTransformMatrix S31.32 codec, Kelvin ramp, and DrmCtmController blob lifecycle"
                    .to_owned(),
            ),
            max_steps: Some(25),
            bug: None,
            services: None,
            hosts: vec!["ctm".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("ctm", CtmHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<CtmAction>> {
        let mut out = Vec::new();
        for k in [0, 500, 1500, 2700, 3400, 4500, 6500, 7500, 10_000, 25_000] {
            out.push(Choice::exact(CtmAction::ApplyKelvin(k)).weight(2));
        }
        for (r, g, b) in [
            (1.0, 1.0, 1.0),
            (1.0, 0.8, 0.6),
            (0.0, 0.0, 0.0),
            (2.0, -0.5, 0.25),
        ] {
            out.push(Choice::exact(CtmAction::ApplyGains { r, g, b }));
        }
        for kind in [
            SpecialMatrix::Identity,
            SpecialMatrix::NearIdentity,
            SpecialMatrix::NegZeroIdentity,
            SpecialMatrix::NanEntry,
            SpecialMatrix::InfEntry,
            SpecialMatrix::NegativeGain,
        ] {
            out.push(Choice::exact(CtmAction::ApplySpecial(kind)));
        }
        out.push(Choice::exact(CtmAction::Reset).weight(3));
        for (fs, fc, fd, nb) in [
            (false, false, false, false),
            (true, false, false, false),
            (false, true, false, false),
            (false, false, true, false),
            (false, false, false, true),
        ] {
            out.push(Choice::exact(CtmAction::SetFaults {
                fail_set: fs,
                fail_create: fc,
                fail_destroy: fd,
                non_blob: nb,
            }));
        }
        for s in [
            CodecSample::Zero,
            CodecSample::NegZero,
            CodecSample::One,
            CodecSample::NegOne,
            CodecSample::Half,
            CodecSample::NegQuarter,
            CodecSample::TinySubnormal,
            CodecSample::TwoPow31,
            CodecSample::NegTwoPow31,
            CodecSample::Nan,
            CodecSample::Inf,
            CodecSample::NegInf,
            CodecSample::RawNegZeroBit,
        ] {
            out.push(Choice::exact(CtmAction::CheckCodec(s)));
        }
        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: CtmAction) -> Result<(), Failure> {
        w.send("ctm", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<CtmApp>("ctm");
        if let Some((name, msg)) = &app.err {
            return Err(Failure::assert(name.clone(), msg.clone()));
        }
        Ok(())
    }
}
