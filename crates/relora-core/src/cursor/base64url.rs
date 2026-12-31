//! Unpadded base64url encoding for cursor payloads.

use super::invalid_cursor;
use crate::error::Result;

/// Base64url alphabet (RFC 4648 §5), no padding.
const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Encodes bytes as unpadded base64url.
pub(super) fn base64url_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let mut buf = [0_u8; 3];
        buf[..chunk.len()].copy_from_slice(chunk);
        let n = (u32::from(buf[0]) << 16) | (u32::from(buf[1]) << 8) | u32::from(buf[2]);
        out.push(char::from(ALPHABET[(n >> 18) as usize & 63]));
        out.push(char::from(ALPHABET[(n >> 12) as usize & 63]));
        if chunk.len() > 1 {
            out.push(char::from(ALPHABET[(n >> 6) as usize & 63]));
        }
        if chunk.len() > 2 {
            out.push(char::from(ALPHABET[n as usize & 63]));
        }
    }
    out
}

/// Reverse base64url alphabet: byte -> 6-bit value, `0xFF` for
/// invalid bytes. Const-built so decoding is a table lookup per
/// byte, not a linear scan.
#[allow(clippy::cast_possible_truncation)] // i < 64 by construction
const DECODE_TABLE: [u8; 256] = {
    let mut table = [0xFF_u8; 256];
    let mut i = 0;
    while i < ALPHABET.len() {
        table[ALPHABET[i] as usize] = i as u8;
        i += 1;
    }
    table
};

/// Decodes unpadded base64url, rejecting invalid input.
pub(super) fn base64url_decode(text: &str) -> Result<Vec<u8>> {
    let bytes = text.as_bytes();
    if bytes.len() % 4 == 1 {
        return Err(invalid_cursor());
    }
    let mut values = Vec::with_capacity(bytes.len());
    for byte in bytes {
        let value = DECODE_TABLE[usize::from(*byte)];
        if value == 0xFF {
            return Err(invalid_cursor());
        }
        values.push(value);
    }
    let mut out = Vec::with_capacity(values.len() / 4 * 3 + 3);
    for chunk in values.chunks(4) {
        let mut buf = [0_u8; 4];
        buf[..chunk.len()].copy_from_slice(chunk);
        let n = (u32::from(buf[0]) << 18)
            | (u32::from(buf[1]) << 12)
            | (u32::from(buf[2]) << 6)
            | u32::from(buf[3]);
        out.push(u8::try_from((n >> 16) & 0xff).map_err(|_| invalid_cursor())?);
        if chunk.len() > 2 {
            out.push(u8::try_from((n >> 8) & 0xff).map_err(|_| invalid_cursor())?);
        }
        if chunk.len() > 3 {
            out.push(u8::try_from(n & 0xff).map_err(|_| invalid_cursor())?);
        }
    }
    Ok(out)
}
