# FART

![GitHub release](https://img.shields.io/github/v/release/lionello/fart-it)

Find And Replace Text command line utility. Rewritten in Rust (zero external dependencies) with binary-safe, encoding-agnostic streaming using overlapping fixed-size read buffers.

```
Usage: fart [options] -F <find> [-R <replace>] [file|wildcard ...]
   or: fart [options] [--] <wildcard>[,...] [find_string] [replace_string]

Options:
 -h, --help          Show this help message (ignores other options)
 -q, --quiet         Suppress output to stdio / stderr
 -V, --verbose       Show more information
 -F, --find <str>    Find string (all positional args are files/wildcards)
 -R, --replace <str> Replace string (requires -F/--find)
 -r, --recursive     Process sub-folders recursively
 -c, --count         Only show filenames, match counts and totals
 -i, --ignore-case   Case insensitive text comparison
 -v, --invert        Print lines NOT containing the find string
 -n, --line-number   Print line number before each line (1-based)
 -w, --word          Match whole word (uses C syntax, like grep)
 -f, --filename      Find (and replace) filename instead of contents
 -B, --binary        Also search (and replace) in binary files (CAUTION)
 -C, --c-style       Allow C-style extended characters (\xFF\0\t\n\r\\ etc.)
     --cvs           Skip cvs dirs; execute "cvs edit" before changing files
     --svn           Skip svn dirs
     --git           Skip git dirs (default)
     --no-git        Do not skip git dirs
     --remove        Remove all occurences of the find_string
 -a, --adapt         Adapt the case of replace_string to found string
 -b, --backup        Make a backup of each changed file
 -p, --preview       Do not change the files but print the changes
```

## Unix Shell Ergonomics

On Unix shells (bash, zsh, fish), unquoted globs like `*.txt` are expanded before `fart` runs. Use `-F`/`--find` and `-R`/`--replace` so any number of shell-expanded files or directories can be passed directly:

```sh
fart -F foo -R bar *.txt          # replace across shell-expanded files
fart -F foo *.txt                 # search across shell-expanded files
fart -r -F foo -R bar src         # recurse a directory without trailing slash
fart -q -F foo -R bar < in > out  # no file args defaults to stdin/stdout
```

The classic positional syntax (`fart "*.txt" foo bar`) remains fully supported for backwards compatibility.

## Building & Testing

```sh
cargo build --release
cargo test
```

Or with Nix:

```sh
nix-build
```

## Binary & Encoding Support

- All matching, case-folding, C-style escape expansion, and streaming I/O operate on raw byte slices (`&[u8]`) rather than NUL-terminated strings or UTF-8-validated text.
- Streaming search and replacement use fixed-size overlapping read buffers (`64 KiB + overlap`), preserving both pattern overlap (`M - 1` bytes) and whole-word lookbehind/lookahead (`prev_byte` + `M` bytes) across chunk boundaries.
- Non-ASCII text encodings (UTF-8, ISO-8859-1, Windows-1252, Shift-JIS, etc.) are no longer misclassified as binary; arbitrary binary files (including embedded `\0` bytes and UTF-16 byte sequences) are supported with `-B` / `--binary` (and `-C` / `--c-style` for `\xHH`/`\0` byte escapes).
