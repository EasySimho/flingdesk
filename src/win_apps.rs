//! Reads what a Windows window is showing and opens what comes from the Mac.
// HWND is an opaque number, not a pointer to read.
#![allow(clippy::not_unsafe_ptr_arg_deref)]
use crate::{
    layout::{Layout, Rect},
    project,
    proto::{Frame, Project},
    reopen::{Content, Target, Win, runs_code},
    win_ui::{class_of, explorer_folder, powershell, title_of, wide},
};
use std::{
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
    ptr,
    thread::sleep,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*,
    System::{
        Com::{COINIT_APARTMENTTHREADED, CoInitializeEx},
        Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW},
    },
    UI::{Shell::ShellExecuteW, WindowsAndMessaging::*},
};

const BROWSERS: &[(&str, &str)] = &[
    ("chrome", "chrome.exe"),
    ("brave", "brave.exe"),
    ("edge", "msedge.exe"),
    ("vivaldi", "vivaldi.exe"),
    ("firefox", "firefox.exe"),
];

fn env(name: &str) -> PathBuf {
    std::env::var_os(name).map(PathBuf::from).unwrap_or_default()
}

fn data_dirs() -> Vec<PathBuf> {
    ["Code", "Cursor"].iter().map(|a| env("APPDATA").join(a)).collect()
}

/// Program the window belongs to, for example "chrome.exe".
fn exe_of(h: HWND) -> String {
    let (mut pid, mut b, mut n) = (0, [0u16; 1024], 1024);
    unsafe {
        GetWindowThreadProcessId(h, &mut pid);
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if p.is_null() {
            return String::new();
        }
        let ok = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, b.as_mut_ptr(), &mut n);
        CloseHandle(p);
        if ok == 0 {
            return String::new();
        }
    }
    let path = PathBuf::from(String::from_utf16_lossy(&b[..n as usize]));
    path.file_name().unwrap_or_default().to_string_lossy().to_ascii_lowercase()
}

pub fn rect_of(h: HWND) -> Rect {
    let mut r: RECT = unsafe { std::mem::zeroed() };
    unsafe { GetWindowRect(h, &mut r) };
    Rect { x: r.left as f64, y: r.top as f64, w: (r.right - r.left) as f64, h: (r.bottom - r.top) as f64 }
}

/// Real window under the point: not the desktop and not the taskbar.
pub fn window_at(x: i32, y: i32) -> Option<HWND> {
    let h = unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) };
    normal(h).then_some(h)
}

pub fn front_window() -> Option<HWND> {
    let h = unsafe { GetForegroundWindow() };
    normal(h).then_some(h)
}

fn normal(h: HWND) -> bool {
    !h.is_null()
        && !matches!(class_of(h).as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "")
}

/// Address bar: the Ctrl+L access key doesn't depend on the language.
const ADDRESS_PS: &str = r#"
[Console]::OutputEncoding = [Text.Encoding]::UTF8
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$A = [Windows.Automation.AutomationElement]
$w = $A::FromHandle([IntPtr][int64]$env:FLINGDESK_FIND)
$c = New-Object Windows.Automation.PropertyCondition($A::ControlTypeProperty, [Windows.Automation.ControlType]::Edit)
$all = @($w.FindAll([Windows.Automation.TreeScope]::Descendants, $c))
$e = @($all | Where-Object { $_.Current.AccessKey -eq 'Ctrl+L' -or $_.Current.AutomationId -eq 'urlbar-input' })
if (-not $e) { $e = @($all | Where-Object { $_.Current.ClassName -like '*Omnibox*' }) }
if ($e) { $e[0].GetCurrentPattern([Windows.Automation.ValuePattern]::Pattern).Current.Value }"#;

/// Document whose name appears in the title: first among the program's arguments, then among recent
/// files.
const DOCUMENT_PS: &str = r#"
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$title = $env:FLINGDESK_TITLE
function Match($p) {
  if (-not $p -or -not (Test-Path -LiteralPath $p -PathType Leaf)) { return $false }
  $n = [IO.Path]::GetFileName($p); $s = [IO.Path]::GetFileNameWithoutExtension($p)
  $parts = @($title -split ' [-\u2013\u2014|] ' | ForEach-Object { $_.Trim().TrimStart('*').Trim() })
  $title.IndexOf($n, [StringComparison]::OrdinalIgnoreCase) -ge 0 -or $parts -contains $s
}
$me = Get-CimInstance Win32_Process -Filter "ProcessId=$env:FLINGDESK_FIND"
# First the window's own process, then the others of the same program.
$all = @($me) + @(Get-CimInstance Win32_Process -Filter "Name='$($me.Name)'" | Where-Object { $_.ProcessId -ne $me.ProcessId })
foreach ($c in $all) {
  $rest = ([string]$c.CommandLine -replace '^\s*("[^"]*"|\S+)\s*', '').Trim()
  # Some programs get the path without quotes, even when it contains spaces.
  $found = @($rest.Trim('"')) + @([regex]::Matches($rest, '"([^"]+)"|(\S+)') | ForEach-Object { $_.Value.Trim('"') })
  # Notepad on Windows 11 puts the path inside a base64 session.
  if ($rest -match '/SESSION:(\S+)') {
    try {
      $b = [Convert]::FromBase64String($Matches[1])
      foreach ($o in 0, 1) { $found += @([regex]::Matches([Text.Encoding]::Unicode.GetString($b, $o, $b.Length - $o), '[A-Za-z]:\\[^\0]+') | ForEach-Object { $_.Value }) }
    } catch {}
  }
  foreach ($p in $found) { if (Match $p) { $p; exit } }
}
$sh = New-Object -ComObject WScript.Shell
# Shortcuts are named after the file: only resolve the ones that may help.
foreach ($l in Get-ChildItem "$env:APPDATA\Microsoft\Windows\Recent\*.lnk" | Sort-Object LastWriteTime -Descending) {
  $s = [IO.Path]::GetFileNameWithoutExtension($l.BaseName)
  if (-not $s -or $title.IndexOf($s, [StringComparison]::OrdinalIgnoreCase) -lt 0) { continue }
  $p = $sh.CreateShortcut($l.FullName).TargetPath
  if (Match $p) { $p; exit }
}"#;

pub fn capture(id: Win) -> Result<Content, String> {
    let h = id as HWND;
    if unsafe { IsWindow(h) } == 0 {
        return Err("The window is gone".into());
    }
    let (title, exe) = (title_of(h), exe_of(h));
    if class_of(h) == "CabinetWClass" {
        return explorer_folder(h).map(Content::Folder).ok_or("This folder has no path to show".into());
    }
    if let Some((name, _)) = BROWSERS.iter().find(|b| b.1 == exe) {
        // The private mode's name is at the end of the title, in Windows' language.
        let end = title.rsplit(" - ").next().unwrap_or("").to_lowercase();
        if ["incognito", "inprivate", "privat"].iter().any(|w| end.contains(w)) {
            return Err("Private windows aren't transferred".into());
        }
        let u = powershell(ADDRESS_PS, &(h as isize).to_string(), "").unwrap_or_default();
        let url = to_url(&u).ok_or("Can't read the page's address")?;
        return Ok(Content::Web { browser: name.to_string(), urls: vec![url] });
    }
    for (app, e) in [("Code", "code.exe"), ("Cursor", "cursor.exe")] {
        if exe == e {
            return project::identify(app, &env("APPDATA").join(app), &title, None)
                .map(Content::Project)
                .ok_or("No recognisable project is open in this editor".into());
        }
    }
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(h, &mut pid) };
    powershell(DOCUMENT_PS, &pid.to_string(), &title)
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .map(Content::Document)
        .ok_or("This app can't reopen on the other side".into())
}

/// Browsers hide "https://" in the address bar.
fn to_url(s: &str) -> Option<String> {
    let s = s.trim();
    if s.starts_with("http://") || s.starts_with("https://") {
        return Some(s.into());
    }
    let host = s.split(['/', '?', '#']).next()?;
    let ok =
        !s.contains(char::is_whitespace) && (host.contains('.') || host.starts_with("localhost")) && !s.contains("://");
    ok.then(|| format!("https://{s}"))
}

pub fn minimize(id: Win) {
    unsafe { ShowWindowAsync(id as HWND, SW_MINIMIZE) };
}

unsafe extern "system" fn collect(h: HWND, out: LPARAM) -> i32 {
    unsafe {
        if IsWindowVisible(h) != 0 && GetWindow(h, GW_OWNER).is_null() && normal(h) && !title_of(h).is_empty() {
            (*(out as *mut Vec<isize>)).push(h as isize);
        }
    }
    1
}

pub fn all_windows() -> Vec<isize> {
    let mut v: Vec<isize> = vec![];
    unsafe { EnumWindows(Some(collect), &raw mut v as LPARAM) };
    v
}

/// Opens with the default program. `false` if there is none.
fn shell_open(what: &str) -> bool {
    let (verb, w) = (wide("open"), wide(what));
    unsafe {
        CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32);
        ShellExecuteW(ptr::null_mut(), verb.as_ptr(), w.as_ptr(), ptr::null(), ptr::null(), SW_SHOWNORMAL) as isize > 32
    }
}

fn app_path(exe: &str) -> Option<PathBuf> {
    let ps = r#"foreach ($r in 'HKCU:', 'HKLM:') { $p = "$r\SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\$env:FLINGDESK_FIND"
      if (Test-Path $p) { (Get-ItemProperty $p).'(default)'.Trim('"'); break } }"#;
    powershell(ps, exe, "").map(PathBuf::from).filter(|p| p.is_file())
}

fn editor(app: &str) -> Option<PathBuf> {
    let (dirs, exe) =
        if app == "Cursor" { (["cursor", "Cursor"], "Cursor.exe") } else { (["Microsoft VS Code"; 2], "Code.exe") };
    let roots = [env("LOCALAPPDATA").join("Programs"), env("ProgramFiles")];
    roots.iter().flat_map(|r| dirs.iter().map(move |d| r.join(d).join(exe))).find(|p| p.is_file())
}

fn spawn(exe: &Path, args: &[String]) -> Result<(), String> {
    Command::new(exe).args(args).spawn().map(|_| ()).map_err(|e| e.to_string())
}

pub fn reveal(file: &Path) {
    let _ = Command::new("explorer.exe").raw_arg(format!("/select,\"{}\"", file.display())).spawn();
}

/// Windows only lets whoever just received input come to the front: a key with no meaning (0xE8,
/// unassigned) is enough, and no program uses it.
pub fn allow_foreground() {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{KEYEVENTF_KEYUP, keybd_event};
    unsafe {
        keybd_event(0xE8, 0, 0, 0);
        keybd_event(0xE8, 0, KEYEVENTF_KEYUP, 0);
        AllowSetForegroundWindow(ASFW_ANY);
    }
}

pub fn open(t: &Target, layout: &Layout, frame: Frame) -> Result<(), String> {
    allow_foreground();
    let before = all_windows();
    match t {
        Target::Web { browser, urls } => match BROWSERS.iter().find(|b| b.0 == browser).and_then(|b| app_path(b.1)) {
            Some(exe) => spawn(&exe, &[&["--new-window".to_string()], &urls[..]].concat())?,
            None if urls.iter().all(|u| shell_open(u)) => {}
            None => return Err("No browser on Windows".into()),
        },
        Target::Document(p) => {
            if runs_code(p) || !shell_open(&p.to_string_lossy()) {
                reveal(p);
            }
        }
        Target::Folder { port, path, .. } => {
            let unc = remote_folder(*port, path)?;
            spawn(Path::new("explorer.exe"), &[unc])?;
        }
        Target::Project(p) => open_project(p)?,
    }
    arrange(&before, layout, frame);
    Ok(())
}

/// Starts the WebClient service, which Windows only turns on when asked. It's the same signal File
/// Explorer uses: no administrator rights needed.
fn wake_webclient() {
    use windows_sys::Win32::System::Diagnostics::Etw::*;
    let id = windows_sys::core::GUID::from_u128(0x22B6D684_FA63_4578_87C9_EFFCBE6643C7);
    unsafe {
        let mut h = 0;
        if EventRegister(&id, None, ptr::null(), &mut h) == 0 {
            let mut e: EVENT_DESCRIPTOR = std::mem::zeroed();
            e.Id = 1;
            e.Level = 4;
            EventWrite(h, &e, 0, ptr::null());
            EventUnregister(h);
        }
    }
}

/// Network path of the folder served on `port`, once reachable.
pub fn remote_folder(port: u16, path: &[String]) -> Result<String, String> {
    let unc = format!(r"\\localhost@{port}\DavWWWRoot\{}", path.join("\\"));
    wake_webclient();
    let end = Instant::now() + Duration::from_secs(12);
    while !Path::new(&unc).is_dir() {
        if Instant::now() > end {
            return Err("Windows can't show the folder (WebClient service)".into());
        }
        sleep(Duration::from_millis(400));
    }
    Ok(unc)
}

fn open_project(p: &Project) -> Result<(), String> {
    let other = if p.app == "Cursor" { "Code" } else { "Cursor" };
    let exe = editor(&p.app).or_else(|| editor(other)).ok_or("Neither VS Code nor Cursor is on Windows")?;
    let dir = project::find(p, &data_dirs(), &env("USERPROFILE"))
        .ok_or(format!("Project {} not found on Windows", p.name))?;
    let mut args = vec![dir.to_string_lossy().into_owned()];
    if let Some(f) = p.file.as_ref().map(|f| f.iter().fold(dir.clone(), |a, b| a.join(b))) {
        let inside = f.canonicalize().ok().zip(dir.canonicalize().ok()).is_some_and(|(f, d)| f.starts_with(d));
        if inside && f.is_file() {
            args.push(f.to_string_lossy().into_owned());
        }
    }
    spawn(&exe, &args)
}

/// When the new window appears, gives it the position and size of the original one.
fn arrange(before: &[isize], layout: &Layout, f: Frame) {
    let end = Instant::now() + Duration::from_secs(6);
    while Instant::now() < end {
        sleep(Duration::from_millis(150));
        let Some(h) = all_windows().into_iter().find(|h| !before.contains(h)) else { continue };
        let Some(d) = layout.0.first() else { return };
        // Some apps resize themselves right after opening.
        sleep(Duration::from_millis(300));
        let h = h as HWND;
        let (x, y) = ((d.x + f.x * d.w) as i32, (d.y + f.y * d.h) as i32);
        unsafe {
            if IsZoomed(h) != 0 {
                ShowWindow(h, SW_RESTORE);
            }
            SetWindowPos(
                h,
                ptr::null_mut(),
                x,
                y,
                (f.w * d.w) as i32,
                (f.h * d.h) as i32,
                SWP_NOZORDER | SWP_ASYNCWINDOWPOS,
            );
            if GetForegroundWindow() != h {
                allow_foreground();
                SetForegroundWindow(h);
            }
        }
        return;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        assert_eq!(to_url("example.com/a?b=1").as_deref(), Some("https://example.com/a?b=1"));
        assert_eq!(to_url("http://x.it").as_deref(), Some("http://x.it"));
        assert_eq!(to_url("search something.it"), None);
        assert_eq!(to_url("chrome://settings"), None);
        assert!(app_path("chrome.exe").is_some() || app_path("msedge.exe").is_some());
    }
}
