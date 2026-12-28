//! Behaviour of the workspace brief through its public API. Every workspace is a temp dir.
#![expect(clippy::expect_used, reason = "test helpers fail the test on misuse")]

use spidair_brief::brief_enabled;
use std::fs;
use std::path::Path;
use tempfile::TempDir;

const MARKER: &str = "<workspace>";
const INTRO: &str = "Files below are already read. Do not read them again unless you change them.";

/// The block and the briefed prompt of a conversation whose system prompt holds none of the files.
fn build_block(prompt: &str, cwd: &Path) -> String {
    spidair_brief::build_block(prompt, cwd, "")
}

fn add_brief(prompt: &str, cwd: &Path) -> String {
    spidair_brief::add_brief(prompt, cwd, "")
}

/// A temp workspace with the given files (relative path, body).
fn ws(files: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().expect("temp dir");
    for (rel, body) in files {
        write(dir.path(), rel, body);
    }
    dir
}

fn write(root: &Path, rel: &str, body: &str) {
    let abs = root.join(rel);
    fs::create_dir_all(abs.parent().expect("parent")).expect("mkdir");
    fs::write(abs, body).expect("write");
}

/// The file headers (`--- path`) of the block, in order.
fn included(block: &str) -> Vec<String> {
    block
        .lines()
        .filter_map(|l| l.strip_prefix("--- "))
        .map(str::to_string)
        .collect()
}

/// The line that starts with `label`, without the label.
fn line_after(block: &str, label: &str) -> Option<String> {
    block.lines().find_map(|l| l.strip_prefix(label)).map(str::to_string)
}

#[test]
fn small_workspace_has_marker_intro_tree_and_contents() {
    let dir = ws(&[("a.py", "print(1)\n"), ("README.md", "hi\n")]);
    let block = build_block("look", dir.path());
    assert!(block.starts_with(MARKER));
    assert!(block.contains(INTRO));
    assert!(block.contains("Tree:\n  README.md (3 B)\n  a.py (9 B)"));
    assert!(block.contains("--- a.py\nprint(1)\n"));
    assert!(block.ends_with("</workspace>"));
    assert!(!block.contains("Tree (top"));
}

#[test]
fn small_workspace_block_is_pinned_exactly() {
    // Ten files with small bodies: the sizes stay in the tree and every body is in the block, so the
    // `already read` intro is there too. One file has no trailing newline and gets one.
    let dir = ws(&[
        ("a.txt", "one\n"),
        ("b.txt", "two\n"),
        ("c.txt", "three\n"),
        ("d.txt", "four\n"),
        ("e.txt", "five\n"),
        ("f.txt", "no newline here"),
        ("g.txt", "seven\n"),
        ("h.txt", "eight\n"),
        ("i.txt", "nine\n"),
        ("j.txt", "ten\n"),
    ]);
    let expected = "\
<workspace>
Files below are already read. Do not read them again unless you change them.
Tree:
  a.txt (4 B)
  b.txt (4 B)
  c.txt (6 B)
  d.txt (5 B)
  e.txt (5 B)
  f.txt (15 B)
  g.txt (6 B)
  h.txt (6 B)
  i.txt (5 B)
  j.txt (4 B)
Files:
--- a.txt
one
--- b.txt
two
--- c.txt
three
--- d.txt
four
--- e.txt
five
--- f.txt
no newline here
--- g.txt
seven
--- h.txt
eight
--- i.txt
nine
--- j.txt
ten

</workspace>";
    assert_eq!(build_block("", dir.path()), expected);
}

#[test]
fn file_without_trailing_newline_gets_one() {
    let dir = ws(&[("a.txt", "no newline")]);
    assert!(build_block("", dir.path()).contains("--- a.txt\nno newline\n"));
}

#[test]
fn order_is_named_then_task_readme_docs_instructions_source_tests() {
    let dir = ws(&[
        ("src/main.py", "m\n"),
        ("tests/test_main.py", "t\n"),
        ("instructions.txt", "i\n"),
        (".docs/guide.md", "g\n"),
        ("README.md", "r\n"),
        ("TASK.md", "k\n"),
        ("other.py", "o\n"),
        ("pick.py", "p\n"),
    ]);
    let block = build_block("please fix pick.py and see ./src/main.py", dir.path());
    assert_eq!(
        included(&block),
        [
            "pick.py",
            "src/main.py",
            "TASK.md",
            "README.md",
            ".docs/guide.md",
            "instructions.txt",
            "other.py",
            "tests/test_main.py"
        ]
    );
}

#[test]
fn ignored_dirs_binaries_and_nul_files_leave_the_tree() {
    let dir = ws(&[
        ("a.py", "a\n"),
        ("node_modules/x/index.js", "x\n"),
        (".git/HEAD", "ref\n"),
        ("dist/out.js", "o\n"),
        ("__pycache__/a.pyc", "c\n"),
        (".venv311/lib.py", "v\n"),
        ("img.png", "png"),
        ("bin.dat", "a\u{0}b"),
        ("data.txt", "text\u{0}"),
    ]);
    let block = build_block("", dir.path());
    assert!(block.contains("Tree:\n  a.py (2 B)\n"), "{block}");
    assert!(!block.contains("node_modules"));
    assert!(!block.contains(".git/"));
    assert!(!block.contains("img.png"));
    assert!(!block.contains("bin.dat"));
    assert!(!block.contains("data.txt"));
    assert!(!block.contains(".venv311"));
    assert!(!block.contains("out.js") && !block.contains("a.pyc"), "{block}");
}

#[test]
fn binary_extension_is_skipped_even_with_text_content() {
    let dir = ws(&[("a.py", "a\n"), ("ICON.PNG", "text only"), (".so", "x")]);
    let block = build_block("", dir.path());
    assert!(!block.contains("ICON"));
    assert!(!block.contains("\n  .so"));
}

#[test]
fn secret_paths_are_excluded_from_tree_and_contents_even_when_named() {
    let dir = ws(&[
        ("app.py", "a\n"),
        (".env", "SECRET=1\n"),
        (".env.local", "S=2\n"),
        (".env.example", "E=3\n"),
        ("cert.pem", "p\n"),
        ("server.key", "k\n"),
        ("keys.p12", "k\n"),
        ("auth.json", "{}\n"),
        ("id_rsa", "r\n"),
        ("id_rsa.pub", "r\n"),
        (".npmrc", "n\n"),
        ("environment.txt", "visible\n"),
    ]);
    let prompt = "read .env, cert.pem, server.key, auth.json, id_rsa, .npmrc, keys.p12 and app.py";
    let block = build_block(prompt, dir.path());
    assert!(
        block.contains("Tree:\n  app.py (2 B)\n  environment.txt (8 B)"),
        "{block}"
    );
    for hidden in [
        "SECRET=1",
        "S=2",
        "cert.pem",
        "server.key",
        "auth.json",
        "id_rsa",
        ".npmrc",
        "keys.p12",
        ".env",
    ] {
        assert!(!block.contains(hidden), "{hidden} leaked:\n{block}");
    }
    assert_eq!(included(&block), ["app.py", "environment.txt"]);
}

#[test]
fn secret_content_is_listed_by_name_and_never_printed() {
    let aws = format!("AKIA{}", "ABCDEFGHIJKLMNOP");
    let stripe = format!("sk-{}", "a".repeat(24));
    let pem = format!("-----BEGIN {}PRIVATE KEY-----\nMIIB\n", "RSA ");
    let dir = ws(&[
        ("app.py", "a\n"),
        ("aws.txt", &aws),
        ("sk.txt", &stripe),
        ("pem.txt", &pem),
        ("ghp.txt", &format!("ghp_{}", "b".repeat(36))),
        ("slack.txt", "xoxb-1234"),
        ("conf.txt", "password = hunter2hunter2\n"),
        ("short.txt", "password = abc\n"),
    ]);
    let block = build_block("", dir.path());
    let secret = line_after(&block, "Not included (looks like a secret): ").expect("secret line");
    assert_eq!(secret, "aws.txt, conf.txt, ghp.txt, pem.txt, sk.txt, ... 1 more");
    assert!(!block.contains(&aws));
    assert!(!block.contains("hunter2"));
    assert!(!block.contains("BEGIN"));
    assert_eq!(included(&block), ["app.py", "short.txt"]);
}

/// JSON puts a quote between the name and the colon, and a name often goes on past the word.
#[test]
fn secrets_in_json_and_in_longer_names_are_found() {
    let value = "Zz9".repeat(5);
    let dir = ws(&[
        ("config.json", &format!("{{\n  \"password\": \"{value}\"\n}}\n")),
        ("keys.json", &format!("{{\"api_key\":\"{value}\"}}")),
        ("run.sh", &format!("export AWS_SECRET_ACCESS_KEY={value}\n")),
        ("prod.yaml", &format!("DB_PASSWORD_PROD: {value}\n")),
        // A word that only starts like one of them is no secret.
        ("train.py", "tokenizer = AutoTokenizer.from_pretrained(name)\n"),
    ]);
    let block = build_block("", dir.path());
    let secret = line_after(&block, "Not included (looks like a secret): ").expect("secret line");
    assert_eq!(secret, "config.json, keys.json, prod.yaml, run.sh");
    assert!(!block.contains(&value));
    assert_eq!(included(&block), ["train.py"]);
}

#[test]
fn file_over_4_kb_is_not_included_and_total_stays_under_12_kb() {
    let dir = ws(&[
        ("big.py", &"x".repeat(4097)),
        ("s1.py", &"x".repeat(4000)),
        ("s2.py", &"x".repeat(4000)),
        ("s3.py", &"x".repeat(4000)),
        ("s4.py", &"x".repeat(4000)),
    ]);
    let block = build_block("", dir.path());
    assert_eq!(included(&block), ["s1.py", "s2.py", "s3.py"]);
    assert!(block.contains("Not included: big.py, s4.py"), "{block}");
    let body_bytes: usize = block
        .lines()
        .filter(|l| l.chars().all(|c| c == 'x') && !l.is_empty())
        .map(str::len)
        .sum();
    assert!(body_bytes <= 12 * 1024);
}

#[test]
fn large_workspace_gets_shallow_tree_named_and_doc_files_only() {
    let mut files: Vec<(String, String)> = (0..15)
        .map(|i| (format!("pkg/mod{i}/file{i}.py"), format!("x{i}\n")))
        .collect();
    files.push(("README.md".into(), "readme\n".into()));
    files.push(("src/deep/keep.py".into(), "keep\n".into()));
    files.push(("pick/zz.py".into(), "named\n".into()));
    let refs: Vec<(&str, &str)> = files.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    let dir = ws(&refs);
    let block = build_block("check pick/zz.py", dir.path());
    assert!(block.contains("Tree (top 2 levels):"), "{block}");
    // The shallow tree carries no size: a depth-two file is its bare path, a deeper one its top-two-level dir.
    assert!(!block.contains("pkg/mod0/file0.py"));
    assert!(block.contains("  pkg/mod0/"));
    assert!(!block.contains("  src/deep/keep.py"));
    assert!(block.contains("  src/deep/"));
    assert!(block.contains("  pick/zz.py\n"));
    assert!(
        !block.lines().any(|l| l.starts_with("  ") && l.ends_with(" B)")),
        "{block}"
    );
    assert!(block.contains("--- pick/zz.py\nnamed\n"));
    assert!(block.contains("--- README.md\nreadme\n"));
    assert!(!block.contains("--- src/deep/keep.py"));
    assert!(!block.contains("Not included:"), "{block}");
}

#[test]
fn large_workspace_tree_is_cut_with_a_bare_ellipsis() {
    let files: Vec<(String, String)> = (0..400).map(|i| (format!("d{i:03}/f.py"), "x\n".to_string())).collect();
    let refs: Vec<(&str, &str)> = files.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    let dir = ws(&refs);
    let block = build_block("", dir.path());
    // The cut is still there, as a bare `  ...` line: the tree is capped, the block carries no count.
    assert!(block.contains("\n  ...\n</workspace>"), "{block}");
    assert!(!block.contains(" more"), "{block}");
    let tree_lines = block.lines().filter(|l| l.starts_with("  d")).count();
    assert!(tree_lines < 400, "{tree_lines}");
    // Each kept line is `  dNNN/f.py` (10 chars + the newline), all of them under the 1536 cap.
    assert!(tree_lines * 11 <= 1536, "{tree_lines} lines");
}

#[test]
fn a_realistic_large_workspace_block_stays_under_two_kilobytes() {
    // 8 folders x 5 subfolders x 10 files plus 40 top-level files: about 440 files, whose top-two-level tree is longer
    // than the 1,536-char cap. The block must still be small and end on the bare `  ...` line. No README, no docs and
    // no file over 4 KB, so every file ranks source and the block carries neither contents nor the `already read`
    // intro.
    let dir = tempfile::tempdir().expect("temp dir");
    let folders = [
        "api-gateway",
        "backend-core",
        "billing-service",
        "data-pipeline",
        "frontend-app",
        "infra-scripts",
        "mobile-client",
        "shared-utils",
    ];
    let subs = ["controllers", "handlers", "integrations", "models", "repositories"];
    for folder in folders {
        for sub in subs {
            for i in 0..10 {
                write(
                    dir.path(),
                    &format!("{folder}/{sub}/{sub}_{i:02}.py"),
                    &format!("v{i}\n"),
                );
            }
        }
    }
    for i in 0..40 {
        write(dir.path(), &format!("script_{i:02}.py"), &format!("# {i}\n"));
    }
    let block = build_block("", dir.path());
    eprintln!("realistic large block: {} bytes", block.len());
    assert!(
        block.starts_with("<workspace>\nTree (top 2 levels):\n"),
        "{}",
        &block[..80.min(block.len())]
    );
    assert!(!block.contains(" B)"), "{block}");
    assert!(!block.contains(" more"), "{block}");
    assert!(!block.contains("already read"), "{block}");
    // The cap was hit: the last tree line is the bare truncation marker.
    assert!(block.ends_with("\n  ...\n</workspace>"), "{block}");
    assert!(block.len() <= 2048, "{} bytes", block.len());
}

#[test]
fn large_workspace_block_is_pinned_exactly() {
    // 40 files: over the 12-file cap, so the block is the bare top-two-level tree and nothing else. The README is over
    // the 4 KB body cap and every other file ranks below the docs, so no contents are carried: no `Files:`, no
    // `already read` intro, no `Not included:` list (the shallow tree shows the rest).
    let dir = large_fixture();
    let expected = "\
<workspace>
Tree (top 2 levels):
  README.md
  docs/guide.md
  src/deep/
  src/m00.rs
  src/m01.rs
  src/m02.rs
  src/m03.rs
  src/m04.rs
  src/m05.rs
  src/m06.rs
  src/m07.rs
  src/m08.rs
  src/m09.rs
  src/m10.rs
  src/m11.rs
  src/m12.rs
  src/m13.rs
  src/m14.rs
  src/m15.rs
  src/m16.rs
  src/m17.rs
  src/m18.rs
  src/m19.rs
  src/m20.rs
  src/m21.rs
  src/m22.rs
  src/m23.rs
  src/m24.rs
  src/m25.rs
  src/m26.rs
  src/m27.rs
  src/m28.rs
  src/m29.rs
  src/m30.rs
  src/m31.rs
  src/m32.rs
  src/m33.rs
  src/m34.rs
  src/main.rs
</workspace>";
    let block = build_block("", dir.path());
    assert_eq!(block, expected);
    assert!(!block.contains(" B)"), "{block}");
    assert!(!block.contains(" more"), "{block}");
    assert!(!block.contains("already read"), "{block}");
    assert!(block.len() <= 2048, "{} bytes", block.len());
}

/// A 40-file workspace whose bodies all differ in size, so a leaked `(N B)` would be visible: README.md, docs/guide.md,
/// src/main.rs, src/m00.rs..src/m34.rs, and two files under src/deep/ so the directory line is exercised.
fn large_fixture() -> TempDir {
    let dir = tempfile::tempdir().expect("temp dir");
    write(dir.path(), "README.md", &"y".repeat(4200));
    write(dir.path(), "docs/guide.md", "guide\n");
    write(dir.path(), "src/main.rs", "fn main() {}\n");
    for i in 0..35 {
        write(
            dir.path(),
            &format!("src/m{i:02}.rs"),
            &format!("// m{i:02}\n{}", "x".repeat(10 + i)),
        );
    }
    write(dir.path(), "src/deep/x.rs", "fn x() {}\n");
    write(dir.path(), "src/deep/y.rs", "fn y() {}\n");
    dir
}

#[test]
fn name_lists_stop_at_five_names() {
    let files: Vec<(String, String)> = (0..12).map(|i| (format!("big{i:02}.txt"), "x".repeat(5000))).collect();
    let refs: Vec<(&str, &str)> = files.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    let dir = ws(&refs);
    let block = build_block("", dir.path());
    assert!(
        block.contains("Not included: big00.txt, big01.txt, big02.txt, big03.txt, big04.txt, ... 7 more\n"),
        "{block}"
    );
}

/// A cargo-like `target/release` with its markers.
fn fake_target(root: &Path) {
    write(
        root,
        "target/CACHEDIR.TAG",
        "Signature: 8a477f597d28d172789f06886806bc55\n",
    );
    write(root, "target/release/.cargo-lock", "");
    write(root, "target/release/.fingerprint/x-1/lib-x", "h\n");
    write(root, "target/release/foo.d", "d\n");
}

#[test]
fn cargo_target_release_cwd_gets_no_brief() {
    let dir = tempfile::tempdir().expect("temp dir");
    fake_target(dir.path());
    assert_eq!(build_block("", &dir.path().join("target/release")), "");
    assert_eq!(build_block("", &dir.path().join("target")), "");
    assert_eq!(add_brief("hi", &dir.path().join("target/release")), "hi");
}

fn git(dir: &Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn gitignored_dir_is_not_listed_in_a_git_repo() {
    let dir = ws(&[
        ("a.py", "a\n"),
        ("gen/x.py", "x\n"),
        (".gitignore", "gen/\n*.log\n"),
        ("b.log", "l\n"),
    ]);
    git(dir.path(), &["init", "-q"]);
    let block = build_block("", dir.path());
    assert!(block.contains("a.py"), "{block}");
    assert!(!block.contains("x.py") && !block.contains("b.log"), "{block}");
}

#[test]
fn ignore_file_is_honoured_without_a_git_repo() {
    let dir = ws(&[("a.py", "a\n"), ("tmp/y.py", "y\n"), (".ignore", "tmp/\n")]);
    let block = build_block("", dir.path());
    assert!(block.contains("a.py"), "{block}");
    assert!(!block.contains("y.py"), "{block}");
}

#[test]
fn build_dirs_and_cachedir_tag_dirs_are_skipped_without_gitignore() {
    let dir = ws(&[
        ("a.py", "a\n"),
        ("target/t.py", "t\n"),
        ("build/b.py", "b\n"),
        ("out/o.py", "o\n"),
        ("coverage/c.py", "c\n"),
        (".next/n.py", "n\n"),
        ("cache/CACHEDIR.TAG", "Signature\n"),
        ("cache/k.py", "k\n"),
        (".docs/keep.md", "d\n"),
    ]);
    let block = build_block("", dir.path());
    for gone in ["t.py", "b.py", "o.py", "c.py", "n.py", "k.py"] {
        assert!(!block.contains(gone), "{gone}: {block}");
    }
    assert!(block.contains(".docs/keep.md") && block.contains("a.py"), "{block}");
}

#[test]
fn dotnet_bin_and_obj_are_skipped_but_a_plain_bin_is_kept() {
    let dir = ws(&[
        ("app/App.csproj", "<Project/>\n"),
        ("app/Program.cs", "p\n"),
        ("app/bin/Debug/x.txt", "x\n"),
        ("app/obj/y.txt", "y\n"),
        ("tools/bin/run.sh", "r\n"),
    ]);
    let block = build_block("", dir.path());
    assert!(!block.contains("x.txt") && !block.contains("y.txt"), "{block}");
    assert!(
        block.contains("tools/bin/run.sh") && block.contains("app/Program.cs"),
        "{block}"
    );
}

#[test]
fn named_files_must_exist_under_cwd_and_no_globs_or_escapes() {
    let outer = ws(&[("secret.txt", "outer\n")]);
    let inner = outer.path().join("proj");
    fs::create_dir_all(&inner).expect("mkdir");
    write(&inner, "a.py", "a\n");
    write(&inner, "b.py", "b\n");
    let prompt = format!(
        "open *.py and ../secret.txt and missing.py and {}/b.py",
        inner.display()
    );
    let block = build_block(&prompt, &inner);
    assert!(!block.contains("--- missing.py"));
    assert!(!block.contains("outer"));
    assert_eq!(included(&block), ["b.py", "a.py"]);
}

#[test]
fn named_file_with_dot_slash_and_dotdot_inside_root_is_found() {
    let dir = ws(&[("src/x.rs", "fn x() {}\n"), ("y.rs", "y\n")]);
    let block = build_block("see ./src/../src/x.rs and y.rs.", dir.path());
    assert_eq!(included(&block), ["src/x.rs", "y.rs"]);
}

#[test]
fn no_usable_files_means_no_block() {
    let dir = ws(&[]);
    assert_eq!(build_block("hi", dir.path()), "");
    assert_eq!(add_brief("hello", dir.path()), "hello");
}

#[test]
fn only_ignored_files_means_no_block() {
    let dir = ws(&[("node_modules/a.js", "a\n"), ("img.png", "p")]);
    assert_eq!(add_brief("hello", dir.path()), "hello");
}

#[test]
fn add_brief_appends_after_one_blank_line() {
    let dir = ws(&[("a.py", "a\n")]);
    let out = add_brief("hello", dir.path());
    assert!(out.starts_with("hello\n\n<workspace>\n"), "{out}");
}

#[test]
fn add_brief_is_idempotent() {
    let dir = ws(&[("a.py", "a\n"), ("README.md", "r\n")]);
    let once = add_brief("hello", dir.path());
    assert_eq!(add_brief(&once, dir.path()), once);
}

#[test]
fn a_prompt_with_the_marker_comes_back_unchanged() {
    let dir = ws(&[("a.py", "a\n")]);
    assert_eq!(add_brief("<workspace> already", dir.path()), "<workspace> already");
}

#[test]
fn root_and_home_get_no_brief() {
    let dir = ws(&[("a.py", "a\n")]);
    assert_eq!(build_block("", Path::new("/")), "");
    assert_eq!(add_brief("hi", Path::new("/")), "hi");
    if let Some(home) = std::env::home_dir() {
        assert_eq!(build_block("", &home), "");
        assert_eq!(add_brief("hi", &home), "hi");
    }
    // A child of a workspace is a normal project.
    assert!(build_block("", dir.path()).starts_with(MARKER));
}

#[test]
fn broken_symlink_is_skipped() {
    let dir = ws(&[("a.py", "a\n")]);
    #[cfg(unix)]
    std::os::unix::fs::symlink(dir.path().join("missing"), dir.path().join("dangling")).expect("symlink");
    let block = build_block("", dir.path());
    assert!(block.contains("Tree:\n  a.py (2 B)\n"), "{block}");
    assert!(!block.contains("dangling"), "{block}");
}

/// A cloned repository can hold a link to any file of the machine, and the block goes to the model with the first prompt.
#[cfg(unix)]
#[test]
fn a_link_out_of_the_workspace_is_not_read() {
    use std::os::unix::fs::symlink;
    let outside = ws(&[
        ("private.txt", "OUTSIDE\n"),
        ("dir/hosts.yml", "OUTSIDE\n"),
        (".netrc", "OUTSIDE\n"),
    ]);
    let dir = ws(&[("docs/guide.md", "inside\n"), (".env", "KEY=OUTSIDE\n")]);
    let link = |target: &Path, name: &str| symlink(target, dir.path().join(name)).expect("symlink");
    link(&outside.path().join("private.txt"), "README.md");
    link(&outside.path().join("dir"), "linked");
    link(&outside.path().join(".netrc"), "notes.txt");
    link(&dir.path().join(".env"), "settings.txt");
    link(&dir.path().join("docs/guide.md"), "GUIDE.md");
    link(dir.path(), "loop");
    let block = build_block("", dir.path());
    for hidden in ["OUTSIDE", "README.md", "hosts.yml", "notes.txt", "settings.txt", "loop"] {
        assert!(!block.contains(hidden), "{hidden}: {block}");
    }
    assert!(block.contains("GUIDE.md") && block.contains("inside"), "{block}");
}

#[test]
fn scan_stops_at_the_entry_cap_and_still_builds_a_large_block() {
    let dir = tempfile::tempdir().expect("temp dir");
    for d in 0..21 {
        let sub = dir.path().join(format!("d{d:02}"));
        fs::create_dir_all(&sub).expect("mkdir");
        for f in 0..1000 {
            fs::write(sub.join(format!("f{f:04}.txt")), "").expect("write");
        }
    }
    let block = build_block("", dir.path());
    assert!(
        block.contains("\nTree (top 2 levels):\n"),
        "{}",
        &block[..200.min(block.len())]
    );
    eprintln!("large block: {} bytes", block.len());
    assert!(block.len() <= 2048, "{} bytes", block.len());
}

#[test]
fn brief_is_on_by_default_except_for_headless() {
    // Measured on the wire 2026-12-01: Node's print run sends a 36-character user turn and no <workspace> block,
    // whatever its extension declares, so headless matches that. Everything else keeps the brief.
    assert!(
        !brief_enabled(Some("headless"), None),
        "a print run does not pay ~3.7k tokens for it"
    );
    assert!(brief_enabled(Some("subagent"), None));
    assert!(brief_enabled(Some("interactive"), None));
    assert!(brief_enabled(Some("rpc"), None));
    assert!(brief_enabled(None, None));
}

#[test]
fn a_saved_setting_overrides_the_profile_default() {
    assert!(!brief_enabled(Some("headless"), Some(false)));
    assert!(brief_enabled(Some("interactive"), Some(true)));
    assert!(brief_enabled(None, Some(true)));
}
