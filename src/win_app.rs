//! The Windows app the user sees: icon next to the clock, its menu, the pairing dialog, and
//! installing or removing Flingdesk for the current user.
use crate::{
    app::{self, Status},
    bulk::Bulk,
    client::Client,
    clip, config, log, net, pair,
    proto::{Channel, Msg, PORT, VERSION},
    video::{self, Video},
    win::WinInjector,
    win_audio::WinAudio,
    win_cursor,
    win_ui::{WinDesk, wide},
    win_video::WinScreen,
};
use std::{
    cell::Cell,
    io,
    net::{SocketAddr, ToSocketAddrs},
    path::{Path, PathBuf},
    process::Command,
    ptr::{null, null_mut},
    sync::{
        Arc, Mutex,
        atomic::{AtomicIsize, AtomicU32, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, IPersistFile},
        UI::Shell::IShellLinkW,
    },
    core::{HSTRING, Interface},
};
use windows_sys::Win32::{
    Foundation::*,
    System::{Console::*, LibraryLoader::*, Registry::*, Threading::*},
    UI::{Controls::*, HiDpi::*, Shell::*, WindowsAndMessaging::*},
};

const CLASS: &str = "FlingdeskTray";
const TRAY: u32 = WM_APP + 1;
/// Something changed: update the icon's tip and, if there is a question, show it.
const REFRESH: u32 = WM_APP + 2;
/// Another Flingdesk was opened: show the window instead of starting twice.
const OPEN: u32 = WM_APP + 3;
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Flingdesk";

static WINDOW: AtomicIsize = AtomicIsize::new(0);
static TASKBAR: AtomicU32 = AtomicU32::new(0);

mod menu {
    pub const SETUP: usize = 1;
    pub const PAIR: usize = 2;
    pub const LOGIN: usize = 3;
    pub const LOG: usize = 4;
    pub const SITE: usize = 5;
    pub const QUIT: usize = 6;
    pub const INSTALL: usize = 7;
}

// --- Installation ---

fn env(name: &str) -> PathBuf {
    std::env::var_os(name).unwrap_or_default().into()
}
fn home() -> PathBuf {
    env("LOCALAPPDATA").join(r"Programs\Flingdesk")
}
fn installed_exe() -> PathBuf {
    home().join("Flingdesk.exe")
}
fn shortcut() -> PathBuf {
    env("APPDATA").join(r"Microsoft\Windows\Start Menu\Programs\Flingdesk.lnk")
}
fn is_installed() -> bool {
    let same = |a: PathBuf, b: PathBuf| a.canonicalize().ok().is_some_and(|a| b.canonicalize().is_ok_and(|b| a == b));
    std::env::current_exe().is_ok_and(|e| same(e, installed_exe()))
}

fn set_value(key: &str, name: &str, v: &str) -> io::Result<()> {
    let (k, n, v) = (wide(key), wide(name), wide(v));
    let r = unsafe {
        RegSetKeyValueW(HKEY_CURRENT_USER, k.as_ptr(), n.as_ptr(), REG_SZ, v.as_ptr().cast(), v.len() as u32 * 2)
    };
    if r == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(r as i32)) }
}

fn login() -> bool {
    let (k, n) = (wide(RUN_KEY), wide("Flingdesk"));
    unsafe {
        RegGetValueW(HKEY_CURRENT_USER, k.as_ptr(), n.as_ptr(), RRF_RT_REG_SZ, null_mut(), null_mut(), null_mut()) == 0
    }
}

fn set_login(on: bool) {
    if on {
        if let Ok(e) = std::env::current_exe()
            && let Err(e) = set_value(RUN_KEY, "Flingdesk", &format!("\"{}\"", e.display()))
        {
            log!("Can't start with Windows: {e}");
        }
    } else {
        let (k, n) = (wide(RUN_KEY), wide("Flingdesk"));
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, k.as_ptr(), n.as_ptr()) };
    }
}

/// Asks the Flingdesk that is already open to quit, and waits for it.
fn quit_running() {
    let class = wide(CLASS);
    for _ in 0..50 {
        let h = unsafe { FindWindowW(class.as_ptr(), null()) };
        if h.is_null() {
            return;
        }
        unsafe { PostMessageW(h, WM_CLOSE, 0, 0) };
        thread::sleep(Duration::from_millis(100));
    }
}

/// Copies the program into the user's folder: no administrator rights needed.
fn install() -> io::Result<()> {
    quit_running();
    std::fs::create_dir_all(home())?;
    let (exe, new) = (installed_exe(), home().join("new.exe"));
    std::fs::copy(std::env::current_exe()?, &new)?;
    // The previous version may take a moment to let go of its file.
    let mut last = Ok(());
    for _ in 0..30 {
        last = std::fs::rename(&new, &exe);
        if last.is_ok() {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    last?;
    create_shortcut(&exe).map_err(io::Error::other)?;
    let quoted = format!("\"{}\"", exe.display());
    set_value(RUN_KEY, "Flingdesk", &quoted)?;
    for (n, v) in [
        ("DisplayName", "Flingdesk"),
        ("DisplayVersion", env!("CARGO_PKG_VERSION")),
        ("Publisher", "Flingdesk"),
        ("DisplayIcon", &exe.display().to_string()),
        ("URLInfoAbout", env!("CARGO_PKG_REPOSITORY")),
        ("UninstallString", &format!("{quoted} --uninstall")),
    ] {
        set_value(UNINSTALL_KEY, n, v)?;
    }
    Command::new(exe).spawn().map(drop)
}

fn create_shortcut(exe: &Path) -> windows::core::Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let l: IShellLinkW = CoCreateInstance(&windows::Win32::UI::Shell::ShellLink, None, CLSCTX_INPROC_SERVER)?;
        l.SetPath(&HSTRING::from(exe))?;
        l.SetDescription(&HSTRING::from("Your Mac's mouse and keyboard on this PC"))?;
        l.cast::<IPersistFile>()?.Save(&HSTRING::from(shortcut().as_path()), true)
    }
}

/// Removes everything `install` added, plus settings. Received documents stay.
fn uninstall() {
    quit_running();
    set_login(false);
    let _ = std::fs::remove_file(shortcut());
    let k = wide(UNINSTALL_KEY);
    unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, k.as_ptr()) };
    if let Some(d) = config::path().ok().as_deref().and_then(Path::parent) {
        let _ = std::fs::remove_dir_all(d);
    }
    if is_installed() {
        use std::os::windows::process::CommandExt;
        // A running program can't delete itself: the system does it a moment later.
        let _ = Command::new("cmd.exe")
            .raw_arg(format!(r#"/c ping -n 3 127.0.0.1 >nul & rmdir /s /q "{}""#, home().display()))
            .current_dir(env("SystemRoot"))
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
}

/// Uses of the program other than sharing the mouse. `true` if there is nothing more to do.
pub fn special(args: &[String]) -> bool {
    match args.first().map(String::as_str) {
        Some(win_cursor::GUARD) => {
            win_cursor::guard(args.get(1).and_then(|p| p.parse().ok()).unwrap_or(0));
            return true;
        }
        Some("--uninstall") => {
            if args.get(1).is_some_and(|a| a == "--quiet")
                || Page::new("Remove Flingdesk from this PC?", "Files you received stay where they are.")
                    .button(IDYES, "Remove")
                    .button(IDNO, "Keep It")
                    .show()
                    .0
                    == IDYES
            {
                uninstall();
            }
            return true;
        }
        Some("--install") => {
            if let Err(e) = install() {
                alert("Flingdesk wasn't installed", &e.to_string());
            }
            return true;
        }
        _ => {}
    }
    // Answers in the console it was started from, if any.
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    false
}

// --- Dialogs ---

/// Page of a system dialog. Texts must live as long as the dialog shows them.
struct Page {
    title: Vec<u16>,
    text: Vec<u16>,
    buttons: Vec<(i32, Vec<u16>)>,
    check: Option<(Vec<u16>, bool)>,
    busy: bool,
    links: bool,
    /// Button that Enter presses: never a yes the user hasn't read.
    default: i32,
}

impl Page {
    fn new(title: &str, text: &str) -> Page {
        Page {
            title: wide(title),
            text: wide(text),
            buttons: vec![],
            check: None,
            busy: false,
            links: false,
            default: 0,
        }
    }
    fn button(mut self, id: i32, text: &str) -> Page {
        self.buttons.push((id, wide(text)));
        self
    }
    fn check(mut self, text: &str, on: bool) -> Page {
        self.check = Some((wide(text), on));
        self
    }
    fn busy(mut self) -> Page {
        self.busy = true;
        self
    }
    fn default(mut self, id: i32) -> Page {
        self.default = id;
        self
    }
    fn links(mut self) -> Page {
        self.links = true;
        self
    }

    /// Calls `f` with the description Windows wants, valid only during the call.
    fn with<R>(&self, callback: PFTASKDIALOGCALLBACK, f: impl FnOnce(&TASKDIALOGCONFIG) -> R) -> R {
        let name = wide("Flingdesk");
        let buttons: Vec<_> = self
            .buttons
            .iter()
            .map(|(id, t)| TASKDIALOG_BUTTON { nButtonID: *id, pszButtonText: t.as_ptr() })
            .collect();
        let flags = TDF_ALLOW_DIALOG_CANCELLATION | TDF_CALLBACK_TIMER | TDF_USE_HICON_MAIN | TDF_CAN_BE_MINIMIZED;
        let mut c = TASKDIALOGCONFIG {
            cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
            dwFlags: flags
                | if self.busy { TDF_SHOW_MARQUEE_PROGRESS_BAR } else { 0 }
                | if self.links { TDF_USE_COMMAND_LINKS } else { 0 }
                | if self.check.as_ref().is_some_and(|c| c.1) { TDF_VERIFICATION_FLAG_CHECKED } else { 0 },
            pszWindowTitle: name.as_ptr(),
            pszMainInstruction: self.title.as_ptr(),
            pszContent: self.text.as_ptr(),
            cButtons: buttons.len() as u32,
            pButtons: buttons.as_ptr(),
            nDefaultButton: self.default,
            pszVerificationText: self.check.as_ref().map_or(null(), |c| c.0.as_ptr()),
            pfCallback: callback,
            ..Default::default()
        };
        c.Anonymous1.hMainIcon = icon(48);
        f(&c)
    }

    /// Shows the page by itself: button pressed and state of the check box.
    fn show(self) -> (i32, bool) {
        let (mut b, mut on) = (0, 0);
        self.with(Some(plain), |c| unsafe { TaskDialogIndirect(c, &mut b, null_mut(), &mut on) });
        (b, on != 0)
    }
}

unsafe extern "system" fn plain(h: HWND, msg: u32, _: WPARAM, _: LPARAM, _: isize) -> i32 {
    if msg == TDN_CREATED as u32 {
        unsafe { SetForegroundWindow(h) };
    }
    0
}

pub fn alert(title: &str, text: &str) {
    Page::new(title, text).button(IDOK, "OK").show();
}

/// What the setup dialog is showing.
#[derive(Clone, PartialEq)]
enum Step {
    Look,
    Ask(String, String),
    /// Answered here, not yet on the Mac.
    Wait,
    Done(String),
}

thread_local! {
    static DIALOG: Cell<HWND> = const { Cell::new(null_mut()) };
    static STEP: std::cell::RefCell<Step> = const { std::cell::RefCell::new(Step::Look) };
}

fn step() -> Step {
    let c = app::config();
    if let Some((digits, peer)) = app::question() {
        Step::Ask(digits, peer)
    } else if c.key().is_some() && !app::pairing() {
        Step::Done(c.peer)
    } else if STEP.with_borrow(|s| *s == Step::Wait) && ASKED.lock().unwrap().is_some() {
        Step::Wait
    } else {
        Step::Look
    }
}

/// A pairing is in progress, from the question to its end.
static ASKED: Mutex<Option<()>> = Mutex::new(None);

fn page(s: &Step) -> Page {
    match s {
        Step::Look => Page::new(
            "Looking for your Mac…",
            "Open Flingdesk on your Mac, on the same network as this PC. The two find each other by themselves.",
        )
        .busy()
        .button(IDCANCEL, "Hide"),
        Step::Ask(digits, peer) => Page::new(
            digits,
            &format!("Does {peer} show this same number?\n\nIf it does, confirm here and on the Mac."),
        )
        .button(IDYES, "They Match")
        .button(IDNO, "They Don't")
        .default(IDNO),
        Step::Wait => {
            Page::new("Now confirm on your Mac", "Press They Match there too.").busy().button(IDCANCEL, "Hide")
        }
        Step::Done(peer) => Page::new(
            "Your Mac and this PC are now one desk",
            &format!(
                "Paired with {}.\n\nPush the pointer past the edge of the Mac's screen and it comes out here. \
                 Flingdesk stays next to the clock, maybe under the arrow.",
                if peer.is_empty() { "your Mac" } else { peer }
            ),
        )
        .check("Start Flingdesk with Windows", login())
        .button(IDOK, "Done"),
    }
}

unsafe extern "system" fn on_dialog(h: HWND, msg: u32, w: WPARAM, _: LPARAM, _: isize) -> i32 {
    match msg as i32 {
        TDN_CREATED => {
            DIALOG.set(h);
            unsafe { SetForegroundWindow(h) };
            animate(h);
        }
        TDN_NAVIGATED => animate(h),
        TDN_DESTROYED => DIALOG.set(null_mut()),
        TDN_VERIFICATION_CLICKED => set_login(w != 0),
        TDN_BUTTON_CLICKED if w as i32 == IDYES || w as i32 == IDNO => {
            STEP.set(if w as i32 == IDYES { Step::Wait } else { Step::Look });
            app::answer(w as i32 == IDYES);
            turn(h);
            return S_FALSE;
        }
        _ => {}
    }
    // The page follows what happens elsewhere.
    if msg == TDN_TIMER as u32 && STEP.with_borrow(|s| *s != step()) {
        STEP.set(step());
        turn(h);
    }
    0
}

fn turn(h: HWND) {
    let p = STEP.with_borrow(page);
    p.with(Some(on_dialog), |c| unsafe { SendMessageW(h, TDM_NAVIGATE_PAGE as u32, 0, &raw const *c as LPARAM) });
    unsafe { SetForegroundWindow(h) };
}

fn animate(h: HWND) {
    unsafe { SendMessageW(h, TDM_SET_PROGRESS_BAR_MARQUEE as u32, 1, 0) };
}

/// Pairing and first steps, in a single window that moves on by itself.
fn show_setup() {
    let h = DIALOG.get();
    if !h.is_null() {
        unsafe {
            ShowWindow(h, SW_RESTORE);
            SetForegroundWindow(h);
        }
        return;
    }
    if app::config().key().is_none() {
        app::set_pairing(true);
    }
    STEP.set(step());
    let p = STEP.with_borrow(page);
    p.with(Some(on_dialog), |c| unsafe { TaskDialogIndirect(c, null_mut(), null_mut(), null_mut()) });
    DIALOG.set(null_mut());
    // Closed on a question: it's a no, and it isn't asked again until the window is reopened.
    if app::question().is_some() {
        app::set_pairing(false);
        app::answer(false);
    }
}

// --- Icon next to the clock ---

fn icon(size: i32) -> HICON {
    unsafe {
        let px = size * GetDpiForSystem() as i32 / 96;
        LoadImageW(GetModuleHandleW(null()), 1 as _, IMAGE_ICON, px, px, LR_SHARED)
    }
}

fn status_text() -> String {
    let c = app::config();
    let peer = if c.peer.is_empty() { "your Mac" } else { &c.peer };
    match app::status() {
        Status::Connected => format!("Connected to {peer}"),
        Status::Problem(p) => p,
        Status::Waiting if c.key().is_none() => "Not paired yet".into(),
        Status::Waiting => format!("Looking for {peer}"),
    }
}

fn tray(h: HWND, action: NOTIFY_ICON_MESSAGE) {
    let mut n = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: h,
        uID: 1,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: TRAY,
        hIcon: icon(16),
        ..Default::default()
    };
    let tip: Vec<u16> = format!("Flingdesk: {}", status_text()).encode_utf16().take(127).collect();
    n.szTip[..tip.len()].copy_from_slice(&tip);
    unsafe { Shell_NotifyIconW(action, &n) };
}

fn show_menu(h: HWND) {
    unsafe {
        let m = CreatePopupMenu();
        let add = |id: usize, text: &str, flags: u32| {
            AppendMenuW(m, flags | MF_STRING, id, wide(&text.replace('&', "&&")).as_ptr());
        };
        let line = || AppendMenuW(m, MF_SEPARATOR, 0, null());
        add(0, &status_text(), MF_GRAYED);
        line();
        add(menu::SETUP, "Setup…", 0);
        add(menu::PAIR, "Pair another Mac…", 0);
        if !is_installed() {
            add(menu::INSTALL, "Install on this PC", 0);
        }
        add(menu::LOGIN, "Start with Windows", if login() { MF_CHECKED } else { 0 });
        line();
        add(menu::SITE, "Flingdesk on GitHub", 0);
        add(menu::LOG, "Show log", 0);
        line();
        add(menu::QUIT, "Quit Flingdesk", 0);
        let mut p = POINT::default();
        GetCursorPos(&mut p);
        // Without this the menu wouldn't close when clicking elsewhere.
        SetForegroundWindow(h);
        let id = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, 0, h, null());
        DestroyMenu(m);
        let open = |what: &str| {
            let (verb, what) = (wide("open"), wide(what));
            ShellExecuteW(h, verb.as_ptr(), what.as_ptr(), null(), null(), SW_SHOWNORMAL);
        };
        match id as usize {
            menu::SETUP => show_setup(),
            menu::PAIR => {
                app::set_pairing(true);
                show_setup();
            }
            menu::LOGIN => set_login(!login()),
            // The new process asks this one to quit, then starts the installed copy.
            menu::INSTALL => {
                if let Ok(e) = std::env::current_exe() {
                    let _ = Command::new(e).arg("--install").spawn();
                }
            }
            menu::LOG => open(&config::log().unwrap_or_default().display().to_string()),
            menu::SITE => open(env!("CARGO_PKG_REPOSITORY")),
            menu::QUIT => drop(DestroyWindow(h)),
            _ => {}
        }
    }
}

unsafe extern "system" fn on_message(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        TRAY if l as u32 == WM_RBUTTONUP || l as u32 == WM_LBUTTONUP => show_menu(h),
        REFRESH => {
            tray(h, NIM_MODIFY);
            if app::question().is_some() && DIALOG.get().is_null() {
                show_setup();
            }
        }
        OPEN => show_setup(),
        WM_CLOSE => {
            unsafe { DestroyWindow(h) };
        }
        WM_DESTROY => {
            tray(h, NIM_DELETE);
            win_cursor::restore();
            unsafe { PostQuitMessage(0) };
        }
        // Explorer restarted: the icon has to be put back.
        m if m != 0 && m == TASKBAR.load(Ordering::Relaxed) => tray(h, NIM_ADD),
        _ => return unsafe { DefWindowProcW(h, msg, w, l) },
    }
    0
}

fn changed() {
    let h = WINDOW.load(Ordering::Relaxed);
    if h != 0 {
        unsafe { PostMessageW(h as HWND, REFRESH, 0, 0) };
    }
}

pub fn run() {
    let class = wide(CLASS);
    unsafe {
        let name = wide("Flingdesk");
        CreateMutexW(null(), 1, name.as_ptr());
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let h = FindWindowW(class.as_ptr(), null());
            AllowSetForegroundWindow(ASFW_ANY);
            PostMessageW(h, OPEN, 0, 0);
            return;
        }
    }
    // Opened from Downloads: offer to install, once, before anything else.
    if !is_installed() && app::config().key().is_none() {
        let p = Page::new(
            "Welcome to Flingdesk",
            "Use your Mac's mouse and keyboard on this PC, and fling windows across.",
        )
        .links()
        .button(IDYES, "Install on this PC\nFor you only, no administrator needed. Starts with Windows.")
        .button(IDNO, "Just run it\nLeaves nothing behind but its settings.");
        match p.show().0 {
            IDYES => {
                return match install() {
                    Ok(()) => {}
                    Err(e) => alert("Flingdesk wasn't installed", &e.to_string()),
                };
            }
            IDNO => {}
            _ => return,
        }
    }
    unsafe {
        let wc = WNDCLASSW {
            lpfnWndProc: Some(on_message),
            hInstance: GetModuleHandleW(null()),
            lpszClassName: class.as_ptr(),
            ..Default::default()
        };
        RegisterClassW(&wc);
        TASKBAR.store(RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()), Ordering::Relaxed);
        let h = CreateWindowExW(
            0,
            class.as_ptr(),
            class.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            wc.hInstance,
            null(),
        );
        WINDOW.store(h as isize, Ordering::Relaxed);
        tray(h, NIM_ADD);
        app::on_change(changed);
        thread::spawn(serve);
        if app::config().key().is_none() {
            PostMessageW(h, OPEN, 0, 0);
        }
        let mut m = MSG::default();
        while GetMessageW(&mut m, null_mut(), 0, 0) > 0 {
            TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
}

// --- Connection to the Mac ---

fn address() -> Option<SocketAddr> {
    let host = app::config().mac?;
    (host.as_str(), PORT).to_socket_addrs().ok()?.next()
}

/// Looks for a Mac that wants to pair, and asks the user.
fn pair_once() {
    let Some(addr) = address().or_else(|| net::discover(net::ANYONE).ok()?.map(|f| f.addr)) else { return };
    let name = env("COMPUTERNAME").display().to_string();
    *ASKED.lock().unwrap() = Some(());
    let r = pair::request(addr, &name, &app::ask, |code, peer| {
        app::change(|c| {
            c.code = code;
            c.peer = peer;
        });
        Ok(())
    });
    *ASKED.lock().unwrap() = None;
    match r {
        Ok(()) => {
            log!("Paired with a Mac.");
            app::set_pairing(false);
        }
        Err(e) => log!("Pairing stopped: {e}"),
    }
    app::withdraw();
}

fn serve() {
    let folders = config::stage().and_then(|s| Ok((s, config::documents()?)));
    let (stage, docs) = match folders {
        Ok(f) => f,
        Err(e) => return app::set_status(Status::Problem(format!("Can't find your folders: {e}"))),
    };
    let bulk = Bulk::new(stage, docs, WinDesk);
    win_cursor::start_guard();
    let mut client = Client::new(WinInjector::new(bulk.clone()));
    let video = Video::new(WinScreen, 2);
    video::set_global(video.clone());
    // Clipboard, files, video and audio have their own connections, open as long as the main one is.
    let mac = Arc::new(Mutex::new(None::<(SocketAddr, [u8; 32])>));
    thread::spawn({
        let bulk = bulk.clone();
        move || bulk.watch_documents()
    });
    thread::spawn({
        let bulk = bulk.clone();
        move || clip::watch(bulk)
    });
    for channel in [Channel::Bulk, Channel::Video, Channel::Audio] {
        let (mac, bulk, video) = (mac.clone(), bulk.clone(), video.clone());
        thread::spawn(move || {
            let mut id = 0;
            loop {
                id += 1;
                let to = *mac.lock().unwrap();
                if let Some((mut r, tx)) = to.and_then(|(a, psk)| net::connect(a, &psk, channel).ok()) {
                    match channel {
                        Channel::Bulk => {
                            bulk.attach(id, tx);
                            while let Ok(m) = r.recv() {
                                clip::receive(&bulk, m);
                            }
                            bulk.detach(id);
                        }
                        Channel::Audio => {
                            let audio = WinAudio::start(tx);
                            while let Ok(m) = r.recv() {
                                if let Msg::AudioOn { on } = m {
                                    audio.on.store(on, Ordering::Relaxed);
                                }
                            }
                        }
                        _ => {
                            video.attach(id, tx);
                            while let Ok(m) = r.recv() {
                                video.message(m);
                            }
                            video.detach(id);
                        }
                    }
                }
                thread::sleep(Duration::from_secs(1));
            }
        });
    }
    loop {
        if app::pairing() {
            app::set_status(Status::Waiting);
            pair_once();
        } else if let Some(key) = app::config().key() {
            let found = address()
                .map(|addr| net::Found { addr, version: VERSION })
                .or_else(|| net::discover(key.id).ok().flatten());
            match found {
                None => app::set_status(Status::Waiting),
                Some(f) if f.version != VERSION => app::set_status(Status::Problem(
                    "The Mac has a different version of Flingdesk: install the same one on both".into(),
                )),
                Some(f) => match net::connect(f.addr, &key.psk, Channel::Input) {
                    Ok((reader, tx)) => {
                        log!("Connected to the Mac.");
                        app::set_status(Status::Connected);
                        *mac.lock().unwrap() = Some((f.addr, key.psk));
                        let start = Instant::now();
                        let e = client.run(reader, tx);
                        *mac.lock().unwrap() = None;
                        log!("Disconnected: {e}");
                        app::set_status(if start.elapsed() < Duration::from_secs(2) {
                            Status::Problem("The Mac closes the connection: pair the two again".into())
                        } else {
                            Status::Waiting
                        });
                    }
                    Err(e) => app::set_status(Status::Problem(format!("Can't connect to the Mac: {e}"))),
                },
            }
        }
        thread::sleep(Duration::from_secs(1));
    }
}
