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

use std::f64::consts::{E, PI, TAU};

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

/// Minimum `i64` represented as exact `f64` (`-2^63`).
const MIN_I64_F64: f64 = -9_223_372_036_854_775_808.0;

/// Exclusive upper bound for `i64` in `f64` (`+2^63`).
const MAX_I64_EXCLUSIVE_F64: f64 = 9_223_372_036_854_775_808.0;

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

    fn handles_query(&self, ctx: &SearchContext<'_>) -> bool {
        ctx.enable_calculator
            && !ctx.trimmed_query.is_empty()
            && ctx.trimmed_query.len() <= MAX_EXPRESSION_BYTES
            && evaluate_expression(ctx.trimmed_query).is_some()
    }

    fn is_exclusive(&self, _ctx: &SearchContext<'_>) -> bool {
        false
    }

    fn query(&self, ctx: &SearchContext<'_>) -> Vec<DisplayRow> {
        if !ctx.enable_calculator {
            return Vec::new();
        }
        let Some(result) = evaluate_expression(ctx.trimmed_query) else {
            return Vec::new();
        };
        let feedback = format!("Copied {}", result.formatted);
        vec![DisplayRow {
            item_id: format!("{CALCULATOR_ITEM_ID_PREFIX}result"),
            kind: MenuKind::Calculator,
            badge: AppBadge::None,
            icon: "calculator".to_owned(),
            app_icon: String::new(),
            icon_path: None,
            app_id: String::new(),
            label: result.formatted.clone(),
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
        }]
    }
}

/// Evaluates `query` as a mathematical expression or base/unit conversion.
///
/// Returns `None` when `query` is empty, exceeds [`MAX_EXPRESSION_BYTES`], lacks a valid math
/// activation signal, contains invalid syntax or unknown identifiers, exceeds
/// [`MAX_RECURSION_DEPTH`], or produces a non-finite (`NaN`/`±Infinity`) or out-of-range result.
#[must_use]
pub fn evaluate_expression(query: &str) -> Option<CalcResult> {
    let trimmed = query.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_EXPRESSION_BYTES {
        return None;
    }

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

    let tokens = tokenize(body)?;
    if tokens.is_empty() {
        return None;
    }

    let (expr_tokens, conversion) = extract_conversion_clause(&tokens)?;
    if expr_tokens.is_empty() {
        return None;
    }

    let mut parser = Parser {
        tokens: expr_tokens,
        pos: 0,
        depth: 0,
        has_math_signal: forced_math || conversion.is_some(),
    };

    let raw_value = parser.parse_expr()?.value;
    if parser.pos != parser.tokens.len() || !raw_value.is_finite() || !parser.has_math_signal {
        return None;
    }

    let expression = normalize_expression_echo(body);

    match conversion {
        None => {
            let (norm_val, formatted) = normalize_and_format_number(raw_value)?;
            let alternate = format_decimal_alternate(norm_val);
            Some(CalcResult {
                value: norm_val,
                formatted,
                expression,
                alternate,
            })
        }
        Some(ConversionClause::Base(target_base)) => {
            let (norm_val, int_val) = base_conversion_int(raw_value)?;
            let formatted = format_radix(int_val, target_base);
            let alternate = Some(format_base_conversion_alternate(int_val, target_base));
            Some(CalcResult {
                value: norm_val,
                formatted,
                expression,
                alternate,
            })
        }
        Some(ConversionClause::Unit { src, dst }) => {
            let converted = convert_unit(raw_value, src, dst)?;
            let (norm_converted, formatted_num) = normalize_and_format_number(converted)?;
            let (_, formatted_src) = normalize_and_format_number(raw_value)?;
            let formatted = format!("{formatted_num} {}", dst.display_suffix());
            let alternate = Some(format!(
                "{} · {formatted_src} {} → {}",
                src.dimension().label(),
                src.display_suffix(),
                dst.display_suffix()
            ));
            Some(CalcResult {
                value: norm_converted,
                formatted,
                expression,
                alternate,
            })
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BaseKind {
    Hex,
    Bin,
    Oct,
    Dec,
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

fn convert_unit(value: f64, src: UnitKind, dst: UnitKind) -> Option<f64> {
    if src.dimension() != dst.dimension() {
        return None;
    }
    if src == dst {
        return value.is_finite().then_some(value);
    }
    let out = match src.dimension() {
        UnitDimension::Temperature => {
            let celsius = match src {
                UnitKind::Celsius => value,
                UnitKind::Fahrenheit => (value - 32.0) * (5.0 / 9.0),
                UnitKind::Kelvin => value - 273.15,
                _ => return None,
            };
            match dst {
                UnitKind::Celsius => celsius,
                UnitKind::Fahrenheit => celsius * (9.0 / 5.0) + 32.0,
                UnitKind::Kelvin => celsius + 273.15,
                _ => return None,
            }
        }
        UnitDimension::Length | UnitDimension::Mass | UnitDimension::DataSize => {
            let src_factor = src.linear_factor()?;
            let dst_factor = dst.linear_factor()?;
            (value * src_factor) / dst_factor
        }
    };
    out.is_finite().then_some(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConversionClause {
    Base(BaseKind),
    Unit { src: UnitKind, dst: UnitKind },
}

fn extract_conversion_clause(tokens: &[Token]) -> Option<(&[Token], Option<ConversionClause>)> {
    if tokens.len() >= 3
        && let TokenKind::Ident(prep) = &tokens[tokens.len() - 2].kind
        && (prep == "in" || prep == "to")
        && let TokenKind::Ident(target) = &tokens[tokens.len() - 1].kind
    {
        if let Some(base) = BaseKind::parse(target) {
            return Some((
                &tokens[..tokens.len() - 2],
                Some(ConversionClause::Base(base)),
            ));
        }
        if let Some(dst) = UnitKind::parse(target) {
            if tokens.len() < 4 {
                return None;
            }
            let TokenKind::Ident(src_ident) = &tokens[tokens.len() - 3].kind else {
                return None;
            };
            let src = UnitKind::parse(src_ident)?;
            if src.dimension() != dst.dimension() {
                return None;
            }
            return Some((
                &tokens[..tokens.len() - 3],
                Some(ConversionClause::Unit { src, dst }),
            ));
        }
        // Trailing `in <unknown>` or `to <unknown>` is not a valid expression.
        return None;
    }
    Some((tokens, None))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NumberBase {
    Decimal,
    Radix,
}

#[derive(Clone, Debug, PartialEq)]
enum TokenKind {
    Number(f64, NumberBase),
    Ident(String),
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Caret,
    LParen,
    RParen,
    Comma,
}

#[derive(Clone, Debug, PartialEq)]
struct Token {
    kind: TokenKind,
    leading_space: bool,
}

fn tokenize(input: &str) -> Option<Vec<Token>> {
    let chars: Vec<char> = input.chars().collect();
    let len = chars.len();
    let mut idx = 0usize;
    let mut tokens = Vec::with_capacity(len / 2 + 4);

    while idx < len {
        let mut leading_space = false;
        while idx < len && chars[idx].is_whitespace() {
            leading_space = true;
            idx += 1;
        }
        if idx >= len {
            break;
        }

        let ch = chars[idx];
        match ch {
            '+' => {
                tokens.push(Token {
                    kind: TokenKind::Plus,
                    leading_space,
                });
                idx += 1;
            }
            '-' | '\u{2212}' => {
                tokens.push(Token {
                    kind: TokenKind::Minus,
                    leading_space,
                });
                idx += 1;
            }
            '*' => {
                if idx + 1 < len && chars[idx + 1] == '*' {
                    tokens.push(Token {
                        kind: TokenKind::Caret,
                        leading_space,
                    });
                    idx += 2;
                } else {
                    tokens.push(Token {
                        kind: TokenKind::Star,
                        leading_space,
                    });
                    idx += 1;
                }
            }
            '\u{00D7}' => {
                tokens.push(Token {
                    kind: TokenKind::Star,
                    leading_space,
                });
                idx += 1;
            }
            '/' | '\u{00F7}' => {
                tokens.push(Token {
                    kind: TokenKind::Slash,
                    leading_space,
                });
                idx += 1;
            }
            '%' => {
                tokens.push(Token {
                    kind: TokenKind::Percent,
                    leading_space,
                });
                idx += 1;
            }
            '^' => {
                tokens.push(Token {
                    kind: TokenKind::Caret,
                    leading_space,
                });
                idx += 1;
            }
            '(' => {
                tokens.push(Token {
                    kind: TokenKind::LParen,
                    leading_space,
                });
                idx += 1;
            }
            ')' => {
                tokens.push(Token {
                    kind: TokenKind::RParen,
                    leading_space,
                });
                idx += 1;
            }
            ',' => {
                tokens.push(Token {
                    kind: TokenKind::Comma,
                    leading_space,
                });
                idx += 1;
            }
            'π' | 'Π' => {
                tokens.push(Token {
                    kind: TokenKind::Ident("pi".to_owned()),
                    leading_space,
                });
                idx += 1;
            }
            '°' => {
                // Support `°C` / `°F` temperature units.
                if idx + 1 < len && matches!(chars[idx + 1], 'c' | 'C' | 'f' | 'F') {
                    let unit_char = chars[idx + 1].to_ascii_lowercase();
                    idx += 2;
                    if idx < len && (chars[idx].is_ascii_alphanumeric() || chars[idx] == '_') {
                        return None;
                    }
                    tokens.push(Token {
                        kind: TokenKind::Ident(format!("°{unit_char}")),
                        leading_space,
                    });
                } else {
                    return None;
                }
            }
            '0'..='9' | '.' => {
                let (val, base, next_idx) = scan_number(&chars, idx)?;
                tokens.push(Token {
                    kind: TokenKind::Number(val, base),
                    leading_space,
                });
                idx = next_idx;
            }
            c if c.is_ascii_alphabetic() => {
                let start = idx;
                idx += 1;
                while idx < len && chars[idx].is_ascii_alphanumeric() {
                    idx += 1;
                }
                let ident: String = chars[start..idx]
                    .iter()
                    .map(char::to_ascii_lowercase)
                    .collect();
                tokens.push(Token {
                    kind: TokenKind::Ident(ident),
                    leading_space,
                });
            }
            _ => return None,
        }
    }

    Some(tokens)
}

fn scan_number(chars: &[char], start: usize) -> Option<(f64, NumberBase, usize)> {
    let len = chars.len();

    // Check radix literals: `0x...`, `0b...`, `0o...`.
    // Keep `0b to kb` (0 bytes) and `0oz to g` (0 ounces) working by avoiding radix mode when
    // `0` is followed directly by standalone unit `b` or `oz`.
    if chars[start] == '0' && start + 1 < len {
        let prefix = chars[start + 1].to_ascii_lowercase();
        let radix_opt = match prefix {
            'x' => Some(16u32),
            'b' => {
                let is_radix = start + 2 < len
                    && (chars[start + 2].is_ascii_alphanumeric() || chars[start + 2] == '_');
                is_radix.then_some(2u32)
            }
            'o' => {
                let is_oz_unit = start + 2 < len
                    && matches!(chars[start + 2], 'z' | 'Z')
                    && !(start + 3 < len
                        && (chars[start + 3].is_ascii_alphanumeric() || chars[start + 3] == '_'));
                (!is_oz_unit).then_some(8u32)
            }
            _ => None,
        };
        if let Some(radix) = radix_opt {
            return scan_radix_literal(chars, start + 2, radix);
        }
    }

    let mut idx = start;
    let mut buf = String::new();
    let mut has_int_digits = false;
    let mut has_frac_digits = false;

    // Integer part.
    while idx < len {
        let ch = chars[idx];
        if ch.is_ascii_digit() {
            buf.push(ch);
            has_int_digits = true;
            idx += 1;
        } else if ch == '_' {
            // Underscore only allowed between digits.
            if !has_int_digits || idx + 1 >= len || !chars[idx + 1].is_ascii_digit() {
                return None;
            }
            idx += 1;
        } else {
            break;
        }
    }

    // Fractional part.
    if idx < len && chars[idx] == '.' {
        buf.push('.');
        idx += 1;
        while idx < len {
            let ch = chars[idx];
            if ch.is_ascii_digit() {
                buf.push(ch);
                has_frac_digits = true;
                idx += 1;
            } else if ch == '_' {
                if !has_frac_digits || idx + 1 >= len || !chars[idx + 1].is_ascii_digit() {
                    return None;
                }
                idx += 1;
            } else {
                break;
            }
        }
        // Require at least one fractional digit after `.` (rejects `1.`, `.`, and `1.2.3`).
        if !has_frac_digits {
            return None;
        }
    }

    if !has_int_digits && !has_frac_digits {
        return None;
    }

    // Reject a second decimal point immediately following a number (e.g. version strings `1.2.3`).
    if idx < len && chars[idx] == '.' {
        return None;
    }

    // Scientific notation: `e`/`E` followed by optional `+`/`-` and at least one digit.
    // Note: `2e` (without following exponent digits) stops here so `e` scans as Euler's constant.
    if idx < len && matches!(chars[idx], 'e' | 'E') {
        let mut exp_idx = idx + 1;
        let mut exp_sign: Option<char> = None;
        if exp_idx < len && matches!(chars[exp_idx], '+' | '-') {
            exp_sign = Some(chars[exp_idx]);
            exp_idx += 1;
        }
        if exp_idx < len && chars[exp_idx].is_ascii_digit() {
            buf.push('e');
            if let Some(sign) = exp_sign {
                buf.push(sign);
            }
            while exp_idx < len {
                let ch = chars[exp_idx];
                if ch.is_ascii_digit() {
                    buf.push(ch);
                    exp_idx += 1;
                } else if ch == '_' {
                    if exp_idx + 1 >= len || !chars[exp_idx + 1].is_ascii_digit() {
                        return None;
                    }
                    exp_idx += 1;
                } else {
                    break;
                }
            }
            if exp_idx < len && chars[exp_idx] == '.' {
                return None;
            }
            idx = exp_idx;
        }
    }

    let val: f64 = buf.parse().ok()?;
    if !val.is_finite() {
        return None;
    }
    Some((val, NumberBase::Decimal, idx))
}

fn scan_radix_literal(
    chars: &[char],
    start: usize,
    radix: u32,
) -> Option<(f64, NumberBase, usize)> {
    let len = chars.len();
    let mut idx = start;
    let mut digits = String::new();

    while idx < len {
        let ch = chars[idx];
        if ch.is_digit(radix) {
            digits.push(ch);
            idx += 1;
        } else if ch == '_' {
            if digits.is_empty() || idx + 1 >= len || !chars[idx + 1].is_digit(radix) {
                return None;
            }
            idx += 1;
        } else if ch.is_ascii_alphanumeric() || ch == '.' {
            // Invalid digit for this radix (e.g. `0b2`, `0o8`, `0xgg`, `0xff.5`).
            return None;
        } else {
            break;
        }
    }

    if digits.is_empty() {
        return None;
    }

    let parsed = u64::from_str_radix(&digits, radix).ok()?;
    let val = parsed as f64;
    if !val.is_finite() {
        return None;
    }
    Some((val, NumberBase::Radix, idx))
}

#[derive(Clone, Copy, Debug)]
struct EvalTerm {
    value: f64,
    is_bare_percent: bool,
}

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
    depth: usize,
    has_math_signal: bool,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&'a Token> {
        self.tokens.get(self.pos)
    }

    fn peek_offset(&self, offset: usize) -> Option<&'a Token> {
        self.tokens.get(self.pos.checked_add(offset)?)
    }

    fn advance(&mut self) -> Option<&'a Token> {
        let tok = self.tokens.get(self.pos)?;
        self.pos += 1;
        Some(tok)
    }

    fn enter_depth(&mut self) -> Option<()> {
        self.depth += 1;
        if self.depth > MAX_RECURSION_DEPTH {
            return None;
        }
        Some(())
    }

    fn exit_depth(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn parse_expr(&mut self) -> Option<EvalTerm> {
        self.parse_add_sub()
    }

    fn parse_add_sub(&mut self) -> Option<EvalTerm> {
        let mut lhs = self.parse_mul_div()?;

        while let Some(tok) = self.peek() {
            let op = match tok.kind {
                TokenKind::Plus => '+',
                TokenKind::Minus => '-',
                _ => break,
            };
            self.advance();
            self.has_math_signal = true;
            let rhs = self.parse_mul_div()?;

            let value = if !lhs.is_bare_percent && rhs.is_bare_percent {
                // Natural additive percentage: `200 + 15% == 230`, `200 - 15% == 170`.
                if op == '+' {
                    lhs.value + lhs.value * rhs.value
                } else {
                    lhs.value - lhs.value * rhs.value
                }
            } else if op == '+' {
                lhs.value + rhs.value
            } else {
                lhs.value - rhs.value
            };

            if !value.is_finite() {
                return None;
            }
            lhs = EvalTerm {
                value,
                is_bare_percent: false,
            };
        }

        Some(lhs)
    }

    fn parse_mul_div(&mut self) -> Option<EvalTerm> {
        let mut lhs = self.parse_unary()?;

        while let Some(tok) = self.peek() {
            match &tok.kind {
                TokenKind::Star => {
                    self.advance();
                    self.has_math_signal = true;
                    let rhs = self.parse_unary()?;
                    let value = lhs.value * rhs.value;
                    if !value.is_finite() {
                        return None;
                    }
                    lhs = EvalTerm {
                        value,
                        is_bare_percent: false,
                    };
                }
                TokenKind::Slash => {
                    self.advance();
                    self.has_math_signal = true;
                    let rhs = self.parse_unary()?;
                    if rhs.value == 0.0 {
                        return None;
                    }
                    let value = lhs.value / rhs.value;
                    if !value.is_finite() {
                        return None;
                    }
                    lhs = EvalTerm {
                        value,
                        is_bare_percent: false,
                    };
                }
                TokenKind::Percent => {
                    // Only binary modulo reaches here; postfix `%` and `% of` are consumed inside
                    // `parse_postfix`.
                    self.advance();
                    self.has_math_signal = true;
                    let rhs = self.parse_unary()?;
                    if rhs.value == 0.0 {
                        return None;
                    }
                    let value = lhs.value % rhs.value;
                    if !value.is_finite() {
                        return None;
                    }
                    lhs = EvalTerm {
                        value,
                        is_bare_percent: false,
                    };
                }
                _ if self.starts_implicit_mul() => {
                    self.has_math_signal = true;
                    let rhs = self.parse_power()?;
                    let value = lhs.value * rhs.value;
                    if !value.is_finite() {
                        return None;
                    }
                    lhs = EvalTerm {
                        value,
                        is_bare_percent: false,
                    };
                }
                _ => break,
            }
        }

        Some(lhs)
    }

    /// Safe implicit multiplication starts before `(` or a known constant/function identifier
    /// (e.g. `2pi`, `2(3+4)`, `(1+2)(3+4)`, `2sin(0)`), never before a bare number literal.
    fn starts_implicit_mul(&self) -> bool {
        let Some(tok) = self.peek() else {
            return false;
        };
        match &tok.kind {
            TokenKind::LParen => true,
            TokenKind::Ident(name) => {
                lookup_constant(name).is_some()
                    || (is_known_function(name)
                        && matches!(
                            self.peek_offset(1).map(|t| &t.kind),
                            Some(TokenKind::LParen)
                        ))
            }
            _ => false,
        }
    }

    /// Unary `+` / `-` binds looser than `^`, so `-2^2 == -(2^2) == -4` and `2^-3 == 0.125`.
    fn parse_unary(&mut self) -> Option<EvalTerm> {
        let tok = self.peek()?;
        match tok.kind {
            TokenKind::Plus => {
                self.advance();
                self.enter_depth()?;
                let inner = self.parse_unary();
                self.exit_depth();
                inner
            }
            TokenKind::Minus => {
                self.advance();
                self.enter_depth()?;
                let inner = self.parse_unary();
                self.exit_depth();
                let term = inner?;
                let value = -term.value;
                if !value.is_finite() {
                    return None;
                }
                Some(EvalTerm {
                    value,
                    is_bare_percent: term.is_bare_percent,
                })
            }
            _ => self.parse_power(),
        }
    }

    /// Right-associative exponentiation (`2^3^2 == 512`, `2^-3 == 0.125`).
    fn parse_power(&mut self) -> Option<EvalTerm> {
        let base = self.parse_postfix()?;
        if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Caret)) {
            self.advance();
            self.has_math_signal = true;
            self.enter_depth()?;
            let exp = self.parse_unary();
            self.exit_depth();
            let exp = exp?;
            let value = base.value.powf(exp.value);
            if !value.is_finite() {
                return None;
            }
            return Some(EvalTerm {
                value,
                is_bare_percent: false,
            });
        }
        Some(base)
    }

    /// Handles postfix `%` (`50% -> 0.5`) and `% of <unary>` (`25% of 400 -> 100`), leaving binary
    /// modulo (`10 % 3`, `10 % -3`, `10 % (1+2)`) for [`Self::parse_mul_div`].
    fn parse_postfix(&mut self) -> Option<EvalTerm> {
        let mut term = self.parse_primary()?;

        while let Some(tok) = self.peek() {
            if tok.kind != TokenKind::Percent {
                break;
            }
            if !self.is_postfix_percent() {
                break;
            }
            self.advance();
            self.has_math_signal = true;

            if matches!(
                self.peek().map(|t| &t.kind),
                Some(TokenKind::Ident(word)) if word == "of"
            ) {
                self.advance();
                self.enter_depth()?;
                let target = self.parse_unary();
                self.exit_depth();
                let target = target?;
                let value = (term.value / 100.0) * target.value;
                if !value.is_finite() {
                    return None;
                }
                term = EvalTerm {
                    value,
                    is_bare_percent: false,
                };
            } else {
                let value = term.value / 100.0;
                if !value.is_finite() {
                    return None;
                }
                term = EvalTerm {
                    value,
                    is_bare_percent: true,
                };
            }
        }

        Some(term)
    }

    /// Distinguishes postfix `%` / `% of` from binary modulo `%`.
    fn is_postfix_percent(&self) -> bool {
        let Some(pct) = self.peek() else {
            return false;
        };
        let Some(next) = self.peek_offset(1) else {
            // End of input: `50%`, `200 + 15%`.
            return true;
        };
        match &next.kind {
            TokenKind::Ident(word) if word == "of" => true,
            TokenKind::RParen
            | TokenKind::Comma
            | TokenKind::Star
            | TokenKind::Slash
            | TokenKind::Caret
            | TokenKind::Percent => true,
            TokenKind::Plus | TokenKind::Minus => {
                // `10 % -3` (space before `%`, sign attached to operand) is binary modulo;
                // `50% - 20%` and `50% + 25%` are postfix percentage followed by +/-.
                let is_unary_mod_rhs = pct.leading_space
                    && self.peek_offset(2).is_some_and(|after| {
                        !after.leading_space
                            && matches!(
                                after.kind,
                                TokenKind::Number(_, _) | TokenKind::Ident(_) | TokenKind::LParen
                            )
                    });
                !is_unary_mod_rhs
            }
            // Followed directly by a value (`10 % 3`, `10%3`, `10 % (2+1)`, `10 % pi`): modulo.
            TokenKind::Number(_, _) | TokenKind::Ident(_) | TokenKind::LParen => false,
        }
    }

    fn parse_primary(&mut self) -> Option<EvalTerm> {
        let tok = self.advance()?;
        match &tok.kind {
            TokenKind::Number(val, base) => {
                if *base == NumberBase::Radix {
                    self.has_math_signal = true;
                }
                Some(EvalTerm {
                    value: *val,
                    is_bare_percent: false,
                })
            }
            TokenKind::Ident(name) => {
                if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::LParen)) {
                    self.advance(); // consume `(`
                    self.has_math_signal = true;
                    self.enter_depth()?;
                    let args_res = self.parse_call_args();
                    self.exit_depth();
                    let args = args_res?;
                    let value = eval_function(name, &args)?;
                    Some(EvalTerm {
                        value,
                        is_bare_percent: false,
                    })
                } else {
                    let value = lookup_constant(name)?;
                    Some(EvalTerm {
                        value,
                        is_bare_percent: false,
                    })
                }
            }
            TokenKind::LParen => {
                self.enter_depth()?;
                let inner = self.parse_expr();
                self.exit_depth();
                let term = inner?;
                let closing = self.advance()?;
                if closing.kind != TokenKind::RParen {
                    return None;
                }
                Some(EvalTerm {
                    value: term.value,
                    is_bare_percent: false,
                })
            }
            _ => None,
        }
    }

    fn parse_call_args(&mut self) -> Option<Vec<f64>> {
        let mut args = Vec::new();
        if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::RParen)) {
            return None;
        }
        loop {
            let arg = self.parse_expr()?;
            if !arg.value.is_finite() {
                return None;
            }
            args.push(arg.value);
            let next = self.advance()?;
            match next.kind {
                TokenKind::Comma => continue,
                TokenKind::RParen => return Some(args),
                _ => return None,
            }
        }
    }
}

fn lookup_constant(name: &str) -> Option<f64> {
    match name {
        "pi" => Some(PI),
        "e" => Some(E),
        "tau" => Some(TAU),
        _ => None,
    }
}

fn is_known_function(name: &str) -> bool {
    matches!(
        name,
        "sin"
            | "cos"
            | "tan"
            | "asin"
            | "acos"
            | "atan"
            | "sqrt"
            | "cbrt"
            | "abs"
            | "ln"
            | "log10"
            | "log2"
            | "exp"
            | "floor"
            | "ceil"
            | "round"
            | "min"
            | "max"
            | "deg"
            | "rad"
    )
}

fn eval_function(name: &str, args: &[f64]) -> Option<f64> {
    let val = match name {
        "sin" => {
            let x = single_arg(args)?;
            snap_trig_zero(x, x.sin())
        }
        "cos" => {
            let x = single_arg(args)?;
            snap_trig_zero(x, x.cos())
        }
        "tan" => {
            let x = single_arg(args)?;
            snap_trig_zero(x, x.tan())
        }
        "asin" => single_arg(args)?.asin(),
        "acos" => single_arg(args)?.acos(),
        "atan" => single_arg(args)?.atan(),
        "sqrt" => single_arg(args)?.sqrt(),
        "cbrt" => single_arg(args)?.cbrt(),
        "abs" => single_arg(args)?.abs(),
        "ln" => single_arg(args)?.ln(),
        "log10" => single_arg(args)?.log10(),
        "log2" => single_arg(args)?.log2(),
        "exp" => single_arg(args)?.exp(),
        "floor" => single_arg(args)?.floor(),
        "ceil" => single_arg(args)?.ceil(),
        "round" => single_arg(args)?.round(),
        "deg" => single_arg(args)?.to_degrees(),
        "rad" => single_arg(args)?.to_radians(),
        "min" => {
            if args.len() < 2 {
                return None;
            }
            let mut best = args[0];
            for &x in &args[1..] {
                if x < best {
                    best = x;
                }
            }
            best
        }
        "max" => {
            if args.len() < 2 {
                return None;
            }
            let mut best = args[0];
            for &x in &args[1..] {
                if x > best {
                    best = x;
                }
            }
            best
        }
        _ => return None,
    };
    val.is_finite().then_some(val)
}

fn single_arg(args: &[f64]) -> Option<f64> {
    if args.len() == 1 { Some(args[0]) } else { None }
}

/// Cleans `sin(pi)` / `cos(pi/2)` / `tan(pi)` `~1e-16` IEEE 754 `PI` rounding residue to `0.0`
/// without disturbing genuine tiny-angle evaluations like `sin(1e-16)`.
fn snap_trig_zero(arg: f64, res: f64) -> f64 {
    if arg.abs() > 1e-6 && res.abs() < 1e-15 {
        0.0
    } else {
        res
    }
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

    let body = if (-6..12).contains(&exp) {
        if exp >= 0 {
            let int_count = usize::try_from(exp).ok()? + 1;
            if digits.len() <= int_count {
                let mut out = digits;
                for _ in 0..(int_count - out.len()) {
                    out.push('0');
                }
                out
            } else {
                format!("{}.{}", &digits[..int_count], &digits[int_count..])
            }
        } else {
            let leading_zeros = usize::try_from(-exp - 1).ok()?;
            let mut out = String::with_capacity(2 + leading_zeros + digits.len());
            out.push_str("0.");
            for _ in 0..leading_zeros {
                out.push('0');
            }
            out.push_str(&digits);
            out
        }
    } else if digits.len() == 1 {
        format!("{digits}e{exp}")
    } else {
        format!("{}.{}e{exp}", &digits[..1], &digits[1..])
    };

    let formatted = if neg { format!("-{body}") } else { body };
    let normalized = formatted.parse::<f64>().unwrap_or(raw);
    let normalized = if normalized == 0.0 { 0.0 } else { normalized };
    Some((normalized, formatted))
}

fn base_conversion_int(raw_value: f64) -> Option<(f64, i64)> {
    if !raw_value.is_finite() {
        return None;
    }
    let cleaned = if raw_value == 0.0 { 0.0 } else { raw_value };
    let integral = if cleaned.fract() == 0.0 {
        cleaned
    } else if cleaned.abs() <= MAX_EXACT_F64_INT {
        let rounded = cleaned.round();
        if (cleaned - rounded).abs() <= 1e-9 {
            if rounded == 0.0 { 0.0 } else { rounded }
        } else {
            return None;
        }
    } else {
        return None;
    };
    let int_val = f64_to_exact_i64(integral)?;
    Some((integral, int_val))
}

fn f64_to_exact_i64(val: f64) -> Option<i64> {
    if !val.is_finite() || val.fract() != 0.0 {
        return None;
    }
    if !(MIN_I64_F64..MAX_I64_EXCLUSIVE_F64).contains(&val) {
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

fn format_decimal_alternate(val: f64) -> Option<String> {
    if val.abs() > MAX_EXACT_F64_INT || val.fract() != 0.0 {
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

fn normalize_expression_echo(body: &str) -> String {
    let collapsed: String = body.split_whitespace().collect::<Vec<&str>>().join(" ");
    format!("{collapsed} =")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launcher::LauncherSnapshot;
    use crate::launcher::model::RowSection;

    fn eval(query: &str) -> CalcResult {
        match evaluate_expression(query) {
            Some(res) => res,
            None => panic!("expected `{query}` to evaluate successfully"),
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
        assert_eq!(eval("2 + 3 * 4").formatted, "14");
        assert_eq!(eval("(2 + 3) * 4").formatted, "20");
        assert_eq!(eval("10 - 3 - 2").formatted, "5");
        assert_eq!(eval("24 / 6 / 2").formatted, "2");
        assert_eq!(eval("10 % 3").formatted, "1");
        assert_eq!(eval("10%3").formatted, "1");
        assert_eq!(eval("10 % (1 + 2)").formatted, "1");
        assert_eq!(eval("10 % -3").formatted, "1");
        assert_eq!(eval("6 * 7").formatted, "42");
        assert_eq!(eval("6 * 7").expression, "6 * 7 =");
        assert_eq!(eval("6 * 7 =").formatted, "42");
        assert_eq!(eval("6 * 7 =").expression, "6 * 7 =");
        assert_eq!(eval("2 × 3 + 8 ÷ 2 − 1").formatted, "9");
        assert_eq!(eval("1_000_000 + 2_500").formatted, "1002500");
        assert_eq!(eval("1e-3 * 1000").formatted, "1");
        assert_eq!(eval(".5 + .25").formatted, "0.75");
    }

    #[test]
    fn right_associative_exponentiation_and_unary_precedence() {
        assert_eq!(eval("2^3^2").formatted, "512");
        assert_eq!(eval("2^10 + 48").formatted, "1072");
        assert_eq!(eval("2**10").formatted, "1024");
        // Unary binds looser than `^`: `-2^2 == -(2^2) == -4`, `2^-3 == 0.125`.
        assert_eq!(eval("-2^2").formatted, "-4");
        assert_eq!(eval("(-2)^2").formatted, "4");
        assert_eq!(eval("2^-3").formatted, "0.125");
        assert_eq!(eval("-2^3^2").formatted, "-512");
        assert_eq!(eval("2 * -3").formatted, "-6");
        assert_eq!(eval("2 + +3").formatted, "5");
        assert_eq!(eval("--5 + 1").formatted, "6");
    }

    #[test]
    fn implicit_multiplication_works_without_breaking_literals() {
        assert_eq!(eval("2(3 + 4)").formatted, "14");
        assert_eq!(eval("(1 + 2)(3 + 4)").formatted, "21");
        assert_close(eval("2pi").value, 2.0 * PI, 1e-10);
        assert_close(eval("2π").value, 2.0 * PI, 1e-10);
        assert_close(eval("2e + 3").value, 2.0 * E + 3.0, 1e-10);
        assert_eq!(eval("2sin(0)").formatted, "0");
        assert_eq!(eval("2 sqrt(9)").formatted, "6");
        assert_eq!(eval("(1 + 2)sqrt(16)").formatted, "12");
        assert_eq!(eval("2(3 + 4)^2").formatted, "98");
        // Scientific notation `2e+3` stays a single literal, not `2 * e + 3`.
        assert_eq!(eval("=2e+3").formatted, "2000");
        assert_eq!(eval("2e+3 + 1").formatted, "2001");
        // Two adjacent numbers are NOT implicitly multiplied.
        assert!(evaluate_expression("2 3").is_none());
        assert!(evaluate_expression("2025 12").is_none());
    }

    #[test]
    fn percentages_and_modulo_disambiguation() {
        assert_eq!(eval("25% of 400").formatted, "100");
        assert_eq!(eval("(10 + 15)% of 400").formatted, "100");
        assert_eq!(eval("25% of 20% of 1000").formatted, "50");
        assert_eq!(eval("50 + 25% of 400").formatted, "150");
        assert_eq!(eval("200 + 15%").formatted, "230");
        assert_eq!(eval("200 - 15%").formatted, "170");
        assert_eq!(eval("100 + 10% + 10%").formatted, "121");
        assert_eq!(eval("50%").formatted, "0.5");
        assert_eq!(eval("50% * 200").formatted, "100");
        assert_eq!(eval("50% + 25%").formatted, "0.75");
        assert_eq!(eval("50% - 20%").formatted, "0.3");
        assert_eq!(eval("10 % 3").formatted, "1");
    }

    #[test]
    fn built_in_constants_and_functions() {
        assert_close(eval("=pi").value, PI, 1e-10);
        assert_close(eval("=π").value, PI, 1e-10);
        assert_close(eval("=e").value, E, 1e-10);
        assert_close(eval("=tau").value, TAU, 1e-10);

        assert_eq!(eval("sin(0)").formatted, "0");
        assert_eq!(eval("sin(pi)").formatted, "0");
        assert_eq!(eval("cos(0)").formatted, "1");
        assert_eq!(eval("cos(pi/2)").formatted, "0");
        assert_eq!(eval("tan(0)").formatted, "0");
        assert_eq!(eval("tan(pi)").formatted, "0");
        assert_close(eval("asin(1)").value, PI / 2.0, 1e-10);
        assert_eq!(eval("acos(1)").formatted, "0");
        assert_eq!(eval("atan(0)").formatted, "0");
        assert_eq!(eval("sqrt(144)").formatted, "12");
        assert_eq!(eval("SQRT(81)").formatted, "9");
        assert_eq!(eval("cbrt(-27)").formatted, "-3");
        assert_eq!(eval("abs(-42.5)").formatted, "42.5");
        assert_eq!(eval("ln(e)").formatted, "1");
        assert_eq!(eval("log10(1000)").formatted, "3");
        assert_eq!(eval("log2(1024)").formatted, "10");
        assert_eq!(eval("exp(0)").formatted, "1");
        assert_eq!(eval("floor(3.9)").formatted, "3");
        assert_eq!(eval("ceil(3.1)").formatted, "4");
        assert_eq!(eval("round(3.5)").formatted, "4");
        assert_eq!(eval("min(5, 2)").formatted, "2");
        assert_eq!(eval("max(5, 2)").formatted, "5");
        assert_eq!(eval("deg(pi)").formatted, "180");
        assert_close(eval("rad(180)").value, PI, 1e-10);

        // Wrong arity rejected.
        assert!(evaluate_expression("sin()").is_none());
        assert!(evaluate_expression("sin(1, 2)").is_none());
        assert!(evaluate_expression("min(1)").is_none());
    }

    #[test]
    fn hex_bin_oct_parsing_and_base_conversions() {
        let hex_lit = eval("0xff");
        assert_eq!(hex_lit.formatted, "255");
        assert_eq!(
            hex_lit.alternate.as_deref(),
            Some("HEX 0xFF · BIN 0b11111111")
        );

        assert_eq!(eval("= 0xff").formatted, "255");
        assert_eq!(eval("0b1010_0101").formatted, "165");
        assert_eq!(eval("0o755").formatted, "493");
        assert_eq!(eval("0xff + 1").formatted, "256");

        let to_hex = eval("255 to hex");
        assert_eq!(to_hex.formatted, "0xFF");
        assert_eq!(
            to_hex.alternate.as_deref(),
            Some("DEC 255 · BIN 0b11111111 · OCT 0o377")
        );

        assert_eq!(eval("42 in bin").formatted, "0b101010");
        assert_eq!(eval("493 to oct").formatted, "0o755");
        assert_eq!(eval("0x2a to dec").formatted, "42");
        assert_eq!(eval("-42 to hex").formatted, "-0x2A");
        assert_eq!(eval("-42 to bin").formatted, "-0b101010");
        assert_eq!(eval("(16 + 16) in hex").formatted, "0x20");

        // Exact `f64` integers above 2^53 up to `i64::MIN` / `< 2^63`, plus FP noise snapping.
        assert_eq!(eval("2^60 to hex").formatted, "0x1000000000000000");
        assert_eq!(eval("-2^63 to hex").formatted, "-0x8000000000000000");
        assert_eq!(eval("(0.1 + 0.2) * 10 to hex").formatted, "0x3");

        // Non-integers or out-of-range values rejected for base conversions.
        assert!(evaluate_expression("2^63 to hex").is_none());
        assert!(evaluate_expression("1000000000000.1 to hex").is_none());
        assert!(evaluate_expression("3.5 to hex").is_none());
        assert!(evaluate_expression("1e30 to hex").is_none());
        assert!(evaluate_expression("0x").is_none());
        assert!(evaluate_expression("0xGG").is_none());
        assert!(evaluate_expression("0b2").is_none());
        assert!(evaluate_expression("0o8").is_none());
    }

    #[test]
    fn unit_conversions_length_mass_temperature_and_data() {
        let km_mi = eval("100 km to mi");
        assert_eq!(km_mi.formatted, "62.1371192237 mi");
        assert_eq!(km_mi.alternate.as_deref(), Some("Length · 100 km → mi"));

        assert_eq!(eval("10 in to cm").formatted, "25.4 cm");
        assert_eq!(eval("10 in in cm").formatted, "25.4 cm");
        assert_eq!(eval("2.54 cm in in").formatted, "1 in");
        assert_eq!(eval("2.54 cm to in").formatted, "1 in");
        assert_eq!(eval("1 ft to in").formatted, "12 in");
        assert_eq!(eval("1 yd to ft").formatted, "3 ft");
        assert_eq!(eval("1000 mm in m").formatted, "1 m");
        assert_eq!(eval("10m to cm").formatted, "1000 cm");

        assert_eq!(eval("16 oz to lb").formatted, "1 lb");
        assert_eq!(eval("1000 g to kg").formatted, "1 kg");
        assert_eq!(eval("1 lb to g").formatted, "453.59237 g");
        assert_eq!(eval("0oz to g").formatted, "0 g");

        assert_eq!(eval("32 f to c").formatted, "0 °C");
        assert_eq!(eval("100 c to f").formatted, "212 °F");
        assert_eq!(eval("-40 f to c").formatted, "-40 °C");
        assert_eq!(eval("0 c to k").formatted, "273.15 K");
        assert_eq!(eval("273.15 k to c").formatted, "0 °C");
        assert_eq!(eval("32°F to °C").formatted, "0 °C");

        assert_eq!(eval("1024 mib to gib").formatted, "1 GiB");
        assert_eq!(eval("1000 mb to gb").formatted, "1 GB");
        assert_eq!(eval("1 gib to mb").formatted, "1073.741824 MB");
        assert_eq!(eval("1 tib to gib").formatted, "1024 GiB");
        assert_eq!(eval("1024 b to kib").formatted, "1 KiB");
        assert_eq!(eval("0b to kb").formatted, "0 KB");

        // Incompatible dimensions or missing source units are rejected.
        assert!(evaluate_expression("100 km to kg").is_none());
        assert!(evaluate_expression("100 km to hex").is_none());
        assert!(evaluate_expression("100 to km").is_none());
        assert!(evaluate_expression("100 km").is_none());
    }

    #[test]
    fn floating_point_noise_normalization_and_alternates() {
        assert_eq!(eval("0.1 + 0.2").formatted, "0.3");
        assert_eq!(eval("0.3 - 0.1").formatted, "0.2");
        assert_eq!(eval("-0.0 + 0").formatted, "0");
        assert_eq!(eval("0 - 0.0").formatted, "0");
        assert_eq!(eval("(0.1 + 0.2) * 10").formatted, "3");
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

        // Exact 50-bit integer preserves all digits without scientific rounding.
        assert_eq!(eval("2^50").formatted, "1125899906842624");
        assert!(eval("2^50").alternate.is_some());
        // Beyond 2^53, alternate integer encodings are omitted.
        assert!(eval("2^60").alternate.is_none());
        // Non-integers have no alternate hex/bin strip.
        assert!(eval("0.1 + 0.2").alternate.is_none());
    }

    #[test]
    fn safety_guards_reject_div_zero_non_finite_deep_nesting_and_long_queries() {
        assert!(evaluate_expression("10 / 0").is_none());
        assert!(evaluate_expression("0 / 0").is_none());
        assert!(evaluate_expression("10 % 0").is_none());
        assert!(evaluate_expression("sqrt(-1)").is_none());
        assert!(evaluate_expression("ln(0)").is_none());
        assert!(evaluate_expression("ln(-5)").is_none());
        assert!(evaluate_expression("log10(-1)").is_none());
        assert!(evaluate_expression("log2(0)").is_none());
        assert!(evaluate_expression("asin(2)").is_none());
        assert!(evaluate_expression("acos(-2)").is_none());
        assert!(evaluate_expression("exp(1000)").is_none());
        assert!(evaluate_expression("10^400").is_none());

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
        assert_eq!(eval("=42").formatted, "42");
        assert_eq!(eval("=-5").formatted, "-5");
    }

    #[test]
    fn calculator_provider_emits_top_ranked_copy_row_and_respects_toggle() {
        let snapshot = LauncherSnapshot::offline();
        let provider = CalculatorProvider::new();

        assert_eq!(provider.id(), "kylver.calculator");
        assert_eq!(provider.priority(), CALCULATOR_PROVIDER_PRIORITY);

        let enabled_ctx = SearchContext::new(&snapshot, "root", "6 * 7", true, true, true);
        assert!(provider.handles_query(&enabled_ctx));
        assert!(!provider.is_exclusive(&enabled_ctx));

        let rows = provider.query(&enabled_ctx);
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row.item_id, "calc.result");
        assert!(row.is_calculator_result());
        assert_eq!(row.kind, MenuKind::Calculator);
        assert_eq!(row.icon, "calculator");
        assert_eq!(row.section, RowSection::Calculator);
        assert_eq!(row.score, -100_000);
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

        let disabled_ctx = SearchContext::new(&snapshot, "root", "6 * 7", true, false, true);
        assert!(!provider.handles_query(&disabled_ctx));
        assert!(provider.query(&disabled_ctx).is_empty());

        let app_ctx = SearchContext::new(&snapshot, "root", "firefox", true, true, true);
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
                    item_id: "apps.sample".to_owned(),
                    kind: MenuKind::App,
                    badge: AppBadge::None,
                    icon: "app-window".to_owned(),
                    app_icon: String::new(),
                    icon_path: None,
                    app_id: "sample".to_owned(),
                    label: "Sample App".to_owned(),
                    target: String::new(),
                    detail: String::new(),
                    path: String::new(),
                    child_count: 0,
                    action_kind: LauncherActionKind::default(),
                    pinned: false,
                    score: 10,
                    section: RowSection::Apps,
                }]
            }
        }

        let snapshot = LauncherSnapshot::offline();
        let mut registry = ProviderRegistry::new();
        registry.register(Arc::new(StaticAppProvider));
        registry.register(Arc::new(CalculatorProvider::new()));

        let math_ctx = SearchContext::new(&snapshot, "root", "2^10 + 48", true, true, true);
        let rows = registry.search(&math_ctx);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].item_id, "calc.result");
        assert_eq!(rows[0].label, "1072");
        assert_eq!(rows[1].item_id, "apps.sample");

        let app_ctx = SearchContext::new(&snapshot, "root", "sample", true, true, true);
        let app_rows = registry.search(&app_ctx);
        assert_eq!(app_rows.len(), 1);
        assert_eq!(app_rows[0].item_id, "apps.sample");
    }

    #[test]
    fn case_insensitivity_complex_conversions_and_power_edge_cases() {
        assert_eq!(eval("25% OF 400").formatted, "100");
        assert_eq!(eval("100 KM TO MI").formatted, "62.1371192237 mi");
        assert_eq!(eval("255 IN HEX").formatted, "0xFF");
        assert_eq!(eval("1024 MiB to GiB").formatted, "1 GiB");
        assert_eq!(eval("10 IN TO CM").formatted, "25.4 cm");
        assert_eq!(eval("COS(0)").formatted, "1");
        assert_close(eval("=PI").value, PI, 1e-10);

        // Compound expressions feeding into unit conversions.
        assert_eq!(eval("(10 + 22) f to c").formatted, "0 °C");
        assert_eq!(eval("25% of 400 cm to m").formatted, "1 m");

        // Negative power bases, zero radix literals, and deep power nesting guard.
        assert_eq!(eval("(-2)^3").formatted, "-8");
        assert!(evaluate_expression("(-2)^0.5").is_none());
        assert_eq!(eval("0x0").formatted, "0");
        assert_eq!(eval("0b0").formatted, "0");
        assert_eq!(eval("0o0").formatted, "0");
        assert_eq!(eval("0 to hex").formatted, "0x0");
        assert_eq!(eval("0 to bin").formatted, "0b0");
        assert_eq!(eval("0 to oct").formatted, "0o0");

        let deep_powers = format!("{}1", "2^".repeat(65));
        assert!(evaluate_expression(&deep_powers).is_none());
    }
}
