//! Mac side: captures mouse and keyboard and sends them to Windows when the cursor crosses the
//! edge.
use crate::{
    bulk::{Bulk, Label},
    config::Config,
    keymap::{KeyMapper, Out, mac as code},
    layout::{Layout, PUSH, Point, Rect, Side, Step, is_moving},
    mac_apps::{self, WinInfo},
    mac_audio::MacAudio,
    mac_ui, mac_video,
    net::{self, Host, Sender},
    proto::{Button, Channel, Msg, ViewInput},
    video::Video,
};
use std::{
    collections::HashSet,
    ffi::{c_char, c_void},
    net::SocketAddr,
    ptr,
    sync::{Arc, Mutex, MutexGuard, OnceLock, atomic::Ordering},
    time::Duration,
};

#[allow(non_upper_case_globals, non_snake_case)]
mod ffi {
    use super::*;
    pub type Ref = *const c_void;
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct CGPoint {
        pub x: f64,
        pub y: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct CGRect {
        pub origin: CGPoint,
        pub size: CGPoint,
    }
    pub type TapCallback = extern "C" fn(Ref, u32, Ref, *mut c_void) -> Ref;

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        pub fn CGEventTapCreate(
            tap: u32,
            place: u32,
            options: u32,
            mask: u64,
            cb: TapCallback,
            info: *mut c_void,
        ) -> Ref;
        pub fn CGEventTapEnable(tap: Ref, enable: bool);
        pub fn CGEventTapIsEnabled(tap: Ref) -> bool;
        pub fn CGEventGetLocation(e: Ref) -> CGPoint;
        pub fn CGEventGetFlags(e: Ref) -> u64;
        pub fn CGEventGetIntegerValueField(e: Ref, field: u32) -> i64;
        pub fn CGEventGetDoubleValueField(e: Ref, field: u32) -> f64;
        pub fn CGEventSetType(e: Ref, kind: u32);
        pub fn CGEventSetIntegerValueField(e: Ref, field: u32, v: i64);
        pub fn CGEventCreateMouseEvent(src: Ref, kind: u32, at: CGPoint, button: u32) -> Ref;
        pub fn CFRelease(r: Ref);
        pub fn CGEventPost(tap: u32, e: Ref);
        pub fn CGGetActiveDisplayList(max: u32, ids: *mut u32, count: *mut u32) -> i32;
        pub fn CGDisplayBounds(id: u32) -> CGRect;
        pub fn CGMainDisplayID() -> u32;
        pub fn CGCursorIsVisible() -> i32;
        pub fn CGDisplayHideCursor(id: u32) -> i32;
        pub fn CGDisplayShowCursor(id: u32) -> i32;
        pub fn CGWarpMouseCursorPosition(p: CGPoint) -> i32;
        pub fn CGAssociateMouseAndMouseCursorPosition(connected: u32) -> i32;
        pub fn AXIsProcessTrustedWithOptions(options: Ref) -> bool;
        pub static kAXTrustedCheckOptionPrompt: Ref;
        // Private: without it, a background program can't hide the cursor.
        pub fn _CGSDefaultConnection() -> i32;
        pub fn CGSSetConnectionProperty(cid: i32, target: i32, key: Ref, value: Ref) -> i32;
    }
    #[link(name = "Carbon", kind = "framework")]
    unsafe extern "C" {
        pub fn IsSecureEventInputEnabled() -> bool;
        pub fn KBGetLayoutType(kind: i16) -> u32;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        pub static kCFBooleanTrue: Ref;
        pub static kCFBooleanFalse: Ref;
        pub static kCFRunLoopCommonModes: Ref;
        pub static kCFTypeDictionaryKeyCallBacks: c_void;
        pub static kCFTypeDictionaryValueCallBacks: c_void;
        pub fn CFStringCreateWithCString(alloc: Ref, s: *const c_char, encoding: u32) -> Ref;
        pub fn CFDictionaryCreate(alloc: Ref, k: *const Ref, v: *const Ref, n: isize, kc: Ref, vc: Ref) -> Ref;
        pub fn CFMachPortCreateRunLoopSource(alloc: Ref, port: Ref, order: isize) -> Ref;
        pub fn CFRunLoopGetCurrent() -> Ref;
        pub fn CFRunLoopAddSource(rl: Ref, source: Ref, mode: Ref);
    }
}
use ffi::*;

mod ev {
    pub const L_DOWN: u32 = 1;
    pub const L_UP: u32 = 2;
    pub const R_DOWN: u32 = 3;
    pub const R_UP: u32 = 4;
    pub const MOVED: u32 = 5;
    pub const L_DRAG: u32 = 6;
    pub const R_DRAG: u32 = 7;
    pub const KEY_DOWN: u32 = 10;
    pub const KEY_UP: u32 = 11;
    pub const FLAGS: u32 = 12;
    pub const SCROLL: u32 = 22;
    pub const O_DOWN: u32 = 25;
    pub const O_UP: u32 = 26;
    pub const O_DRAG: u32 = 27;
    pub const ALL: [u32; 14] =
        [L_DOWN, L_UP, R_DOWN, R_UP, MOVED, L_DRAG, R_DRAG, KEY_DOWN, KEY_UP, FLAGS, SCROLL, O_DOWN, O_UP, O_DRAG];
    pub const TAP_TIMEOUT: u32 = 0xFFFF_FFFE;
    pub const TAP_USER: u32 = 0xFFFF_FFFF;
}

/// Windows wheel units per trackpad point (about 40 points = one notch).
const WHEEL_PER_POINT: f64 = 3.0;

struct Tap(Ref);
unsafe impl Send for Tap {}
unsafe impl Sync for Tap {}
static TAP: OnceLock<Tap> = OnceLock::new();
static STATE: OnceLock<Mutex<State>> = OnceLock::new();

struct State {
    side: Side,
    speed: f64,
    layout: Layout,
    peer: Option<(u32, Sender)>,
    remote: bool,
    session: u32,
    anchor: CGPoint,
    keys: KeyMapper,
    /// Keys for a Windows window shown here.
    view_keys: KeyMapper,
    /// Keys and buttons pressed while the Mac was in control: their release belongs to the Mac.
    local_keys: HashSet<u16>,
    local_buttons: HashSet<Button>,
    /// Keys pressed on Windows: after coming back, their repeats must not end up on the Mac.
    remote_keys: HashSet<u16>,
    warned_secure: bool,
    /// We are carrying files to Windows, with the button still down.
    carry_out: bool,
    /// Session of the files coming from Windows, with the button still down.
    carry_in: Option<u32>,
    strip: bool,
    remote_left: bool,
    label: bool,
    /// Window under the cursor when the drag began, and the starting point.
    grab: Option<(WinInfo, CGPoint)>,
    dragging: bool,
    /// How far the window has been pushed past the edge.
    push: f64,
    bulk: Arc<Bulk>,
    audio: Option<Arc<MacAudio>>,
    /// To run after releasing the state: AppKit may call us back.
    ui: Vec<Ui>,
}

enum Ui {
    Strip(Option<Rect>),
    Label(Option<(Label, Point)>),
    /// Releases the button on the strip, so the files reach us.
    ReleaseLeft(CGPoint),
    /// Puts the window back where it was and leaves it there: at the edge macOS would tile it.
    PutBack(CGPoint),
}

/// Marks the events we create.
const OURS: i64 = 0x574d_4143;
const SOURCE_USER_DATA: u32 = 42;

fn at_of(e: Ref) -> Point {
    let p = unsafe { CGEventGetLocation(e) };
    (p.x, p.y)
}

fn state() -> MutexGuard<'static, State> {
    STATE.get().expect("state not initialised").lock().unwrap_or_else(|e| e.into_inner())
}

fn displays() -> Layout {
    let (mut ids, mut n) = ([0u32; 16], 0u32);
    unsafe {
        CGGetActiveDisplayList(16, ids.as_mut_ptr(), &mut n);
        Layout(
            ids[..n as usize]
                .iter()
                .map(|id| CGDisplayBounds(*id))
                .map(|r| Rect { x: r.origin.x, y: r.origin.y, w: r.size.x, h: r.size.y })
                .collect(),
        )
    }
}

impl State {
    fn send(&self, m: Msg) {
        if let Some((_, tx)) = &self.peer {
            // Never block capture: if the queue is full, the connection is already stuck.
            let _ = tx.try_send(m);
        }
    }

    fn send_keys(&self, out: Out) {
        for (key, down) in out {
            self.send(Msg::Key { key, down });
        }
    }

    fn enter(&mut self, frac: f64, at: CGPoint, carry: bool) -> bool {
        if self.peer.is_none() || self.carry_in.is_some() || (!carry && !self.local_buttons.is_empty()) {
            return false;
        }
        // With secure input on, macOS hides the keys from us: they would end up on the Mac.
        if unsafe { IsSecureEventInputEnabled() } {
            if !self.warned_secure {
                crate::log!("A password field is active on the Mac: leave it to move to Windows.");
                self.warned_secure = true;
            }
            return false;
        }
        self.warned_secure = false;
        self.session = self.session.wrapping_add(1);
        self.keys = KeyMapper::default();
        self.remote_keys.clear();
        self.remote_left = false;
        self.carry_out = carry;
        if carry {
            // From here on, releasing the real button concerns Windows.
            self.local_buttons.clear();
            mac_ui::CARRY_OUT.store(self.session, Ordering::Relaxed);
            self.ui.push(Ui::ReleaseLeft(at));
        }
        self.bulk.crossed();
        self.anchor = at;
        self.remote = true;
        net::mouse_away(true);
        self.send(Msg::Enter { session: self.session, side: self.side.opposite(), frac, carry });
        unsafe {
            CGDisplayHideCursor(CGMainDisplayID());
            CGAssociateMouseAndMouseCursorPosition(0);
        }
        // If a Mac window is active over there, it must come back to the front here too.
        let focus = mac_video::FOCUS.load(Ordering::Relaxed);
        if focus != 0 {
            std::thread::spawn(move || mac_apps::raise(focus));
        }
        true
    }

    fn leave(&mut self, frac: Option<f64>) {
        if !self.remote {
            return;
        }
        self.remote = false;
        net::mouse_away(false);
        if std::mem::take(&mut self.carry_out) {
            self.cancel_files();
        }
        self.keys = KeyMapper::default();
        self.send(Msg::Leave { session: self.session, frac: frac.unwrap_or(0.5), carry: false });
        unsafe {
            if let Some(f) = frac {
                let (x, y) = self.layout.entry(self.side, f);
                CGWarpMouseCursorPosition(CGPoint { x, y });
            }
            CGAssociateMouseAndMouseCursorPosition(1);
            // One too many is harmless; one too few would leave the Mac without a cursor.
            for _ in 0..3 {
                CGDisplayShowCursor(CGMainDisplayID());
            }
        }
    }

    /// macOS brings it back whenever another app activates. The order matters: show first, then
    /// hide; the opposite has no effect.
    fn keep_hidden(&self) {
        unsafe {
            if self.remote && CGCursorIsVisible() != 0 {
                CGDisplayShowCursor(CGMainDisplayID());
                CGDisplayHideCursor(CGMainDisplayID());
            }
        }
    }

    /// Returns `true` if the event should go on to the Mac.
    fn event(&mut self, kind: u32, e: Ref) -> bool {
        let int = |f| unsafe { CGEventGetIntegerValueField(e, f) };
        let dbl = |f| unsafe { CGEventGetDoubleValueField(e, f) };
        let flags = unsafe { CGEventGetFlags(e) };
        match kind {
            ev::MOVED | ev::L_DRAG | ev::R_DRAG | ev::O_DRAG => {
                let at = unsafe { CGEventGetLocation(e) };
                let d: Point = (dbl(4), dbl(5));
                if self.remote {
                    if (at.x - self.anchor.x).abs() > 1.0 || (at.y - self.anchor.y).abs() > 1.0 {
                        unsafe { CGWarpMouseCursorPosition(self.anchor) };
                    }
                    self.keep_hidden();
                    if d != (0.0, 0.0) {
                        self.send(Msg::Move { dx: d.0 * self.speed, dy: d.1 * self.speed });
                    }
                    return false;
                }
                if self.carry_in.is_some() {
                    // To the apps the button isn't down: this is a plain move.
                    if kind == ev::L_DRAG {
                        unsafe { CGEventSetType(e, ev::MOVED) };
                    }
                    return true;
                }
                let mut files = false;
                if kind == ev::L_DRAG && !self.dragging {
                    self.dragging = true;
                    self.push = 0.0;
                    self.grab = mac_apps::window_at((at.x, at.y)).map(|w| (w, at));
                }
                if kind == ev::L_DRAG && self.peer.is_some() && self.bulk.ready() {
                    files = mac_ui::FILES_OVER.load(Ordering::Relaxed) && self.local_buttons.len() == 1;
                    let zone = self.layout.edge_strip(self.side, (at.x, at.y));
                    if zone.is_some() != self.strip {
                        self.strip = zone.is_some();
                        self.ui.push(Ui::Strip(zone.map(|z| z.0)));
                    }
                }
                if matches!(kind, ev::MOVED | ev::L_DRAG) && self.peer.is_some() {
                    // A tiny step: leave only if the cursor is already at the edge and still
                    // pushing.
                    let push = (d.0.clamp(-1.0, 1.0), d.1.clamp(-1.0, 1.0));
                    if let Step::Exit(f) = self.layout.step((at.x, at.y), push, Some(self.side)) {
                        if kind == ev::L_DRAG && !files {
                            return self.push_dragged(f, at, d);
                        }
                        return !self.enter(f, at, files);
                    }
                }
                true
            }
            ev::L_DOWN | ev::L_UP | ev::R_DOWN | ev::R_UP | ev::O_DOWN | ev::O_UP => {
                let down = matches!(kind, ev::L_DOWN | ev::R_DOWN | ev::O_DOWN);
                let button = match (kind, int(3)) {
                    (ev::L_DOWN | ev::L_UP, _) => Button::Left,
                    (ev::R_DOWN | ev::R_UP, _) => Button::Right,
                    (_, 2) => Button::Middle,
                    (_, 3) => Button::X1,
                    (_, 4) => Button::X2,
                    _ => return !self.remote,
                };
                if button == Button::Left {
                    (self.dragging, self.push) = (false, 0.0);
                }
                if button == Button::Left && !down && self.release_files(at_of(e)) {
                    return false;
                }
                if !self.remote {
                    if self.strip && button == Button::Left && !down {
                        self.strip = false;
                        self.ui.push(Ui::Strip(None));
                    }
                    if down {
                        self.local_buttons.insert(button);
                    } else {
                        self.local_buttons.remove(&button);
                    }
                    return true;
                }
                if down {
                    let out = self.keys.before_click();
                    self.send_keys(out);
                }
                if button == Button::Left {
                    self.remote_left = down;
                }
                self.send(Msg::Button { button, down });
                false
            }
            ev::SCROLL => {
                if !self.remote {
                    return true;
                }
                // Trackpad: continuous points. Wheel: lines, one per notch.
                let (y, x) = if int(88) != 0 {
                    (dbl(96) * WHEEL_PER_POINT, dbl(97) * WHEEL_PER_POINT)
                } else {
                    (int(11) as f64 * 120.0, int(12) as f64 * 120.0)
                };
                let (x, y) = (-x.round() as i32, y.round() as i32);
                if (x, y) != (0, 0) {
                    let out = self.keys.before_click();
                    self.send_keys(out);
                    self.send(Msg::Wheel { x, y });
                }
                false
            }
            ev::KEY_DOWN | ev::KEY_UP | ev::FLAGS => self.key_event(kind, int(9) as u16, int(8) != 0, int(10), flags),
            _ => true,
        }
    }

    fn key_event(&mut self, kind: u32, key: u16, repeat: bool, keyboard: i64, flags: u64) -> bool {
        const HOTKEY: u64 = 0x4_0000 | 0x8_0000 | 0x10_0000; // Ctrl + Option + Cmd
        if kind == ev::KEY_DOWN && key == code::M && flags & HOTKEY == HOTKEY {
            if !repeat {
                if self.remote {
                    self.leave(None);
                } else {
                    let at = self.cursor();
                    if self.peer.is_none() {
                        crate::log!("The Windows PC isn't connected.");
                    }
                    self.enter(0.5, at, false);
                }
                // Neither computer should see M being released.
                self.remote_keys.insert(key);
            }
            return false;
        }
        if kind == ev::KEY_DOWN && key == code::ESC && self.remote && self.carry_out {
            self.carry_out = false;
            self.send(Msg::Drop { ok: false });
            self.cancel_files();
            self.remote_keys.insert(key);
            return false;
        }
        if kind == ev::KEY_DOWN && key == code::A && flags & HOTKEY == HOTKEY {
            if !repeat && let Some(a) = &self.audio {
                let on = a.toggle();
                self.bulk.notice(if on { "PC sound on" } else { "PC sound off" });
                std::thread::spawn(move || crate::app::change(|c| c.audio = on));
            }
            self.remote_keys.insert(key);
            return false;
        }
        // O reopens the active window on the other side, V streams it as video.
        if kind == ev::KEY_DOWN && matches!(key, code::O | code::V) && flags & HOTKEY == HOTKEY {
            let video = key == code::V;
            if !repeat && self.remote {
                self.send(Msg::PushFront { video });
            } else if !repeat
                && self.bulk.ready()
                && let Some(w) = mac_apps::front_window()
            {
                self.bulk.push_window(w.id, self.layout.frame(w.rect), video);
            }
            self.remote_keys.insert(key);
            return false;
        }
        let down = match kind {
            ev::KEY_DOWN => true,
            ev::KEY_UP => false,
            _ => modifier_down(key, flags),
        };
        // A Mac window is being used on Windows: the keys are already where they belong.
        if self.remote && mac_video::FOCUS.load(Ordering::Relaxed) != 0 {
            if down {
                self.local_keys.insert(key);
            } else {
                self.local_keys.remove(&key);
            }
            return true;
        }
        let view = mac_video::KEY_VIEW.load(Ordering::Relaxed);
        if !self.remote && view != 0 && (down || kind == ev::FLAGS || !self.local_keys.contains(&key)) {
            if mac_video::KEY_RESET.swap(false, Ordering::Relaxed) {
                self.view_keys = KeyMapper::default();
            }
            let (cmd, shift) = (flags & 0x10_0000 != 0, flags & 0x2_0000 != 0);
            // App switcher, Spotlight and screenshots stay on the Mac.
            let system =
                cmd && (matches!(key, code::TAB | code::SPACE) || shift && matches!(key, 20 | code::N4 | code::N5));
            if !system {
                let out = self.windows_keys(kind, key, down, keyboard, true);
                if let Some(v) = crate::video::global() {
                    for (key, down) in out {
                        v.from_view(Msg::ViewInput { id: view, input: ViewInput::Key { key, down } });
                    }
                }
                if kind != ev::FLAGS {
                    return false;
                }
            }
        }
        if self.remote {
            if down && repeat && self.local_keys.contains(&key) {
                return false;
            }
            if down {
                self.local_keys.remove(&key);
            } else if self.local_keys.remove(&key) {
                return true;
            }
            if kind != ev::FLAGS && down {
                self.remote_keys.insert(key);
            } else if kind != ev::FLAGS {
                self.remote_keys.remove(&key);
            }
            let out = self.windows_keys(kind, key, down, keyboard, false);
            self.send_keys(out);
            return false;
        }
        if self.remote_keys.contains(&key) {
            if repeat {
                return false;
            }
            self.remote_keys.remove(&key);
            if !down {
                return false;
            }
        }
        if down {
            self.local_keys.insert(key);
        } else {
            self.local_keys.remove(&key);
        }
        true
    }

    /// Windows keys matching a Mac key.
    fn windows_keys(&mut self, kind: u32, key: u16, down: bool, keyboard: i64, view: bool) -> Out {
        let iso = matches!(key, 10 | 50) && unsafe { KBGetLayoutType(keyboard as i16) } == u32::from_be_bytes(*b"ISO ");
        let keys = if view { &mut self.view_keys } else { &mut self.keys };
        if kind != ev::FLAGS {
            keys.key(key, down, iso)
        } else if key == code::CAPS {
            // macOS sends a single event per press.
            let mut o = keys.key(key, true, true);
            o.extend(keys.key(key, false, true));
            o
        } else if code::is_modifier(key) {
            keys.modifier(key, down)
        } else {
            vec![]
        }
    }

    /// A dragged window is pressing against the edge.
    fn push_dragged(&mut self, frac: f64, at: CGPoint, d: Point) -> bool {
        let Some((w, from)) = self.grab else { return true };
        if !self.bulk.ready() || self.local_buttons.len() != 1 {
            return true;
        }
        self.push += d.0.abs().max(d.1.abs());
        if self.push < 20.0 || !mac_apps::window(w.id).is_some_and(|n| is_moving(w.rect, n.rect, (at.x, at.y))) {
            return true;
        }
        if self.push < PUSH {
            return true;
        }
        self.grab = None;
        let buttons = std::mem::take(&mut self.local_buttons);
        if !self.enter(frac, from, false) {
            self.local_buttons = buttons;
            return true;
        }
        self.ui.push(Ui::PutBack(from));
        self.bulk.push_window(w.id, self.layout.frame(w.rect), false);
        false
    }

    /// Files in hand or arriving: the label follows the cursor while we are on the Mac.
    fn update_label(&mut self, at: Point) {
        let l = match self.carry_in {
            _ if self.remote => None,
            Some(id) => Some(self.bulk.carry_label(id)),
            None if self.push >= 20.0 => {
                Some(Label { text: "Keep pushing to fling it to Windows".into(), ..Label::default() })
            }
            None => self.bulk.busy_label(),
        };
        if l.is_some() || self.label {
            self.label = l.is_some();
            self.ui.push(Ui::Label(l.map(|l| (l, at))));
        }
    }

    /// The real button was released while dragging files between the computers.
    fn release_files(&mut self, at: Point) -> bool {
        if let Some(id) = self.carry_in.take() {
            self.bulk.dropped(id, at);
            return true;
        }
        if self.remote && std::mem::take(&mut self.carry_out) {
            self.send(Msg::Drop { ok: true });
            return true;
        }
        false
    }

    fn cancel_files(&mut self) {
        mac_ui::CARRY_OUT.store(0, Ordering::Relaxed);
        self.bulk.cancel(self.session);
        crate::log!("Drag cancelled.");
    }

    fn cursor(&self) -> CGPoint {
        #[link(name = "ApplicationServices", kind = "framework")]
        unsafe extern "C" {
            fn CGEventCreate(source: Ref) -> Ref;
        }
        unsafe {
            let e = CGEventCreate(ptr::null());
            let p = CGEventGetLocation(e);
            CFRelease(e);
            p
        }
    }
}

/// State of a modifier from the key's own bits (left/right).
fn modifier_down(key: u16, flags: u64) -> bool {
    let bit = match key {
        code::CTRL_L => 0x1,
        code::SHIFT_L => 0x2,
        code::SHIFT_R => 0x4,
        code::CMD_L => 0x8,
        code::CMD_R => 0x10,
        code::OPT_L => 0x20,
        code::OPT_R => 0x40,
        code::CTRL_R => 0x2000,
        _ => return false,
    };
    flags & bit != 0
}

fn post_mouse(kind: u32, at: CGPoint) {
    unsafe {
        let e = CGEventCreateMouseEvent(ptr::null(), kind, at, 0);
        CGEventSetIntegerValueField(e, SOURCE_USER_DATA, OURS);
        CGEventPost(1, e);
        CFRelease(e);
    }
}

// --- Input from a view on Windows to a Mac window ---

/// Focus moved to or from a Mac window: nothing must stay down on Windows.
pub fn view_focus_changed() {
    let mut s = state();
    if s.remote {
        let out = s.keys.release_all();
        s.send_keys(out);
    }
}

fn post_view(kind: u32, button: Button, (x, y): Point, clicks: u8) {
    let mut s = state();
    // The hidden cursor follows: otherwise the next move would bring it back.
    if s.remote {
        s.anchor = CGPoint { x, y };
    }
    let n = match button {
        Button::Left => 0,
        Button::Right => 1,
        Button::Middle => 2,
        Button::X1 => 3,
        Button::X2 => 4,
    };
    unsafe {
        let e = CGEventCreateMouseEvent(ptr::null(), kind, CGPoint { x, y }, n);
        CGEventSetIntegerValueField(e, SOURCE_USER_DATA, OURS);
        if kind != ev::MOVED {
            CGEventSetIntegerValueField(e, 1, clicks as i64);
        }
        CGEventPost(1, e);
        CFRelease(e);
    }
}

pub fn view_move(pressed: Option<Button>, p: Point) {
    let kind = match pressed {
        None => ev::MOVED,
        Some(Button::Left) => ev::L_DRAG,
        Some(Button::Right) => ev::R_DRAG,
        Some(_) => ev::O_DRAG,
    };
    post_view(kind, pressed.unwrap_or(Button::Left), p, 1);
}

pub fn view_button(b: Button, down: bool, p: Option<Point>, clicks: u8) {
    let kind = match (b, down) {
        (Button::Left, true) => ev::L_DOWN,
        (Button::Left, false) => ev::L_UP,
        (Button::Right, true) => ev::R_DOWN,
        (Button::Right, false) => ev::R_UP,
        (_, true) => ev::O_DOWN,
        (_, false) => ev::O_UP,
    };
    let p = p.unwrap_or_else(|| {
        let c = state().cursor();
        (c.x, c.y)
    });
    post_view(kind, b, p, clicks);
}

/// `dx` and `dy` in Windows wheel units.
pub fn view_wheel(dx: i32, dy: i32) {
    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn CGEventCreateScrollWheelEvent2(src: Ref, unit: u32, n: u32, a: i32, b: i32, c: i32) -> Ref;
    }
    let p = |v: i32| (v as f64 / WHEEL_PER_POINT).round() as i32;
    unsafe {
        let e = CGEventCreateScrollWheelEvent2(ptr::null(), 0, 2, p(dy), p(-dx), 0);
        CGEventSetIntegerValueField(e, SOURCE_USER_DATA, OURS);
        CGEventPost(1, e);
        CFRelease(e);
    }
}

pub fn main_display() -> Rect {
    let r = unsafe { CGDisplayBounds(CGMainDisplayID()) };
    Rect { x: r.origin.x, y: r.origin.y, w: r.size.x, h: r.size.y }
}

fn main_height() -> f64 {
    unsafe { CGDisplayBounds(CGMainDisplayID()) }.size.y
}

extern "C" fn callback(_: Ref, kind: u32, event: Ref, _: *mut c_void) -> Ref {
    if matches!(kind, ev::TAP_TIMEOUT | ev::TAP_USER) {
        if let Some(t) = TAP.get() {
            unsafe { CGEventTapEnable(t.0, true) };
        }
        return event;
    }
    if unsafe { CGEventGetIntegerValueField(event, SOURCE_USER_DATA) } == OURS {
        return event;
    }
    let mut s = state();
    let pass = s.event(kind, event);
    s.update_label(at_of(event));
    let ui = std::mem::take(&mut s.ui);
    drop(s);
    for u in ui {
        match u {
            Ui::Strip(r) => mac_ui::strip(r, main_height()),
            Ui::Label(l) => mac_ui::label(l, main_height()),
            Ui::PutBack(at) => {
                post_mouse(ev::L_DRAG, at);
                post_mouse(ev::L_UP, at);
            }
            Ui::ReleaseLeft(at) => post_mouse(ev::L_UP, at),
        }
    }
    if pass { event } else { ptr::null() }
}

pub struct MacHost {
    pub audio: Arc<MacAudio>,
    pub video: Arc<Video>,
    pub bulk: Arc<Bulk>,
}

impl Host for MacHost {
    fn connected(&self, channel: Channel, id: u32, _: SocketAddr, tx: Sender) {
        match channel {
            Channel::Bulk => return self.bulk.attach(id, tx),
            Channel::Video => return self.video.attach(id, tx),
            Channel::Audio => return self.audio.attach(id, tx),
            Channel::Input => {}
        }
        let mut s = state();
        s.leave(None);
        s.peer = Some((id, tx));
        drop(s);
        crate::log!("Connected to the PC.");
        crate::app::set_status(crate::app::Status::Connected);
    }

    fn message(&self, channel: Channel, id: u32, msg: Msg) {
        if channel == Channel::Audio {
            return self.audio.message(id, msg);
        }
        if channel == Channel::Video {
            if self.video.is_current(id) {
                self.video.message(msg);
            }
            return;
        }
        if channel == Channel::Bulk {
            if self.bulk.is_current(id) {
                crate::clip::receive(&self.bulk, msg);
            }
            return;
        }
        let mut s = state();
        if s.peer.as_ref().is_none_or(|p| p.0 != id) {
            return;
        }
        if let Msg::Leave { session, frac, carry } = msg
            && session == s.session
            && s.remote
        {
            s.leave(Some(frac));
            if carry && s.remote_left {
                s.carry_in = Some(session);
            } else if carry {
                // The button was released while the message was on its way.
                let at = s.layout.entry(s.side, frac);
                s.bulk.dropped(session, at);
            }
        }
    }

    fn disconnected(&self, channel: Channel, id: u32) {
        match channel {
            Channel::Bulk => return self.bulk.detach(id),
            Channel::Video => return self.video.detach(id),
            Channel::Audio => return self.audio.detach(id),
            Channel::Input => {}
        }
        let mut s = state();
        if s.peer.as_ref().is_some_and(|p| p.0 == id) {
            s.leave(None);
            s.peer = None;
            drop(s);
            crate::log!("PC disconnected.");
            crate::app::set_status(crate::app::Status::Waiting);
        }
    }
}

pub fn init(cfg: &Config, bulk: Arc<Bulk>) {
    let _ = STATE.set(Mutex::new(State {
        side: cfg.side,
        speed: cfg.speed,
        layout: displays(),
        peer: None,
        remote: false,
        session: 0,
        anchor: CGPoint { x: 0.0, y: 0.0 },
        keys: KeyMapper::default(),
        view_keys: KeyMapper::default(),
        local_keys: HashSet::new(),
        local_buttons: HashSet::new(),
        remote_keys: HashSet::new(),
        warned_secure: false,
        carry_out: false,
        carry_in: None,
        strip: false,
        remote_left: false,
        label: false,
        grab: None,
        dragging: false,
        push: 0.0,
        bulk,
        audio: None,
        ui: vec![],
    }));
}

/// Sound to turn on and off with the shortcut.
pub fn set_audio(a: Arc<MacAudio>) {
    state().audio = Some(a);
}

/// Applies the side and speed chosen by the user.
pub fn configure(cfg: &Config) {
    let mut s = state();
    if s.side != cfg.side {
        s.leave(None);
    }
    (s.side, s.speed) = (cfg.side, cfg.speed);
}

pub fn toggle_sound() {
    let a = state().audio.clone();
    if let Some(a) = a {
        let on = a.toggle();
        crate::app::change(|c| c.audio = on);
    }
}

/// Checks the Accessibility permission; if `ask`, macOS shows its prompt when it is missing.
pub fn has_permission(ask: bool) -> bool {
    unsafe {
        let (k, v) = (kAXTrustedCheckOptionPrompt, if ask { kCFBooleanTrue } else { kCFBooleanFalse });
        let opts = CFDictionaryCreate(
            ptr::null(),
            &k,
            &v,
            1,
            &raw const kCFTypeDictionaryKeyCallBacks,
            &raw const kCFTypeDictionaryValueCallBacks,
        );
        AXIsProcessTrustedWithOptions(opts)
    }
}

/// What input sharing needs from the system, before capture starts.
pub fn prepare() {
    unsafe {
        let key = CFStringCreateWithCString(ptr::null(), c"SetsCursorInBackground".as_ptr(), 0x0800_0100);
        let cid = _CGSDefaultConnection();
        CGSSetConnectionProperty(cid, cid, key, kCFBooleanTrue);
    }
    // Even when the mouse is still.
    std::thread::spawn(|| {
        loop {
            let remote = state().remote;
            std::thread::sleep(Duration::from_millis(if remote { 50 } else { 300 }));
            state().keep_hidden();
        }
    });
    // Without windows, macOS would slow us down as an inactive app.
    let info = objc2_foundation::NSProcessInfo::processInfo();
    std::mem::forget(info.beginActivityWithOptions_reason(
        objc2_foundation::NSActivityOptions::UserInitiatedAllowingIdleSystemSleep,
        &objc2_foundation::NSString::from_str("sharing mouse and keyboard"),
    ));
}

pub fn capturing() -> bool {
    TAP.get().is_some()
}

/// Starts capturing input on the main thread. `false` without the Accessibility permission.
pub fn start_capture() -> bool {
    unsafe {
        let mask = ev::ALL.iter().fold(0u64, |m, k| m | 1 << k);
        let tap = CGEventTapCreate(1, 0, 0, mask, callback, ptr::null_mut());
        if tap.is_null() {
            return false;
        }
        let _ = TAP.set(Tap(tap));
        let source = CFMachPortCreateRunLoopSource(ptr::null(), tap, 0);
        CFRunLoopAddSource(CFRunLoopGetCurrent(), source, kCFRunLoopCommonModes);
        CGEventTapEnable(tap, true);
    }
    std::thread::spawn(watchdog);
    true
}

/// Keeps the mouse from getting stuck if macOS takes input away from us.
fn watchdog() {
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let layout = displays();
        let mut s = state();
        if !layout.0.is_empty() {
            s.layout = layout;
        }
        unsafe {
            let tap = TAP.get().unwrap().0;
            if !CGEventTapIsEnabled(tap) {
                CGEventTapEnable(tap, true);
                if !CGEventTapIsEnabled(tap) && s.remote {
                    crate::log!("macOS blocked capture: control returned to the Mac.");
                    s.leave(None);
                }
            }
            // A password field in a streamed window gets the keys directly.
            if s.remote && IsSecureEventInputEnabled() && mac_video::FOCUS.load(Ordering::Relaxed) == 0 {
                crate::log!("A password field became active on the Mac: control returned to the Mac.");
                s.leave(None);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{keymap::CTRL, proto::Key};
    use std::sync::mpsc;

    unsafe extern "C" {
        fn CGEventCreateKeyboardEvent(src: Ref, key: u16, down: bool) -> Ref;
        fn CGEventSetFlags(e: Ref, flags: u64);
        fn CGEventGetType(e: Ref) -> u32;
    }

    fn mouse(kind: u32, x: f64, y: f64, dx: i64) -> Ref {
        unsafe {
            let e = CGEventCreateMouseEvent(ptr::null(), kind, CGPoint { x, y }, 0);
            CGEventSetIntegerValueField(e, 4, dx);
            e
        }
    }
    fn key(code: u16, down: bool, flags: u64) -> Ref {
        unsafe {
            let e = CGEventCreateKeyboardEvent(ptr::null(), code, down);
            CGEventSetFlags(e, flags);
            e
        }
    }

    /// Events are only created, never posted to the system: the Mac doesn't move.
    #[test]
    fn across_the_edge_and_back() {
        if unsafe { IsSecureEventInputEnabled() } {
            eprintln!("skipped: password field active");
            return;
        }
        let bulk = Bulk::new(
            std::env::temp_dir().join("flingdesk-stage-mac"),
            std::env::temp_dir().join("flingdesk-doc"),
            mac_ui::MacDesk,
        );
        let (btx, brx) = mpsc::sync_channel(8);
        bulk.attach(1, btx);
        init(&Config::default(), bulk);
        assert!(!displays().0.is_empty());
        let (tx, rx) = mpsc::sync_channel(100);
        let mut s = state();
        s.layout = Layout(vec![Rect { x: 0.0, y: 0.0, w: 1000.0, h: 500.0 }]);

        // With no PC connected the edge does nothing.
        assert!(s.event(ev::MOVED, mouse(ev::MOVED, 999.0, 250.0, 5)));
        s.peer = Some((1, tx));
        assert!(s.event(ev::MOVED, mouse(ev::MOVED, 990.0, 250.0, 50)), "not at the edge yet");
        assert!(s.event(ev::MOVED, mouse(ev::MOVED, 999.0, 250.0, -5)), "moving away");
        // Cmd was already down on the Mac: its release must go back to the Mac.
        assert!(s.event(ev::FLAGS, key(code::CMD_L, true, 0x10_0008)));
        assert!(!s.event(ev::MOVED, mouse(ev::MOVED, 999.9, 250.0, 5)));
        assert!(s.remote);
        assert!(s.event(ev::FLAGS, key(code::CMD_L, false, 0)));

        assert!(!s.event(ev::MOVED, mouse(ev::MOVED, 999.9, 250.0, 7)));
        assert!(!s.event(ev::FLAGS, key(code::CMD_L, true, 0x10_0008)));
        assert!(!s.event(ev::KEY_DOWN, key(8, true, 0x10_0008)));
        assert!(!s.event(ev::KEY_UP, key(8, false, 0x10_0008)));
        assert!(!s.event(ev::FLAGS, key(code::CMD_L, false, 0)));
        assert!(!s.event(ev::L_DOWN, mouse(ev::L_DOWN, 999.9, 250.0, 0)));
        assert!(!s.event(ev::L_UP, mouse(ev::L_UP, 999.9, 250.0, 0)));
        // Ctrl+Option+Cmd+M gives control back to the Mac.
        assert!(!s.event(ev::KEY_DOWN, key(code::M, true, 0x1C_0000)));
        assert!(!s.remote);
        assert!(!s.event(ev::KEY_UP, key(code::M, false, 0)), "the release of M doesn't reach the Mac");
        assert!(s.event(ev::KEY_DOWN, key(8, true, 0)));

        let c = Key { scan: 0x2E, ext: false };
        let k = |key, down| Msg::Key { key, down };
        assert_eq!(
            rx.try_iter().collect::<Vec<_>>(),
            [
                Msg::Enter { session: 1, side: Side::Left, frac: 0.5, carry: false },
                Msg::Move { dx: 7.0, dy: 0.0 },
                k(CTRL, true),
                k(c, true),
                k(c, false),
                k(CTRL, false),
                Msg::Button { button: Button::Left, down: true },
                Msg::Button { button: Button::Left, down: false },
                Msg::Leave { session: 1, frac: 0.5, carry: false },
            ]
        );

        // Dragging files to Windows.
        assert!(s.event(ev::KEY_UP, key(8, false, 0)));
        assert!(s.event(ev::L_DOWN, mouse(ev::L_DOWN, 900.0, 100.0, 0)));
        assert!(s.event(ev::L_DRAG, mouse(ev::L_DRAG, 900.0, 100.0, 5)));
        assert!(matches!(s.ui.pop(), Some(Ui::Strip(Some(r))) if r.x == 992.0 && r.w == 8.0));
        // With no files on the strip, the drag stays on the Mac.
        assert!(s.event(ev::L_DRAG, mouse(ev::L_DRAG, 999.0, 100.0, 5)));
        assert!(!s.remote);
        mac_ui::FILES_OVER.store(true, Ordering::Relaxed);
        assert!(!s.event(ev::L_DRAG, mouse(ev::L_DRAG, 999.0, 100.0, 5)));
        assert!(s.remote && matches!(s.ui.pop(), Some(Ui::ReleaseLeft(_))));
        assert_eq!(mac_ui::CARRY_OUT.load(Ordering::Relaxed), 2);
        assert!(!s.event(ev::L_DRAG, mouse(ev::L_DRAG, 999.0, 100.0, 5)));
        assert!(!s.event(ev::L_UP, mouse(ev::L_UP, 999.0, 100.0, 0)));
        assert_eq!(
            rx.try_iter().collect::<Vec<_>>(),
            [
                Msg::Enter { session: 2, side: Side::Left, frac: 0.2, carry: true },
                Msg::Move { dx: 5.0, dy: 0.0 },
                Msg::Drop { ok: true },
            ]
        );

        // Files coming from Windows: the button is down, but the apps see a move.
        s.leave(None);
        s.carry_in = Some(2);
        let e = mouse(ev::L_DRAG, 500.0, 100.0, 5);
        assert!(s.event(ev::L_DRAG, e));
        assert_eq!(unsafe { CGEventGetType(e) }, ev::MOVED);
        s.carry_in = None;

        // A Mac window in use on Windows gets the keys directly.
        s.remote = true;
        mac_video::FOCUS.store(5, Ordering::Relaxed);
        assert!(s.event(ev::KEY_DOWN, key(8, true, 0)) && s.event(ev::KEY_UP, key(8, false, 0)));
        mac_video::FOCUS.store(0, Ordering::Relaxed);
        assert!(!s.event(ev::KEY_DOWN, key(8, true, 0)));
        assert!(!s.event(ev::KEY_UP, key(8, false, 0)));
        s.remote = false;

        // A Windows window in use on the Mac: the keys go to it, Cmd+Tab stays on the Mac.
        let video = Video::new(mac_video::MacScreen, 1);
        let (vtx, vrx) = mpsc::sync_channel(100);
        video.attach(1, vtx);
        crate::video::set_global(video);
        mac_video::KEY_VIEW.store(2, Ordering::Relaxed);
        assert!(s.event(ev::FLAGS, key(code::CMD_L, true, 0x10_0008)));
        assert!(!s.event(ev::KEY_DOWN, key(8, true, 0x10_0008)));
        assert!(!s.event(ev::KEY_UP, key(8, false, 0x10_0008)));
        assert!(s.event(ev::KEY_DOWN, key(code::TAB, true, 0x10_0008)));
        assert!(s.event(ev::KEY_UP, key(code::TAB, false, 0x10_0008)));
        assert!(s.event(ev::FLAGS, key(code::CMD_L, false, 0)));
        mac_video::KEY_VIEW.store(0, Ordering::Relaxed);
        let k = |key, down| Msg::ViewInput { id: 2, input: ViewInput::Key { key, down } };
        assert_eq!(vrx.try_iter().collect::<Vec<_>>(), [k(CTRL, true), k(c, true), k(c, false), k(CTRL, false)]);
        drop(brx);
    }
}
