// SPDX-License-Identifier: MIT

use super::*;

fn make_memfd_with_bytes(name: &str, bytes: &[u8]) -> OwnedFd {
    let fd = memfd_create(name, MemfdFlags::CLOEXEC).expect("memfd_create");
    let mut file = File::from(fd);
    file.write_all(bytes).expect("write memfd bytes");
    OwnedFd::from(file)
}

#[derive(Default)]
pub(super) struct GammaControlLog {
    pub(super) gamma_size: Option<u32>,
    pub(super) failed: bool,
}

struct GammaCtrlObjData {
    log: Arc<Mutex<GammaControlLog>>,
}

impl ObjectData for GammaCtrlObjData {
    fn event(
        self: Arc<Self>,
        _backend: &Backend,
        msg: Message<ClientObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        let mut log = self.log.lock().expect("gamma ctrl log");
        match msg.opcode {
            0 => {
                if let Some(Argument::Uint(sz)) = msg.args.first() {
                    log.gamma_size = Some(*sz);
                }
            }
            1 => {
                log.failed = true;
            }
            _ => {}
        }
        None
    }

    fn destroyed(&self, _object_id: ClientObjectId) {}
}

#[derive(Default)]
pub(super) struct GammaTestClient {
    gamma_mgr_global: Option<(u32, u32)>,
    outputs: BTreeMap<u32, (WlOutput, String)>,
}

wayland_client::delegate_dispatch!(GammaTestClient: [WlRegistry: ()] => TestDispatch);
impl HandleEvent<WlRegistry> for GammaTestClient {
    fn handle(
        &mut self,
        event: wl_registry::Event,
        _: &(),
        (registry, qh): (&WlRegistry, &QueueHandle<Self>),
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            if interface == "zwlr_gamma_control_manager_v1" {
                self.gamma_mgr_global = Some((name, version));
            } else if interface == "wl_output" {
                let out = registry.bind::<WlOutput, _, _>(name, version.min(4), qh, name);
                self.outputs.insert(name, (out, String::new()));
            }
        }
    }
}

wayland_client::delegate_dispatch!(GammaTestClient: [WlOutput: u32] => TestDispatch);
impl HandleEvent<WlOutput, u32> for GammaTestClient {
    fn handle(
        &mut self,
        event: wl_output::Event,
        global_name: &u32,
        _: (&WlOutput, &QueueHandle<Self>),
    ) {
        if let wl_output::Event::Name { name } = event
            && let Some((_, stored)) = self.outputs.get_mut(global_name)
        {
            *stored = name;
        }
    }
}

pub(super) fn enable_night_light(state: &mut KylverState) {
    // Enable Night Light at 3400K and settle the smooth toggle ramp.
    let _ = state
        .apply_night_light_command(NightLightCommand::Set {
            temperature_k: Some(3400),
            mode: Some("manual".to_owned()),
            start_minute: None,
            end_minute: None,
            latitude_deg: None,
            longitude_deg: None,
            transition_mins: None,
        })
        .expect("night light set 3400K");
    let _ = state
        .apply_night_light_command(NightLightCommand::On)
        .expect("night light on");
    let _ = state
        .night_light
        .tick_at(Instant::now() + Duration::from_secs(5), 0, 0);

    let initial_nl = state
        .compositor_snapshot()
        .night_light
        .expect("night_light snapshot");
    assert!(initial_nl.active, "Night Light must be active");
    assert_eq!(initial_nl.effective_kelvin, 3400);
    assert!(initial_nl.yielded_outputs.is_empty());
}
impl Session<GammaTestClient> {
    pub(super) fn acquire_dp1(&self) -> (ClientObjectId, Arc<Mutex<GammaControlLog>>) {
        let (gamma_mgr_name, gamma_mgr_ver) = self
            .data
            .gamma_mgr_global
            .expect("zwlr_gamma_control_manager_v1 must be advertised");
        let dp1_wl_out = self
            .data
            .outputs
            .values()
            .find(|(_, name)| name == "DP-1")
            .map(|(out, _)| out.clone())
            .expect("DP-1 wl_output");

        let gamma_mgr_id = self
            .conn
            .backend()
            .send_request(
                Message {
                    sender_id: self.registry.id(),
                    opcode: 0,
                    args: vec![
                        Argument::Uint(gamma_mgr_name),
                        Argument::Str(Some(Box::new(
                            std::ffi::CString::new("zwlr_gamma_control_manager_v1")
                                .expect("cstring"),
                        ))),
                        Argument::Uint(gamma_mgr_ver.min(1)),
                        Argument::NewId(ClientObjectId::null()),
                    ]
                    .into(),
                },
                Some(Arc::new(management::NoopObjData)),
                Some((ServerGammaMgr::interface(), gamma_mgr_ver.min(1))),
            )
            .expect("bind zwlr_gamma_control_manager_v1");

        let ctrl_log = Arc::new(Mutex::new(GammaControlLog::default()));
        let ctrl_id = self
            .conn
            .backend()
            .send_request(
                Message {
                    sender_id: gamma_mgr_id,
                    opcode: 0, // get_gamma_control
                    args: vec![
                        Argument::NewId(ClientObjectId::null()),
                        Argument::Object(dp1_wl_out.id()),
                    ]
                    .into(),
                },
                Some(Arc::new(GammaCtrlObjData {
                    log: Arc::clone(&ctrl_log),
                })),
                Some((ServerGammaCtrl::interface(), 1)),
            )
            .expect("get_gamma_control on DP-1");

        (ctrl_id, ctrl_log)
    }
    pub(super) fn upload_lut(&self, ctrl_id: &ClientObjectId) -> OwnedFd {
        // Upload a valid 256-entry RGB gamma LUT (3 * 256 * 2 bytes).
        let mut lut_bytes = Vec::with_capacity(3 * 256 * 2);
        for _ch in 0..3 {
            for i in 0_u16..256 {
                lut_bytes.extend_from_slice(&(i * 257).to_ne_bytes());
            }
        }
        let lut_fd = make_memfd_with_bytes("kylver-gamma-lut", &lut_bytes);
        let _ = self
            .conn
            .backend()
            .send_request(
                Message {
                    sender_id: ctrl_id.clone(),
                    opcode: 0, // set_gamma(fd)
                    args: vec![Argument::Fd(lut_fd.as_raw_fd())].into(),
                },
                None,
                None,
            )
            .expect("set_gamma on DP-1");

        lut_fd
    }
    pub(super) fn destroy_control(&self, ctrl_id: ClientObjectId) {
        let _ = self
            .conn
            .backend()
            .send_request(
                Message {
                    sender_id: ctrl_id,
                    opcode: 1, // destroy
                    args: vec![].into(),
                },
                None,
                None,
            )
            .expect("destroy gamma control");
    }
}
pub(super) fn assert_dp1_yielded(state: &KylverState, dp1_id: OutputId, hdmi_id: OutputId) {
    // Assert DP-1 is yielded while HDMI-A-1 stays warm.
    let yielded_snap = state.compositor_snapshot();
    let nl_after_lut = yielded_snap.night_light.expect("night_light snapshot");
    assert_eq!(
        nl_after_lut.yielded_outputs,
        vec!["DP-1".to_owned()],
        "DP-1 must appear in yielded_outputs after gamma LUT upload"
    );
    assert!(
        yielded_snap
            .outputs
            .iter()
            .find(|o| o.name == "DP-1")
            .expect("DP-1 summary")
            .gamma_controlled
    );
    assert!(
        !yielded_snap
            .outputs
            .iter()
            .find(|o| o.name == "HDMI-A-1")
            .expect("HDMI-A-1 summary")
            .gamma_controlled
    );

    let dp1_plan = state.resolve_output_color_policy_for_night_light(dp1_id, false);
    let hdmi_plan = state.resolve_output_color_policy_for_night_light(hdmi_id, false);
    assert!(
        dp1_plan.shader_ctm.is_none() && dp1_plan.ctm_matrix.is_identity(),
        "DP-1 Night Light must yield while gamma control LUT is active"
    );
    assert!(
        hdmi_plan.shader_ctm.is_some(),
        "HDMI-A-1 must remain warm while only DP-1 is gamma controlled"
    );
}
pub(super) fn assert_dp1_resumed(state: &mut KylverState, dp1_id: OutputId) {
    let resumed_snap = state.compositor_snapshot();
    let nl_resumed = resumed_snap.night_light.expect("night_light snapshot");
    assert!(
        nl_resumed.yielded_outputs.is_empty(),
        "DP-1 must clear from yielded_outputs after destroy, got {:?}",
        nl_resumed.yielded_outputs
    );
    assert!(
        !resumed_snap
            .outputs
            .iter()
            .find(|o| o.name == "DP-1")
            .expect("DP-1 summary")
            .gamma_controlled
    );
    let resume_ids = state.gamma_control.take_night_light_resume_needed();
    assert!(
        resume_ids.contains(&dp1_id),
        "gamma_control must flag DP-1 for Night Light resumption"
    );
    let dp1_resumed_plan = state.resolve_output_color_policy_for_night_light(dp1_id, false);
    assert!(
        dp1_resumed_plan.shader_ctm.is_some(),
        "DP-1 must resume warm 3400K Night Light automatically after gamma control release"
    );
}
