// SPDX-License-Identifier: MIT

use super::*;
use super::{
    pointer_focus::wayland::{TestClient, settle},
    tablet_delivery::{TabletClient, backend::Sample},
};
use smithay::backend::input::{
    ProximityState::{In, Out},
    TabletToolTipState::{Down, Up},
};
use wayland_protocols::wp::tablet::zv2::client::zwp_tablet_tool_v2::Event as ToolEvent;

struct PressureTest {
    display: Display<KylverState>,
    state: KylverState,
    client: TestClient<TabletClient>,
}

impl PressureTest {
    fn new() -> Self {
        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-tablet-pressure-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("state");
        let mut client = TestClient::new(&display, TabletClient::tablet_only());
        client.pump(&mut display, &mut state, 8);
        let qh = client.handle();
        client.data.bind_tablet_seat(&qh);
        let window = client.data.window(&qh);
        window.surface.commit();
        client.pump(&mut display, &mut state, 8);
        let (pool, buffer) = client.data.buffer(&qh, c"kylver-tablet-pressure-buf");
        pool.destroy();
        window.attach(&buffer);
        client.pump(&mut display, &mut state, 8);
        let win_id = *state.windows.keys().next().expect("mapped window");
        state.dispatch(Action::ToggleFloating { id: win_id });
        state.dispatch(Action::SetFloatingRect {
            id: win_id,
            rect: Rect::new(50.0, 50.0, 500.0, 400.0),
        });
        settle(&mut state);
        Self {
            display,
            state,
            client,
        }
    }

    fn take_events(&mut self) -> Vec<ToolEvent> {
        self.client.pump(&mut self.display, &mut self.state, 8);
        std::mem::take(&mut self.client.data.events)
    }

    fn check_implicit_zero(&mut self) {
        Sample::pressure(10_000, None).proximity(&mut self.state, In);
        Sample::pressure(20_000, Some(0.6)).tip(&mut self.state, Down);
        Sample::pressure(30_000, Some(0.8)).axis(&mut self.state, Down);
        Sample::pressure(40_000, None).tip(&mut self.state, Up);
        let events = self.take_events();
        let up = events
            .iter()
            .position(|e| matches!(e, ToolEvent::Up))
            .expect("must emit Up");
        assert_eq!(
            pressures(&events).filter(|&p| p == 0).count(),
            1,
            "expected exactly one zero: {events:?}"
        );
        assert!(
            pressures(&events[..up]).any(|p| p == 0),
            "Pressure(0) must precede Up: {events:?}"
        );
    }

    fn check_explicit_zero(&mut self) {
        Sample::pressure(50_000, Some(0.5)).tip(&mut self.state, Down);
        Sample::pressure(60_000, Some(0.0)).axis(&mut self.state, Down);
        Sample::pressure(70_000, None).tip(&mut self.state, Up);
        let events = self.take_events();
        assert_eq!(
            pressures(&events).filter(|&p| p == 0).count(),
            1,
            "tip-up must not repeat an axis zero: {events:?}"
        );
    }

    fn check_dry_stroke(&mut self, down: u64, up: u64) {
        Sample::pressure(down, None).tip(&mut self.state, Down);
        Sample::pressure(up, None).tip(&mut self.state, Up);
        let events = self.take_events();
        assert!(
            pressures(&events).next().is_none(),
            "unexpected pressure on dry stroke at {down}: {events:?}"
        );
    }

    fn check_residual_pressure(&mut self) {
        Sample::pressure(100_000, Some(0.7)).tip(&mut self.state, Down);
        Sample::pressure(110_000, Some(0.05)).tip(&mut self.state, Up);
        let events = self.take_events();
        assert_eq!(
            pressures(&events).next_back(),
            Some(0),
            "tip-up must override residual pressure: {events:?}"
        );
    }

    fn check_proximity_reset(&mut self) {
        Sample::pressure(120_000, Some(0.9)).tip(&mut self.state, Down);
        Sample::pressure(130_000, None).proximity(&mut self.state, Out);
        self.take_events();
        Sample::pressure(140_000, None).proximity(&mut self.state, In);
        self.check_dry_stroke(150_000, 160_000);
    }
}

fn pressures(events: &[ToolEvent]) -> impl DoubleEndedIterator<Item = u32> {
    events.iter().filter_map(|e| match e {
        ToolEvent::Pressure { pressure } => Some(*pressure),
        _ => None,
    })
}

#[test]
fn tablet_tip_up_emits_zero_pressure_before_up_when_last_pressure_nonzero() {
    let mut test = PressureTest::new();
    test.check_implicit_zero();
    test.check_explicit_zero();
    test.check_dry_stroke(80_000, 90_000);
    test.check_residual_pressure();
    test.check_proximity_reset();
}
