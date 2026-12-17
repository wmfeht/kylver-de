// SPDX-License-Identifier: MIT

use crate::*;
use std::fs;
use tempfile::TempDir;

#[test]
fn persist_user_roundness_roundtrips_all_values_including_1_and_2_percent_and_rejects_non_finite() {
    let dir = TempDir::new().expect("tempdir");
    let user_path = dir.path().join("theme.toml");
    fs::write(&user_path, "preset = \"kylver-dark\"\n").expect("write seed theme.toml");

    let store = ThemeStore::load_from_paths(None, Some(user_path.clone()));

    let cases = [
        (0.0_f32, 0.0_f32, "roundness = 0.0"),
        (-0.0_f32, 0.0_f32, "roundness = 0.0"),
        (0.01_f32, 0.01_f32, "roundness = 0.01"),
        (0.02_f32, 0.02_f32, "roundness = 0.02"),
        (0.5_f32, 0.5_f32, "roundness = 0.5"),
        (1.0_f32, 1.0_f32, "roundness = 1.0"),
        (1.5_f32, 1.5_f32, "roundness = 1.5"),
        (1.6_f32, 1.6_f32, "roundness = 1.6"),
        (2.0_f32, 2.0_f32, "roundness = 2.0"),
        (-0.5_f32, 0.0_f32, "roundness = 0.0"),
        (3.5_f32, 2.0_f32, "roundness = 2.0"),
    ];

    for (input, expected, expected_toml_line) in cases {
        store
            .persist_user_roundness(input)
            .expect("finite roundness must persist");
        let raw = fs::read_to_string(&user_path).expect("read theme.toml");
        assert!(
            raw.lines().any(|line| line == expected_toml_line),
            "expected line {expected_toml_line:?} for input={input}, got {raw:?}"
        );
        let table: toml::Table = toml::from_str(&raw).expect("parse theme.toml");
        assert!(
            matches!(table.get("roundness"), Some(toml::Value::Float(_))),
            "roundness for input={input} must be serialized as TOML float, got {raw:?}"
        );

        let reloaded = store.reload();
        assert!(
            (reloaded.tokens.roundness - expected).abs() < 1e-6,
            "for roundness input={input}, expected {expected}, got {}",
            reloaded.tokens.roundness
        );
    }

    // Seed a known finite value and confirm non-finite inputs are rejected without
    // modifying theme.toml.
    store
        .persist_user_roundness(0.02)
        .expect("seed 2% roundness");
    let before_raw = fs::read_to_string(&user_path).expect("read seeded theme.toml");

    for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let err = store
            .persist_user_roundness(invalid)
            .expect_err("non-finite roundness must be rejected");
        assert!(
            matches!(err, TokenError::InvalidValue(_)),
            "expected TokenError::InvalidValue for {invalid}, got {err:?}"
        );
    }
    let after_raw = fs::read_to_string(&user_path).expect("read theme.toml after rejection");
    assert_eq!(after_raw, before_raw);
    assert!((store.reload().tokens.roundness - 0.02).abs() < 1e-6);

    // Headless store (user_path = None) still validates finiteness.
    let headless = ThemeStore::load_from_paths(None, None);
    headless
        .persist_user_roundness(0.01)
        .expect("finite no-op when user_path is None");
    for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(matches!(
            headless.persist_user_roundness(invalid),
            Err(TokenError::InvalidValue(_))
        ));
    }
}

#[test]
fn persist_user_base_size_clamps_finite_values_and_rejects_non_finite() {
    let dir = TempDir::new().expect("tempdir");
    let user_path = dir.path().join("theme.toml");
    fs::write(&user_path, "preset = \"kylver-dark\"\n").expect("write seed theme.toml");

    let store = ThemeStore::load_from_paths(None, Some(user_path.clone()));

    for (input, expected) in [
        (4.0_f32, 8.0_f32),
        (8.0_f32, 8.0_f32),
        (14.5_f32, 14.5_f32),
        (28.0_f32, 28.0_f32),
        (42.0_f32, 28.0_f32),
    ] {
        store
            .persist_user_base_size(input)
            .expect("finite base_size must persist");
        let reloaded = store.reload();
        assert!(
            (reloaded.tokens.typography.base_size - expected).abs() < 1e-6,
            "for base_size input={input}, expected {expected}, got {}",
            reloaded.tokens.typography.base_size
        );
    }

    // Seed a valid base_size and confirm NaN / ±Inf are rejected cleanly without
    // writing `nan` or `inf` into theme.toml.
    store
        .persist_user_base_size(15.0)
        .expect("seed valid base_size");
    let before_raw = fs::read_to_string(&user_path).expect("read seeded theme.toml");

    for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let err = store
            .persist_user_base_size(invalid)
            .expect_err("non-finite base_size must be rejected");
        assert!(
            matches!(err, TokenError::InvalidValue(_)),
            "expected TokenError::InvalidValue for {invalid}, got {err:?}"
        );
    }
    let after_raw = fs::read_to_string(&user_path).expect("read theme.toml after rejection");
    assert_eq!(after_raw, before_raw);
    assert_no_nonfinite_literals(&after_raw);
    assert!((store.reload().tokens.typography.base_size - 15.0).abs() < 1e-6);

    // Headless store (user_path = None) still validates finiteness.
    let headless = ThemeStore::load_from_paths(None, None);
    headless
        .persist_user_base_size(14.0)
        .expect("finite no-op when user_path is None");
    for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(matches!(
            headless.persist_user_base_size(invalid),
            Err(TokenError::InvalidValue(_))
        ));
    }
}

fn assert_no_nonfinite_literals(after_raw: &str) {
    assert!(!after_raw.contains("nan"));
    assert!(!after_raw.contains("inf"));
}
