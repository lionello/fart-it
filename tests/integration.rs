use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fart_bin() -> &'static str {
    env!("CARGO_BIN_EXE_fart")
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let id = TEST_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("fart_it_{label}_{pid}_{id}"));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp test dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn run_fart(dir: &Path, args: &[&str]) -> Output {
    Command::new(fart_bin())
        .current_dir(dir)
        .args(args)
        .output()
        .expect("spawn fart")
}

fn run_fart_stdin(dir: &Path, args: &[&str], stdin_bytes: &[u8]) -> Output {
    let mut child = Command::new(fart_bin())
        .current_dir(dir)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn fart");

    let mut stdin = child.stdin.take().unwrap();
    let owned = stdin_bytes.to_vec();
    let writer = std::thread::spawn(move || {
        stdin.write_all(&owned).expect("write stdin");
    });

    let output = child.wait_with_output().expect("wait fart");
    writer.join().expect("join stdin writer");
    output
}

#[test]
fn find_mode_and_comma_wildcards_and_vcs_skip() {
    let tmp = TempDir::new("find_mode");
    fs::write(tmp.path().join("a.txt"), "hello").unwrap();
    fs::write(tmp.path().join("b.log"), "world").unwrap();
    fs::create_dir_all(tmp.path().join("sub")).unwrap();
    fs::write(tmp.path().join("sub/c.txt"), "nested").unwrap();
    fs::create_dir_all(tmp.path().join(".git")).unwrap();
    fs::write(tmp.path().join(".git/ignored.txt"), "git").unwrap();
    fs::create_dir_all(tmp.path().join(".svn")).unwrap();
    fs::write(tmp.path().join(".svn/svn.txt"), "svn").unwrap();

    // Non-recursive comma wildcards
    let out = run_fart(tmp.path(), &["*.txt,*.log"]);
    assert_eq!(out.status.code(), Some(2));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("a.txt"));
    assert!(stdout.contains("b.log"));
    assert!(stdout.contains("Found 2 file(s)."));

    // Recursive skips .git by default, includes .svn unless --svn
    let out = run_fart(tmp.path(), &["-r", "--svn", "*.txt"]);
    assert_eq!(out.status.code(), Some(2));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("a.txt"));
    assert!(stdout.contains("c.txt"));
    assert!(!stdout.contains("ignored.txt"));
    assert!(!stdout.contains("svn.txt"));

    // --no-git searches inside .git too
    let out = run_fart(tmp.path(), &["-r", "--no-git", "--svn", "*.txt"]);
    assert_eq!(out.status.code(), Some(3));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("ignored.txt"));
}

#[test]
fn binary_replace_with_nuls_and_64kib_boundary_straddle() {
    // Directly tests:
    // 1. Issue #15 (replacing string inside a binary DLL-like file with NUL bytes)
    // 2. Exact 64 KiB (65536) fixed read-buffer boundary straddling!
    // 3. Issue #33 (-b backup creating .bak when no prior .bak exists)
    let tmp = TempDir::new("binary_64k");
    let bin_path = tmp.path().join("Foobar.8bf");

    let needle = b"foobar.dll";
    let replacement = b"Foobar.8bf";

    let mut data = vec![0x00u8; 65536 - 4]; // put needle straddling 65536 boundary!
    data[0..4].copy_from_slice(b"MZ\x90\x00");
    data.extend_from_slice(needle); // spans bytes 65532..65542 across 65536!
    data.extend_from_slice(&[0x00, 0xFF, 0xFE, 0x00, 0x01]);
    data.extend_from_slice(needle); // second hit after NUL + high bytes
    data.extend_from_slice(&vec![0x00u8; 65536]); // another chunk
    data.extend_from_slice(needle); // third hit at end

    fs::write(&bin_path, &data).unwrap();

    // Without --backup, binary replace must fail with exit code -2 (254 on Unix)
    let fail = run_fart(tmp.path(), &["-B", "Foobar.8bf", "foobar.dll", "Foobar.8bf"]);
    assert!(!fail.status.success());
    let stderr = String::from_utf8_lossy(&fail.stderr);
    assert!(stderr.contains("must specify --backup"));
    assert_eq!(fs::read(&bin_path).unwrap(), data);

    // With -B -b, binary replace must succeed, create .bak, and replace all 3 occurrences
    let ok = run_fart(
        tmp.path(),
        &["-B", "-b", "--", "Foobar.8bf", "foobar.dll", "Foobar.8bf"],
    );
    assert_eq!(ok.status.code(), Some(3));

    let bak = fs::read(tmp.path().join("Foobar.8bf.bak")).unwrap();
    assert_eq!(bak, data, "backup must match original byte-for-byte");

    let updated = fs::read(&bin_path).unwrap();
    assert_eq!(updated.len(), data.len());
    assert_eq!(&updated[65532..65542], replacement);
    assert!(!updated.windows(needle.len()).any(|w| w == needle));

    // Re-running -B -b when .bak ALREADY exists must also work cleanly!
    let ok2 = run_fart(
        tmp.path(),
        &["-B", "-b", "--", "Foobar.8bf", "Foobar.8bf", "X.8bf"],
    );
    assert_eq!(ok2.status.code(), Some(3));
    let updated2 = fs::read(&bin_path).unwrap();
    assert_eq!(updated2.len(), data.len() - 3 * (replacement.len() - 5));
}

#[test]
fn binary_whole_word_across_64kib_boundary() {
    // Put a match ENDING right at byte 65536:
    // Case 1: byte 65536 is 'x' (word char) -> MUST NOT match with -w!
    // Case 2: byte 65536 is 0x00 (non-word char) -> MUST match with -w!
    let tmp = TempDir::new("binary_ww_64k");

    let mut data1 = vec![0x00u8; 65536 - 3];
    data1.extend_from_slice(b"foo"); // ends right at 65536
    data1.push(b'x'); // word char in next chunk -> invalidates whole-word match!
    data1.extend_from_slice(&[0x00; 10]);
    fs::write(tmp.path().join("case1.bin"), &data1).unwrap();

    let mut data2 = vec![0x00u8; 65536 - 3];
    data2.extend_from_slice(b"foo"); // ends right at 65536
    data2.push(0x00); // non-word char in next chunk -> valid whole-word match!
    data2.extend_from_slice(&[0x00; 10]);
    fs::write(tmp.path().join("case2.bin"), &data2).unwrap();

    let out = run_fart(tmp.path(), &["-B", "-b", "-w", "*.bin", "foo", "BAR"]);
    assert_eq!(out.status.code(), Some(1));

    // case1.bin must be untouched (no .bak created because 0 replacements!)
    assert_eq!(fs::read(tmp.path().join("case1.bin")).unwrap(), data1);
    assert!(!tmp.path().join("case1.bin.bak").exists());

    // case2.bin must be replaced at 65533..65536
    let c2 = fs::read(tmp.path().join("case2.bin")).unwrap();
    assert_eq!(&c2[65533..65536], b"BAR");
    assert_eq!(c2[65536], 0x00);
    assert!(tmp.path().join("case2.bin.bak").exists());
}

#[test]
fn cstyle_nul_and_utf16_and_multiline_binary_replace() {
    let tmp = TempDir::new("cstyle_utf16");

    // UTF-16LE file containing "Hi" (\xFF\xFE H \0 i \0 ! \0)
    let utf16_data = b"\xFF\xFEH\x00i\x00!\x00";
    fs::write(tmp.path().join("u16.txt"), utf16_data).unwrap();

    // Replace UTF-16LE "Hi" with "Yo" using -B -b -C
    let out = run_fart(
        tmp.path(),
        &["-B", "-b", "-C", "u16.txt", r"H\0i\0", r"Y\0o\0"],
    );
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        fs::read(tmp.path().join("u16.txt")).unwrap(),
        b"\xFF\xFEY\x00o\x00!\x00"
    );

    // Multi-line replace with -C (\n across lines)
    fs::write(tmp.path().join("multi.txt"), "alpha\nbeta\ngamma\n").unwrap();
    let out = run_fart(tmp.path(), &["-C", "multi.txt", r"alpha\nbeta", "OMEGA"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        fs::read_to_string(tmp.path().join("multi.txt")).unwrap(),
        "OMEGA\ngamma\n"
    );
}

#[test]
fn non_utf8_and_utf8_text_files_not_skipped_as_binary() {
    let tmp = TempDir::new("encodings");

    // UTF-8 with lots of non-ASCII (Korean + accented + emoji)
    let utf8_path = tmp.path().join("utf8.txt");
    fs::write(&utf8_path, "안녕하세요 foo 세계 café 🚀\n").unwrap();

    // ISO-8859-1 / Windows-1252 (invalid UTF-8!)
    let latin1_path = tmp.path().join("latin1.txt");
    let latin1_orig = b"caf\xE9 foo na\xEFve \xFCber\n";
    fs::write(&latin1_path, latin1_orig).unwrap();

    // Without -B, both must be treated as TEXT (not skipped as binary!) and replaced cleanly
    let out = run_fart(tmp.path(), &["*.txt", "foo", "bar"]);
    assert_eq!(out.status.code(), Some(2));

    assert_eq!(
        fs::read_to_string(&utf8_path).unwrap(),
        "안녕하세요 bar 세계 café 🚀\n"
    );
    assert_eq!(
        fs::read(&latin1_path).unwrap(),
        b"caf\xE9 bar na\xEFve \xFCber\n"
    );
}

#[test]
fn issue_30_trailing_backslash_cstyle_does_not_infinite_loop() {
    let tmp = TempDir::new("issue30");
    fs::write(tmp.path().join("a.txt"), "hello\nworld\n").unwrap();

    let out = run_fart(tmp.path(), &["-C", "a.txt", r"\", "FRED"]);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("cannot be empty"));
    // File must remain untouched
    assert_eq!(
        fs::read_to_string(tmp.path().join("a.txt")).unwrap(),
        "hello\nworld\n"
    );
}

#[test]
fn grep_invert_line_numbers_count_quiet_and_preview() {
    let tmp = TempDir::new("grep_preview");
    fs::write(
        tmp.path().join("sample.txt"),
        "one Foo\ntwo bar\nthree FOO foo\n",
    )
    .unwrap();

    // Grep with -i -n
    let out = run_fart(tmp.path(), &["-i", "-n", "sample.txt", "foo"]);
    assert_eq!(out.status.code(), Some(3));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("[   1]one Foo"));
    assert!(stdout.contains("[   3]three FOO foo"));
    assert!(!stdout.contains("two bar"));

    // Invert grep -v -n
    let out = run_fart(tmp.path(), &["-i", "-v", "-n", "sample.txt", "foo"]);
    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("[   2]two bar"));
    assert!(!stdout.contains("one Foo"));

    // Count + quiet
    let out = run_fart(tmp.path(), &["-i", "-c", "-q", "sample.txt", "foo"]);
    assert_eq!(out.status.code(), Some(1)); // -q -c stops on first match
    let expected_name = if cfg!(windows) {
        "sample.txt"
    } else {
        "./sample.txt"
    };
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), expected_name);

    // Preview with -p -i -a -n (does NOT modify file!)
    let out = run_fart(
        tmp.path(),
        &["-p", "-i", "-a", "-n", "sample.txt", "foo", "BazQux"],
    );
    assert_eq!(out.status.code(), Some(0)); // preview modifies 0 files
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("[   1]one BazQux"));
    assert!(stdout.contains("[   3]three BAZQUX bazqux"));
    assert_eq!(
        fs::read_to_string(tmp.path().join("sample.txt")).unwrap(),
        "one Foo\ntwo bar\nthree FOO foo\n"
    );
}

#[test]
fn filename_find_and_replace_and_remove_and_double_dash() {
    let tmp = TempDir::new("filename_ops");
    fs::write(tmp.path().join("old_report.txt"), "value -123\n").unwrap();
    fs::write(tmp.path().join("OLD_NOTES.txt"), "keep\n").unwrap();

    // Find in filenames
    let out = run_fart(tmp.path(), &["-f", "-i", "*.txt", "old"]);
    assert_eq!(out.status.code(), Some(2));

    // Rename filenames with case adaptation (-f -i -a)
    let out = run_fart(tmp.path(), &["-f", "-i", "-a", "*.txt", "old", "New"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(tmp.path().join("new_report.txt").exists());
    assert!(tmp.path().join("NEW_NOTES.txt").exists());

    // Replace negative number using -- (issue #31)
    let out = run_fart(tmp.path(), &["--", "new_report.txt", "-123", "-456"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        fs::read_to_string(tmp.path().join("new_report.txt")).unwrap(),
        "value -456\n"
    );

    // --remove deletes all occurrences
    let out = run_fart(tmp.path(), &["--remove", "--", "new_report.txt", "-456"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        fs::read_to_string(tmp.path().join("new_report.txt")).unwrap(),
        "value \n"
    );
}

#[test]
fn stdin_stdout_binary_streaming() {
    let tmp = TempDir::new("stdin_bin");
    let mut input = vec![0x00, 0x01, 0xFF];
    input.extend_from_slice(&vec![0xAA; 70_000]);
    input.extend_from_slice(b"\x00TARGET\x00");
    input.extend_from_slice(&[0xFE, 0x00]);

    let out = run_fart_stdin(
        tmp.path(),
        &["-q", "-B", "-C", "-", r"\0TARGET\0", r"\0OK\0"],
        &input,
    );
    assert_eq!(out.status.code(), Some(1));

    let mut expected = vec![0x00, 0x01, 0xFF];
    expected.extend_from_slice(&vec![0xAA; 70_000]);
    expected.extend_from_slice(b"\x00OK\x00");
    expected.extend_from_slice(&[0xFE, 0x00]);
    assert_eq!(out.stdout, expected);
}

#[test]
fn empty_file_and_unchanged_file_not_touched_and_binary_grep() {
    let tmp = TempDir::new("edge_cases");

    // Empty file should NOT be skipped as binary even with -V
    let empty_path = tmp.path().join("empty.txt");
    fs::write(&empty_path, b"").unwrap();
    let out = run_fart(tmp.path(), &["-V", "empty.txt", "foo"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(!String::from_utf8_lossy(&out.stderr).contains("skipping binary"));

    // Unchanged file must not leave any temp files behind and keeps exact metadata
    let untouched = tmp.path().join("untouched.txt");
    fs::write(&untouched, "nothing matches here\n").unwrap();
    let before = fs::metadata(&untouched).unwrap();
    let out = run_fart(tmp.path(), &["untouched.txt", "ABSENT", "REPL"]);
    assert_eq!(out.status.code(), Some(0));
    let after = fs::metadata(&untouched).unwrap();
    assert_eq!(before.modified().unwrap(), after.modified().unwrap());
    let entries: Vec<_> = fs::read_dir(tmp.path()).unwrap().collect();
    assert_eq!(entries.len(), 2, "no temp files left behind");

    // Binary grep without -c prints offset & escaped context cleanly
    let bin = tmp.path().join("data.bin");
    fs::write(&bin, b"\x00\x01\x02SECRET\x00\xFF").unwrap();
    let out = run_fart(tmp.path(), &["-B", "data.bin", "SECRET"]);
    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("offset 0x00000003:"));
    assert!(stdout.contains("SECRET"));

    // Binary grep with -c
    let out = run_fart(tmp.path(), &["-B", "-c", "data.bin", "SECRET"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stdout).contains("data.bin [1]"));
}

#[test]
fn explicit_find_replace_flags_and_shell_expanded_files() {
    let tmp = TempDir::new("explicit_flags");
    fs::write(tmp.path().join("a.txt"), "hello -10 world\n").unwrap();
    fs::write(tmp.path().join("b.txt"), "hello -10 again\n").unwrap();
    fs::write(tmp.path().join("c.txt"), "hello -10 third\n").unwrap();

    // Grep across multiple shell-expanded files using -F
    let out = run_fart(tmp.path(), &["-F", "hello", "a.txt", "b.txt", "c.txt"]);
    assert_eq!(out.status.code(), Some(3));

    // Replace leading-dash strings across multiple files without needing `--`
    let out = run_fart(
        tmp.path(),
        &["-F", "-10", "-R", "-20", "a.txt", "b.txt", "c.txt"],
    );
    assert_eq!(out.status.code(), Some(3));
    assert_eq!(fs::read_to_string(tmp.path().join("a.txt")).unwrap(), "hello -20 world\n");
    assert_eq!(fs::read_to_string(tmp.path().join("b.txt")).unwrap(), "hello -20 again\n");
    assert_eq!(fs::read_to_string(tmp.path().join("c.txt")).unwrap(), "hello -20 third\n");

    // Flags after file args + --remove
    let out = run_fart(
        tmp.path(),
        &["a.txt", "b.txt", "--remove", "--find=-20"],
    );
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(fs::read_to_string(tmp.path().join("a.txt")).unwrap(), "hello  world\n");
    assert_eq!(fs::read_to_string(tmp.path().join("b.txt")).unwrap(), "hello  again\n");
    assert_eq!(fs::read_to_string(tmp.path().join("c.txt")).unwrap(), "hello -20 third\n");

    // No file args with -F/-R defaults to stdin -> stdout
    let out = run_fart_stdin(tmp.path(), &["-q", "-F", "foo", "-R", "bar"], b"foo baz foo");
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(out.stdout, b"bar baz bar");
}

#[test]
fn shell_expansion_error_hint_and_bare_directory_target() {
    let tmp = TempDir::new("hint_and_dir");
    fs::write(tmp.path().join("a.txt"), "keep a\n").unwrap();
    fs::write(tmp.path().join("b.txt"), "keep b\n").unwrap();
    fs::write(tmp.path().join("c.txt"), "keep c\n").unwrap();

    // >3 positionals fails safely with hint and mutates nothing
    let out = run_fart(tmp.path(), &["a.txt", "b.txt", "c.txt", "keep", "gone"]);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("shell expand a wildcard"));
    assert!(stderr.contains("-F <find>"));
    assert_eq!(fs::read_to_string(tmp.path().join("a.txt")).unwrap(), "keep a\n");

    // Bare directory target (without trailing slash) works in FIND and recursive replace
    fs::create_dir_all(tmp.path().join("sub/nested")).unwrap();
    fs::write(tmp.path().join("sub/one.txt"), "ping\n").unwrap();
    fs::write(tmp.path().join("sub/nested/two.txt"), "ping\n").unwrap();

    let out = run_fart(tmp.path(), &["-r", "sub"]);
    assert_eq!(out.status.code(), Some(2));

    let out = run_fart(tmp.path(), &["-r", "-F", "ping", "-R", "pong", "sub"]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(fs::read_to_string(tmp.path().join("sub/one.txt")).unwrap(), "pong\n");
    assert_eq!(
        fs::read_to_string(tmp.path().join("sub/nested/two.txt")).unwrap(),
        "pong\n"
    );
}


