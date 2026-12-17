//! Directory traversal, wildcard expansion, and atomic file replacement.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::cli::{bytes_to_os_string, os_str_to_bytes, Options};
use crate::matcher::Replacer;
use crate::stream::{is_binary_file, preview_stream, replace_stream, ReplaceSink};
#[cfg(not(windows))]
use crate::wildmat::wildmat;
#[cfg(windows)]
use crate::wildmat::wildmat_ignore_ascii_case;

#[cfg(windows)]
const DIR_CURRENT: &[u8] = b"";
#[cfg(not(windows))]
const DIR_CURRENT: &[u8] = b"./";

#[cfg(windows)]
const DIR_PARENT: &[u8] = b"..\\";
#[cfg(not(windows))]
const DIR_PARENT: &[u8] = b"../";

#[cfg(windows)]
const DIR_SEP: &[u8] = b"\\";
#[cfg(not(windows))]
const DIR_SEP: &[u8] = b"/";

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A discovered file entry with its directory prefix and base filename bytes.
#[derive(Debug, Clone)]
pub struct FileEntry {
    pub dir_bytes: Vec<u8>,
    pub name_bytes: Vec<u8>,
}

impl FileEntry {
    pub fn full_path_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.dir_bytes.len() + self.name_bytes.len());
        out.extend_from_slice(&self.dir_bytes);
        out.extend_from_slice(&self.name_bytes);
        out
    }

    pub fn full_path(&self) -> PathBuf {
        PathBuf::from(bytes_to_os_string(&self.full_path_bytes()))
    }

    pub fn display_path(&self) -> String {
        String::from_utf8_lossy(&self.full_path_bytes()).into_owned()
    }
}

/// Visits every matching file across multiple target specs (e.g. shell-expanded
/// paths or multiple wildcard arguments).
pub fn for_all_targets<F>(targets: &[Vec<u8>], opts: &Options, callback: &mut F) -> usize
where
    F: FnMut(&FileEntry) -> usize,
{
    let mut count = 0;
    for target in targets {
        count += for_all_wildcards(target, opts, callback);
    }
    count
}

fn has_glob_meta(bytes: &[u8]) -> bool {
    bytes.iter().any(|&b| matches!(b, b'*' | b'?' | b'['))
}

/// Splits a comma-separated wildcard spec and visits every matching file.
pub fn for_all_wildcards<F>(wildcard_spec: &[u8], opts: &Options, callback: &mut F) -> usize
where
    F: FnMut(&FileEntry) -> usize,
{
    let mut count = 0;

    for piece in wildcard_spec.split(|&b| b == b',') {
        if piece.is_empty() {
            continue;
        }

        if piece == b"." {
            count += visit_dir_smart(DIR_CURRENT, b"*", opts, callback);
            continue;
        }
        if piece == b".." {
            count += visit_dir_smart(DIR_PARENT, b"*", opts, callback);
            continue;
        }

        // Ergonomic bare-directory handling & O(1) direct file fast path
        // when the argument is a literal path (e.g. from Unix shell globbing).
        if !has_glob_meta(piece) {
            let as_path = PathBuf::from(bytes_to_os_string(piece));
            if let Ok(meta) = fs::metadata(&as_path) {
                if meta.is_dir() {
                    let mut dir = piece.to_vec();
                    if !ends_with_dir_sep(&dir) {
                        dir.extend_from_slice(DIR_SEP);
                    }
                    count += visit_dir_smart(&dir, b"*", opts, callback);
                    continue;
                }
                if meta.is_file() && !opts.recursive {
                    let entry = match find_last_dir_sep(piece) {
                        Some(idx) => FileEntry {
                            dir_bytes: piece[..=idx].to_vec(),
                            name_bytes: piece[idx + 1..].to_vec(),
                        },
                        None => FileEntry {
                            dir_bytes: DIR_CURRENT.to_vec(),
                            name_bytes: piece.to_vec(),
                        },
                    };
                    if opts.verbose {
                        let _ = writeln!(
                            io::stderr(),
                            "FART: processing {},{}",
                            String::from_utf8_lossy(&entry.dir_bytes),
                            String::from_utf8_lossy(&entry.name_bytes)
                        );
                    }
                    count += callback(&entry);
                    continue;
                }
            }
        }

        let sep_idx = find_last_dir_sep(piece);
        if let Some(idx) = sep_idx {
            let dir = &piece[..=idx];
            let pat = &piece[idx + 1..];
            if pat.is_empty() {
                count += visit_dir_smart(dir, b"*", opts, callback);
            } else {
                count += visit_dir_smart(dir, pat, opts, callback);
            }
        } else {
            count += visit_dir_smart(DIR_CURRENT, piece, opts, callback);
        }
    }

    count
}

fn ends_with_dir_sep(bytes: &[u8]) -> bool {
    #[cfg(windows)]
    {
        bytes.ends_with(b"\\") || bytes.ends_with(b"/") || bytes.ends_with(b":")
    }
    #[cfg(not(windows))]
    {
        bytes.ends_with(b"/")
    }
}

fn find_last_dir_sep(piece: &[u8]) -> Option<usize> {
    #[cfg(windows)]
    {
        if let Some(pos) = piece.iter().rposition(|&b| b == b'\\' || b == b'/') {
            return Some(pos);
        }
        piece.iter().position(|&b| b == b':')
    }
    #[cfg(not(windows))]
    {
        piece.iter().rposition(|&b| b == b'/')
    }
}

fn visit_dir_smart<F>(dir: &[u8], pattern: &[u8], opts: &Options, callback: &mut F) -> usize
where
    F: FnMut(&FileEntry) -> usize,
{
    if opts.recursive {
        visit_dir_recursive(dir, pattern, opts, callback)
    } else {
        visit_dir_files(dir, pattern, opts, callback)
    }
}

fn match_filename(name: &[u8], pattern: &[u8]) -> bool {
    #[cfg(windows)]
    {
        wildmat_ignore_ascii_case(name, pattern)
    }
    #[cfg(not(windows))]
    {
        wildmat(name, pattern)
    }
}

fn list_dir_partitioned(dir: &[u8]) -> io::Result<(Vec<Vec<u8>>, Vec<Vec<u8>>)> {
    let open_path = if dir.is_empty() {
        PathBuf::from(".")
    } else {
        PathBuf::from(bytes_to_os_string(dir))
    };

    let mut files = Vec::new();
    let mut dirs = Vec::new();

    for entry_res in fs::read_dir(&open_path)? {
        let entry = match entry_res {
            Ok(e) => e,
            Err(_) => continue,
        };
        let name = os_str_to_bytes(&entry.file_name());
        if name == b"." || name == b".." {
            continue;
        }

        let ft = match entry.file_type() {
            Ok(ft) => ft,
            Err(_) => continue,
        };

        if ft.is_dir() {
            dirs.push(name);
        } else if ft.is_file() {
            files.push(name);
        } else if ft.is_symlink() {
            // Follow symlink only to check if it points to a regular file;
            // never recurse into symlinked directories to avoid cycles.
            if let Ok(meta) = fs::metadata(entry.path()) {
                if meta.is_file() {
                    files.push(name);
                }
            }
        }
    }

    files.sort();
    dirs.sort();
    Ok((files, dirs))
}

fn visit_dir_files<F>(dir: &[u8], pattern: &[u8], opts: &Options, callback: &mut F) -> usize
where
    F: FnMut(&FileEntry) -> usize,
{
    let Ok((files, _)) = list_dir_partitioned(dir) else {
        return 0;
    };

    if opts.verbose {
        let _ = writeln!(
            io::stderr(),
            "FART: processing {},{}",
            String::from_utf8_lossy(dir),
            String::from_utf8_lossy(pattern)
        );
    }

    let mut count = 0;
    for name in files {
        if !match_filename(&name, pattern) {
            continue;
        }
        let entry = FileEntry {
            dir_bytes: dir.to_vec(),
            name_bytes: name,
        };
        count += callback(&entry);
    }
    count
}

fn visit_dir_recursive<F>(dir: &[u8], pattern: &[u8], opts: &Options, callback: &mut F) -> usize
where
    F: FnMut(&FileEntry) -> usize,
{
    let Ok((files, dirs)) = list_dir_partitioned(dir) else {
        return 0;
    };

    if opts.verbose {
        let _ = writeln!(
            io::stderr(),
            "FART: processing {},{}",
            String::from_utf8_lossy(dir),
            String::from_utf8_lossy(pattern)
        );
    }

    let mut count = 0;
    for name in files {
        if !match_filename(&name, pattern) {
            continue;
        }
        let entry = FileEntry {
            dir_bytes: dir.to_vec(),
            name_bytes: name,
        };
        count += callback(&entry);
    }

    for sub in dirs {
        if opts.cvs && sub == b"CVS" {
            if opts.verbose {
                let _ = writeln!(
                    io::stderr(),
                    "FART: skipping cvs dir {}{}",
                    String::from_utf8_lossy(dir),
                    String::from_utf8_lossy(&sub)
                );
            }
            continue;
        }
        if opts.svn && sub == b".svn" {
            if opts.verbose {
                let _ = writeln!(
                    io::stderr(),
                    "FART: skipping svn dir {}{}",
                    String::from_utf8_lossy(dir),
                    String::from_utf8_lossy(&sub)
                );
            }
            continue;
        }
        if opts.git && sub == b".git" {
            if opts.verbose {
                let _ = writeln!(
                    io::stderr(),
                    "FART: skipping git dir {}{}",
                    String::from_utf8_lossy(dir),
                    String::from_utf8_lossy(&sub)
                );
            }
            continue;
        }

        let mut next_dir = Vec::with_capacity(dir.len() + sub.len() + DIR_SEP.len());
        next_dir.extend_from_slice(dir);
        next_dir.extend_from_slice(&sub);
        next_dir.extend_from_slice(DIR_SEP);

        count += visit_dir_recursive(&next_dir, pattern, opts, callback);
    }

    count
}

/// Creates a unique temporary file in the same directory as `target` so atomic
/// rename always stays on the same filesystem.
fn create_sibling_temp_file(target: &Path) -> io::Result<(PathBuf, File)> {
    let parent = match target.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let pid = std::process::id();

    for _ in 0..1024 {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_path = parent.join(format!(".fart.{pid}.{seq}.tmp"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
        {
            Ok(f) => return Ok((tmp_path, f)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }

    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "unable to allocate unique temporary file",
    ))
}

struct LazyTempFileSink<'a, W: Write> {
    target_path: &'a Path,
    display_name: &'a str,
    count_only: bool,
    quiet: bool,
    line_number: bool,
    last_reported_line: usize,
    out: &'a mut W,
    tmp_path: Option<PathBuf>,
    writer: Option<BufWriter<File>>,
}

impl<'a, W: Write> LazyTempFileSink<'a, W> {
    fn new(
        target_path: &'a Path,
        display_name: &'a str,
        opts: &Options,
        out: &'a mut W,
    ) -> Self {
        Self {
            target_path,
            display_name,
            count_only: opts.count,
            quiet: opts.quiet,
            line_number: opts.line_number,
            last_reported_line: 0,
            out,
            tmp_path: None,
            writer: None,
        }
    }

    fn finish(mut self) -> io::Result<Option<PathBuf>> {
        if let Some(mut w) = self.writer.take() {
            w.flush()?;
            drop(w);
        }
        Ok(self.tmp_path.take())
    }

    fn cleanup(&mut self) {
        self.writer.take();
        if let Some(p) = self.tmp_path.take() {
            let _ = fs::remove_file(p);
        }
    }
}

impl<W: Write> Drop for LazyTempFileSink<'_, W> {
    fn drop(&mut self) {
        self.cleanup();
    }
}

impl<W: Write> ReplaceSink for LazyTempFileSink<'_, W> {
    fn on_first_match(&mut self, prefix_bytes: u64) -> io::Result<()> {
        let (tmp_path, tmp_file) = create_sibling_temp_file(self.target_path)?;
        let mut writer = BufWriter::new(tmp_file);

        if prefix_bytes > 0 {
            let src = File::open(self.target_path)?;
            let mut limited = src.take(prefix_bytes);
            let copied = io::copy(&mut limited, &mut writer)?;
            if copied != prefix_bytes {
                let _ = fs::remove_file(&tmp_path);
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "source file truncated while copying prefix",
                ));
            }
        }

        self.tmp_path = Some(tmp_path);
        self.writer = Some(writer);

        if !self.count_only && !self.quiet {
            writeln!(self.out, "{}", self.display_name)?;
        }

        Ok(())
    }

    fn on_match(
        &mut self,
        line_num: usize,
        _byte_offset: u64,
        _matched: &[u8],
        _replacement: &[u8],
    ) -> io::Result<()> {
        if self.line_number && !self.count_only && !self.quiet && line_num != self.last_reported_line
        {
            writeln!(self.out, "[{line_num:4}]")?;
            self.last_reported_line = line_num;
        }
        Ok(())
    }

    fn write_output(&mut self, data: &[u8]) -> io::Result<()> {
        if let Some(w) = self.writer.as_mut() {
            w.write_all(data)?;
        }
        Ok(())
    }

    fn eager(&self) -> bool {
        false
    }
}

/// Outcome of processing a single file in replace (or preview) mode.
pub struct FileReplaceOutcome {
    pub matched_count: usize,
    pub modified: bool,
}

/// Runs find-and-replace (or preview) on a single file on disk.
pub fn replace_file<W: Write>(
    path: &Path,
    display_name: &str,
    replacer: &Replacer,
    opts: &Options,
    out: &mut W,
) -> FileReplaceOutcome {
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(_) => {
            let _ = out.flush();
            let _ = writeln!(io::stderr(), "Error: unable to open file: {display_name}");
            return FileReplaceOutcome {
                matched_count: 0,
                modified: false,
            };
        }
    };

    let binary = match is_binary_file(&mut file) {
        Ok(b) => b,
        Err(e) => {
            let _ = out.flush();
            let _ = writeln!(io::stderr(), "Error: unable to read file {display_name}: {e}");
            return FileReplaceOutcome {
                matched_count: 0,
                modified: false,
            };
        }
    };

    if !opts.binary && binary {
        if opts.verbose {
            let _ = out.flush();
            let _ = writeln!(io::stderr(), "FART: skipping binary file: {display_name}");
        }
        return FileReplaceOutcome {
            matched_count: 0,
            modified: false,
        };
    }

    if opts.preview {
        let count = match preview_stream(
            &mut file,
            replacer,
            display_name,
            opts.count,
            opts.quiet,
            opts.line_number,
            binary,
            out,
        ) {
            Ok(c) => c,
            Err(e) => {
                let _ = out.flush();
                let _ = writeln!(io::stderr(), "Error: failed reading {display_name}: {e}");
                return FileReplaceOutcome {
                    matched_count: 0,
                    modified: false,
                };
            }
        };

        if count > 0 && opts.count && !opts.quiet {
            let _ = writeln!(out, "{display_name} [{count}]");
        }

        return FileReplaceOutcome {
            matched_count: count,
            modified: false,
        };
    }

    let orig_perms = fs::metadata(path).ok().map(|m| m.permissions());

    let mut sink = LazyTempFileSink::new(path, display_name, opts, out);
    let count = match replace_stream(&mut file, replacer, &mut sink) {
        Ok(c) => c,
        Err(e) => {
            sink.cleanup();
            drop(sink);
            let _ = out.flush();
            let _ = writeln!(
                io::stderr(),
                "Error: unable to process {display_name}: {e}"
            );
            return FileReplaceOutcome {
                matched_count: 0,
                modified: false,
            };
        }
    };

    // Close source file BEFORE renaming/removing on Windows.
    drop(file);

    let tmp_path = match sink.finish() {
        Ok(p) => p,
        Err(e) => {
            let _ = out.flush();
            let _ = writeln!(
                io::stderr(),
                "Error: unable to flush temporary file for {display_name}: {e}"
            );
            return FileReplaceOutcome {
                matched_count: 0,
                modified: false,
            };
        }
    };

    if count == 0 {
        return FileReplaceOutcome {
            matched_count: 0,
            modified: false,
        };
    }

    let Some(tmp_path) = tmp_path else {
        return FileReplaceOutcome {
            matched_count: 0,
            modified: false,
        };
    };

    if opts.count && !opts.quiet {
        let _ = writeln!(out, "{display_name} [{count}]");
    }

    if let Some(perms) = orig_perms {
        let _ = fs::set_permissions(&tmp_path, perms);
    }

    if opts.cvs {
        if opts.verbose {
            let _ = out.flush();
            let _ = writeln!(io::stderr(), "FART: cvs edit {display_name}");
        }
        match Command::new("cvs").arg("edit").arg(path).status() {
            Ok(status) if status.success() => {}
            Ok(status) => {
                let _ = out.flush();
                let _ = writeln!(
                    io::stderr(),
                    "Error: cvs edit failed for {display_name} (exit status: {status})"
                );
                let _ = fs::remove_file(&tmp_path);
                return FileReplaceOutcome {
                    matched_count: 0,
                    modified: false,
                };
            }
            Err(e) => {
                let _ = out.flush();
                let _ = writeln!(io::stderr(), "Error: failed to run cvs edit: {e}");
                let _ = fs::remove_file(&tmp_path);
                return FileReplaceOutcome {
                    matched_count: 0,
                    modified: false,
                };
            }
        }
    }

    if opts.backup {
        let mut backup_os: OsString = path.as_os_str().to_os_string();
        backup_os.push(".bak");
        let backup_path = PathBuf::from(backup_os);

        // Ignore NotFound when removing an older backup (fixes issue #33).
        if let Err(e) = fs::remove_file(&backup_path) {
            if e.kind() != io::ErrorKind::NotFound {
                let _ = out.flush();
                let _ = writeln!(
                    io::stderr(),
                    "Error: could not remove: {}",
                    backup_path.display()
                );
                let _ = fs::remove_file(&tmp_path);
                return FileReplaceOutcome {
                    matched_count: 0,
                    modified: false,
                };
            }
        }

        if let Err(e) = fs::rename(path, &backup_path) {
            let _ = out.flush();
            let _ = writeln!(io::stderr(), "Error: could not backup: {display_name} ({e})");
            let _ = fs::remove_file(&tmp_path);
            return FileReplaceOutcome {
                matched_count: 0,
                modified: false,
            };
        }

        if let Err(e) = fs::rename(&tmp_path, path) {
            let _ = out.flush();
            let _ = writeln!(
                io::stderr(),
                "Error: could not replace {display_name}: {e}"
            );
            // Attempt to restore backup
            let _ = fs::rename(&backup_path, path);
            let _ = fs::remove_file(&tmp_path);
            return FileReplaceOutcome {
                matched_count: 0,
                modified: false,
            };
        }
    } else {
        #[cfg(windows)]
        {
            if let Err(_) = fs::remove_file(path) {
                let _ = out.flush();
                let _ = writeln!(io::stderr(), "Error: file is read only: {display_name}");
                let _ = fs::remove_file(&tmp_path);
                return FileReplaceOutcome {
                    matched_count: 0,
                    modified: false,
                };
            }
        }

        if let Err(e) = fs::rename(&tmp_path, path) {
            let _ = out.flush();
            let _ = writeln!(
                io::stderr(),
                "Error: could not replace {display_name}: {e}"
            );
            let _ = fs::remove_file(&tmp_path);
            return FileReplaceOutcome {
                matched_count: 0,
                modified: false,
            };
        }
    }

    FileReplaceOutcome {
        matched_count: count,
        modified: true,
    }
}
