//! Makes the Windows cursor invisible while the Mac is in use.
//!
//! Windows can't hide the cursor of other apps, so the system's images are replaced with an empty
//! one. That affects the whole PC, so there are several ways back: `show`, moving the PC's own
//! mouse, and a guard process in case the program dies suddenly.
use std::{
    os::windows::process::CommandExt,
    process::Command,
    ptr,
    sync::{Mutex, Once},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, POINT},
    System::Threading::{INFINITE, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
    UI::WindowsAndMessaging::*,
};

/// Internal option: starts the guard process.
pub const GUARD: &str = "--cursor-guard";

/// Arrow, text, wait, cross, resize arrows, no, hand, app starting, help...
const IDS: [u32; 17] = [
    32512, 32513, 32514, 32515, 32516, 32631, 32642, 32643, 32644, 32645, 32646, 32648, 32649, 32650, 32651, 32671,
    32672,
];

struct Hidden {
    /// Where the cursor is, once it's still.
    at: Option<(i32, i32)>,
    /// Last time we moved it ourselves.
    moved: Instant,
}

static HIDDEN: Mutex<Option<Hidden>> = Mutex::new(None);

/// Restores the cursors chosen in Windows' settings.
pub fn restore() {
    unsafe { SystemParametersInfoW(SPI_SETCURSORS, 0, ptr::null_mut(), 0) };
}

fn position() -> Option<(i32, i32)> {
    let mut p = POINT { x: 0, y: 0 };
    (unsafe { GetCursorPos(&mut p) } != 0).then_some((p.x, p.y))
}

pub fn hide() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        thread::spawn(watch);
    });
    let mut h = HIDDEN.lock().unwrap();
    if h.replace(Hidden { at: None, moved: Instant::now() }).is_some() {
        return;
    }
    let (and, xor) = ([0xFFu8; 128], [0u8; 128]);
    for id in IDS {
        unsafe {
            // SetSystemCursor takes ownership of the image: each cursor needs its own.
            let c = CreateCursor(ptr::null_mut(), 0, 0, 32, 32, and.as_ptr().cast(), xor.as_ptr().cast());
            if !c.is_null() {
                SetSystemCursor(c, id);
            }
        }
    }
}

pub fn show() {
    if HIDDEN.lock().unwrap().take().is_some() {
        restore();
    }
}

/// We are the ones moving it, for a streamed window: it can stay hidden.
pub fn moved() {
    if let Some(h) = HIDDEN.lock().unwrap().as_mut() {
        *h = Hidden { at: None, moved: Instant::now() };
    }
}

/// If the cursor moves by itself, someone is using the PC's mouse: they must see it.
fn watch() {
    loop {
        thread::sleep(Duration::from_millis(40));
        let mut h = HIDDEN.lock().unwrap();
        let Some(s) = h.as_mut().filter(|s| s.moved.elapsed() > Duration::from_millis(300)) else { continue };
        match (s.at, position()) {
            (None, p) => s.at = p,
            (Some(a), Some(b)) if a != b => {
                *h = None;
                restore();
            }
            _ => {}
        }
    }
}

/// Starts a process that restores the cursors when this one ends, however that happens.
pub fn start_guard() {
    // Leftovers from a sudden shutdown of the computer or of the guard process.
    restore();
    const DETACHED_PROCESS: u32 = 8;
    let r = std::env::current_exe().and_then(|exe| {
        // In another folder, so as not to lock one of the user's.
        let dir = std::env::temp_dir();
        Command::new(exe)
            .args([GUARD, &std::process::id().to_string()])
            .current_dir(dir)
            .creation_flags(DETACHED_PROCESS)
            .spawn()
    });
    if let Err(e) = r {
        crate::log!("Cursor guard not started: {e}");
    }
}

/// Body of the guard process.
pub fn guard(pid: u32) {
    unsafe {
        let p = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if !p.is_null() {
            WaitForSingleObject(p, INFINITE);
            CloseHandle(p);
        }
    }
    restore();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether the system cursor is currently the empty one.
    fn is_blank(id: u32) -> bool {
        unsafe {
            let mut i: ICONINFO = std::mem::zeroed();
            let c = LoadCursorW(ptr::null_mut(), id as usize as *const u16);
            assert!(GetIconInfo(c, &mut i) != 0);
            let mut b = [0u8; 4096];
            use windows_sys::Win32::Graphics::Gdi::{DeleteObject, GetBitmapBits};
            let n = GetBitmapBits(i.hbmMask, b.len() as i32, b.as_mut_ptr().cast()) as usize;
            let colour = !i.hbmColor.is_null();
            DeleteObject(i.hbmMask);
            DeleteObject(i.hbmColor);
            // With no colour, the mask holds AND (all 1) and XOR (all 0).
            !colour && n > 0 && b[..n / 2].iter().all(|b| *b == 0xFF) && b[n / 2..n].iter().all(|b| *b == 0)
        }
    }

    /// Really changes the PC's cursor for a moment. Needs the desktop: it fails over SSH.
    #[test]
    #[ignore]
    fn hidden_and_restored() {
        // If Flingdesk is running, it's already hiding it.
        restore();
        assert!(!is_blank(32512), "visible at first");
        hide();
        assert!(is_blank(32512) && is_blank(32513) && is_blank(32649));
        show();
        assert!(!is_blank(32512) && !is_blank(32513));
        // Left hidden, the restore used by the guard brings it back.
        hide();
        guard(u32::MAX);
        assert!(!is_blank(32512));
        show();
    }
}
