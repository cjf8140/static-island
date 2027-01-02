#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

// static-island: macOS-style notch overlay for Windows.
// Clock pill per monitor, hover expand, system stats, file drop basket,
// per-pixel click-through, tray quit.
// shortcut: no resize animation, instant expand. Add a WM_TIMER tween when polish matters.
// shortcut: no settings file; single-instance mutex + autostart Run value only.

use std::cell::RefCell;
use std::ffi::c_void;
use std::io::{Read, Write};
use std::mem::size_of;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use windows::core::{implement, w, Result, HRESULT, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{
    CoTaskMemFree, IAdviseSink, IDataObject, IDataObject_Impl, IEnumFORMATETC,
    IEnumFORMATETC_Impl, IEnumSTATDATA, STGMEDIUM, STGMEDIUM_0, DATADIR_GET, DVASPECT_CONTENT,
    FORMATETC, TYMED_HGLOBAL,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::{
    DoDragDrop, IDropSource, IDropSource_Impl, IDropTarget, IDropTarget_Impl, OleInitialize,
    RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop, CF_HDROP, CF_UNICODETEXT, DROPEFFECT,
    DROPEFFECT_COPY, DROPEFFECT_MOVE, DROPEFFECT_NONE,
};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegGetValueW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
    KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ,
};
use windows::Win32::System::SystemInformation::{
    GetLocalTime, GlobalMemoryStatusEx, MEMORYSTATUSEX,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcessId, GetSystemTimes, ReleaseMutex,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SendInput, SetCapture, TrackMouseEvent, INPUT, INPUT_0,
    INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, TME_LEAVE, TRACKMOUSEEVENT,
    VK_CONTROL, VK_LBUTTON, VK_V,
};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_DataObject, DragQueryFileW, IShellItemArray, SHCreateShellItemArrayFromIDLists,
    SHDoDragDrop, SHParseDisplayName, Shell_NotifyIconW, HDROP, NIF_ICON, NIF_MESSAGE, NIF_TIP,
    NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::*;

// OLE return codes missing from windows 0.58.
const DV_E_FORMATETC: HRESULT = HRESULT(0x80040064_u32 as i32);
const DRAGDROP_S_DROP: HRESULT = HRESULT(0x0004_0100);
const DRAGDROP_S_CANCEL: HRESULT = HRESULT(0x0004_0101);
const DRAGDROP_S_USEDEFAULTCURSORS: HRESULT = HRESULT(0x0004_0102);
const TIMER_MINUTE: usize = 1;
const TIMER_SECOND: usize = 2;
const TIMER_STATUS: usize = 3;
const TIMER_HOVER: usize = 4;
const WM_TRAY: u32 = WM_APP + 1;
// opencode traffic light: 0 service off, 1 idle, 2 busy.
static OC_STATE: AtomicU8 = AtomicU8::new(0);
// Titles of sessions currently running (shown in the expanded panel).
static OC_BUSY: Mutex<Vec<String>> = Mutex::new(Vec::new());
// windows 0.58 omits WM_MOUSELEAVE (0x02A3).
const WM_MOUSELEAVE: u32 = 0x02A3;
const TXT_CENTER: DRAW_TEXT_FORMAT = DRAW_TEXT_FORMAT(
    DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0 | DT_END_ELLIPSIS.0,
);
const TXT_LEFT: DRAW_TEXT_FORMAT = DRAW_TEXT_FORMAT(
    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0 | DT_END_ELLIPSIS.0,
);
const TXT_RIGHT: DRAW_TEXT_FORMAT = DRAW_TEXT_FORMAT(
    DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0 | DT_END_ELLIPSIS.0,
);

const COL_W: f32 = 180.0;
const COL_H: f32 = 30.0;
// 확장 패널은 접힌 필보다 넓게 잡아 통계/버튼/파일 목록을 여유 있게 배치.
const EXP_W: f32 = 300.0;
const EXP_H: f32 = 202.0; // 파일 목록 위까지의 확장 헤더 높이
const EXP_PAD_BOTTOM: f32 = 12.0;
const RADIUS: f32 = 13.0;
const ACTION_Y: f32 = 140.0;
const ACTION_H: f32 = 28.0;
const ROW_Y0: f32 = 194.0;
const ROW_H: f32 = 30.0;
const BUSY_H: f32 = 17.0; // per extra busy-session line

const DOW: [&str; 7] = ["일", "월", "화", "수", "목", "금", "토"];

struct DropFile {
    path: String,
    selected: bool,
}

// Dropped files, kept until moved out or cleared.
static BASKET: Mutex<Vec<DropFile>> = Mutex::new(Vec::new());
// Text shelf: dropped/copied snippets until removed.
static TEXTS: Mutex<Vec<String>> = Mutex::new(Vec::new());
// HWND is a raw handle; store as isize for Sync.
static BLACKOUT: Mutex<Vec<isize>> = Mutex::new(Vec::new());

fn basket_len() -> usize {
    BASKET.lock().map(|b| b.len()).unwrap_or(0)
}

fn texts_len() -> usize {
    TEXTS.lock().map(|t| t.len()).unwrap_or(0)
}

// Extra expanded-header height beyond the one busy line already reserved.
fn busy_delta() -> f32 {
    let n = OC_BUSY.lock().map(|b| b.len()).unwrap_or(0);
    n.saturating_sub(1) as f32 * BUSY_H
}

fn file_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string())
}

// Vertical layout shared by render, window sizing and hit tests.
#[derive(Clone, Copy)]
struct ExpLayout {
    dy: f32,
    file_y0: f32,
    file_visible: usize,
    file_more: bool,
    text_hdr_y: f32,
    text_y0: f32,
    text_visible: usize,
    text_more: bool,
    total_h: f32,
}

fn exp_layout(isl: &Island, n_files: usize, n_texts: usize) -> ExpLayout {
    let dy = busy_delta();
    let header = EXP_H + dy;
    let logical_h = (isl.mon.bottom - isl.mon.top) as f32 / isl.dpi;
    let mut room = ((logical_h - header - 24.0) / ROW_H).floor().max(1.0) as usize;
    // Leave a couple of rows for the text shelf header + first row.
    if n_files > 0 && n_texts > 0 {
        room = room.saturating_sub(2).max(1);
    }
    let file_visible = n_files.min(room);
    let file_more = n_files > file_visible;
    let file_rows = if n_files == 0 {
        0
    } else {
        file_visible + file_more as usize
    };
    let file_y0 = ROW_Y0 + dy;
    let file_bottom = if n_files == 0 {
        header
    } else {
        file_y0 + ROW_H * file_rows as f32
    };
    let text_hdr_y = file_bottom + 10.0;
    let text_y0 = text_hdr_y + 26.0;
    let text_room = ((logical_h - text_y0 - 24.0) / ROW_H).floor().max(1.0) as usize;
    let text_visible = n_texts.min(text_room);
    let text_more = n_texts > text_visible;
    let text_rows = if n_texts == 0 {
        0
    } else {
        text_visible + text_more as usize
    };
    let text_bottom = if n_texts == 0 {
        text_y0 + 8.0
    } else {
        text_y0 + ROW_H * text_rows as f32
    };
    ExpLayout {
        dy,
        file_y0,
        file_visible,
        file_more,
        text_hdr_y,
        text_y0,
        text_visible,
        text_more,
        total_h: text_bottom + EXP_PAD_BOTTOM,
    }
}

fn clipboard_add_text(text: &str) {
    let t = text.trim_matches('\0');
    if t.trim().is_empty() {
        return;
    }
    if let Ok(mut texts) = TEXTS.lock() {
        if !texts.iter().any(|x| x == t) {
            texts.insert(0, t.to_string());
        }
    }
}

// Dragging a selected row drags the whole selection; an unselected row drags alone.
fn drag_paths(basket: &[DropFile], row: usize) -> Vec<String> {
    match basket.get(row) {
        Some(item) if item.selected => basket
            .iter()
            .filter(|b| b.selected)
            .map(|b| b.path.clone())
            .collect(),
        Some(item) => vec![item.path.clone()],
        None => Vec::new(),
    }
}

unsafe fn hide_blackout() {
    let mut list = BLACKOUT.lock().unwrap_or_else(|e| e.into_inner());
    for raw in list.drain(..) {
        let _ = DestroyWindow(HWND(raw as *mut c_void));
    }
}

unsafe extern "system" fn blackout_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_KEYDOWN | WM_SYSKEYDOWN | WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
            hide_blackout();
            LRESULT(0)
        }
        WM_SETCURSOR => {
            // Hide the cursor on the blackout screen.
            SetCursor(HCURSOR::default());
            LRESULT(1)
        }
        WM_CLOSE => {
            hide_blackout();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe fn show_blackout() {
    {
        let mut list = BLACKOUT.lock().unwrap_or_else(|e| e.into_inner());
        list.retain(|h| IsWindow(HWND(*h as *mut c_void)).as_bool());
        if !list.is_empty() {
            return;
        }
    }
    let hinst = HINSTANCE(GetModuleHandleW(None).unwrap_or_default().0);
    let mut made: Vec<isize> = Vec::new();
    for mon in monitor_rects() {
        let (w, h) = (mon.right - mon.left, mon.bottom - mon.top);
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            w!("StaticIslandBlackout"),
            w!(""),
            WS_POPUP | WS_VISIBLE,
            mon.left,
            mon.top,
            w,
            h,
            HWND::default(),
            HMENU::default(),
            hinst,
            None,
        ) else {
            continue;
        };
        let _ = ShowWindow(hwnd, SW_SHOW);
        made.push(hwnd.0 as isize);
    }
    // Focus the primary blackout so key-down reaches it.
    if let Some(first) = made.first() {
        let _ = SetForegroundWindow(HWND(*first as *mut c_void));
    }
    *BLACKOUT.lock().unwrap_or_else(|e| e.into_inner()) = made;
}

#[derive(Clone, Copy)]
enum Press {
    Row { row: usize, x: f32, y: f32 },
    TextRow { row: usize, x: f32, y: f32 },
    ClipAdd,
    Action,
}

struct Island {
    hwnd: HWND,
    dpi: f32,
    mon: RECT,
    expanded: bool,
    hidden: bool,
    press: Option<Press>,
    dib: HBITMAP,
    dcmem: HDC,
    dib_w: i32,
    dib_h: i32,
    bits: *mut u8,
    cpu_prev: Option<(u64, u64, u64)>,
}

struct Host {
    islands: Vec<Island>,
}

thread_local! {
    static HOST: RefCell<Option<Host>> = const { RefCell::new(None) };
}

fn with_host(f: impl FnOnce(&mut Host)) {
    HOST.with(|h| {
        if let Some(host) = h.borrow_mut().as_mut() {
            f(host);
        }
    });
}

fn with_island(hwnd: HWND, f: impl FnOnce(&mut Island)) {
    with_host(|host| {
        if let Some(isl) = host.islands.iter_mut().find(|i| i.hwnd == hwnd) {
            f(isl);
        }
    });
}

unsafe fn refresh_all() {
    with_host(|host| {
        for isl in host.islands.iter_mut() {
            place(isl);
            render(isl);
        }
    });
}

fn same_rect(a: &RECT, b: &RECT) -> bool {
    a.left == b.left && a.top == b.top && a.right == b.right && a.bottom == b.bottom
}

fn window_size(isl: &Island) -> (i32, i32) {
    let (lw, lh) = if !isl.expanded {
        (COL_W, COL_H)
    } else {
        let lay = exp_layout(isl, basket_len(), texts_len());
        (EXP_W, lay.total_h)
    };
    ((lw * isl.dpi).round() as i32, (lh * isl.dpi).round() as i32)
}

fn action_hit(isl: &Island, x: f32, y: f32) -> bool {
    if !isl.expanded {
        return false;
    }
    let (lx, ly) = (x / isl.dpi, y / isl.dpi);
    let ay = ACTION_Y + busy_delta();
    (24.0..=EXP_W - 24.0).contains(&lx) && ((ay - ACTION_H / 2.0)..=(ay + ACTION_H / 2.0)).contains(&ly)
}

fn centered_x(mon: &RECT, w: i32) -> i32 {
    mon.left + (mon.right - mon.left - w) / 2
}

unsafe extern "system" fn mon_cb(
    hmon: HMONITOR,
    _hdc: HDC,
    _clip: *mut RECT,
    data: LPARAM,
) -> BOOL {
    let list = &mut *(data.0 as *mut Vec<RECT>);
    let mut mi = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if GetMonitorInfoW(hmon, &mut mi).as_bool() && !list.iter().any(|r| same_rect(r, &mi.rcMonitor))
    {
        list.push(mi.rcMonitor);
    }
    true.into()
}

unsafe fn monitor_rects() -> Vec<RECT> {
    let mut list: Vec<RECT> = Vec::new();
    let _ = EnumDisplayMonitors(
        HDC::default(),
        None,
        Some(mon_cb),
        LPARAM(&mut list as *mut Vec<RECT> as isize),
    );
    list
}

unsafe fn create_island(mon: RECT) -> Result<Island> {
    let hinst = HINSTANCE(GetModuleHandleW(None)?.0);
    let hwnd = CreateWindowExW(
        WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
        w!("StaticIslandWnd"),
        w!("static-island"),
        WS_POPUP,
        0,
        0,
        10,
        10,
        HWND::default(),
        HMENU::default(),
        hinst,
        None,
    )?;
    let mut isl = Island {
        hwnd,
        dpi: GetDpiForWindow(hwnd) as f32 / 96.0,
        mon,
        expanded: false,
        hidden: false,
        press: None,
        dib: HBITMAP::default(),
        dcmem: HDC::default(),
        dib_w: 0,
        dib_h: 0,
        bits: ptr::null_mut(),
        cpu_prev: None,
    };
    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    // COM holds its own reference; dropping our wrapper is fine.
    let target: IDropTarget = DropTarget {
        hwnd,
        kind: AtomicU8::new(0),
    }
    .into();
    let _ = RegisterDragDrop(hwnd, &target);
    place(&isl);
    render(&mut isl);
    arm(&isl);
    Ok(isl)
}

// True when the window rect covers the whole monitor (with a small tolerance).
fn rect_covers(r: &RECT, mon: &RECT) -> bool {
    let t = 2;
    r.left <= mon.left + t
        && r.top <= mon.top + t
        && r.right >= mon.right - t
        && r.bottom >= mon.bottom - t
}

// True fullscreen windows drop the caption and sizing frame. Browsers (Firefox)
// keep WS_MAXIMIZE while fullscreen, so the maximize flag is not checked.
// Frame-bearing/maximized windows covering the screen are just large windowed apps.
fn fullscreen_style(style: u32) -> bool {
    style & (WS_CAPTION.0 | WS_THICKFRAME.0) == 0
}

// Per-monitor check: is the foreground app fullscreen on this monitor?
unsafe fn foreground_fullscreen_on(mon: &RECT) -> bool {
    let fg = GetForegroundWindow();
    if fg.0.is_null() || IsIconic(fg).as_bool() {
        return false;
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(fg, Some(&mut pid));
    if pid == GetCurrentProcessId() {
        return false;
    }
    let mut cls = [0u16; 64];
    let n = GetClassNameW(fg, &mut cls) as usize;
    let class = String::from_utf16_lossy(&cls[..n]);
    if matches!(
        class.as_str(),
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
    ) {
        return false;
    }
    let style = GetWindowLongPtrW(fg, GWL_STYLE) as u32;
    if !fullscreen_style(style) {
        return false;
    }
    let mut r = RECT::default();
    if GetWindowRect(fg, &mut r).is_err() {
        return false;
    }
    rect_covers(&r, mon)
}

// True when the cursor is still inside the island's current visible shape.
unsafe fn cursor_inside(isl: &Island) -> bool {
    let mut pt = POINT::default();
    if GetCursorPos(&mut pt).is_err() {
        return false;
    }
    let mut rc = RECT::default();
    if GetWindowRect(isl.hwnd, &mut rc).is_err() {
        return false;
    }
    let (w, h) = window_size(isl);
    let lx = (pt.x - rc.left) as f32;
    let ly = (pt.y - rc.top) as f32;
    inside_shape(lx, ly, w as f32, h as f32, RADIUS * isl.dpi)
}

// Hover safety timer: collapse only when expanded and the cursor has really left.
fn hover_expired(expanded: bool, cursor_inside: bool) -> bool {
    expanded && !cursor_inside
}

unsafe fn place(isl: &Island) {
    let (w, h) = window_size(isl);
    // HWND_TOPMOST here (not only in CreateWindowExW): at logon the initial topmost bit
    // was observed to lose effect, leaving the island behind normal windows.
    let _ = SetWindowPos(
        isl.hwnd,
        HWND_TOPMOST,
        centered_x(&isl.mon, w),
        isl.mon.top,
        w,
        h,
        SWP_NOACTIVATE,
    );
}

// One island per monitor. Rebuilds the set on WM_DISPLAYCHANGE, preserving
// islands whose monitor rect survived.
unsafe fn reconcile() {
    // Take the host out so wndprocs fired by CreateWindowExW/DestroyWindow see None instead
    // of re-borrowing (RefCell would panic).
    let Some(mut host) = HOST.with(|h| h.borrow_mut().take()) else {
        return;
    };
    let rects = monitor_rects();
    host.islands.retain(|isl| {
        let keep = rects.iter().any(|r| same_rect(r, &isl.mon));
        if !keep {
            let _ = RevokeDragDrop(isl.hwnd);
            let _ = DestroyWindow(isl.hwnd);
        }
        keep
    });
    for r in rects {
        if !host.islands.iter().any(|i| same_rect(&i.mon, &r)) {
            if let Ok(isl) = create_island(r) {
                host.islands.push(isl);
            }
        }
    }
    for isl in host.islands.iter_mut() {
        isl.dpi = GetDpiForWindow(isl.hwnd) as f32 / 96.0;
        isl.expanded = false;
        isl.hidden = false;
        isl.press = None;
        let _ = ShowWindow(isl.hwnd, SW_SHOWNOACTIVATE);
        place(isl);
        render(isl);
        arm(isl);
    }
    HOST.with(|h| *h.borrow_mut() = Some(host));
}

unsafe fn run() -> Result<()> {
    let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    // RegisterDragDrop needs an OLE apartment on this thread.
    let _ = OleInitialize(None);

    let mutex = CreateMutexW(None, true, w!("static-island-single-instance"))?;
    if GetLastError() == ERROR_ALREADY_EXISTS {
        let _ = CloseHandle(mutex);
        return Ok(());
    }

    let hinst = HINSTANCE(GetModuleHandleW(None)?.0);
    let island_wc = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(island_proc),
        hInstance: hinst,
        // Without a class cursor the shell keeps whatever busy cursor it last showed.
        hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
        lpszClassName: w!("StaticIslandWnd"),
        ..Default::default()
    };
    RegisterClassW(&island_wc);
    let host_wc = WNDCLASSW {
        lpfnWndProc: Some(host_proc),
        hInstance: hinst,
        lpszClassName: w!("StaticIslandHost"),
        ..Default::default()
    };
    RegisterClassW(&host_wc);
    let blackout_wc = WNDCLASSW {
        lpfnWndProc: Some(blackout_proc),
        hInstance: hinst,
        hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
        lpszClassName: w!("StaticIslandBlackout"),
        ..Default::default()
    };
    RegisterClassW(&blackout_wc);

    // Hidden top-level window: owns the tray icon and receives WM_DISPLAYCHANGE broadcasts.
    let host_hwnd = CreateWindowExW(
        WINDOW_EX_STYLE::default(),
        w!("StaticIslandHost"),
        w!("static-island-host"),
        WS_POPUP,
        0,
        0,
        1,
        1,
        HWND::default(),
        HMENU::default(),
        hinst,
        None,
    )?;
    HOST.with(|h| {
        *h.borrow_mut() = Some(Host {
            islands: Vec::new(),
        })
    });

    reconcile();
    add_tray(host_hwnd);
    ensure_autostart();
    spawn_oc_poller();

    let mut msg = MSG::default();
    while GetMessageW(&mut msg, HWND::default(), 0, 0).0 > 0 {
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }

    let _ = ReleaseMutex(mutex);
    let _ = CloseHandle(mutex);
    Ok(())
}

fn main() {
    unsafe {
        if let Err(e) = run() {
            let msg = format!("static-island failed: {}", e.message());
            let _ = MessageBoxW(
                HWND::default(),
                &windows::core::HSTRING::from(msg),
                w!("static-island"),
                MB_ICONERROR | MB_OK,
            );
        }
    }
}

unsafe fn arm(isl: &Island) {
    let _ = KillTimer(isl.hwnd, TIMER_MINUTE);
    let _ = KillTimer(isl.hwnd, TIMER_SECOND);
    let sys = GetLocalTime();
    if isl.expanded {
        let ms = (1000 - sys.wMilliseconds as u32).max(15);
        SetTimer(isl.hwnd, TIMER_SECOND, ms, None);
    } else {
        let _ = KillTimer(isl.hwnd, TIMER_HOVER);
        let ms = ((60 - sys.wSecond as u32) * 1000 - sys.wMilliseconds as u32).max(15);
        SetTimer(isl.hwnd, TIMER_MINUTE, ms, None);
    }
    // Keeps the opencode light fresh even in the collapsed pill.
    SetTimer(isl.hwnd, TIMER_STATUS, 1000, None);
}

unsafe fn set_expanded(isl: &mut Island, yes: bool) {
    isl.expanded = yes;
    if !yes {
        // Next expand starts a fresh CPU delta instead of averaging the gap.
        isl.cpu_prev = None;
        isl.press = None;
    }
    place(isl);
    render(isl);
    arm(isl);
    // Safety net: collapses when the cursor really leaves, even if a synthetic
    // WM_MOUSELEAVE consumed tracking while the cursor was still inside.
    // Collapsed state kills it in arm().
    if yes {
        SetTimer(isl.hwnd, TIMER_HOVER, 100, None);
    }
}

unsafe fn ensure_dib(isl: &mut Island, w: i32, h: i32) -> HDC {
    if isl.dib_w == w && isl.dib_h == h && !isl.dcmem.is_invalid() {
        return isl.dcmem;
    }
    if !isl.dib.is_invalid() {
        let _ = DeleteObject(HGDIOBJ(isl.dib.0));
    }
    if !isl.dcmem.is_invalid() {
        let _ = DeleteDC(isl.dcmem);
    }
    let screen = GetDC(None);
    let dcmem = CreateCompatibleDC(screen);
    let _ = ReleaseDC(None, screen);
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: 0, // BI_RGB
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut c_void = ptr::null_mut();
    let dib = CreateDIBSection(dcmem, &bmi, DIB_RGB_COLORS, &mut bits, HANDLE::default(), 0)
        .expect("CreateDIBSection");
    SelectObject(dcmem, HGDIOBJ(dib.0));
    isl.dib = dib;
    isl.dcmem = dcmem;
    isl.bits = bits as *mut u8;
    isl.dib_w = w;
    isl.dib_h = h;
    dcmem
}

fn inside_shape(x: f32, y: f32, w: f32, h: f32, r: f32) -> bool {
    if x < 0.0 || x > w || y < 0.0 || y > h {
        return false;
    }
    if y <= h - r {
        return true;
    }
    let cx = if x < r {
        r
    } else if x > w - r {
        w - r
    } else {
        return true;
    };
    let dx = x - cx;
    let dy = y - (h - r);
    dx * dx + dy * dy <= r * r
}

fn in_round_rect(x: f32, y: f32, x0: f32, y0: f32, x1: f32, y1: f32, r: f32) -> bool {
    if x < x0 || x > x1 || y < y0 || y > y1 {
        return false;
    }
    let cx = x.clamp(x0 + r, x1 - r);
    let cy = y.clamp(y0 + r, y1 - r);
    let (dx, dy) = (x - cx, y - cy);
    dx * dx + dy * dy <= r * r
}

// Light rounded card behind a button/row; buffer is premultiplied BGRA and opaque here.
#[allow(clippy::too_many_arguments)]
fn fill_card(
    buf: &mut [u8],
    w: i32,
    h: i32,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    r: f32,
    add: (u8, u8, u8),
) {
    let x0i = x0.max(0.0) as i32;
    let y0i = y0.max(0.0) as i32;
    let x1i = x1.min(w as f32).ceil() as i32;
    let y1i = y1.min(h as f32).ceil() as i32;
    for y in y0i..y1i {
        for x in x0i..x1i {
            if !in_round_rect(x as f32 + 0.5, y as f32 + 0.5, x0, y0, x1, y1, r) {
                continue;
            }
            let i = ((y * w + x) * 4) as usize;
            if buf[i + 3] == 0 {
                continue;
            }
            // Tint is alpha-scaled to keep premultiplied colors valid.
            let a = buf[i + 3] as f32 / 255.0;
            buf[i] = (buf[i] as f32 + add.2 as f32 * a).min(255.0) as u8;
            buf[i + 1] = (buf[i + 1] as f32 + add.1 as f32 * a).min(255.0) as u8;
            buf[i + 2] = (buf[i + 2] as f32 + add.0 as f32 * a).min(255.0) as u8;
        }
    }
}

// AA circle composited over the premultiplied buffer; used for the opencode light.
fn draw_dot(buf: &mut [u8], w: i32, h: i32, cx: f32, cy: f32, r: f32, rgb: (u8, u8, u8)) {
    let y0 = (cy - r - 1.0).max(0.0) as i32;
    let y1 = ((cy + r + 1.0) as i32).min(h);
    let x0 = (cx - r - 1.0).max(0.0) as i32;
    let x1 = ((cx + r + 1.0) as i32).min(w);
    for y in y0..y1 {
        for x in x0..x1 {
            let dx = x as f32 + 0.5 - cx;
            let dy = y as f32 + 0.5 - cy;
            let d = (dx * dx + dy * dy).sqrt();
            let a = (r - d + 0.5).clamp(0.0, 1.0);
            if a <= 0.0 {
                continue;
            }
            let i = ((y * w + x) * 4) as usize;
            let inv = 1.0 - a;
            buf[i] = (rgb.2 as f32 * a + buf[i] as f32 * inv) as u8;
            buf[i + 1] = (rgb.1 as f32 * a + buf[i + 1] as f32 * inv) as u8;
            buf[i + 2] = (rgb.0 as f32 * a + buf[i + 2] as f32 * inv) as u8;
            buf[i + 3] = (255.0 * a + buf[i + 3] as f32 * inv) as u8;
        }
    }
}

fn filetime_ticks(ft: &FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64
}

// idle/kernel/user are cumulative ticks; kernel includes idle.
fn cpu_percent(prev: (u64, u64, u64), cur: (u64, u64, u64)) -> u8 {
    let idle = cur.0.saturating_sub(prev.0);
    let total = cur.1.saturating_sub(prev.1) + cur.2.saturating_sub(prev.2);
    if total == 0 {
        return 0;
    }
    (((total - idle.min(total)) * 100) / total).min(100) as u8
}

unsafe fn cpu_sample(isl: &mut Island) -> Option<u8> {
    let mut idle = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    if GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)).is_err() {
        return None;
    }
    let cur = (
        filetime_ticks(&idle),
        filetime_ticks(&kernel),
        filetime_ticks(&user),
    );
    let pct = isl.cpu_prev.map(|prev| cpu_percent(prev, cur));
    isl.cpu_prev = Some(cur);
    pct
}

unsafe fn ram_percent() -> Option<u32> {
    let mut ms = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    GlobalMemoryStatusEx(&mut ms).ok().map(|_| ms.dwMemoryLoad)
}

unsafe fn battery_state() -> Option<(u8, bool)> {
    let mut sp = SYSTEM_POWER_STATUS::default();
    GetSystemPowerStatus(&mut sp).ok().and_then(|_| {
        // 255 means no system battery (desktop).
        (sp.BatteryLifePercent != 255).then_some((sp.BatteryLifePercent, sp.BatteryFlag & 8 != 0))
    })
}

fn battery_text(b: Option<(u8, bool)>) -> String {
    match b {
        Some((v, charging)) => format!("{:>3}%{}", v, if charging { "+" } else { "" }),
        None => " --".into(),
    }
}

fn pct(value: Option<u8>) -> String {
    value.map_or_else(|| " --".into(), |v| format!("{:>3}%", v))
}

fn oc_color(st: u8) -> (u8, u8, u8) {
    match st {
        2 => (240, 180, 60), // busy: yellow
        1 => (88, 214, 131), // idle: green
        _ => (200, 80, 80),  // service off: red
    }
}

// Minimal JSON string-field reader; handles \" \\ and \uXXXX escapes.
fn json_str(s: &str, key: &str) -> Option<String> {
    let pat = format!("\"{}\":\"", key);
    let i = s.find(&pat)? + pat.len();
    let b = s.as_bytes();
    let mut out = String::new();
    let mut j = i;
    while j < b.len() {
        match b[j] {
            b'"' => return Some(out),
            b'\\' if j + 1 < b.len() => {
                j += 1;
                let c = b[j];
                match c {
                    b'n' => out.push('\n'),
                    b't' => out.push('\t'),
                    b'r' => out.push('\r'),
                    b'u' => {
                        let hex = s.get(j + 1..j + 5)?;
                        let mut cp = u32::from_str_radix(hex, 16).ok()?;
                        j += 4;
                        // UTF-16 surrogate pair.
                        if (0xD800..0xDC00).contains(&cp) {
                            let lo_hex = s.get(j + 3..j + 7)?;
                            if s.as_bytes().get(j + 1) == Some(&b'\\')
                                && s.as_bytes().get(j + 2) == Some(&b'u')
                            {
                                let lo = u32::from_str_radix(lo_hex, 16).ok()?;
                                cp = 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00);
                                j += 6;
                            }
                        }
                        out.push(char::from_u32(cp)?);
                    }
                    _ => out.push(c as char),
                }
            }
            _ => {
                // Copy one UTF-8 char starting at j.
                let ch = s[j..].chars().next()?;
                out.push(ch);
                j += ch.len_utf8() - 1;
            }
        }
        j += 1;
    }
    None
}

fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b1 = chunk[0] as u32;
        let b2 = *chunk.get(1).unwrap_or(&0) as u32;
        let b3 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b1 << 16) | (b2 << 8) | b3;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

// The shared service advertises url + basic-auth password here.
fn read_service() -> Option<(String, String)> {
    let base = std::env::var("USERPROFILE").ok()?;
    let p = Path::new(&base).join(r".local\state\opencode\service.json");
    let s = std::fs::read_to_string(p).ok()?;
    Some((json_str(&s, "url")?, json_str(&s, "password")?))
}

fn oc_get(hostport: &str, auth: &str, path: &str) -> Option<String> {
    let addr = hostport.to_socket_addrs().ok()?.next()?;
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(1200)).ok()?;
    let _ = s.set_read_timeout(Some(Duration::from_millis(1200)));
    let req = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nAuthorization: Basic {}\r\nConnection: close\r\n\r\n",
        path, hostport, auth
    );
    s.write_all(req.as_bytes()).ok()?;
    let mut buf = String::new();
    s.read_to_string(&mut buf).ok()?;
    if !buf.starts_with("HTTP/1.1 200") && !buf.starts_with("HTTP/1.0 200") {
        return None;
    }
    Some(buf)
}

// Active map: {"data":{"ses_x":{"type":"running"}, ...}}.
fn parse_running_ids(body: &str) -> Vec<String> {
    let mut ids = Vec::new();
    let mut rest = body;
    while let Some(i) = rest.find("\"ses_") {
        let after = &rest[i + 1..];
        let Some(end) = after.find('"') else { break };
        let id = &after[..end];
        let seg_end = after[end..].find("\"ses_").map_or(after.len(), |n| end + n);
        if after[end..seg_end].contains("\"running\"") {
            ids.push(id.to_string());
        }
        if seg_end == after.len() {
            break;
        }
        // next key's opening quote is at seg_end, so find("\"ses_") matches it.
        rest = &after[seg_end..];
    }
    ids
}

// Returns (state, running session titles). 0 = service off, 1 = idle, 2 = busy.
fn oc_poll(url: &str, pw: &str) -> (u8, Vec<String>) {
    let hostport = url.trim_start_matches("http://").trim_end_matches('/');
    let auth = b64(format!("opencode:{}", pw).as_bytes());
    let Some(active) = oc_get(hostport, &auth, "/api/session/active") else {
        return (0, Vec::new());
    };
    let ids = parse_running_ids(&active);
    if ids.is_empty() {
        return (1, Vec::new());
    }
    let sessions = oc_get(hostport, &auth, "/api/session").unwrap_or_default();
    let titles = ids
        .iter()
        .map(|id| {
            let pat = format!("\"id\":\"{}\"", id);
            sessions
                .find(&pat)
                .and_then(|p| json_str(&sessions[p..], "title"))
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| id.clone())
        })
        .collect();
    (2, titles)
}

fn spawn_oc_poller() {
    std::thread::spawn(|| loop {
        let (st, titles) = match read_service() {
            Some((url, pw)) => oc_poll(&url, &pw),
            None => (0, Vec::new()),
        };
        OC_STATE.store(st, Ordering::Relaxed);
        if let Ok(mut busy) = OC_BUSY.lock() {
            *busy = titles;
        }
        std::thread::sleep(Duration::from_secs(1));
    });
}

fn hdrop_format() -> FORMATETC {
    FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

fn text_format() -> FORMATETC {
    FORMATETC {
        cfFormat: CF_UNICODETEXT.0,
        ptd: ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

fn has_files(data: &IDataObject) -> bool {
    unsafe { data.QueryGetData(&hdrop_format()).ok().is_ok() }
}

fn has_text(data: &IDataObject) -> bool {
    unsafe { data.QueryGetData(&text_format()).ok().is_ok() }
}

unsafe fn hglobal_text(data: &IDataObject) -> Option<String> {
    let mut medium = data.GetData(&text_format()).ok()?;
    if medium.tymed != TYMED_HGLOBAL.0 as u32 {
        ReleaseStgMedium(&mut medium);
        return None;
    }
    let p = GlobalLock(HGLOBAL(medium.u.hGlobal.0)) as *const u16;
    let out = if p.is_null() {
        None
    } else {
        let mut len = 0usize;
        while len < 1 << 24 && *p.add(len) != 0 {
            len += 1;
        }
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, len));
        let _ = GlobalUnlock(HGLOBAL(medium.u.hGlobal.0));
        Some(s)
    };
    ReleaseStgMedium(&mut medium);
    out
}

unsafe fn clipboard_text(hwnd: HWND) -> Option<String> {
    if OpenClipboard(hwnd).is_err() {
        return None;
    }
    let out = match GetClipboardData(CF_UNICODETEXT.0 as u32) {
        Ok(h) if !h.0.is_null() => {
            let p = GlobalLock(HGLOBAL(h.0)) as *const u16;
            let s = if p.is_null() {
                None
            } else {
                let mut len = 0usize;
                while len < 1 << 24 && *p.add(len) != 0 {
                    len += 1;
                }
                let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, len));
                let _ = GlobalUnlock(HGLOBAL(h.0));
                Some(s)
            };
            s
        }
        _ => None,
    };
    let _ = CloseClipboard();
    out
}

unsafe fn set_clipboard_text(hwnd: HWND, text: &str) -> bool {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    if OpenClipboard(hwnd).is_err() {
        return false;
    }
    let ok = (|| -> Option<()> {
        let _ = EmptyClipboard();
        let h = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2).ok()?;
        let p = GlobalLock(h) as *mut u16;
        if p.is_null() {
            return None;
        }
        ptr::copy_nonoverlapping(wide.as_ptr(), p, wide.len());
        let _ = GlobalUnlock(h);
        // System owns the memory once SetClipboardData succeeds.
        if SetClipboardData(CF_UNICODETEXT.0 as u32, HANDLE(h.0)).is_err() {
            return None;
        }
        Some(())
    })()
    .is_some();
    let _ = CloseClipboard();
    ok
}

// Sends Ctrl+V to whatever window currently has focus (our overlay never activates).
unsafe fn send_ctrl_v() {
    let key = |vk: u16, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(vk),
                wScan: 0,
                dwFlags: if up {
                    KEYEVENTF_KEYUP
                } else {
                    KEYBD_EVENT_FLAGS(0)
                },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let inputs = [
        key(VK_CONTROL.0, false),
        key(VK_V.0, false),
        key(VK_V.0, true),
        key(VK_CONTROL.0, true),
    ];
    SendInput(&inputs, size_of::<INPUT>() as i32);
}

unsafe fn paste_text(hwnd: HWND, text: &str) {
    if set_clipboard_text(hwnd, text) {
        send_ctrl_v();
    }
}

// Text shelf drag-out: CF_UNICODETEXT data object + drop source.
#[implement(IDataObject)]
struct TextData {
    wide: Vec<u16>,
}

impl IDataObject_Impl for TextData_Impl {
    fn GetData(&self, pformatetc: *const FORMATETC) -> Result<STGMEDIUM> {
        unsafe {
            let fmt = *pformatetc;
            if fmt.cfFormat != CF_UNICODETEXT.0 || (fmt.tymed & TYMED_HGLOBAL.0 as u32) == 0 {
                return Err(DV_E_FORMATETC.into());
            }
            let bytes = self.wide.len() * 2;
            let h = GlobalAlloc(GMEM_MOVEABLE, bytes)?;
            let p = GlobalLock(h) as *mut u16;
            if p.is_null() {
                let _ = GlobalFree(h);
                return Err(DV_E_FORMATETC.into());
            }
            ptr::copy_nonoverlapping(self.wide.as_ptr(), p, self.wide.len());
            let _ = GlobalUnlock(h);
            Ok(STGMEDIUM {
                tymed: TYMED_HGLOBAL.0 as u32,
                u: STGMEDIUM_0 {
                    hGlobal: HGLOBAL(h.0),
                },
                pUnkForRelease: std::mem::ManuallyDrop::new(None),
            })
        }
    }

    fn GetDataHere(&self, _fmt: *const FORMATETC, _medium: *mut STGMEDIUM) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn QueryGetData(&self, pformatetc: *const FORMATETC) -> HRESULT {
        unsafe {
            let fmt = *pformatetc;
            if fmt.cfFormat == CF_UNICODETEXT.0 && (fmt.tymed & TYMED_HGLOBAL.0 as u32) != 0 {
                S_OK
            } else {
                DV_E_FORMATETC
            }
        }
    }

    fn GetCanonicalFormatEtc(&self, _in: *const FORMATETC, _out: *mut FORMATETC) -> HRESULT {
        E_NOTIMPL
    }

    fn SetData(
        &self,
        _fmt: *const FORMATETC,
        _medium: *const STGMEDIUM,
        _release: BOOL,
    ) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn EnumFormatEtc(&self, dwdirection: u32) -> Result<IEnumFORMATETC> {
        if dwdirection != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        Ok(FmtEnum {
            items: vec![text_format()],
            pos: AtomicUsize::new(0),
        }
        .into())
    }

    fn DAdvise(
        &self,
        _fmt: *const FORMATETC,
        _advf: u32,
        _sink: Option<&IAdviseSink>,
    ) -> Result<u32> {
        Err(E_NOTIMPL.into())
    }

    fn DUnadvise(&self, _conn: u32) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> {
        Err(E_NOTIMPL.into())
    }
}

#[implement(IEnumFORMATETC)]
struct FmtEnum {
    items: Vec<FORMATETC>,
    // COM methods take &self, so the cursor needs interior mutability.
    // Without advancing it, callers loop forever re-reading the first format.
    pos: AtomicUsize,
}

impl IEnumFORMATETC_Impl for FmtEnum_Impl {
    fn Next(&self, celt: u32, rgelt: *mut FORMATETC, pceltfetched: *mut u32) -> HRESULT {
        let start = self.pos.load(Ordering::Relaxed);
        let mut n = 0usize;
        while n < celt as usize && start + n < self.items.len() {
            unsafe {
                *rgelt.add(n) = self.items[start + n];
            }
            n += 1;
        }
        self.pos.store(start + n, Ordering::Relaxed);
        if !pceltfetched.is_null() {
            unsafe {
                *pceltfetched = n as u32;
            }
        }
        if n == celt as usize {
            S_OK
        } else {
            S_FALSE
        }
    }

    fn Skip(&self, celt: u32) -> Result<()> {
        let start = self.pos.load(Ordering::Relaxed);
        let next = start.saturating_add(celt as usize);
        if next <= self.items.len() {
            self.pos.store(next, Ordering::Relaxed);
            Ok(())
        } else {
            self.pos.store(self.items.len(), Ordering::Relaxed);
            Err(S_FALSE.into())
        }
    }

    fn Reset(&self) -> Result<()> {
        self.pos.store(0, Ordering::Relaxed);
        Ok(())
    }

    fn Clone(&self) -> Result<IEnumFORMATETC> {
        Ok(FmtEnum {
            items: self.items.clone(),
            pos: AtomicUsize::new(self.pos.load(Ordering::Relaxed)),
        }
        .into())
    }
}

#[implement(IDropSource)]
struct TextSource;

impl IDropSource_Impl for TextSource_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, _keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        if escape.as_bool() {
            return DRAGDROP_S_CANCEL;
        }
        let down = unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } as u16 & 0x8000 != 0;
        if down {
            S_OK
        } else {
            DRAGDROP_S_DROP
        }
    }

    fn GiveFeedback(&self, _effect: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

unsafe fn drag_text_out(text: &str) -> DROPEFFECT {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let data: IDataObject = TextData { wide }.into();
    let src: IDropSource = TextSource.into();
    let mut effect = DROPEFFECT_NONE;
    let _ = DoDragDrop(&data, &src, DROPEFFECT_COPY, &mut effect);
    effect
}

unsafe fn hdrop_paths(data: &IDataObject) -> Vec<String> {
    let Ok(medium) = data.GetData(&hdrop_format()) else {
        return Vec::new();
    };
    let mut medium = medium;
    let hdrop = HDROP(medium.u.hGlobal.0);
    let count = DragQueryFileW(hdrop, u32::MAX, None);
    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count {
        let len = DragQueryFileW(hdrop, i, None) as usize;
        let mut buf = vec![0u16; len + 1];
        DragQueryFileW(hdrop, i, Some(&mut buf));
        out.push(String::from_utf16_lossy(&buf[..len]));
    }
    ReleaseStgMedium(&mut medium);
    out
}

// Starts an OLE drag for the basket. Returns the effect the destination accepted.
unsafe fn drag_out(hwnd: HWND, paths: &[String]) -> DROPEFFECT {
    let mut pidls: Vec<*const ITEMIDLIST> = Vec::with_capacity(paths.len());
    for path in paths {
        let mut pidl: *mut ITEMIDLIST = ptr::null_mut();
        let wide = HSTRING::from(path.as_str());
        if SHParseDisplayName(&wide, None, &mut pidl, 0, None).is_ok() {
            pidls.push(pidl);
        }
    }
    let effect = (|| -> Result<DROPEFFECT> {
        let array: IShellItemArray = SHCreateShellItemArrayFromIDLists(&pidls)?;
        let data: IDataObject = array.BindToHandler(None, &BHID_DataObject)?;
        // COPY|MOVE: the destination (Explorer) performs the actual file operation.
        SHDoDragDrop(
            hwnd,
            &data,
            None,
            DROPEFFECT(DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0),
        )
    })()
    .unwrap_or(DROPEFFECT_NONE);
    for pidl in pidls {
        CoTaskMemFree(Some(pidl as *const c_void));
    }
    effect
}

#[implement(IDropTarget)]
struct DropTarget {
    hwnd: HWND,
    // DragOver gets no data object, so remember what DragEnter accepted: 0 none, 1 files, 2 text.
    kind: AtomicU8,
}

impl IDropTarget_Impl for DropTarget_Impl {
    fn DragEnter(
        &self,
        data: Option<&IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        _pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let kind = match data {
            Some(d) if has_files(d) => 1,
            Some(d) if has_text(d) => 2,
            _ => 0,
        };
        self.kind.store(kind, Ordering::Relaxed);
        unsafe {
            *effect = if kind != 0 {
                DROPEFFECT_COPY
            } else {
                DROPEFFECT_NONE
            };
            if kind != 0 {
                // Expand on approach so the drop area matches the visible pill.
                with_island(self.hwnd, |isl| {
                    if !isl.expanded {
                        set_expanded(isl, true);
                    }
                });
            }
        }
        Ok(())
    }

    fn DragOver(
        &self,
        _keys: MODIFIERKEYS_FLAGS,
        _pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        unsafe {
            *effect = if self.kind.load(Ordering::Relaxed) != 0 {
                DROPEFFECT_COPY
            } else {
                DROPEFFECT_NONE
            };
        }
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        unsafe {
            with_island(self.hwnd, |isl| {
                if isl.expanded {
                    set_expanded(isl, false);
                }
            });
        }
        Ok(())
    }

    fn Drop(
        &self,
        data: Option<&IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        _pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        unsafe {
            *effect = DROPEFFECT_NONE;
            let Some(data) = data else {
                return Ok(());
            };
            let kind = self.kind.swap(0, Ordering::Relaxed);
            if kind == 2 {
                if let Some(text) = hglobal_text(data) {
                    clipboard_add_text(&text);
                    *effect = DROPEFFECT_COPY;
                    refresh_all();
                }
                return Ok(());
            }
            let paths = hdrop_paths(data);
            if paths.is_empty() {
                return Ok(());
            }
            // COPY, not MOVE: the originals stay put; the basket only references them.
            *effect = DROPEFFECT_COPY;
            if let Ok(mut basket) = BASKET.lock() {
                for path in paths {
                    if !basket.iter().any(|b| b.path == path) {
                        basket.push(DropFile {
                            path,
                            selected: false,
                        });
                    }
                }
            }
            refresh_all();
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_text(
    buf: &mut [u8],
    w: i32,
    h: i32,
    face: &str,
    px: i32,
    weight: u32,
    text: &str,
    center_y: i32,
    rgb: (u8, u8, u8),
    left: i32,
    right: i32,
    flags: DRAW_TEXT_FORMAT,
    radius_px: f32,
) {
    let screen = GetDC(None);
    let dc = CreateCompatibleDC(screen);
    let _ = ReleaseDC(None, screen);
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: 0, // BI_RGB
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut c_void = ptr::null_mut();
    let Ok(bmp) = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, HANDLE::default(), 0)
    else {
        let _ = DeleteDC(dc);
        return;
    };
    SelectObject(dc, HGDIOBJ(bmp.0));
    ptr::write_bytes(bits, 0, (w * h * 4) as usize);

    let mut face_w: Vec<u16> = face.encode_utf16().collect();
    face_w.push(0);
    // ANTIALIASED_QUALITY: grayscale AA, no ClearType fringes to decode.
    let font = CreateFontW(
        -px,
        0,
        0,
        0,
        weight as i32,
        0,
        0,
        0,
        1, // DEFAULT_CHARSET
        0,
        0,
        4, // ANTIALIASED_QUALITY
        0,
        PCWSTR(face_w.as_ptr()),
    );
    SelectObject(dc, HGDIOBJ(font.0));
    SetTextColor(dc, COLORREF(0x00FF_FFFF));
    SetBkMode(dc, TRANSPARENT);
    let mut rect = RECT {
        left,
        top: center_y - px,
        right,
        bottom: center_y + px,
    };
    let mut txt: Vec<u16> = text.encode_utf16().collect();
    DrawTextW(dc, &mut txt, &mut rect, flags);

    // White text on black: red channel is the coverage mask.
    let r = radius_px;
    let src = std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize);
    for i in (0..src.len()).step_by(4) {
        let v = src[i + 2];
        if v == 0 {
            continue;
        }
        // Text must not spill into the transparent rounded corners.
        let idx = (i / 4) as i32;
        let (px, py) = (idx % w, idx / w);
        if !inside_shape(px as f32 + 0.5, py as f32 + 0.5, w as f32, h as f32, r) {
            continue;
        }
        let a = v as f32 / 255.0;
        let inv = 1.0 - a;
        buf[i] = (rgb.2 as f32 * a + buf[i] as f32 * inv) as u8;
        buf[i + 1] = (rgb.1 as f32 * a + buf[i + 1] as f32 * inv) as u8;
        buf[i + 2] = (rgb.0 as f32 * a + buf[i + 2] as f32 * inv) as u8;
        buf[i + 3] = (255.0 * a + buf[i + 3] as f32 * inv) as u8;
    }

    let _ = DeleteObject(HGDIOBJ(font.0));
    let _ = DeleteObject(HGDIOBJ(bmp.0));
    let _ = DeleteDC(dc);
}

// Opacity of the plain translucent black background.
const BG_ALPHA: f32 = 0.92;
// Flat background color (R, G, B); rendered premultiplied at BG_ALPHA.
const BG_RGB: (u8, u8, u8) = (14, 14, 16);

unsafe fn render(isl: &mut Island) {
    let (w, h) = window_size(isl);
    let dcmem = ensure_dib(isl, w, h);
    let len = (w * h * 4) as usize;
    let buf = std::slice::from_raw_parts_mut(isl.bits, len);
    buf.fill(0);

    let scale = isl.dpi;
    let r = RADIUS * scale;
    let (wf, hf) = (w as f32, h as f32);
    for y in 0..h {
        for x in 0..w {
            // Top square part is always fully covered; only the rounded bottom
            // band needs anti-aliased coverage (8x8 samples = 64 levels).
            let cov = if y as f32 + 1.0 <= hf - r {
                1.0
            } else {
                let mut hits = 0u32;
                for sy in 0..8 {
                    for sx in 0..8 {
                        let px = x as f32 + (sx as f32 + 0.5) / 8.0;
                        let py = y as f32 + (sy as f32 + 0.5) / 8.0;
                        if inside_shape(px, py, wf, hf, r) {
                            hits += 1;
                        }
                    }
                }
                hits as f32 / 64.0
            };
            if cov > 0.0 {
                let i = ((y * w + x) * 4) as usize;
                let a = (cov * BG_ALPHA * 255.0).round() as u8;
                // UpdateLayeredWindow expects premultiplied BGRA.
                let premul = |c: u8| -> u8 { ((c as f32 * a as f32) / 255.0).round().min(a as f32) as u8 };
                buf[i] = premul(BG_RGB.2);
                buf[i + 1] = premul(BG_RGB.1);
                buf[i + 2] = premul(BG_RGB.0);
                buf[i + 3] = a;
            }
        }
    }

    let sys = GetLocalTime();
    if isl.expanded {
        let lay = exp_layout(isl, basket_len(), texts_len());
        let dy = lay.dy;
        let exp_w = (EXP_W * scale) as i32;
        let hms = format!("{:02}:{:02}:{:02}", sys.wHour, sys.wMinute, sys.wSecond);
        draw_text(
            buf,
            w,
            h,
            "Segoe UI",
            (28.0 * scale) as i32,
            600,
            &hms,
            (38.0 * scale) as i32,
            (238, 238, 242),
            0,
            exp_w,
            TXT_CENTER,
            RADIUS * scale,
        );
        let date = format!(
            "{}년 {}월 {}일 ({})",
            sys.wYear, sys.wMonth, sys.wDay, DOW[sys.wDayOfWeek as usize]
        );
        draw_text(
            buf,
            w,
            h,
            "Malgun Gothic",
            (12.0 * scale) as i32,
            400,
            &date,
            (68.0 * scale) as i32,
            (150, 150, 160),
            0,
            exp_w,
            TXT_CENTER,
            RADIUS * scale,
        );
        // 오픈코드 상태 알리미: 우상단에 라벨과 점으로 분리해 통계/배터리와 겹치지 않게.
        let oc_st = OC_STATE.load(Ordering::Relaxed);
        if oc_st != 0 {
            draw_text(
                buf,
                w,
                h,
                "Segoe UI",
                (9.0 * scale) as i32,
                400,
                "opencode",
                (28.0 * scale) as i32,
                (130, 130, 142),
                ((EXP_W - 118.0) * scale) as i32,
                ((EXP_W - 34.0) * scale) as i32,
                TXT_RIGHT,
                RADIUS * scale,
            );
            draw_dot(
                buf,
                w,
                h,
                (EXP_W - 24.0) * scale,
                28.0 * scale,
                4.0 * scale,
                oc_color(oc_st),
            );
        }
        let cpu = cpu_sample(isl);
        let ram = ram_percent().map(|v| v as u8);
        let stats = format!(
            "CPU {}   RAM {}   BAT {}",
            pct(cpu),
            pct(ram),
            battery_text(battery_state())
        );
        draw_text(
            buf,
            w,
            h,
            "Segoe UI",
            (10.0 * scale) as i32,
            400,
            &stats,
            (92.0 * scale) as i32,
            (150, 150, 162),
            0,
            exp_w,
            TXT_CENTER,
            RADIUS * scale,
        );
        // Which opencode sessions are busy right now: one line per session.
        let busy = OC_BUSY
            .lock()
            .map(|b| b.clone())
            .unwrap_or_default();
        for (i, title) in busy.iter().enumerate() {
            let line = if i == 0 {
                format!("작업 중  {}", title)
            } else {
                title.clone()
            };
            draw_text(
                buf,
                w,
                h,
                "Malgun Gothic",
                (10.0 * scale) as i32,
                400,
                &line,
                ((110.0 + BUSY_H * i as f32) * scale) as i32,
                (240, 190, 90),
                (24.0 * scale) as i32,
                ((EXP_W - 24.0) * scale) as i32,
                TXT_CENTER,
                RADIUS * scale,
            );
        }
        fill_card(
            buf,
            w,
            h,
            24.0 * scale,
            (122.0 + dy) * scale,
            (EXP_W - 24.0) * scale,
            (123.0 + dy) * scale,
            0.0,
            (18, 18, 22),
        );
        // Quick action: cover every screen with black until any key/click.
        let pressed = matches!(isl.press, Some(Press::Action));
        let btn_add = if pressed { (46, 46, 50) } else { (24, 24, 28) };
        let ay = ACTION_Y + dy;
        fill_card(
            buf,
            w,
            h,
            24.0 * scale,
            (ay - ACTION_H / 2.0) * scale,
            (EXP_W - 24.0) * scale,
            (ay + ACTION_H / 2.0) * scale,
            10.0 * scale,
            btn_add,
        );
        draw_text(
            buf,
            w,
            h,
            "Malgun Gothic",
            (11.0 * scale) as i32,
            400,
            "● 화면 가리기",
            (ay * scale) as i32,
            (214, 214, 224),
            (24.0 * scale) as i32,
            ((EXP_W - 24.0) * scale) as i32,
            TXT_CENTER,
            RADIUS * scale,
        );
        // File shelf.
        if let Ok(basket) = BASKET.lock() {
            draw_text(
                buf,
                w,
                h,
                "Malgun Gothic",
                (12.0 * scale) as i32,
                600,
                "임시 보관함",
                ((168.0 + dy) * scale) as i32,
                (170, 170, 182),
                (24.0 * scale) as i32,
                ((EXP_W - 24.0) * scale) as i32,
                TXT_LEFT,
                RADIUS * scale,
            );
            if basket.is_empty() {
                draw_text(
                    buf,
                    w,
                    h,
                    "Malgun Gothic",
                    (11.0 * scale) as i32,
                    400,
                    "파일을 끌어다 놓으세요",
                    (lay.file_y0 * scale) as i32,
                    (112, 112, 124),
                    (24.0 * scale) as i32,
                    ((EXP_W - 24.0) * scale) as i32,
                    TXT_CENTER,
                    RADIUS * scale,
                );
            } else {
                let count = format!("{}개", basket.len());
                draw_text(
                    buf,
                    w,
                    h,
                    "Malgun Gothic",
                    (10.0 * scale) as i32,
                    400,
                    &count,
                    ((168.0 + dy) * scale) as i32,
                    (120, 120, 132),
                    (24.0 * scale) as i32,
                    ((EXP_W - 24.0) * scale) as i32,
                    TXT_RIGHT,
                    RADIUS * scale,
                );
            }
            for (i, item) in basket.iter().take(lay.file_visible).enumerate() {
                let cy = (lay.file_y0 + ROW_H * i as f32) * scale;
                let top = cy - (ROW_H / 2.0 - 3.0) * scale;
                let bottom = cy + (ROW_H / 2.0 - 3.0) * scale;
                let card_add = if item.selected {
                    (44, 46, 54)
                } else {
                    (18, 19, 23)
                };
                fill_card(
                    buf,
                    w,
                    h,
                    16.0 * scale,
                    top,
                    (EXP_W - 16.0) * scale,
                    bottom,
                    8.0 * scale,
                    card_add,
                );
                let name = file_name(&item.path);
                let (tr, tg, tb) = if item.selected {
                    (244, 244, 250)
                } else {
                    (198, 198, 210)
                };
                draw_text(
                    buf,
                    w,
                    h,
                    "Malgun Gothic",
                    (12.0 * scale) as i32,
                    400,
                    &name,
                    cy as i32,
                    (tr, tg, tb),
                    (30.0 * scale) as i32,
                    ((EXP_W - 50.0) * scale) as i32,
                    TXT_LEFT,
                    RADIUS * scale,
                );
                draw_text(
                    buf,
                    w,
                    h,
                    "Segoe UI",
                    (15.0 * scale) as i32,
                    400,
                    "×",
                    cy as i32,
                    (150, 150, 164),
                    ((EXP_W - 44.0) * scale) as i32,
                    ((EXP_W - 20.0) * scale) as i32,
                    TXT_CENTER,
                    RADIUS * scale,
                );
            }
            if lay.file_more {
                let cy = (lay.file_y0 + ROW_H * lay.file_visible as f32) * scale;
                let line = format!("+{}개 더", basket.len() - lay.file_visible);
                draw_text(
                    buf,
                    w,
                    h,
                    "Malgun Gothic",
                    (10.0 * scale) as i32,
                    400,
                    &line,
                    cy as i32,
                    (120, 120, 132),
                    (30.0 * scale) as i32,
                    ((EXP_W - 24.0) * scale) as i32,
                    TXT_LEFT,
                    RADIUS * scale,
                );
            }
        }

        // Text shelf header + "클립보드 추가" button.
        draw_text(
            buf,
            w,
            h,
            "Malgun Gothic",
            (12.0 * scale) as i32,
            600,
            "텍스트 보관함",
            (lay.text_hdr_y * scale) as i32,
            (170, 170, 182),
            (24.0 * scale) as i32,
            ((EXP_W - 24.0) * scale) as i32,
            TXT_LEFT,
            RADIUS * scale,
        );
        let clip_pressed = matches!(isl.press, Some(Press::ClipAdd));
        let clip_add = if clip_pressed { (46, 46, 50) } else { (24, 24, 28) };
        fill_card(
            buf,
            w,
            h,
            (EXP_W - 118.0) * scale,
            (lay.text_hdr_y - 11.0) * scale,
            (EXP_W - 24.0) * scale,
            (lay.text_hdr_y + 11.0) * scale,
            8.0 * scale,
            clip_add,
        );
        draw_text(
            buf,
            w,
            h,
            "Malgun Gothic",
            (10.0 * scale) as i32,
            400,
            "+ 클립보드",
            (lay.text_hdr_y * scale) as i32,
            (196, 196, 208),
            ((EXP_W - 118.0) * scale) as i32,
            ((EXP_W - 24.0) * scale) as i32,
            TXT_CENTER,
            RADIUS * scale,
        );

        // Text shelf rows.
        if let Ok(texts) = TEXTS.lock() {
            if texts.is_empty() {
                draw_text(
                    buf,
                    w,
                    h,
                    "Malgun Gothic",
                    (11.0 * scale) as i32,
                    400,
                    "텍스트를 끌어다 놓으세요",
                    (lay.text_y0 * scale) as i32,
                    (112, 112, 124),
                    (24.0 * scale) as i32,
                    ((EXP_W - 24.0) * scale) as i32,
                    TXT_CENTER,
                    RADIUS * scale,
                );
            }
            for (i, text) in texts.iter().take(lay.text_visible).enumerate() {
                let cy = (lay.text_y0 + ROW_H * i as f32) * scale;
                let top = cy - (ROW_H / 2.0 - 3.0) * scale;
                let bottom = cy + (ROW_H / 2.0 - 3.0) * scale;
                fill_card(
                    buf,
                    w,
                    h,
                    16.0 * scale,
                    top,
                    (EXP_W - 16.0) * scale,
                    bottom,
                    8.0 * scale,
                    (18, 19, 23),
                );
                let preview = text.split_whitespace().collect::<Vec<_>>().join(" ");
                draw_text(
                    buf,
                    w,
                    h,
                    "Malgun Gothic",
                    (12.0 * scale) as i32,
                    400,
                    &preview,
                    cy as i32,
                    (210, 210, 222),
                    (30.0 * scale) as i32,
                    ((EXP_W - 50.0) * scale) as i32,
                    TXT_LEFT,
                    RADIUS * scale,
                );
                draw_text(
                    buf,
                    w,
                    h,
                    "Segoe UI",
                    (15.0 * scale) as i32,
                    400,
                    "×",
                    cy as i32,
                    (150, 150, 164),
                    ((EXP_W - 44.0) * scale) as i32,
                    ((EXP_W - 20.0) * scale) as i32,
                    TXT_CENTER,
                    RADIUS * scale,
                );
            }
            if lay.text_more {
                let cy = (lay.text_y0 + ROW_H * lay.text_visible as f32) * scale;
                let line = format!("+{}개 더", texts.len() - lay.text_visible);
                draw_text(
                    buf,
                    w,
                    h,
                    "Malgun Gothic",
                    (10.0 * scale) as i32,
                    400,
                    &line,
                    cy as i32,
                    (120, 120, 132),
                    (30.0 * scale) as i32,
                    ((EXP_W - 24.0) * scale) as i32,
                    TXT_LEFT,
                    RADIUS * scale,
                );
            }
        }
    } else {
        let hm = format!("{:02}:{:02}", sys.wHour, sys.wMinute);
        let bat = battery_state();
        // 배터리 없는 데스크톱에서는 기존처럼 시간만 표시.
        let line = match bat {
            Some(_) => format!("{}   {}", hm, battery_text(bat)),
            None => hm,
        };
        draw_text(
            buf,
            w,
            h,
            "Segoe UI",
            (13.0 * scale) as i32,
            600,
            &line,
            h / 2,
            (238, 238, 242),
            0,
            w,
            TXT_CENTER,
            RADIUS * scale,
        );
    }

    // 접힌 상태에서만 여기서 점을 그림 (확장 시엔 위 우상단에서 라벨과 함께 그림).
    if !isl.expanded {
        let st = OC_STATE.load(Ordering::Relaxed);
        // opencode 서비스가 없으면 점 자체를 그리지 않음 (완전 off).
        if st != 0 {
            draw_dot(
                buf,
                w,
                h,
                (COL_W - 18.0) * scale,
                15.0 * scale,
                4.0 * scale,
                oc_color(st),
            );
        }
    }

    let size = SIZE { cx: w, cy: h };
    let src = POINT { x: 0, y: 0 };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let _ = UpdateLayeredWindow(
        isl.hwnd,
        HDC::default(),
        None,
        Some(&size),
        dcmem,
        Some(&src),
        COLORREF(0),
        Some(&blend),
        ULW_ALPHA,
    );
}

fn tray_data(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut nid = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: WM_TRAY,
        ..Default::default()
    };
    nid.hIcon = unsafe { LoadIconW(None, IDI_APPLICATION).unwrap_or_default() };
    for (i, c) in "static-island".encode_utf16().enumerate() {
        nid.szTip[i] = c;
    }
    nid
}

unsafe fn add_tray(hwnd: HWND) {
    let nid = tray_data(hwnd);
    let _ = Shell_NotifyIconW(NIM_ADD, &nid);
}

unsafe fn remove_tray(hwnd: HWND) {
    let nid = tray_data(hwnd);
    let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
}

fn lp_x(lp: LPARAM) -> f32 {
    (lp.0 & 0xFFFF) as u16 as i16 as f32
}

fn lp_y(lp: LPARAM) -> f32 {
    ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as f32
}

// Row under a client point (physical px). None outside the visible list.
fn row_hit(isl: &Island, x: f32, y: f32) -> Option<usize> {
    if !isl.expanded {
        return None;
    }
    let lay = exp_layout(isl, basket_len(), texts_len());
    if lay.file_visible == 0 {
        return None;
    }
    let (lx, ly) = (x / isl.dpi, y / isl.dpi);
    let top = lay.file_y0 - ROW_H / 2.0;
    if !(16.0..=EXP_W - 16.0).contains(&lx) || ly < top || ly >= top + ROW_H * lay.file_visible as f32 {
        return None;
    }
    Some(((ly - top) / ROW_H) as usize)
}

fn text_row_hit(isl: &Island, x: f32, y: f32) -> Option<usize> {
    if !isl.expanded {
        return None;
    }
    let lay = exp_layout(isl, basket_len(), texts_len());
    if lay.text_visible == 0 {
        return None;
    }
    let (lx, ly) = (x / isl.dpi, y / isl.dpi);
    let top = lay.text_y0 - ROW_H / 2.0;
    if !(16.0..=EXP_W - 16.0).contains(&lx) || ly < top || ly >= top + ROW_H * lay.text_visible as f32 {
        return None;
    }
    Some(((ly - top) / ROW_H) as usize)
}

fn clip_add_hit(isl: &Island, x: f32, y: f32) -> bool {
    if !isl.expanded {
        return false;
    }
    let lay = exp_layout(isl, basket_len(), texts_len());
    let (lx, ly) = (x / isl.dpi, y / isl.dpi);
    (EXP_W - 118.0..=EXP_W - 24.0).contains(&lx)
        && ((lay.text_hdr_y - 11.0)..=(lay.text_hdr_y + 11.0)).contains(&ly)
}

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_NAME: PCWSTR = w!("static-island");

fn exe_path() -> String {
    std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default()
}

// HKCU Run value: absent = never enabled, empty = turned off, path = enabled.
unsafe fn run_value() -> Option<String> {
    let mut buf = [0u16; 512];
    let mut bytes = size_of_val(&buf) as u32;
    let e = RegGetValueW(
        HKEY_CURRENT_USER,
        RUN_KEY,
        RUN_NAME,
        RRF_RT_REG_SZ,
        None,
        Some(buf.as_mut_ptr().cast()),
        Some(&mut bytes),
    );
    if e.0 != 0 {
        return None;
    }
    let units = (bytes as usize / 2).saturating_sub(1);
    Some(String::from_utf16_lossy(&buf[..units]))
}

unsafe fn write_run_value(path: &str) {
    let mut key = HKEY::default();
    if RegCreateKeyExW(
        HKEY_CURRENT_USER,
        RUN_KEY,
        0,
        PCWSTR::null(),
        REG_OPTION_NON_VOLATILE,
        KEY_SET_VALUE,
        None,
        &mut key,
        None,
    )
    .0 != 0
    {
        return;
    }
    let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
    let data = std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), wide.len() * 2);
    let _ = RegSetValueExW(key, RUN_NAME, 0, REG_SZ, Some(data));
    let _ = RegCloseKey(key);
}

fn autostart_on() -> bool {
    unsafe { run_value().is_some_and(|v| !v.is_empty()) }
}

unsafe fn toggle_autostart() {
    if autostart_on() {
        // Empty entry means off, so a manual launch does not turn it back on.
        write_run_value("");
    } else {
        write_run_value(&exe_path());
    }
}

// First run enables it; later runs only repair the path if the exe moved.
unsafe fn ensure_autostart() {
    let exe = exe_path();
    match run_value() {
        Some(v) if v.is_empty() || v == exe => {}
        _ => write_run_value(&exe),
    }
}

unsafe fn tray_menu(hwnd: HWND) {
    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    if let Ok(menu) = CreatePopupMenu() {
        let _ = AppendMenuW(menu, MF_STRING, 2, w!("파일 바스켓 비우기"));
        let _ = AppendMenuW(menu, MF_STRING, 4, w!("텍스트 보관함 비우기"));
        let check = if autostart_on() {
            MF_CHECKED
        } else {
            MF_UNCHECKED
        };
        let _ = AppendMenuW(menu, MF_STRING | check, 3, w!("시작 시 자동 실행"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, 1, w!("종료"));
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            0,
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
        handle_cmd(hwnd, cmd.0 as u32);
    }
}

unsafe fn handle_cmd(hwnd: HWND, cmd: u32) {
    match cmd {
        1 => {
            let _ = DestroyWindow(hwnd);
        }
        2 => {
            if let Ok(mut basket) = BASKET.lock() {
                basket.clear();
            }
            refresh_all();
        }
        3 => toggle_autostart(),
        4 => {
            if let Ok(mut texts) = TEXTS.lock() {
                texts.clear();
            }
            refresh_all();
        }
        _ => {}
    }
}

unsafe extern "system" fn island_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_LBUTTONDOWN => {
            let (x, y) = (lp_x(lp), lp_y(lp));
            let mut removed = false;
            with_island(hwnd, |isl| {
                if action_hit(isl, x, y) {
                    isl.press = Some(Press::Action);
                    let _ = SetCapture(hwnd);
                    return;
                }
                if clip_add_hit(isl, x, y) {
                    isl.press = Some(Press::ClipAdd);
                    let _ = SetCapture(hwnd);
                    return;
                }
                if let Some(row) = text_row_hit(isl, x, y) {
                    if x / isl.dpi >= EXP_W - 48.0 {
                        if let Ok(mut texts) = TEXTS.lock() {
                            if row < texts.len() {
                                texts.remove(row);
                                removed = true;
                            }
                        }
                    } else {
                        // Click pastes; moving first turns it into a drag.
                        isl.press = Some(Press::TextRow { row, x, y });
                        let _ = SetCapture(hwnd);
                    }
                    return;
                }
                let Some(row) = row_hit(isl, x, y) else {
                    return;
                };
                if x / isl.dpi >= EXP_W - 48.0 {
                    // × removes one item.
                    if let Ok(mut basket) = BASKET.lock() {
                        if row < basket.len() {
                            basket.remove(row);
                            removed = true;
                        }
                    }
                } else {
                    // Count as a click (toggle) unless the cursor moves first.
                    isl.press = Some(Press::Row { row, x, y });
                    let _ = SetCapture(hwnd);
                }
            });
            if removed {
                refresh_all();
            }

            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let mut row = None;
            let mut action = false;
            let mut text = None;
            let mut clip_add = false;
            with_island(hwnd, |isl| match isl.press.take() {
                Some(Press::Row { row: r, .. }) => {
                    row = Some(r);
                    let _ = ReleaseCapture();
                }
                Some(Press::TextRow { row: r, .. }) => {
                    text = TEXTS.lock().ok().and_then(|t| t.get(r).cloned());
                    let _ = ReleaseCapture();
                }
                Some(Press::ClipAdd) => {
                    clip_add = true;
                    let _ = ReleaseCapture();
                }
                Some(Press::Action) => {
                    action = true;
                    let _ = ReleaseCapture();
                }
                None => {}
            });
            if action {
                show_blackout();
                return LRESULT(0);
            }
            if clip_add {
                if let Some(t) = clipboard_text(hwnd) {
                    clipboard_add_text(&t);
                }
                refresh_all();
                return LRESULT(0);
            }
            if let Some(t) = text {
                paste_text(hwnd, &t);
                return LRESULT(0);
            }
            if let Some(row) = row {
                if let Ok(mut basket) = BASKET.lock() {
                    if let Some(item) = basket.get_mut(row) {
                        item.selected = !item.selected;
                    }
                }
                refresh_all();
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, y) = (lp_x(lp), lp_y(lp));
            let mut drag = None;
            let mut drag_text = None;
            with_island(hwnd, |isl| {
                let limit = 4.0 * isl.dpi;
                match isl.press {
                    Some(Press::Row { row, x: px, y: py }) => {
                        let (dx, dy) = (x - px, y - py);
                        if dx * dx + dy * dy > limit * limit {
                            isl.press = None;
                            let _ = ReleaseCapture();
                            drag = BASKET.lock().ok().map(|b| drag_paths(&b, row));
                        }
                    }
                    Some(Press::TextRow { row, x: px, y: py }) => {
                        let (dx, dy) = (x - px, y - py);
                        if dx * dx + dy * dy > limit * limit {
                            isl.press = None;
                            let _ = ReleaseCapture();
                            drag_text = TEXTS.lock().ok().and_then(|t| t.get(row).cloned());
                        }
                    }
                    Some(Press::Action) | Some(Press::ClipAdd) => {
                        // Don't arm a drag from buttons.
                    }
                    None => {}
                }
                if drag.is_none() && drag_text.is_none() && !isl.expanded {
                    set_expanded(isl, true);
                }
            });
            if let Some(paths) = drag {
                if !paths.is_empty() {
                    let _ = drag_out(hwnd, &paths);
                    // The destination may have moved the files; drop paths that no longer exist.
                    if let Ok(mut basket) = BASKET.lock() {
                        basket.retain(|b| Path::new(&b.path).exists());
                    }
                }
                with_island(hwnd, |isl| set_expanded(isl, false));
                refresh_all();
                return LRESULT(0);
            }
            if let Some(text) = drag_text {
                let _ = drag_text_out(&text);
                refresh_all();
                return LRESULT(0);
            }
            let mut tme = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            let _ = TrackMouseEvent(&mut tme);
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with_island(hwnd, |isl| {
                // Resizing on expand can emit a synthetic leave while the cursor is
                // still on the panel. Do not re-arm tracking here: that can loop on
                // WM_MOUSELEAVE and starve timers/clicks. TIMER_HOVER and the next
                // WM_MOUSEMOVE handle real exits instead.
                if isl.expanded && cursor_inside(isl) {
                    return;
                }
                if isl.press.take().is_some() {
                    let _ = ReleaseCapture();
                }
                if isl.expanded {
                    set_expanded(isl, false);
                }
            });
            LRESULT(0)
        }
        WM_TIMER => {
            if wp.0 == TIMER_HOVER {
                with_island(hwnd, |isl| {
                    if hover_expired(isl.expanded, cursor_inside(isl)) {
                        if isl.press.take().is_some() {
                            let _ = ReleaseCapture();
                        }
                        set_expanded(isl, false);
                    }
                });
                return LRESULT(0);
            }
            with_island(hwnd, |isl| {
                // Hide only on monitors where the foreground app is fullscreen.
                let covered = foreground_fullscreen_on(&isl.mon);
                if covered != isl.hidden {
                    isl.hidden = covered;
                    if covered {
                        if isl.expanded {
                            isl.expanded = false;
                            isl.cpu_prev = None;
                            let _ = KillTimer(isl.hwnd, TIMER_HOVER);
                        }
                        isl.press = None;
                        let _ = ReleaseCapture();
                        let _ = ShowWindow(isl.hwnd, SW_HIDE);
                    } else {
                        let _ = ShowWindow(isl.hwnd, SW_SHOWNOACTIVATE);
                        place(isl);
                        render(isl);
                        arm(isl);
                    }
                }
                if isl.hidden {
                    return;
                }
                // Fullscreen apps / shell transitions can push a window out of the topmost band.
                let _ = SetWindowPos(
                    isl.hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
                render(isl);
                arm(isl);
            });
            LRESULT(0)
        }
        WM_DPICHANGED => {
            // Window not resized yet, so new DPI comes from wParam, not GetDpiForWindow.
            let new_dpi = ((wp.0 >> 16) & 0xFFFF) as f32 / 96.0;
            with_island(hwnd, |isl| {
                isl.dpi = new_dpi;
                set_expanded(isl, isl.expanded);
            });
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe extern "system" fn host_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        m if m == WM_TRAY => {
            let ev = (lp.0 as u32) & 0xFFFF;
            if ev == WM_RBUTTONUP || ev == WM_CONTEXTMENU {
                tray_menu(hwnd);
            }
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            reconcile();
            LRESULT(0)
        }
        WM_COMMAND => {
            handle_cmd(hwnd, (wp.0 & 0xFFFF) as u32);
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            remove_tray(hwnd);
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn centers_on_any_monitor() {
        let primary = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        assert_eq!(centered_x(&primary, 180), 870);
        let secondary = RECT {
            left: 1920,
            top: 0,
            right: 3840,
            bottom: 1080,
        };
        assert_eq!(centered_x(&secondary, 180), 2790);
        let left_of_primary = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        };
        assert_eq!(centered_x(&left_of_primary, 180), -1050);
    }

    #[test]
    fn cpu_percent_from_cumulative_deltas() {
        // kernel includes idle; 100 idle of 200 total = 50% used.
        assert_eq!(cpu_percent((0, 0, 0), (100, 100, 100)), 50);
        assert_eq!(cpu_percent((0, 0, 0), (100, 100, 0)), 0);
        assert_eq!(cpu_percent((50, 50, 50), (50, 50, 50)), 0);
        assert_eq!(cpu_percent((0, 0, 0), (0, 100, 0)), 100);
    }

    #[test]
    fn drag_picks_selection_or_single_row() {
        let items = vec![
            DropFile {
                path: r"C:\a\one.txt".into(),
                selected: true,
            },
            DropFile {
                path: r"C:\a\two.txt".into(),
                selected: true,
            },
            DropFile {
                path: r"C:\a\three.txt".into(),
                selected: false,
            },
        ];
        // Selected row drags the whole selection.
        assert_eq!(drag_paths(&items, 1).len(), 2);
        // Unselected row drags only itself.
        assert_eq!(drag_paths(&items, 2), vec![r"C:\a\three.txt".to_string()]);
        assert!(drag_paths(&items, 3).is_empty());
        assert_eq!(file_name(r"C:\a\보고서.pdf"), "보고서.pdf");
    }

    #[test]
    fn battery_text_marks_charging() {
        assert_eq!(battery_text(Some((80, false))), " 80%");
        assert_eq!(battery_text(Some((80, true))), " 80%+");
        assert_eq!(battery_text(None), " --");
    }

    #[test]
    fn b64_matches_standard() {
        assert_eq!(b64(b"opencode:test"), "b3BlbmNvZGU6dGVzdA==");
        assert_eq!(b64(b"a"), "YQ==");
        assert_eq!(b64(b"ab"), "YWI=");
        assert_eq!(b64(b"abc"), "YWJj");
    }

    #[test]
    fn json_str_reads_service_fields() {
        let s = r#"{"id":"1f","version":"2.6.7","url":"http://127.0.0.1:28894","password":"p@ss/w+rd"}"#;
        assert_eq!(json_str(s, "url").as_deref(), Some("http://127.0.0.1:28894"));
        assert_eq!(json_str(s, "password").as_deref(), Some("p@ss/w+rd"));
        assert_eq!(json_str(s, "missing"), None);
    }

    #[test]
    fn notch_shape_rounds_bottom_only() {
        let (w, h, r) = (180.0, 30.0, 13.0);
        assert!(inside_shape(90.0, 15.0, w, h, r));
        assert!(inside_shape(1.0, 1.0, w, h, r), "top corners stay square");
        assert!(!inside_shape(0.5, h - 0.5, w, h, r), "bottom corners cut");
        assert!(!inside_shape(90.0, h + 0.1, w, h, r));
        assert!(inside_shape(90.0, h - 0.1, w, h, r));
    }

    #[test]
    fn json_str_unescapes_quotes_and_unicode() {
        let s = r#"{"title":"a \"b\" \u002d \uD55C\uAE00","id":"ses_1"}"#;
        assert_eq!(json_str(s, "title").as_deref(), Some("a \"b\" - 한글"));
    }

    #[test]
    fn fullscreen_style_excludes_windowed_and_maximized() {
        // Popup, no caption/thickframe => fullscreen candidate.
        assert!(fullscreen_style(WS_POPUP.0));
        // Observed real browser fullscreen styles: Chrome and Firefox (keeps WS_MAXIMIZE).
        assert!(fullscreen_style(0x160B_0000));
        assert!(fullscreen_style(0x170B_0000));
        // Normal windowed frame and maximized framed windows never count.
        assert!(!fullscreen_style(WS_OVERLAPPEDWINDOW.0));
        assert!(!fullscreen_style(WS_OVERLAPPEDWINDOW.0 | WS_MAXIMIZE.0));
        assert!(!fullscreen_style(WS_POPUP.0 | WS_CAPTION.0));
        assert!(!fullscreen_style(WS_POPUP.0 | WS_THICKFRAME.0));
    }

    #[test]
    fn hover_check_keeps_expanded_while_cursor_inside() {
        assert!(!hover_expired(true, true));
        assert!(hover_expired(true, false));
        assert!(!hover_expired(false, false));
        assert!(!hover_expired(false, true));
    }

    #[test]
    fn collapsed_shape_is_inside_expanded_shape() {
        // Expanded panel must always contain the collapsed pill so expanding never
        // leaves the cursor outside and triggers a collapse loop.
        let mut x = 0.0;
        while x <= COL_W {
            let mut y = 0.0;
            while y <= COL_H {
                if inside_shape(x, y, COL_W, COL_H, RADIUS) {
                    assert!(
                        inside_shape(x, y, EXP_W, EXP_H, RADIUS),
                        "missing expanded coverage at {x},{y}"
                    );
                }
                y += 1.0;
            }
            x += 1.0;
        }
    }

    #[test]
    fn fullscreen_cover_is_per_monitor() {
        let m1 = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        let m2 = RECT { left: 1920, top: 0, right: 3840, bottom: 1080 };
        let full1 = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        let borderless = RECT { left: -1, top: -1, right: 1921, bottom: 1081 };
        let windowed = RECT { left: 100, top: 100, right: 1800, bottom: 1000 };
        assert!(rect_covers(&full1, &m1));
        assert!(rect_covers(&borderless, &m1));
        assert!(!rect_covers(&full1, &m2), "other monitor stays visible");
        assert!(!rect_covers(&windowed, &m1));
    }

    #[test]
    fn clipboard_add_skips_blank_and_duplicates() {
        TEXTS.lock().unwrap().clear();
        clipboard_add_text("  \n\t ");
        clipboard_add_text("hello");
        clipboard_add_text("hello");
        clipboard_add_text("world");
        assert_eq!(*TEXTS.lock().unwrap(), vec!["world", "hello"]);
        TEXTS.lock().unwrap().clear();
    }

    #[test]
    fn fmt_enum_advances_resets_and_clones() {
        unsafe {
            let e: IEnumFORMATETC = FmtEnum {
                items: vec![text_format()],
                pos: AtomicUsize::new(0),
            }
            .into();
            let mut f = [FORMATETC::default()];
            let mut got = 0u32;
            assert_eq!(e.Next(&mut f, Some(&mut got)), S_OK);
            assert_eq!(got, 1);
            assert_eq!(e.Next(&mut f, Some(&mut got)), S_FALSE);
            assert_eq!(got, 0);
            e.Reset().unwrap();
            assert!(e.Clone().unwrap().Next(&mut f, Some(&mut got)) == S_OK);
            assert_eq!(got, 1);
            e.Skip(1).unwrap();
            assert_eq!(e.Next(&mut f, Some(&mut got)), S_FALSE);
            assert_eq!(got, 0);
        }
    }

    #[test]
    fn running_ids_only_include_running_entries() {
        let body = r#"{"data":{"ses_a":{"type":"running"},"ses_b":{"type":"idle"},"ses_c":{"type":"running"}}}"#;
        assert_eq!(parse_running_ids(body), vec!["ses_a", "ses_c"]);
        assert!(parse_running_ids(r#"{"data":{}}"#).is_empty());
    }
}
