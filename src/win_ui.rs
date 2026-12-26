//! Edge strip that recognises dragged files (OLE), and finding the folder under the cursor.
// HWND is an opaque number, not a pointer to read.
#![allow(clippy::not_unsafe_ptr_arg_deref)]
use crate::{
    bulk::{Bulk, Desk, Dest, Label},
    layout::{Point, Rect},
    proto::{Frame, Kind},
    reopen::{Content, Target, Win},
    video, win_apps, win_cursor, win_video,
};
use std::{
    ffi::{OsString, c_void},
    os::windows::{ffi::OsStringExt, process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
    ptr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering},
    },
    thread,
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::{Dwm::DwmSetWindowAttribute, Gdi::*},
    Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL},
    System::{
        Com::{DVASPECT_CONTENT, FORMATETC, STGMEDIUM, TYMED_HGLOBAL},
        LibraryLoader::GetModuleHandleW,
        Ole::{CF_HDROP, DROPEFFECT_COPY, DROPEFFECT_NONE, OleInitialize, RegisterDragDrop, ReleaseStgMedium},
    },
    UI::{
        HiDpi::GetDpiForWindow,
        Shell::{DragQueryFileW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW},
        WindowsAndMessaging::*,
    },
};

static HWND_STRIP: AtomicIsize = AtomicIsize::new(0);
static HWND_LABEL: AtomicIsize = AtomicIsize::new(0);
static LABEL: Mutex<Option<Label>> = Mutex::new(None);
static ZONE: Mutex<Option<Rect>> = Mutex::new(None);
static FILES_OVER: AtomicBool = AtomicBool::new(false);
static CARRY: AtomicU32 = AtomicU32::new(0);

/// Hand-written IDropTarget: it lives as long as the program, so reference counting isn't needed.
#[repr(C)]
struct DropTarget {
    vtbl: *const Vtbl,
    bulk: Arc<Bulk>,
}

type This = *mut DropTarget;
type Data = *mut *const DataVtbl;

#[repr(C)]
struct Vtbl {
    query: unsafe extern "system" fn(This, *const windows_sys::core::GUID, *mut *mut c_void) -> i32,
    add_ref: unsafe extern "system" fn(This) -> u32,
    release: unsafe extern "system" fn(This) -> u32,
    enter: unsafe extern "system" fn(This, Data, u32, POINTL, *mut u32) -> i32,
    over: unsafe extern "system" fn(This, u32, POINTL, *mut u32) -> i32,
    leave: unsafe extern "system" fn(This) -> i32,
    drop: unsafe extern "system" fn(This, Data, u32, POINTL, *mut u32) -> i32,
}

/// Start of IDataObject's table: GetData is all we need.
#[repr(C)]
struct DataVtbl {
    unknown: [*const c_void; 3],
    get_data: unsafe extern "system" fn(Data, *const FORMATETC, *mut STGMEDIUM) -> i32,
}

static VTBL: Vtbl = Vtbl { query, add_ref, release, enter, over, leave, drop: on_drop };

unsafe extern "system" fn query(this: This, iid: *const windows_sys::core::GUID, out: *mut *mut c_void) -> i32 {
    // IUnknown {00000000-...} and IDropTarget {00000122-...}
    let id = unsafe { &*iid };
    let ours =
        matches!(id.data1, 0 | 0x122) && (id.data2, id.data3) == (0, 0) && id.data4 == [0xC0, 0, 0, 0, 0, 0, 0, 0x46];
    unsafe { *out = if ours { this.cast() } else { ptr::null_mut() } };
    if ours { S_OK } else { E_NOINTERFACE }
}
unsafe extern "system" fn add_ref(_: This) -> u32 {
    1
}
unsafe extern "system" fn release(_: This) -> u32 {
    1
}
fn effect(out: *mut u32) {
    // Always copy: the original must never be moved.
    let files = FILES_OVER.load(Ordering::Relaxed);
    unsafe { *out = if files { *out & DROPEFFECT_COPY } else { DROPEFFECT_NONE } };
}
unsafe extern "system" fn enter(_: This, data: Data, _: u32, _: POINTL, eff: *mut u32) -> i32 {
    FILES_OVER.store(!unsafe { paths(data) }.is_empty(), Ordering::Relaxed);
    effect(eff);
    S_OK
}
unsafe extern "system" fn over(_: This, _: u32, _: POINTL, eff: *mut u32) -> i32 {
    effect(eff);
    S_OK
}
unsafe extern "system" fn leave(_: This) -> i32 {
    FILES_OVER.store(false, Ordering::Relaxed);
    S_OK
}
unsafe extern "system" fn on_drop(this: This, data: Data, _: u32, _: POINTL, eff: *mut u32) -> i32 {
    FILES_OVER.store(false, Ordering::Relaxed);
    zone(None);
    park_cursor();
    let session = CARRY.swap(0, Ordering::Relaxed);
    let files = unsafe { paths(data) };
    // Dropped on the strip without pushing past it: nothing is sent.
    if session == 0 || files.is_empty() {
        unsafe { *eff = DROPEFFECT_NONE };
    } else {
        unsafe { *eff &= DROPEFFECT_COPY };
        unsafe { &*this }.bulk.send_files(session, files, Kind::Drag);
    }
    S_OK
}

unsafe fn paths(data: Data) -> Vec<PathBuf> {
    let f = FORMATETC {
        cfFormat: CF_HDROP,
        ptd: ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT,
        lindex: -1,
        tymed: TYMED_HGLOBAL as u32,
    };
    unsafe {
        let mut m: STGMEDIUM = std::mem::zeroed();
        if data.is_null() || ((**data).get_data)(data, &f, &mut m) != S_OK {
            return vec![];
        }
        let h = m.u.hGlobal;
        let out = (0..DragQueryFileW(h, u32::MAX, ptr::null_mut(), 0))
            .map(|i| {
                let mut b = vec![0u16; DragQueryFileW(h, i, ptr::null_mut(), 0) as usize + 1];
                let n = DragQueryFileW(h, i, b.as_mut_ptr(), b.len() as u32) as usize;
                PathBuf::from(OsString::from_wide(&b[..n]))
            })
            .collect();
        ReleaseStgMedium(&mut m);
        out
    }
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn target(bulk: Arc<Bulk>) -> This {
    Box::into_raw(Box::new(DropTarget { vtbl: &VTBL, bulk }))
}

/// Creates the hidden strip on a thread that handles its messages.
pub fn start(bulk: Arc<Bulk>) {
    thread::spawn(move || unsafe {
        OleInitialize(ptr::null());
        let class = wide("FlingdeskEdge");
        let inst = GetModuleHandleW(ptr::null());
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.lpfnWndProc = Some(DefWindowProcW);
        wc.hInstance = inst;
        wc.lpszClassName = class.as_ptr();
        RegisterClassW(&wc);
        let ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED;
        let hwnd = CreateWindowExW(
            ex,
            class.as_ptr(),
            ptr::null(),
            WS_POPUP,
            0,
            0,
            1,
            1,
            ptr::null_mut(),
            ptr::null_mut(),
            inst,
            ptr::null(),
        );
        // Almost transparent: fully transparent it wouldn't receive drags.
        SetLayeredWindowAttributes(hwnd, 0, 1, LWA_ALPHA);
        let r = RegisterDragDrop(hwnd, target(bulk).cast());
        if hwnd.is_null() || r != S_OK {
            crate::log!("Dragging files to the Mac isn't available ({r:#x}).");
            return;
        }
        HWND_STRIP.store(hwnd as isize, Ordering::Relaxed);
        HWND_LABEL.store(create_label(inst) as isize, Ordering::Relaxed);
        let mut m: MSG = std::mem::zeroed();
        while GetMessageW(&mut m, ptr::null_mut(), 0, 0) > 0 {
            DispatchMessageW(&m);
        }
    });
}

pub fn zone(r: Option<Rect>) {
    let hwnd = HWND_STRIP.load(Ordering::Relaxed) as HWND;
    if hwnd.is_null() {
        return;
    }
    if std::mem::replace(&mut *ZONE.lock().unwrap(), r) == r {
        return;
    }
    let common = SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
    unsafe {
        match r {
            Some(r) => SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                r.x as i32,
                r.y as i32,
                r.w as i32,
                r.h as i32,
                common | SWP_SHOWWINDOW,
            ),
            None => {
                FILES_OVER.store(false, Ordering::Relaxed);
                SetWindowPos(
                    hwnd,
                    ptr::null_mut(),
                    0,
                    0,
                    0,
                    0,
                    common | SWP_HIDEWINDOW | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
                )
            }
        }
    };
}

pub fn files_over() -> bool {
    FILES_OVER.load(Ordering::Relaxed)
}

pub fn begin_carry(session: u32) {
    CARRY.store(session, Ordering::Relaxed);
}

/// Puts the cursor away: invisible, and at the right edge so it doesn't trigger anything.
pub fn park_cursor() {
    unsafe {
        let (x, y) = (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN));
        let (w, h) = (GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN));
        SetCursorPos(x + w - 1, y + h * 2 / 5);
    }
    win_cursor::hide();
}

const LABEL_W: i32 = 260;
const LABEL_H: i32 = 44;

unsafe fn create_label(inst: HINSTANCE) -> HWND {
    let class = wide("FlingdeskLabel");
    unsafe {
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.lpfnWndProc = Some(label_proc);
        wc.hInstance = inst;
        wc.lpszClassName = class.as_ptr();
        RegisterClassW(&wc);
        // Transparent to clicks: it must never be "under" the cursor.
        let ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT;
        let hwnd = CreateWindowExW(
            ex,
            class.as_ptr(),
            ptr::null(),
            WS_POPUP,
            0,
            0,
            LABEL_W,
            LABEL_H,
            ptr::null_mut(),
            ptr::null_mut(),
            inst,
            ptr::null(),
        );
        SetLayeredWindowAttributes(hwnd, 0, 235, LWA_ALPHA);
        let round = 2i32; // DWMWCP_ROUND, on Windows 11
        DwmSetWindowAttribute(hwnd, 33, (&raw const round).cast(), 4);
        hwnd
    }
}

unsafe extern "system" fn label_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg != WM_PAINT {
        return unsafe { DefWindowProcW(hwnd, msg, w, l) };
    }
    let label = LABEL.lock().unwrap().clone().unwrap_or_default();
    unsafe {
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let dc = BeginPaint(hwnd, &mut ps);
        let px = |v: i32| v * GetDpiForWindow(hwnd) as i32 / 96;
        let mut r: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut r);
        let bg = CreateSolidBrush(0x0030_2C2B);
        FillRect(dc, &r, bg);
        DeleteObject(bg);

        let name = wide(if label.name.is_empty() { "file" } else { &label.name });
        let attr = if label.dir { FILE_ATTRIBUTE_DIRECTORY } else { FILE_ATTRIBUTE_NORMAL };
        let mut info: SHFILEINFOW = std::mem::zeroed();
        let size = size_of::<SHFILEINFOW>() as u32;
        // Icon based on the name: the file may not have arrived yet.
        SHGetFileInfoW(name.as_ptr(), attr, &mut info, size, SHGFI_ICON | SHGFI_LARGEICON | SHGFI_USEFILEATTRIBUTES);
        if !info.hIcon.is_null() {
            DrawIconEx(dc, px(8), px(8), info.hIcon, px(28), px(28), 0, ptr::null_mut(), DI_NORMAL);
            DestroyIcon(info.hIcon);
        }

        let face = wide("Segoe UI");
        let font = CreateFontW(-px(14), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
        let old = SelectObject(dc, font);
        SetBkMode(dc, TRANSPARENT as _);
        SetTextColor(dc, 0x00FF_FFFF);
        let mut text = wide(&label.text);
        r.left = px(44);
        r.right -= px(10);
        DrawTextW(dc, text.as_mut_ptr(), -1, &mut r, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX);
        SelectObject(dc, old);
        DeleteObject(font);
        EndPaint(hwnd, &ps);
    }
    0
}

pub fn label(l: Option<(Label, Point)>) {
    let hwnd = HWND_LABEL.load(Ordering::Relaxed) as HWND;
    if hwnd.is_null() {
        return;
    }
    let (l, at) = l.unzip();
    let changed = {
        let mut cur = LABEL.lock().unwrap();
        let changed = *cur != l;
        *cur = l;
        changed
    };
    let common = SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
    unsafe {
        if let Some((x, y)) = at {
            let px = |v: i32| v * GetDpiForWindow(hwnd) as i32 / 96;
            let (x, y) = (x as i32 + px(14), y as i32 + px(18));
            SetWindowPos(hwnd, HWND_TOPMOST, x, y, px(LABEL_W), px(LABEL_H), common | SWP_SHOWWINDOW);
            if changed {
                InvalidateRect(hwnd, ptr::null(), 0);
            }
        } else if changed {
            SetWindowPos(
                hwnd,
                ptr::null_mut(),
                0,
                0,
                0,
                0,
                common | SWP_HIDEWINDOW | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
            );
        }
    }
}

/// Prints the folder of the given File Explorer window; "desktop" and "downloads" for the special
/// folders. With several tabs, picks the one that names the window.
const FOLDER_PS: &str = r#"
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$what, $title = $env:FLINGDESK_FIND, $env:FLINGDESK_TITLE
$shell = New-Object -ComObject Shell.Application
if ($what -eq 'desktop') { [Environment]::GetFolderPath('Desktop') }
elseif ($what -eq 'download') { $shell.NameSpace('shell:Downloads').Self.Path }
else {
  $w = @($shell.Windows() | Where-Object { $_.HWND -eq [int64]$what })
  $t = @($w | Where-Object { $n = $_.Document.Folder.Title; $n -and $title.StartsWith($n) } | Sort-Object { -$_.Document.Folder.Title.Length })
  $f = if ($t) { $t[0] } elseif ($w.Count -eq 1) { $w[0] }
  if ($f) { $f.Document.Folder.Self.Path }
}"#;

/// Runs a script without windows; parameters travel as environment variables.
pub fn powershell(script: &str, what: &str, title: &str) -> Option<String> {
    let out = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("FLINGDESK_FIND", what)
        .env("FLINGDESK_TITLE", title)
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .output()
        .ok()?;
    let s = String::from_utf8_lossy(&out.stdout).trim_start_matches('\u{feff}').trim().to_string();
    (!s.is_empty()).then_some(s)
}

fn folder(what: &str, title: &str) -> Option<PathBuf> {
    powershell(FOLDER_PS, what, title).map(PathBuf::from).filter(|p| p.is_absolute() && p.is_dir())
}

pub fn explorer_folder(h: HWND) -> Option<PathBuf> {
    folder(&(h as isize).to_string(), &title_of(h))
}

fn text(f: unsafe extern "system" fn(HWND, *mut u16, i32) -> i32, h: HWND) -> String {
    let mut b = [0u16; 512];
    let n = unsafe { f(h, b.as_mut_ptr(), 512) };
    String::from_utf16_lossy(&b[..n.max(0) as usize])
}
pub fn title_of(h: HWND) -> String {
    text(GetWindowTextW, h)
}
pub fn class_of(h: HWND) -> String {
    text(GetClassNameW, h)
}

pub fn folder_under(p: Point) -> Option<PathBuf> {
    let h = unsafe { GetAncestor(WindowFromPoint(POINT { x: p.0 as i32, y: p.1 as i32 }), GA_ROOT) };
    match class_of(h).as_str() {
        "Progman" | "WorkerW" => folder("desktop", ""),
        "CabinetWClass" => explorer_folder(h),
        _ => None,
    }
}

pub struct WinDesk;

impl Desk for WinDesk {
    fn capture(&self, w: Win) -> Result<Content, String> {
        win_apps::capture(w)
    }
    fn open(&self, t: &Target, f: Frame) -> Result<(), String> {
        win_apps::open(t, &crate::win::monitors(), f)
    }
    fn minimize(&self, w: Win) {
        win_apps::minimize(w)
    }
    fn stream(&self, w: Win, f: Frame) -> Result<(), String> {
        video::global().ok_or("Video isn't available")?.start(w, f)
    }
    fn send_back(&self, w: Win) -> bool {
        let id = win_video::view_id(w);
        if let (Some(id), Some(v)) = (id, video::global()) {
            v.close_view(id);
        }
        id.is_some()
    }
    fn folder_at(&self, p: Point) -> Option<Dest> {
        if let Some(dir) = folder_under(p) {
            return Some(Dest { dir, reveal: false });
        }
        Some(Dest { dir: folder("download", "")?, reveal: true })
    }
    fn reveal(&self, file: &Path) {
        win_apps::reveal(file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arboard::Clipboard;
    use windows_sys::Win32::System::Ole::OleGetClipboard;

    #[test]
    fn special_folders() {
        assert!(folder("desktop", "").is_some());
        assert!(folder("download", "").is_some());
        assert_eq!(folder("12345", "x"), None);
    }

    /// Uses the clipboard to get a real IDataObject with files inside.
    #[test]
    #[ignore]
    fn gets_files_from_the_strip() {
        let file = std::env::temp_dir().join("flingdesk è.txt");
        std::fs::write(&file, "x").unwrap();
        let bulk = Bulk::new(
            std::env::temp_dir().join("flingdesk-stage-ole"),
            std::env::temp_dir().join("flingdesk-doc"),
            WinDesk,
        );
        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        bulk.attach(1, tx);
        Clipboard::new().unwrap().set().file_list(&[&file]).unwrap();
        unsafe {
            OleInitialize(ptr::null());
            let mut data = ptr::null_mut();
            assert_eq!(OleGetClipboard(&mut data), S_OK);
            let (t, data, p) = (target(bulk), data.cast(), POINTL { x: 0, y: 0 });
            assert_eq!(paths(data), std::slice::from_ref(&file));
            let mut eff = 7;
            enter(t, data, 0, p, &mut eff);
            assert!(files_over() && eff == DROPEFFECT_COPY);
            // Without pushing past the edge nothing is sent.
            on_drop(t, data, 0, p, &mut eff);
            assert_eq!(eff, DROPEFFECT_NONE);
            begin_carry(9);
            eff = 7;
            enter(t, data, 0, p, &mut eff);
            on_drop(t, data, 0, p, &mut eff);
            assert_eq!(eff, DROPEFFECT_COPY);
        }
        let first = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert!(
            matches!(first, crate::proto::Msg::FilesBegin { id: 9, kind: Kind::Drag, title } if title.count == 1 && title.bytes == 1)
        );
        std::fs::remove_file(file).unwrap();
    }
}
