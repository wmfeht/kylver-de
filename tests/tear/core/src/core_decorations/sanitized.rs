// SPDX-License-Identifier: MIT

use kylver_core::{
    ChromeSpec, MAX_BUTTON_SIZE_PX, MAX_CHROME_GAP_PX, MAX_CHROME_HEIGHT_PX, MAX_CHROME_PADDING_PX,
    MAX_COMPACT_INDICATOR_PX, MAX_TAB_INDICATOR_PX, MAX_TITLEBAR_BUTTONS, MIN_BUTTON_SIZE_PX,
    MIN_CHROME_HEIGHT_PX, MIN_COMPACT_INDICATOR_PX, MIN_TAB_INDICATOR_PX,
};

pub(super) fn verify_spec_sanitized(spec: &ChromeSpec) -> Result<(), (String, String)> {
    let re = spec.clone().sanitized();
    if &re != spec {
        return Err((
            "sanitize-not-idempotent".to_owned(),
            format!("sanitized() changed already-sanitized spec: {spec:?} vs {re:?}"),
        ));
    }

    let tb = &spec.titlebar;
    if let Some(h) = tb.height
        && !(h.is_finite() && (MIN_CHROME_HEIGHT_PX..=MAX_CHROME_HEIGHT_PX).contains(&h))
    {
        return Err(("tb-height".to_owned(), format!("invalid titlebar.height {h}")));
    }
    if let Some(p) = tb.padding_x
        && !(p.is_finite() && (0.0..=MAX_CHROME_PADDING_PX).contains(&p))
    {
        return Err(("tb-pad".to_owned(), format!("invalid titlebar.padding_x {p}")));
    }
    if tb.buttons.len() > MAX_TITLEBAR_BUTTONS {
        return Err((
            "tb-buttons".to_owned(),
            format!("buttons len {} > {MAX_TITLEBAR_BUTTONS}", tb.buttons.len()),
        ));
    }
    if let Some(s) = tb.button_size
        && !(s.is_finite() && (MIN_BUTTON_SIZE_PX..=MAX_BUTTON_SIZE_PX).contains(&s))
    {
        return Err(("tb-btn-size".to_owned(), format!("invalid button_size {s}")));
    }
    if let Some(g) = tb.button_gap
        && !(g.is_finite() && (0.0..=MAX_CHROME_GAP_PX).contains(&g))
    {
        return Err(("tb-btn-gap".to_owned(), format!("invalid button_gap {g}")));
    }

    let ts = &spec.tab_strip;
    if let Some(h) = ts.height
        && !(h.is_finite() && (MIN_CHROME_HEIGHT_PX..=MAX_CHROME_HEIGHT_PX).contains(&h))
    {
        return Err(("ts-height".to_owned(), format!("invalid tab_strip.height {h}")));
    }
    if let Some(p) = ts.padding_x
        && !(p.is_finite() && (0.0..=MAX_CHROME_PADDING_PX).contains(&p))
    {
        return Err(("ts-pad-x".to_owned(), format!("invalid padding_x {p}")));
    }
    if let Some(p) = ts.padding_y
        && !(p.is_finite() && (0.0..=MAX_CHROME_PADDING_PX * 0.5).contains(&p))
    {
        return Err(("ts-pad-y".to_owned(), format!("invalid padding_y {p}")));
    }
    if let Some(g) = ts.gap
        && !(g.is_finite() && (0.0..=MAX_CHROME_GAP_PX).contains(&g))
    {
        return Err(("ts-gap".to_owned(), format!("invalid gap {g}")));
    }
    if !(ts.indicator_height.is_finite()
        && (MIN_TAB_INDICATOR_PX..=MAX_TAB_INDICATOR_PX).contains(&ts.indicator_height))
    {
        return Err((
            "ts-indicator".to_owned(),
            format!("invalid indicator_height {}", ts.indicator_height),
        ));
    }
    if !(MIN_COMPACT_INDICATOR_PX..=MAX_COMPACT_INDICATOR_PX)
        .contains(&ts.compact_indicator_thickness)
    {
        return Err((
            "ts-compact-thickness".to_owned(),
            format!(
                "invalid compact_indicator_thickness {}",
                ts.compact_indicator_thickness
            ),
        ));
    }
    Ok(())
}
