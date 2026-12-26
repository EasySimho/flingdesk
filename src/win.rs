//! Windows side: replays mouse and keyboard with SendInput.
use crate::{
    bulk::{Bulk, Label},
    client::Injector,
    layout::{Layout, Point, Rect, is_moving},
    proto::{Button, Key},
    win_apps, win_cursor, win_ui,
};
use std::{mem::size_of, sync::Arc};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, POINT, RECT},
    Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR},
    UI::{
        HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
        Input::KeyboardAndMouse::*,
        WindowsAndMessaging::{
            GetCursorPos, GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
            SM_YVIRTUALSCREEN,
        },
    },
};

/// Window under the cursor when the button was pressed.
struct Grab {
    win: HWND,
    rect: Rect,
}

pub struct WinInjector(Arc<Bulk>, Option<Grab>);

impl WinInjector {
    pub fn new(bulk: Arc<Bulk>) -> Self {
        // Without this, coordinates would be wrong when the display is scaled.
        init_dpi();
        full_speed();
        crate::net::urgent();
        win_ui::start(bulk.clone());
        WinInjector(bulk, None)
    }
}

unsafe extern "system" fn add_monitor(_: HMONITOR, _: HDC, r: *mut RECT, out: LPARAM) -> i32 {
    let (r, out) = unsafe { (&*r, &mut *(out as *mut Vec<Rect>)) };
    out.push(Rect { x: r.left as f64, y: r.top as f64, w: (r.right - r.left) as f64, h: (r.bottom - r.top) as f64 });
    1
}

fn send(input: INPUT) {
    unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) };
}

fn mouse(dx: i32, dy: i32, data: i32, flags: u32) {
    send(INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: data as _, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    });
}

/// Windows slows down background programs: this one must respond at once.
fn full_speed() {
    use windows_sys::Win32::System::Threading::*;
    // Version 1; speed and timers are ours to manage, with no throttling.
    let s = PROCESS_POWER_THROTTLING_STATE { Version: 1, ControlMask: 1 | 4, StateMask: 0 };
    unsafe {
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            (&raw const s).cast(),
            size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    };
}

pub fn init_dpi() {
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

pub fn monitors() -> Layout {
    let mut v: Vec<Rect> = vec![];
    unsafe {
        EnumDisplayMonitors(std::ptr::null_mut(), std::ptr::null(), Some(add_monitor), &mut v as *mut _ as LPARAM)
    };
    Layout(v)
}

pub fn move_to(p: Point) {
    let m = |i| unsafe { GetSystemMetrics(i) } as f64;
    let norm = |v: f64, origin: f64, size: f64| ((v.floor() - origin) * 65536.0 / size.max(1.0)).ceil() as i32;
    mouse(
        norm(p.0, m(SM_XVIRTUALSCREEN), m(SM_CXVIRTUALSCREEN)),
        norm(p.1, m(SM_YVIRTUALSCREEN), m(SM_CYVIRTUALSCREEN)),
        0,
        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
    );
}

pub fn button(b: Button, down: bool) {
    // If the buttons are swapped in Settings, SendInput would swap them again.
    let swapped = unsafe { GetSystemMetrics(windows_sys::Win32::UI::WindowsAndMessaging::SM_SWAPBUTTON) } != 0;
    let b = match (b, swapped) {
        (Button::Left, true) => Button::Right,
        (Button::Right, true) => Button::Left,
        (b, _) => b,
    };
    let (on, off, data) = match b {
        Button::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0),
        Button::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 0),
        Button::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 0),
        Button::X1 => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, 1),
        Button::X2 => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, 2),
    };
    mouse(0, 0, data, if down { on } else { off });
}

pub fn key(k: Key, down: bool) {
    let mut flags = KEYEVENTF_SCANCODE;
    if k.ext {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if !down {
        flags |= KEYEVENTF_KEYUP;
    }
    send(INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: 0, wScan: k.scan as u16, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    });
}

pub fn wheel(x: i32, y: i32) {
    if y != 0 {
        mouse(0, 0, y, MOUSEEVENTF_WHEEL);
    }
    if x != 0 {
        mouse(0, 0, x, MOUSEEVENTF_HWHEEL);
    }
}

impl Injector for WinInjector {
    fn edge_zone(&mut self, zone: Option<Rect>) {
        win_ui::zone(zone)
    }
    fn files_over_edge(&self) -> bool {
        win_ui::files_over()
    }
    fn begin_carry(&mut self, session: u32) {
        win_ui::begin_carry(session)
    }
    fn dropped(&mut self, session: u32, p: Point) {
        self.0.dropped(session, p)
    }
    fn label(&mut self, at: Option<Point>, carry: Option<u32>) {
        let l = at.and_then(|p| {
            let l = carry.map_or_else(|| self.0.busy_label(), |id| Some(self.0.carry_label(id)))?;
            Some((l, p))
        });
        win_ui::label(l)
    }
    fn grab(&mut self, p: Point) {
        self.1 = win_apps::window_at(p.0 as i32, p.1 as i32).map(|win| Grab { win, rect: win_apps::rect_of(win) });
    }
    fn window_moving(&self, p: Point) -> bool {
        self.1.as_ref().is_some_and(|g| is_moving(g.rect, win_apps::rect_of(g.win), p))
    }
    fn push_window(&mut self, front: bool, video: bool) {
        let g = if front {
            win_apps::front_window().map(|win| Grab { win, rect: win_apps::rect_of(win) })
        } else {
            self.1.take()
        };
        if let Some(g) = g {
            self.0.push_window(g.win as u64, monitors().frame(g.rect), video);
        }
    }
    fn hint(&mut self, p: Point) {
        let text = "Keep pushing to fling it to the Mac".into();
        win_ui::label(Some((Label { text, ..Label::default() }, p)))
    }
    fn show_cursor(&mut self, on: bool) {
        if on { win_cursor::show() } else { win_cursor::hide() }
    }
    fn left(&mut self, carry: bool) {
        // With files the cursor must stay on the strip until it has taken them: in that case the
        // strip moves it.
        if !carry {
            win_ui::park_cursor();
        }
        self.0.crossed();
    }

    fn layout(&self) -> Layout {
        monitors()
    }

    fn cursor(&self) -> Option<Point> {
        let mut p = POINT { x: 0, y: 0 };
        (unsafe { GetCursorPos(&mut p) } != 0).then_some((p.x as f64, p.y as f64))
    }

    fn move_to(&mut self, p: Point) {
        move_to(p)
    }
    fn button(&mut self, b: Button, down: bool) {
        button(b, down)
    }
    fn key(&mut self, k: Key, down: bool) {
        key(k, down)
    }
    fn wheel(&mut self, x: i32, y: i32) {
        wheel(x, y)
    }
}
