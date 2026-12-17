//! Command-line argument parsing for `fart`.
//!
//! Preserves CLI compatibility with original `fart-it` (v1.99d) while adding
//! explicit `-F/--find` and `-R/--replace` flags so Unix shell-expanded globs
//! (`fart -F foo -R bar *.txt`) work naturally without quoting or ambiguity.

use std::ffi::{OsStr, OsString};
use std::io::{self, Write};

pub const VERSION: &str = "v2.0.0";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    pub help: bool,
    pub quiet: bool,
    pub verbose: bool,
    pub recursive: bool,
    pub count: bool,
    pub ignore_case: bool,
    pub invert: bool,
    pub line_number: bool,
    pub whole_word: bool,
    pub filename: bool,
    pub binary: bool,
    pub c_style: bool,
    pub cvs: bool,
    pub svn: bool,
    pub git: bool,
    pub remove: bool,
    pub adapt_case: bool,
    pub backup: bool,
    pub preview: bool,

    /// File paths / wildcards to process (1 or more; `b"-"` means stdin).
    pub targets: Vec<Vec<u8>>,
    pub find: Option<Vec<u8>>,
    pub replace: Option<Vec<u8>>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            help: false,
            quiet: false,
            verbose: false,
            recursive: false,
            count: false,
            ignore_case: false,
            invert: false,
            line_number: false,
            whole_word: false,
            filename: false,
            binary: false,
            c_style: false,
            cvs: false,
            svn: false,
            git: true, // default matches original fart-it
            remove: false,
            adapt_case: false,
            backup: false,
            preview: false,
            targets: Vec::new(),
            find: None,
            replace: None,
        }
    }
}

/// Converts an `OsStr` to raw bytes without failing on non-UTF-8 Unix paths/args.
pub fn os_str_to_bytes(s: &OsStr) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        s.as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        s.to_string_lossy().into_owned().into_bytes()
    }
}

/// Converts raw bytes back to `OsString` (lossless on Unix).
pub fn bytes_to_os_string(bytes: &[u8]) -> OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        OsStr::from_bytes(bytes).to_os_string()
    }
    #[cfg(not(unix))]
    {
        OsString::from(String::from_utf8_lossy(bytes).into_owned())
    }
}

/// Parses CLI arguments (excluding `argv[0]`).
/// Returns `(Options, messages)` where `opts.help` is set on invalid args.
pub fn parse_args<I, S>(args: I) -> (Options, Vec<String>)
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    let mut opts = Options::default();
    let mut messages = Vec::new();
    let mut do_options = true;

    let mut explicit_find: Option<Vec<u8>> = None;
    let mut explicit_replace: Option<Vec<u8>> = None;
    let mut positionals: Vec<Vec<u8>> = Vec::new();

    let raw_args: Vec<Vec<u8>> = args
        .into_iter()
        .map(|s| os_str_to_bytes(&s.into()))
        .collect();

    let mut i = 0;
    while i < raw_args.len() {
        let bytes = &raw_args[i];

        #[cfg(windows)]
        if do_options && bytes.starts_with(b"/") && bytes.len() > 1 {
            parse_short_options(
                &bytes[1..],
                &raw_args,
                &mut i,
                &mut opts,
                &mut explicit_find,
                &mut explicit_replace,
                &mut messages,
            );
            i += 1;
            continue;
        }

        // "-" alone is NOT an option (stdin / literal text)
        if do_options && bytes.starts_with(b"-") && bytes.len() > 1 {
            if bytes.starts_with(b"--") {
                if bytes.len() == 2 {
                    do_options = false;
                } else {
                    parse_long_option(
                        &bytes[2..],
                        &raw_args,
                        &mut i,
                        &mut opts,
                        &mut explicit_find,
                        &mut explicit_replace,
                        &mut messages,
                    );
                }
            } else {
                parse_short_options(
                    &bytes[1..],
                    &raw_args,
                    &mut i,
                    &mut opts,
                    &mut explicit_find,
                    &mut explicit_replace,
                    &mut messages,
                );
            }
            i += 1;
            continue;
        }

        positionals.push(bytes.clone());
        i += 1;
    }

    if explicit_replace.is_some() && explicit_find.is_none() {
        messages.push("Error: option -R/--replace requires -F/--find".to_string());
        opts.help = true;
        return (opts, messages);
    }

    if let Some(find_bytes) = explicit_find {
        // Explicit flag mode: EVERY positional argument is a file/wildcard target.
        // If no targets are specified, default to stdin ("-").
        if opts.verbose {
            messages.push(format!(
                "FART: find_string=\"{}\"",
                String::from_utf8_lossy(&find_bytes)
            ));
        }
        opts.find = Some(find_bytes);

        if let Some(rep_bytes) = explicit_replace {
            if opts.verbose {
                messages.push(format!(
                    "FART: replace_string=\"{}\"",
                    String::from_utf8_lossy(&rep_bytes)
                ));
            }
            opts.replace = Some(rep_bytes);
        }

        if positionals.is_empty() {
            opts.targets.push(b"-".to_vec());
        } else {
            if opts.verbose {
                for t in &positionals {
                    messages.push(format!(
                        "FART: wild_card=\"{}\"",
                        String::from_utf8_lossy(t)
                    ));
                }
            }
            opts.targets = positionals;
        }
        return (opts, messages);
    }

    // Legacy positional mode: <wildcard>[,...] [find_string] [replace_string]
    let max_pos = if opts.remove { 2 } else { 3 };
    if positionals.len() > max_pos {
        if opts.remove {
            messages.push(
                "Error: too many positional arguments for --remove (did your shell expand a wildcard?).\n\
                 Hint: use explicit flags: fart --remove -F <find> <files...>\n   \
                 or quote the wildcard: fart --remove \"*.txt\" <find>"
                    .to_string(),
            );
        } else {
            messages.push(
                "Error: too many positional arguments (did your shell expand a wildcard?).\n\
                 Hint: use explicit flags: fart -F <find> [-R <replace>] <files...>\n   \
                 or quote the wildcard: fart \"*.txt\" <find> [replace]"
                    .to_string(),
            );
        }
        opts.help = true;
        return (opts, messages);
    }

    let mut iter = positionals.into_iter();
    if let Some(wc) = iter.next() {
        if opts.verbose {
            messages.push(format!("FART: wild_card=\"{}\"", String::from_utf8_lossy(&wc)));
        }
        opts.targets.push(wc);
    }
    if let Some(find_bytes) = iter.next() {
        if opts.verbose {
            messages.push(format!(
                "FART: find_string=\"{}\"",
                String::from_utf8_lossy(&find_bytes)
            ));
        }
        opts.find = Some(find_bytes);
    }
    if let Some(rep_bytes) = iter.next() {
        if opts.verbose {
            messages.push(format!(
                "FART: replace_string=\"{}\"",
                String::from_utf8_lossy(&rep_bytes)
            ));
        }
        opts.replace = Some(rep_bytes);
    }

    (opts, messages)
}

fn parse_short_options(
    flags: &[u8],
    raw_args: &[Vec<u8>],
    arg_idx: &mut usize,
    opts: &mut Options,
    explicit_find: &mut Option<Vec<u8>>,
    explicit_replace: &mut Option<Vec<u8>>,
    messages: &mut Vec<String>,
) {
    let mut k = 0;
    while k < flags.len() {
        let ch = flags[k];
        match ch {
            b'F' | b'R' => {
                let flag_name = if ch == b'F' { "-F/--find" } else { "-R/--replace" };
                let val = if k + 1 < flags.len() {
                    flags[k + 1..].to_vec()
                } else if *arg_idx + 1 < raw_args.len() {
                    *arg_idx += 1;
                    raw_args[*arg_idx].clone()
                } else {
                    messages.push(format!("Error: option {flag_name} requires a value"));
                    opts.help = true;
                    return;
                };

                let slot = if ch == b'F' {
                    &mut *explicit_find
                } else {
                    &mut *explicit_replace
                };
                if slot.is_some() {
                    messages.push(format!("Error: option {flag_name} specified more than once"));
                    opts.help = true;
                } else {
                    *slot = Some(val);
                    if opts.verbose {
                        messages.push(format!(
                            "FART: --{}",
                            if ch == b'F' { "find" } else { "replace" }
                        ));
                    }
                }
                return; // value consumed the rest of this short-option token
            }
            _ => {}
        }

        let long_name = match ch {
            b'h' => {
                opts.help = true;
                Some("help")
            }
            b'q' => {
                opts.quiet = true;
                Some("quiet")
            }
            b'V' => {
                opts.verbose = true;
                Some("verbose")
            }
            b'r' => {
                opts.recursive = true;
                Some("recursive")
            }
            #[cfg(windows)]
            b's' => {
                opts.recursive = true;
                Some("subdir")
            }
            b'c' => {
                opts.count = true;
                Some("count")
            }
            b'i' => {
                opts.ignore_case = true;
                Some("ignore-case")
            }
            b'v' => {
                opts.invert = true;
                Some("invert")
            }
            b'n' => {
                opts.line_number = true;
                Some("line-number")
            }
            b'w' => {
                opts.whole_word = true;
                Some("word")
            }
            b'f' => {
                opts.filename = true;
                Some("filename")
            }
            b'B' => {
                opts.binary = true;
                Some("binary")
            }
            b'C' => {
                opts.c_style = true;
                Some("c-style")
            }
            b'a' => {
                opts.adapt_case = true;
                Some("adapt")
            }
            b'b' => {
                opts.backup = true;
                Some("backup")
            }
            b'p' => {
                opts.preview = true;
                Some("preview")
            }
            b'?' => {
                opts.help = true;
                None
            }
            _ => {
                messages.push(format!("Error: invalid option -{}", ch as char));
                opts.help = true;
                None
            }
        };

        if let Some(name) = long_name {
            if opts.verbose {
                messages.push(format!("FART: --{name}"));
            }
        }
        k += 1;
    }
}

fn parse_long_option(
    opt: &[u8],
    raw_args: &[Vec<u8>],
    arg_idx: &mut usize,
    opts: &mut Options,
    explicit_find: &mut Option<Vec<u8>>,
    explicit_replace: &mut Option<Vec<u8>>,
    messages: &mut Vec<String>,
) {
    // Handle `--find=VALUE` / `--find VALUE` and `--replace=VALUE` / `--replace VALUE`
    let (name, inline_val) = match opt.iter().position(|&b| b == b'=') {
        Some(eq) => (&opt[..eq], Some(&opt[eq + 1..])),
        None => (opt, None),
    };

    if name == b"find" || name == b"replace" {
        let is_find = name == b"find";
        let flag_name = if is_find { "-F/--find" } else { "-R/--replace" };
        let val = if let Some(v) = inline_val {
            v.to_vec()
        } else if *arg_idx + 1 < raw_args.len() {
            *arg_idx += 1;
            raw_args[*arg_idx].clone()
        } else {
            messages.push(format!("Error: option {flag_name} requires a value"));
            opts.help = true;
            return;
        };

        let slot = if is_find {
            explicit_find
        } else {
            explicit_replace
        };
        if slot.is_some() {
            messages.push(format!("Error: option {flag_name} specified more than once"));
            opts.help = true;
        } else {
            *slot = Some(val);
            if opts.verbose {
                messages.push(format!("FART: --{}", String::from_utf8_lossy(name)));
            }
        }
        return;
    }

    if inline_val.is_some() {
        messages.push(format!(
            "Error: option --{} does not take a value",
            String::from_utf8_lossy(name)
        ));
        opts.help = true;
        return;
    }

    let matched = match opt {
        b"help" => {
            opts.help = true;
            Some("help")
        }
        b"quiet" => {
            opts.quiet = true;
            Some("quiet")
        }
        b"verbose" => {
            opts.verbose = true;
            Some("verbose")
        }
        b"recursive" => {
            opts.recursive = true;
            Some("recursive")
        }
        #[cfg(windows)]
        b"subdir" => {
            opts.recursive = true;
            Some("subdir")
        }
        b"count" => {
            opts.count = true;
            Some("count")
        }
        b"ignore-case" => {
            opts.ignore_case = true;
            Some("ignore-case")
        }
        b"invert" => {
            opts.invert = true;
            Some("invert")
        }
        b"line-number" => {
            opts.line_number = true;
            Some("line-number")
        }
        b"word" => {
            opts.whole_word = true;
            Some("word")
        }
        b"filename" => {
            opts.filename = true;
            Some("filename")
        }
        b"binary" => {
            opts.binary = true;
            Some("binary")
        }
        b"c-style" => {
            opts.c_style = true;
            Some("c-style")
        }
        b"cvs" => {
            opts.cvs = true;
            Some("cvs")
        }
        b"svn" => {
            opts.svn = true;
            Some("svn")
        }
        b"git" => {
            opts.git = true;
            Some("git")
        }
        b"no-git" => {
            opts.git = false;
            Some("no-git")
        }
        b"remove" => {
            opts.remove = true;
            Some("remove")
        }
        b"adapt" => {
            opts.adapt_case = true;
            Some("adapt")
        }
        b"backup" => {
            opts.backup = true;
            Some("backup")
        }
        b"preview" => {
            opts.preview = true;
            Some("preview")
        }
        _ => {
            messages.push(format!(
                "Error: invalid option --{}",
                String::from_utf8_lossy(opt)
            ));
            opts.help = true;
            None
        }
    };

    if let Some(name) = matched {
        if opts.verbose {
            messages.push(format!("FART: --{name}"));
        }
    }
}

pub fn print_usage<W: Write>(mut w: W) -> io::Result<()> {
    writeln!(w)?;
    writeln!(
        w,
        "Find And Replace Text  {VERSION:<30} by Lionello Lunesu"
    )?;
    writeln!(w)?;
    writeln!(
        w,
        "Usage: fart [options] -F <find> [-R <replace>] [file|wildcard ...]"
    )?;
    writeln!(
        w,
        "   or: fart [options] [--] <wildcard>[,...] [find_string] [replace_string]"
    )?;
    writeln!(w)?;
    writeln!(w, "Options:")?;
    writeln!(w, " -h, --help          Show this help message (ignores other options)")?;
    writeln!(w, " -q, --quiet         Suppress output to stdio / stderr")?;
    writeln!(w, " -V, --verbose       Show more information")?;
    writeln!(w, " -F, --find <str>    Find string (all positional args are files/wildcards)")?;
    writeln!(w, " -R, --replace <str> Replace string (requires -F/--find)")?;
    writeln!(w, " -r, --recursive     Process sub-folders recursively")?;
    writeln!(w, " -c, --count         Only show filenames, match counts and totals")?;
    writeln!(w, " -i, --ignore-case   Case insensitive text comparison")?;
    writeln!(w, " -v, --invert        Print lines NOT containing the find string")?;
    writeln!(w, " -n, --line-number   Print line number before each line (1-based)")?;
    writeln!(w, " -w, --word          Match whole word (uses C syntax, like grep)")?;
    writeln!(w, " -f, --filename      Find (and replace) filename instead of contents")?;
    writeln!(w, " -B, --binary        Also search (and replace) in binary files (CAUTION)")?;
    writeln!(w, " -C, --c-style       Allow C-style extended characters (\\xFF\\0\\t\\n\\r\\\\ etc.)")?;
    writeln!(w, "     --cvs           Skip cvs dirs; execute \"cvs edit\" before changing files")?;
    writeln!(w, "     --svn           Skip svn dirs")?;
    writeln!(w, "     --git           Skip git dirs (default)")?;
    writeln!(w, "     --no-git        Do not skip git dirs")?;
    writeln!(w, "     --remove        Remove all occurences of the find_string")?;
    writeln!(w, " -a, --adapt         Adapt the case of replace_string to found string")?;
    writeln!(w, " -b, --backup        Make a backup of each changed file")?;
    writeln!(w, " -p, --preview       Do not change the files but print the changes")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bundled_and_double_dash() {
        let (opts, msgs) = parse_args(["-riB", "--", "*.txt", "-foo", "-bar"]);
        assert!(msgs.is_empty());
        assert!(!opts.help);
        assert!(opts.recursive);
        assert!(opts.ignore_case);
        assert!(opts.binary);
        assert_eq!(opts.targets, vec![b"*.txt".to_vec()]);
        assert_eq!(opts.find.as_deref(), Some(&b"-foo"[..]));
        assert_eq!(opts.replace.as_deref(), Some(&b"-bar"[..]));
    }

    #[test]
    fn stdin_dash_is_target() {
        let (opts, msgs) = parse_args(["-i", "-", "foo", "bar"]);
        assert!(msgs.is_empty());
        assert!(opts.ignore_case);
        assert_eq!(opts.targets, vec![b"-".to_vec()]);
        assert_eq!(opts.find.as_deref(), Some(&b"foo"[..]));
        assert_eq!(opts.replace.as_deref(), Some(&b"bar"[..]));
    }

    #[test]
    fn explicit_find_and_replace_flags_accept_shell_expanded_files() {
        let (opts, msgs) = parse_args(["-iF", "-foo", "-R", "-bar", "a.txt", "b.txt", "c.txt"]);
        assert!(msgs.is_empty());
        assert!(!opts.help);
        assert!(opts.ignore_case);
        assert_eq!(opts.find.as_deref(), Some(&b"-foo"[..]));
        assert_eq!(opts.replace.as_deref(), Some(&b"-bar"[..]));
        assert_eq!(
            opts.targets,
            vec![b"a.txt".to_vec(), b"b.txt".to_vec(), b"c.txt".to_vec()]
        );

        // Inline syntax + defaults to stdin when no files passed
        let (opts2, msgs2) = parse_args(["--find=foo", "--replace=bar"]);
        assert!(msgs2.is_empty());
        assert!(!opts2.help);
        assert_eq!(opts2.find.as_deref(), Some(&b"foo"[..]));
        assert_eq!(opts2.replace.as_deref(), Some(&b"bar"[..]));
        assert_eq!(opts2.targets, vec![b"-".to_vec()]);
    }

    #[test]
    fn explicit_replace_without_find_is_error() {
        let (opts, msgs) = parse_args(["-R", "bar", "a.txt"]);
        assert!(opts.help);
        assert!(msgs.iter().any(|m| m.contains("requires -F/--find")));
    }

    #[test]
    fn shell_expanded_legacy_mode_shows_helpful_hint() {
        let (opts, msgs) = parse_args(["a.txt", "b.txt", "c.txt", "foo", "bar"]);
        assert!(opts.help);
        assert!(msgs.iter().any(|m| m.contains("shell expand a wildcard")));
        assert!(msgs.iter().any(|m| m.contains("fart -F <find>")));

        let (opts_rm, msgs_rm) = parse_args(["--remove", "a.txt", "b.txt", "foo"]);
        assert!(opts_rm.help);
        assert!(msgs_rm.iter().any(|m| m.contains("--remove -F <find>")));
    }
}
