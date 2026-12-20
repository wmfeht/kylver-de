// SPDX-License-Identifier: MIT

use super::MAX_RECURSION_DEPTH;
use super::lexer::{NumberBase, Token, TokenKind};
use std::f64::consts::{E, PI, TAU};

pub(super) fn evaluate(tokens: &[Token], has_math_signal: bool) -> Option<f64> {
    let mut parser = Parser {
        tokens,
        pos: 0,
        depth: 0,
        has_math_signal,
    };
    let value = parser.parse_expr()?.value;
    if parser.pos != tokens.len() || !value.is_finite() {
        return None;
    }
    parser.has_math_signal.then_some(value)
}

#[derive(Clone, Copy, Debug)]
struct EvalTerm {
    value: f64,
    is_bare_percent: bool,
}

impl EvalTerm {
    fn finite(value: f64) -> Option<Self> {
        value.is_finite().then_some(Self {
            value,
            is_bare_percent: false,
        })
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

            let delta = if !lhs.is_bare_percent && rhs.is_bare_percent {
                // Natural additive percentage: `200 + 15% == 230`.
                lhs.value * rhs.value
            } else {
                rhs.value
            };
            lhs = EvalTerm::finite(if op == '+' {
                lhs.value + delta
            } else {
                lhs.value - delta
            })?;
        }

        Some(lhs)
    }

    fn parse_mul_div(&mut self) -> Option<EvalTerm> {
        let mut lhs = self.parse_unary()?;

        while let Some(tok) = self.peek() {
            let value = match tok.kind {
                TokenKind::Star => lhs.value * self.explicit_factor()?,
                TokenKind::Slash => lhs.value / self.nonzero_divisor()?,
                // Postfix `%` and `% of` were consumed in `parse_postfix`.
                TokenKind::Percent => lhs.value % self.nonzero_divisor()?,
                _ if self.starts_implicit_mul() => {
                    self.has_math_signal = true;
                    lhs.value * self.parse_power()?.value
                }
                _ => break,
            };
            lhs = EvalTerm::finite(value)?;
        }
        Some(lhs)
    }

    fn explicit_factor(&mut self) -> Option<f64> {
        self.advance();
        self.has_math_signal = true;
        Some(self.parse_unary()?.value)
    }

    fn nonzero_divisor(&mut self) -> Option<f64> {
        let value = self.explicit_factor()?;
        (value != 0.0).then_some(value)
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
            return EvalTerm::finite(base.value.powf(exp.value));
        }
        Some(base)
    }

    /// Handles postfix `%` (`50% -> 0.5`) and `% of <unary>` (`25% of 400 -> 100`), leaving binary
    /// modulo (`10 % 3`, `10 % -3`, `10 % (1+2)`) for [`Self::parse_mul_div`].
    fn parse_postfix(&mut self) -> Option<EvalTerm> {
        let mut term = self.parse_primary()?;

        while self
            .peek()
            .is_some_and(|tok| tok.kind == TokenKind::Percent)
            && self.is_postfix_percent()
        {
            self.advance();
            self.has_math_signal = true;
            term = self.apply_percent(term.value)?;
        }
        Some(term)
    }

    fn apply_percent(&mut self, value: f64) -> Option<EvalTerm> {
        if self.peek().and_then(Token::ident) == Some("of") {
            self.advance();
            self.enter_depth()?;
            let target = self.parse_unary();
            self.exit_depth();
            let target = target?;
            return EvalTerm::finite((value / 100.0) * target.value);
        }
        let mut percent = EvalTerm::finite(value / 100.0)?;
        percent.is_bare_percent = true;
        Some(percent)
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
        "min" => extremum(args, |x, best| x < best)?,
        "max" => extremum(args, |x, best| x > best)?,
        _ => return None,
    };
    val.is_finite().then_some(val)
}

fn extremum(args: &[f64], better: impl Fn(f64, f64) -> bool) -> Option<f64> {
    if args.len() < 2 {
        return None;
    }
    let mut best = args[0];
    for &x in &args[1..] {
        if better(x, best) {
            best = x;
        }
    }
    Some(best)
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
