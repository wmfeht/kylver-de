// SPDX-License-Identifier: MIT

pub const DEFAULT_SLIDER_SNAP_FRACTION: f64 = 0.025;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SliderBounds {
    pub min: f64,
    pub max: f64,
}

impl SliderBounds {
    #[must_use]
    pub const fn new(min: f64, max: f64) -> Self {
        Self { min, max }
    }

    #[must_use]
    pub fn span(self) -> Option<f64> {
        if !self.min.is_finite() || !self.max.is_finite() {
            return None;
        }
        let span = self.max - self.min;
        (span.is_finite() && span > 0.0).then_some(span)
    }

    #[must_use]
    pub fn default_snap_threshold(self) -> f64 {
        self.span()
            .map_or(0.0, |span| span * DEFAULT_SLIDER_SNAP_FRACTION)
    }

    fn nearest_snap(
        self,
        value: f64,
        candidates: impl Iterator<Item = SliderSnapPoint>,
    ) -> Option<f64> {
        if !value.is_finite() {
            return None;
        }
        let _span = self.span()?;
        candidates
            .filter(|snap| snap.value.is_finite() && (self.min..=self.max).contains(&snap.value))
            .filter_map(|snap| snap.match_distance(self, value))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(target, _)| target)
    }

    #[must_use]
    pub fn snap_value(self, value: f64, snaps: &[SliderSnapPoint]) -> Option<f64> {
        (!snaps.is_empty())
            .then(|| self.nearest_snap(value, snaps.iter().copied()))
            .flatten()
    }

    #[must_use]
    pub fn snap_values(self, value: f64, snaps: &[f64]) -> Option<f64> {
        (!snaps.is_empty())
            .then(|| self.nearest_snap(value, snaps.iter().copied().map(SliderSnapPoint::new)))
            .flatten()
    }

    #[must_use]
    pub fn snap_fraction(self, fraction: f32, snaps: &[SliderSnapPoint]) -> f32 {
        let Some(span) = self.span().filter(|_| fraction.is_finite()) else {
            return fraction;
        };
        let clamped = fraction.clamp(0.0, 1.0);
        let raw = self.min + f64::from(clamped) * span;
        self.snap_value(raw, snaps).map_or(clamped, |target| {
            ((target - self.min) / span).clamp(0.0, 1.0) as f32
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SliderSnapPoint {
    pub value: f64,
    pub threshold: Option<f64>,
}

impl SliderSnapPoint {
    #[must_use]
    pub const fn new(value: f64) -> Self {
        Self {
            value,
            threshold: None,
        }
    }

    fn effective_threshold(self, bounds: SliderBounds) -> f64 {
        self.threshold
            .filter(|t| t.is_finite() && *t > 0.0)
            .unwrap_or_else(|| bounds.default_snap_threshold())
    }

    fn match_distance(self, bounds: SliderBounds, value: f64) -> Option<(f64, f64)> {
        let threshold = self.effective_threshold(bounds);
        let dist = (value - self.value).abs();
        (threshold > 0.0 && dist <= threshold).then_some((self.value, dist))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_threshold_snaps_lightly_around_unity_and_releases_past_it() {
        let bounds = SliderBounds::new(0.0, 150.0);
        let snaps = [SliderSnapPoint::new(100.0)];
        assert_eq!(bounds.default_snap_threshold(), 3.75);

        for inside in [96.25, 97.0, 99.0, 100.0, 101.0, 103.0, 103.75] {
            assert_eq!(
                bounds.snap_value(inside, &snaps),
                Some(100.0),
                "expected {inside} to snap to 100"
            );
        }
        for outside in [96.0, 95.0, 104.0, 105.0] {
            assert_eq!(
                bounds.snap_value(outside, &snaps),
                None,
                "expected {outside} to move freely"
            );
        }
    }

    #[test]
    fn custom_threshold_overrides_default_and_invalid_values_fall_back() {
        let bounds = SliderBounds::new(0.0, 150.0);
        let tight = [SliderSnapPoint {
            value: 100.0,
            threshold: Some(1.5),
        }];
        assert_eq!(bounds.snap_value(98.6, &tight), Some(100.0));
        assert_eq!(bounds.snap_value(98.0, &tight), None);

        for fallback in [0.0, -2.0, f64::NAN, f64::INFINITY] {
            let snap = [SliderSnapPoint {
                value: 100.0,
                threshold: Some(fallback),
            }];
            assert_eq!(bounds.snap_value(97.0, &snap), Some(100.0));
            assert_eq!(bounds.snap_value(95.0, &snap), None);
        }
    }

    #[test]
    fn nearest_in_range_snap_wins_and_fraction_round_trips() {
        let bounds = SliderBounds::new(0.0, 150.0);
        let snaps = [
            SliderSnapPoint::new(50.0),
            SliderSnapPoint::new(100.0),
            SliderSnapPoint::new(200.0),
        ];
        assert_eq!(bounds.snap_value(52.0, &snaps), Some(50.0));
        assert_eq!(bounds.snap_value(98.0, &snaps), Some(100.0));
        assert_eq!(bounds.snap_value(150.0, &snaps), None);

        let snapped_frac = bounds.snap_fraction(98.0 / 150.0, &snaps);
        assert!((snapped_frac - (100.0_f32 / 150.0_f32)).abs() < 1e-6);

        let free_frac = 108.0_f32 / 150.0_f32;
        assert_eq!(bounds.snap_fraction(free_frac, &snaps), free_frac);
    }

    #[test]
    fn snap_values_matches_snap_points_and_guards_non_finite() {
        let bounds = SliderBounds::new(0.0, 150.0);
        let inverted = SliderBounds::new(150.0, 0.0);
        assert_eq!(bounds.snap_values(98.0, &[100.0]), Some(100.0));
        assert_eq!(bounds.snap_values(95.0, &[100.0]), None);
        assert_eq!(bounds.snap_values(f64::NAN, &[100.0]), None);
        assert_eq!(inverted.snap_values(100.0, &[100.0]), None);
        assert!(
            bounds
                .snap_fraction(f32::NAN, &[SliderSnapPoint::new(100.0)])
                .is_nan()
        );
    }
}
