//! 8-bit clean shell-style wildcard matching (`*`, `?`, `\`, `[...]`, `[^...]`).
//!
//! Rewritten safely from Rich Salz's `wildmat.c` (preserving Lars Mathiesen's
//! `ABORT` pruning so worst-case patterns do not go exponential) without any
//! out-of-bounds reads on malformed bracket expressions such as `foo[a-`.

#[derive(Copy, Clone, Eq, PartialEq)]
enum MatchResult {
    True,
    False,
    Abort,
}

/// Returns `true` if `text` matches wildcard `pattern` (case-sensitive).
pub fn wildmat(text: &[u8], pattern: &[u8]) -> bool {
    if pattern == b"*" {
        return true;
    }
    if text == pattern {
        return true;
    }
    do_match(text, pattern, false) == MatchResult::True
}

/// Returns `true` if `text` matches wildcard `pattern` (ASCII case-insensitive).
pub fn wildmat_ignore_ascii_case(text: &[u8], pattern: &[u8]) -> bool {
    if pattern == b"*" {
        return true;
    }
    if text.eq_ignore_ascii_case(pattern) {
        return true;
    }
    do_match(text, pattern, true) == MatchResult::True
}

#[inline]
fn fold(b: u8, ignore_case: bool) -> u8 {
    if ignore_case {
        b.to_ascii_lowercase()
    } else {
        b
    }
}

fn do_match(text: &[u8], pat: &[u8], ignore_case: bool) -> MatchResult {
    let mut ti = 0;
    let mut pi = 0;

    while pi < pat.len() {
        if ti == text.len() && pat[pi] != b'*' {
            return MatchResult::Abort;
        }

        match pat[pi] {
            b'\\' => {
                // Match literal following byte; if trailing '\', match literal '\'.
                let expected = if pi + 1 < pat.len() {
                    pi += 1;
                    pat[pi]
                } else {
                    b'\\'
                };
                if fold(text[ti], ignore_case) != fold(expected, ignore_case) {
                    return MatchResult::False;
                }
                ti += 1;
                pi += 1;
            }
            b'?' => {
                ti += 1;
                pi += 1;
            }
            b'*' => {
                while pi < pat.len() && pat[pi] == b'*' {
                    pi += 1;
                }
                if pi == pat.len() {
                    return MatchResult::True;
                }
                while ti < text.len() {
                    let res = do_match(&text[ti..], &pat[pi..], ignore_case);
                    if res != MatchResult::False {
                        return res;
                    }
                    ti += 1;
                }
                return MatchResult::Abort;
            }
            b'[' => {
                // Find closing ']'; if malformed (unclosed), treat '[' literally.
                let mut j = pi + 1;
                let reverse = j < pat.len() && pat[j] == b'^';
                if reverse {
                    j += 1;
                }
                let mut matched = false;
                let mut last: Option<u8> = None;
                let t = fold(text[ti], ignore_case);
                let mut closed = false;

                while j < pat.len() {
                    if pat[j] == b']' && (j > pi + 1 + usize::from(reverse)) {
                        closed = true;
                        break;
                    }
                    if pat[j] == b'-' && last.is_some() && j + 1 < pat.len() && pat[j + 1] != b']' {
                        let lo = fold(last.unwrap(), ignore_case);
                        let hi = fold(pat[j + 1], ignore_case);
                        if t >= lo && t <= hi {
                            matched = true;
                        }
                        last = Some(pat[j + 1]);
                        j += 2;
                    } else {
                        let c = fold(pat[j], ignore_case);
                        if t == c {
                            matched = true;
                        }
                        last = Some(pat[j]);
                        j += 1;
                    }
                }

                if !closed {
                    // Malformed pattern like "foo[a-": match '[' literally instead of crashing.
                    if fold(text[ti], ignore_case) != b'[' {
                        return MatchResult::False;
                    }
                    ti += 1;
                    pi += 1;
                } else {
                    if matched == reverse {
                        return MatchResult::False;
                    }
                    ti += 1;
                    pi = j + 1;
                }
            }
            c => {
                if fold(text[ti], ignore_case) != fold(c, ignore_case) {
                    return MatchResult::False;
                }
                ti += 1;
                pi += 1;
            }
        }
    }

    if ti == text.len() {
        MatchResult::True
    } else {
        MatchResult::False
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn star_and_question() {
        assert!(wildmat(b"hello.txt", b"*.txt"));
        assert!(wildmat(b"hello.txt", b"hello.???"));
        assert!(!wildmat(b"hello.txt", b"hello.??"));
        assert!(wildmat(b"anything", b"*"));
        assert!(wildmat(b"abc", b"***a***b***c***"));
    }

    #[test]
    fn char_classes_and_malformed_patterns() {
        assert!(wildmat(b"foo3.c", b"foo[0-9].c"));
        assert!(!wildmat(b"fooa.c", b"foo[0-9].c"));
        assert!(wildmat(b"fooa.c", b"foo[^0-9].c"));
        assert!(!wildmat(b"foo3.c", b"foo[^0-9].c"));
        // Malformed patterns must never panic
        assert!(!wildmat(b"fooa", b"foo[a-"));
        assert!(wildmat(b"foo[a-", b"foo[a-"));
        assert!(!wildmat(b"foo", b"foo\\"));
    }

    #[test]
    fn case_insensitive_matching() {
        assert!(wildmat_ignore_ascii_case(b"README.MD", b"*.md"));
        assert!(!wildmat(b"README.MD", b"*.md"));
    }

    #[test]
    fn abort_prevents_exponential_blowup() {
        let text = b"-adobe-courier-bold-o-normal--12-120-75-75-X-70-iso8859-1";
        let pat = b"-*-*-*-*-*-*-12-*-*-*-m-*-*-*";
        assert!(!wildmat(text, pat));
    }
}
