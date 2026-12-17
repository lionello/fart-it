//! Command-line argument parsing for `fart`.
//!
//! Preserves CLI compatibility with original `fart-it` (v1.99d), while using
//! `OsString` so raw non-UTF-8 byte arguments work cleanly on Unix.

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

    pub wildcard: Option<Vec<u8>>,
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
            wildcard: None,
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
/// Returns `(Options, error_messages)` where `opts.help` is set on invalid args.
pub fn parse_args<I, S>(args: I) -> (Options, Vec<String>)
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    let mut opts = Options::default();
    let mut messages = Vec::new();
    let mut do_options = true;

    for raw in args {
        let os: OsString = raw.into();
        let bytes = os_str_to_bytes(&os);

        #[cfg(windows)]
        if do_options && bytes.starts_with(b"/") && bytes.len() > 1 {
            parse_short_options(&bytes[1..], &mut opts, &mut messages);
            continue;
        }

        // "-" alone is NOT an option (stdin / literal text)
        if do_options && bytes.starts_with(b"-") && bytes.len() > 1 {
            if bytes.starts_with(b"--") {
                if bytes.len() == 2 {
                    do_options = false;
                } else {
                    parse_long_option(&bytes[2..], &mut opts, &mut messages);
                }
            } else {
                parse_short_options(&bytes[1..], &mut opts, &mut messages);
            }
            continue;
        }

        if opts.wildcard.is_none() {
            if opts.verbose {
                messages.push(format!(
                    "FART: wild_card=\"{}\"",
                    String::from_utf8_lossy(&bytes)
                ));
            }
            opts.wildcard = Some(bytes);
            continue;
        }

        if opts.find.is_none() {
            if opts.verbose {
                messages.push(format!(
                    "FART: find_string=\"{}\"",
                    String::from_utf8_lossy(&bytes)
                ));
            }
            opts.find = Some(bytes);
            continue;
        }

        if opts.replace.is_none() {
            if opts.verbose {
                messages.push(format!(
                    "FART: replace_string=\"{}\"",
                    String::from_utf8_lossy(&bytes)
                ));
            }
            opts.replace = Some(bytes);
            continue;
        }

        messages.push(format!(
            "Error: redundant argument \"{}\".",
            String::from_utf8_lossy(&bytes)
        ));
        opts.help = true;
    }

    (opts, messages)
}

fn parse_short_options(flags: &[u8], opts: &mut Options, messages: &mut Vec<String>) {
    for &ch in flags {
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
    }
}

fn parse_long_option(opt: &[u8], opts: &mut Options, messages: &mut Vec<String>) {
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
        "Usage: fart [options] [--] <wildcard>[,...] [find_string] [replace_string]"
    )?;
    writeln!(w)?;
    writeln!(w, "Options:")?;
    writeln!(w, " -h, --help          Show this help message (ignores other options)")?;
    writeln!(w, " -q, --quiet         Suppress output to stdio / stderr")?;
    writeln!(w, " -V, --verbose       Show more information")?;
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
        assert_eq!(opts.wildcard.as_deref(), Some(&b"*.txt"[..]));
        assert_eq!(opts.find.as_deref(), Some(&b"-foo"[..]));
        assert_eq!(opts.replace.as_deref(), Some(&b"-bar"[..]));
    }

    #[test]
    fn stdin_dash_is_wildcard() {
        let (opts, msgs) = parse_args(["-i", "-", "foo", "bar"]);
        assert!(msgs.is_empty());
        assert!(opts.ignore_case);
        assert_eq!(opts.wildcard.as_deref(), Some(&b"-"[..]));
        assert_eq!(opts.find.as_deref(), Some(&b"foo"[..]));
        assert_eq!(opts.replace.as_deref(), Some(&b"bar"[..]));
    }
}
