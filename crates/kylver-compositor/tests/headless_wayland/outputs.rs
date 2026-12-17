// SPDX-License-Identifier: MIT

use super::*;

impl TestHarness {
    pub(super) fn configure_primary(&self, scale_120: u32, transform: u8, message: &str) {
        self.handle
            .reconfigure_output(
                OutputId(1),
                OutputSummary {
                    name: "kylver-0".to_owned(),
                    width: 1920,
                    height: 1080,
                    refresh_mhz: 60_000,
                    scale_120,
                    transform,
                    x: 0,
                    y: 0,
                    enabled: true,
                    ..OutputSummary::default()
                },
            )
            .expect(message);
    }

    pub(super) fn add_dp2(&self, scale_120: u32, message: &str) -> OutputId {
        let out2_id = self
            .handle
            .add_virtual_output(OutputSummary {
                name: "DP-2".to_owned(),
                width: 1920,
                height: 1080,
                refresh_mhz: 120_000,
                scale_120,
                transform: 0,
                x: 1280,
                y: 0,
                enabled: true,
                ..OutputSummary::default()
            })
            .expect(message);
        assert_eq!(out2_id, OutputId(2));
        out2_id
    }

    pub(super) fn wait_for_window(
        &self,
        query: &str,
        timeout: &str,
        ready: impl Fn(&HeadlessWindowPose) -> bool,
    ) -> HeadlessWindowPose {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let poses = self.handle.window_poses().expect(query);
            if let Some(p) = poses.into_iter().next()
                && ready(&p)
            {
                break p;
            }
            assert!(Instant::now() < deadline, "{timeout}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[derive(Default)]
pub(super) struct OutputNames(HashMap<ObjectId, String>);

impl OutputNames {
    pub(super) fn insert(&mut self, id: ObjectId, name: String) {
        self.0.insert(id, name);
    }

    fn resolve(&self, output: &wl_output::WlOutput) -> String {
        self.0
            .get(&output.id())
            .cloned()
            .unwrap_or_else(|| format!("{:?}", output.id()))
    }
}

#[derive(Debug, Default, Clone)]
pub(super) struct TrackedSurfaceEvents {
    pub(super) entered_outputs: Vec<String>,
    pub(super) left_outputs: Vec<String>,
    pub(super) preferred_buffer_scales: Vec<i32>,
    pub(super) preferred_buffer_transforms: Vec<wl_output::Transform>,
    pub(super) preferred_scales: Vec<u32>,
}

impl TrackedSurfaceEvents {
    pub(super) fn record(&mut self, event: wl_surface::Event, names: &OutputNames) {
        match event {
            wl_surface::Event::Enter { output } => {
                self.entered_outputs.push(names.resolve(&output));
            }
            wl_surface::Event::Leave { output } => {
                self.left_outputs.push(names.resolve(&output));
            }
            wl_surface::Event::PreferredBufferScale { factor } => {
                self.preferred_buffer_scales.push(factor);
            }
            wl_surface::Event::PreferredBufferTransform {
                transform: WEnum::Value(t),
            } => {
                self.preferred_buffer_transforms.push(t);
            }
            _ => {}
        }
    }
}
