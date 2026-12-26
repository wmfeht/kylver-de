// SPDX-License-Identifier: MIT

use super::*;
use crate::launcher::LauncherSnapshot;
use crate::launcher::model::RowSection;
use std::f64::consts::{E, PI, TAU};

fn eval(query: &str) -> CalcResult {
    match evaluate_expression(query) {
        Some(res) => res,
        None => panic!("expected `{query}` to evaluate successfully"),
    }
}

fn assert_answers(cases: &[(&str, &str)]) {
    for &(query, expected) in cases {
        assert_eq!(eval(query).formatted, expected, "{query}");
    }
}

fn assert_rejected(queries: &[&str]) {
    for &query in queries {
        assert!(evaluate_expression(query).is_none(), "{query}");
    }
}

fn assert_close(actual: f64, expected: f64, eps: f64) {
    let diff = (actual - expected).abs();
    assert!(
        diff <= eps,
        "expected {actual} to be within {eps} of {expected} (diff = {diff})"
    );
}

#[test]
fn arithmetic_precedence_and_associativity() {
    assert_answers(&[
        ("2 + 3 * 4", "14"),
        ("(2 + 3) * 4", "20"),
        ("10 - 3 - 2", "5"),
        ("24 / 6 / 2", "2"),
        ("10 % 3", "1"),
        ("10%3", "1"),
        ("10 % (1 + 2)", "1"),
        ("10 % -3", "1"),
        ("6 * 7", "42"),
    ]);
    assert_eq!(eval("6 * 7").expression, "6 * 7 =");
    assert_eq!(eval("6 * 7 =").formatted, "42");
    assert_eq!(eval("6 * 7 =").expression, "6 * 7 =");
    assert_answers(&[
        ("2 × 3 + 8 ÷ 2 − 1", "9"),
        ("1_000_000 + 2_500", "1002500"),
        ("1e-3 * 1000", "1"),
        (".5 + .25", "0.75"),
    ]);
}

#[test]
fn right_associative_exponentiation_and_unary_precedence() {
    assert_answers(&[("2^3^2", "512"), ("2^10 + 48", "1072"), ("2**10", "1024")]);
    // Unary binds looser than `^`: `-2^2 == -(2^2) == -4`, `2^-3 == 0.125`.
    assert_answers(&[
        ("-2^2", "-4"),
        ("(-2)^2", "4"),
        ("2^-3", "0.125"),
        ("-2^3^2", "-512"),
        ("2 * -3", "-6"),
        ("2 + +3", "5"),
        ("--5 + 1", "6"),
    ]);
}

#[test]
fn implicit_multiplication_works_without_breaking_literals() {
    assert_answers(&[("2(3 + 4)", "14"), ("(1 + 2)(3 + 4)", "21")]);
    assert_close(eval("2pi").value, 2.0 * PI, 1e-10);
    assert_close(eval("2π").value, 2.0 * PI, 1e-10);
    assert_close(eval("2e + 3").value, 2.0 * E + 3.0, 1e-10);
    assert_answers(&[
        ("2sin(0)", "0"),
        ("2 sqrt(9)", "6"),
        ("(1 + 2)sqrt(16)", "12"),
        ("2(3 + 4)^2", "98"),
    ]);
    // Scientific notation `2e+3` stays a single literal, not `2 * e + 3`.
    assert_answers(&[("=2e+3", "2000"), ("2e+3 + 1", "2001")]);
    // Two adjacent numbers are NOT implicitly multiplied.
    assert_rejected(&["2 3", "2025 12"]);
}

#[test]
fn percentages_and_modulo_disambiguation() {
    assert_answers(&[
        ("25% of 400", "100"),
        ("(10 + 15)% of 400", "100"),
        ("25% of 20% of 1000", "50"),
        ("50 + 25% of 400", "150"),
        ("200 + 15%", "230"),
        ("200 - 15%", "170"),
        ("100 + 10% + 10%", "121"),
        ("50%", "0.5"),
        ("50% * 200", "100"),
        ("50% + 25%", "0.75"),
        ("50% - 20%", "0.3"),
        ("10 % 3", "1"),
    ]);
}

#[test]
fn built_in_constants_and_functions() {
    assert_close(eval("=pi").value, PI, 1e-10);
    assert_close(eval("=π").value, PI, 1e-10);
    assert_close(eval("=e").value, E, 1e-10);
    assert_close(eval("=tau").value, TAU, 1e-10);

    assert_answers(&[
        ("sin(0)", "0"),
        ("sin(pi)", "0"),
        ("cos(0)", "1"),
        ("cos(pi/2)", "0"),
        ("tan(0)", "0"),
        ("tan(pi)", "0"),
    ]);
    assert_close(eval("asin(1)").value, PI / 2.0, 1e-10);
    assert_answers(&[
        ("acos(1)", "0"),
        ("atan(0)", "0"),
        ("sqrt(144)", "12"),
        ("SQRT(81)", "9"),
        ("cbrt(-27)", "-3"),
        ("abs(-42.5)", "42.5"),
        ("ln(e)", "1"),
        ("log10(1000)", "3"),
        ("log2(1024)", "10"),
        ("exp(0)", "1"),
        ("floor(3.9)", "3"),
        ("ceil(3.1)", "4"),
        ("round(3.5)", "4"),
        ("min(5, 2)", "2"),
        ("max(5, 2)", "5"),
        ("deg(pi)", "180"),
    ]);
    assert_close(eval("rad(180)").value, PI, 1e-10);

    // Wrong arity rejected.
    assert_rejected(&["sin()", "sin(1, 2)", "min(1)"]);
}

#[test]
fn hex_bin_oct_parsing_and_base_conversions() {
    let hex_lit = eval("0xff");
    assert_eq!(hex_lit.formatted, "255");
    assert_eq!(
        hex_lit.alternate.as_deref(),
        Some("HEX 0xFF · BIN 0b11111111")
    );

    assert_answers(&[
        ("= 0xff", "255"),
        ("0b1010_0101", "165"),
        ("0o755", "493"),
        ("0xff + 1", "256"),
    ]);

    let to_hex = eval("255 to hex");
    assert_eq!(to_hex.formatted, "0xFF");
    assert_eq!(
        to_hex.alternate.as_deref(),
        Some("DEC 255 · BIN 0b11111111 · OCT 0o377")
    );

    assert_answers(&[
        ("42 in bin", "0b101010"),
        ("493 to oct", "0o755"),
        ("0x2a to dec", "42"),
        ("-42 to hex", "-0x2A"),
        ("-42 to bin", "-0b101010"),
        ("(16 + 16) in hex", "0x20"),
    ]);

    // Exact `f64` integers above 2^53 up to `i64::MIN` / `< 2^63`, plus FP noise snapping.
    assert_answers(&[
        ("2^60 to hex", "0x1000000000000000"),
        ("-2^63 to hex", "-0x8000000000000000"),
        ("(0.1 + 0.2) * 10 to hex", "0x3"),
    ]);

    // Non-integers or out-of-range values rejected for base conversions.
    assert_rejected(&[
        "2^63 to hex",
        "1000000000000.1 to hex",
        "3.5 to hex",
        "1e30 to hex",
        "0x",
        "0xGG",
        "0b2",
        "0o8",
    ]);
}

#[test]
fn unit_conversions_length_mass_temperature_and_data() {
    let km_mi = eval("100 km to mi");
    assert_eq!(km_mi.formatted, "62.1371192237 mi");
    assert_eq!(km_mi.alternate.as_deref(), Some("Length · 100 km → mi"));

    assert_answers(&[
        ("10 in to cm", "25.4 cm"),
        ("10 in in cm", "25.4 cm"),
        ("2.54 cm in in", "1 in"),
        ("2.54 cm to in", "1 in"),
        ("1 ft to in", "12 in"),
        ("1 yd to ft", "3 ft"),
        ("1000 mm in m", "1 m"),
        ("10m to cm", "1000 cm"),
    ]);

    assert_answers(&[
        ("16 oz to lb", "1 lb"),
        ("1000 g to kg", "1 kg"),
        ("1 lb to g", "453.59237 g"),
        ("0oz to g", "0 g"),
    ]);

    assert_answers(&[
        ("32 f to c", "0 °C"),
        ("100 c to f", "212 °F"),
        ("-40 f to c", "-40 °C"),
        ("0 c to k", "273.15 K"),
        ("273.15 k to c", "0 °C"),
        ("32°F to °C", "0 °C"),
    ]);

    assert_answers(&[
        ("1024 mib to gib", "1 GiB"),
        ("1000 mb to gb", "1 GB"),
        ("1 gib to mb", "1073.741824 MB"),
        ("1 tib to gib", "1024 GiB"),
        ("1024 b to kib", "1 KiB"),
        ("0b to kb", "0 KB"),
    ]);

    // Incompatible dimensions or missing source units are rejected.
    assert_rejected(&["100 km to kg", "100 km to hex", "100 to km", "100 km"]);
}

#[test]
fn floating_point_noise_normalization_and_alternates() {
    assert_answers(&[
        ("0.1 + 0.2", "0.3"),
        ("0.3 - 0.1", "0.2"),
        ("-0.0 + 0", "0"),
        ("0 - 0.0", "0"),
        ("(0.1 + 0.2) * 10", "3"),
    ]);
    assert_eq!(
        eval("(0.1 + 0.2) * 10").alternate.as_deref(),
        Some("HEX 0x3 · BIN 0b11")
    );

    let neg_int = eval("0 - 42");
    assert_eq!(neg_int.formatted, "-42");
    assert_eq!(
        neg_int.alternate.as_deref(),
        Some("HEX -0x2A · BIN -0b101010")
    );

    assert_integer_precision_and_alternates();
}

fn assert_integer_precision_and_alternates() {
    // Exact 50-bit integer preserves all digits without scientific rounding.
    assert_eq!(eval("2^50").formatted, "1125899906842624");
    assert!(eval("2^50").alternate.is_some());
    // Beyond 2^53, alternate integer encodings are omitted.
    let large = eval("2^60");
    assert!(large.alternate.is_none());
    // Non-integers have no alternate hex/bin strip.
    assert!(eval("0.1 + 0.2").alternate.is_none());
}

#[test]
fn safety_guards_reject_div_zero_non_finite_deep_nesting_and_long_queries() {
    assert_rejected(&[
        "10 / 0",
        "0 / 0",
        "10 % 0",
        "sqrt(-1)",
        "ln(0)",
        "ln(-5)",
        "log10(-1)",
        "log2(0)",
        "asin(2)",
        "acos(-2)",
        "exp(1000)",
        "10^400",
    ]);

    // Recursion depth guard at MAX_RECURSION_DEPTH = 64.
    let ok_nested = format!("{}1+1{}", "(".repeat(64), ")".repeat(64));
    assert_eq!(eval(&ok_nested).formatted, "2");
    let too_deep = format!("{}1+1{}", "(".repeat(65), ")".repeat(65));
    assert!(evaluate_expression(&too_deep).is_none());

    let too_many_unaries = format!("{}1", "-".repeat(65));
    assert!(evaluate_expression(&too_many_unaries).is_none());

    let too_long = format!("1{}", "+1".repeat(130));
    assert!(too_long.len() > MAX_EXPRESSION_BYTES);
    assert!(evaluate_expression(&too_long).is_none());
}

#[test]
fn strict_activation_guard_prevents_false_positives_on_app_queries() {
    for non_math in [
        "",
        "   ",
        "=",
        "2025",
        "3.14",
        "-5",
        "(42)",
        "1.2.3",
        "192.168.1.1",
        "1password",
        "firefox",
        "3d",
        "e",
        "pi",
        "tau",
        "in",
        "to",
        "calc",
        "log in",
        "sign in",
        "/usr/bin/foot",
        "~/Documents",
        "> ls",
        "2 +",
        "(2 + 3",
        "2 + 3)",
    ] {
        assert!(
            evaluate_expression(non_math).is_none(),
            "expected `{non_math}` NOT to trigger calculator"
        );
    }

    // Leading `=` explicitly forces evaluation even on single constants or literals.
    assert_answers(&[("=42", "42"), ("=-5", "-5")]);
}

#[test]
fn calculator_provider_emits_top_ranked_copy_row_and_respects_toggle() {
    let snapshot = LauncherSnapshot::offline();
    let provider = CalculatorProvider::new();

    assert_eq!(provider.id(), "kylver.calculator");
    assert_eq!(provider.priority(), CALCULATOR_PROVIDER_PRIORITY);

    let enabled_ctx = SearchContext::new(
        &snapshot,
        "root",
        "6 * 7",
        crate::launcher::SearchFeatures::new(true, true, true),
    );
    assert!(provider.handles_query(&enabled_ctx));
    assert!(!provider.is_exclusive(&enabled_ctx));

    let rows = provider.query(&enabled_ctx);
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_calculator_identity(row);
    assert_answer_content(row);

    let disabled_ctx = SearchContext::new(
        &snapshot,
        "root",
        "6 * 7",
        crate::launcher::SearchFeatures::new(true, false, true),
    );
    assert!(!provider.handles_query(&disabled_ctx));
    assert!(provider.query(&disabled_ctx).is_empty());

    let app_ctx = SearchContext::new(
        &snapshot,
        "root",
        "firefox",
        crate::launcher::SearchFeatures::new(true, true, true),
    );
    assert!(!provider.handles_query(&app_ctx));
    assert!(provider.query(&app_ctx).is_empty());
}

#[test]
fn provider_registry_ranks_calculator_first_without_suppressing_app_matches() {
    use std::sync::Arc;

    use crate::launcher::provider::ProviderRegistry;

    struct StaticAppProvider;

    impl SearchProvider for StaticAppProvider {
        fn id(&self) -> &str {
            "kylver.test-apps"
        }

        fn priority(&self) -> u16 {
            50
        }

        fn handles_query(&self, ctx: &SearchContext<'_>) -> bool {
            !ctx.trimmed_query.is_empty()
        }

        fn query(&self, _ctx: &SearchContext<'_>) -> Vec<DisplayRow> {
            vec![DisplayRow {
                provider_id: String::new(),
                item_id: "apps.sample".to_owned(),
                kind: MenuKind::App,
                badge: AppBadge::None,
                icon: "app-window".to_owned(),
                app_icon: String::new(),
                icon_path: None,
                app_id: "sample".to_owned(),
                label: "Sample App".to_owned(),
                original_label: String::new(),
                icon_override: None,
                color_override: None,
                target: String::new(),
                detail: String::new(),
                path: String::new(),
                child_count: 0,
                action_kind: LauncherActionKind::default(),
                pinned: false,
                score: 10,
                section: RowSection::Apps,
                match_ranges: Vec::new(),
                detail_match_ranges: Vec::new(),
                last_launched: None,
            }]
        }
    }

    let snapshot = LauncherSnapshot::offline();
    let mut registry = ProviderRegistry::new();
    registry.register(Arc::new(StaticAppProvider));
    registry.register(Arc::new(CalculatorProvider::new()));

    let math_ctx = SearchContext::new(
        &snapshot,
        "root",
        "2^10 + 48",
        crate::launcher::SearchFeatures::new(true, true, true),
    );
    let rows = registry.search(&math_ctx);
    assert_eq!(rows.len(), 2);
    let first = &rows[0];
    assert_eq!(first.item_id, "calc.result");
    assert_eq!(first.label, "1072");
    assert_eq!(rows[1].item_id, "apps.sample");

    let app_ctx = SearchContext::new(
        &snapshot,
        "root",
        "sample",
        crate::launcher::SearchFeatures::new(true, true, true),
    );
    let app_rows = registry.search(&app_ctx);
    assert_eq!(app_rows.len(), 1);
    assert_eq!(app_rows[0].item_id, "apps.sample");
}

#[test]
fn case_insensitivity_complex_conversions_and_power_edge_cases() {
    assert_answers(&[
        ("25% OF 400", "100"),
        ("100 KM TO MI", "62.1371192237 mi"),
        ("255 IN HEX", "0xFF"),
        ("1024 MiB to GiB", "1 GiB"),
        ("10 IN TO CM", "25.4 cm"),
        ("COS(0)", "1"),
    ]);
    assert_close(eval("=PI").value, PI, 1e-10);

    // Compound expressions feeding into unit conversions.
    assert_answers(&[("(10 + 22) f to c", "0 °C"), ("25% of 400 cm to m", "1 m")]);

    // Negative power bases, zero radix literals, and deep power nesting guard.
    assert_eq!(eval("(-2)^3").formatted, "-8");
    assert!(evaluate_expression("(-2)^0.5").is_none());
    assert_answers(&[
        ("0x0", "0"),
        ("0b0", "0"),
        ("0o0", "0"),
        ("0 to hex", "0x0"),
        ("0 to bin", "0b0"),
        ("0 to oct", "0o0"),
    ]);

    let deep_powers = format!("{}1", "2^".repeat(65));
    assert!(evaluate_expression(&deep_powers).is_none());
}

fn assert_calculator_identity(row: &DisplayRow) {
    assert_eq!(row.item_id, "calc.result");
    assert!(row.is_calculator_result());
    assert_eq!(row.kind, MenuKind::Calculator);
}

fn assert_answer_content(row: &DisplayRow) {
    assert_eq!(row.icon, "calculator");
    assert_eq!(row.section, RowSection::Calculator);
    assert_eq!(row.score, -100_000);
    assert_answer_text(row);
}

fn assert_answer_text(row: &DisplayRow) {
    assert_eq!(row.label, "42");
    assert_eq!(row.detail, "6 * 7 =");
    assert_eq!(row.path, "HEX 0x2A · BIN 0b101010");
    assert_eq!(
        row.action_kind,
        LauncherActionKind::CopyText {
            value: "42".to_owned(),
            feedback: "Copied 42".to_owned(),
        }
    );
}

#[test]
fn digit_separators_stay_inside_digit_groups() {
    assert_answers(&[("=1_2.3_4e+0_1", "123.4"), ("=0xF_F", "255")]);
    assert_rejected(&[
        "=1_", "=1__2", "=1_.2", "=1._2", "=1.2_", "=1e2_", "=1e2.3", "=0x_F", "=0b1__0", "=0xff.5",
    ]);
}
