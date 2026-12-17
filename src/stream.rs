//! Binary-safe, encoding-agnostic streaming search & replace engine.
//!
//! Uses fixed-size read buffers with exact boundary overlap so that:
//! - Files of arbitrary size are processed in constant O(1) memory.
//! - Embedded NUL bytes (`0x00`) and arbitrary byte encodings (UTF-8, UTF-16,
//!   Latin-1, Shift-JIS, raw executables/DLLs) are handled faithfully.
//! - Matches crossing chunk boundaries—including whole-word (`-w`) lookbehind
//!   (`prev_byte`) and lookahead (`next_byte`)—are never missed or corrupted.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};

use crate::matcher::{Matcher, Replacer};

/// Default chunk size for streaming reads (64 KiB).
pub const DEFAULT_BUF_SIZE: usize = 64 * 1024;

/// Sample size for binary file detection (8 KiB).
const BINARY_SAMPLE_SIZE: usize = 8192;

/// Heuristic binary file detection on a raw byte sample.
///
/// Unlike original `fart-it`, this:
/// - Treats empty files as text (not binary).
/// - Does NOT penalize high bytes (`0x80..=0xFF`), so UTF-8, ISO-8859-1,
///   Windows-1252, and CJK text files are recognized as text.
/// - Treats any NUL byte (`0x00`) or >= 5% non-whitespace control bytes as binary.
pub fn is_binary_sample(sample: &[u8]) -> bool {
    if sample.is_empty() {
        return false;
    }

    let mut control = 0usize;
    for &b in sample {
        if b == 0 {
            return true;
        }
        if (b < 0x20 && !matches!(b, b'\t' | b'\n' | 0x0C | b'\r' | 0x1B)) || b == 0x7F {
            control += 1;
        }
    }

    control * 20 >= sample.len()
}

/// Checks whether a seekable file appears to be binary, rewinding it to byte 0.
pub fn is_binary_file(file: &mut File) -> io::Result<bool> {
    let mut sample = [0u8; BINARY_SAMPLE_SIZE];
    let mut filled = 0;
    while filled < sample.len() {
        match file.read(&mut sample[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    file.seek(SeekFrom::Start(0))?;
    Ok(is_binary_sample(&sample[..filled]))
}

/// Reads from `reader` until `dst` is completely full or EOF is reached.
/// Returns `(bytes_read, hit_eof)`.
fn read_fill<R: Read>(reader: &mut R, dst: &mut [u8]) -> io::Result<(usize, bool)> {
    let mut filled = 0;
    while filled < dst.len() {
        match reader.read(&mut dst[filled..]) {
            Ok(0) => return Ok((filled, true)),
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok((filled, false))
}

/// Sink interface for [`replace_stream_with_buf_size`].
///
/// Allows both eager streaming (`stdin -> stdout`, always writing every byte)
/// and lazy temp-file creation (on disk files, only creating the temp file and
/// copying the untouched prefix when the very first replacement actually occurs).
pub trait ReplaceSink {
    /// Called immediately before the first replacement, with the exact byte
    /// offset in the input stream where the first replacement starts.
    fn on_first_match(&mut self, prefix_bytes: u64) -> io::Result<()>;

    /// Called for every accepted match with its 1-based line number and absolute byte offset.
    fn on_match(&mut self, _line_num: usize, _byte_offset: u64, _matched: &[u8], _replacement: &[u8]) -> io::Result<()> {
        Ok(())
    }

    /// Writes output bytes (either passthrough original bytes or replacement bytes).
    /// Note: For a lazy sink, passthrough bytes before the first match are skipped
    /// because `on_first_match(prefix_bytes)` copies the prefix at once.
    fn write_output(&mut self, data: &[u8]) -> io::Result<()>;

    /// Whether passthrough bytes should be written even before the first match.
    fn eager(&self) -> bool;
}

/// Eager sink that writes all output directly to an underlying `Write` (e.g. stdout).
pub struct EagerSink<W: Write> {
    writer: W,
}

impl<W: Write> EagerSink<W> {
    pub fn new(writer: W) -> Self {
        Self { writer }
    }

    pub fn into_inner(self) -> W {
        self.writer
    }
}

impl<W: Write> ReplaceSink for EagerSink<W> {
    fn on_first_match(&mut self, _prefix_bytes: u64) -> io::Result<()> {
        Ok(())
    }

    fn write_output(&mut self, data: &[u8]) -> io::Result<()> {
        if !data.is_empty() {
            self.writer.write_all(data)?;
        }
        Ok(())
    }

    fn eager(&self) -> bool {
        true
    }
}

/// Discard sink used when we only need to count replacements (e.g. `-p -c`).
pub struct NullSink;

impl ReplaceSink for NullSink {
    fn on_first_match(&mut self, _prefix_bytes: u64) -> io::Result<()> {
        Ok(())
    }

    fn write_output(&mut self, _data: &[u8]) -> io::Result<()> {
        Ok(())
    }

    fn eager(&self) -> bool {
        false
    }
}

/// Streams `reader` through an overlapping fixed-size buffer, replacing every
/// non-overlapping match according to `replacer` and emitting bytes into `sink`.
///
/// Returns the total number of replacements performed.
pub fn replace_stream<R: Read, S: ReplaceSink>(
    reader: &mut R,
    replacer: &Replacer,
    sink: &mut S,
) -> io::Result<usize> {
    replace_stream_with_buf_size(reader, replacer, sink, DEFAULT_BUF_SIZE)
}

/// Same as [`replace_stream`] with a configurable read increment `read_chunk_size`
/// (exposed for exhaustive boundary-overlap unit testing).
pub fn replace_stream_with_buf_size<R: Read, S: ReplaceSink>(
    reader: &mut R,
    replacer: &Replacer,
    sink: &mut S,
    read_chunk_size: usize,
) -> io::Result<usize> {
    let matcher = replacer.matcher();
    let m = matcher.needle_len();
    let whole_word = matcher.whole_word();

    // Maximum overlap we ever need to retain across chunks:
    // - Without whole_word: m - 1 bytes (a match of length m can start up to m-1 bytes before chunk end).
    // - With whole_word: m bytes (a match ending right at chunk end needs the next byte to verify boundary).
    let max_holdback = if whole_word { m } else { m - 1 };
    let cap = max_holdback + read_chunk_size.max(1);
    let mut buf = vec![0u8; cap];

    let mut valid_len = 0usize;
    let mut prev_byte: Option<u8> = None;
    let mut stream_offset = 0u64;
    let mut line_num = 1usize;
    let mut count = 0usize;
    let mut active_writing = sink.eager();

    loop {
        let (nread, eof) = read_fill(reader, &mut buf[valid_len..cap])?;
        valid_len += nread;

        if valid_len == 0 && eof {
            break;
        }

        let holdback = if eof { 0 } else { max_holdback };
        let safe_end = valid_len.saturating_sub(holdback);

        let mut emit_from = 0usize;
        let mut search_from = 0usize;
        let mut line_counted_to = 0usize;

        while search_from < safe_end {
            let Some(pos) = matcher.find_raw(&buf[..valid_len], search_from) else {
                break;
            };

            // If a candidate starts at or beyond `safe_end`, wait for the next chunk
            // so we have all match bytes (and `next_byte` if whole_word is active).
            if pos >= safe_end {
                break;
            }

            let p_byte = if pos > 0 {
                Some(buf[pos - 1])
            } else {
                prev_byte
            };
            let n_byte = buf[..valid_len].get(pos + m).copied();

            if !matcher.check_word_boundary(p_byte, n_byte) {
                search_from = pos + 1;
                continue;
            }

            let matched = &buf[pos..pos + m];
            let Some(replacement) = replacer.replacement_for(matched) else {
                search_from = pos + 1;
                continue;
            };

            // Advance 1-based line number up to `pos`.
            if pos > line_counted_to {
                line_num += count_newlines(&buf[line_counted_to..pos]);
                line_counted_to = pos;
            }

            let abs_pos = stream_offset + pos as u64;

            if count == 0 {
                sink.on_first_match(abs_pos)?;
                if !active_writing {
                    active_writing = true;
                    // Prefix up to `abs_pos` was already copied by `on_first_match`.
                    emit_from = pos;
                }
            }

            sink.on_match(line_num, abs_pos, matched, replacement)?;

            if active_writing && pos > emit_from {
                sink.write_output(&buf[emit_from..pos])?;
            }
            if active_writing {
                sink.write_output(replacement)?;
            }

            count += 1;
            emit_from = pos + m;
            search_from = pos + m;
        }

        // Everything before `flush_to` is finalized and will not be re-scanned.
        let flush_to = emit_from.max(safe_end);

        if active_writing && flush_to > emit_from {
            sink.write_output(&buf[emit_from..flush_to])?;
        }

        if flush_to > line_counted_to {
            line_num += count_newlines(&buf[line_counted_to..flush_to]);
        }

        if flush_to > 0 {
            prev_byte = Some(buf[flush_to - 1]);
            stream_offset += flush_to as u64;
        }

        if eof {
            break;
        }

        let remaining = valid_len - flush_to;
        if remaining > 0 {
            buf.copy_within(flush_to..valid_len, 0);
        }
        valid_len = remaining;
    }

    Ok(count)
}

/// Counts occurrences of `matcher` in `reader` using an overlapping fixed-size buffer.
///
/// If `stop_on_first` is true (e.g. `-q -c`), returns `1` immediately on the first match.
pub fn count_stream<R: Read>(
    reader: &mut R,
    matcher: &Matcher,
    stop_on_first: bool,
) -> io::Result<usize> {
    count_stream_with_buf_size(reader, matcher, stop_on_first, DEFAULT_BUF_SIZE)
}

pub fn count_stream_with_buf_size<R: Read>(
    reader: &mut R,
    matcher: &Matcher,
    stop_on_first: bool,
    read_chunk_size: usize,
) -> io::Result<usize> {
    let m = matcher.needle_len();
    let whole_word = matcher.whole_word();
    let max_holdback = if whole_word { m } else { m - 1 };
    let cap = max_holdback + read_chunk_size.max(1);
    let mut buf = vec![0u8; cap];

    let mut valid_len = 0usize;
    let mut prev_byte: Option<u8> = None;
    let mut count = 0usize;

    loop {
        let (nread, eof) = read_fill(reader, &mut buf[valid_len..cap])?;
        valid_len += nread;

        if valid_len == 0 && eof {
            break;
        }

        let holdback = if eof { 0 } else { max_holdback };
        let safe_end = valid_len.saturating_sub(holdback);

        let mut consumed_to = 0usize;
        let mut search_from = 0usize;

        while search_from < safe_end {
            let Some(pos) = matcher.find_raw(&buf[..valid_len], search_from) else {
                break;
            };
            if pos >= safe_end {
                break;
            }

            let p_byte = if pos > 0 {
                Some(buf[pos - 1])
            } else {
                prev_byte
            };
            let n_byte = buf[..valid_len].get(pos + m).copied();

            if !matcher.check_word_boundary(p_byte, n_byte) {
                search_from = pos + 1;
                continue;
            }

            count += 1;
            if stop_on_first {
                return Ok(count);
            }
            consumed_to = pos + m;
            search_from = pos + m;
        }

        let flush_to = consumed_to.max(safe_end);
        if flush_to > 0 {
            prev_byte = Some(buf[flush_to - 1]);
        }

        if eof {
            break;
        }

        let remaining = valid_len - flush_to;
        if remaining > 0 {
            buf.copy_within(flush_to..valid_len, 0);
        }
        valid_len = remaining;
    }

    Ok(count)
}

/// Options controlling grep output formatting.
#[derive(Debug, Clone, Copy)]
pub struct GrepOutputConfig {
    pub invert: bool,
    pub count_only: bool,
    pub quiet: bool,
    pub line_number: bool,
    pub is_binary: bool,
}

/// Searches `reader` for `matcher` and writes grep output to `out`.
///
/// Automatically picks the optimal binary-safe strategy:
/// - Count-only (non-invert): fixed overlapping buffer via [`count_stream`].
/// - Binary file or multi-line pattern (non-invert): fixed overlapping buffer
///   with bounded match reporting (O(1) RAM even on multi-GB binary files).
/// - Line-oriented text / invert mode: raw byte-line reader (`read_until(b'\n')`),
///   immune to UTF-8 errors and embedded NUL truncation.
pub fn grep_stream<R: Read, W: Write>(
    reader: &mut R,
    matcher: &Matcher,
    filename: Option<&str>,
    cfg: GrepOutputConfig,
    out: &mut W,
) -> io::Result<usize> {
    if cfg.count_only && !cfg.invert {
        return count_stream(reader, matcher, cfg.quiet);
    }

    if !cfg.invert && (cfg.is_binary || matcher.needle_contains_newline()) {
        return grep_overlapping_stream(reader, matcher, filename, cfg, out, DEFAULT_BUF_SIZE);
    }

    // Line-oriented raw byte grep (handles arbitrary encodings & embedded NULs).
    let mut br = BufReader::with_capacity(DEFAULT_BUF_SIZE, reader);
    let mut line = Vec::new();
    let mut ln = 0usize;
    let mut total = 0usize;
    let mut first = true;

    loop {
        line.clear();
        let n = br.read_until(b'\n', &mut line)?;
        if n == 0 {
            break;
        }
        ln += 1;

        let hits = matcher.count_in_slice(&line);
        let matched_count = if cfg.invert {
            if hits > 0 {
                continue;
            }
            1
        } else {
            if hits == 0 {
                continue;
            }
            hits
        };

        total += matched_count;

        if first {
            first = false;
            if cfg.quiet && cfg.count_only {
                break;
            }
            if !cfg.count_only && !cfg.quiet {
                if let Some(name) = filename {
                    writeln!(out, "{name} :")?;
                }
            }
        }

        if cfg.count_only {
            continue;
        }

        if cfg.line_number {
            write!(out, "[{ln:4}]")?;
        }

        write_bytes_nocrlf(out, &line)?;
        out.write_all(b"\n")?;
    }

    Ok(total)
}

/// Fixed-buffer overlapping grep for binary files or multi-line patterns.
fn grep_overlapping_stream<R: Read, W: Write>(
    reader: &mut R,
    matcher: &Matcher,
    filename: Option<&str>,
    cfg: GrepOutputConfig,
    out: &mut W,
    read_chunk_size: usize,
) -> io::Result<usize> {
    let m = matcher.needle_len();
    let whole_word = matcher.whole_word();
    let max_holdback = if whole_word { m } else { m - 1 };
    let cap = max_holdback + read_chunk_size.max(1);
    let mut buf = vec![0u8; cap];

    let mut valid_len = 0usize;
    let mut prev_byte: Option<u8> = None;
    let mut stream_offset = 0u64;
    let mut line_num = 1usize;
    let mut count = 0usize;
    let mut first = true;

    loop {
        let (nread, eof) = read_fill(reader, &mut buf[valid_len..cap])?;
        valid_len += nread;

        if valid_len == 0 && eof {
            break;
        }

        let holdback = if eof { 0 } else { max_holdback };
        let safe_end = valid_len.saturating_sub(holdback);

        let mut consumed_to = 0usize;
        let mut search_from = 0usize;
        let mut line_counted_to = 0usize;

        while search_from < safe_end {
            let Some(pos) = matcher.find_raw(&buf[..valid_len], search_from) else {
                break;
            };
            if pos >= safe_end {
                break;
            }

            let p_byte = if pos > 0 {
                Some(buf[pos - 1])
            } else {
                prev_byte
            };
            let n_byte = buf[..valid_len].get(pos + m).copied();

            if !matcher.check_word_boundary(p_byte, n_byte) {
                search_from = pos + 1;
                continue;
            }

            if pos > line_counted_to {
                line_num += count_newlines(&buf[line_counted_to..pos]);
                line_counted_to = pos;
            }

            let abs_pos = stream_offset + pos as u64;
            count += 1;

            if first {
                first = false;
                if !cfg.quiet {
                    if let Some(name) = filename {
                        writeln!(out, "{name} :")?;
                    }
                }
            }

            if !cfg.quiet {
                if cfg.line_number {
                    write!(out, "[{line_num:4}]")?;
                }
                if cfg.is_binary {
                    let snippet_start = pos.saturating_sub(16);
                    let snippet_end = (pos + m + 16).min(valid_len);
                    write!(out, "offset 0x{abs_pos:08x}: ")?;
                    write_escaped_binary(out, &buf[snippet_start..snippet_end])?;
                    out.write_all(b"\n")?;
                } else {
                    // Multi-line match in text file: show the matched bytes cleanly.
                    write_bytes_nocrlf(out, &buf[pos..pos + m])?;
                    out.write_all(b"\n")?;
                }
            }

            consumed_to = pos + m;
            search_from = pos + m;
        }

        let flush_to = consumed_to.max(safe_end);
        if flush_to > line_counted_to {
            line_num += count_newlines(&buf[line_counted_to..flush_to]);
        }
        if flush_to > 0 {
            prev_byte = Some(buf[flush_to - 1]);
            stream_offset += flush_to as u64;
        }

        if eof {
            break;
        }

        let remaining = valid_len - flush_to;
        if remaining > 0 {
            buf.copy_within(flush_to..valid_len, 0);
        }
        valid_len = remaining;
    }

    Ok(count)
}

/// Preview changes without modifying the file.
pub fn preview_stream<R: Read, W: Write>(
    reader: &mut R,
    replacer: &Replacer,
    filename: &str,
    count_only: bool,
    quiet: bool,
    line_number: bool,
    is_binary: bool,
    out: &mut W,
) -> io::Result<usize> {
    if count_only {
        return replace_stream(reader, replacer, &mut NullSink);
    }

    if is_binary || replacer.matcher().needle_contains_newline() {
        struct BinaryPreviewSink<'a, W: Write> {
            filename: &'a str,
            quiet: bool,
            line_number: bool,
            printed_header: bool,
            out: &'a mut W,
        }
        impl<W: Write> ReplaceSink for BinaryPreviewSink<'_, W> {
            fn on_first_match(&mut self, _prefix_bytes: u64) -> io::Result<()> {
                if !self.quiet && !self.printed_header {
                    self.printed_header = true;
                    writeln!(self.out, "{} :", self.filename)?;
                }
                Ok(())
            }
            fn on_match(
                &mut self,
                line_num: usize,
                byte_offset: u64,
                matched: &[u8],
                replacement: &[u8],
            ) -> io::Result<()> {
                if !self.quiet {
                    if self.line_number {
                        write!(self.out, "[{line_num:4}]")?;
                    }
                    write!(self.out, "offset 0x{byte_offset:08x}: ")?;
                    write_escaped_binary(self.out, matched)?;
                    self.out.write_all(b" => ")?;
                    write_escaped_binary(self.out, replacement)?;
                    self.out.write_all(b"\n")?;
                }
                Ok(())
            }
            fn write_output(&mut self, _data: &[u8]) -> io::Result<()> {
                Ok(())
            }
            fn eager(&self) -> bool {
                false
            }
        }

        let mut sink = BinaryPreviewSink {
            filename,
            quiet,
            line_number,
            printed_header: false,
            out,
        };
        return replace_stream(reader, replacer, &mut sink);
    }

    // Line-oriented text preview: prints each modified line with replacements applied.
    let mut br = BufReader::with_capacity(DEFAULT_BUF_SIZE, reader);
    let mut line = Vec::new();
    let mut ln = 0usize;
    let mut total = 0usize;
    let mut first = true;

    loop {
        line.clear();
        let n = br.read_until(b'\n', &mut line)?;
        if n == 0 {
            break;
        }
        ln += 1;

        let (replaced, cnt) = replacer.replace_in_slice(&line);
        if cnt == 0 {
            continue;
        }

        total += cnt;
        if first {
            first = false;
            if !quiet {
                writeln!(out, "{filename} :")?;
            }
        }
        if !quiet {
            if line_number {
                write!(out, "[{ln:4}]")?;
            }
            write_bytes_nocrlf(out, &replaced)?;
            out.write_all(b"\n")?;
        }
    }

    Ok(total)
}

#[inline]
fn count_newlines(bytes: &[u8]) -> usize {
    bytes.iter().filter(|&&b| b == b'\n').count()
}

fn write_bytes_nocrlf<W: Write>(out: &mut W, bytes: &[u8]) -> io::Result<()> {
    let mut end = bytes.len();
    while end > 0 && (bytes[end - 1] == b'\r' || bytes[end - 1] == b'\n') {
        end -= 1;
    }
    out.write_all(&bytes[..end])
}

fn write_escaped_binary<W: Write>(out: &mut W, bytes: &[u8]) -> io::Result<()> {
    for &b in bytes {
        match b {
            b'\\' => out.write_all(b"\\\\")?,
            b'\n' => out.write_all(b"\\n")?,
            b'\r' => out.write_all(b"\\r")?,
            b'\t' => out.write_all(b"\\t")?,
            0x20..=0x7E => out.write_all(&[b])?,
            _ => write!(out, "\\x{b:02X}")?,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// A reader that intentionally yields at most `max_step` bytes per `read()`
    /// call to simulate short reads from pipes/sockets.
    struct ShortReader<'a> {
        data: &'a [u8],
        pos: usize,
        max_step: usize,
    }

    impl<'a> Read for ShortReader<'a> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.pos >= self.data.len() {
                return Ok(0);
            }
            let n = buf.len().min(self.max_step).min(self.data.len() - self.pos);
            buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    #[test]
    fn binary_detection_handles_empty_utf8_and_binary() {
        assert!(!is_binary_sample(b""));
        assert!(!is_binary_sample(b"Hello, world!\r\n\t123"));
        // UTF-8 with multi-byte non-ASCII characters (Dutch, Korean, emoji)
        assert!(!is_binary_sample("Café résumé 한글 🚀 日本語".as_bytes()));
        // Latin-1 high bytes
        assert!(!is_binary_sample(b"caf\xE9 na\xEFve \xFCber"));
        // NUL byte => binary
        assert!(is_binary_sample(b"hello\x00world"));
        // UTF-16LE with NULs => binary
        assert!(is_binary_sample(b"\xFF\xFEH\x00i\x00"));
        // Dense control characters without NUL => binary
        assert!(is_binary_sample(&[0x01, 0x02, 0x03, 0x04, b'a', b'b']));
    }

    #[test]
    fn replace_stream_exhaustive_boundary_overlaps() {
        // Test binary payload with embedded NULs, high bytes, adjacent hits,
        // rejected whole-word hits, and case variations across EVERY tiny buffer size!
        let payload: Vec<u8> = vec![
            0x00, b'f', b'o', b'o', b'b', b'a', b'r', 0x00,
            b'f', b'o', b'o', 0xFF, b'F', b'O', b'O', 0x00,
            b'F', b'o', b'o', b'x', b' ', b'f', b'o', b'o',
            b'\n', 0x00, 0x01, b'f', b'o', b'o', b'f', b'o', b'o',
            0x00, b'F', b'O', b'O',
        ];

        for &ignore_case in &[false, true] {
            for &whole_word in &[false, true] {
                for &adapt_case in &[false, true] {
                    for &rep_bytes in &[&b"BaZ"[..], &b""[..], &b"X\x00Y\xFFZ"[..], &b"Foo"[..]] {
                        let replacer = Replacer::new(
                            b"foo",
                            rep_bytes,
                            ignore_case,
                            whole_word,
                            adapt_case,
                        );
                        let (expected_out, expected_cnt) = replacer.replace_in_slice(&payload);

                        for buf_size in [1, 2, 3, 4, 5, 7, 11, 16, 64] {
                            let mut reader = ShortReader {
                                data: &payload,
                                pos: 0,
                                max_step: (buf_size % 3) + 1,
                            };
                            let mut sink = EagerSink::new(Vec::new());
                            let cnt = replace_stream_with_buf_size(
                                &mut reader,
                                &replacer,
                                &mut sink,
                                buf_size,
                            )
                            .unwrap();
                            assert_eq!(
                                cnt, expected_cnt,
                                "count mismatch: ic={ignore_case} ww={whole_word} ac={adapt_case} rep={rep_bytes:?} buf={buf_size}"
                            );
                            assert_eq!(
                                sink.into_inner(),
                                expected_out,
                                "output mismatch: ic={ignore_case} ww={whole_word} ac={adapt_case} rep={rep_bytes:?} buf={buf_size}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn replace_stream_with_nul_needle_crossing_every_boundary() {
        let needle = b"\x00\xDE\xAD\x00\xBE\xEF";
        let replacement = b"\x00\xCA\xFE\x00";
        let replacer = Replacer::new(needle, replacement, false, false, false);

        // Place the needle at every possible offset around chunk boundaries.
        for pad_len in 0..32 {
            let mut input = vec![0xAA; pad_len];
            input.extend_from_slice(needle);
            input.extend_from_slice(b"\x00\xDE\xAD"); // partial false match
            input.extend_from_slice(needle);
            input.push(0x55);

            let (expected, expected_cnt) = replacer.replace_in_slice(&input);
            assert_eq!(expected_cnt, 2);

            for buf_size in [1, 2, 3, 5, 6, 7, 13] {
                let mut cursor = Cursor::new(&input);
                let mut sink = EagerSink::new(Vec::new());
                let cnt =
                    replace_stream_with_buf_size(&mut cursor, &replacer, &mut sink, buf_size)
                        .unwrap();
                assert_eq!(cnt, 2, "pad={pad_len} buf={buf_size}");
                assert_eq!(sink.into_inner(), expected, "pad={pad_len} buf={buf_size}");

                let mut cursor2 = Cursor::new(&input);
                let c2 = count_stream_with_buf_size(&mut cursor2, replacer.matcher(), false, buf_size)
                    .unwrap();
                assert_eq!(c2, 2, "count_stream pad={pad_len} buf={buf_size}");
            }
        }
    }

    #[test]
    fn lazy_sink_copies_exact_prefix_on_first_match() {
        let mut input = vec![0x11u8; 50];
        input.extend_from_slice(b"NEEDLE");
        input.extend_from_slice(&[0x22u8; 30]);
        input.extend_from_slice(b"NEEDLE");
        input.extend_from_slice(&[0x33u8; 10]);

        struct TestLazySink<'a> {
            src: &'a [u8],
            out: Vec<u8>,
            triggered: bool,
        }
        impl ReplaceSink for TestLazySink<'_> {
            fn on_first_match(&mut self, prefix_bytes: u64) -> io::Result<()> {
                assert!(!self.triggered);
                self.triggered = true;
                self.out.extend_from_slice(&self.src[..prefix_bytes as usize]);
                Ok(())
            }
            fn write_output(&mut self, data: &[u8]) -> io::Result<()> {
                self.out.extend_from_slice(data);
                Ok(())
            }
            fn eager(&self) -> bool {
                false
            }
        }

        let replacer = Replacer::new(b"NEEDLE", b"REPL", false, false, false);
        let (expected, expected_cnt) = replacer.replace_in_slice(&input);
        assert_eq!(expected_cnt, 2);

        for buf_size in [1, 2, 5, 16, 64] {
            let mut cursor = Cursor::new(&input);
            let mut sink = TestLazySink {
                src: &input,
                out: Vec::new(),
                triggered: false,
            };
            let cnt =
                replace_stream_with_buf_size(&mut cursor, &replacer, &mut sink, buf_size).unwrap();
            assert_eq!(cnt, 2);
            assert!(sink.triggered);
            assert_eq!(sink.out, expected, "buf_size={buf_size}");
        }

        // Verify zero matches never trigger sink!
        let no_match_replacer = Replacer::new(b"ABSENT", b"REPL", false, false, false);
        let mut cursor = Cursor::new(&input);
        let mut sink = TestLazySink {
            src: &input,
            out: Vec::new(),
            triggered: false,
        };
        let cnt =
            replace_stream_with_buf_size(&mut cursor, &no_match_replacer, &mut sink, 7).unwrap();
        assert_eq!(cnt, 0);
        assert!(!sink.triggered);
        assert!(sink.out.is_empty());
    }
}
