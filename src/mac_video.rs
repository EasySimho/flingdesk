//! Streamed windows, Mac side: capture (ScreenCaptureKit), control and view.
use crate::{
    codec::Pool,
    layout::Rect,
    mac::{self, main_display},
    mac_apps,
    proto::{Button, Frame, Msg, ViewInput},
    reopen::Win,
    video::{Image, Screen, Slot, Video},
};
use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::{Retained, autoreleasepool},
    runtime::{AnyObject, NSObject, ProtocolObject},
};
use objc2_app_kit::*;
use objc2_core_media::{CMSampleBuffer, CMTime};
use objc2_foundation::{NSArray, NSError, NSNotification, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString};
use objc2_screen_capture_kit::*;
use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::c_void,
    ptr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

type Ref = *const c_void;

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {}
#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {}
#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CMSampleBufferGetImageBuffer(b: Ref) -> Ref;
    fn CVPixelBufferLockBaseAddress(b: Ref, flags: u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(b: Ref, flags: u64) -> i32;
    fn CVPixelBufferGetBaseAddress(b: Ref) -> *const u8;
    fn CVPixelBufferGetBytesPerRow(b: Ref) -> usize;
    fn CVPixelBufferGetWidth(b: Ref) -> usize;
    fn CVPixelBufferGetHeight(b: Ref) -> usize;
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
    fn CGColorSpaceCreateWithName(name: Ref) -> Ref;
    static kCGColorSpaceSRGB: Ref;
    fn CGDataProviderCreateWithData(
        info: *mut c_void,
        data: *const u8,
        n: usize,
        free: extern "C" fn(*mut c_void, *const c_void, usize),
    ) -> Ref;
    fn CGImageCreate(
        w: usize,
        h: usize,
        bpc: usize,
        bpp: usize,
        stride: usize,
        space: Ref,
        info: u32,
        p: Ref,
        decode: Ref,
        smooth: bool,
        intent: i32,
    ) -> Ref;
    fn CFRelease(r: Ref);
}

// --- Capture ---

struct OutIvars(Arc<Slot>, Mutex<Pool>);

define_class!(
    // SAFETY: NSObject has no requirements; no Drop.
    #[unsafe(super(NSObject))]
    #[ivars = OutIvars]
    struct Output;

    unsafe impl NSObjectProtocol for Output {}

    unsafe impl SCStreamOutput for Output {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn frame(&self, _: &SCStream, b: &CMSampleBuffer, _: SCStreamOutputType) {
            unsafe {
                // No image: the content hasn't changed.
                let img = CMSampleBufferGetImageBuffer((b as *const CMSampleBuffer).cast());
                if img.is_null() || CVPixelBufferLockBaseAddress(img, 1) != 0 {
                    return;
                }
                let (w, h, stride) =
                    (CVPixelBufferGetWidth(img), CVPixelBufferGetHeight(img), CVPixelBufferGetBytesPerRow(img));
                let p = CVPixelBufferGetBaseAddress(img);
                if !p.is_null() {
                    let (slot, pool) = (&self.ivars().0, &mut self.ivars().1.lock().unwrap());
                    slot.put(Image::from_rows(pool, std::slice::from_raw_parts(p, stride * h), stride, w, h));
                }
                CVPixelBufferUnlockBaseAddress(img, 1);
            }
        }
    }
);

/// Objects used by one thread at a time.
struct Moved<T>(T);
unsafe impl<T> Send for Moved<T> {}
impl<T> Moved<T> {
    fn get(self) -> T {
        self.0
    }
}

fn shareable() -> Result<Retained<SCShareableContent>, String> {
    let (tx, rx) = mpsc::channel();
    let done = RcBlock::new(move |c: *mut SCShareableContent, _: *mut NSError| {
        let _ = tx.send(Moved(unsafe { Retained::retain(c) }));
    });
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
            true, false, &done,
        )
    };
    let c = rx.recv_timeout(Duration::from_secs(5)).ok().and_then(Moved::get);
    c.ok_or("The Mac doesn't allow recording the screen".into())
}

fn center(r: &Rect) -> (f64, f64) {
    (r.x + r.w / 2.0, r.y + r.h / 2.0)
}

/// The window's screen, with only what its app draws: pop-up menus are visible, other apps covering
/// it are not.
fn filter(pid: i32, win: &Rect) -> Result<(Retained<SCContentFilter>, Rect), String> {
    let c = shareable()?;
    unsafe {
        let all = c.displays();
        let rect = |d: &SCDisplay| {
            let f = d.frame();
            Rect { x: f.origin.x, y: f.origin.y, w: f.size.width, h: f.size.height }
        };
        let d = all.iter().find(|d| rect(d).contains(center(win))).or_else(|| all.firstObject()).ok_or("No screen")?;
        let app = c.applications().iter().find(|a| a.processID() == pid).ok_or("This app can't be recorded")?;
        let f = SCContentFilter::initWithDisplay_includingApplications_exceptingWindows(
            SCContentFilter::alloc(),
            &d,
            &NSArray::from_slice(&[&*app]),
            &NSArray::new(),
        );
        Ok((f, rect(&d)))
    }
}

fn config(win: &Rect, display: &Rect, scale: f64) -> Retained<SCStreamConfiguration> {
    // The codec goes up to 3840x2160.
    let s = scale.min(3840.0 / win.w).min(2160.0 / win.h);
    let px = |v: f64| ((v * s).round() as usize & !1).max(16);
    unsafe {
        let c = SCStreamConfiguration::new();
        c.setWidth(px(win.w));
        c.setHeight(px(win.h));
        c.setSourceRect(NSRect::new(NSPoint::new(win.x - display.x, win.y - display.y), NSSize::new(win.w, win.h)));
        c.setScalesToFit(true);
        c.setPixelFormat(u32::from_be_bytes(*b"BGRA"));
        c.setMinimumFrameInterval(CMTime::new(1, 60));
        c.setQueueDepth(4);
        c.setShowsCursor(false);
        let _: () = msg_send![&c, setColorSpaceName: kCGColorSpaceSRGB];
        c
    }
}

static SCALES: Mutex<Option<HashMap<Win, f64>>> = Mutex::new(None);

fn scale_of(win: Win) -> f64 {
    SCALES.lock().unwrap().as_ref().and_then(|m| m.get(&win).copied()).unwrap_or(1.0)
}

fn capture(win: Win, slot: Arc<Slot>) -> Result<(), String> {
    if !unsafe { CGPreflightScreenCaptureAccess() } {
        unsafe { CGRequestScreenCaptureAccess() };
        return Err("On the Mac, allow Flingdesk in Privacy > Screen Recording, then reopen it".into());
    }
    let info = mac_apps::window(win).ok_or("The window is gone")?;
    let (f, mut display) = filter(info.pid, &info.rect)?;
    let mut now = (info.rect, scale_of(win));
    let (tx, rx) = mpsc::channel();
    let stream = unsafe {
        let s = SCStream::initWithFilter_configuration_delegate(
            SCStream::alloc(),
            &f,
            &config(&now.0, &display, now.1),
            None,
        );
        let out = Output::alloc().set_ivars(OutIvars(slot.clone(), Mutex::default()));
        let out: Retained<Output> = msg_send![super(out), init];
        let queue: DispatchRetained<DispatchQueue> = DispatchQueue::new("flingdesk.video", None);
        s.addStreamOutput_type_sampleHandlerQueue_error(
            ProtocolObject::from_ref(&*out),
            SCStreamOutputType::Screen,
            Some(&queue),
        )
        .map_err(|e| e.localizedDescription().to_string())?;
        let done = RcBlock::new(move |e: *mut NSError| {
            let _ = tx.send(e.as_ref().map(|e| e.localizedDescription().to_string()));
        });
        s.startCaptureWithCompletionHandler(Some(&done));
        Moved((s, out))
    };
    match rx.recv_timeout(Duration::from_secs(5)) {
        Ok(None) => {}
        Ok(Some(e)) => return Err(format!("Recording failed: {e}")),
        Err(_) => return Err("Recording doesn't start".into()),
    }
    // Follows the window: position, size, closing.
    thread::spawn(move || {
        let (stream, _out) = stream.get();
        let mut missing = 0;
        while !slot.is_closed() && missing < 20 {
            thread::sleep(Duration::from_millis(100));
            autoreleasepool(|_| {
                let Some(i) = mac_apps::window(win) else {
                    // It can be missing for a moment, for instance when switching spaces.
                    missing += 1;
                    return;
                };
                missing = 0;
                let next = (i.rect, scale_of(win));
                if next == now {
                    return;
                }
                if !display.contains(center(&next.0))
                    && let Ok((f, d)) = filter(i.pid, &next.0)
                {
                    display = d;
                    unsafe { stream.updateContentFilter_completionHandler(&f, None) };
                }
                now = next;
                unsafe { stream.updateConfiguration_completionHandler(&config(&now.0, &display, now.1), None) };
            });
        }
        unsafe { stream.stopCaptureWithCompletionHandler(None) };
        slot.close();
        if let Some(m) = SCALES.lock().unwrap().as_mut() {
            m.remove(&win);
        }
    });
    Ok(())
}

// --- Controlling a Mac window from its view on Windows ---

/// Mac window that has the keyboard in its view on Windows (0 = none).
pub static FOCUS: AtomicU64 = AtomicU64::new(0);
static PRESSED: Mutex<Option<Button>> = Mutex::new(None);

fn input(win: Win, i: ViewInput) {
    let at = |x: f64, y: f64| {
        let r = mac_apps::window(win)?.rect;
        Some((r.x + x.clamp(0.0, 1.0) * (r.w - 1.0), r.y + y.clamp(0.0, 1.0) * (r.h - 1.0)))
    };
    match i {
        ViewInput::Focus(on) => {
            if on {
                raise(win);
                FOCUS.store(win, Ordering::Relaxed);
            } else {
                let _ = FOCUS.compare_exchange(win, 0, Ordering::Relaxed, Ordering::Relaxed);
                if let Some(b) = PRESSED.lock().unwrap().take() {
                    mac::view_button(b, false, None, 1);
                }
            }
            mac::view_focus_changed();
        }
        // Without focus the window may be covered: the click would land elsewhere.
        _ if FOCUS.load(Ordering::Relaxed) != win => {}
        ViewInput::Move { x, y } => {
            if let Some(p) = at(x, y) {
                mac::view_move(*PRESSED.lock().unwrap(), p);
            }
        }
        ViewInput::Button { x, y, button, down, clicks } => {
            if let Some(p) = at(x, y) {
                *PRESSED.lock().unwrap() = down.then_some(button);
                mac::view_button(button, down, Some(p), clicks);
            }
        }
        ViewInput::Wheel { x, y, dx, dy } => {
            if let Some(p) = at(x, y) {
                mac::view_move(None, p);
                mac::view_wheel(dx, dy);
            }
        }
        // Keys already come from the Mac's keyboard, without going through Windows.
        ViewInput::Key { .. } | ViewInput::Leave => {}
    }
}

fn raise(win: Win) {
    mac_apps::raise(win);
    let end = Instant::now() + Duration::from_millis(400);
    while Instant::now() < end && mac_apps::front_window().is_none_or(|w| w.id != win) {
        thread::sleep(Duration::from_millis(15));
    }
}

// --- View showing a Windows window ---

/// View that has the keyboard (0 = none) and whether it just changed.
pub static KEY_VIEW: AtomicU32 = AtomicU32::new(0);
pub static KEY_RESET: AtomicBool = AtomicBool::new(false);

struct ViewIvars {
    id: u32,
    video: Arc<Video>,
    /// Size of the image on screen.
    image: RefCell<(f64, f64)>,
}

define_class!(
    // SAFETY: NSView has no special subclassing requirements; no Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ViewIvars]
    struct VideoView;

    unsafe impl NSObjectProtocol for VideoView {}

    impl VideoView {
        #[unsafe(method(acceptsFirstResponder))]
        fn first_responder(&self) -> bool {
            true
        }
        #[unsafe(method(acceptsFirstMouse:))]
        fn first_mouse(&self, _: Option<&NSEvent>) -> bool {
            true
        }
        // Global capture sends the keys: this only avoids the error sound.
        #[unsafe(method(keyDown:))]
        fn key_down(&self, _: &NSEvent) {}
        #[unsafe(method(mouseMoved:))]
        fn moved(&self, e: &NSEvent) {
            self.moving(e)
        }
        #[unsafe(method(mouseDragged:))]
        fn dragged(&self, e: &NSEvent) {
            self.moving(e)
        }
        #[unsafe(method(rightMouseDragged:))]
        fn right_dragged(&self, e: &NSEvent) {
            self.moving(e)
        }
        #[unsafe(method(otherMouseDragged:))]
        fn other_dragged(&self, e: &NSEvent) {
            self.moving(e)
        }
        #[unsafe(method(mouseDown:))]
        fn down(&self, e: &NSEvent) {
            self.button(e, Button::Left, true)
        }
        #[unsafe(method(mouseUp:))]
        fn up(&self, e: &NSEvent) {
            self.button(e, Button::Left, false)
        }
        #[unsafe(method(rightMouseDown:))]
        fn right_down(&self, e: &NSEvent) {
            self.button(e, Button::Right, true)
        }
        #[unsafe(method(rightMouseUp:))]
        fn right_up(&self, e: &NSEvent) {
            self.button(e, Button::Right, false)
        }
        #[unsafe(method(otherMouseDown:))]
        fn other_down(&self, e: &NSEvent) {
            self.button(e, Button::Middle, true)
        }
        #[unsafe(method(otherMouseUp:))]
        fn other_up(&self, e: &NSEvent) {
            self.button(e, Button::Middle, false)
        }
        #[unsafe(method(mouseExited:))]
        fn exited(&self, _: &NSEvent) {
            self.send(ViewInput::Leave)
        }
        #[unsafe(method(scrollWheel:))]
        fn wheel(&self, e: &NSEvent) {
            let k = if e.hasPreciseScrollingDeltas() { 3.0 } else { 120.0 };
            let (dx, dy) = ((-e.scrollingDeltaX() * k).round() as i32, (e.scrollingDeltaY() * k).round() as i32);
            if (dx, dy) != (0, 0) {
                let (x, y) = self.place(e);
                self.send(ViewInput::Wheel { x, y, dx, dy });
            }
        }
    }

    unsafe impl NSWindowDelegate for VideoView {
        #[unsafe(method(windowShouldClose:))]
        fn should_close(&self, _: &NSWindow) -> bool {
            // `unview` closes it, after telling Windows.
            let (v, id) = (self.ivars().video.clone(), self.ivars().id);
            thread::spawn(move || v.close_view(id));
            false
        }
        #[unsafe(method(windowDidBecomeKey:))]
        fn became_key(&self, _: &NSNotification) {
            KEY_RESET.store(true, Ordering::Relaxed);
            KEY_VIEW.store(self.ivars().id, Ordering::Relaxed);
            self.send(ViewInput::Focus(true));
        }
        #[unsafe(method(windowDidResignKey:))]
        fn resigned_key(&self, _: &NSNotification) {
            let _ = KEY_VIEW.compare_exchange(self.ivars().id, 0, Ordering::Relaxed, Ordering::Relaxed);
            self.send(ViewInput::Focus(false));
        }
        #[unsafe(method(windowDidEndLiveResize:))]
        fn resized(&self, _: &NSNotification) {
            self.send_size()
        }
        #[unsafe(method(windowDidResize:))]
        fn resizing(&self, _: &NSNotification) {
            if !self.inLiveResize() {
                self.send_size()
            }
        }
    }
);

impl VideoView {
    fn send(&self, input: ViewInput) {
        self.ivars().video.from_view(Msg::ViewInput { id: self.ivars().id, input });
    }
    fn send_size(&self) {
        let (s, id) = (self.bounds().size, self.ivars().id);
        let scale = self.window().map_or(1.0, |w| w.backingScaleFactor());
        self.ivars().video.from_view(Msg::ViewSize { id, w: s.width, h: s.height, scale });
    }
    /// Position within the image, which may have bars at the sides.
    fn place(&self, e: &NSEvent) -> (f64, f64) {
        let (p, s) = (self.convertPoint_fromView(e.locationInWindow(), None), self.bounds().size);
        crate::video::place((p.x, s.height - p.y), (s.width, s.height), *self.ivars().image.borrow())
    }
    fn moving(&self, e: &NSEvent) {
        let (x, y) = self.place(e);
        self.send(ViewInput::Move { x, y });
    }
    fn button(&self, e: &NSEvent, button: Button, down: bool) {
        let (x, y) = self.place(e);
        self.send(ViewInput::Button { x, y, button, down, clicks: e.clickCount().clamp(1, 3) as u8 });
    }
}

struct Shown {
    window: Retained<NSWindow>,
    view: Retained<VideoView>,
}
thread_local! {
    static VIEWS: RefCell<HashMap<u32, Shown>> = RefCell::new(HashMap::new());
}
/// Window numbers of the views, readable from any thread.
static NUMBERS: Mutex<Vec<(Win, u32)>> = Mutex::new(vec![]);

/// If the window is a view, its stream number.
pub fn view_id(win: Win) -> Option<u32> {
    NUMBERS.lock().unwrap().iter().find(|n| n.0 == win).map(|n| n.1)
}

fn open_view(video: Arc<Video>, id: u32, title: &str, (w, h): (f64, f64), f: Frame) {
    let mtm = MainThreadMarker::new().expect("main thread");
    let d = main_display();
    let style = NSWindowStyleMask::Titled
        | NSWindowStyleMask::Closable
        | NSWindowStyleMask::Resizable
        | NSWindowStyleMask::Miniaturizable;
    let r = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(w.min(d.w), h.min(d.h - 70.0)));
    let win = unsafe {
        let w = NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            r,
            style,
            NSBackingStoreType::Buffered,
            false,
        );
        w.setReleasedWhenClosed(false);
        w
    };
    win.setTitle(&NSString::from_str(&format!("{title} (Windows)")));
    win.setBackgroundColor(Some(&NSColor::blackColor()));
    win.setContentMinSize(NSSize::new(200.0, 120.0));
    let v = VideoView::alloc(mtm).set_ivars(ViewIvars { id, video, image: RefCell::new((w, h)) });
    let v: Retained<VideoView> = unsafe { msg_send![super(v), initWithFrame: r] };
    v.setWantsLayer(true);
    if let Some(l) = v.layer() {
        l.setContentsGravity(unsafe { objc2_quartz_core::kCAGravityResizeAspect });
    }
    let opts = NSTrackingAreaOptions::MouseMoved
        | NSTrackingAreaOptions::MouseEnteredAndExited
        | NSTrackingAreaOptions::ActiveInKeyWindow
        | NSTrackingAreaOptions::InVisibleRect;
    let area = unsafe {
        NSTrackingArea::initWithRect_options_owner_userInfo(NSTrackingArea::alloc(), r, opts, Some(&v), None)
    };
    v.addTrackingArea(&area);
    win.setContentView(Some(&v));
    // AppKit measures from the bottom.
    win.setFrameTopLeftPoint(NSPoint::new(d.x + f.x * d.w, d.h - (d.y + f.y * d.h)));
    if let Some(s) = win.screen() {
        let ok = win.constrainFrameRect_toScreen(win.frame(), Some(&s));
        win.setFrame_display(ok, false);
    }
    NUMBERS.lock().unwrap().push((win.windowNumber() as Win, id));
    VIEWS.with_borrow_mut(|m| m.insert(id, Shown { window: win.clone(), view: v.clone() }));
    v.send_size();
    win.setDelegate(Some(ProtocolObject::from_ref(&*v)));
    win.makeFirstResponder(Some(&v));
    #[allow(deprecated)] // macOS may ignore the newer version.
    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    win.makeKeyAndOrderFront(None);
}

extern "C" fn free_pixels(info: *mut c_void, _: *const c_void, _: usize) {
    drop(unsafe { Arc::from_raw(info.cast::<Vec<u8>>()) });
}

/// Hands the pixels to the system without copying them.
fn cg_image(i: Image) -> Option<Retained<AnyObject>> {
    let (w, h) = (i.w, i.h);
    unsafe {
        let (p, n) = (i.data.as_ptr(), i.data.len());
        let provider = CGDataProviderCreateWithData(Arc::into_raw(i.data).cast_mut().cast(), p, n, free_pixels);
        let space = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
        // No transparency, bytes in BGRX order.
        let img = CGImageCreate(w, h, 8, 32, w * 4, space, 6 | 2 << 12, provider, ptr::null(), false, 0);
        CFRelease(space);
        CFRelease(provider);
        Retained::from_raw(img.cast_mut().cast())
    }
}

pub struct MacScreen;

impl Screen for MacScreen {
    fn capture(&self, win: Win, slot: Arc<Slot>) -> Result<(), String> {
        autoreleasepool(|_| capture(win, slot))
    }
    fn describe(&self, win: Win) -> Option<(String, f64, f64)> {
        let r = mac_apps::window(win)?.rect;
        Some((mac_apps::title(win), r.w, r.h))
    }
    fn input(&self, win: Win, i: ViewInput) {
        autoreleasepool(|_| input(win, i))
    }
    fn resize(&self, win: Win, w: f64, h: f64, scale: f64) {
        SCALES.lock().unwrap().get_or_insert_default().insert(win, scale);
        mac_apps::resize(win, w, h);
    }
    fn raise(&self, win: Win) {
        autoreleasepool(|_| raise(win))
    }
    fn view(&self, video: &Arc<Video>, id: u32, title: &str, size: (f64, f64), frame: Frame) -> Result<(), String> {
        let (video, title) = (video.clone(), title.to_string());
        DispatchQueue::main().exec_async(move || open_view(video, id, &title, size, frame));
        Ok(())
    }
    fn show(&self, id: u32, i: Image) {
        let size = (i.w as f64, i.h as f64);
        let Some(img) = cg_image(i).map(Moved) else { return };
        // The main queue's order guarantees the view already exists.
        DispatchQueue::main().exec_async(move || {
            let img = img.get();
            VIEWS.with_borrow(|m| {
                let Some(s) = m.get(&id) else { return };
                *s.view.ivars().image.borrow_mut() = size;
                if let Some(l) = s.view.layer() {
                    unsafe { l.setContents(Some(&img)) };
                }
            });
        });
    }
    fn unview(&self, id: u32) {
        DispatchQueue::main().exec_async(move || {
            let s = VIEWS.with_borrow_mut(|m| m.remove(&id));
            NUMBERS.lock().unwrap().retain(|n| n.1 != id);
            let _ = KEY_VIEW.compare_exchange(id, 0, Ordering::Relaxed, Ordering::Relaxed);
            if let Some(s) = s {
                s.window.setDelegate(None);
                s.window.close();
            }
        });
    }
}
