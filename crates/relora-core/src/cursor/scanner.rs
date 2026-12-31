//! Raw JSON payload scanner run before `serde_json` parsing.

use super::{MAX_CURSOR_DEPTH, invalid_cursor};
use crate::error::Result;

/// Checks the raw payload is a JSON object with exactly the
/// keys `v`, `t`, `o`, `k`, each appearing once. Runs before
/// `serde_json` parsing, which would collapse duplicates and
/// ignore extras. Only key structure is scanned here; value
/// validity is left to the real parser.
pub(super) fn check_payload_keys(bytes: &[u8]) -> Result<()> {
    let mut scanner = Scanner { bytes, pos: 0 };
    scanner.skip_ws();
    scanner.expect(b'{')?;
    let mut seen: Vec<String> = Vec::new();
    loop {
        scanner.skip_ws();
        if scanner.eat(b'}') {
            break;
        }
        if !seen.is_empty() {
            scanner.expect(b',')?;
            scanner.skip_ws();
        }
        let key = scanner.string()?;
        if !matches!(key.as_str(), "v" | "t" | "o" | "k") || seen.contains(&key) {
            return Err(invalid_cursor());
        }
        seen.push(key);
        scanner.skip_ws();
        scanner.expect(b':')?;
        scanner.skip_value(0)?;
        scanner.skip_ws();
        if scanner.eat(b'}') {
            break;
        }
    }
    scanner.skip_ws();
    if scanner.pos != bytes.len() || seen.len() != 4 {
        return Err(invalid_cursor());
    }
    Ok(())
}

/// Minimal JSON scanner for [`check_payload_keys`]: walks values
/// without interpreting them.
struct Scanner<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Scanner<'_> {
    fn skip_ws(&mut self) {
        while self
            .bytes
            .get(self.pos)
            .is_some_and(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r'))
        {
            self.pos += 1;
        }
    }

    fn eat(&mut self, byte: u8) -> bool {
        if self.bytes.get(self.pos) == Some(&byte) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, byte: u8) -> Result<()> {
        if self.eat(byte) {
            Ok(())
        } else {
            Err(invalid_cursor())
        }
    }

    /// Parses a JSON string, returning its unescaped contents
    /// (keys are short ASCII; `\uXXXX` escapes are decoded so
    /// `"\\u0076"` cannot smuggle a duplicate `v` past the check).
    fn string(&mut self) -> Result<String> {
        self.expect(b'"')?;
        let mut out = String::new();
        loop {
            let byte = *self.bytes.get(self.pos).ok_or_else(invalid_cursor)?;
            self.pos += 1;
            match byte {
                b'"' => return Ok(out),
                b'\\' => {
                    let escape = *self.bytes.get(self.pos).ok_or_else(invalid_cursor)?;
                    self.pos += 1;
                    match escape {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hex = self
                                .bytes
                                .get(self.pos..self.pos + 4)
                                .ok_or_else(invalid_cursor)?;
                            let text = std::str::from_utf8(hex).map_err(|_| invalid_cursor())?;
                            let code =
                                u32::from_str_radix(text, 16).map_err(|_| invalid_cursor())?;
                            self.pos += 4;
                            // Surrogate pairs never spell v/t/o/k;
                            // a lone surrogate is invalid JSON and
                            // the real parser rejects it later.
                            out.push(char::from_u32(code).unwrap_or('\u{fffd}'));
                        }
                        _ => return Err(invalid_cursor()),
                    }
                }
                _ => {
                    // Copy the full UTF-8 sequence for this byte.
                    let start = self.pos - 1;
                    let width = utf8_width(byte);
                    let end = start + width;
                    let text = self
                        .bytes
                        .get(start..end)
                        .and_then(|slice| std::str::from_utf8(slice).ok())
                        .ok_or_else(invalid_cursor)?;
                    out.push_str(text);
                    self.pos = end;
                }
            }
        }
    }

    /// Skips one JSON value of any shape, refusing nesting
    /// deeper than [`MAX_CURSOR_DEPTH`] so a forged cursor with
    /// thousands of `[` is `InvalidQuery`, not a stack overflow.
    fn skip_value(&mut self, depth: usize) -> Result<()> {
        if depth > MAX_CURSOR_DEPTH {
            return Err(invalid_cursor());
        }
        self.skip_ws();
        match self.bytes.get(self.pos) {
            Some(b'"') => {
                self.string()?;
                Ok(())
            }
            Some(b'{') => {
                self.pos += 1;
                self.skip_ws();
                if self.eat(b'}') {
                    return Ok(());
                }
                loop {
                    self.skip_ws();
                    self.string()?;
                    self.skip_ws();
                    self.expect(b':')?;
                    self.skip_value(depth + 1)?;
                    self.skip_ws();
                    if self.eat(b'}') {
                        return Ok(());
                    }
                    self.expect(b',')?;
                }
            }
            Some(b'[') => {
                self.pos += 1;
                self.skip_ws();
                if self.eat(b']') {
                    return Ok(());
                }
                loop {
                    self.skip_value(depth + 1)?;
                    self.skip_ws();
                    if self.eat(b']') {
                        return Ok(());
                    }
                    self.expect(b',')?;
                }
            }
            Some(_) => {
                // Number / true / false / null: consume up to a
                // structural delimiter; the real parser validates.
                while self.bytes.get(self.pos).is_some_and(|byte| {
                    !matches!(byte, b',' | b'}' | b']' | b' ' | b'\t' | b'\n' | b'\r')
                }) {
                    self.pos += 1;
                }
                Ok(())
            }
            None => Err(invalid_cursor()),
        }
    }
}

/// Width of the UTF-8 sequence starting with `byte`.
fn utf8_width(byte: u8) -> usize {
    match byte {
        0x00..=0x7F => 1,
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        _ => 4,
    }
}
