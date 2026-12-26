//! Reads what a Mac window is showing and opens what comes from Windows.
use crate::{
    layout::{Point, Rect},
    mac_ui::folder_script,
    project,
    proto::Frame,
    reopen::{Content, Target, Win, runs_code},
};
use objc2::rc::autoreleasepool;
use objc2_app_kit::{NSRunningApplication, NSWorkspace};
use objc2_foundation::NSString;
use std::{
    ffi::c_void,
    path::{Path, PathBuf},
    process::Command,
    ptr,
    thread::sleep,
    time::{Duration, Instant},
};

type Ref = *const c_void;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn CGWindowListCopyWindowInfo(option: u32, relative: u32) -> Ref;
    fn CGRectMakeWithDictionaryRepresentation(d: Ref, r: *mut [f64; 4]) -> bool;
    fn CFArrayGetCount(a: Ref) -> isize;
    fn CFArrayGetValueAtIndex(a: Ref, i: isize) -> Ref;
    fn CFDictionaryGetValue(d: Ref, k: Ref) -> Ref;
    fn CFNumberGetValue(n: Ref, kind: isize, out: *mut c_void) -> bool;
    fn CFRelease(r: Ref);
    fn CFRetain(r: Ref) -> Ref;
    fn CFEqual(a: Ref, b: Ref) -> bool;
    fn CFGetTypeID(r: Ref) -> usize;
    fn CFStringGetTypeID() -> usize;
    static kCGWindowNumber: Ref;
    static kCGWindowOwnerPID: Ref;
    static kCGWindowLayer: Ref;
    static kCGWindowBounds: Ref;
    static kCFBooleanTrue: Ref;
    fn AXUIElementCreateApplication(pid: i32) -> Ref;
    fn AXUIElementCopyAttributeValue(e: Ref, name: Ref, out: *mut Ref) -> i32;
    fn AXUIElementSetAttributeValue(e: Ref, name: Ref, value: Ref) -> i32;
    fn AXUIElementSetMessagingTimeout(e: Ref, seconds: f32) -> i32;
    fn AXUIElementPerformAction(e: Ref, name: Ref) -> i32;
    // Private, but the only way to find a window from its number.
    fn _AXUIElementGetWindow(e: Ref, id: *mut u32) -> i32;
    fn AXValueCreate(kind: u32, value: *const c_void) -> Ref;
}

/// Owned reference: releases itself.
struct Owned(Ref);
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WinInfo {
    pub id: Win,
    pub pid: i32,
    pub rect: Rect,
}

/// Normal visible windows, front to back.
fn windows() -> Vec<WinInfo> {
    unsafe {
        let list = CGWindowListCopyWindowInfo(1 | 16, 0);
        if list.is_null() {
            return vec![];
        }
        let list = Owned(list);
        let num = |d, k| {
            let (n, mut v) = (CFDictionaryGetValue(d, k), 0i64);
            (!n.is_null() && CFNumberGetValue(n, 4, (&raw mut v).cast())).then_some(v)
        };
        (0..CFArrayGetCount(list.0))
            .filter_map(|i| {
                let d = CFArrayGetValueAtIndex(list.0, i);
                if num(d, kCGWindowLayer)? != 0 {
                    return None;
                }
                let mut r = [0.0; 4];
                let b = CFDictionaryGetValue(d, kCGWindowBounds);
                if b.is_null() || !CGRectMakeWithDictionaryRepresentation(b, &mut r) {
                    return None;
                }
                let rect = Rect { x: r[0], y: r[1], w: r[2], h: r[3] };
                Some(WinInfo { id: num(d, kCGWindowNumber)? as Win, pid: num(d, kCGWindowOwnerPID)? as i32, rect })
            })
            .collect()
    }
}

pub fn window_at(p: Point) -> Option<WinInfo> {
    windows().into_iter().find(|w| w.rect.contains(p))
}

pub fn window(id: Win) -> Option<WinInfo> {
    windows().into_iter().find(|w| w.id == id)
}

/// Main window of the front app.
pub fn front_window() -> Option<WinInfo> {
    let pid = front_pid()?;
    windows().into_iter().find(|w| w.pid == pid && w.rect.w > 100.0 && w.rect.h > 100.0)
}

fn front_pid() -> Option<i32> {
    autoreleasepool(|_| Some(NSWorkspace::sharedWorkspace().frontmostApplication()?.processIdentifier()))
}

fn ax_get(e: Ref, name: &str) -> Option<Owned> {
    let mut out = ptr::null();
    let name = NSString::from_str(name);
    let r = unsafe { AXUIElementCopyAttributeValue(e, (&raw const *name).cast(), &mut out) };
    // Not then_some: it would build the object anyway, and releasing a null reference crashes the
    // program.
    (r == 0 && !out.is_null()).then(|| Owned(out))
}

fn ax_string(e: Ref, name: &str) -> Option<String> {
    let v = ax_get(e, name)?;
    unsafe { (CFGetTypeID(v.0) == CFStringGetTypeID()).then(|| (*v.0.cast::<NSString>()).to_string()) }
}

fn ax_set(e: Ref, name: &str, value: Ref) {
    let name = NSString::from_str(name);
    unsafe { AXUIElementSetAttributeValue(e, (&raw const *name).cast(), value) };
}

/// An app's active window, through Accessibility.
fn ax_window(pid: i32) -> Option<Owned> {
    let app = Owned(unsafe { AXUIElementCreateApplication(pid) });
    unsafe { AXUIElementSetMessagingTimeout(app.0, 1.0) };
    ax_get(app.0, "AXFocusedWindow").or_else(|| ax_get(app.0, "AXMainWindow"))
}

/// This exact window or, failing that, the active one of the same app.
fn ax_by_id(id: Win) -> Option<Owned> {
    let pid = window(id)?.pid;
    let app = Owned(unsafe { AXUIElementCreateApplication(pid) });
    unsafe { AXUIElementSetMessagingTimeout(app.0, 1.0) };
    if let Some(list) = ax_get(app.0, "AXWindows") {
        for i in 0..unsafe { CFArrayGetCount(list.0) } {
            let (w, mut n) = (unsafe { CFArrayGetValueAtIndex(list.0, i) }, 0);
            if unsafe { _AXUIElementGetWindow(w, &mut n) } == 0 && n as Win == id {
                return Some(Owned(unsafe { CFRetain(w) }));
            }
        }
    }
    ax_window(pid)
}

pub fn title(id: Win) -> String {
    ax_by_id(id).and_then(|w| ax_string(w.0, "AXTitle")).filter(|t| !t.is_empty()).unwrap_or("Window".into())
}

pub fn raise(id: Win) {
    let Some(i) = window(id) else { return };
    let app = Owned(unsafe { AXUIElementCreateApplication(i.pid) });
    unsafe { AXUIElementSetMessagingTimeout(app.0, 1.0) };
    if let Some(w) = ax_by_id(id) {
        ax_set(w.0, "AXMain", unsafe { kCFBooleanTrue });
        unsafe { AXUIElementPerformAction(w.0, (&raw const *NSString::from_str("AXRaise")).cast()) };
    }
    ax_set(app.0, "AXFrontmost", unsafe { kCFBooleanTrue });
}

pub fn resize(id: Win, w: f64, h: f64) {
    if let Some(e) = ax_by_id(id) {
        let size = [w, h];
        let v = Owned(unsafe { AXValueCreate(2, size.as_ptr().cast()) });
        ax_set(e.0, "AXSize", v.0);
    }
}

pub fn minimize(id: Win) {
    if let Some(w) = ax_by_id(id) {
        ax_set(w.0, "AXMinimized", unsafe { kCFBooleanTrue });
    }
}

fn js(script: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new("/usr/bin/osascript")
        .args(["-l", "JavaScript", "-e", script])
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        crate::log!("{}", String::from_utf8_lossy(&out.stderr).trim());
        return Err("The Mac won't let Flingdesk read this window: allow it in Privacy > Automation".into());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end_matches('\n').to_string())
}

const BROWSERS: &[(&str, &str)] = &[
    ("chrome", "com.google.Chrome"),
    ("brave", "com.brave.Browser"),
    ("edge", "com.microsoft.edgemac"),
    ("vivaldi", "com.vivaldi.Vivaldi"),
];
const EDITORS: &[(&str, &str)] = &[("Code", "com.microsoft.VSCode"), ("Cursor", "com.todesktop.230313mzl4w4u92")];

/// Addresses in the front window, starting from the active tab.
const CHROMIUM_JS: &str = r#"
function run(argv) {
  const w = Application(argv[0]).windows[0];
  if (w.mode() !== 'normal') return 'privata';
  const u = w.tabs.url(), i = w.activeTabIndex() - 1;
  return [u[i]].concat(u.filter((_, n) => n !== i)).join('\n');
}"#;
const SAFARI_JS: &str = r#"
function run() {
  const w = Application('com.apple.Safari').windows[0];
  const u = w.tabs.url(), i = w.currentTab.index() - 1;
  return [u[i]].concat(u.filter((_, n) => n !== i)).filter(x => x).join('\n');
}"#;

fn data_dir(app: &str) -> PathBuf {
    home().join("Library/Application Support").join(app)
}
fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

pub fn capture(id: Win) -> Result<Content, String> {
    let w = window(id).ok_or("The window is gone")?;
    let bundle = autoreleasepool(|_| {
        let app = NSRunningApplication::runningApplicationWithProcessIdentifier(w.pid)?;
        Some(app.bundleIdentifier()?.to_string())
    })
    .unwrap_or_default();
    if bundle == "com.apple.finder" {
        return Ok(Content::Folder(folder_script(id).ok_or("Can't read the Finder folder")?));
    }
    let browser = BROWSERS.iter().find(|b| b.1 == bundle).map(|b| b.0);
    if browser.is_some() || bundle == "com.apple.Safari" {
        let u = if browser.is_some() { js(CHROMIUM_JS, &[&bundle])? } else { js(SAFARI_JS, &[])? };
        if u == "private" {
            return Err("Private windows aren't transferred".into());
        }
        return Ok(Content::Web {
            browser: browser.unwrap_or("safari").into(),
            urls: u.lines().map(String::from).collect(),
        });
    }
    let ax = ax_window(w.pid).ok_or("This window can't be read")?;
    let file = ax_string(ax.0, "AXDocument").and_then(|u| project::from_uri(&u)).filter(|p| p.exists());
    if let Some((app, _)) = EDITORS.iter().find(|e| e.1 == bundle) {
        let title = ax_string(ax.0, "AXTitle").unwrap_or_default();
        return project::identify(app, &data_dir(app), &title, file.as_deref())
            .map(Content::Project)
            .ok_or("No recognisable project is open in this editor".into());
    }
    file.map(Content::Document).ok_or("This app can't reopen on the other side".into())
}

fn installed(bundle: &str) -> Option<PathBuf> {
    autoreleasepool(|_| {
        let u = NSWorkspace::sharedWorkspace().URLForApplicationWithBundleIdentifier(&NSString::from_str(bundle))?;
        Some(PathBuf::from(u.path()?.to_string()))
    })
}

fn open_cmd(args: &[&str]) -> Result<(), String> {
    let out = Command::new("/usr/bin/open").args(args).output().map_err(|e| e.to_string())?;
    if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_string()) }
}

pub fn open(t: &Target, frame: Frame) -> Result<(), String> {
    let before = front_pid().map(|p| (p, ax_window(p)));
    match t {
        Target::Web { browser, urls } => {
            let urls: Vec<&str> = urls.iter().map(String::as_str).collect();
            match BROWSERS.iter().find(|b| b.0 == browser).filter(|b| installed(b.1).is_some()) {
                Some((_, b)) => open_cmd(&[&["-nb", b, "--args", "--new-window"], &urls[..]].concat())?,
                None => open_cmd(&urls)?,
            }
        }
        Target::Document(p) => {
            let s = p.to_string_lossy();
            if runs_code(p) || open_cmd(&[&s]).is_err() {
                open_cmd(&["-R", &s])?;
            }
        }
        Target::Folder { port, path, name } => open_cmd(&[&mount(*port, path, name)?.to_string_lossy()])?,
        Target::Project(p) => {
            let datas: Vec<_> = EDITORS.iter().map(|e| data_dir(e.0)).collect();
            let dir = project::find(p, &datas, &home()).ok_or(format!("Project {} not found on the Mac", p.name))?;
            // The same editor, or the other one if it's missing.
            let mut eds: Vec<_> = EDITORS.iter().collect();
            eds.sort_by_key(|e| e.0 != p.app);
            let app = eds.into_iter().find_map(|e| installed(e.1)).ok_or("Neither VS Code nor Cursor is on the Mac")?;
            let mut c = vec![dir.to_string_lossy().into_owned()];
            c.extend(project_file(&dir, p).map(|f| f.to_string_lossy().into_owned()));
            let c: Vec<&str> = c.iter().map(String::as_str).collect();
            open_cmd(&[&["-a", &app.to_string_lossy()], &c[..]].concat())?;
        }
    }
    arrange(before, frame);
    Ok(())
}

/// File open in the project, if it exists here too and stays inside the folder.
pub fn project_file(dir: &Path, p: &crate::proto::Project) -> Option<PathBuf> {
    let f = p.file.as_ref()?.iter().fold(dir.to_path_buf(), |a, b| a.join(b)).canonicalize().ok()?;
    (f.is_file() && f.starts_with(dir.canonicalize().ok()?)).then_some(f)
}

/// When the new window appears, gives it the position and size of the original one.
fn arrange(before: Option<(i32, Option<Owned>)>, f: Frame) {
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        sleep(Duration::from_millis(200));
        let Some(pid) = front_pid() else { continue };
        let Some(w) = ax_window(pid) else { continue };
        let same = before
            .as_ref()
            .is_some_and(|(p, old)| *p == pid && old.as_ref().is_none_or(|o| unsafe { CFEqual(o.0, w.0) }));
        if same {
            continue;
        }
        let d = crate::mac::main_display();
        let pos = [d.x + f.x * d.w, d.y + f.y * d.h];
        let size = [f.w * d.w, f.h * d.h];
        unsafe {
            let (p, s) = (Owned(AXValueCreate(1, pos.as_ptr().cast())), Owned(AXValueCreate(2, size.as_ptr().cast())));
            ax_set(w.0, "AXPosition", p.0);
            ax_set(w.0, "AXSize", s.0);
        }
        return;
    }
}

fn mounts() -> PathBuf {
    data_dir("Flingdesk").join("folders")
}

/// Unmounts folders left by a previous run: their server is gone.
pub fn unmount_old() {
    for a in std::fs::read_dir(mounts()).into_iter().flatten().flatten() {
        for b in std::fs::read_dir(a.path()).into_iter().flatten().flatten() {
            let _ = Command::new("/sbin/umount").arg("-f").arg(b.path()).output();
            // Never remove_dir_all: if unmounting failed, there would be real files inside.
            let _ = std::fs::remove_dir(b.path());
        }
        let _ = std::fs::remove_dir(a.path());
    }
}

pub fn mount(port: u16, path: &[String], name: &str) -> Result<PathBuf, String> {
    let name: String = name.chars().map(|c| if c == '/' || c == ':' || c.is_control() { '_' } else { c }).collect();
    let name = if name.trim_matches('.').is_empty() { "Folder".to_string() } else { name };
    let dir = mounts().join(path.last().map_or("0", String::as_str)).join(&name);
    let is_mounted = || {
        use std::os::unix::fs::MetadataExt;
        let dev = |p: &Path| std::fs::metadata(p).ok().map(|m| m.dev());
        dev(&dir).is_some() && dev(&dir) != dir.parent().and_then(dev)
    };
    if is_mounted() {
        return Ok(dir);
    }
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let url = format!("http://127.0.0.1:{port}/{}/", path.join("/"));
    let out = Command::new("/sbin/mount_webdav")
        .args(["-S", "-o", "rdonly,nobrowse", "-v", &name, &url])
        .arg(&dir)
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() { Ok(dir) } else { Err(format!("Folder not connected ({})", out.status)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A missing attribute is normal: it must not crash the program.
    #[test]
    fn missing_attribute() {
        let app = Owned(unsafe { AXUIElementCreateApplication(std::process::id() as i32) });
        assert!(ax_get(app.0, "AXMissing").is_none());
    }
}
