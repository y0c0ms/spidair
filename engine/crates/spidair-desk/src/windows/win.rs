//! The calls into Windows. Window handles are only names: a call on a window that is gone fails and changes nothing. All input goes
//! as messages to the browser's own windows, never to the system.

use std::ffi::c_void;
use std::time::Duration;

use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{
    HANDLE, HANDLE_FLAG_INHERIT, HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, SetHandleInformation, WPARAM,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
    D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
    ID3D11Texture2D,
};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, GetDoubleClickTime, MAPVK_VK_TO_VSC, MapVirtualKeyW, ReleaseCapture, SetActiveWindow, SetCapture,
    SetFocus, SetKeyboardState, VkKeyScanW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CWP_SKIPDISABLED, CWP_SKIPINVISIBLE, ChildWindowFromPointEx, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, EnumWindows, GUITHREADINFO, GW_OWNER, GWLP_HWNDPARENT, GetClassNameW, GetCursor, GetCursorPos,
    GetForegroundWindow, GetGUIThreadInfo, GetSystemMetrics, GetWindow, GetWindowRect, GetWindowTextLengthW,
    GetWindowThreadProcessId, HTCLIENT, HTCLOSE, IDC_APPSTARTING, IDC_CROSS, IDC_HAND, IDC_HELP, IDC_IBEAM, IDC_NO,
    IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, IDC_WAIT, IsWindowVisible, LoadCursorW, MSG,
    PM_REMOVE, PeekMessageW, PostMessageW, RegisterClassW, SM_XVIRTUALSCREEN, SMTO_ABORTIFHUNG, SPI_GETWORKAREA,
    SW_SHOWNOACTIVATE, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOZORDER, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    SendMessageTimeoutW, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, SystemParametersInfoW,
    TranslateMessage, WM_CHAR, WM_CLOSE, WM_HSCROLL, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MBUTTONDBLCLK, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_NCHITTEST, WM_NULL, WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_VSCROLL,
    WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{BOOL, IInspectable, Interface as _, PCWSTR, Result, factory, w};

use crate::strokes::Place;
use crate::{Button, Mods};

/// How long a window may take to say what is at a point, in milliseconds.
const PATIENCE: u32 = 200;
/// How many questions a window answers before it is taken to have read a key: the press, its character, the release, and a few moves
/// of the mouse between them.
const ROUNDS: usize = 8;
/// How deep windows lie in each other or own each other at most.
const DEEP: usize = 12;
/// One step of a wheel.
const NOTCH: i32 = 120;
/// How far beside the screens the windows are while they have no cloak.
const BESIDE: i32 = 200;

/// Sets up a thread that calls Windows: places are in the screens' own pixels.
pub(super) fn enter_thread() {
    // SAFETY: both set up this thread, which nothing else uses.
    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok();
    }
}

/// The place of the display's corner while its windows are cloaked: on the main screen, so that menus open where there is room.
pub(super) fn corner() -> (i32, i32) {
    let mut area = RECT::default();
    let none = SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0);
    // SAFETY: the answer is a RECT, and `area` is one.
    unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, Some((&raw mut area).cast()), none) }.ok();
    (area.left, area.top)
}

/// A place that is on no screen for a window this wide.
pub(super) fn beside_the_screens(width: i32) -> (i32, i32) {
    // SAFETY: no pointers.
    let left = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
    (left - width - BESIDE, corner().1)
}

/// The time within which two presses are a double click.
pub(super) fn double_click() -> Duration {
    // SAFETY: no pointers.
    Duration::from_millis(unsafe { GetDoubleClickTime() }.into())
}

/// Answers what Windows and the browser ask this thread's window.
pub(super) fn pump() {
    let mut message = MSG::default();
    // SAFETY: `message` is a valid place for each message and is given on as it came.
    unsafe {
        while PeekMessageW(&raw mut message, None, 0, 0, PM_REMOVE).as_bool() {
            _ = TranslateMessage(&raw const message);
            DispatchMessageW(&raw const message);
        }
    }
}

/// The window that has the operator's keyboard.
pub(super) fn front() -> Option<Handle> {
    // SAFETY: no pointers.
    let front = unsafe { GetForegroundWindow() };
    (!front.is_invalid()).then_some(Handle(front))
}

/// Lets the programs this one starts inherit a handle.
pub(super) fn hand_down(handle: *mut c_void) -> std::io::Result<()> {
    // SAFETY: the caller's handle is a live one, and only its flag changes.
    unsafe { SetHandleInformation(HANDLE(handle), HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT) }?;
    Ok(())
}

/// See [`super::screen_pointer`].
pub(super) fn screen_pointer() -> Option<(i32, i32)> {
    let mut point = POINT::default();
    // SAFETY: `point` is a valid place for the answer.
    unsafe { GetCursorPos(&raw mut point) }.ok()?;
    Some((point.x, point.y))
}

/// Lets go of the mouse that [`Handle::hold_mouse`] took.
pub(super) fn release_mouse() {
    // SAFETY: no pointers.
    unsafe { ReleaseCapture() }.ok();
}

/// Holds these modifiers in the keyboard state that this thread and the browser share (see [`Host::adopt`]). It is not the
/// operator's keyboard.
pub(super) fn hold(mods: Mods) {
    /// The numbers of a modifier: any of its keys, and the left one.
    const SHIFT: [usize; 2] = [0x10, 0xa0];
    const CTRL: [usize; 2] = [0x11, 0xa2];
    const ALT: [usize; 2] = [0x12, 0xa4];
    let mut keys = [0_u8; 256];
    for (held, numbers) in [(mods.shift, SHIFT), (mods.ctrl, CTRL), (mods.alt, ALT)] {
        for number in numbers {
            keys[number] = if held { 0x80 } else { 0 };
        }
    }
    // SAFETY: the array has the 256 keys the call reads.
    unsafe { SetKeyboardState(&keys) }.ok();
}

/// Where the operator's keyboard has a character.
pub(super) fn place_of(c: char) -> Option<Place> {
    let unit = u16::try_from(u32::from(c)).ok()?;
    // SAFETY: no pointers.
    let [code, held] = unsafe { VkKeyScanW(unit) }.to_le_bytes();
    (code != u8::MAX || held != u8::MAX).then_some((code, held))
}

/// The CSS name of the pointer the browser shows.
pub(super) fn pointer() -> Option<&'static str> {
    // SAFETY: no pointers.
    let now = unsafe { GetCursor() };
    let known = [
        (IDC_HAND, "pointer"),
        (IDC_IBEAM, "text"),
        (IDC_CROSS, "crosshair"),
        (IDC_WAIT, "wait"),
        (IDC_APPSTARTING, "progress"),
        (IDC_HELP, "help"),
        (IDC_NO, "not-allowed"),
        (IDC_SIZEALL, "move"),
        (IDC_SIZEWE, "ew-resize"),
        (IDC_SIZENS, "ns-resize"),
        (IDC_SIZENWSE, "nwse-resize"),
        (IDC_SIZENESW, "nesw-resize"),
    ];
    known.into_iter().find_map(|(cursor, name)| {
        // SAFETY: the names are those of Windows' own pointers.
        let is_it = unsafe { LoadCursorW(None, cursor) }.is_ok_and(|cursor| cursor == now);
        is_it.then_some(name)
    })
}

/// The windows for which `is_wanted` says so, the front one first.
fn windows_where(is_wanted: &dyn Fn(HWND) -> bool) -> Vec<Handle> {
    struct Search<'a> {
        is_wanted: &'a dyn Fn(HWND) -> bool,
        found: Vec<Handle>,
    }
    extern "system" fn each(window: HWND, search: LPARAM) -> BOOL {
        // SAFETY: `search` is the pointer given to EnumWindows below, which calls this only while it runs.
        let search = unsafe { &mut *(search.0 as *mut Search<'_>) };
        if (search.is_wanted)(window) {
            search.found.push(Handle(window));
        }
        true.into()
    }
    let mut search = Search {
        is_wanted,
        found: Vec::new(),
    };
    // SAFETY: `search` outlives the call, and `each` is the only one that uses it meanwhile.
    unsafe { EnumWindows(Some(each), LPARAM((&raw mut search) as isize)) }.ok();
    search.found
}

fn process_of(window: HWND) -> u32 {
    let mut process = 0;
    // SAFETY: `process` is a valid place for the answer.
    unsafe { GetWindowThreadProcessId(window, Some(&raw mut process)) };
    process
}

fn owner_of(window: HWND) -> Option<HWND> {
    // SAFETY: no pointers.
    unsafe { GetWindow(window, GW_OWNER) }
        .ok()
        .filter(|owner| !owner.is_invalid())
}

fn class_of(window: HWND) -> String {
    let mut name = [0; 64];
    // SAFETY: the buffer lives over the call, which gets its length.
    let length = unsafe { GetClassNameW(window, &mut name) };
    let name = name.get(..usize::try_from(length).unwrap_or(0));
    String::from_utf16_lossy(name.unwrap_or_default())
}

fn area_of(window: HWND) -> Option<RECT> {
    let mut area = RECT::default();
    // SAFETY: `area` is a valid place for the answer.
    unsafe { GetWindowRect(window, &raw mut area) }.ok()?;
    Some(area)
}

/// The windows of the process that nobody owns yet. The browser makes each a while before it shows it.
pub(super) fn strangers(process: u32) -> Vec<Handle> {
    windows_where(&|window| {
        process_of(window) == process && owner_of(window).is_none() && class_of(window).starts_with("Chrome_WidgetWin")
    })
}

/// See [`super::ask_to_close`].
pub(super) fn ask_to_close(process: u32) -> bool {
    let windows = windows_where(&|window| process_of(window) == process && has_title(window) && is_shown(window));
    for window in &windows {
        window.close();
    }
    !windows.is_empty()
}

fn has_title(window: HWND) -> bool {
    // SAFETY: no pointers.
    unsafe { GetWindowTextLengthW(window) > 0 }
}

fn is_shown(window: HWND) -> bool {
    // SAFETY: no pointers.
    unsafe { IsWindowVisible(window) }.as_bool()
}

/// The two halves of a message's parameter.
fn pair(low: i32, high: i32) -> isize {
    // Each half is a number of 16 bits with its sign.
    let half = |value: i32| u32::from_le_bytes(value.to_le_bytes()) & 0xffff;
    isize::try_from(i32::from_le_bytes((half(high) << 16 | half(low)).to_le_bytes())).unwrap_or(0)
}

/// What the mouse messages say is held.
fn held_bits(held: &[Button], mods: Mods) -> i32 {
    let button = |button: &Button| match button {
        Button::Left => 0x1,
        Button::Right => 0x2,
        Button::Middle => 0x10,
    };
    held.iter().map(button).sum::<i32>() + i32::from(mods.shift) * 0x4 + i32::from(mods.ctrl) * 0x8
}

/// spidair's own window, cloaked, the owner of the browser's.
pub(super) struct Host(HWND);

impl Host {
    pub(super) fn new() -> Result<Self> {
        extern "system" fn answer(window: HWND, message: u32, one: WPARAM, two: LPARAM) -> LRESULT {
            // SAFETY: the message is given on as it came.
            unsafe { DefWindowProcW(window, message, one, two) }
        }
        let name = w!("spidair-browser");
        // SAFETY: the class and its name live as long as the program, and the window belongs to this thread.
        let window = unsafe {
            let program = GetModuleHandleW(None)?;
            let class = WNDCLASSW {
                lpfnWndProc: Some(answer),
                hInstance: program.into(),
                lpszClassName: name,
                ..WNDCLASSW::default()
            };
            // A second display of this process finds the class there.
            RegisterClassW(&raw const class);
            let style = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            CreateWindowExW(
                style,
                name,
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(program.into()),
                None,
            )?
        };
        let host = Self(window);
        host.cloak(true);
        // SAFETY: no pointers. Cloaked, it is on no screen.
        _ = unsafe { ShowWindow(window, SW_SHOWNOACTIVATE) };
        Ok(host)
    }

    /// Cloaks this window and with it all that it owns, or not.
    pub(super) fn cloak(&self, on: bool) {
        let on = BOOL::from(on);
        let size = u32::try_from(size_of::<BOOL>()).unwrap_or(0);
        // SAFETY: the attribute is a BOOL, and `on` is one of the size that is given.
        unsafe { DwmSetWindowAttribute(self.0, DWMWA_CLOAK, (&raw const on).cast(), size) }.ok();
    }

    /// Makes this window the owner of `window`. The browser's thread and this one share their keyboard state from then on, not the
    /// operator's.
    pub(super) fn adopt(&self, window: Handle) {
        // SAFETY: no pointers; the owner is a window of this thread.
        unsafe {
            SetWindowLongPtrW(window.0, GWLP_HWNDPARENT, self.0.0 as isize);
            let thread = GetWindowThreadProcessId(window.0, None);
            _ = AttachThreadInput(GetCurrentThreadId(), thread, true);
        }
    }

    /// The shown windows this one owns, and those that they own: the front one first.
    pub(super) fn family(&self) -> Vec<Handle> {
        windows_where(&|window| is_shown(window) && Handle(window).has_owner(self) && !is_tiny(window))
    }
}

fn is_tiny(window: HWND) -> bool {
    area_of(window).is_none_or(|area| area.right - area.left < 2 || area.bottom - area.top < 2)
}

impl Drop for Host {
    fn drop(&mut self) {
        // SAFETY: the window belongs to this thread and is not used after this.
        unsafe { DestroyWindow(self.0) }.ok();
    }
}

/// What is at a point of a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Hit {
    Inside,
    /// Its button that closes it.
    Close,
    /// Its title or its edge.
    Edge,
}

/// A place on the screens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Area {
    pub(super) corner: (i32, i32),
    pub(super) size: (i32, i32),
}

/// A window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Handle(HWND);

impl Handle {
    pub(super) fn number(self) -> isize {
        self.0.0 as isize
    }

    pub(super) fn from_number(number: isize) -> Self {
        Self(HWND(number as *mut c_void))
    }

    /// Whether the chain of its owners ends at `host`.
    pub(super) fn has_owner(self, host: &Host) -> bool {
        std::iter::successors(owner_of(self.0), |window| owner_of(*window))
            .take(DEEP)
            .any(|owner| owner == host.0)
    }

    /// A browser window, not one of its menus.
    pub(super) fn has_tabs(self, host: &Host) -> bool {
        owner_of(self.0) == Some(host.0) && has_title(self.0)
    }

    pub(super) fn is_dialog(self) -> bool {
        class_of(self.0) == "#32770"
    }

    pub(super) fn corner(self) -> Option<(i32, i32)> {
        area_of(self.0).map(|area| (area.left, area.top))
    }

    pub(super) fn contains(self, (x, y): (i32, i32)) -> bool {
        area_of(self.0).is_some_and(|area| (area.left..area.right).contains(&x) && (area.top..area.bottom).contains(&y))
    }

    pub(super) fn area(self) -> Option<Area> {
        area_of(self.0).map(|area| Area {
            corner: (area.left, area.top),
            size: (area.right - area.left, area.bottom - area.top),
        })
    }

    /// Puts it there.
    pub(super) fn put(self, to: Area) {
        let how = SWP_NOZORDER | SWP_NOACTIVATE;
        // SAFETY: no pointers.
        unsafe { SetWindowPos(self.0, None, to.corner.0, to.corner.1, to.size.0, to.size.1, how) }.ok();
    }

    /// Puts a dialog in the middle of the display, no larger than that.
    pub(super) fn centre(self, corner: (i32, i32), size: (i32, i32)) {
        let Some(area) = area_of(self.0) else { return };
        let (width, height) = (
            (area.right - area.left).min(size.0),
            (area.bottom - area.top).min(size.1),
        );
        let (left, top) = (corner.0 + (size.0 - width) / 2, corner.1 + (size.1 - height) / 2);
        let how = SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
        // SAFETY: no pointers. The dialog runs in another program, which is not waited for.
        unsafe { SetWindowPos(self.0, None, left, top, width, height, how) }.ok();
    }

    /// Gives it the operator's keyboard.
    pub(super) fn to_front(self) {
        // SAFETY: no pointers.
        _ = unsafe { SetForegroundWindow(self.0) };
    }

    /// Makes it the active window of the browser, which draws it so and gives it the keys. The operator's keyboard stays.
    pub(super) fn wake(self) {
        // SAFETY: no pointers.
        unsafe {
            SetActiveWindow(self.0).ok();
            if self.keyboard_holder().is_none() {
                SetFocus(Some(self.0)).ok();
            }
        }
    }

    fn thread_info(self) -> Option<GUITHREADINFO> {
        let mut info = GUITHREADINFO {
            cbSize: u32::try_from(size_of::<GUITHREADINFO>()).ok()?,
            ..GUITHREADINFO::default()
        };
        // SAFETY: `info` is a valid place for the answer and has its size set.
        unsafe { GetGUIThreadInfo(GetWindowThreadProcessId(self.0, None), &raw mut info) }.ok()?;
        Some(info)
    }

    /// Whether it is the active window of its own thread: only then the browser takes keys.
    pub(super) fn is_awake(self) -> bool {
        self.thread_info()
            .is_some_and(|info| info.hwndActive == self.0 && !info.hwndFocus.is_invalid())
    }

    /// Waits until the window has taken the messages that were posted to it: each question is answered when its thread comes to look
    /// for the next message. A window that hangs is not waited for.
    pub(super) fn wait_for_it(self) {
        for _ in 0..ROUNDS {
            let mut answer = 0;
            let (none, nothing) = (WPARAM(0), LPARAM(0));
            // SAFETY: `answer` is a valid place for the answer, and WM_NULL carries nothing.
            let sent = unsafe {
                SendMessageTimeoutW(
                    self.0,
                    WM_NULL,
                    none,
                    nothing,
                    SMTO_ABORTIFHUNG,
                    PATIENCE,
                    Some(&raw mut answer),
                )
            };
            if sent.0 == 0 {
                return;
            }
        }
    }

    /// The window that gets the keys in this one's thread.
    pub(super) fn keyboard_holder(self) -> Option<Self> {
        let holder = self.thread_info()?.hwndFocus;
        (!holder.is_invalid()).then_some(Self(holder))
    }

    /// The window that holds the mouse in this one's thread: a page while a button is down, or an open menu.
    pub(super) fn mouse_holder(self) -> Option<Self> {
        let holder = self.thread_info()?.hwndCapture;
        (!holder.is_invalid()).then_some(Self(holder))
    }

    /// Makes it hold the mouse, in the state this thread and the browser share.
    pub(super) fn hold_mouse(self) {
        // SAFETY: no pointers.
        unsafe {
            if GetCapture().is_invalid() {
                SetCapture(self.0);
            }
        }
    }

    /// What is at a point of the screens.
    pub(super) fn hit(self, at: (i32, i32)) -> Hit {
        let mut answer = 0;
        let place = LPARAM(pair(at.0, at.1));
        // SAFETY: `answer` is a valid place for the answer. A window that hangs is not waited for.
        let sent = unsafe {
            let none = WPARAM(0);
            SendMessageTimeoutW(
                self.0,
                WM_NCHITTEST,
                none,
                place,
                SMTO_ABORTIFHUNG,
                PATIENCE,
                Some(&raw mut answer),
            )
        };
        match u32::try_from(answer) {
            _ if sent.0 == 0 => Hit::Inside,
            Ok(HTCLIENT) => Hit::Inside,
            Ok(HTCLOSE) => Hit::Close,
            _ => Hit::Edge,
        }
    }

    /// The innermost window at a point of the screens.
    pub(super) fn deepest(self, at: (i32, i32)) -> Self {
        let inner = |window: &HWND| {
            let point = client_point(*window, at);
            // SAFETY: no pointers.
            let child = unsafe { ChildWindowFromPointEx(*window, point, CWP_SKIPINVISIBLE | CWP_SKIPDISABLED) };
            (!child.is_invalid() && child != *window).then_some(child)
        };
        let deepest = std::iter::successors(Some(self.0), inner).take(DEEP).last();
        deepest.map_or(self, Self)
    }

    fn post(self, message: u32, one: isize, two: isize) {
        // SAFETY: none of the messages this module posts carries a pointer.
        unsafe { PostMessageW(Some(self.0), message, WPARAM(one.cast_unsigned()), LPARAM(two)) }.ok();
    }

    pub(super) fn close(self) {
        self.post(WM_CLOSE, 0, 0);
    }

    pub(super) fn mouse_move(self, at: (i32, i32), held: &[Button], mods: Mods) {
        let point = client_point(self.0, at);
        self.post(WM_MOUSEMOVE, pair(held_bits(held, mods), 0), pair(point.x, point.y));
    }

    /// Presses a button (`down`), the second time of a double click (`twice`), or lets go of it.
    pub(super) fn mouse_button(
        self,
        at: (i32, i32),
        (button, down, twice): (Button, bool, bool),
        held: &[Button],
        mods: Mods,
    ) {
        let [first, second, up] = match button {
            Button::Left => [WM_LBUTTONDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONUP],
            Button::Middle => [WM_MBUTTONDOWN, WM_MBUTTONDBLCLK, WM_MBUTTONUP],
            Button::Right => [WM_RBUTTONDOWN, WM_RBUTTONDBLCLK, WM_RBUTTONUP],
        };
        let message = match (down, twice) {
            (true, false) => first,
            (true, true) => second,
            (false, _) => up,
        };
        let point = client_point(self.0, at);
        self.post(message, pair(held_bits(held, mods), 0), pair(point.x, point.y));
    }

    /// Turns the wheel at a point of the screens.
    pub(super) fn turn_wheel(self, at: (i32, i32), (right, down): (i32, i32), mods: Mods) {
        for (message, steps) in [(WM_MOUSEWHEEL, -down), (WM_MOUSEHWHEEL, right)] {
            if steps != 0 {
                self.post(message, pair(held_bits(&[], mods), steps * NOTCH), pair(at.0, at.1));
            }
        }
    }

    /// Scrolls it by lines, wherever the mouse is.
    pub(super) fn scroll(self, (right, down): (i32, i32)) {
        for (message, steps) in [(WM_VSCROLL, down), (WM_HSCROLL, right)] {
            for _ in 0..steps.unsigned_abs() {
                // A line back or on.
                self.post(message, isize::from(steps > 0), 0);
            }
        }
    }

    /// Presses a key and lets go of it. `second`: it is one of the second block; `menu`: alt is held.
    pub(super) fn press_key(self, code: u16, second: bool, menu: bool) {
        // SAFETY: no pointers.
        let scan = unsafe { MapVirtualKeyW(code.into(), MAPVK_VK_TO_VSC) };
        let bits = 1 | scan << 16 | u32::from(second) << 24 | u32::from(menu) << 29;
        // The bits say that the key was down, and that it goes up.
        let up = bits | 0b11 << 30;
        let two = |bits: u32| isize::try_from(bits.cast_signed()).unwrap_or(0);
        let code = isize::try_from(code).unwrap_or(0);
        let [press, release] = if menu {
            [WM_SYSKEYDOWN, WM_SYSKEYUP]
        } else {
            [WM_KEYDOWN, WM_KEYUP]
        };
        self.post(press, code, two(bits));
        self.post(release, code, two(up));
    }

    /// Writes a character that no key gives.
    pub(super) fn write(self, c: char) {
        for unit in c.encode_utf16(&mut [0; 2]) {
            self.post(WM_CHAR, isize::try_from(*unit).unwrap_or(0), 1);
        }
    }
}

/// A point of the screens, seen from a window's inner corner.
fn client_point(window: HWND, at: (i32, i32)) -> POINT {
    let mut point = POINT { x: at.0, y: at.1 };
    // SAFETY: `point` is read and written in place.
    _ = unsafe { ScreenToClient(window, &raw mut point) };
    point
}

/// Reads windows' pixels.
pub(super) struct Camera {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    shared: IDirect3DDevice,
    /// Where the processor can read a picture, and its size.
    stage: Option<(ID3D11Texture2D, u32, u32)>,
}

/// One window being read.
pub(super) struct Reel {
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    size: SizeInt32,
}

impl Drop for Reel {
    fn drop(&mut self) {
        self.session.Close().ok();
        self.pool.Close().ok();
    }
}

/// How many pictures Windows keeps ready.
const READY: i32 = 2;
const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;

impl Camera {
    /// # Errors
    /// There is no graphics device, or this Windows has no capture.
    pub(super) fn open() -> Result<Self> {
        let (device, context) = open_device(D3D_DRIVER_TYPE_HARDWARE).or_else(|_| open_device(D3D_DRIVER_TYPE_WARP))?;
        // SAFETY: the device is a live one.
        let shared: IInspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&device.cast::<IDXGIDevice>()?)? };
        if !GraphicsCaptureSession::IsSupported()? {
            return Err(windows::core::Error::empty());
        }
        Ok(Self {
            device,
            context,
            shared: shared.cast()?,
            stage: None,
        })
    }

    /// Starts to read a window; `on_picture` is called, from another thread, when there is a new one.
    pub(super) fn film(&self, window: isize, on_picture: impl Fn() + Send + Sync + 'static) -> Result<Reel> {
        let window = HWND(window as *mut c_void);
        // SAFETY: a window that is gone gives an error.
        let item: GraphicsCaptureItem =
            unsafe { factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?.CreateForWindow(window)? };
        let size = item.Size()?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&self.shared, FORMAT, READY, size)?;
        let handler = TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(move |_, _| {
            on_picture();
            Ok(())
        });
        pool.FrameArrived(&handler)?;
        let session = pool.CreateCaptureSession(&item)?;
        session.SetIsCursorCaptureEnabled(false).ok();
        session.StartCapture()?;
        Ok(Reel { pool, session, size })
    }

    /// The newest picture of a window: its width, its height and its pixels. Nothing when there is no new one; an error when the
    /// window has another size now, so that it must be filmed anew.
    pub(super) fn develop(&mut self, reel: &Reel) -> Result<Option<(u32, u32, Vec<u8>)>> {
        let mut newest: Option<Direct3D11CaptureFrame> = None;
        while let Ok(frame) = reel.pool.TryGetNextFrame() {
            // Windows has two places for pictures, and each is taken until it is given back in so many words.
            if let Some(before) = newest.replace(frame) {
                before.Close().ok();
            }
        }
        let Some(frame) = newest else { return Ok(None) };
        let picture = self.print(&frame, reel.size);
        frame.Close().ok();
        picture
    }

    fn print(&mut self, frame: &Direct3D11CaptureFrame, size: SizeInt32) -> Result<Option<(u32, u32, Vec<u8>)>> {
        if frame.ContentSize()? != size {
            return Err(windows::core::Error::empty());
        }
        let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        // SAFETY: the surface of a frame is a texture of this device.
        let texture: ID3D11Texture2D = unsafe { access.GetInterface() }?;
        Ok(self.read(&texture))
    }

    fn read(&mut self, texture: &ID3D11Texture2D) -> Option<(u32, u32, Vec<u8>)> {
        let mut about = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `about` is a valid place for the answer.
        unsafe { texture.GetDesc(&raw mut about) };
        let (width, height) = (about.Width, about.Height);
        if self.stage.as_ref().is_none_or(|(_, w, h)| (*w, *h) != (width, height)) {
            let wanted = D3D11_TEXTURE2D_DESC {
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0.cast_unsigned(),
                MiscFlags: 0,
                ..about
            };
            let mut stage = None;
            // SAFETY: the description is whole, and `stage` is a valid place for the texture.
            unsafe {
                self.device
                    .CreateTexture2D(&raw const wanted, None, Some(&raw mut stage))
            }
            .ok()?;
            self.stage = Some((stage?, width, height));
        }
        let (stage, ..) = self.stage.as_ref()?;
        let line = width as usize * 4;
        let mut pixels = Vec::with_capacity(line * height as usize);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: both textures have the same size and format. While it is mapped the stage has `height` rows of `RowPitch` bytes
        // each at `pData`, of which the first `line` are pixels; it is unmapped after the last row was copied.
        unsafe {
            self.context.CopyResource(stage, texture);
            self.context
                .Map(stage, 0, D3D11_MAP_READ, 0, Some(&raw mut mapped))
                .ok()?;
            for row in 0..height as usize {
                let start = mapped.pData.cast::<u8>().add(row * mapped.RowPitch as usize);
                pixels.extend_from_slice(std::slice::from_raw_parts(start, line));
            }
            self.context.Unmap(stage, 0);
        }
        Some((width, height, pixels))
    }
}

fn open_device(kind: D3D_DRIVER_TYPE) -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let (mut device, mut context) = (None, None);
    let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
    // SAFETY: both places are valid for the answers.
    unsafe {
        D3D11CreateDevice(
            None,
            kind,
            HMODULE::default(),
            flags,
            None,
            D3D11_SDK_VERSION,
            Some(&raw mut device),
            None,
            Some(&raw mut context),
        )?;
    }
    device.zip(context).ok_or_else(windows::core::Error::empty)
}
