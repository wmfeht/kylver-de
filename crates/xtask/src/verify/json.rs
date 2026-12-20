// SPDX-License-Identifier: MIT

const JSON_MAX_DEPTH: usize = 64;

pub(super) fn validate_emojis_json(label: &str, content: &str, errors: &mut Vec<String>) {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        errors.push(format!("{label}: emojis JSON file is empty"));
        return;
    }

    if let Err(err) = validate_non_empty_json_container(trimmed) {
        errors.push(format!("{label}: invalid emojis JSON ({err})"));
    }
}

/// Validates RFC 8259 JSON syntax with zero external dependencies and ensures the root value is a
/// non-empty JSON array or object.
pub(super) fn validate_non_empty_json_container(input: &str) -> Result<(), String> {
    let mut parser = JsonValidator {
        bytes: input.as_bytes(),
        pos: 0,
    };
    parser.skip_ws();
    match parser.peek() {
        Some(b'[') => {
            let count = parser.parse_array(0)?;
            if count == 0 {
                return Err("top-level JSON array must not be empty".to_owned());
            }
        }
        Some(b'{') => {
            let count = parser.parse_object(0)?;
            if count == 0 {
                return Err("top-level JSON object must not be empty".to_owned());
            }
        }
        Some(other) => {
            return Err(format!(
                "expected top-level JSON array `[` or object `{{`, found byte 0x{other:02x} at offset {}",
                parser.pos
            ));
        }
        None => return Err("unexpected empty input".to_owned()),
    }
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err(format!("trailing characters at byte offset {}", parser.pos));
    }
    Ok(())
}

struct JsonValidator<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl JsonValidator<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn next_byte(&mut self) -> Option<u8> {
        let byte = self.bytes.get(self.pos).copied()?;
        self.pos += 1;
        Some(byte)
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn parse_value(&mut self, depth: usize) -> Result<(), String> {
        if depth > JSON_MAX_DEPTH {
            return Err(format!("JSON nesting exceeds limit ({JSON_MAX_DEPTH})"));
        }
        self.skip_ws();
        match self.peek() {
            Some(b'{') => {
                self.parse_object(depth + 1)?;
                Ok(())
            }
            Some(b'[') => {
                self.parse_array(depth + 1)?;
                Ok(())
            }
            Some(b'"') => self.parse_string(),
            Some(b't') => self.expect_literal(b"true"),
            Some(b'f') => self.expect_literal(b"false"),
            Some(b'n') => self.expect_literal(b"null"),
            Some(b'-' | b'0'..=b'9') => self.parse_number(),
            Some(other) => Err(format!(
                "unexpected byte 0x{other:02x} at offset {}",
                self.pos
            )),
            None => Err(format!("unexpected EOF at offset {}", self.pos)),
        }
    }

    fn expect_literal(&mut self, lit: &[u8]) -> Result<(), String> {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err(format!("invalid JSON literal at offset {}", self.pos))
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<usize, String> {
        if self.next_byte() != Some(b'{') {
            return Err(format!("expected `{{` at offset {}", self.pos));
        }
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(0);
        }
        let mut count = 0usize;
        loop {
            self.skip_ws();
            self.parse_string()?;
            self.skip_ws();
            if self.next_byte() != Some(b':') {
                return Err(format!("expected `:` at offset {}", self.pos));
            }
            self.parse_value(depth)?;
            count += 1;
            self.skip_ws();
            match self.next_byte() {
                Some(b',') => continue,
                Some(b'}') => return Ok(count),
                _ => return Err(format!("expected `,` or `}}` at offset {}", self.pos)),
            }
        }
    }

    fn parse_array(&mut self, depth: usize) -> Result<usize, String> {
        if self.next_byte() != Some(b'[') {
            return Err(format!("expected `[` at offset {}", self.pos));
        }
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(0);
        }
        let mut count = 0usize;
        loop {
            self.parse_value(depth)?;
            count += 1;
            self.skip_ws();
            match self.next_byte() {
                Some(b',') => continue,
                Some(b']') => return Ok(count),
                _ => return Err(format!("expected `,` or `]` at offset {}", self.pos)),
            }
        }
    }

    fn parse_string(&mut self) -> Result<(), String> {
        if self.next_byte() != Some(b'"') {
            return Err(format!("expected `\"` at offset {}", self.pos));
        }
        while let Some(b) = self.next_byte() {
            match b {
                b'"' => return Ok(()),
                b'\\' => self.parse_escape()?,
                0x00..=0x1f => {
                    return Err(format!(
                        "unescaped control character in JSON string at offset {}",
                        self.pos
                    ));
                }
                _ => {}
            }
        }
        Err("unterminated JSON string".to_owned())
    }

    fn parse_escape(&mut self) -> Result<(), String> {
        match self.next_byte() {
            Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => Ok(()),
            Some(b'u') => self.parse_unicode_escape(),
            _ => Err(format!("invalid string escape at offset {}", self.pos)),
        }
    }

    fn parse_unicode_escape(&mut self) -> Result<(), String> {
        for _ in 0..4 {
            if !self.next_byte().is_some_and(|h| h.is_ascii_hexdigit()) {
                return Err(format!("invalid \\uXXXX escape at offset {}", self.pos));
            }
        }
        Ok(())
    }

    fn skip_digits(&mut self) {
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
    }

    fn require_digits(&mut self, part: &str) -> Result<(), String> {
        if !matches!(self.next_byte(), Some(b'0'..=b'9')) {
            return Err(format!(
                "expected {part} digit in JSON number at offset {}",
                self.pos
            ));
        }
        self.skip_digits();
        Ok(())
    }

    fn parse_number(&mut self) -> Result<(), String> {
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.next_byte() {
            Some(b'0') => {}
            Some(b'1'..=b'9') => self.skip_digits(),
            _ => return Err(format!("invalid JSON number at offset {}", self.pos)),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            self.require_digits("fractional")?;
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            self.require_digits("exponent")?;
        }
        Ok(())
    }
}
