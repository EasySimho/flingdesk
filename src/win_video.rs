//! Streamed windows, Windows side: capture (Windows.Graphics.Capture), control and view.
// HWND is an opaque number, not a pointer to read.
#![allow(clippy::not_unsafe_ptr_arg_deref)]
use crate::{
    codec::Pool,
    layout::Rect,
    proto::{Button, Frame, Key, Msg, ViewInput},
    reopen::Win,
    video::{Image, Screen, Slot, Video, fit, place},
    win, win_apps, win_cursor,
    win_ui::{park_cursor, title_of, wide},
};
use std::{
    collections::HashMap,
    ptr,
    sync::{
        Arc, Condvar, Mutex, Once,
        atomic::{AtomicIsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use windows::{
    Foundation::TypedEventHandler,
    Graphics::{
        Capture::{Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession},
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
        SizeInt32,
    },
    Win32::{
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_HARDWARE,
            Direct3D11::*,
            Dxgi::{
                Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC},
                IDXGIDevice,
            },
        },
        System::WinRT::{
            Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
            Graphics::Capture::IGraphicsCaptureItemInterop,
            RO_INIT_MULTITHREADED, RoInitialize,
        },
    },
    core::{Interface, factory},
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::{Dwm::DwmGetWindowAttribute, Gdi::*},
    System::LibraryLoader::{GetModuleHandleW, LoadLibraryW},
    UI::{HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

/// Visible border: Windows also counts a transparent margin around it.
fn visible(h: HWND) -> Rect {
    let mut r: RECT = unsafe { std::mem::zeroed() };
    // 9 = DWMWA_EXTENDED_FRAME_BOUNDS
    if unsafe { DwmGetWindowAttribute(h, 9, (&raw mut r).cast(), size_of::<RECT>() as u32) } != 0 {
        return win_apps::rect_of(h);
    }
    Rect { x: r.left as f64, y: r.top as f64, w: (r.right - r.left) as f64, h: (r.bottom - r.top) as f64 }
}

fn scale_of(h: HWND) -> f64 {
    unsafe { GetDpiForWindow(h) }.max(96) as f64 / 96.0
}

fn pid_of(h: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(h, &mut pid) };
    pid
}

/// The window, or one of its menus or dialogs, is in front.
fn in_front(h: HWND) -> bool {
    let f = unsafe { GetForegroundWindow() };
    f == h || (!f.is_null() && pid_of(f) == pid_of(h) && unsafe { GetAncestor(f, GA_ROOTOWNER) } == h)
}

// --- Capture ---

struct Gpu {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    rt: IDirect3DDevice,
    staging: Option<(ID3D11Texture2D, u32, u32)>,
    pool: Pool,
}

const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;

impl Gpu {
    fn new() -> windows::core::Result<Gpu> {
        let (mut device, mut ctx) = (None, None);
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut ctx),
            )?;
            let (device, ctx): (ID3D11Device, ID3D11DeviceContext) = (device.unwrap(), ctx.unwrap());
            let rt = CreateDirect3D11DeviceFromDXGIDevice(&device.cast::<IDXGIDevice>()?)?.cast()?;
            Ok(Gpu { device, ctx, rt, staging: None, pool: Pool::default() })
        }
    }

    /// Reads part (x, y, w, h) of the frame from the graphics card.
    fn read(&mut self, f: &Direct3D11CaptureFrame, x: u32, y: u32, w: u32, h: u32) -> windows::core::Result<Image> {
        unsafe {
            let tex: ID3D11Texture2D = f.Surface()?.cast::<IDirect3DDxgiInterfaceAccess>()?.GetInterface()?;
            let mut d = D3D11_TEXTURE2D_DESC::default();
            tex.GetDesc(&mut d);
            let (x, y) = (x.min(d.Width - 1), y.min(d.Height - 1));
            let (w, h) = (w.min(d.Width - x).max(1), h.min(d.Height - y).max(1));
            if self.staging.as_ref().is_none_or(|s| (s.1, s.2) != (w, h)) {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: w,
                    Height: h,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_STAGING,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    ..Default::default()
                };
                let mut t = None;
                self.device.CreateTexture2D(&desc, None, Some(&mut t))?;
                self.staging = t.map(|t| (t, w, h));
            }
            let t = &self.staging.as_ref().unwrap().0.clone();
            let b = D3D11_BOX { left: x, top: y, front: 0, right: x + w, bottom: y + h, back: 1 };
            self.ctx.CopySubresourceRegion(t, 0, 0, 0, 0, &tex, 0, Some(&b));
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx.Map(t, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
            let stride = m.RowPitch as usize;
            // The last row may lack its trailing padding.
            let n = stride * (h as usize - 1) + w as usize * 4;
            let img = Image::from_rows(
                &mut self.pool,
                std::slice::from_raw_parts(m.pData.cast(), n),
                stride,
                w as usize,
                h as usize,
            );
            self.ctx.Unmap(t, 0);
            Ok(img)
        }
    }
}

/// Rings when a frame is ready, so no time is lost checking.
#[derive(Default)]
struct Bell(Mutex<bool>, Condvar);

impl Bell {
    fn ring(&self) {
        *self.0.lock().unwrap() = true;
        self.1.notify_one();
    }
    fn wait(&self, max: Duration) {
        let (mut g, _) = self.1.wait_timeout_while(self.0.lock().unwrap(), max, |rung| !*rung).unwrap();
        *g = false;
    }
}

/// A source (window or screen) and its last frame.
struct Feed {
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    size: SizeInt32,
    last: Option<Direct3D11CaptureFrame>,
}

impl Feed {
    fn new(gpu: &Gpu, bell: &Arc<Bell>, item: GraphicsCaptureItem) -> windows::core::Result<Feed> {
        let size = item.Size()?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&gpu.rt, FORMAT, 3, size)?;
        let bell = bell.clone();
        pool.FrameArrived(&TypedEventHandler::new(move |_, _| {
            bell.ring();
            Ok(())
        }))?;
        let session = pool.CreateCaptureSession(&item)?;
        let _ = session.SetIsCursorCaptureEnabled(false);
        let _ = session.SetIsBorderRequired(false);
        session.StartCapture()?;
        Ok(Feed { pool, session, size, last: None })
    }
    /// `true` if something new arrived.
    fn poll(&mut self, gpu: &Gpu) -> bool {
        let mut new = false;
        while let Ok(f) = self.pool.TryGetNextFrame() {
            let size = f.ContentSize().unwrap_or(self.size);
            if let Some(old) = self.last.take() {
                let _ = old.Close();
            }
            if size != self.size && size.Width > 0 && size.Height > 0 {
                let _ = f.Close();
                self.size = size;
                let _ = self.pool.Recreate(&gpu.rt, FORMAT, 3, size);
                return false;
            }
            self.last = Some(f);
            new = true;
        }
        new
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        if let Some(f) = self.last.take() {
            let _ = f.Close();
        }
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/// After the last capture Windows would unload the library while one of its threads is still
/// working, and the program would crash: keep it loaded.
fn keep_loaded() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        LoadLibraryW(wide("GraphicsCapture.dll").as_ptr());
        let _ = windows::Win32::System::Com::CoIncrementMTAUsage();
    });
}

fn run_capture(h: HWND, slot: &Slot, started: mpsc::Sender<Result<(), String>>) -> windows::core::Result<()> {
    unsafe {
        keep_loaded();
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
        let mut gpu = Gpu::new()?;
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let bell = Arc::new(Bell::default());
        let mut window = Feed::new(&gpu, &bell, interop.CreateForWindow(windows::Win32::Foundation::HWND(h.cast()))?)?;
        let _ = started.send(Ok(()));
        // Window capture doesn't include menus: when it's in front, use the screen, cropped.
        let mut screen: Option<(HMONITOR, Rect, Feed)> = None;
        let mut shown: Option<(bool, Rect)> = None;
        let mut last = Arc::new(vec![]);
        while !slot.is_closed() && IsWindow(h) != 0 {
            let r = visible(h);
            let mon = MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST);
            let front = in_front(h) && IsIconic(h) == 0;
            if front && screen.as_ref().is_none_or(|s| s.0 != mon) {
                let mut i: MONITORINFO = std::mem::zeroed();
                i.cbSize = size_of::<MONITORINFO>() as u32;
                GetMonitorInfoW(mon, &mut i);
                let m = i.rcMonitor;
                let m = Rect {
                    x: m.left as f64,
                    y: m.top as f64,
                    w: (m.right - m.left) as f64,
                    h: (m.bottom - m.top) as f64,
                };
                let item = interop.CreateForMonitor(windows::Win32::Graphics::Gdi::HMONITOR(mon.cast()));
                screen = item.and_then(|i| Feed::new(&gpu, &bell, i)).ok().map(|f| (mon, m, f));
            } else if !front {
                screen = None;
            }
            let mut new = window.poll(&gpu);
            let mut from_screen = false;
            if let Some((_, m, f)) = &mut screen {
                let n = f.poll(&gpu);
                let inside = r.x >= m.x && r.y >= m.y && r.x + r.w <= m.x + m.w && r.y + r.h <= m.y + m.h;
                if inside && f.last.is_some() {
                    from_screen = true;
                    new = n;
                }
            }
            if new || shown != Some((from_screen, r)) {
                let img = match &screen {
                    Some((_, m, f)) if from_screen => f
                        .last
                        .as_ref()
                        .map(|f| gpu.read(f, (r.x - m.x) as u32, (r.y - m.y) as u32, r.w as u32, r.h as u32)),
                    _ => window
                        .last
                        .as_ref()
                        .map(|f| gpu.read(f, 0, 0, window.size.Width as u32, window.size.Height as u32)),
                };
                if let Some(img) = img.transpose()? {
                    shown = Some((from_screen, r));
                    // The screen also changes outside the window: identical frames aren't sent.
                    if img.data != last {
                        last = img.data.clone();
                        slot.put(img);
                    }
                }
            }
            bell.wait(Duration::from_millis(16));
        }
        Ok(())
    }
}

// --- Controlling a Windows window from its view on the Mac ---

static FOCUS: AtomicIsize = AtomicIsize::new(0);
static HELD: Mutex<(Vec<Key>, Vec<Button>)> = Mutex::new((vec![], vec![]));

fn release_held() {
    let (keys, buttons) = std::mem::take(&mut *HELD.lock().unwrap());
    buttons.into_iter().for_each(|b| win::button(b, false));
    keys.into_iter().for_each(|k| win::key(k, false));
}

fn raise(h: HWND) {
    unsafe {
        if IsIconic(h) != 0 {
            ShowWindow(h, SW_RESTORE);
        }
        if in_front(h) {
            return;
        }
        win_apps::allow_foreground();
        SetForegroundWindow(h);
        let end = Instant::now() + Duration::from_millis(400);
        while !in_front(h) && Instant::now() < end {
            thread::sleep(Duration::from_millis(10));
        }
    }
}

fn input(h: HWND, i: ViewInput) {
    let go = |x: f64, y: f64| {
        let r = visible(h);
        win::move_to((r.x + x.clamp(0.0, 1.0) * (r.w - 1.0), r.y + y.clamp(0.0, 1.0) * (r.h - 1.0)));
        win_cursor::moved();
    };
    match i {
        ViewInput::Focus(true) => {
            FOCUS.store(h as isize, Ordering::Relaxed);
            raise(h);
        }
        ViewInput::Focus(false) => {
            let _ = FOCUS.compare_exchange(h as isize, 0, Ordering::Relaxed, Ordering::Relaxed);
            release_held();
        }
        ViewInput::Leave => {
            if HELD.lock().unwrap().1.is_empty() {
                park_cursor();
            }
        }
        // Releases always go through: nothing must stay down.
        ViewInput::Button { button, down: false, .. } => {
            HELD.lock().unwrap().1.retain(|b| *b != button);
            win::button(button, false);
        }
        ViewInput::Key { key, down: false } => {
            HELD.lock().unwrap().0.retain(|k| *k != key);
            win::key(key, false);
        }
        // Another window in front would get the clicks and keys instead.
        _ if FOCUS.load(Ordering::Relaxed) != h as isize => {}
        ViewInput::Move { x, y } => {
            if in_front(h) {
                go(x, y);
            }
        }
        ViewInput::Button { x, y, button, .. } => {
            raise(h);
            if in_front(h) {
                go(x, y);
                HELD.lock().unwrap().1.push(button);
                win::button(button, true);
            }
        }
        ViewInput::Wheel { x, y, dx, dy } => {
            if in_front(h) {
                go(x, y);
                win::wheel(dx, dy);
            }
        }
        ViewInput::Key { key, .. } => {
            if in_front(h) {
                let mut held = HELD.lock().unwrap();
                if !held.0.contains(&key) {
                    held.0.push(key);
                }
                win::key(key, true);
            }
        }
    }
}

// --- View showing a Mac window ---

struct View {
    id: u32,
    video: Arc<Video>,
    image: Option<Image>,
    /// Last click: time, point, button, count.
    click: Option<(Instant, i32, i32, Button, u8)>,
    size: (i32, i32),
}

static VIEWS: Mutex<Option<HashMap<isize, View>>> = Mutex::new(None);

fn with<R>(h: HWND, f: impl FnOnce(&mut View) -> R) -> Option<R> {
    VIEWS.lock().unwrap().as_mut()?.get_mut(&(h as isize)).map(f)
}

/// If the window is a view, its stream number.
pub fn view_id(win: Win) -> Option<u32> {
    with(win as HWND, |v| v.id)
}

fn hwnd_of(id: u32) -> Option<HWND> {
    VIEWS.lock().unwrap().as_ref()?.iter().find(|v| v.1.id == id).map(|v| *v.0 as HWND)
}

fn client(h: HWND) -> (i32, i32) {
    let mut r: RECT = unsafe { std::mem::zeroed() };
    unsafe { GetClientRect(h, &mut r) };
    (r.right, r.bottom)
}

fn send(h: HWND, make: impl FnOnce(&mut View) -> ViewInput) {
    with(h, |v| {
        let input = make(v);
        v.video.from_view(Msg::ViewInput { id: v.id, input });
    });
}

fn send_size(h: HWND) {
    let (size, scale) = (client(h), scale_of(h));
    with(h, |v| {
        if size.0 > 0 && size != v.size {
            v.size = size;
            v.video.from_view(Msg::ViewSize { id: v.id, w: size.0 as f64 / scale, h: size.1 as f64 / scale, scale });
        }
    });
}

fn paint(h: HWND) {
    let (cw, ch) = client(h);
    unsafe {
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let dc = BeginPaint(h, &mut ps);
        let black = GetStockObject(BLACK_BRUSH);
        with(h, |v| {
            let Some(i) = &v.image else {
                FillRect(dc, &RECT { left: 0, top: 0, right: cw, bottom: ch }, black);
                return;
            };
            let (x, y, w, hh) = fit((cw as f64, ch as f64), (i.w as f64, i.h as f64));
            let (x, y, w, hh) = (x.round() as i32, y.round() as i32, w.round() as i32, hh.round() as i32);
            for r in [
                RECT { left: 0, top: 0, right: cw, bottom: y },
                RECT { left: 0, top: y + hh, right: cw, bottom: ch },
                RECT { left: 0, top: 0, right: x, bottom: ch },
                RECT { left: x + w, top: 0, right: cw, bottom: ch },
            ] {
                if r.right > r.left && r.bottom > r.top {
                    FillRect(dc, &r, black);
                }
            }
            let mut b: BITMAPINFO = std::mem::zeroed();
            b.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            b.bmiHeader.biWidth = i.w as i32;
            b.bmiHeader.biHeight = -(i.h as i32); // top to bottom
            b.bmiHeader.biPlanes = 1;
            b.bmiHeader.biBitCount = 32;
            // An image slightly larger or smaller stays sharp if it isn't scaled.
            let same = (w - i.w as i32).abs() <= 2 && (hh - i.h as i32).abs() <= 2;
            let (w, hh) = if same { (i.w as i32, i.h as i32) } else { (w, hh) };
            SetStretchBltMode(dc, HALFTONE);
            SetBrushOrgEx(dc, 0, 0, ptr::null_mut());
            StretchDIBits(
                dc,
                x,
                y,
                w,
                hh,
                0,
                0,
                i.w as i32,
                i.h as i32,
                i.data.as_ptr().cast(),
                &b,
                DIB_RGB_COLORS,
                SRCCOPY,
            );
        });
        EndPaint(h, &ps);
    }
}

unsafe extern "system" fn proc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let (lx, ly) = ((l & 0xFFFF) as i16 as i32, (l >> 16 & 0xFFFF) as i16 as i32);
    let hi = (w >> 16 & 0xFFFF) as i16 as i32;
    let at = |v: &View, x: i32, y: i32| {
        let (cw, ch) = client(h);
        let i = v.image.as_ref().map_or((cw as f64, ch as f64), |i| (i.w as f64, i.h as f64));
        place((x as f64, y as f64), (cw as f64, ch as f64), i)
    };
    let button = match msg {
        WM_LBUTTONDOWN | WM_LBUTTONUP => Some(Button::Left),
        WM_RBUTTONDOWN | WM_RBUTTONUP => Some(Button::Right),
        WM_MBUTTONDOWN | WM_MBUTTONUP => Some(Button::Middle),
        WM_XBUTTONDOWN | WM_XBUTTONUP => Some(if hi == 1 { Button::X1 } else { Button::X2 }),
        _ => None,
    };
    if let Some(button) = button {
        let down = matches!(msg, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN);
        unsafe {
            if down {
                SetCapture(h);
            } else {
                ReleaseCapture();
            }
        }
        send(h, |v| {
            if down {
                let slow = Duration::from_millis(unsafe { GetDoubleClickTime() } as u64);
                let n = match v.click {
                    Some((t, x, y, b, n))
                        if b == button && t.elapsed() < slow && (x - lx).abs() < 5 && (y - ly).abs() < 5 =>
                    {
                        n % 3 + 1
                    }
                    _ => 1,
                };
                v.click = Some((Instant::now(), lx, ly, button, n));
            }
            let (x, y) = at(v, lx, ly);
            ViewInput::Button { x, y, button, down, clicks: v.click.map_or(1, |c| c.4) }
        });
        return 0;
    }
    match msg {
        WM_PAINT => paint(h),
        WM_ERASEBKGND => return 1,
        WM_MOUSEMOVE => send(h, |v| {
            let (x, y) = at(v, lx, ly);
            ViewInput::Move { x, y }
        }),
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            let mut p = POINT { x: lx, y: ly };
            unsafe { ScreenToClient(h, &mut p) };
            send(h, |v| {
                let (x, y) = at(v, p.x, p.y);
                let (dx, dy) = if msg == WM_MOUSEWHEEL { (0, hi) } else { (hi, 0) };
                ViewInput::Wheel { x, y, dx, dy }
            })
        }
        WM_SETFOCUS => send(h, |_| ViewInput::Focus(true)),
        WM_KILLFOCUS => send(h, |_| ViewInput::Focus(false)),
        WM_EXITSIZEMOVE => send_size(h),
        WM_SIZE => {
            unsafe { InvalidateRect(h, ptr::null(), 0) };
            // While the border is being dragged, wait for the end.
            let mut g: GUITHREADINFO = unsafe { std::mem::zeroed() };
            g.cbSize = size_of::<GUITHREADINFO>() as u32;
            unsafe { GetGUIThreadInfo(0, &mut g) };
            if g.flags & GUI_INMOVESIZE == 0 {
                send_size(h);
            }
        }
        WM_CLOSE => {
            // `unview` destroys it, after telling the Mac.
            if let Some((video, id)) = with(h, |v| (v.video.clone(), v.id)) {
                thread::spawn(move || video.close_view(id));
            }
        }
        END => {
            unsafe { DestroyWindow(h) };
        }
        WM_DESTROY => {
            if let Some(m) = VIEWS.lock().unwrap().as_mut() {
                m.remove(&(h as isize));
            }
            unsafe { PostQuitMessage(0) };
        }
        _ => return unsafe { DefWindowProcW(h, msg, w, l) },
    }
    0
}

const END: u32 = WM_APP + 1;

/// Each view has its own thread, which handles its messages.
fn run_view(video: Arc<Video>, id: u32, title: &str, (w, h): (f64, f64), f: Frame, ready: mpsc::Sender<bool>) {
    unsafe {
        let class = wide("FlingdeskView");
        let inst = GetModuleHandleW(ptr::null());
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.lpfnWndProc = Some(proc);
        wc.hInstance = inst;
        wc.hCursor = LoadCursorW(ptr::null_mut(), IDC_ARROW);
        wc.lpszClassName = class.as_ptr();
        RegisterClassW(&wc);
        let dpi = GetDpiForSystem();
        let k = dpi as f64 / 96.0;
        let mut work: RECT = std::mem::zeroed();
        SystemParametersInfoW(SPI_GETWORKAREA, 0, (&raw mut work).cast(), 0);
        let mut r = RECT { left: 0, top: 0, right: (w * k) as i32, bottom: (h * k) as i32 };
        AdjustWindowRectExForDpi(&mut r, WS_OVERLAPPEDWINDOW, 0, 0, dpi);
        let (ww, wh) = (work.right - work.left, work.bottom - work.top);
        let (rw, rh) = ((r.right - r.left).min(ww), (r.bottom - r.top).min(wh));
        let x = work.left + ((f.x * ww as f64) as i32).clamp(0, ww - rw);
        let y = work.top + ((f.y * wh as f64) as i32).clamp(0, wh - rh);
        let name = wide(&format!("{title} (Mac)"));
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            name.as_ptr(),
            WS_OVERLAPPEDWINDOW,
            x,
            y,
            rw,
            rh,
            ptr::null_mut(),
            ptr::null_mut(),
            inst,
            ptr::null(),
        );
        if hwnd.is_null() {
            let _ = ready.send(false);
            return;
        }
        let v = View { id, video, image: None, click: None, size: (0, 0) };
        VIEWS.lock().unwrap().get_or_insert_default().insert(hwnd as isize, v);
        let _ = ready.send(true);
        win_apps::allow_foreground();
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        send_size(hwnd);
        let mut m: MSG = std::mem::zeroed();
        while GetMessageW(&mut m, ptr::null_mut(), 0, 0) > 0 {
            DispatchMessageW(&m);
        }
    }
}

pub struct WinScreen;

impl Screen for WinScreen {
    fn capture(&self, win: Win, slot: Arc<Slot>) -> Result<(), String> {
        let h = win as isize;
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            if let Err(e) = run_capture(h as HWND, &slot, tx.clone()) {
                crate::log!("Capture stopped: {}", e.message());
                let _ = tx.send(Err(format!("This window can't be captured: {}", e.message())));
            }
            slot.close();
        });
        rx.recv_timeout(Duration::from_secs(5)).unwrap_or(Err("Capture doesn't start".into()))
    }
    fn describe(&self, win: Win) -> Option<(String, f64, f64)> {
        let h = win as HWND;
        let (r, k) = (visible(h), scale_of(h));
        (unsafe { IsWindow(h) } != 0).then(|| (title_of(h), r.w / k, r.h / k))
    }
    fn input(&self, win: Win, i: ViewInput) {
        input(win as HWND, i)
    }
    fn resize(&self, win: Win, w: f64, h: f64, _: f64) {
        let hwnd = win as HWND;
        let (v, full, k) = (visible(hwnd), win_apps::rect_of(hwnd), scale_of(hwnd));
        let (w, h) = ((w * k).round(), (h * k).round());
        if (w - v.w).abs() <= 2.0 && (h - v.h).abs() <= 2.0 {
            return;
        }
        unsafe {
            if IsZoomed(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            let (w, h) = (w + full.w - v.w, h + full.h - v.h);
            SetWindowPos(
                hwnd,
                ptr::null_mut(),
                0,
                0,
                w as i32,
                h as i32,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
            );
        }
    }
    fn raise(&self, win: Win) {
        raise(win as HWND)
    }
    fn view(&self, video: &Arc<Video>, id: u32, title: &str, size: (f64, f64), frame: Frame) -> Result<(), String> {
        let (video, title, (tx, rx)) = (video.clone(), title.to_string(), mpsc::channel());
        thread::spawn(move || run_view(video, id, &title, size, frame, tx));
        rx.recv().ok().filter(|ok| *ok).map(|_| ()).ok_or("view not created".into())
    }
    fn show(&self, id: u32, i: Image) {
        if let Some(h) = hwnd_of(id) {
            with(h, |v| v.image = Some(i));
            unsafe { InvalidateRect(h, ptr::null(), 0) };
        }
    }
    fn unview(&self, id: u32) {
        if let Some(h) = hwnd_of(id) {
            unsafe { PostMessageW(h, END, 0, 0) };
        }
    }
}
