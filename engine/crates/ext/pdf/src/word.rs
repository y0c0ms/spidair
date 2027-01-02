//! A Word file on show in the PDF tab (documents written together): `LibreOffice` draws it as a PDF in a folder of the
//! agent dir, with the agent's open proposals written into that copy as tracked changes. The proposals are kept beside the
//! file (`<name>.proposals.json`); the file itself is written only on the operator's `y`, read again at that moment.

use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use spidair_tui::panel::edit::Proposal;

use crate::docx;

/// How long `LibreOffice` may take to draw a file.
const DRAW_WITHIN: Duration = Duration::from_mins(2);
/// The largest Word file that is read.
const FILE_BYTES: u64 = 32 * 1024 * 1024;

/// A file's length and modified time: a change draws it again.
pub(crate) type Stamp = Option<(u64, Option<SystemTime>)>;

pub(crate) fn stamp_of(path: &Path) -> Stamp {
    fs::metadata(path).ok().map(|m| (m.len(), m.modified().ok()))
}

/// The open Word file.
#[derive(Debug)]
pub(crate) struct Word {
    pub(crate) file: PathBuf,
    /// Where its drawn copy lies.
    dir: PathBuf,
    pub(crate) proposals: Vec<Proposal>,
    pub(crate) current: usize,
    /// When the drawing on screen came.
    pub(crate) since: Option<Instant>,
    /// The proposal the drawing on screen shows for sure: the only one `y` may write.
    pub(crate) on_screen: Option<Proposal>,
    /// What the page shows at that proposal's change: its words, deleted and new, with a few around them.
    pub(crate) place: String,
    /// When the view first drew that place.
    pub(crate) seen: Option<Instant>,
    /// Whether the drawing on disk has proposals in it.
    pub(crate) marked: bool,
    /// The file as it was last drawn.
    pub(crate) stamp: Stamp,
    /// The drawing that runs, and whether another has to follow it.
    drawing: Option<Receiver<Result<Drawn, String>>>,
    again: bool,
    /// Whether to go to the change when the drawing is there.
    pub(crate) go: bool,
}

impl Word {
    /// The Word file at `file`, its drawn copy under `store`, with the proposals kept beside it.
    pub(crate) fn new(file: &Path, store: &Path) -> Self {
        // One folder per file: FNV-1a of its path.
        let hash = file
            .as_os_str()
            .as_encoded_bytes()
            .iter()
            .fold(0xcbf2_9ce4_8422_2325_u64, |hash, &byte| {
                (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
            });
        let kept = sidecar(file);
        let proposals = plain(&kept)
            .then(|| fs::read_to_string(kept).ok())
            .flatten()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        Self {
            file: file.to_path_buf(),
            dir: store.join(format!("{hash:016x}")),
            proposals,
            current: 0,
            since: None,
            on_screen: None,
            place: String::new(),
            seen: None,
            marked: false,
            go: false,
            stamp: None,
            drawing: None,
            again: false,
        }
    }

    /// Makes the next [`Self::drawn`] answer a drawing with its first change at `first`.
    #[cfg(test)]
    pub(crate) fn answer_drawing(&mut self, pdf: PathBuf, first: Option<(Proposal, String)>) {
        let (tx, rx) = channel();
        let _ = tx.send(Ok(Drawn {
            pdf,
            first,
            marked: true,
        }));
        self.drawing = Some(rx);
    }

    pub(crate) fn drawing(&self) -> bool {
        self.drawing.is_some()
    }

    /// Draws the file as it is now with the proposals in it, on a thread.
    pub(crate) fn draw(&mut self) {
        if self.drawing.is_some() {
            self.again = true;
            return;
        }
        self.stamp = stamp_of(&self.file);
        // The current one goes in first, so what it shows is what `y` writes to the file as it is.
        let mut proposals = self.proposals.clone();
        let first = self.current.min(proposals.len().saturating_sub(1));
        proposals.rotate_left(first);
        let (file, dir) = (self.file.clone(), self.dir.clone());
        let (tx, rx) = channel();
        std::thread::spawn(move || tx.send(draw(&file, &dir, &proposals)));
        self.drawing = Some(rx);
    }

    /// The drawn PDF, or why there is none, once the drawing is over.
    pub(crate) fn drawn(&mut self, now: Instant) -> Option<Result<PathBuf, String>> {
        let result = self.drawing.as_ref()?.try_recv().ok()?;
        self.drawing = None;
        if std::mem::take(&mut self.again) {
            self.draw();
        }
        self.since = Some(now);
        self.seen = None;
        let first = result.as_ref().ok().and_then(|drawn| drawn.first.clone());
        (self.on_screen, self.place) = first.map_or((None, String::new()), |(p, place)| (Some(p), place));
        if let Ok(drawn) = &result {
            self.marked = drawn.marked;
        }
        Some(result.map(|drawn| drawn.pdf))
    }

    /// Takes a proposal, if the file as it is now takes it. It queues behind the open ones: the current one does not
    /// change under the operator's keys.
    pub(crate) fn propose(&mut self, proposal: Proposal) -> Result<(), String> {
        docx::tracked(&read(&self.file)?, &proposal, &date(SystemTime::now()))?;
        let at = self.proposals.iter().position(|p| p.old == proposal.old);
        let at = if let Some(at) = at {
            self.proposals[at] = proposal;
            at
        } else {
            self.proposals.push(proposal);
            self.proposals.len() - 1
        };
        self.keep()?;
        if at == self.current {
            self.go = true;
            self.on_screen = None;
        }
        self.draw();
        Ok(())
    }

    /// Writes the current proposals beside the file.
    pub(crate) fn keep(&self) -> Result<(), String> {
        let kept = sidecar(&self.file);
        if fs::symlink_metadata(&kept).is_ok() && !plain(&kept) {
            return Err("the proposal is not kept: its file is not a plain file".into());
        }
        if self.proposals.is_empty() {
            let _ = fs::remove_file(kept);
            return Ok(());
        }
        let text = serde_json::to_string(&self.proposals).map_err(|e| e.to_string())?;
        replace(&kept, text.as_bytes()).map_err(|e| format!("the proposal is not kept: {e}"))
    }

    /// Writes the current proposal into the file as a tracked change.
    pub(crate) fn accept(&mut self) -> Result<(), String> {
        let proposal = self.proposals.get(self.current).ok_or("nothing is proposed")?;
        accept_on_disk(&self.file, proposal)
    }

    /// Drops the current proposal; what it was, in a few words.
    pub(crate) fn drop_current(&mut self) -> Option<String> {
        if self.current >= self.proposals.len() {
            return None;
        }
        let gone = self.proposals.remove(self.current);
        self.current = self.current.min(self.proposals.len().saturating_sub(1));
        let words: Vec<&str> = gone.new.split_whitespace().take(5).collect();
        let name = self.file.file_name().unwrap_or_default().to_string_lossy();
        Some(format!("in {name}: \"{}\"", words.join(" ")))
    }
}

fn sidecar(file: &Path) -> PathBuf {
    let mut name: OsString = file.file_name().unwrap_or_default().to_owned();
    name.push(".proposals.json");
    file.with_file_name(name)
}

fn plain(file: &Path) -> bool {
    fs::symlink_metadata(file).is_ok_and(|meta| meta.is_file() && meta.len() < 4 * 1024 * 1024)
}

pub(crate) fn read(file: &Path) -> Result<Vec<u8>, String> {
    let meta = fs::metadata(file).map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() > FILE_BYTES {
        return Err("it is not a file under 32 MB".into());
    }
    fs::read(file).map_err(|e| e.to_string())
}

/// Puts `bytes` in place of `target` in one step, keeping its permissions; a link's target is replaced, not the link.
fn replace(target: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let target = fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
    let dir = target.parent().ok_or(std::io::ErrorKind::NotFound)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(bytes)?;
    if let Ok(meta) = fs::metadata(&target) {
        temp.as_file().set_permissions(meta.permissions())?;
    }
    temp.as_file().sync_all()?;
    temp.persist(&target).map_err(|e| e.error)?;
    Ok(())
}

/// The lock file Word or `LibreOffice` leaves beside a file it has open.
fn held_open(file: &Path) -> bool {
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    // Word cuts the first two letters of a long name off its `~$` file.
    let cut: String = name.chars().skip(2).collect();
    [format!(".~lock.{name}#"), format!("~${name}"), format!("~${cut}")]
        .iter()
        .any(|lock| fs::symlink_metadata(file.with_file_name(lock)).is_ok())
}

/// Writes `proposal` into the file as it is now.
fn accept_on_disk(file: &Path, proposal: &Proposal) -> Result<(), String> {
    if fs::symlink_metadata(file).is_ok_and(|meta| meta.is_symlink()) {
        return Err("it is a link: open the file itself".into());
    }
    if held_open(file) {
        return Err("it is open in Word or LibreOffice (its lock file is there): close it, then y".into());
    }
    let before = stamp_of(file);
    let next = docx::tracked(&read(file)?, proposal, &date(SystemTime::now()))?;
    if stamp_of(file) != before {
        return Err("the file changed just now: press y again".into());
    }
    replace(file, &next).map_err(|e| e.to_string())
}

/// `LibreOffice`'s program in an absolute folder of `PATH` (one lying in the document's folder is never run), or where
/// Windows installs it.
fn office(search: &OsStr) -> Option<PathBuf> {
    let exe = format!("soffice{}", std::env::consts::EXE_SUFFIX);
    let on_path = std::env::split_paths(search)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(&exe));
    let installed = ["ProgramFiles", "ProgramFiles(x86)"]
        .into_iter()
        .filter(|_| cfg!(windows))
        .filter_map(std::env::var_os)
        .map(|root| PathBuf::from(root).join("LibreOffice").join("program").join(&exe));
    on_path.chain(installed).find(|file| file.is_file())
}

/// `path` as a `file:` URL.
fn url(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    let mut out = String::from(if text.starts_with('/') { "file://" } else { "file:///" });
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~:".contains(&byte) {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// A drawing: the PDF, the first proposal and its place when it is in it, and whether any proposal is.
#[derive(Debug)]
struct Drawn {
    pdf: PathBuf,
    first: Option<(Proposal, String)>,
    marked: bool,
}

/// The settings of the drawing's profile: no macros or active content, no links followed, and a proxy that leads
/// nowhere, so that a picture a file only links to is not fetched.
const SETTINGS: &[(&str, &str, &str)] = &[
    ("Office.Common/Security/Scripting", "MacroSecurityLevel", "3"),
    ("Office.Common/Security/Scripting", "DisableMacrosExecution", "true"),
    ("Office.Common/Security/Scripting", "DisableActiveContent", "true"),
    ("Office.Common/Security/Scripting", "BlockUntrustedRefererLinks", "true"),
    ("Office.Writer/Content/Update", "Link", "0"),
    ("Inet/Settings", "ooInetProxyType", "2"),
    ("Inet/Settings", "ooInetHTTPProxyName", "127.0.0.1"),
    ("Inet/Settings", "ooInetHTTPProxyPort", "9"),
    ("Inet/Settings", "ooInetHTTPSProxyName", "127.0.0.1"),
    ("Inet/Settings", "ooInetHTTPSProxyPort", "9"),
    ("Inet/Settings", "ooInetNoProxy", ""),
];

fn harden(profile: &Path) -> std::io::Result<()> {
    let mut xcu = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<oor:items xmlns:oor=\"http://openoffice.org/2001/registry\">\n",
    );
    for (path, name, value) in SETTINGS {
        let path = match path.strip_prefix("Inet/") {
            Some(rest) => format!("/org.openoffice.Inet/{rest}"),
            None => format!("/org.openoffice.{path}"),
        };
        let _ = writeln!(
            xcu,
            "<item oor:path=\"{path}\"><prop oor:name=\"{name}\" oor:op=\"fuse\"><value>{value}</value></prop></item>"
        );
    }
    xcu.push_str("</oor:items>\n");
    let user = profile.join("user");
    fs::create_dir_all(&user)?;
    fs::write(user.join("registrymodifications.xcu"), xcu)
}

/// One drawing at a time: two `LibreOffice` runs on one profile do not both draw.
static DRAWS: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Draws `file` with `proposals` in it into `dir`; the PDF's path is the same at every drawing.
fn draw(file: &Path, dir: &Path, proposals: &[Proposal]) -> Result<Drawn, String> {
    let program = office(&std::env::var_os("PATH").unwrap_or_default());
    draw_by(program, DRAW_WITHIN, file, dir, proposals)
}

/// [`draw`] with `program` as `LibreOffice`, given `within` to end.
fn draw_by(
    program: Option<PathBuf>,
    within: Duration,
    file: &Path,
    dir: &Path,
    proposals: &[Proposal],
) -> Result<Drawn, String> {
    let program = program.ok_or(
        "LibreOffice is not installed: Word files are drawn with it (dnf install libreoffice-writer, or libreoffice.org)",
    )?;
    let _one = DRAWS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut bytes = read(file)?;
    docx::check(&bytes)?;
    let date = date(SystemTime::now());
    // The change ids the first proposal takes: its place is read when the others are in too.
    let mut ids = None;
    let mut marked = false;
    for (i, proposal) in proposals.iter().enumerate() {
        let before = docx::last_id(&bytes)?;
        if let Ok(next) = docx::tracked(&bytes, proposal, &date) {
            bytes = next;
            marked = true;
            if i == 0 {
                ids = Some(before + 1..docx::last_id(&bytes)? + 1);
            }
        }
    }
    let first = ids.and_then(|ids| Some((proposals.first()?.clone(), docx::shown_at(&bytes, ids)?)));
    let stem = file.file_stem().unwrap_or_default();
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let work = tempfile::tempdir_in(dir).map_err(|e| e.to_string())?;
    let mut name = stem.to_os_string();
    name.push(".docx");
    let copy = work.path().join(name);
    fs::write(&copy, bytes).map_err(|e| e.to_string())?;
    let profile = dir.join("profile");
    harden(&profile).map_err(|e| format!("LibreOffice's profile is not written: {e}"))?;
    let mut command = Command::new(program);
    command
        // A profile of its own: the operator's LibreOffice is not touched, and one he has open does not take the job.
        .arg(format!("-env:UserInstallation={}", url(&profile)))
        // Read as a Word file whatever its content looks like.
        .arg("--infilter=MS Word 2007 XML")
        .args(["--headless", "--norestore", "--convert-to", "pdf", "--outdir"])
        .arg(work.path())
        .arg(&copy)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command.spawn().map_err(|e| format!("LibreOffice did not start: {e}"))?;
    let started = Instant::now();
    while child.try_wait().map_err(|e| e.to_string())?.is_none() {
        if started.elapsed() > within {
            // `soffice` starts the program that does the work: the group goes with it.
            #[cfg(unix)]
            if let Ok(id) = i32::try_from(child.id()) {
                let _ = nix::sys::signal::killpg(nix::unistd::Pid::from_raw(id), nix::sys::signal::Signal::SIGKILL);
            }
            let _ = child.kill();
            let _ = child.wait();
            return Err("LibreOffice did not draw it within two minutes".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let mut name = stem.to_os_string();
    name.push(".pdf");
    let pdf = dir.join(&name);
    fs::rename(work.path().join(&name), &pdf).map_err(|_| "LibreOffice could not draw it".to_owned())?;
    Ok(Drawn { pdf, first, marked })
}

/// `now` as `2026-12-31T19:00:00Z`.
fn date(now: SystemTime) -> String {
    let seconds = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    // Howard Hinnant's `civil_from_days`, for days after 1970.
    let z = days + 719_468;
    let era = z / 146_097;
    let day_of_era = z % 146_097;
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 { shifted + 3 } else { shifted - 9 };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

#[cfg(test)]
#[path = "word_tests.rs"]
mod tests;
