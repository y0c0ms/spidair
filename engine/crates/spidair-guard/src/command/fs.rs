//! File system rules: recursive deletes, `find -delete`, `xargs`/`parallel` children, device writes, `rsync --delete`.

use super::{Blocked, Check, Cmd, Shell, expand_home, long, normalize, short, when};
use std::path::Path;

const TEMP_ROOTS: [&str; 2] = ["/tmp", "/var/tmp"];
const SAFE_DEVICES: [&str; 6] = ["null", "zero", "full", "stdout", "stderr", "tty"];
const FORMATTERS: [&str; 4] = ["newfs", "wipefs", "sgdisk", "mkswap"];

/// A `/dev` path other than null, zero, full, the standard streams and `/dev/fd/*`. The path is normalized first, so
/// `/./dev/sda` and `//dev/sda` are the device `/dev/sda` and not some other file. Only the entry directly under `/dev`
/// names the device: `/dev/null/x` is not one.
pub(super) fn is_device(t: &str) -> bool {
    // The command's paths are POSIX on every host: read as Windows paths, `//dev/sda` would be a UNC share. So the
    // segments are read as text: empty and `.` ones dropped, `..` taken back.
    if !t.starts_with('/') {
        return false;
    }
    let mut segments: Vec<&str> = Vec::new();
    for segment in t.split('/') {
        match segment {
            "" | "." => {}
            ".." => drop(segments.pop()),
            other => segments.push(other),
        }
    }
    let [first, rest @ ..] = segments.as_slice() else {
        return false;
    };
    let entry = rest.first().copied().unwrap_or_default();
    *first == "dev" && !SAFE_DEVICES.contains(&entry) && !(entry == "fd" && rest.len() > 1)
}

fn rm_recursive(cmd: &Cmd<'_>) -> bool {
    let (opts, _) = cmd.split_opts();
    cmd.head == "rm" && (long(&opts, "--recursive") || short(&opts, 'r') || short(&opts, 'R'))
}

/// Rules for a command that is not a wrapper, shell or child runner.
pub(super) fn check(cmd: &Cmd<'_>, sh: &Shell<'_>) -> Check {
    let (_, pos) = cmd.split_opts();
    let to_device = pos.iter().any(|t| is_device(t));
    let of_device = cmd.args.iter().any(|a| a.strip_prefix("of=").is_some_and(is_device));
    match cmd.head {
        "rm" => {
            let git_meta = |t: &&str| Path::new(t).components().any(|c| c.as_os_str() == ".git");
            when(pos.iter().any(git_meta), "rm.git-metadata")?;
            let mut blocked = pos.iter().filter(|_| rm_recursive(cmd)).filter_map(|t| classify(t, sh));
            blocked.next().map_or(Ok(()), Err)
        }
        "dd" => when(of_device, "dd.device-write"),
        h if (h.starts_with("mk") && h.contains("fs")) || FORMATTERS.contains(&h) => when(to_device, "mkfs.device"),
        "shred" => Err("shred.target".into()),
        _ => Ok(()),
    }
}

/// The rule that blocks a recursive delete of `target`; `None` inside cwd or a temp dir.
fn classify(target: &str, sh: &Shell<'_>) -> Option<Blocked> {
    let t = expand_home(target, &sh.cx.home);
    if t.contains(['$', '`']) || (sh.moved && !t.starts_with('/')) {
        return Some("rm.recursive-force-dynamic-target".into());
    }
    let p = normalize(&sh.cx.cwd.join(&t));
    let name = p.file_name().map(|n| n.to_string_lossy());
    let glob = name.is_some_and(|n| n.contains(['*', '?', '[']));
    let probe = if glob { p.parent().unwrap_or(&p) } else { &p };
    if sh.cx.home.starts_with(probe) {
        Some(Blocked {
            rule: "rm.recursive-force-root-or-home",
            detail: None,
            target: Some(probe.to_path_buf()),
        })
    } else if TEMP_ROOTS.iter().any(|r| p.starts_with(r) && p != Path::new(r)) {
        None
    } else if sh.cx.cwd == sh.cx.home {
        Some("rm.recursive-force-home-cwd".into())
    } else if p == sh.cx.cwd {
        Some("rm.recursive-force-cwd-self".into())
    } else {
        (!p.starts_with(&sh.cx.cwd)).then(|| "rm.recursive-force-outside-cwd".into())
    }
}

/// The child commands of `xargs`, `parallel`, or of each `find -exec`; blocks a recursive `rm` in any of them, and
/// `find -delete`.
pub(super) fn children<'a>(cmd: &Cmd<'a>) -> Result<Vec<Cmd<'a>>, Blocked> {
    let args = cmd.args;
    let (rule, runs): (&str, Vec<&'a [String]>) = match cmd.head {
        "find" => {
            when(args.iter().any(|a| a == "-delete"), "find.delete")?;
            let exec = ["-exec", "-execdir", "-ok", "-okdir"];
            let mut runs = Vec::new();
            let mut from = 0;
            while let Some(found) = args[from..].iter().position(|a| exec.contains(&a.as_str())) {
                let at = from + found;
                let end = args[at..].iter().position(|a| a == ";" || a == "+").map(|k| at + k);
                runs.push(&args[at + 1..end.unwrap_or(args.len())]);
                let Some(end) = end else { break };
                from = end + 1;
            }
            ("find.exec-rm-recursive-force", runs)
        }
        "parallel" => {
            let end = args.iter().position(|a| a.starts_with(":::")).unwrap_or(args.len());
            let words = skip_opts(&args[..end], &["-j", "-S", "-a", "-d", "-I"]);
            ("parallel.rm-recursive-force-dynamic", vec![words])
        }
        _ => {
            let words = skip_opts(args, &["-a", "-d", "-E", "-I", "-L", "-n", "-P", "-s"]);
            ("xargs.rm-recursive-force-dynamic", vec![words])
        }
    };
    let mut children = Vec::new();
    for words in runs {
        if let Some(child) = Cmd::of(words) {
            when(rm_recursive(&child), rule)?;
            children.push(child);
        }
    }
    Ok(children)
}

/// The words after the leading options; `valued` options take the next word.
fn skip_opts<'a>(args: &'a [String], valued: &[&str]) -> &'a [String] {
    let mut i = 0;
    while let Some(a) = args.get(i).filter(|a| a.starts_with('-')) {
        i += if valued.contains(&a.as_str()) { 2 } else { 1 };
    }
    args.get(i..).unwrap_or_default()
}
