// SPDX-License-Identifier: MIT

use super::lexer::{NumberBase, Token, TokenKind};
use super::{CalcError, CalcNumber, MAX_RECURSION_DEPTH};
use std::f64::consts::{E, PI, TAU};

pub(super) fn evaluate(tokens: &[Token], has_math_signal: bool) -> Result<CalcNumber, CalcError> {
    let mut parser = Parser {
        tokens,
        pos: 0,
        depth: 0,
        has_math_signal,
    };
    let value = parser.parse_expr()?.value;
    if parser.pos != tokens.len() {
        return Err(CalcError::InvalidSyntax);
    }
    if !value.is_finite() {
        return Err(finite_err(value.as_f64()));
    }
    if !parser.has_math_signal {
        return Err(CalcError::InvalidSyntax);
    }
    Ok(value)
}

#[derive(Clone, Copy, Debug)]
struct EvalTerm {
    value: CalcNumber,
    is_bare_percent: bool,
}

impl EvalTerm {
    fn plain(value: CalcNumber) -> Result<Self, CalcError> {
        if !value.is_finite() {
            return Err(finite_err(value.as_f64()));
        }
        Ok(Self {
            value,
            is_bare_percent: false,
        })
    }

    fn finite(value: f64) -> Result<Self, CalcError> {
        Self::plain(finite_number(value)?)
    }
}

fn finite_err(value: f64) -> CalcError {
    if value.is_nan() {
        CalcError::DomainError
    } else {
        CalcError::Overflow
    }
}

fn finite_number(value: f64) -> Result<CalcNumber, CalcError> {
    if value.is_finite() {
        Ok(CalcNumber::Float(value))
    } else {
        Err(finite_err(value))
    }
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

    fn advance(&mut self) -> Result<&'a Token, CalcError> {
        let tok = self
            .tokens
            .get(self.pos)
            .ok_or(CalcError::IncompleteExpression)?;
        self.pos += 1;
        Ok(tok)
    }

    fn enter_depth(&mut self) -> Result<(), CalcError> {
        self.depth += 1;
        if self.depth > MAX_RECURSION_DEPTH {
            return Err(CalcError::TooDeep);
        }
        Ok(())
    }

    fn exit_depth(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn parse_expr(&mut self) -> Result<EvalTerm, CalcError> {
        self.parse_add_sub()
    }

    fn parse_add_sub(&mut self) -> Result<EvalTerm, CalcError> {
        let mut lhs = self.parse_mul_div()?;

        while let Some(tok) = self.peek() {
            let is_add = match tok.kind {
                TokenKind::Plus => true,
                TokenKind::Minus => false,
                _ => break,
            };
            let _ = self.advance();
            self.has_math_signal = true;
            let rhs = self.parse_mul_div()?;
            lhs = EvalTerm::plain(apply_add_sub(lhs, rhs, is_add)?)?;
        }

        Ok(lhs)
    }

    fn parse_mul_div(&mut self) -> Result<EvalTerm, CalcError> {
        let mut lhs = self.parse_unary()?;

        while let Some(tok) = self.peek() {
            let value = match tok.kind {
                TokenKind::Star => eval_mul(lhs.value, self.explicit_factor()?)?,
                TokenKind::Slash => eval_div(lhs.value, self.nonzero_divisor()?)?,
                // Postfix `%` and `% of` were consumed in `parse_postfix`.
                TokenKind::Percent => eval_rem(lhs.value, self.nonzero_divisor()?)?,
                _ if self.starts_implicit_mul() => {
                    self.has_math_signal = true;
                    eval_mul(lhs.value, self.parse_power()?.value)?
                }
                _ => break,
            };
            lhs = EvalTerm::plain(value)?;
        }
        Ok(lhs)
    }

    fn explicit_factor(&mut self) -> Result<CalcNumber, CalcError> {
        let _ = self.advance();
        self.has_math_signal = true;
        Ok(self.parse_unary()?.value)
    }

    fn nonzero_divisor(&mut self) -> Result<CalcNumber, CalcError> {
        let value = self.explicit_factor()?;
        if value.is_zero() {
            return Err(CalcError::DivisionByZero);
        }
        Ok(value)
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
    fn parse_unary(&mut self) -> Result<EvalTerm, CalcError> {
        let tok = self.peek().ok_or(CalcError::IncompleteExpression)?;
        match tok.kind {
            TokenKind::Plus => {
                let _ = self.advance();
                self.enter_depth()?;
                let inner = self.parse_unary();
                self.exit_depth();
                inner
            }
            TokenKind::Minus => {
                let _ = self.advance();
                self.enter_depth()?;
                let inner = self.parse_unary();
                self.exit_depth();
                let term = inner?;
                let value = eval_neg(term.value)?;
                Ok(EvalTerm {
                    value,
                    is_bare_percent: term.is_bare_percent,
                })
            }
            _ => self.parse_power(),
        }
    }

    /// Right-associative exponentiation (`2^3^2 == 512`, `2^-3 == 0.125`).
    fn parse_power(&mut self) -> Result<EvalTerm, CalcError> {
        let base = self.parse_postfix()?;
        if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Caret)) {
            let _ = self.advance();
            self.has_math_signal = true;
            self.enter_depth()?;
            let exp = self.parse_unary();
            self.exit_depth();
            return EvalTerm::plain(eval_pow(base.value, exp?.value)?);
        }
        Ok(base)
    }

    /// Handles postfix `%` (`50% -> 0.5`) and `% of <unary>` (`25% of 400 -> 100`), leaving binary
    /// modulo (`10 % 3`, `10 % -3`, `10 % (1+2)`) for [`Self::parse_mul_div`].
    fn parse_postfix(&mut self) -> Result<EvalTerm, CalcError> {
        let mut term = self.parse_primary()?;

        while self
            .peek()
            .is_some_and(|tok| tok.kind == TokenKind::Percent)
            && self.is_postfix_percent()
        {
            let _ = self.advance();
            self.has_math_signal = true;
            term = self.apply_percent(term.value.as_f64())?;
        }
        Ok(term)
    }

    fn apply_percent(&mut self, value: f64) -> Result<EvalTerm, CalcError> {
        if self.peek().and_then(Token::ident) == Some("of") {
            let _ = self.advance();
            self.enter_depth()?;
            let target = self.parse_unary();
            self.exit_depth();
            return EvalTerm::finite((value / 100.0) * target?.value.as_f64());
        }
        let mut percent = EvalTerm::finite(value / 100.0)?;
        percent.is_bare_percent = true;
        Ok(percent)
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
                    && self.peek_offset(2).is_some_and(Token::is_attached_operand);
                !is_unary_mod_rhs
            }
            // Followed directly by a value (`10 % 3`, `10%3`, `10 % (2+1)`, `10 % pi`): modulo.
            TokenKind::Number(_, _) | TokenKind::Ident(_) | TokenKind::LParen => false,
        }
    }

    fn parse_primary(&mut self) -> Result<EvalTerm, CalcError> {
        let tok = self.advance()?;
        match &tok.kind {
            TokenKind::Number(val, base) => {
                if *base == NumberBase::Radix {
                    self.has_math_signal = true;
                }
                EvalTerm::plain(*val)
            }
            TokenKind::Ident(name) => {
                if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::LParen)) {
                    let _ = self.advance(); // consume `(`
                    self.has_math_signal = true;
                    self.enter_depth()?;
                    let args_res = self.parse_call_args();
                    self.exit_depth();
                    let args = args_res?;
                    let value = eval_function(name, &args)?;
                    EvalTerm::plain(value)
                } else {
                    let value = lookup_constant(name).ok_or(CalcError::InvalidSyntax)?;
                    EvalTerm::finite(value)
                }
            }
            TokenKind::LParen => {
                self.enter_depth()?;
                let inner = self.parse_expr();
                self.exit_depth();
                let term = inner?;
                let closing = self.advance()?;
                if closing.kind != TokenKind::RParen {
                    return Err(CalcError::InvalidSyntax);
                }
                EvalTerm::plain(term.value)
            }
            _ => Err(CalcError::InvalidSyntax),
        }
    }

    fn parse_call_args(&mut self) -> Result<Vec<CalcNumber>, CalcError> {
        let mut args = Vec::new();
        if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::RParen)) {
            return Err(CalcError::InvalidSyntax);
        }
        loop {
            let arg = self.parse_expr()?;
            if !arg.value.is_finite() {
                return Err(finite_err(arg.value.as_f64()));
            }
            args.push(arg.value);
            let next = self.advance()?;
            match next.kind {
                TokenKind::Comma => continue,
                TokenKind::RParen => return Ok(args),
                _ => return Err(CalcError::InvalidSyntax),
            }
        }
    }
}

fn apply_add_sub(lhs: EvalTerm, rhs: EvalTerm, is_add: bool) -> Result<CalcNumber, CalcError> {
    // Natural additive percentage: `200 + 15% == 230`.
    if !lhs.is_bare_percent && rhs.is_bare_percent {
        let base = lhs.value.as_f64();
        let delta = base * rhs.value.as_f64();
        let total = if is_add { base + delta } else { base - delta };
        return finite_number(total);
    }
    if is_add {
        eval_add(lhs.value, rhs.value)
    } else {
        eval_sub(lhs.value, rhs.value)
    }
}

fn eval_neg(value: CalcNumber) -> Result<CalcNumber, CalcError> {
    match value {
        CalcNumber::Int(v) => Ok(v
            .checked_neg()
            .map_or_else(|| CalcNumber::Float(-(v as f64)), CalcNumber::Int)),
        CalcNumber::Float(v) => finite_number(-v),
    }
}

fn eval_add(lhs: CalcNumber, rhs: CalcNumber) -> Result<CalcNumber, CalcError> {
    if let (CalcNumber::Int(a), CalcNumber::Int(b)) = (lhs, rhs)
        && let Some(sum) = a.checked_add(b)
    {
        return Ok(CalcNumber::Int(sum));
    }
    finite_number(lhs.as_f64() + rhs.as_f64())
}

fn eval_sub(lhs: CalcNumber, rhs: CalcNumber) -> Result<CalcNumber, CalcError> {
    if let (CalcNumber::Int(a), CalcNumber::Int(b)) = (lhs, rhs)
        && let Some(diff) = a.checked_sub(b)
    {
        return Ok(CalcNumber::Int(diff));
    }
    finite_number(lhs.as_f64() - rhs.as_f64())
}

fn eval_mul(lhs: CalcNumber, rhs: CalcNumber) -> Result<CalcNumber, CalcError> {
    if let (CalcNumber::Int(a), CalcNumber::Int(b)) = (lhs, rhs)
        && let Some(prod) = a.checked_mul(b)
    {
        return Ok(CalcNumber::Int(prod));
    }
    finite_number(lhs.as_f64() * rhs.as_f64())
}

fn eval_div(lhs: CalcNumber, rhs: CalcNumber) -> Result<CalcNumber, CalcError> {
    if let Some(quot) = exact_int_div(lhs, rhs) {
        return Ok(CalcNumber::Int(quot));
    }
    finite_number(lhs.as_f64() / rhs.as_f64())
}

fn exact_int_div(lhs: CalcNumber, rhs: CalcNumber) -> Option<i128> {
    let (CalcNumber::Int(a), CalcNumber::Int(b)) = (lhs, rhs) else {
        return None;
    };
    if a.checked_rem(b) != Some(0) {
        return None;
    }
    a.checked_div(b)
}

fn eval_rem(lhs: CalcNumber, rhs: CalcNumber) -> Result<CalcNumber, CalcError> {
    if let (CalcNumber::Int(a), CalcNumber::Int(b)) = (lhs, rhs)
        && let Some(rem) = a.checked_rem(b)
    {
        return Ok(CalcNumber::Int(rem));
    }
    finite_number(lhs.as_f64() % rhs.as_f64())
}

fn eval_pow(base: CalcNumber, exp: CalcNumber) -> Result<CalcNumber, CalcError> {
    if let (CalcNumber::Int(b), CalcNumber::Int(e)) = (base, exp)
        && let Some(res) = int_pow(b, e)?
    {
        return Ok(CalcNumber::Int(res));
    }
    let b = base.as_f64();
    let e = exp.as_f64();
    if is_zero_negative_power(b, e) {
        return Err(CalcError::DivisionByZero);
    }
    finite_number(b.powf(e))
}

fn int_pow(base: i128, exp: i128) -> Result<Option<i128>, CalcError> {
    if exp < 0 {
        return if base == 0 {
            Err(CalcError::DivisionByZero)
        } else {
            Ok(None)
        };
    }
    let Ok(pow_exp) = u32::try_from(exp) else {
        return Ok(None);
    };
    Ok(base.checked_pow(pow_exp))
}

fn is_zero_negative_power(base: f64, exp: f64) -> bool {
    base == 0.0 && exp < 0.0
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

fn eval_function(name: &str, args: &[CalcNumber]) -> Result<CalcNumber, CalcError> {
    if let Some(res) = eval_int_function(name, args) {
        return res;
    }
    let val = match name {
        "sin" => {
            let x = single_f64(args)?;
            snap_trig_zero(x, x.sin())
        }
        "cos" => {
            let x = single_f64(args)?;
            snap_trig_zero(x, x.cos())
        }
        "tan" => {
            let x = single_f64(args)?;
            snap_trig_zero(x, x.tan())
        }
        "asin" => single_f64(args)?.asin(),
        "acos" => single_f64(args)?.acos(),
        "atan" => single_f64(args)?.atan(),
        "sqrt" => single_f64(args)?.sqrt(),
        "cbrt" => single_f64(args)?.cbrt(),
        "abs" => single_f64(args)?.abs(),
        "ln" => eval_log(args, f64::ln)?,
        "log10" => eval_log(args, f64::log10)?,
        "log2" => eval_log(args, f64::log2)?,
        "exp" => single_f64(args)?.exp(),
        "floor" => single_f64(args)?.floor(),
        "ceil" => single_f64(args)?.ceil(),
        "round" => single_f64(args)?.round(),
        "deg" => single_f64(args)?.to_degrees(),
        "rad" => single_f64(args)?.to_radians(),
        "min" => extremum_f64(args, |x, best| x < best)?,
        "max" => extremum_f64(args, |x, best| x > best)?,
        _ => return Err(CalcError::InvalidSyntax),
    };
    finite_number(val)
}

fn eval_int_function(name: &str, args: &[CalcNumber]) -> Option<Result<CalcNumber, CalcError>> {
    match name {
        "abs" => match args {
            [CalcNumber::Int(v)] => v.checked_abs().map(|a| Ok(CalcNumber::Int(a))),
            _ => None,
        },
        "floor" | "ceil" | "round" => match args {
            [CalcNumber::Int(v)] => Some(Ok(CalcNumber::Int(*v))),
            _ => None,
        },
        "min" => int_extremum(args, |x, best| x < best).map(Ok),
        "max" => int_extremum(args, |x, best| x > best).map(Ok),
        _ => None,
    }
}

fn int_extremum(args: &[CalcNumber], better: impl Fn(i128, i128) -> bool) -> Option<CalcNumber> {
    if args.len() < 2 {
        return None;
    }
    let CalcNumber::Int(mut best) = args[0] else {
        return None;
    };
    for &arg in &args[1..] {
        let CalcNumber::Int(x) = arg else {
            return None;
        };
        if better(x, best) {
            best = x;
        }
    }
    Some(CalcNumber::Int(best))
}

fn extremum_f64(args: &[CalcNumber], better: impl Fn(f64, f64) -> bool) -> Result<f64, CalcError> {
    if args.len() < 2 {
        return Err(CalcError::InvalidSyntax);
    }
    let mut best = args[0].as_f64();
    for &arg in &args[1..] {
        let x = arg.as_f64();
        if better(x, best) {
            best = x;
        }
    }
    Ok(best)
}

fn eval_log(args: &[CalcNumber], log: impl FnOnce(f64) -> f64) -> Result<f64, CalcError> {
    let x = single_f64(args)?;
    if x <= 0.0 {
        return Err(CalcError::DomainError);
    }
    Ok(log(x))
}

fn single_f64(args: &[CalcNumber]) -> Result<f64, CalcError> {
    match args {
        [arg] => Ok(arg.as_f64()),
        _ => Err(CalcError::InvalidSyntax),
    }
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
