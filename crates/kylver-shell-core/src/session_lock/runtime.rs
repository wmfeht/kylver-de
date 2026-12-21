// SPDX-License-Identifier: MIT

//! Event loop setup, authentication and lock teardown.

use super::*;

impl WaylandLockState {
    fn initial_runtime_config(locker: &NativeSessionLocker) -> LockRuntimeConfig {
        let mut config = locker.config.clone();
        config.media = locker.current_media();
        config
    }

    fn load_wallpaper_assets(
        config: &LockRuntimeConfig,
    ) -> (WallpaperBackdrop, LockWallpaperCache) {
        let bg_rgba = images::surface_base_rgba(&config.tokens);
        let backdrop =
            WallpaperBackdrop::from_path(config.wallpaper_path.clone()).with_bg_rgba(bg_rgba);
        let output_wallpapers = LockWallpaperCache::from_output_map(
            config
                .output_wallpapers
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        )
        .with_bg_rgba(bg_rgba);
        (backdrop, output_wallpapers)
    }

    pub(super) fn new(
        locker: &NativeSessionLocker,
        conn: &Connection,
        loop_handle: LoopHandle<'static, Self>,
        pam_worker: PamAuthWorker,
    ) -> Self {
        let avatar = locker
            .config
            .avatar_path
            .as_deref()
            .and_then(|p| load_bounded_avatar(p, 112));
        let (backdrop, output_wallpapers) = Self::load_wallpaper_assets(&locker.config);
        let config = Self::initial_runtime_config(locker);
        let initial_xkb_layout = config.initial_xkb_layout.clone();

        Self {
            conn: conn.clone(),
            display: conn.display(),
            loop_handle,
            shared: Arc::clone(&locker.state),
            config,
            view_fn: locker.view_fn,
            font_setup: locker.font_setup.clone(),
            power_executor: Arc::clone(&locker.power_executor),
            media: Arc::clone(&locker.media),
            pam_worker,
            next_pam_req_id: AtomicU64::new(1),
            active_pam_req_id: None,
            backdrop,
            output_wallpapers,
            avatar,
            compositor: None,
            shm: None,
            rune_manager: None,
            fractional_scale_manager: None,
            seat: None,
            keyboard: None,
            pointer: None,
            lock_manager: None,
            session_lock: None,
            received_locked_event: false,
            rejected_before_lock: false,
            unlock_sync_started: None,
            unlock_sync_cb: None,
            should_exit: false,
            outputs: BTreeMap::new(),
            surfaces: HashMap::new(),
            surface_id_to_output: HashMap::new(),
            pointer_output_id: None,
            pointer_pos: (0.0, 0.0),
            xkb_context: xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
            xkb_keymap: None,
            xkb_state: None,
            xkb_layout_name: initial_xkb_layout,
            repeat_rate: DEFAULT_KEY_REPEAT_RATE,
            repeat_delay_ms: DEFAULT_KEY_REPEAT_DELAY_MS,
            repeat_key: None,
            repeat_timer_token: None,
            compositor_sends_repeat: false,
            shake: LockShakeAnimation::new(),
            power_confirm: PowerConfirmState::new(),
            anim_timer_token: None,
            frame_ack_timeout: locker.frame_ack_timeout,
            frame_ack_timer_token: None,
            last_frame_at: Instant::now(),
        }
    }

    pub(super) fn current_media(&self) -> Option<LockMediaInfo> {
        self.media.current()
    }

    pub(super) fn machine(&self) -> std::sync::MutexGuard<'_, LockStateMachine> {
        self.shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn request_surfaces(
        &mut self,
        qh: &QueueHandle<Self>,
    ) -> Result<(), SessionLockError> {
        let Some(lock_manager) = self.lock_manager.clone() else {
            self.cleanup_globals();
            self.record_error("Wayland compositor does not advertise ext_session_lock_manager_v1");
            return Err(SessionLockError::MissingGlobal {
                global: "ext_session_lock_manager_v1",
            });
        };
        if self.compositor.is_none() {
            self.cleanup_globals();
            self.record_error("Wayland compositor does not advertise wl_compositor");
            return Err(SessionLockError::MissingGlobal {
                global: "wl_compositor",
            });
        }
        if self.rune_manager.is_none() && self.shm.is_none() {
            self.cleanup_globals();
            self.record_error(
                "Wayland compositor advertises neither kylver_rune_surface_manager_v1 nor wl_shm",
            );
            return Err(SessionLockError::MissingGlobal { global: "wl_shm" });
        }

        // Request the session lock and create lock surfaces for all connected outputs.
        let session_lock = lock_manager.lock(qh, ());
        self.session_lock = Some(session_lock);
        let initial_outputs: Vec<u32> = self.outputs.keys().copied().collect();
        for out_id in initial_outputs {
            self.create_surface_for_output(out_id, qh);
        }
        let _ = self.conn.flush();
        Ok(())
    }

    pub(super) fn register_wake_sources(
        &self,
        wake_rx: channel::Channel<LockerEvent>,
        qh: &QueueHandle<Self>,
    ) -> Result<(), SessionLockError> {
        // Channel source waking the event loop when PAM worker finishes.
        let qh_chan = qh.clone();
        self.loop_handle
            .insert_source(wake_rx, move |event, _, st| {
                if let channel::Event::Msg(msg) = event {
                    match msg {
                        LockerEvent::PamReady => st.drain_pam_responses(&qh_chan),
                        LockerEvent::MediaUpdated => st.repaint_all_surfaces(&qh_chan),
                    }
                }
            })
            .map_err(|e| calloop::Error::OtherError(Box::new(e.error)))?;

        // Minute-aligned wall-clock timer (1 wakeup/min while idle).
        let qh_clock = qh.clone();
        self.loop_handle
            .insert_source(
                Timer::from_duration(duration_until_next_minute()),
                move |_, _, st| {
                    if st.should_exit {
                        return TimeoutAction::Drop;
                    }
                    st.repaint_all_surfaces(&qh_clock);
                    TimeoutAction::ToDuration(duration_until_next_minute())
                },
            )
            .map_err(|e| calloop::Error::OtherError(Box::new(e.error)))?;
        Ok(())
    }

    pub(super) fn dispatch_until_exit(
        &mut self,
        event_loop: &mut EventLoop<'static, Self>,
        qh: &QueueHandle<Self>,
    ) -> Result<(), SessionLockError> {
        while !self.should_exit {
            let wait = if self.unlock_sync_started.is_some() {
                Some(Duration::from_millis(25))
            } else {
                Some(Duration::from_secs(5))
            };
            event_loop.dispatch(wait, self)?;
            self.reap_retired_buffers();
            self.drain_pam_responses(qh);
            if let Some(started) = self.unlock_sync_started
                && started.elapsed() >= UNLOCK_SYNC_TIMEOUT
            {
                self.should_exit = true;
            }
            let _ = self.conn.flush();
        }
        Ok(())
    }

    fn record_error(&self, message: &str) {
        self.machine().on_runtime_error(message);
    }

    fn ensure_animation_timer(&mut self, qh: &QueueHandle<Self>) {
        if self.anim_timer_token.is_some() || self.should_exit {
            return;
        }
        let qh_anim = qh.clone();
        let timer = Timer::from_duration(ANIMATION_TICK);
        if let Ok(token) = self
            .loop_handle
            .insert_source(timer, move |_, _, st| st.animation_tick(&qh_anim))
        {
            self.anim_timer_token = Some(token);
        }
    }

    fn animation_tick(&mut self, qh: &QueueHandle<Self>) -> TimeoutAction {
        if self.should_exit {
            self.anim_timer_token = None;
            return TimeoutAction::Drop;
        }
        let now = Instant::now();
        let shake_active = self.shake.is_active(now);
        let shake_finished = self.shake.finish_if_elapsed(now);
        let confirm_expired = self.power_confirm.expire_if_needed(now);
        let confirm_active = self.power_confirm.armed_action(now).is_some();

        let shake_changed = shake_active || shake_finished;
        if shake_changed || confirm_expired {
            self.repaint_primary_surface(qh);
        }
        if shake_active || confirm_active {
            TimeoutAction::ToDuration(ANIMATION_TICK)
        } else {
            self.anim_timer_token = None;
            TimeoutAction::Drop
        }
    }

    pub(super) fn submit_password(&mut self, qh: &QueueHandle<Self>) {
        self.cancel_key_repeat();
        let submitted = self.machine().on_submit();
        let Some(secret) = submitted else {
            return;
        };
        let req_id = self.next_pam_req_id.fetch_add(1, Ordering::AcqRel);
        self.active_pam_req_id = Some(req_id);
        self.repaint_primary_surface(qh);
        if let Err(err) = self
            .pam_worker
            .submit(req_id, self.config.username.clone(), secret)
        {
            self.active_pam_req_id = None;
            self.apply_pam_result(PamAuthResult::Error(err.to_string()), qh);
        }
    }

    fn drain_pam_responses(&mut self, qh: &QueueHandle<Self>) {
        while let Ok(resp) = self.pam_worker.try_recv() {
            if self.active_pam_req_id == Some(resp.request_id) {
                self.active_pam_req_id = None;
                self.apply_pam_result(resp.result, qh);
            }
        }
    }

    fn apply_pam_result(&mut self, result: PamAuthResult, qh: &QueueHandle<Self>) {
        let outcome = self.machine().on_pam_result(result);

        match outcome {
            LockAuthOutcome::Unlock => {
                self.shake.clear();
                self.power_confirm.cancel();
                self.destroy_surfaces_and_unlock();
                self.unlock_sync_started = Some(Instant::now());
                self.unlock_sync_cb = Some(self.display.sync(qh, ()));
                let _ = self.conn.flush();
            }
            LockAuthOutcome::Failed | LockAuthOutcome::LockedOut | LockAuthOutcome::Error => {
                self.shake.trigger(Instant::now());
                self.ensure_animation_timer(qh);
                self.repaint_primary_surface(qh);
            }
            LockAuthOutcome::Ignored => {}
        }
    }

    fn dispatch_media_command(&self, command: LockMediaCommand) {
        self.media.dispatch(command);
    }

    fn handle_power_tap(
        &mut self,
        power_action: LockPowerAction,
        now: Instant,
        qh: &QueueHandle<Self>,
    ) -> bool {
        match self.power_confirm.tap(power_action, now) {
            PowerTapOutcome::Armed(_) => {
                self.ensure_animation_timer(qh);
                true
            }
            PowerTapOutcome::Execute(confirmed) => {
                (self.power_executor)(confirmed);
                true
            }
        }
    }

    pub(super) fn handle_ui_actions(&mut self, actions: Vec<LockUiAction>, qh: &QueueHandle<Self>) {
        if actions.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut needs_repaint = false;
        for action in actions {
            match action {
                LockUiAction::SubmitPassword => self.submit_password(qh),
                LockUiAction::PowerTap(power_action) => {
                    needs_repaint |= self.handle_power_tap(power_action, now, qh);
                }
                LockUiAction::DismissPowerConfirm => {
                    needs_repaint |= self.power_confirm.cancel();
                }
                LockUiAction::MediaCommand(command) => self.dispatch_media_command(command),
            }
        }
        if needs_repaint {
            self.repaint_primary_surface(qh);
        }
    }

    /// Explicit unlock path invoked ONLY after PAM authentication succeeds.
    fn destroy_surfaces_and_unlock(&mut self) {
        self.cancel_timers();
        if let Some(lock) = self.session_lock.take()
            && self.received_locked_event
        {
            lock.unlock_and_destroy();
        }
        self.destroy_surfaces();
    }

    /// Cleanup path invoked after `ext_session_lock_v1::Event::Finished`.
    pub(super) fn destroy_surfaces_after_finished(&mut self) {
        self.cancel_timers();
        if let Some(lock) = self.session_lock.take()
            && !self.received_locked_event
        {
            lock.destroy();
        }
        self.destroy_surfaces();
    }

    fn destroy_surfaces(&mut self) {
        self.surface_id_to_output.clear();
        let drained: Vec<LockSurfaceSlot> = self.surfaces.drain().map(|(_, s)| s).collect();
        for slot in drained {
            slot.destroy();
        }
    }

    fn cancel_timers(&mut self) {
        self.cancel_key_repeat();
        if let Some(token) = self.anim_timer_token.take() {
            self.loop_handle.remove(token);
        }
        if let Some(token) = self.frame_ack_timer_token.take() {
            self.loop_handle.remove(token);
        }
    }

    fn release_seat(&mut self) {
        if let Some(kb) = self.keyboard.take() {
            release_keyboard(kb);
        }
        if let Some(ptr) = self.pointer.take() {
            release_pointer(ptr);
        }
        if let Some(seat) = self.seat.take()
            && seat.version() >= 5
        {
            seat.release();
        }
    }

    pub(super) fn cleanup_globals(&mut self) {
        self.cancel_timers();
        self.release_seat();
        for (_, out) in std::mem::take(&mut self.outputs) {
            if out.wl_output.version() >= 3 {
                out.wl_output.release();
            }
        }
        if let Some(mgr) = self.rune_manager.take() {
            mgr.destroy();
        }
        if let Some(mgr) = self.fractional_scale_manager.take() {
            mgr.destroy();
        }
        if let Some(mgr) = self.lock_manager.take() {
            mgr.destroy();
        }
    }
}
