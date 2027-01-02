//! A LaTeX document built into a cache folder, never beside its sources: the preview of a `.tex` file. The engine is
//! read from the document, nothing the folder holds says what runs (`-norc`: a `latexmkrc` is Perl code; no shell
//! escape), and `SyncTeX` places the sources on the page. [`source_dir_of`] leads from a preview back to its sources.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use crate::panel::edit::inputs;

/// How long one command of a build may run.
const BUILD_WITHIN: Duration = Duration::from_mins(3);
/// The most of a source or a log that is read.
const MAX_READ: u64 = 4 * 1024 * 1024;
/// The file of a preview folder that names the folder of the sources.
const SOURCE_DIR: &str = "source-dir";

/// Where the programs are and where previews go: the environment's, or a test's.
#[derive(Debug, Clone)]
pub struct TexTools {
    /// A `PATH`.
    pub search: OsString,
    /// The folder the previews are kept under.
    pub cache: PathBuf,
    /// How long one command may run.
    pub within: Duration,
    /// The operator said yes to `LuaLaTeX` for this document: its Lua code can write files whatever the shell escape
    /// says, so without this it is not built.
    pub lua: bool,
}

impl TexTools {
    /// `$XDG_CACHE_HOME/spidair/tex-preview` (`~/.cache` without it) and the `PATH`.
    #[must_use]
    pub fn from_env() -> Self {
        let cache = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .or_else(|| std::env::home_dir().map(|home| home.join(".cache")))
            .unwrap_or_else(std::env::temp_dir);
        Self {
            search: std::env::var_os("PATH").unwrap_or_default(),
            cache: cache.join("spidair").join("tex-preview"),
            within: BUILD_WITHIN,
            lua: false,
        }
    }

    /// The preview folder of the document that starts at `root`.
    #[must_use]
    pub fn folder(&self, root: &Path) -> PathBuf {
        let mut hash = DefaultHasher::new();
        root.hash(&mut hash);
        self.cache.join(format!("{:016x}", hash.finish()))
    }

    /// The preview of the document that starts at `root`, built or not.
    #[must_use]
    pub fn preview(&self, root: &Path) -> PathBuf {
        let mut name = root.file_stem().unwrap_or_default().to_owned();
        name.push(".pdf");
        self.folder(root).join(name)
    }

    /// Whether the document at `root` waits for the operator's yes ([`TexTools::lua`]).
    #[must_use]
    pub fn needs_yes(&self, root: &Path) -> bool {
        !self.lua && Engine::of(root, &self.search) == Engine::Lua
    }

    /// Whether there is a program that builds.
    #[must_use]
    pub fn can_build(&self) -> bool {
        ["latexmk", "pdflatex", "xelatex", "lualatex"]
            .iter()
            .any(|name| on_path(name, &self.search).is_some())
    }
}

/// The folder whose sources `pdf` was built from: its own, unless it is a preview.
#[must_use]
pub fn source_dir_of(pdf: &Path) -> Option<PathBuf> {
    let folder = pdf.parent()?;
    let previews = folder.parent().is_some_and(|dir| dir.ends_with("spidair/tex-preview"));
    let named = previews
        .then(|| fs::read_to_string(folder.join(SOURCE_DIR)).ok())
        .flatten();
    Some(named.map_or_else(|| folder.to_path_buf(), PathBuf::from))
}

fn read(file: &Path) -> String {
    let small = fs::metadata(file).is_ok_and(|meta| meta.is_file() && meta.len() < MAX_READ);
    let bytes = small.then(|| fs::read(file).ok()).flatten().unwrap_or_default();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// `line` without its comment: a `%` that no backslash escapes starts one.
fn code(line: &str) -> &str {
    let end = line
        .match_indices('%')
        .map(|(at, _)| at)
        .find(|&at| !line.get(..at).is_some_and(|before| before.ends_with('\\')));
    end.and_then(|at| line.get(..at)).unwrap_or(line)
}

/// What stands in the braces of every `\command` of `tex`, after its `[…]` options; a list is split at its commas.
fn arguments(tex: &str, command: &str) -> Vec<String> {
    let mut found = Vec::new();
    for line in tex.lines().map(code) {
        for rest in line.split(command).skip(1) {
            let rest = match rest.strip_prefix('[') {
                Some(options) => options.split_once(']').map_or("", |(_, after)| after),
                None => rest,
            };
            let Some((inside, _)) = rest.strip_prefix('{').and_then(|r| r.split_once('}')) else {
                continue;
            };
            found.extend(
                inside
                    .split(',')
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
                    .map(str::to_owned),
            );
        }
    }
    found
}

/// The file `name` of a document in `dir`, as written or with one of `endings`.
fn source_named(name: &str, endings: &[&str], dir: &Path) -> Option<PathBuf> {
    endings.iter().find_map(|ending| {
        let name = match *ending {
            "" => name.to_owned(),
            ending => format!("{name}.{ending}"),
        };
        let file = spidair_types::path::resolve(&name, dir, dir);
        file.is_file().then_some(file)
    })
}

/// The files of the document at `root` that lie there: its `.tex` files, its bibliography, its pictures and its own
/// packages and classes. A change to one of them is a change to the page.
#[must_use]
pub fn sources(root: &Path) -> Vec<PathBuf> {
    let Some(dir) = root.parent() else {
        return Vec::new();
    };
    let mut found = vec![root.to_path_buf()];
    let mut next = 0;
    while let Some(tex) = found.get(next).cloned() {
        next += 1;
        if next > 200 {
            break;
        }
        if !tex.extension().is_some_and(|e| e.eq_ignore_ascii_case("tex")) {
            continue;
        }
        let text = read(&tex);
        let named: [(Vec<String>, &[&str]); 6] = [
            (inputs(&text), &["", "tex"]),
            (arguments(&text, "\\bibliography"), &["", "bib"]),
            (arguments(&text, "\\addbibresource"), &[""]),
            (
                arguments(&text, "\\includegraphics"),
                &["", "pdf", "png", "jpg", "jpeg", "eps"],
            ),
            (arguments(&text, "\\usepackage"), &["sty"]),
            (arguments(&text, "\\documentclass"), &["cls"]),
        ];
        let files: Vec<PathBuf> = named
            .iter()
            .flat_map(|(names, endings)| names.iter().filter_map(|name| source_named(name, endings, dir)))
            .collect();
        for file in files {
            if !found.contains(&file) {
                found.push(file);
            }
        }
    }
    found
}

/// Each source with when it was written and how long it is: two equal ones are the same page.
#[must_use]
pub fn fingerprint(root: &Path) -> Vec<(PathBuf, SystemTime, u64)> {
    sources(root)
        .into_iter()
        .filter_map(|file| {
            let meta = fs::metadata(&file).ok()?;
            Some((file, meta.modified().ok()?, meta.len()))
        })
        .collect()
}

/// Whether `pdf` is there and was written after every source of the document at `root`.
#[must_use]
pub fn is_newer(pdf: &Path, root: &Path) -> bool {
    let Ok(built) = fs::metadata(pdf).and_then(|meta| meta.modified()) else {
        return false;
    };
    fingerprint(root).iter().all(|(_, written, _)| *written <= built)
}

/// The TeX engine a document is set with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Engine {
    Pdf,
    Xe,
    Lua,
}

impl Engine {
    const fn program(self) -> &'static str {
        match self {
            Self::Pdf => "pdflatex",
            Self::Xe => "xelatex",
            Self::Lua => "lualatex",
        }
    }

    /// The engine of the document: what a `% !TeX program` line of `root` says, else what its packages need.
    fn of(root: &Path, search: &OsStr) -> Self {
        let text = read(root);
        let told = text.lines().take(20).find_map(|line| {
            let line = line.trim().strip_prefix('%')?.trim_start().to_ascii_lowercase();
            let line = line.strip_prefix("!tex")?.trim_start().to_owned();
            let value = line
                .strip_prefix("program")
                .or_else(|| line.strip_prefix("ts-program"))?;
            match value.trim_start().strip_prefix('=')?.trim() {
                "pdflatex" => Some(Self::Pdf),
                "xelatex" => Some(Self::Xe),
                "lualatex" => Some(Self::Lua),
                _ => None,
            }
        });
        if let Some(engine) = told {
            return engine;
        }
        let texts: Vec<String> = sources(root).iter().map(|file| read(file)).collect();
        let packages: Vec<String> = texts.iter().flat_map(|t| arguments(t, "\\usepackage")).collect();
        let needs = |name: &str| packages.iter().any(|p| p == name);
        let lua = needs("luacode") || needs("luatexja") || texts.iter().any(|t| t.contains("\\directlua"));
        if lua {
            Self::Lua
        } else if needs("fontspec") || needs("unicode-math") || needs("polyglossia") {
            // XeLaTeX where it is: Lua can write files whatever the shell escape says.
            if on_path("xelatex", search).is_some() {
                Self::Xe
            } else {
                Self::Lua
            }
        } else {
            Self::Pdf
        }
    }
}

/// The program `name` in an absolute folder of `PATH`, and that `PATH` without its relative folders: a program lying
/// in the document's folder is never run.
fn on_path(name: &str, search: &OsStr) -> Option<(PathBuf, OsString)> {
    let dirs: Vec<PathBuf> = std::env::split_paths(search).filter(|dir| dir.is_absolute()).collect();
    let exe = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let found = dirs.iter().map(|dir| dir.join(&exe)).find(|file| file.is_file())?;
    Some((found, std::env::join_paths(dirs).ok()?))
}

/// Builds the document at `root` into [`TexTools::folder`] and puts the PDF and its `SyncTeX` file at
/// [`TexTools::preview`], only when the build succeeds: the preview before stays otherwise. `Err` is the first error
/// with its file and line.
pub fn compile(root: &Path, tools: &TexTools) -> Result<(), String> {
    let name = root.file_name().and_then(|n| n.to_str()).ok_or("an unreadable name")?;
    if name.contains(['"', '\'', '`', '$', '\\', '\n']) {
        return Err(format!("not built: {name} has a character a shell would read"));
    }
    let dir = root.parent().ok_or("no folder")?;
    let folder = tools.folder(root);
    let out = folder.join("build");
    let failed = |e: std::io::Error| format!("{}: {e}", folder.display());
    fs::create_dir_all(&out).map_err(failed)?;
    fs::write(folder.join(SOURCE_DIR), dir.as_os_str().as_encoded_bytes()).map_err(failed)?;
    let files = sources(root);
    // `\include{chapters/a}` writes `chapters/a.aux`: the engine makes no folders.
    for sub in files.iter().filter_map(|file| file.parent()?.strip_prefix(dir).ok()) {
        fs::create_dir_all(out.join(sub)).map_err(failed)?;
    }
    let started = SystemTime::now();
    let engine = Engine::of(root, &tools.search);
    if engine == Engine::Lua && !tools.lua {
        return Err("not built: LuaLaTeX needs your yes".to_owned());
    }
    let log = out.join(root.file_stem().unwrap_or_default()).with_extension("log");
    let _ = fs::remove_file(&log);
    run_engine(engine, root, &out, tools).map_err(|e| first_error(&read(&log)).unwrap_or(e))?;
    let pdf = tools.preview(root);
    for ending in ["synctex.gz", "pdf"] {
        let to = pdf.with_extension(ending);
        let made = out.join(to.file_name().unwrap_or_default());
        if !made.is_file() {
            if ending == "pdf" {
                return Err(first_error(&read(&log)).unwrap_or_else(|| "the build made no PDF".to_owned()));
            }
            continue;
        }
        // Moved into place whole: a view never reads a half-written one.
        let next = folder.join(format!("next.{ending}"));
        fs::copy(&made, &next).map_err(failed)?;
        // Dated when the build started: what was typed while it ran is newer.
        let file = fs::File::options().write(true).open(&next).map_err(failed)?;
        file.set_modified(started).map_err(failed)?;
        fs::rename(&next, &to).map_err(failed)?;
    }
    Ok(())
}

/// `latexmk`, or where there is none the engine twice with the bibliography between.
fn run_engine(engine: Engine, root: &Path, out: &Path, tools: &TexTools) -> Result<(), String> {
    let dir = root.parent().ok_or("no folder")?;
    let file = format!("./{}", root.file_name().unwrap_or_default().to_string_lossy());
    let flags = [
        "-synctex=1",
        "-interaction=nonstopmode",
        "-halt-on-error",
        "-file-line-error",
    ];
    let into = |flag: &str| {
        let mut arg = OsString::from(flag);
        arg.push(out);
        arg
    };
    let command = |program: PathBuf| {
        let mut command = Command::new(program);
        // The bibliography tools run in the output folder and look for their files here.
        for list in ["BIBINPUTS", "BSTINPUTS"] {
            let mut value = dir.as_os_str().to_owned();
            value.push(if cfg!(windows) { ";" } else { ":" });
            command.env(list, value);
        }
        command
    };
    if let Some((latexmk, path)) = on_path("latexmk", &tools.search) {
        let mut command = command(latexmk);
        let (mode, option) = match engine {
            Engine::Pdf => ("-pdf", "-pdflatex"),
            Engine::Xe => ("-pdfxe", "-xelatex"),
            Engine::Lua => ("-pdflua", "-lualatex"),
        };
        command
            .args(["-norc", "-g", mode])
            .args(flags)
            .arg(format!("{option}={} -no-shell-escape %O %S", engine.program()))
            .arg(into("-outdir="))
            .arg(file);
        return run(command, path, dir, tools.within);
    }
    let (program, path) = on_path(engine.program(), &tools.search)
        .ok_or_else(|| format!("neither latexmk nor {} is installed", engine.program()))?;
    let pass = || {
        let mut command = command(program.clone());
        command
            .arg("-no-shell-escape")
            .args(flags)
            .arg(into("-output-directory="))
            .arg(&file);
        run(command, path.clone(), dir, tools.within)
    };
    pass()?;
    let stem = root.file_stem().unwrap_or_default();
    let cites = read(&out.join(stem).with_extension("aux")).contains("\\bibdata");
    let bib = if out.join(stem).with_extension("bcf").is_file() {
        Some("biber")
    } else {
        cites.then_some("bibtex")
    };
    if let Some((bib, path)) = bib.and_then(|name| on_path(name, &tools.search)) {
        let mut command = command(bib);
        if out.join(stem).with_extension("bcf").is_file() {
            command.arg(into("--input-directory=")).arg(into("--output-directory="));
        }
        command.arg(stem);
        run(command, path, out, tools.within)?;
        pass()?;
    }
    // The last pass fills in the references the ones before wrote down.
    pass()
}

/// Runs one build command in `dir`, for `within` at most.
fn run(mut command: Command, path: OsString, dir: &Path, within: Duration) -> Result<(), String> {
    command
        .current_dir(dir)
        .env("PATH", path)
        .env("shell_escape", "f")
        .env("openout_any", "p")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command.spawn().map_err(|e| e.to_string())?;
    let started = Instant::now();
    loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(status) if status.success() => return Ok(()),
            Some(status) => return Err(format!("the build ended with {status}")),
            None if started.elapsed() > within => {
                // The engines latexmk started go with it.
                #[cfg(unix)]
                if let Ok(id) = i32::try_from(child.id()) {
                    let _ = nix::sys::signal::killpg(nix::unistd::Pid::from_raw(id), nix::sys::signal::Signal::SIGKILL);
                }
                let _ = child.kill();
                let _ = child.wait();
                return Err("stopped: the build ran too long".into());
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

/// The first error of a TeX log written with `-file-line-error`: `chapters/a.tex:12: Undefined control sequence.`
fn first_error(log: &str) -> Option<String> {
    let mut lines = log.lines();
    while let Some(line) = lines.next() {
        if let Some(message) = line.strip_prefix("! ") {
            let at = lines.find_map(|l| l.strip_prefix("l.")?.split_whitespace().next());
            return Some(at.map_or_else(|| message.to_owned(), |at| format!("line {at}: {message}")));
        }
        let located = [".tex:", ".sty:", ".cls:", ".bbl:"].iter().any(|ending| {
            line.split_once(ending)
                .and_then(|(_, rest)| rest.split_once(": "))
                .is_some_and(|(number, _)| number.parse::<u32>().is_ok())
        });
        if located {
            return Some(line.strip_prefix("./").unwrap_or(line).to_owned());
        }
    }
    None
}

/// How a build ended.
pub type Built = Result<(), String>;

/// Who waits for the next build of each root that is being built.
static BUILDS: Mutex<BTreeMap<PathBuf, Vec<Sender<Built>>>> = Mutex::new(BTreeMap::new());

/// Who waits for the build of `folder` that starts now; `None`, and it is free again, when nobody does.
fn next_in_turn(folder: &Path) -> Option<Vec<Sender<Built>>> {
    let mut builds = BUILDS.lock().unwrap_or_else(PoisonError::into_inner);
    let waiting = builds.get_mut(folder).map(std::mem::take).unwrap_or_default();
    if waiting.is_empty() {
        builds.remove(folder);
        return None;
    }
    Some(waiting)
}

/// [`compile`] on a thread, one at a time for a preview folder.
#[must_use]
pub fn compile_in_turn(root: PathBuf, tools: TexTools) -> Receiver<Built> {
    build_in_turn(tools.folder(&root), move || compile(&root, &tools))
}

/// Runs `build` on a thread, one at a time for `folder` across all callers: a call while one runs gets the answer of one
/// more build after it, shared with every other such call.
fn build_in_turn(folder: PathBuf, work: impl Fn() -> Built + Send + 'static) -> Receiver<Built> {
    let (tx, rx) = std::sync::mpsc::channel();
    let mut builds = BUILDS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(waiting) = builds.get_mut(&folder) {
        waiting.push(tx);
        return rx;
    }
    builds.insert(folder.clone(), vec![tx]);
    drop(builds);
    std::thread::spawn(move || {
        while let Some(waiting) = next_in_turn(&folder) {
            let built = work();
            for tx in waiting {
                let _ = tx.send(built.clone());
            }
        }
    });
    rx
}

#[cfg(test)]
#[path = "tex_build_tests.rs"]
mod tests;
