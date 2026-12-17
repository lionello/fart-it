//! FART — Find And Replace Text command-line utility.
//!
//! Rust rewrite of https://github.com/lionello/fart-it/ with full binary-safe,
//! encoding-agnostic streaming using overlapping fixed-size read buffers.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::PathBuf;
use std::process;

use fart::cli::{bytes_to_os_string, parse_args, print_usage, Options};
use fart::cstyle::expand_cstyle;
use fart::fs_walk::{for_all_targets, replace_file, FileEntry};
use fart::matcher::{Matcher, Replacer};
use fart::stream::{
    grep_stream, is_binary_file, replace_stream, EagerSink, GrepOutputConfig,
};

fn main() {
    let code = run();
    process::exit(code);
}

fn run() -> i32 {
    let (opts, parse_messages) = parse_args(std::env::args_os().skip(1));
    for msg in &parse_messages {
        let _ = writeln!(io::stderr(), "{msg}");
    }

    let stdout = io::stdout();
    let mut out = stdout.lock();

    if opts.help || opts.targets.is_empty() {
        let _ = print_usage(&mut out);
        return -1;
    }

    // FIND mode: no find_string given — list matching files.
    if opts.find.is_none() {
        let file_count = for_all_targets(&opts.targets, &opts, &mut |entry: &FileEntry| {
            let _ = writeln!(out, "{}", entry.display_path());
            1
        });
        if !opts.quiet {
            let _ = writeln!(out, "Found {file_count} file(s).");
        }
        return clamp_exit_code(file_count);
    }

    if opts.count && opts.line_number {
        let _ = out.flush();
        let _ = writeln!(
            io::stderr(),
            "Warning: conflicting options: --line-number, --count"
        );
    }

    // Expand C-style escapes if requested.
    let raw_find = opts.find.as_deref().unwrap();
    let find = if opts.c_style {
        let (expanded, warnings) = expand_cstyle(raw_find);
        for w in warnings {
            let _ = out.flush();
            let _ = writeln!(io::stderr(), "{w}");
        }
        if opts.verbose {
            let _ = out.flush();
            let _ = writeln!(io::stderr(), "FART: actual find_length={}", expanded.len());
        }
        expanded
    } else {
        raw_find.to_vec()
    };

    if find.is_empty() {
        let _ = out.flush();
        let _ = writeln!(io::stderr(), "Error: find_string cannot be empty");
        return -1;
    }

    let mut replace: Option<Vec<u8>> = opts.replace.as_deref().map(|raw_rep| {
        if opts.c_style {
            let (expanded, warnings) = expand_cstyle(raw_rep);
            for w in warnings {
                let _ = out.flush();
                let _ = writeln!(io::stderr(), "{w}");
            }
            if opts.verbose {
                let _ = out.flush();
                let _ = writeln!(
                    io::stderr(),
                    "FART: actual replace_length={}",
                    expanded.len()
                );
            }
            expanded
        } else {
            raw_rep.to_vec()
        }
    });

    if opts.remove {
        if replace.is_some() {
            let _ = out.flush();
            let _ = writeln!(
                io::stderr(),
                "Error: option --remove conflicts with replace_string"
            );
            return -4;
        }
        replace = Some(Vec::new());
    }

    let mut grep_mode = replace.is_none();

    if let Some(ref rep) = replace {
        if !opts.ignore_case && !opts.adapt_case && find == *rep {
            let _ = out.flush();
            let _ = writeln!(io::stderr(), "Warning: strings are identical.");
            grep_mode = true;
        }
    }

    if grep_mode {
        return run_grep(&opts, &find, &mut out);
    }

    let rep = replace.unwrap();
    run_replace(&opts, &find, &rep, &mut out)
}

fn is_stdin_targets(targets: &[Vec<u8>]) -> bool {
    targets.len() == 1 && targets[0] == b"-"
}

fn run_grep<W: Write>(opts: &Options, find: &[u8], out: &mut W) -> i32 {
    let matcher = Matcher::new(find, opts.ignore_case, opts.whole_word);

    // Stdin mode
    if is_stdin_targets(&opts.targets) {
        let count = if opts.filename {
            0
        } else {
            let stdin = io::stdin();
            let mut lock = stdin.lock();
            let cfg = GrepOutputConfig {
                invert: opts.invert,
                count_only: opts.count,
                quiet: opts.quiet,
                line_number: opts.line_number,
                is_binary: opts.binary,
            };
            match grep_stream(&mut lock, &matcher, None, cfg, out) {
                Ok(c) => c,
                Err(e) => {
                    let _ = out.flush();
                    let _ = writeln!(io::stderr(), "Error: failed reading stdin: {e}");
                    return -1;
                }
            }
        };
        if !opts.quiet {
            let _ = writeln!(out, "Found {count} occurence(s).");
        }
        return clamp_exit_code(count);
    }

    let mut total_finds = 0usize;
    let mut total_files = 0usize;

    for_all_targets(&opts.targets, opts, &mut |entry: &FileEntry| {
        let display = entry.display_path();
        if opts.filename {
            let mut count = matcher.count_in_slice(&entry.name_bytes);
            if opts.invert {
                count = usize::from(count == 0);
            }
            if count > 0 {
                total_finds += count;
                total_files += 1;
                let _ = writeln!(out, "{display}");
            }
            return 1;
        }

        let path = entry.full_path();
        let mut file = match File::open(&path) {
            Ok(f) => f,
            Err(_) => {
                let _ = out.flush();
                let _ = writeln!(io::stderr(), "Error: unable to open file: {display}");
                return 1;
            }
        };

        let binary = match is_binary_file(&mut file) {
            Ok(b) => b,
            Err(e) => {
                let _ = out.flush();
                let _ = writeln!(io::stderr(), "Error: unable to read file {display}: {e}");
                return 1;
            }
        };

        if !opts.binary && binary {
            if opts.verbose {
                let _ = out.flush();
                let _ = writeln!(io::stderr(), "FART: skipping binary file: {display}");
            }
            return 1;
        }

        let cfg = GrepOutputConfig {
            invert: opts.invert,
            count_only: opts.count,
            quiet: opts.quiet,
            line_number: opts.line_number,
            is_binary: binary,
        };

        match grep_stream(&mut file, &matcher, Some(&display), cfg, out) {
            Ok(file_finds) => {
                if file_finds > 0 {
                    total_files += 1;
                    total_finds += file_finds;
                    if opts.count {
                        if opts.quiet {
                            let _ = writeln!(out, "{display}");
                        } else {
                            let _ = writeln!(out, "{display} [{file_finds}]");
                        }
                    }
                }
            }
            Err(e) => {
                let _ = out.flush();
                let _ = writeln!(io::stderr(), "Error: failed reading {display}: {e}");
            }
        }
        1
    });

    if !opts.quiet {
        let _ = writeln!(
            out,
            "Found {total_finds} occurence(s) in {total_files} file(s)."
        );
    }

    clamp_exit_code(total_finds)
}

fn run_replace<W: Write>(
    opts: &Options,
    find: &[u8],
    replace: &[u8],
    out: &mut W,
) -> i32 {
    let replacer = Replacer::new(
        find,
        replace,
        opts.ignore_case,
        opts.whole_word,
        opts.adapt_case,
    );

    if opts.verbose && opts.adapt_case && !opts.ignore_case {
        let _ = out.flush();
        let _ = writeln!(
            io::stderr(),
            "FART: actual replace_string=\"{}\"",
            String::from_utf8_lossy(replacer.effective_replace())
        );
    }

    // Stdin -> stdout streaming replace
    if is_stdin_targets(&opts.targets) {
        let count = if opts.filename {
            0
        } else {
            let stdin = io::stdin();
            let mut lock = stdin.lock();
            let mut sink = EagerSink::new(&mut *out);
            match replace_stream(&mut lock, &replacer, &mut sink) {
                Ok(c) => c,
                Err(e) => {
                    let _ = out.flush();
                    let _ = writeln!(io::stderr(), "Error: failed processing stdin: {e}");
                    return -1;
                }
            }
        };
        if !opts.quiet {
            let _ = writeln!(out, "Replaced {count} occurence(s).");
        }
        return clamp_exit_code(count);
    }

    if (opts.cvs || opts.svn) && opts.filename {
        let _ = out.flush();
        let _ = writeln!(
            io::stderr(),
            "Error: renaming version controlled files would destroy their history"
        );
        return -3;
    }

    if opts.binary && !opts.preview {
        if !opts.backup {
            let _ = out.flush();
            let _ = writeln!(io::stderr(), "Error: too dangerous; must specify --backup");
            return -2;
        }
        let _ = out.flush();
        let _ = writeln!(io::stderr(), "Warning: fart may corrupt binary files");
    }

    let mut total_finds = 0usize;
    let mut preview_finds = 0usize;
    let mut total_files = 0usize;

    for_all_targets(&opts.targets, opts, &mut |entry: &FileEntry| {
        let display = entry.display_path();
        if opts.filename {
            let (new_name, count) = replacer.replace_in_slice(&entry.name_bytes);
            if count > 0 {
                total_files += 1;
                let old_path = entry.full_path();
                let mut new_full_bytes =
                    Vec::with_capacity(entry.dir_bytes.len() + new_name.len());
                new_full_bytes.extend_from_slice(&entry.dir_bytes);
                new_full_bytes.extend_from_slice(&new_name);
                let new_path = PathBuf::from(bytes_to_os_string(&new_full_bytes));
                let new_name_display = String::from_utf8_lossy(&new_name);

                if opts.preview {
                    preview_finds += count;
                    let _ = writeln!(out, "{display} => {new_name_display}");
                } else if fs::rename(&old_path, &new_path).is_ok() {
                    total_finds += count;
                    let _ = writeln!(out, "{display} => {new_name_display}");
                } else {
                    let _ = out.flush();
                    let _ = writeln!(
                        io::stderr(),
                        "Error: could not rename {display} to {new_name_display}"
                    );
                }
            }
            return 1;
        }

        let path = entry.full_path();
        let outcome = replace_file(&path, &display, &replacer, opts, out);
        if outcome.matched_count > 0 {
            total_files += 1;
            if outcome.modified {
                total_finds += outcome.matched_count;
            } else if opts.preview {
                preview_finds += outcome.matched_count;
            }
        }
        1
    });

    if !opts.quiet {
        if opts.preview {
            let _ = writeln!(
                out,
                "Preview: {preview_finds} occurence(s) in {total_files} file(s) would be replaced."
            );
        } else {
            let _ = writeln!(
                out,
                "Replaced {total_finds} occurence(s) in {total_files} file(s)."
            );
        }
    }

    clamp_exit_code(total_finds)
}

#[inline]
fn clamp_exit_code(count: usize) -> i32 {
    count.min(i32::MAX as usize) as i32
}
