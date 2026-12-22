//! Strict RFC 8785 JSON Canonicalization Scheme (JCS) and domain-separated SHA-256 digests.
//!
//! Every `stet-core/v1` and `stet-trace/v1` wire payload is canonicalized with RFC 8785 before
//! hashing or BIP-340 Schnorr signing so any compliant implementation in Rust, JavaScript, Python,
//! or Go derives byte-identical digests without SQLite or serde key-order assumptions.

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::store::StoreError;

const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991; // 2^53 - 1
const MIN_SAFE_INTEGER: i64 = -9_007_199_254_740_991; // -(2^53 - 1)

/// Serialize a [`serde_json::Value`] into a canonical RFC 8785 UTF-8 string.
pub fn try_jcs_string(value: &Value) -> Result<String, StoreError> {
    let mut out = String::new();
    write_jcs(value, &mut out)?;
    Ok(out)
}

/// Serialize a [`serde_json::Value`] into canonical RFC 8785 UTF-8 bytes.
pub fn try_jcs_bytes(value: &Value) -> Result<Vec<u8>, StoreError> {
    Ok(try_jcs_string(value)?.into_bytes())
}

/// Serialize a finite [`serde_json::Value`] into a canonical RFC 8785 string.
///
/// Standard `serde_json::Value` never admits `NaN` or `Infinity`, so this is infallible for all
/// parsed or constructed JSON values.
pub fn jcs_string(value: &Value) -> String {
    try_jcs_string(value).expect("serde_json::Value contains only finite JSON numbers")
}

/// Serialize a finite [`serde_json::Value`] into canonical RFC 8785 UTF-8 bytes.
pub fn jcs_bytes(value: &Value) -> Vec<u8> {
    jcs_string(value).into_bytes()
}

/// Compute a domain-separated canonical digest:
/// `SHA-256(domain.as_bytes() || b"\0" || jcs_bytes(unsigned_payload))`.
pub fn canonical_digest(domain: &str, unsigned_payload: &Value) -> [u8; 32] {
    let payload = jcs_bytes(unsigned_payload);
    let mut hasher = Sha256::new();
    hasher.update(domain.as_bytes());
    hasher.update(b"\0");
    hasher.update(&payload);
    hasher.finalize().into()
}

/// Compute the 64-character lowercase hex `canonical_digest`.
pub fn canonical_id(domain: &str, unsigned_payload: &Value) -> String {
    hex::encode(canonical_digest(domain, unsigned_payload))
}

/// Compare two strings lexicographically by UTF-16 code units (RFC 8785 §3.2.3).
pub fn cmp_utf16(a: &str, b: &str) -> std::cmp::Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

fn write_jcs(value: &Value, out: &mut String) -> Result<(), StoreError> {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(num) => write_jcs_number(num, out)?,
        Value::String(s) => write_jcs_string(s, out),
        Value::Array(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_jcs(item, out)?;
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|(ka, _), (kb, _)| cmp_utf16(ka, kb));
            out.push('{');
            for (idx, (k, v)) in entries.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_jcs_string(k, out);
                out.push(':');
                write_jcs(v, out)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

/// Escape a JSON string per RFC 8785 §3.2.2.2.
pub fn write_jcs_string(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\u{0008}' => out.push_str("\\b"),
            '\u{0009}' => out.push_str("\\t"),
            '\u{000A}' => out.push_str("\\n"),
            '\u{000C}' => out.push_str("\\f"),
            '\u{000D}' => out.push_str("\\r"),
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) <= 0x1F => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn write_jcs_number(num: &serde_json::Number, out: &mut String) -> Result<(), StoreError> {
    if let Some(i) = num.as_i64() {
        if (MIN_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(&i) {
            out.push_str(&i.to_string());
            return Ok(());
        }
        return format_es6_f64(i as f64, out);
    }
    if let Some(u) = num.as_u64() {
        if u <= MAX_SAFE_INTEGER as u64 {
            out.push_str(&u.to_string());
            return Ok(());
        }
        return format_es6_f64(u as f64, out);
    }
    let Some(f) = num.as_f64() else {
        return Err(StoreError::InvalidInput(
            "JCS rejects non-IEEE-754 number".into(),
        ));
    };
    format_es6_f64(f, out)
}

/// Format an IEEE-754 `f64` per ECMA-262 §7.1.12.1 (`Number::toString`), as required by RFC 8785.
pub fn format_es6_f64(value: f64, out: &mut String) -> Result<(), StoreError> {
    if !value.is_finite() {
        return Err(StoreError::InvalidInput(
            "JCS rejects NaN and Infinity".into(),
        ));
    }
    // Both +0.0 and -0.0 serialize as "0".
    if value == 0.0 {
        out.push('0');
        return Ok(());
    }
    let abs = if value < 0.0 {
        out.push('-');
        -value
    } else {
        value
    };

    // Rust's `{:e}` uses Ryū shortest round-trip significant digits.
    let sci = format!("{abs:e}");
    let (mantissa, exp_str) = sci
        .split_once('e')
        .ok_or_else(|| StoreError::Internal("unexpected float scientific format".into()))?;
    let exp: i32 = exp_str
        .parse()
        .map_err(|_| StoreError::Internal("unexpected float exponent".into()))?;

    let mut digits = String::with_capacity(mantissa.len());
    for ch in mantissa.chars() {
        if ch != '.' {
            digits.push(ch);
        }
    }
    // Strip any trailing zeros in the significand (keep at least 1 digit).
    while digits.len() > 1 && digits.ends_with('0') {
        digits.pop();
    }

    let k = digits.len() as i32;
    // Value is `int(digits) * 10^(n - k)`, so `10^(n-1) <= abs < 10^n`.
    let n = exp + 1;

    if k <= n && n <= 21 {
        out.push_str(&digits);
        for _ in 0..(n - k) {
            out.push('0');
        }
    } else if 0 < n && n <= 21 {
        let split = n as usize;
        out.push_str(&digits[..split]);
        out.push('.');
        out.push_str(&digits[split..]);
    } else if -6 < n && n <= 0 {
        out.push_str("0.");
        for _ in 0..(-n) {
            out.push('0');
        }
        out.push_str(&digits);
    } else {
        out.push_str(&digits[..1]);
        if k > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        if n > 0 {
            out.push('+');
        }
        out.push_str(&(n - 1).to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn utf16_key_sorting_orders_surrogate_pairs_before_private_use_bmp() {
        // U+1F600 encodes in UTF-16 as [0xD83D, 0xDE00], which sorts BEFORE U+E000 ([0xE000]),
        // even though in UTF-8 / Unicode scalar values 0x1F600 > 0xE000.
        let val = json!({
            "\u{E000}": "bmp-high",
            "\u{1F600}": "supplementary",
            "a": 1,
        });
        assert_eq!(
            jcs_string(&val),
            "{\"a\":1,\"\u{1F600}\":\"supplementary\",\"\u{E000}\":\"bmp-high\"}"
        );
    }

    #[test]
    fn es6_number_formatting_matches_rfc8785() {
        let cases = [
            (0.0, "0"),
            (-0.0, "0"),
            (1.0, "1"),
            (-42.0, "-42"),
            (0.04, "0.04"),
            (1e-6, "0.000001"),
            (1e-7, "1e-7"),
            (1e20, "100000000000000000000"),
            (1e21, "1e+21"),
            (12.34, "12.34"),
        ];
        for (input, expected) in cases {
            let mut s = String::new();
            format_es6_f64(input, &mut s).unwrap();
            assert_eq!(s, expected, "input {input}");
        }
        assert!(format_es6_f64(f64::NAN, &mut String::new()).is_err());
        assert!(format_es6_f64(f64::INFINITY, &mut String::new()).is_err());
    }
}
