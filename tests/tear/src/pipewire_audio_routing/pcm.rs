// SPDX-License-Identifier: MIT

use kylver_services::pipewire::{
    DBFS_SILENCE, VOLUME_MAX, VOLUME_MIN, clamp_volume, linear_to_dbfs, normalize_dbfs,
    pcm_f32le_peak, pcm_f32le_peak_dbfs, pcm_s16le_peak_dbfs, volume_to_percent,
};

use super::PwApp;

pub(super) struct VolumePair {
    pub a_bits: i32,
    pub b_bits: i32,
    pub special: u8,
}

pub(super) struct PcmInput {
    pub samples_s16: Vec<i16>,
    pub samples_f32_milli: Vec<i32>,
    pub trailing_bytes: Vec<u8>,
    pub inject_non_finite: bool,
}

pub(super) fn check_volume(app: &mut PwApp, pair: VolumePair) {
    app.err = verify_volume_pair(pair).err();
}

fn verify_volume_pair(pair: VolumePair) -> Result<(), (String, String)> {
    let va = f64::from(pair.a_bits) / 100.0;
    let vb = f64::from(pair.b_bits) / 100.0;
    let (ca, cb) = (clamp_volume(va), clamp_volume(vb));
    let (pa, pb) = (volume_to_percent(va), volume_to_percent(vb));
    verify_volume_bounds(ca, pa)?;
    verify_volume_bounds(cb, pb)?;
    if va <= vb && !ordered_volume((ca, pa), (cb, pb)) {
        return Err((
            "volume-monotonic".to_owned(),
            format!("monotonicity broken: {va} <= {vb} -> ({ca},{pa}) vs ({cb},{pb})"),
        ));
    }
    verify_special_volume(pair.special)
}

fn ordered_volume(lo: (f64, u16), hi: (f64, u16)) -> bool {
    lo.0 <= hi.0 && lo.1 <= hi.1
}

fn verify_volume_bounds(clamped: f64, pct: u16) -> Result<(), (String, String)> {
    if !(VOLUME_MIN..=VOLUME_MAX).contains(&clamped) {
        return Err((
            "volume-clamp-bounds".to_owned(),
            format!("clamped volume out of bounds: {clamped}"),
        ));
    }
    if pct > 150 {
        return Err((
            "volume-percent-bounds".to_owned(),
            format!("percent out of bounds: {pct}"),
        ));
    }
    Ok(())
}

fn verify_special_volume(special: u8) -> Result<(), (String, String)> {
    let weird = match special % 4 {
        0 => f64::NAN,
        1 => f64::INFINITY,
        2 => f64::NEG_INFINITY,
        _ => -1e30,
    };
    if clamp_volume(weird) != VOLUME_MIN || volume_to_percent(weird) != 0 {
        return Err((
            "volume-special-zero".to_owned(),
            format!("special volume {weird} did not clamp to 0"),
        ));
    }
    Ok(())
}

pub(super) fn check_pcm(app: &mut PwApp, input: &PcmInput) {
    app.err = verify_s16_peak(input)
        .and_then(|()| verify_f32_peak(input))
        .err();
}

fn verify_s16_peak(input: &PcmInput) -> Result<(), (String, String)> {
    let mut bytes = Vec::with_capacity(input.samples_s16.len() * 2 + input.trailing_bytes.len());
    for &s in &input.samples_s16 {
        bytes.extend_from_slice(&s.to_le_bytes());
    }
    bytes.extend_from_slice(&input.trailing_bytes);
    let db = pcm_s16le_peak_dbfs(&bytes);
    verify_dbfs("pcm-s16-bounds", db)
}

fn verify_f32_peak(input: &PcmInput) -> Result<(), (String, String)> {
    let mut bytes = Vec::new();
    for &m in &input.samples_f32_milli {
        bytes.extend_from_slice(&(m as f32 / 1000.0).to_le_bytes());
    }
    if input.inject_non_finite {
        bytes.extend_from_slice(&f32::NAN.to_le_bytes());
        bytes.extend_from_slice(&f32::INFINITY.to_le_bytes());
        bytes.extend_from_slice(&f32::NEG_INFINITY.to_le_bytes());
    }
    bytes.extend_from_slice(&input.trailing_bytes);

    let peak = pcm_f32le_peak(&bytes);
    let db = pcm_f32le_peak_dbfs(&bytes);
    let norm = normalize_dbfs(db);
    verify_unit("pcm-f32-peak-bounds", f64::from(peak))?;
    verify_dbfs("pcm-f32-dbfs-bounds", db)?;
    verify_unit("normalize-dbfs-bounds", norm)?;
    if (linear_to_dbfs(f64::from(peak)) - db).abs() > 1e-9 {
        return Err((
            "pcm-f32-dbfs-consistent".to_owned(),
            "pcm_f32le_peak_dbfs disagreed with linear_to_dbfs(pcm_f32le_peak)".to_owned(),
        ));
    }
    Ok(())
}

fn verify_dbfs(name: &str, db: f64) -> Result<(), (String, String)> {
    if !db.is_finite() || !(DBFS_SILENCE..=0.0).contains(&db) {
        return Err((name.to_owned(), format!("dBFS out of bounds: {db}")));
    }
    Ok(())
}

fn verify_unit(name: &str, value: f64) -> Result<(), (String, String)> {
    if !value.is_finite() || !(0.0..=1.0).contains(&value) {
        return Err((
            name.to_owned(),
            format!("unit value out of bounds: {value}"),
        ));
    }
    Ok(())
}
