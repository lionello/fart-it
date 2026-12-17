//! Byte-slice pattern matching, ASCII case-folding/adaptation, and whole-word checks.
//!
//! All operations work on raw `&[u8]` slices so they are completely immune to
//! embedded NUL bytes (`0x00`) and arbitrary character encodings.

#[inline]
pub fn is_word_byte(b: u8) -> bool {
    b == b'_' || b.is_ascii_alphanumeric()
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum CaseKind {
    None,
    Upper,
    Lower,
    Mixed,
}

/// Analyzes the ASCII alphabetic casing of `bytes`.
pub fn analyze_case(bytes: &[u8]) -> CaseKind {
    let mut upper = 0usize;
    let mut lower = 0usize;

    for &b in bytes {
        if b.is_ascii_uppercase() {
            upper += 1;
        } else if b.is_ascii_lowercase() {
            lower += 1;
        }
    }

    match (upper, lower) {
        (0, 0) => CaseKind::None,
        (0, _) => CaseKind::Lower,
        (_, 0) => CaseKind::Upper,
        _ => CaseKind::Mixed,
    }
}

/// Byte-slice matcher using Boyer-Moore-Horspool (exact or ASCII case-insensitive).
#[derive(Debug, Clone)]
pub struct Matcher {
    /// Stored as ASCII lowercase when `ignore_case` is true, raw bytes otherwise.
    needle: Vec<u8>,
    ignore_case: bool,
    whole_word: bool,
    skip: [usize; 256],
}

impl Matcher {
    /// Creates a new matcher for a non-empty `find` pattern.
    ///
    /// # Panics
    /// Panics if `find` is empty.
    pub fn new(find: &[u8], ignore_case: bool, whole_word: bool) -> Self {
        assert!(!find.is_empty(), "find pattern must not be empty");

        let needle: Vec<u8> = if ignore_case {
            find.iter().map(u8::to_ascii_lowercase).collect()
        } else {
            find.to_vec()
        };

        let m = needle.len();
        let mut skip = [m; 256];
        for (i, &b) in needle[..m - 1].iter().enumerate() {
            let shift = m - 1 - i;
            if ignore_case {
                skip[b as usize] = shift;
                skip[b.to_ascii_uppercase() as usize] = shift;
            } else {
                skip[b as usize] = shift;
            }
        }

        Self {
            needle,
            ignore_case,
            whole_word,
            skip,
        }
    }

    #[inline]
    pub fn needle_len(&self) -> usize {
        self.needle.len()
    }

    #[inline]
    pub fn whole_word(&self) -> bool {
        self.whole_word
    }

    #[inline]
    pub fn ignore_case(&self) -> bool {
        self.ignore_case
    }

    #[inline]
    pub fn needle_contains_newline(&self) -> bool {
        self.needle.contains(&b'\n')
    }

    /// Checks whether the bytes immediately before and after a match satisfy
    /// whole-word boundaries (always `true` when `whole_word` is disabled).
    #[inline]
    pub fn check_word_boundary(&self, prev_byte: Option<u8>, next_byte: Option<u8>) -> bool {
        if !self.whole_word {
            return true;
        }
        !prev_byte.is_some_and(is_word_byte) && !next_byte.is_some_and(is_word_byte)
    }

    /// Finds the next occurrence of `needle` in `haystack` starting at `start`
    /// (without applying whole-word checks).
    pub fn find_raw(&self, haystack: &[u8], start: usize) -> Option<usize> {
        let m = self.needle.len();
        if start >= haystack.len() || haystack.len() - start < m {
            return None;
        }

        if m == 1 {
            let target = self.needle[0];
            if self.ignore_case {
                let upper = target.to_ascii_uppercase();
                return haystack[start..]
                    .iter()
                    .position(|&b| b == target || b == upper)
                    .map(|p| start + p);
            } else {
                return haystack[start..]
                    .iter()
                    .position(|&b| b == target)
                    .map(|p| start + p);
            }
        }

        let last_idx = m - 1;
        let limit = haystack.len() - m;
        let mut i = start;

        if self.ignore_case {
            while i <= limit {
                let mut j = last_idx;
                loop {
                    if haystack[i + j].to_ascii_lowercase() != self.needle[j] {
                        break;
                    }
                    if j == 0 {
                        return Some(i);
                    }
                    j -= 1;
                }
                i += self.skip[haystack[i + last_idx] as usize];
            }
        } else {
            while i <= limit {
                let mut j = last_idx;
                loop {
                    if haystack[i + j] != self.needle[j] {
                        break;
                    }
                    if j == 0 {
                        return Some(i);
                    }
                    j -= 1;
                }
                i += self.skip[haystack[i + last_idx] as usize];
            }
        }

        None
    }

    /// Counts non-overlapping matches (respecting `whole_word`) within a complete slice.
    pub fn count_in_slice(&self, slice: &[u8]) -> usize {
        let m = self.needle.len();
        let mut count = 0;
        let mut pos = 0;

        while let Some(idx) = self.find_raw(slice, pos) {
            let prev = if idx > 0 { Some(slice[idx - 1]) } else { None };
            let next = slice.get(idx + m).copied();
            if self.check_word_boundary(prev, next) {
                count += 1;
                pos = idx + m;
            } else {
                pos = idx + 1;
            }
        }

        count
    }
}

/// Pattern matcher + replacement bytes with optional case adaptation and no-op double-checking.
#[derive(Debug, Clone)]
pub struct Replacer {
    matcher: Matcher,
    replace: Vec<u8>,
    replace_lower: Vec<u8>,
    replace_upper: Vec<u8>,
    adapt_case: bool,
    double_check: bool,
}

impl Replacer {
    pub fn new(
        find: &[u8],
        replace: &[u8],
        ignore_case: bool,
        whole_word: bool,
        adapt_case: bool,
    ) -> Self {
        let matcher = Matcher::new(find, ignore_case, whole_word);

        let mut base_replace = replace.to_vec();
        let mut per_match_adapt = adapt_case;

        // When case-sensitive + adapt_case, we can adapt the replace string once up front.
        if adapt_case && !ignore_case {
            match analyze_case(find) {
                CaseKind::Lower => {
                    for b in &mut base_replace {
                        b.make_ascii_lowercase();
                    }
                }
                CaseKind::Upper => {
                    for b in &mut base_replace {
                        b.make_ascii_uppercase();
                    }
                }
                CaseKind::None | CaseKind::Mixed => {}
            }
            per_match_adapt = false;
        }

        let replace_lower: Vec<u8> = base_replace.iter().map(u8::to_ascii_lowercase).collect();
        let replace_upper: Vec<u8> = base_replace.iter().map(u8::to_ascii_uppercase).collect();

        // If the replacement could produce identical bytes to the matched bytes,
        // avoid counting/writing a no-op change.
        let double_check = find.len() == base_replace.len()
            && if ignore_case {
                find.eq_ignore_ascii_case(&base_replace)
            } else {
                find == base_replace.as_slice()
            };

        Self {
            matcher,
            replace: base_replace,
            replace_lower,
            replace_upper,
            adapt_case: per_match_adapt,
            double_check,
        }
    }

    #[inline]
    pub fn matcher(&self) -> &Matcher {
        &self.matcher
    }

    #[inline]
    pub fn effective_replace(&self) -> &[u8] {
        &self.replace
    }

    /// Returns the replacement bytes for `matched`, or `None` if replacing would
    /// be a no-op (identical bytes).
    #[inline]
    pub fn replacement_for(&self, matched: &[u8]) -> Option<&[u8]> {
        let chosen: &[u8] = if self.adapt_case {
            match analyze_case(matched) {
                CaseKind::Upper => &self.replace_upper,
                CaseKind::Lower => &self.replace_lower,
                CaseKind::Mixed | CaseKind::None => &self.replace,
            }
        } else {
            &self.replace
        };

        if self.double_check && chosen == matched {
            return None;
        }
        Some(chosen)
    }

    /// Replaces all occurrences in a complete byte slice, returning `(output, replacement_count)`.
    pub fn replace_in_slice(&self, input: &[u8]) -> (Vec<u8>, usize) {
        let m = self.matcher.needle_len();
        let mut out = Vec::with_capacity(input.len());
        let mut count = 0usize;
        let mut emit_from = 0usize;
        let mut search_from = 0usize;

        while let Some(idx) = self.matcher.find_raw(input, search_from) {
            let prev = if idx > 0 { Some(input[idx - 1]) } else { None };
            let next = input.get(idx + m).copied();
            if !self.matcher.check_word_boundary(prev, next) {
                search_from = idx + 1;
                continue;
            }

            if let Some(rep) = self.replacement_for(&input[idx..idx + m]) {
                out.extend_from_slice(&input[emit_from..idx]);
                out.extend_from_slice(rep);
                count += 1;
                emit_from = idx + m;
                search_from = idx + m;
            } else {
                search_from = idx + 1;
            }
        }

        if count > 0 {
            out.extend_from_slice(&input[emit_from..]);
        } else {
            out.extend_from_slice(input);
        }

        (out, count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn naive_find_all(haystack: &[u8], needle: &[u8], ignore_case: bool) -> Vec<usize> {
        let mut hits = Vec::new();
        if needle.len() > haystack.len() {
            return hits;
        }
        let mut i = 0;
        while i + needle.len() <= haystack.len() {
            let matched = if ignore_case {
                haystack[i..i + needle.len()].eq_ignore_ascii_case(needle)
            } else {
                &haystack[i..i + needle.len()] == needle
            };
            if matched {
                hits.push(i);
                i += 1;
            } else {
                i += 1;
            }
        }
        hits
    }

    #[test]
    fn horspool_matches_naive_across_binary_and_case() {
        let mut haystack = Vec::new();
        for b in 0u8..=255 {
            haystack.push(b);
        }
        haystack.extend_from_slice(b"\x00Foo\x00FOO\x00foo\x00fOo\x00bar\xFF\x00foo");

        let patterns: &[&[u8]] = &[
            b"\x00",
            b"f",
            b"foo",
            b"FoO",
            b"\x00foo",
            b"\x00\x01\x02\x03",
            b"\xFE\xFF\x00",
            b"bar\xFF\x00foo",
        ];

        for &pat in patterns {
            for &ic in &[false, true] {
                let matcher = Matcher::new(pat, ic, false);
                let mut got = Vec::new();
                let mut pos = 0;
                while let Some(idx) = matcher.find_raw(&haystack, pos) {
                    got.push(idx);
                    pos = idx + 1;
                }
                assert_eq!(got, naive_find_all(&haystack, pat, ic), "pat={pat:?} ic={ic}");
            }
        }
    }

    #[test]
    fn whole_word_and_adapt_case() {
        let rep = Replacer::new(b"foo", b"BarBaz", true, true, true);
        let (out, cnt) = rep.replace_in_slice(b"foobar foo FOO Foo _foo foo_");
        assert_eq!(cnt, 3);
        assert_eq!(out, b"foobar barbaz BARBAZ BarBaz _foo foo_");
    }

    #[test]
    fn double_check_skips_noop_case_change() {
        let rep = Replacer::new(b"foo", b"Foo", true, false, false);
        let (out, cnt) = rep.replace_in_slice(b"Foo foo FOO");
        assert_eq!(cnt, 2);
        assert_eq!(out, b"Foo Foo Foo");
    }
}
