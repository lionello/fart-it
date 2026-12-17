//! Binary-safe C-style escape sequence expansion.
//!
//! Operates directly on raw byte slices so embedded NUL bytes (`\0`, `\x00`)
//! and arbitrary byte values (`\x80`..`\xFF`) are preserved without UTF-8 or
//! NUL-termination assumptions.

/// Expands C-style escape sequences in `input`, returning the resulting raw
/// bytes and any warning messages for unrecognized escape sequences.
pub fn expand_cstyle(input: &[u8]) -> (Vec<u8>, Vec<String>) {
    let mut out = Vec::with_capacity(input.len());
    let mut warnings = Vec::new();
    let mut i = 0;

    while i < input.len() {
        if input[i] != b'\\' {
            out.push(input[i]);
            i += 1;
            continue;
        }

        i += 1;
        if i >= input.len() {
            warnings.push("Warning: trailing backslash in escape sequence".to_string());
            break;
        }

        match input[i] {
            b'n' => {
                out.push(b'\n');
                i += 1;
            }
            b't' => {
                out.push(b'\t');
                i += 1;
            }
            b'v' => {
                out.push(0x0B);
                i += 1;
            }
            b'b' => {
                out.push(0x08);
                i += 1;
            }
            b'r' => {
                out.push(b'\r');
                i += 1;
            }
            b'f' => {
                out.push(0x0C);
                i += 1;
            }
            b'a' => {
                out.push(0x07);
                i += 1;
            }
            b'0'..=b'7' => {
                let mut val: u32 = 0;
                let mut digits = 0;
                while i < input.len() && digits < 3 && (b'0'..=b'7').contains(&input[i]) {
                    val = (val << 3) | u32::from(input[i] - b'0');
                    i += 1;
                    digits += 1;
                }
                out.push((val & 0xFF) as u8);
            }
            b'x' => {
                let mut val: u32 = 0;
                let mut digits = 0;
                let mut j = i + 1;
                while j < input.len() && digits < 2 {
                    if let Some(d) = hex_val(input[j]) {
                        val = (val << 4) | u32::from(d);
                        j += 1;
                        digits += 1;
                    } else {
                        break;
                    }
                }
                if digits > 0 {
                    out.push((val & 0xFF) as u8);
                    i = j;
                } else {
                    warnings.push("Warning: unrecognized character escape sequence: \\x".to_string());
                    out.push(b'x');
                    i += 1;
                }
            }
            b'\\' | b'?' | b'\'' | b'"' => {
                out.push(input[i]);
                i += 1;
            }
            other => {
                warnings.push(format!(
                    "Warning: unrecognized character escape sequence: \\{}",
                    escape_for_display(other)
                ));
                out.push(other);
                i += 1;
            }
        }
    }

    (out, warnings)
}

#[inline]
fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn escape_for_display(b: u8) -> String {
    if b.is_ascii_graphic() || b == b' ' {
        (b as char).to_string()
    } else {
        format!("x{b:02X}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic_escapes() {
        let (out, warn) = expand_cstyle(br#"a\nb\tc\rd\\\'\"\?\a\b\f\v"#);
        assert!(warn.is_empty());
        assert_eq!(out, b"a\nb\tc\rd\\'\"?\x07\x08\x0C\x0B");
    }

    #[test]
    fn nul_and_hex_and_octal() {
        let (out, warn) = expand_cstyle(br"\0\x00\xFF\x0a\x9Z\101\377");
        assert!(warn.is_empty());
        assert_eq!(out, vec![0x00, 0x00, 0xFF, 0x0A, 0x09, b'Z', b'A', 0xFF]);
    }

    #[test]
    fn preserves_raw_high_bytes() {
        let input = vec![0xC3, 0xA9, b'\\', b'0', 0xFE, 0xFF];
        let (out, warn) = expand_cstyle(&input);
        assert!(warn.is_empty());
        assert_eq!(out, vec![0xC3, 0xA9, 0x00, 0xFE, 0xFF]);
    }

    #[test]
    fn trailing_backslash_and_unknown_escape() {
        let (out, warn) = expand_cstyle(br"\");
        assert!(out.is_empty());
        assert_eq!(warn.len(), 1);

        let (out2, warn2) = expand_cstyle(br"\xG\q");
        assert_eq!(out2, b"xGq");
        assert_eq!(warn2.len(), 2);
    }
}
