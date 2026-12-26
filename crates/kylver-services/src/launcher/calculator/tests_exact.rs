// SPDX-License-Identifier: MIT

use super::*;
use crate::launcher::LauncherSnapshot;

fn eval(query: &str) -> CalcResult {
    match evaluate_query(query) {
        Some(Ok(res)) => res,
        other => panic!("expected `{query}` to evaluate, got {other:?}"),
    }
}

fn eval_err(query: &str) -> CalcDiagnostic {
    match evaluate_query(query) {
        Some(Err(diag)) => diag,
        other => panic!("expected `{query}` to return diagnostic error, got {other:?}"),
    }
}

fn assert_answers(cases: &[(&str, &str)]) {
    for &(query, expected) in cases {
        assert_eq!(eval(query).formatted, expected, "{query}");
    }
}

fn assert_error_code(queries: &[&str], expected: CalcError) {
    for &query in queries {
        assert_eq!(eval_err(query).error, expected, "{query}");
    }
}

#[test]
fn exact_integers_around_two_to_53_convert_without_rounding() {
    let cases = [
        (
            "9007199254740991",
            "0x1FFFFFFFFFFFFF",
            "0b11111111111111111111111111111111111111111111111111111",
            "0o377777777777777777",
        ),
        (
            "9007199254740992",
            "0x20000000000000",
            "0b100000000000000000000000000000000000000000000000000000",
            "0o400000000000000000",
        ),
        (
            "9007199254740993",
            "0x20000000000001",
            "0b100000000000000000000000000000000000000000000000000001",
            "0o400000000000000001",
        ),
        (
            "-9007199254740991",
            "-0x1FFFFFFFFFFFFF",
            "-0b11111111111111111111111111111111111111111111111111111",
            "-0o377777777777777777",
        ),
        (
            "-9007199254740992",
            "-0x20000000000000",
            "-0b100000000000000000000000000000000000000000000000000000",
            "-0o400000000000000000",
        ),
        (
            "-9007199254740993",
            "-0x20000000000001",
            "-0b100000000000000000000000000000000000000000000000000001",
            "-0o400000000000000001",
        ),
    ];

    for (dec, hex, bin, oct) in cases {
        let hex_res = eval(&format!("{dec} to hex"));
        assert_eq!(hex_res.formatted, hex, "{dec} to hex");
        assert_eq!(
            hex_res.alternate.as_deref(),
            Some(format!("DEC {dec} · BIN {bin} · OCT {oct}").as_str()),
            "{dec} to hex alternate"
        );
        assert_answers(&[
            (&format!("{dec} to bin"), bin),
            (&format!("{dec} to oct"), oct),
            (&format!("{hex} to dec"), dec),
            (&format!("{bin} to dec"), dec),
            (&format!("{oct} to dec"), dec),
            (&format!("={dec}"), dec),
        ]);
    }

    assert_answers(&[
        ("9007199254740992 + 1 to hex", "0x20000000000001"),
        ("-9007199254740992 - 1 to hex", "-0x20000000000001"),
        ("2^53 + 1 to hex", "0x20000000000001"),
        ("-2^53 - 1 to hex", "-0x20000000000001"),
        ("(2^54 + 2) / 2 to hex", "0x20000000000001"),
        ("2^63 - 1 to hex", "0x7FFFFFFFFFFFFFFF"),
        ("-0x8000000000000000 to dec", "-9223372036854775808"),
    ]);
}

#[test]
fn base_conversion_rejects_imprecise_floats_and_out_of_range_integers() {
    assert_error_code(
        &[
            "9007199254740992.0 to hex",
            "9007199254740993.0 to hex",
            "9007199254740992 + 1.0 to hex",
            "1e16 to hex",
            "1e30 to hex",
        ],
        CalcError::ExactIntegerUnavailable,
    );
    assert_error_code(
        &[
            "2^63 to hex",
            "9223372036854775808 to hex",
            "-9223372036854775809 to hex",
            "0xFFFFFFFFFFFFFFFF to dec",
            "0x8000000000000000 to dec",
        ],
        CalcError::BaseOutOfRange,
    );
    assert_error_code(
        &["3.5 to hex", "1000000000000.1 to hex"],
        CalcError::NonIntegerBase,
    );
}

#[test]
fn explicit_invalid_math_returns_actionable_diagnostics_without_breaking_search() {
    assert_error_code(
        &[
            "=1/0", "1/0", "10 / 0", "0 / 0", "10 % 0", "=10 % 0", "=0^-1",
        ],
        CalcError::DivisionByZero,
    );
    assert_eq!(eval_err("=1/0").error.message(), "Cannot divide by zero");
    assert_error_code(
        &[
            "=sqrt(-1)",
            "sqrt(-1)",
            "ln(0)",
            "ln(-5)",
            "log10(0)",
            "log2(0)",
            "asin(2)",
            "(-2)^0.5",
        ],
        CalcError::DomainError,
    );
    assert_error_code(
        &[
            "=exp(1000)",
            "10^400",
            "=2^1024",
            "(-10)^401",
            "-1e308 * 2",
            "-1e308 - 1e308",
        ],
        CalcError::Overflow,
    );
    assert_error_code(
        &["=100 km to kg", "100 km to kg"],
        CalcError::IncompatibleUnits,
    );
    assert_error_code(
        &["=2 +", "=(2 + 3", "=sin(1", "=-"],
        CalcError::IncompleteExpression,
    );
    assert_error_code(
        &["=foo", "=1.2.3", "=2 + 3)", "=sin()"],
        CalcError::InvalidSyntax,
    );

    let too_long = format!("=1{}", "+1".repeat(130));
    assert_error_code(&[&too_long], CalcError::TooLong);
}

#[test]
fn non_math_queries_bypass_calculator_and_error_row_disables_action() {
    for query in [
        "",
        "=",
        "firefox",
        "2025",
        "1.2.3",
        "1password",
        "log in",
        "log in to c",
        "sign in to g",
        "plug in to f",
        "2 +",
        "(2 + 3",
        "2 + 3)",
        "/usr/bin/foot",
    ] {
        assert!(evaluate_query(query).is_none(), "{query}");
    }

    let snapshot = LauncherSnapshot::offline();
    let provider = CalculatorProvider::new();
    let ctx = SearchContext::new(
        &snapshot,
        "root",
        "=1/0",
        crate::launcher::SearchFeatures::new(true, true, true),
    );
    assert!(provider.handles_query(&ctx));
    let rows = provider.query(&ctx);
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.item_id, "calc.error");
    assert_eq!(row.kind, MenuKind::Calculator);
    assert_eq!(row.label, "Cannot divide by zero");
    assert_eq!(row.detail, "1/0");
    assert!(!row.path.is_empty());
    assert_eq!(row.action_kind, LauncherActionKind::None);
}
