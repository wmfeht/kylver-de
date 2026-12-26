// SPDX-License-Identifier: MIT

use super::{BaseKind, CalcNumber};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NumberBase {
    Decimal,
    Radix,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum TokenKind {
    Number(CalcNumber, NumberBase),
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
pub(super) struct Token {
    pub(super) kind: TokenKind,
    pub(super) leading_space: bool,
}

impl Token {
    pub(super) fn ident(&self) -> Option<&str> {
        match &self.kind {
            TokenKind::Ident(name) => Some(name),
            _ => None,
        }
    }

    pub(super) fn is_attached_operand(&self) -> bool {
        !self.leading_space
            && matches!(
                self.kind,
                TokenKind::Number(_, _) | TokenKind::Ident(_) | TokenKind::LParen
            )
    }
}

pub(super) fn tokenize(input: &str) -> Option<Vec<Token>> {
    let chars: Vec<char> = input.chars().collect();
    let mut remaining = chars.as_slice();
    let mut tokens = Vec::with_capacity(chars.len() / 2 + 4);
    while !remaining.is_empty() {
        let start = remaining.len();
        while remaining.first().is_some_and(|c| c.is_whitespace()) {
            remaining = &remaining[1..];
        }
        if remaining.is_empty() {
            break;
        }
        let leading_space = remaining.len() != start;
        let (kind, consumed) = scan_token(remaining)?;
        tokens.push(Token {
            kind,
            leading_space,
        });
        remaining = &remaining[consumed..];
    }
    Some(tokens)
}

fn scan_token(chars: &[char]) -> Option<(TokenKind, usize)> {
    match chars[0] {
        '*' if chars.get(1) == Some(&'*') => Some((TokenKind::Caret, 2)),
        'π' | 'Π' => Some((TokenKind::Ident("pi".to_owned()), 1)),
        '°' => scan_temperature(chars),
        '0'..='9' | '.' => scan_number(chars),
        c if c.is_ascii_alphabetic() => {
            let ident: String = chars
                .iter()
                .take_while(|c| c.is_ascii_alphanumeric())
                .map(char::to_ascii_lowercase)
                .collect();
            let len = ident.len();
            Some((TokenKind::Ident(ident), len))
        }
        c => Some((punctuation(c)?, 1)),
    }
}

fn punctuation(c: char) -> Option<TokenKind> {
    Some(match c {
        '+' => TokenKind::Plus,
        '-' | '\u{2212}' => TokenKind::Minus,
        '*' | '\u{00D7}' => TokenKind::Star,
        '/' | '\u{00F7}' => TokenKind::Slash,
        '%' => TokenKind::Percent,
        '^' => TokenKind::Caret,
        '(' => TokenKind::LParen,
        ')' => TokenKind::RParen,
        ',' => TokenKind::Comma,
        _ => return None,
    })
}

fn continues_word(c: &char) -> bool {
    c.is_ascii_alphanumeric() || *c == '_'
}

fn scan_temperature(chars: &[char]) -> Option<(TokenKind, usize)> {
    let unit = chars.get(1)?.to_ascii_lowercase();
    if !matches!(unit, 'c' | 'f') || chars.get(2).is_some_and(continues_word) {
        return None;
    }
    Some((TokenKind::Ident(format!("°{unit}")), 2))
}

// Standalone `b` and `oz` after zero denote bytes and ounces, not radix prefixes.
fn radix_prefix(chars: &[char]) -> Option<BaseKind> {
    let rest = chars.strip_prefix(&['0'])?;
    match rest.first()?.to_ascii_lowercase() {
        'x' => Some(BaseKind::Hex),
        'b' => rest
            .get(1)
            .is_some_and(continues_word)
            .then_some(BaseKind::Bin),
        'o' => {
            let ounces =
                matches!(rest.get(1), Some('z' | 'Z')) && !rest.get(2).is_some_and(continues_word);
            (!ounces).then_some(BaseKind::Oct)
        }
        _ => None,
    }
}

// Each digit group must start with a digit. An underscore always requires another digit.
fn digits(chars: &[char], base: BaseKind, buf: &mut String) -> Option<usize> {
    let radix = base as u32;
    let mut idx = 0;
    loop {
        let digit = *chars.get(idx)?;
        if !digit.is_digit(radix) {
            return None;
        }
        buf.push(digit);
        idx += 1;
        match chars.get(idx) {
            Some('_') => idx += 1,
            Some(c) if c.is_digit(radix) => (),
            _ => return Some(idx),
        }
    }
}

fn scan_number(chars: &[char]) -> Option<(TokenKind, usize)> {
    if let Some(radix) = radix_prefix(chars) {
        return scan_radix_literal(chars, radix);
    }
    let mut buf = String::new();
    let mut idx = 0;
    let has_int_part = chars[0] != '.';
    if has_int_part {
        idx = digits(chars, BaseKind::Dec, &mut buf)?;
    }
    let has_dot = chars.get(idx) == Some(&'.');
    if has_dot {
        buf.push('.');
        idx += 1;
        idx += digits(&chars[idx..], BaseKind::Dec, &mut buf)?;
    }
    let exp_len = scan_exponent(&chars[idx..], &mut buf)?;
    idx += exp_len;
    if chars.get(idx) == Some(&'.') {
        return None;
    }
    let number = if has_int_part && !has_dot {
        parse_int_or_float(&buf, exp_len)?
    } else {
        finite_float(&buf)?
    };
    Some((TokenKind::Number(number, NumberBase::Decimal), idx))
}

fn parse_int_or_float(buf: &str, exp_len: usize) -> Option<CalcNumber> {
    if exp_len == 0
        && let Ok(val) = buf.parse::<i128>()
    {
        return Some(CalcNumber::Int(val));
    }
    finite_float(buf)
}

fn finite_float(buf: &str) -> Option<CalcNumber> {
    let value: f64 = buf.parse().ok()?;
    value.is_finite().then_some(CalcNumber::Float(value))
}

// Without exponent digits, leave `e` for implicit multiplication by Euler's constant.
fn scan_exponent(chars: &[char], buf: &mut String) -> Option<usize> {
    if !matches!(chars.first(), Some('e' | 'E')) {
        return Some(0);
    }
    let start = if matches!(chars.get(1), Some('+' | '-')) {
        2
    } else {
        1
    };
    if !chars.get(start).is_some_and(char::is_ascii_digit) {
        return Some(0);
    }
    buf.push('e');
    buf.extend(&chars[1..start]);
    Some(start + digits(&chars[start..], BaseKind::Dec, buf)?)
}

fn scan_radix_literal(chars: &[char], radix: BaseKind) -> Option<(TokenKind, usize)> {
    let mut buf = String::new();
    let idx = 2 + digits(&chars[2..], radix, &mut buf)?;
    if chars
        .get(idx)
        .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '.')
    {
        return None;
    }
    let parsed = u64::from_str_radix(&buf, radix as u32).ok()?;
    Some((
        TokenKind::Number(CalcNumber::Int(i128::from(parsed)), NumberBase::Radix),
        idx,
    ))
}
