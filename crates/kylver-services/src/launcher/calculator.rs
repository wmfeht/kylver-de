// SPDX-License-Identifier: MIT

//! Pure-Rust inline calculator expression evaluator and launcher [`SearchProvider`].
//!
//! Evaluates arithmetic, scientific functions, radix literals (`0x`, `0b`, `0o`), percentage
//! expressions (`25% of 400`, `200 + 15%`, `50%`), and lightweight base/unit conversions
//! (`<expr> in <target>` / `<expr> to <target>`) with zero external dependencies, zero `unsafe`,
//! and bounded execution (`MAX_EXPRESSION_BYTES = 256`, `MAX_RECURSION_DEPTH = 64`).
//!
//! ## Operator Precedence (Lowest to Highest)
//! 1. `+`, `-` (left-associative; supports additive percentage `200 + 15% == 230`)
//! 2. `*`, `/`, `%` (left-associative; plus safe implicit multiplication such as `2pi`,
//!    `2(3+4)`, `(1+2)(3+4)`, `2sin(0)`)
//! 3. Unary `+`, `-` (binds looser than `^`, matching standard mathematical notation:
//!    `-2^2 == -(2^2) == -4` and `2^-3 == 0.125`)
//! 4. `^` / `**` (right-associative exponentiation: `2^3^2 == 512`)
//! 5. Postfix `%` and `% of <expr>`
//! 6. Primary: literals, constants (`pi` / `π`, `e`, `tau`), function calls, and `(...)`
//!
//! ## Activation Guard
//! To avoid false positives during normal application or file search, evaluation requires a clear
//! math signal: at least one binary operator (including implicit multiplication), function call,
//! radix prefix (`0x`/`0b`/`0o`), postfix `%` / `% of`, base/unit conversion clause, or leading
//! `=`. Bare numbers (`"2025"`), version strings (`"1.2.3"`), app names (`"1password"`,
//! `"firefox"`, `"3d"`), and bare constants (`"e"`, `"pi"` without `=`) return `None`.

mod lexer;
mod parser;

use lexer::{Token, tokenize};

use crate::launcher::model::{
    AppBadge, CALCULATOR_ITEM_ID_PREFIX, DisplayRow, LauncherActionKind, MenuKind, RowSection,
};
use crate::launcher::provider::{SearchContext, SearchProvider};

/// Stable provider identifier for [`CalculatorProvider`].
pub const CALCULATOR_PROVIDER_ID: &str = "kylver.calculator";

/// Built-in [`SearchProvider::priority`] for [`CalculatorProvider`] (highest built-in tier).
pub const CALCULATOR_PROVIDER_PRIORITY: u16 = 10;

/// Pinned [`DisplayRow::score`] keeping inline calculator results above fuzzy matches.
pub const CALCULATOR_RESULT_SCORE: i64 = -100_000;

/// Maximum accepted query length in bytes to guarantee sub-millisecond evaluation per keystroke.
pub const MAX_EXPRESSION_BYTES: usize = 256;

/// Maximum recursive descent nesting depth (guards against pathological `((((...))))` input).
pub const MAX_RECURSION_DEPTH: usize = 64;

/// Largest magnitude integer representable with exact unit precision in IEEE 754 `f64` (`2^53`).
const MAX_EXACT_F64_INT: f64 = 9_007_199_254_740_992.0;

const MAX_EXACT_F64_INT_U128: u128 = 9_007_199_254_740_992;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum CalcNumber {
    Int(i128),
    Float(f64),
}

impl CalcNumber {
    pub(super) fn as_f64(self) -> f64 {
        match self {
            Self::Int(v) => v as f64,
            Self::Float(v) => v,
        }
    }

    pub(super) fn is_finite(self) -> bool {
        match self {
            Self::Int(_) => true,
            Self::Float(v) => v.is_finite(),
        }
    }

    pub(super) fn is_zero(self) -> bool {
        match self {
            Self::Int(v) => v == 0,
            Self::Float(v) => v == 0.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalcError {
    DivisionByZero,
    DomainError,
    Overflow,
    ExactIntegerUnavailable,
    BaseOutOfRange,
    NonIntegerBase,
    IncompatibleUnits,
    TooDeep,
    TooLong,
    IncompleteExpression,
    InvalidSyntax,
}

impl CalcError {
    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::DivisionByZero => "Cannot divide by zero",
            Self::DomainError => "Value out of domain",
            Self::Overflow => "Result is too large",
            Self::ExactIntegerUnavailable => "Exact integer unavailable for base conversion",
            Self::BaseOutOfRange => "Value out of 64-bit integer range",
            Self::NonIntegerBase => "Base conversion requires an integer",
            Self::IncompatibleUnits => "Incompatible units",
            Self::TooDeep => "Expression nested too deeply",
            Self::TooLong => "Expression too long",
            Self::IncompleteExpression => "Incomplete expression",
            Self::InvalidSyntax => "Invalid expression",
        }
    }

    #[must_use]
    pub const fn hint(self) -> &'static str {
        match self {
            Self::DivisionByZero => "Use a non-zero divisor",
            Self::DomainError => "Check the input range for this operation",
            Self::Overflow => "Use a smaller value",
            Self::ExactIntegerUnavailable => "Use an integer literal or integer arithmetic",
            Self::BaseOutOfRange => "Base conversion supports -2^63 through 2^63 - 1",
            Self::NonIntegerBase => "Use a whole number before converting bases",
            Self::IncompatibleUnits => "Convert between units of the same dimension",
            Self::TooDeep => "Reduce nested parentheses or operators",
            Self::TooLong => "Shorten the expression",
            Self::IncompleteExpression => "Finish the expression to calculate",
            Self::InvalidSyntax => "Check operators, parentheses, and names",
        }
    }

    const fn show_without_equals(self) -> bool {
        matches!(
            self,
            Self::DivisionByZero
                | Self::DomainError
                | Self::Overflow
                | Self::ExactIntegerUnavailable
                | Self::BaseOutOfRange
                | Self::NonIntegerBase
                | Self::IncompatibleUnits
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalcDiagnostic {
    pub error: CalcError,
    pub expression: String,
}

/// Evaluated result returned by [`evaluate_expression`].
#[derive(Clone, Debug, PartialEq)]
pub struct CalcResult {
    /// Numeric result value (in target units when a unit conversion was requested).
    pub value: f64,
    /// Primary formatted answer string suitable for display and clipboard copy.
    pub formatted: String,
    /// Normalized expression echo displayed as the row subtitle (e.g. `"6 * 7 ="`).
    pub expression: String,
    /// Optional alternate base encodings (e.g. `"HEX 0x2A · BIN 0b101010"`) or unit conversion
    /// summary shown in [`DisplayRow::path`].
    pub alternate: Option<String>,
}

/// Built-in inline calculator [`SearchProvider`].
///
/// Non-exclusive so matching desktop apps, windows, and files remain visible below the top-ranked
/// calculator card.
#[derive(Clone, Copy, Debug, Default)]
pub struct CalculatorProvider;

impl CalculatorProvider {
    /// Creates a new [`CalculatorProvider`].
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl SearchProvider for CalculatorProvider {
    fn id(&self) -> &str {
        CALCULATOR_PROVIDER_ID
    }

    fn priority(&self) -> u16 {
        CALCULATOR_PROVIDER_PRIORITY
    }

    fn is_built_in(&self) -> bool {
        true
    }

    fn predicates(&self) -> Vec<kylver_luau::NormalizedPredicate> {
        [
            kylver_luau::NormalizedPredicate::prefix("="),
            kylver_luau::NormalizedPredicate::named("calculator.implicit"),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    fn handles_query(&self, ctx: &SearchContext<'_>) -> bool {
        ctx.enable_calculator
            && !ctx.trimmed_query.is_empty()
            && (ctx.trimmed_query.len() <= MAX_EXPRESSION_BYTES
                || ctx.trimmed_query.starts_with('='))
            && evaluate_query(ctx.trimmed_query).is_some()
    }

    fn is_exclusive(&self, _ctx: &SearchContext<'_>) -> bool {
        false
    }

    fn query(&self, ctx: &SearchContext<'_>) -> Vec<DisplayRow> {
        if !ctx.enable_calculator {
            return Vec::new();
        }
        let Some(outcome) = evaluate_query(ctx.trimmed_query) else {
            return Vec::new();
        };
        let row = match outcome {
            Ok(result) => result_row(result),
            Err(diag) => error_row(diag),
        };
        vec![row]
    }
}

fn result_row(result: CalcResult) -> DisplayRow {
    let feedback = format!("Copied {}", result.formatted);
    DisplayRow {
        provider_id: CALCULATOR_PROVIDER_ID.to_owned(),
        item_id: format!("{CALCULATOR_ITEM_ID_PREFIX}result"),
        kind: MenuKind::Calculator,
        badge: AppBadge::None,
        icon: "calculator".to_owned(),
        app_icon: String::new(),
        icon_path: None,
        app_id: String::new(),
        label: result.formatted.clone(),
        original_label: String::new(),
        icon_override: None,
        color_override: None,
        target: String::new(),
        detail: result.expression,
        path: result.alternate.unwrap_or_default(),
        child_count: 0,
        action_kind: LauncherActionKind::CopyText {
            value: result.formatted,
            feedback,
        },
        pinned: false,
        score: CALCULATOR_RESULT_SCORE,
        section: RowSection::Calculator,
        match_ranges: Vec::new(),
        detail_match_ranges: Vec::new(),
        last_launched: None,
    }
}

fn error_row(diag: CalcDiagnostic) -> DisplayRow {
    DisplayRow {
        provider_id: CALCULATOR_PROVIDER_ID.to_owned(),
        item_id: format!("{CALCULATOR_ITEM_ID_PREFIX}error"),
        kind: MenuKind::Calculator,
        badge: AppBadge::None,
        icon: "error".to_owned(),
        app_icon: String::new(),
        icon_path: None,
        app_id: String::new(),
        label: diag.error.message().to_owned(),
        original_label: String::new(),
        icon_override: None,
        color_override: None,
        target: String::new(),
        detail: diag.expression,
        path: diag.error.hint().to_owned(),
        child_count: 0,
        action_kind: LauncherActionKind::None,
        pinned: false,
        score: CALCULATOR_RESULT_SCORE,
        section: RowSection::Calculator,
        match_ranges: Vec::new(),
        detail_match_ranges: Vec::new(),
        last_launched: None,
    }
}

/// Evaluates `query` as a mathematical expression or base/unit conversion.
///
/// Returns `None` when `query` is empty, exceeds [`MAX_EXPRESSION_BYTES`], lacks a valid math
/// activation signal, contains invalid syntax or unknown identifiers, exceeds
/// [`MAX_RECURSION_DEPTH`], or produces a non-finite (`NaN`/`±Infinity`) or out-of-range result.
#[must_use]
pub fn evaluate_expression(query: &str) -> Option<CalcResult> {
    evaluate_query(query)?.ok()
}

#[must_use]
pub fn is_implicit_calc_query(query: &str) -> bool {
    let trimmed = query.trim();
    !trimmed.is_empty() && !trimmed.starts_with('=') && evaluate_query(trimmed).is_some()
}

#[must_use]
pub fn evaluate_query(query: &str) -> Option<Result<CalcResult, CalcDiagnostic>> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.len() > MAX_EXPRESSION_BYTES {
        return trimmed.starts_with('=').then(|| {
            Err(CalcDiagnostic {
                error: CalcError::TooLong,
                expression: String::new(),
            })
        });
    }
    let (forced_math, body) = expression_body(trimmed)?;
    match eval_body(forced_math, body) {
        Ok(result) => Some(Ok(result)),
        Err(error) if forced_math || error.show_without_equals() => Some(Err(CalcDiagnostic {
            error,
            expression: normalize_expression(body),
        })),
        Err(_) => None,
    }
}

fn eval_body(forced_math: bool, body: &str) -> Result<CalcResult, CalcError> {
    let tokens = tokenize(body).ok_or(CalcError::InvalidSyntax)?;
    if tokens.is_empty() {
        return Err(CalcError::IncompleteExpression);
    }

    let (expr_tokens, conversion) = extract_conversion_clause(&tokens)?;
    if expr_tokens.is_empty() {
        return Err(CalcError::IncompleteExpression);
    }

    let raw_value = parser::evaluate(expr_tokens, forced_math || conversion.is_some())?;
    let expression = normalize_expression_echo(body);

    format_result(raw_value, expression, conversion)
}

fn expression_body(trimmed: &str) -> Option<(bool, &str)> {
    let (forced_math, mut body) = match trimmed.strip_prefix('=') {
        Some(rest) => (true, rest.trim()),
        None => (false, trimmed),
    };
    if body.is_empty() {
        return None;
    }

    // Allow an optional single trailing `=` (e.g. `2 + 2 =`) without treating `=` alone as a
    // math signal for bare values.
    if let Some(without_trailing) = body.strip_suffix('=') {
        let candidate = without_trailing.trim_end();
        if candidate.is_empty() || candidate.ends_with('=') {
            return None;
        }
        body = candidate;
    }

    Some((forced_math, body))
}

fn format_result(
    raw: CalcNumber,
    expression: String,
    conversion: Option<ConversionClause>,
) -> Result<CalcResult, CalcError> {
    match conversion {
        None => {
            let (norm_val, formatted, alternate) = format_plain_number(raw)?;
            Ok(CalcResult {
                value: norm_val,
                formatted,
                expression,
                alternate,
            })
        }
        Some(ConversionClause::Base(target_base)) => {
            let (norm_val, int_val) = base_conversion_int(raw)?;
            let formatted = format_radix(int_val, target_base);
            let alternate = Some(format_base_conversion_alternate(int_val, target_base));
            Ok(CalcResult {
                value: norm_val,
                formatted,
                expression,
                alternate,
            })
        }
        Some(ConversionClause::Unit { src, dst }) => {
            let raw_value = raw.as_f64();
            let converted = convert_unit(raw_value, src, dst)?;
            let (norm_converted, formatted_num) =
                normalize_and_format_number(converted).ok_or(CalcError::Overflow)?;
            let (_, formatted_src) =
                normalize_and_format_number(raw_value).ok_or(CalcError::Overflow)?;
            let formatted = format!("{formatted_num} {}", dst.display_suffix());
            let alternate = Some(format!(
                "{} · {formatted_src} {} → {}",
                src.dimension().label(),
                src.display_suffix(),
                dst.display_suffix()
            ));
            Ok(CalcResult {
                value: norm_converted,
                formatted,
                expression,
                alternate,
            })
        }
    }
}

fn format_plain_number(raw: CalcNumber) -> Result<(f64, String, Option<String>), CalcError> {
    match raw {
        CalcNumber::Int(val) => Ok((val as f64, val.to_string(), format_int_alternate(val))),
        CalcNumber::Float(raw_value) => {
            let (norm_val, formatted) =
                normalize_and_format_number(raw_value).ok_or(CalcError::Overflow)?;
            let alternate = format_decimal_alternate(norm_val);
            Ok((norm_val, formatted, alternate))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BaseKind {
    Hex = 16,
    Bin = 2,
    Oct = 8,
    Dec = 10,
}

impl BaseKind {
    fn parse(ident: &str) -> Option<Self> {
        match ident {
            "hex" => Some(Self::Hex),
            "bin" => Some(Self::Bin),
            "oct" => Some(Self::Oct),
            "dec" => Some(Self::Dec),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UnitDimension {
    Length,
    Mass,
    Temperature,
    DataSize,
}

impl UnitDimension {
    const fn label(self) -> &'static str {
        match self {
            Self::Length => "Length",
            Self::Mass => "Mass",
            Self::Temperature => "Temperature",
            Self::DataSize => "Data",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UnitKind {
    // Length
    Mm,
    Cm,
    M,
    Km,
    Inch,
    Ft,
    Yd,
    Mi,
    // Mass
    G,
    Kg,
    Oz,
    Lb,
    // Temperature
    Celsius,
    Fahrenheit,
    Kelvin,
    // Data sizes (SI 1000 & IEC 1024)
    B,
    Kb,
    Mb,
    Gb,
    Tb,
    Kib,
    Mib,
    Gib,
    Tib,
}

impl UnitKind {
    fn parse(ident: &str) -> Option<Self> {
        match ident {
            "mm" => Some(Self::Mm),
            "cm" => Some(Self::Cm),
            "m" => Some(Self::M),
            "km" => Some(Self::Km),
            "in" => Some(Self::Inch),
            "ft" => Some(Self::Ft),
            "yd" => Some(Self::Yd),
            "mi" => Some(Self::Mi),
            "g" => Some(Self::G),
            "kg" => Some(Self::Kg),
            "oz" => Some(Self::Oz),
            "lb" => Some(Self::Lb),
            "c" | "°c" => Some(Self::Celsius),
            "f" | "°f" => Some(Self::Fahrenheit),
            "k" => Some(Self::Kelvin),
            "b" => Some(Self::B),
            "kb" => Some(Self::Kb),
            "mb" => Some(Self::Mb),
            "gb" => Some(Self::Gb),
            "tb" => Some(Self::Tb),
            "kib" => Some(Self::Kib),
            "mib" => Some(Self::Mib),
            "gib" => Some(Self::Gib),
            "tib" => Some(Self::Tib),
            _ => None,
        }
    }

    const fn dimension(self) -> UnitDimension {
        match self {
            Self::Mm
            | Self::Cm
            | Self::M
            | Self::Km
            | Self::Inch
            | Self::Ft
            | Self::Yd
            | Self::Mi => UnitDimension::Length,
            Self::G | Self::Kg | Self::Oz | Self::Lb => UnitDimension::Mass,
            Self::Celsius | Self::Fahrenheit | Self::Kelvin => UnitDimension::Temperature,
            Self::B
            | Self::Kb
            | Self::Mb
            | Self::Gb
            | Self::Tb
            | Self::Kib
            | Self::Mib
            | Self::Gib
            | Self::Tib => UnitDimension::DataSize,
        }
    }

    const fn display_suffix(self) -> &'static str {
        match self {
            Self::Mm => "mm",
            Self::Cm => "cm",
            Self::M => "m",
            Self::Km => "km",
            Self::Inch => "in",
            Self::Ft => "ft",
            Self::Yd => "yd",
            Self::Mi => "mi",
            Self::G => "g",
            Self::Kg => "kg",
            Self::Oz => "oz",
            Self::Lb => "lb",
            Self::Celsius => "°C",
            Self::Fahrenheit => "°F",
            Self::Kelvin => "K",
            Self::B => "B",
            Self::Kb => "KB",
            Self::Mb => "MB",
            Self::Gb => "GB",
            Self::Tb => "TB",
            Self::Kib => "KiB",
            Self::Mib => "MiB",
            Self::Gib => "GiB",
            Self::Tib => "TiB",
        }
    }

    /// Linear scale factor to the dimension's SI base unit (meters, grams, or bytes).
    const fn linear_factor(self) -> Option<f64> {
        match self {
            // Length -> meters
            Self::Mm => Some(0.001),
            Self::Cm => Some(0.01),
            Self::M => Some(1.0),
            Self::Km => Some(1_000.0),
            Self::Inch => Some(0.0254),
            Self::Ft => Some(0.3048),
            Self::Yd => Some(0.9144),
            Self::Mi => Some(1_609.344),
            // Mass -> grams
            Self::G => Some(1.0),
            Self::Kg => Some(1_000.0),
            Self::Oz => Some(28.349_523_125),
            Self::Lb => Some(453.592_37),
            // Temperature is affine (handled separately)
            Self::Celsius | Self::Fahrenheit | Self::Kelvin => None,
            // Data sizes -> bytes
            Self::B => Some(1.0),
            Self::Kb => Some(1_000.0),
            Self::Mb => Some(1_000_000.0),
            Self::Gb => Some(1_000_000_000.0),
            Self::Tb => Some(1_000_000_000_000.0),
            Self::Kib => Some(1_024.0),
            Self::Mib => Some(1_048_576.0),
            Self::Gib => Some(1_073_741_824.0),
            Self::Tib => Some(1_099_511_627_776.0),
        }
    }
}

fn convert_unit(value: f64, src: UnitKind, dst: UnitKind) -> Result<f64, CalcError> {
    if src.dimension() != dst.dimension() {
        return Err(CalcError::IncompatibleUnits);
    }
    if src == dst {
        return value
            .is_finite()
            .then_some(value)
            .ok_or(CalcError::Overflow);
    }
    let out = match src.dimension() {
        UnitDimension::Temperature => {
            let celsius = match src {
                UnitKind::Celsius => value,
                UnitKind::Fahrenheit => (value - 32.0) * (5.0 / 9.0),
                UnitKind::Kelvin => value - 273.15,
                _ => return Err(CalcError::IncompatibleUnits),
            };
            match dst {
                UnitKind::Celsius => celsius,
                UnitKind::Fahrenheit => celsius * (9.0 / 5.0) + 32.0,
                UnitKind::Kelvin => celsius + 273.15,
                _ => return Err(CalcError::IncompatibleUnits),
            }
        }
        UnitDimension::Length | UnitDimension::Mass | UnitDimension::DataSize => {
            let src_factor = src.linear_factor().ok_or(CalcError::IncompatibleUnits)?;
            let dst_factor = dst.linear_factor().ok_or(CalcError::IncompatibleUnits)?;
            (value * src_factor) / dst_factor
        }
    };
    out.is_finite().then_some(out).ok_or(CalcError::Overflow)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConversionClause {
    Base(BaseKind),
    Unit { src: UnitKind, dst: UnitKind },
}

fn extract_conversion_clause(
    tokens: &[Token],
) -> Result<(&[Token], Option<ConversionClause>), CalcError> {
    let [body @ .., prep, target] = tokens else {
        return Ok((tokens, None));
    };
    if body.is_empty() || !matches!(prep.ident(), Some("in" | "to")) {
        return Ok((tokens, None));
    }
    let Some(target) = target.ident() else {
        return Ok((tokens, None));
    };
    if let Some(base) = BaseKind::parse(target) {
        return Ok((body, Some(ConversionClause::Base(base))));
    }
    let dst = UnitKind::parse(target).ok_or(CalcError::InvalidSyntax)?;
    let (source, expr) = body.split_last().ok_or(CalcError::InvalidSyntax)?;
    if expr.is_empty() {
        return Err(CalcError::InvalidSyntax);
    }
    let src = source
        .ident()
        .and_then(UnitKind::parse)
        .ok_or(CalcError::InvalidSyntax)?;
    Ok((expr, Some(ConversionClause::Unit { src, dst })))
}

/// Formats `raw` cleanly by preserving exact integers within `-2^53..=2^53` and normalizing
/// floating-point noise via 12-significant-digit rounding.
fn normalize_and_format_number(raw: f64) -> Option<(f64, String)> {
    if !raw.is_finite() {
        return None;
    }
    if raw == 0.0 {
        return Some((0.0, "0".to_owned()));
    }

    if raw.abs() <= MAX_EXACT_F64_INT && raw.fract() == 0.0 {
        let int_val = raw as i64;
        return Some((raw, int_val.to_string()));
    }

    round_to_significant_digits(raw)
}

fn round_to_significant_digits(raw: f64) -> Option<(f64, String)> {
    let neg = raw.is_sign_negative();
    let abs_val = raw.abs();
    let sci = format!("{abs_val:.11e}");
    let (mantissa_str, exp_str) = sci.split_once('e')?;
    let exp: i32 = exp_str.parse().ok()?;

    let mut digits: String = mantissa_str.chars().filter(|&c| c != '.').collect();
    while digits.len() > 1 && digits.ends_with('0') {
        digits.pop();
    }
    if digits == "0" {
        return Some((0.0, "0".to_owned()));
    }

    let body = format_significand(digits, exp)?;
    let formatted = if neg { format!("-{body}") } else { body };
    let normalized = formatted.parse::<f64>().unwrap_or(raw);
    let normalized = if normalized == 0.0 { 0.0 } else { normalized };
    Some((normalized, formatted))
}

fn format_significand(mut digits: String, exp: i32) -> Option<String> {
    if !(-6..12).contains(&exp) {
        if digits.len() > 1 {
            digits.insert(1, '.');
        }
        return Some(format!("{digits}e{exp}"));
    }
    if exp < 0 {
        let leading_zeros = usize::try_from(-exp - 1).ok()?;
        return Some(format!("0.{}{digits}", "0".repeat(leading_zeros)));
    }
    let int_count = usize::try_from(exp).ok()? + 1;
    if digits.len() <= int_count {
        digits.extend(std::iter::repeat_n('0', int_count - digits.len()));
    } else {
        digits.insert(int_count, '.');
    }
    Some(digits)
}

fn base_conversion_int(raw: CalcNumber) -> Result<(f64, i64), CalcError> {
    match raw {
        CalcNumber::Int(val) => {
            let int_val = i64::try_from(val).map_err(|_| CalcError::BaseOutOfRange)?;
            Ok((int_val as f64, int_val))
        }
        CalcNumber::Float(raw_value) => float_base_conversion_int(raw_value),
    }
}

fn float_base_conversion_int(raw_value: f64) -> Result<(f64, i64), CalcError> {
    if !raw_value.is_finite() {
        return Err(CalcError::Overflow);
    }
    let cleaned = if raw_value == 0.0 { 0.0 } else { raw_value };
    if cleaned.abs() >= MAX_EXACT_F64_INT {
        return Err(CalcError::ExactIntegerUnavailable);
    }
    let integral = if cleaned.fract() == 0.0 {
        cleaned
    } else {
        let rounded = cleaned.round();
        if (cleaned - rounded).abs() <= 1e-9 {
            if rounded == 0.0 { 0.0 } else { rounded }
        } else {
            return Err(CalcError::NonIntegerBase);
        }
    };
    let int_val = f64_to_exact_i64(integral).ok_or(CalcError::BaseOutOfRange)?;
    Ok((integral, int_val))
}

fn f64_to_exact_i64(val: f64) -> Option<i64> {
    if !val.is_finite() {
        return None;
    }
    if val.fract() != 0.0 {
        return None;
    }
    if val.abs() >= MAX_EXACT_F64_INT {
        return None;
    }
    Some(val as i64)
}

fn format_radix(val: i64, base: BaseKind) -> String {
    let mag = val.unsigned_abs();
    let sign = if val < 0 { "-" } else { "" };
    match base {
        BaseKind::Hex => format!("{sign}0x{mag:X}"),
        BaseKind::Bin => format!("{sign}0b{mag:b}"),
        BaseKind::Oct => format!("{sign}0o{mag:o}"),
        BaseKind::Dec => val.to_string(),
    }
}

fn format_int_alternate(val: i128) -> Option<String> {
    if val.unsigned_abs() > MAX_EXACT_F64_INT_U128 {
        return None;
    }
    let int_val = i64::try_from(val).ok()?;
    Some(format!(
        "HEX {} · BIN {}",
        format_radix(int_val, BaseKind::Hex),
        format_radix(int_val, BaseKind::Bin)
    ))
}

fn format_decimal_alternate(val: f64) -> Option<String> {
    if val.abs() >= MAX_EXACT_F64_INT || val.fract() != 0.0 {
        return None;
    }
    let int_val = f64_to_exact_i64(val)?;
    Some(format!(
        "HEX {} · BIN {}",
        format_radix(int_val, BaseKind::Hex),
        format_radix(int_val, BaseKind::Bin)
    ))
}

fn format_base_conversion_alternate(val: i64, primary: BaseKind) -> String {
    match primary {
        BaseKind::Hex => format!(
            "DEC {} · BIN {} · OCT {}",
            format_radix(val, BaseKind::Dec),
            format_radix(val, BaseKind::Bin),
            format_radix(val, BaseKind::Oct)
        ),
        BaseKind::Bin => format!(
            "DEC {} · HEX {} · OCT {}",
            format_radix(val, BaseKind::Dec),
            format_radix(val, BaseKind::Hex),
            format_radix(val, BaseKind::Oct)
        ),
        BaseKind::Oct => format!(
            "DEC {} · HEX {} · BIN {}",
            format_radix(val, BaseKind::Dec),
            format_radix(val, BaseKind::Hex),
            format_radix(val, BaseKind::Bin)
        ),
        BaseKind::Dec => format!(
            "HEX {} · BIN {}",
            format_radix(val, BaseKind::Hex),
            format_radix(val, BaseKind::Bin)
        ),
    }
}

fn normalize_expression(body: &str) -> String {
    body.split_whitespace().collect::<Vec<&str>>().join(" ")
}

fn normalize_expression_echo(body: &str) -> String {
    format!("{} =", normalize_expression(body))
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_exact;
