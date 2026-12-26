//! The Mac app the user sees: menu-bar icon, its menu, and the window that guides the first setup.
use crate::{
    app::{self, Status},
    layout::Side,
    log, mac, mac_ui,
};
use dispatch2::DispatchQueue;
use objc2::{
    AllocAnyThread, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyClass, AnyObject, NSObject, ProtocolObject},
    sel,
};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::cell::{OnceCell, RefCell};

const SITE: &str = env!("CARGO_PKG_REPOSITORY");
const SIDES: [(Side, &str); 4] =
    [(Side::Left, "On the left"), (Side::Right, "On the right"), (Side::Top, "Above"), (Side::Bottom, "Below")];
const SPEEDS: [(f64, &str); 5] = [(0.5, "Slowest"), (0.75, "Slow"), (1.0, "Normal"), (1.5, "Fast"), (2.0, "Fastest")];

/// What a menu item or button does, by its tag.
mod tag {
    pub const SETUP: isize = 1;
    pub const PAIR: isize = 2;
    pub const SOUND: isize = 3;
    pub const LOGIN: isize = 4;
    pub const LOG: isize = 5;
    pub const SITE: isize = 6;
    pub const CONTROL: isize = 7;
    pub const SCREEN: isize = 8;
    pub const YES: isize = 9;
    pub const NO: isize = 10;
    pub const DONE: isize = 11;
    pub const SIDE: isize = 20;
    pub const SPEED: isize = 30;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
}
#[link(name = "ServiceManagement", kind = "framework")]
unsafe extern "C" {}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    struct Controller;

    unsafe impl NSObjectProtocol for Controller {}

    impl Controller {
        #[unsafe(method(pick:))]
        fn pick(&self, sender: &AnyObject) {
            let tag: isize = unsafe { msg_send![sender, tag] };
            act(tag);
        }
        #[unsafe(method(pickSide:))]
        fn pick_side(&self, sender: &NSPopUpButton) {
            act(tag::SIDE + sender.indexOfSelectedItem());
        }
        #[unsafe(method(tick:))]
        fn tick(&self, _: &AnyObject) {
            tick();
        }
    }

    unsafe impl NSMenuDelegate for Controller {
        #[unsafe(method(menuNeedsUpdate:))]
        fn needs_update(&self, menu: &NSMenu) {
            fill(menu, self);
        }
    }

    unsafe impl NSWindowDelegate for Controller {
        #[unsafe(method(windowWillClose:))]
        fn will_close(&self, _: &NSNotification) {
            // Closing gives up on pairing until the window is opened again.
            app::set_pairing(false);
            app::answer(false);
        }
    }

    unsafe impl NSApplicationDelegate for Controller {
        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn reopen(&self, _: &NSApplication, _: bool) -> bool {
            show_setup();
            false
        }
    }
);

struct Setup {
    window: Retained<NSWindow>,
    subtitle: Retained<NSTextField>,
    control: Row,
    screen: Row,
    pair: Row,
    digits: Retained<NSTextField>,
    answers: Retained<NSStackView>,
    side: Row,
    sides: Retained<NSPopUpButton>,
    done: Retained<NSButton>,
}

struct Row {
    mark: Retained<NSImageView>,
    text: Retained<NSTextField>,
    button: Option<Retained<NSButton>>,
}

thread_local! {
    static CONTROLLER: OnceCell<Retained<Controller>> = const { OnceCell::new() };
    static ITEM: OnceCell<Retained<NSStatusItem>> = const { OnceCell::new() };
    static SETUP: RefCell<Option<Setup>> = const { RefCell::new(None) };
}

fn controller() -> Retained<Controller> {
    CONTROLLER.with(|c| {
        c.get_or_init(|| {
            let mtm = MainThreadMarker::new().expect("main thread");
            unsafe { msg_send![Controller::alloc(mtm), init] }
        })
        .clone()
    })
}

fn s(t: &str) -> Retained<NSString> {
    NSString::from_str(t)
}

fn open_url(u: &str) {
    if let Some(u) = NSURL::URLWithString(&s(u)) {
        NSWorkspace::sharedWorkspace().openURL(&u);
    }
}

fn act(t: isize) {
    const PRIVACY: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_";
    match t {
        tag::SETUP => show_setup(),
        tag::PAIR => {
            app::set_pairing(true);
            show_setup();
        }
        tag::SOUND => mac::toggle_sound(),
        tag::LOGIN => set_login(!login()),
        tag::LOG => {
            if let Ok(p) = crate::config::log() {
                NSWorkspace::sharedWorkspace().openURL(&NSURL::fileURLWithPath(&s(&p.to_string_lossy())));
            }
        }
        tag::SITE => open_url(SITE),
        tag::CONTROL => {
            // The system's own prompt adds Flingdesk to the list; the page is where to switch it on.
            mac::has_permission(true);
            open_url(&format!("{PRIVACY}Accessibility"));
        }
        tag::SCREEN => {
            if !unsafe { CGRequestScreenCaptureAccess() } {
                open_url(&format!("{PRIVACY}ScreenCapture"));
            }
        }
        tag::YES => app::answer(true),
        tag::NO => app::answer(false),
        tag::DONE => SETUP.with_borrow(|w| w.as_ref().map(|w| w.window.clone())).iter().for_each(|w| w.close()),
        t if (tag::SIDE..tag::SIDE + 4).contains(&t) => {
            let side = SIDES[(t - tag::SIDE) as usize].0;
            app::change(|c| c.side = side);
            mac::configure(&app::config());
        }
        t if (tag::SPEED..tag::SPEED + 5).contains(&t) => {
            app::change(|c| c.speed = SPEEDS[(t - tag::SPEED) as usize].0);
            mac::configure(&app::config());
        }
        _ => {}
    }
    refresh();
}

/// Name of this Mac, as the user sees it in Settings.
#[allow(deprecated)] // the suggested replacement has nothing for the name
pub fn name() -> String {
    NSHost::currentHost().localizedName().map(|n| n.to_string()).unwrap_or("Mac".into())
}

/// Opening at login works only for the installed app, not for the program run from the Terminal.
fn service() -> Option<Retained<AnyObject>> {
    NSBundle::mainBundle().bundleIdentifier()?;
    let c = AnyClass::get(c"SMAppService")?;
    unsafe { msg_send![c, mainAppService] }
}

fn login() -> bool {
    // 1 = SMAppServiceStatusEnabled
    service().is_some_and(|a| {
        let status: isize = unsafe { msg_send![&*a, status] };
        status == 1
    })
}

fn set_login(on: bool) {
    let Some(a) = service() else { return };
    let none = std::ptr::null_mut::<*mut NSError>();
    let ok: bool = unsafe {
        if on { msg_send![&*a, registerAndReturnError: none] } else { msg_send![&*a, unregisterAndReturnError: none] }
    };
    if !ok {
        log!("macOS refused to change what opens at login.");
    }
}

fn status_text() -> String {
    let c = app::config();
    let peer = if c.peer.is_empty() { "your PC" } else { &c.peer };
    if !mac::capturing() {
        return "Needs your permission: open Setup".into();
    }
    match app::status() {
        Status::Connected => format!("Connected to {peer}"),
        Status::Problem(p) => p,
        Status::Waiting if c.key().is_none() => "Not paired yet".into(),
        Status::Waiting => format!("Waiting for {peer}"),
    }
}

/// Rebuilt every time it opens, so it's always up to date.
fn fill(menu: &NSMenu, c: &Controller) {
    let mtm = MainThreadMarker::from(c);
    let cfg = app::config();
    menu.removeAllItems();
    let add = |m: &NSMenu, title: &str, tag: isize, on: bool| {
        let i = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(mtm), &s(title), Some(sel!(pick:)), &s(""))
        };
        i.setTag(tag);
        i.setState(if on { NSControlStateValueOn } else { NSControlStateValueOff });
        unsafe { i.setTarget(Some(c)) };
        m.addItem(&i);
        i
    };
    let sub = |title: &str| {
        let m = NSMenu::initWithTitle(NSMenu::alloc(mtm), &s(title));
        let i = NSMenuItem::new(mtm);
        i.setTitle(&s(title));
        i.setSubmenu(Some(&m));
        menu.addItem(&i);
        m
    };
    let line = || menu.addItem(&NSMenuItem::separatorItem(mtm));

    menu.setAutoenablesItems(false);
    add(menu, &status_text(), 0, false).setEnabled(false);
    line();
    let m = sub("The PC Is");
    for (i, (side, title)) in SIDES.iter().enumerate() {
        add(&m, title, tag::SIDE + i as isize, *side == cfg.side);
    }
    let m = sub("Pointer Speed on the PC");
    for (i, (v, title)) in SPEEDS.iter().enumerate() {
        add(&m, title, tag::SPEED + i as isize, *v == cfg.speed);
    }
    add(menu, "Play the PC's Sound Here", tag::SOUND, cfg.audio);
    line();
    let m = sub("Shortcuts");
    for t in [
        "⌃⌥⌘M   Switch between Mac and PC",
        "⌃⌥⌘O   Reopen the active window on the other side",
        "⌃⌥⌘V   Show the active window live on the other side",
        "⌃⌥⌘A   PC sound on or off",
    ] {
        add(&m, t, 0, false).setEnabled(false);
    }
    add(menu, "Setup…", tag::SETUP, false);
    add(menu, "Pair a PC…", tag::PAIR, false);
    if service().is_some() {
        add(menu, "Open at Login", tag::LOGIN, login());
    }
    let m = sub("Help");
    add(&m, "Flingdesk on GitHub", tag::SITE, false);
    add(&m, "Show Log", tag::LOG, false);
    line();
    let quit = add(menu, "Quit Flingdesk", 0, false);
    unsafe {
        quit.setAction(Some(sel!(terminate:)));
        quit.setTarget(Some(&NSApplication::sharedApplication(mtm)));
    }
}

fn image(bytes: &'static [u8], size: f64) -> Option<Retained<NSImage>> {
    let i = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(bytes))?;
    i.setSize(NSSize::new(size, size));
    Some(i)
}

fn add_status_item(mtm: MainThreadMarker, c: &Controller) {
    let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
    if let (Some(b), Some(i)) = (item.button(mtm), image(include_bytes!("../assets/menubar.png"), 18.0)) {
        i.setTemplate(true);
        b.setImage(Some(&i));
        b.setToolTip(Some(&s("Flingdesk")));
    }
    let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &s("Flingdesk"));
    menu.setDelegate(Some(ProtocolObject::from_ref(c)));
    item.setMenu(Some(&menu));
    ITEM.with(|i| i.set(item).ok());
}

const WIDTH: f64 = 460.0;

fn label(mtm: MainThreadMarker, t: &str, size: f64, bold: bool, width: f64) -> Retained<NSTextField> {
    let l = NSTextField::wrappingLabelWithString(&s(t), mtm);
    let font = if bold { NSFont::boldSystemFontOfSize(size) } else { NSFont::systemFontOfSize(size) };
    l.setFont(Some(&font));
    l.setSelectable(false);
    l.setPreferredMaxLayoutWidth(width);
    l.widthAnchor().constraintEqualToConstant(width).setActive(true);
    l
}

fn stack(mtm: MainThreadMarker, views: &[&NSView], vertical: bool, gap: f64) -> Retained<NSStackView> {
    let v = NSStackView::stackViewWithViews(&NSArray::from_slice(views), mtm);
    v.setOrientation(if vertical {
        NSUserInterfaceLayoutOrientation::Vertical
    } else {
        NSUserInterfaceLayoutOrientation::Horizontal
    });
    v.setAlignment(if vertical { NSLayoutAttribute::Leading } else { NSLayoutAttribute::Top });
    v.setSpacing(gap);
    v
}

fn button(mtm: MainThreadMarker, title: &str, tag: isize, main: bool) -> Retained<NSButton> {
    let b = unsafe { NSButton::buttonWithTitle_target_action(&s(title), Some(&*controller()), Some(sel!(pick:)), mtm) };
    b.setTag(tag);
    if main {
        b.setBezelColor(Some(&NSColor::colorWithSRGBRed_green_blue_alpha(1.0, 0.294, 0.122, 1.0)));
    }
    b
}

/// One step: a mark that turns green, title, explanation and possibly a button.
fn row(mtm: MainThreadMarker, title: &str, action: Option<(&str, isize)>) -> (Row, Retained<NSStackView>) {
    let mark = NSImageView::new(mtm);
    mark.widthAnchor().constraintEqualToConstant(22.0).setActive(true);
    mark.heightAnchor().constraintEqualToConstant(20.0).setActive(true);
    let button = action.map(|(t, tag)| button(mtm, t, tag, false));
    let width = WIDTH - 48.0 - 34.0 - if button.is_some() { 130.0 } else { 0.0 };
    let text = label(mtm, "", 12.0, false, width);
    text.setTextColor(Some(&NSColor::secondaryLabelColor()));
    let texts = stack(mtm, &[&label(mtm, title, 13.0, true, width), &text], true, 2.0);
    let r = stack(mtm, &[&mark, &texts], false, 12.0);
    if let Some(b) = &button {
        r.addArrangedSubview(b);
    }
    (Row { mark, text, button }, r)
}

fn create_setup(mtm: MainThreadMarker) -> Setup {
    let icon = NSImageView::new(mtm);
    icon.setImage(image(include_bytes!("../assets/icon.png"), 64.0).as_deref());
    let subtitle = label(mtm, "", 13.0, false, 320.0);
    let titles = stack(mtm, &[&label(mtm, "Flingdesk", 22.0, true, 300.0), &subtitle], true, 2.0);
    let head = stack(mtm, &[&icon, &titles], false, 14.0);
    head.setAlignment(NSLayoutAttribute::CenterY);

    let (control, control_v) = row(mtm, "Share this mouse and keyboard", Some(("Allow…", tag::CONTROL)));
    let (screen, screen_v) = row(mtm, "Show live windows (optional)", Some(("Allow…", tag::SCREEN)));
    let (pair, pair_v) = row(mtm, "Pair your PC", None);
    let digits = label(mtm, "", 40.0, true, 300.0);
    digits.setFont(Some(&NSFont::monospacedDigitSystemFontOfSize_weight(40.0, unsafe { NSFontWeightBold })));
    let yes = button(mtm, "They Match", tag::YES, true);
    let answers = stack(mtm, &[&yes, &button(mtm, "They Don't", tag::NO, false)], false, 8.0);
    let ask = stack(mtm, &[&digits, &answers], true, 8.0);
    ask.setEdgeInsets(NSEdgeInsets { top: 0.0, left: 34.0, bottom: 0.0, right: 0.0 });

    let (side, side_v) = row(mtm, "Where is the PC?", None);
    let sides = NSPopUpButton::initWithFrame_pullsDown(NSPopUpButton::alloc(mtm), NSRect::ZERO, false);
    for (_, t) in SIDES {
        sides.addItemWithTitle(&s(t));
    }
    unsafe {
        sides.setTarget(Some(&*controller()));
        sides.setAction(Some(sel!(pickSide:)));
    }
    let sides_v = stack(mtm, &[&sides], false, 0.0);
    sides_v.setEdgeInsets(NSEdgeInsets { top: 0.0, left: 34.0, bottom: 0.0, right: 0.0 });
    let done = button(mtm, "Done", tag::DONE, true);
    done.setKeyEquivalent(&s("\r"));

    let all = stack(mtm, &[&head, &control_v, &screen_v, &pair_v, &ask, &side_v, &sides_v, &done], true, 18.0);
    all.setCustomSpacing_afterView(8.0, &pair_v);
    all.setCustomSpacing_afterView(8.0, &side_v);
    all.setEdgeInsets(NSEdgeInsets { top: 24.0, left: 24.0, bottom: 24.0, right: 24.0 });
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            NSRect::new(NSPoint::ZERO, NSSize::new(WIDTH, 300.0)),
            NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitle(&s("Flingdesk Setup"));
    window.setContentView(Some(&all));
    window.setDelegate(Some(ProtocolObject::from_ref(&*controller())));
    Setup { window, subtitle, control, screen, pair, digits, answers, side, sides, done }
}

pub fn show_setup() {
    let mtm = MainThreadMarker::new().expect("main thread");
    let w = SETUP.with_borrow_mut(|w| w.get_or_insert_with(|| create_setup(mtm)).window.clone());
    if app::config().key().is_none() {
        app::set_pairing(true);
    }
    refresh();
    if !w.isVisible() {
        w.center();
    }
    #[allow(deprecated)] // the replacement can leave the window behind the others
    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    w.makeKeyAndOrderFront(None);
}

fn refresh() {
    SETUP.with_borrow(|w| {
        let Some(w) = w else { return };
        let cfg = app::config();
        let set = |r: &Row, ok: bool, text: &str| {
            let symbol = if ok { "checkmark.circle.fill" } else { "circle" };
            r.mark.setImage(NSImage::imageWithSystemSymbolName_accessibilityDescription(&s(symbol), None).as_deref());
            let color = if ok { NSColor::systemGreenColor() } else { NSColor::tertiaryLabelColor() };
            r.mark.setContentTintColor(Some(&color));
            r.text.setStringValue(&s(text));
            if let Some(b) = &r.button {
                b.setHidden(ok);
            }
        };
        const OK: &str = "Allowed.";
        let pick = |ok: bool, t: &'static str| if ok { OK } else { t };
        let (can, screen) = (mac::capturing(), unsafe { CGPreflightScreenCaptureAccess() });
        set(
            &w.control,
            can,
            pick(
                can,
                "Lets Flingdesk pass what you type and point at to the PC. Switch on Flingdesk under Accessibility.",
            ),
        );
        set(
            &w.screen,
            screen,
            pick(
                screen,
                "For apps the PC can't open by itself: their window is shown there live. Used only while you do it.",
            ),
        );
        let question = app::question();
        let paired = cfg.key().is_some() && !app::pairing() && question.is_none();
        let text = match &question {
            Some((_, peer)) => format!("{peer} wants to pair. Does it show this same number?"),
            None if paired => format!("Paired with {}.", if cfg.peer.is_empty() { "your PC" } else { &cfg.peer }),
            None => "Open Flingdesk on your Windows PC, on the same network. The two find each other.".into(),
        };
        set(&w.pair, paired, &text);
        w.digits.setStringValue(&s(question.as_ref().map_or("", |q| &q.0)));
        w.digits.setHidden(question.is_none());
        w.answers.setHidden(question.is_none());
        let at = SIDES.iter().position(|x| x.0 == cfg.side).unwrap_or(1);
        w.sides.selectItemAtIndex(at as isize);
        let edge = cfg.side.name();
        set(
            &w.side,
            paired,
            &format!("Then push the pointer past the {edge} edge of this screen: it comes out on the PC."),
        );
        w.subtitle.setStringValue(&s(if paired && can {
            "Your Mac and PC are now one desk."
        } else {
            "Your Mac and PC are about to become one desk."
        }));
        w.done.setHidden(!(paired && can));
        // The window follows its content and keeps its top edge in place.
        if let Some(v) = w.window.contentView() {
            let (old, size) = (w.window.frame(), v.fittingSize());
            w.window.setContentSize(NSSize::new(WIDTH, size.height));
            let new = w.window.frame();
            let top = old.origin.y + old.size.height;
            w.window.setFrameOrigin(NSPoint::new(old.origin.x, top - new.size.height));
        }
    });
}

/// Once a second: permissions change in Settings, without telling us.
fn tick() {
    if !mac::capturing() && mac::has_permission(false) && mac::start_capture() {
        log!("Capture started.");
    }
    if SETUP.with_borrow(|w| w.as_ref().is_some_and(|w| w.window.isVisible())) {
        refresh();
    }
}

/// Asked from a question: the window must be in sight.
fn on_change() {
    DispatchQueue::main().exec_async(|| if app::question().is_some() { show_setup() } else { refresh() });
}

/// Says why Flingdesk can't start, and waits for the click.
pub fn alert(title: &str, text: &str) {
    let mtm = MainThreadMarker::new().expect("main thread");
    let a = NSAlert::new(mtm);
    a.setMessageText(&s(title));
    a.setInformativeText(&s(text));
    #[allow(deprecated)]
    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    a.runModal();
}

/// Shows the icon and runs the app until the user quits.
pub fn run() {
    let mtm = MainThreadMarker::new().expect("main thread");
    let c = controller();
    NSApplication::sharedApplication(mtm).setDelegate(Some(ProtocolObject::from_ref(&*c)));
    add_status_item(mtm, &c);
    app::on_change(on_change);
    mac::prepare();
    let _timer = unsafe {
        NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(1.0, &c, sel!(tick:), None, true)
    };
    tick();
    if !mac::capturing() || app::config().key().is_none() {
        show_setup();
    }
    mac_ui::run_app();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choices_cover_every_setting() {
        for x in [Side::Left, Side::Right, Side::Top, Side::Bottom] {
            assert_eq!(SIDES.iter().filter(|(y, _)| *y == x).count(), 1);
        }
        let d = crate::config::Config::default();
        assert!(SPEEDS.iter().any(|(v, _)| *v == d.speed));
    }
}
