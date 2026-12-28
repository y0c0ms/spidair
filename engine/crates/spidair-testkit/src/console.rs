//! A Windows console for the engine's console tests: this process allocates one, the engine is started on it (its
//! standard streams are that console's buffers, so it is a terminal), and the test writes key records into the
//! console's input buffer as a keyboard does. Also lists the processes a process started. Windows only, and the one
//! place of the test kit with Win32 FFI.

#![cfg(windows)]
#![expect(
    unsafe_code,
    reason = "Win32 console and toolhelp FFI: allocate a console, write its input records, list processes"
)]

use std::io;
use std::ptr::{null, null_mut};
use std::thread;
use std::time::Duration;

use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
use windows_sys::Win32::System::Console::{
    AllocConsole, CONSOLE_SCREEN_BUFFER_INFO, COORD, FreeConsole, GetConsoleScreenBufferInfo, INPUT_RECORD,
    INPUT_RECORD_0, KEY_EVENT_RECORD, KEY_EVENT_RECORD_0, LEFT_CTRL_PRESSED, RIGHT_ALT_PRESSED,
    ReadConsoleOutputCharacterW, SetConsoleCtrlHandler, WriteConsoleInputW,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};

/// The virtual key code of Enter (`VK_RETURN`).
const VK_RETURN: u16 = 0x0D;
/// The virtual key code of Tab (`VK_TAB`).
const VK_TAB: u16 = 0x09;
/// The virtual key code of Escape (`VK_ESCAPE`): the key record a terminal's ESC byte is on Windows.
const VK_ESCAPE: u16 = 0x1B;
/// The event type of a key record (`KEY_EVENT`), as the `EventType` field holds it.
const KEY_EVENT_TYPE: u16 = 1;

/// The input and output buffers of the console this process allocated. Dropping it frees the console.
pub struct ConsoleInput {
    input: HANDLE,
    output: HANDLE,
}

impl ConsoleInput {
    /// Allocates a console for this process (it has none of its own, or it is freed first) and opens its input buffer.
    /// The engine is started on this console (see the test), so the keys written here are the engine's input.
    ///
    /// # Errors
    /// The console cannot be allocated or its input buffer cannot be opened.
    pub fn allocate() -> io::Result<Self> {
        // SAFETY: FreeConsole takes no arguments; a failure (no console to free) is the normal case here.
        unsafe { FreeConsole() };
        // SAFETY: AllocConsole takes no arguments.
        if unsafe { AllocConsole() } == 0 {
            return Err(io::Error::last_os_error());
        }
        let input = open_console("CONIN$")?;
        let output = match open_console("CONOUT$") {
            Ok(output) => output,
            Err(error) => {
                // SAFETY: `input` came from CreateFileW and is closed once.
                unsafe { CloseHandle(input) };
                // SAFETY: as above, no arguments.
                unsafe { FreeConsole() };
                return Err(error);
            }
        };
        Ok(Self { input, output })
    }

    /// The console's text as it shows now: the non-blank rows, top to bottom, joined with ` | `. Empty when the screen
    /// cannot be read.
    pub fn screen_text(&self) -> String {
        let mut info = CONSOLE_SCREEN_BUFFER_INFO::default();
        // SAFETY: `info` is a valid out pointer; `output` is the console output handle this value owns.
        if unsafe { GetConsoleScreenBufferInfo(self.output, &raw mut info) } == 0 {
            return String::new();
        }
        let width = usize::try_from(info.dwSize.X).unwrap_or(0);
        // Row by row: a character outside the basic plane (the logo's sextants) takes two units for its one cell, so in one read
        // of the whole screen every such character moved the rows below it by one (Windows 11, 27 Dec 2026).
        (0..info.dwSize.Y)
            .map(|y| {
                let mut row = vec![0_u16; width];
                let mut read = 0_u32;
                // SAFETY: `row` holds `width` UTF-16 units, the length passed; `read` is a valid out pointer.
                let ok = unsafe {
                    ReadConsoleOutputCharacterW(
                        self.output,
                        row.as_mut_ptr(),
                        u32::try_from(row.len()).unwrap_or(0),
                        COORD { X: 0, Y: y },
                        &raw mut read,
                    )
                };
                let read = if ok == 0 { 0 } else { usize::try_from(read).unwrap_or(0) };
                String::from_utf16_lossy(row.get(..read).unwrap_or(&row))
                    .trim_end()
                    .to_owned()
            })
            .filter(|row| !row.is_empty())
            .collect::<Vec<_>>()
            .join(" | ")
    }

    /// Writes `text` in one write: every character as a key press and a key release, a newline as Enter. This is what
    /// a terminal delivers for a paste, and for keys that arrive faster than the program reads them.
    ///
    /// # Errors
    /// The write fails.
    pub fn write_keys(&self, text: &str) -> io::Result<()> {
        let records: Vec<INPUT_RECORD> = text.chars().flat_map(|ch| key_records(ch, false)).collect();
        self.write_records(&records)
    }

    /// Writes `text` in one write as a layout types its symbols with `AltGr`: each symbol (a character that is neither a
    /// letter, a digit nor a space) carries Left Ctrl and Right Alt with it, as Windows reports the key. Letters, digits
    /// and line ends are written as [`ConsoleInput::write_keys`] writes them.
    ///
    /// # Errors
    /// The write fails.
    pub fn write_altgr_keys(&self, text: &str) -> io::Result<()> {
        let records: Vec<INPUT_RECORD> = text.chars().flat_map(|ch| key_records(ch, true)).collect();
        self.write_records(&records)
    }

    /// Presses one key: its key down and key up, with the virtual key `vk`, the character `ch` (`'\0'` for none) and the
    /// control-key state `control` (the console's mask, such as `LEFT_CTRL_PRESSED`).
    ///
    /// # Errors
    /// The write fails.
    pub fn press_key(&self, vk: u16, ch: char, control: u32) -> io::Result<()> {
        let unicode = u16::try_from(u32::from(ch)).unwrap_or(0);
        self.write_records(&[
            key_record(vk, unicode, control, true),
            key_record(vk, unicode, control, false),
        ])
    }

    /// Types `text` one key at a time, `gap` apart: each key is written on its own, as a typist's keys are.
    ///
    /// # Errors
    /// A write fails.
    pub fn type_keys(&self, text: &str, gap: Duration) -> io::Result<()> {
        for ch in text.chars() {
            self.write_records(&key_records(ch, false))?;
            thread::sleep(gap);
        }
        Ok(())
    }

    fn write_records(&self, records: &[INPUT_RECORD]) -> io::Result<()> {
        let mut written = 0_u32;
        let count = u32::try_from(records.len()).map_err(io::Error::other)?;
        // SAFETY: `records` holds `count` initialised key records and `written` is a valid out pointer for the call.
        let ok = unsafe { WriteConsoleInputW(self.input, records.as_ptr(), count, &raw mut written) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        if written != count {
            return Err(io::Error::other(format!(
                "{written} of {count} console records written"
            )));
        }
        Ok(())
    }
}

impl Drop for ConsoleInput {
    fn drop(&mut self) {
        // SAFETY: both handles came from CreateFileW in `allocate` and are closed once; FreeConsole takes no arguments.
        unsafe {
            CloseHandle(self.input);
            CloseHandle(self.output);
            FreeConsole();
        }
    }
}

/// Clears this process's Ctrl+C ignore. A process that ignores Ctrl+C hands the ignore to every child it starts, so a shell
/// started from it ignores `^C` too: the CI runner's test process does, and its PowerShell then never saw the interrupt.
/// Unix children get their `SIGINT` back at exec (portable-pty resets it), Windows children do not.
pub fn allow_ctrl_c() -> io::Result<()> {
    // SAFETY: a NULL handler routine with FALSE only removes the ignore; no pointer is passed.
    if unsafe { SetConsoleCtrlHandler(None, 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Opens a console buffer of this process's console by its device name (`CONIN$` or `CONOUT$`).
fn open_console(name: &str) -> io::Result<HANDLE> {
    let name: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `name` is a NUL-terminated UTF-16 string that lives for the call; the other arguments are plain.
    let handle = unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null(),
            OPEN_EXISTING,
            0,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    Ok(handle)
}

/// The key down and key up records of one character, as a keyboard sends them and as `ConPTY` delivers a line end (measured:
/// a CR is an Enter key, an LF is an Enter key with Control set). An escape character is Escape (the first byte of a
/// bracketed-paste marker). A letter or digit has its upper-case code as the virtual key; any other character has none
/// (0), because some codes are keys of their own (`.` is `VK_DELETE`, `-` is `VK_INSERT`): the program reads the
/// character itself. With `altgr`, a symbol also carries Left Ctrl and Right Alt (see [`ConsoleInput::write_altgr_keys`]).
fn key_records(ch: char, altgr: bool) -> [INPUT_RECORD; 2] {
    let mut control = 0;
    let (vk, unicode) = if matches!(ch, '\n' | '\r') {
        if ch == '\n' {
            control = LEFT_CTRL_PRESSED;
        }
        (VK_RETURN, u16::try_from(u32::from('\r')).unwrap_or(0))
    } else if ch == '\t' {
        (VK_TAB, u16::try_from(u32::from('\t')).unwrap_or(0))
    } else if ch == '\u{1b}' {
        (VK_ESCAPE, u16::try_from(u32::from(ch)).unwrap_or(0))
    } else {
        let vk = if ch.is_ascii_alphanumeric() {
            u16::try_from(u32::from(ch.to_ascii_uppercase())).unwrap_or(0)
        } else {
            0
        };
        if altgr && !ch.is_ascii_alphanumeric() && !ch.is_whitespace() {
            control = LEFT_CTRL_PRESSED | RIGHT_ALT_PRESSED;
        }
        (vk, u16::try_from(u32::from(ch)).unwrap_or(0))
    };
    [
        key_record(vk, unicode, control, true),
        key_record(vk, unicode, control, false),
    ]
}

fn key_record(vk: u16, unicode: u16, control: u32, down: bool) -> INPUT_RECORD {
    INPUT_RECORD {
        EventType: KEY_EVENT_TYPE,
        Event: INPUT_RECORD_0 {
            KeyEvent: KEY_EVENT_RECORD {
                bKeyDown: i32::from(down),
                wRepeatCount: 1,
                wVirtualKeyCode: vk,
                wVirtualScanCode: 0,
                uChar: KEY_EVENT_RECORD_0 { UnicodeChar: unicode },
                dwControlKeyState: control,
            },
        },
    }
}

/// The ids of the processes whose parent is `parent` and whose image is `image` (a file name such as `spidair.exe`,
/// compared without case).
///
/// # Errors
/// The process snapshot cannot be taken.
pub fn child_pids(parent: u32, image: &str) -> io::Result<Vec<u32>> {
    // SAFETY: the flags and the process id are plain values; the handle is closed below.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let mut children = Vec::new();
    let mut entry = PROCESSENTRY32W {
        dwSize: u32::try_from(size_of::<PROCESSENTRY32W>()).unwrap_or(0),
        ..PROCESSENTRY32W::default()
    };
    // SAFETY: `entry` is a valid PROCESSENTRY32W whose dwSize is set; the snapshot handle is valid.
    let mut more = unsafe { Process32FirstW(snapshot, &raw mut entry) } != 0;
    while more {
        let name = exe_name(&entry.szExeFile);
        if entry.th32ParentProcessID == parent && name.eq_ignore_ascii_case(image) {
            children.push(entry.th32ProcessID);
        }
        // SAFETY: as for Process32FirstW.
        more = unsafe { Process32NextW(snapshot, &raw mut entry) } != 0;
    }
    // SAFETY: the snapshot handle came from CreateToolhelp32Snapshot and is closed once.
    unsafe { CloseHandle(snapshot) };
    Ok(children)
}

/// The NUL-terminated UTF-16 image name as a `String`.
fn exe_name(units: &[u16]) -> String {
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}
