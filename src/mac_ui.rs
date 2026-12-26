//! The Mac parts that go through AppKit: the edge strip that catches dragged files, and finding the
//! folder under the cursor.
use crate::{
    bulk::{Bulk, Desk, Dest, Label},
    layout::{Point, Rect},
    mac_apps, mac_video,
    proto::{Frame, Kind},
    reopen::{Content, Target, Win},
    video,
};
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained, runtime::ProtocolObject,
};
use objc2_app_kit::*;
use objc2_foundation::{NSArray, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString, NSURL};
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
};

/// Files are being dragged over the strip.
pub static FILES_OVER: AtomicBool = AtomicBool::new(false);
/// Session about to receive the files dropped on the strip (0 = none).
pub static CARRY_OUT: AtomicU32 = AtomicU32::new(0);

struct Ivars {
    bulk: Arc<Bulk>,
}

define_class!(
    // SAFETY: NSView has no special subclassing requirements; no Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    struct EdgeView;

    unsafe impl NSObjectProtocol for EdgeView {}

    unsafe impl NSDraggingDestination for EdgeView {
        #[unsafe(method(draggingEntered:))]
        fn entered(&self, _: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            FILES_OVER.store(true, Ordering::Relaxed);
            NSDragOperation::Copy
        }
        #[unsafe(method(draggingExited:))]
        fn exited(&self, _: Option<&ProtocolObject<dyn NSDraggingInfo>>) {
            FILES_OVER.store(false, Ordering::Relaxed);
        }
        #[unsafe(method(performDragOperation:))]
        fn perform(&self, info: &ProtocolObject<dyn NSDraggingInfo>) -> bool {
            FILES_OVER.store(false, Ordering::Relaxed);
            // Dropped on the strip without pushing past it: nothing is sent.
            let session = CARRY_OUT.swap(0, Ordering::Relaxed);
            let paths = file_paths(&info.draggingPasteboard());
            let ok = session != 0 && !paths.is_empty();
            if ok {
                self.ivars().bulk.send_files(session, paths, Kind::Drag);
            }
            ok
        }
    }
);

fn file_paths(pb: &NSPasteboard) -> Vec<PathBuf> {
    let Some(items) = pb.pasteboardItems() else { return vec![] };
    let kind = unsafe { NSPasteboardTypeFileURL };
    items
        .iter()
        .filter_map(|i| i.stringForType(kind))
        .filter_map(|s| NSURL::URLWithString(&s)?.filePathURL()?.path())
        .map(|p| PathBuf::from(p.to_string()))
        .collect()
}

thread_local! {
    static LABEL: RefCell<Option<LabelUi>> = const { RefCell::new(None) };
    static STRIP: RefCell<Option<Retained<NSWindow>>> = const { RefCell::new(None) };
}

struct LabelUi {
    window: Retained<NSWindow>,
    icon: Retained<NSImageView>,
    text: Retained<NSTextField>,
    shown: Option<Label>,
}

const LABEL_W: f64 = 260.0;
const LABEL_H: f64 = 44.0;

/// Borderless window above all others and present in every space.
fn floating(mtm: MainThreadMarker, size: NSSize) -> Retained<NSWindow> {
    let w = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), size),
            NSWindowStyleMask::Borderless,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    unsafe { w.setReleasedWhenClosed(false) };
    w.setOpaque(false);
    w.setLevel(NSPopUpMenuWindowLevel);
    w.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
    w
}

#[allow(deprecated)] // iconForFileType: the extension is enough, no extra library needed.
fn icon_for(l: &Label) -> Retained<NSImage> {
    let ext = Path::new(&l.name).extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
    let kind = if l.dir { "public.folder".into() } else { ext };
    NSWorkspace::sharedWorkspace().iconForFileType(&NSString::from_str(&kind))
}

fn create_label(mtm: MainThreadMarker) -> LabelUi {
    let size = NSSize::new(LABEL_W, LABEL_H);
    let window = floating(mtm, size);
    window.setIgnoresMouseEvents(true);
    window.setBackgroundColor(Some(&NSColor::clearColor()));
    let back = NSBox::initWithFrame(NSBox::alloc(mtm), NSRect::new(NSPoint::new(0.0, 0.0), size));
    back.setBoxType(NSBoxType::Custom);
    back.setTitlePosition(NSTitlePosition::NoTitle);
    back.setCornerRadius(10.0);
    back.setBorderWidth(0.0);
    back.setFillColor(&NSColor::windowBackgroundColor());
    let icon = NSImageView::imageViewWithImage(&icon_for(&Label::default()), mtm);
    icon.setFrame(NSRect::new(NSPoint::new(8.0, 8.0), NSSize::new(28.0, 28.0)));
    let text = NSTextField::labelWithString(&NSString::from_str(""), mtm);
    text.setFrame(NSRect::new(NSPoint::new(44.0, 12.0), NSSize::new(LABEL_W - 54.0, 20.0)));
    text.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
    let content = NSView::initWithFrame(NSView::alloc(mtm), NSRect::new(NSPoint::new(0.0, 0.0), size));
    content.addSubview(&back);
    content.addSubview(&icon);
    content.addSubview(&text);
    window.setContentView(Some(&content));
    LabelUi { window, icon, text, shown: None }
}

/// Shows the label next to the cursor, or hides it.
pub fn label(l: Option<(Label, Point)>, main_height: f64) {
    LABEL.with_borrow_mut(|ui| {
        let Some(ui) = ui else { return };
        let Some((l, at)) = l else {
            ui.shown = None;
            return ui.window.orderOut(None);
        };
        ui.window.setFrameOrigin(NSPoint::new(at.0 + 14.0, main_height - at.1 - 18.0 - LABEL_H));
        let was = ui.shown.replace(l.clone());
        if was.as_ref() == Some(&l) {
            return;
        }
        if was.as_ref().is_none_or(|w| (&w.name, w.dir) != (&l.name, l.dir)) {
            ui.icon.setImage(Some(&icon_for(&l)));
        }
        ui.text.setStringValue(&NSString::from_str(&l.text));
        if was.is_none() {
            ui.window.orderFrontRegardless();
        }
    });
}

/// Prepares AppKit without a Dock icon. Must be called on the main thread.
pub fn init(bulk: Arc<Bulk>) {
    let mtm = MainThreadMarker::new().expect("main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    LABEL.set(Some(create_label(mtm)));
    let w = floating(mtm, NSSize::new(8.0, 8.0));
    w.setHasShadow(false);
    // Almost transparent: fully transparent it wouldn't receive drags.
    w.setBackgroundColor(Some(&NSColor::controlAccentColor().colorWithAlphaComponent(0.05)));
    let v = EdgeView::alloc(mtm).set_ivars(Ivars { bulk });
    let r = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(8.0, 8.0));
    let v: Retained<EdgeView> = unsafe { msg_send![super(v), initWithFrame: r] };
    v.registerForDraggedTypes(&NSArray::from_slice(&[unsafe { NSPasteboardTypeFileURL }]));
    w.setContentView(Some(&v));
    STRIP.set(Some(w));
}

pub fn run_app() {
    NSApplication::sharedApplication(MainThreadMarker::new().unwrap()).run();
}

/// Shows the strip at `r` (origin at the top left) or hides it.
pub fn strip(r: Option<Rect>, main_height: f64) {
    STRIP.with_borrow(|w| {
        let Some(w) = w else { return };
        match r {
            Some(r) => {
                // AppKit measures from the bottom of the main screen.
                let origin = NSPoint::new(r.x, main_height - r.y - r.h);
                w.setFrame_display(NSRect::new(origin, NSSize::new(r.w, r.h)), true);
                w.orderFrontRegardless();
            }
            None => {
                FILES_OVER.store(false, Ordering::Relaxed);
                w.orderOut(None);
            }
        }
    });
}

/// Topmost window under the point: a Finder window gives its folder, no window at all gives the
/// Desktop, anything else gives nothing.
const FOLDER_JS: &str = r#"
ObjC.import('CoreGraphics'); ObjC.import('Foundation');
function run(argv) {
  const x = Number(argv[0]), y = Number(argv[1]);
  const list = ObjC.deepUnwrap(ObjC.castRefToObject($.CGWindowListCopyWindowInfo(17, 0)));
  const top = list.find(w => { const b = w.kCGWindowBounds;
    return w.kCGWindowLayer === 0 && w.kCGWindowAlpha > 0 &&
      x >= b.X && x < b.X + b.Width && y >= b.Y && y < b.Y + b.Height; });
  if (!top) return $.NSHomeDirectory().js + '/Desktop';
  if (top.kCGWindowOwnerName !== 'Finder') return '';
  const url = Application('Finder').finderWindows.byId(top.kCGWindowNumber).target().url();
  return $.NSURL.URLWithString(url).path.js;
}"#;

pub fn folder_under(p: Point) -> Option<PathBuf> {
    let out = Command::new("/usr/bin/osascript")
        .args(["-l", "JavaScript", "-e", FOLDER_JS, &p.0.to_string(), &p.1.to_string()])
        .output()
        .ok()?;
    if !out.status.success() {
        crate::log!("Can't read the Finder folder: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let s = String::from_utf8(out.stdout).ok()?;
    Some(PathBuf::from(s.trim_end_matches('\n'))).filter(|p| p.is_absolute() && p.is_dir())
}

pub struct MacDesk;

/// Folder shown by the Finder window with this number.
pub fn folder_script(id: Win) -> Option<PathBuf> {
    const JS: &str = r#"
ObjC.import('Foundation');
function run(argv) {
  const url = Application('Finder').finderWindows.byId(Number(argv[0])).target().url();
  return $.NSURL.URLWithString(url).path.js;
}"#;
    let out = Command::new("/usr/bin/osascript").args(["-l", "JavaScript", "-e", JS, &id.to_string()]).output().ok()?;
    let s = String::from_utf8(out.stdout).ok()?;
    Some(PathBuf::from(s.trim_end_matches('\n'))).filter(|p| p.is_absolute() && p.is_dir())
}

impl Desk for MacDesk {
    fn capture(&self, w: Win) -> Result<Content, String> {
        mac_apps::capture(w)
    }
    fn open(&self, t: &Target, f: Frame) -> Result<(), String> {
        mac_apps::open(t, f)
    }
    fn minimize(&self, w: Win) {
        mac_apps::minimize(w)
    }
    fn stream(&self, w: Win, f: Frame) -> Result<(), String> {
        video::global().ok_or("Video isn't available")?.start(w, f)
    }
    fn send_back(&self, w: Win) -> bool {
        let id = mac_video::view_id(w);
        if let (Some(id), Some(v)) = (id, video::global()) {
            v.close_view(id);
        }
        id.is_some()
    }
    fn folder_at(&self, p: Point) -> Option<Dest> {
        if let Some(dir) = folder_under(p) {
            return Some(Dest { dir, reveal: false });
        }
        let dir = PathBuf::from(std::env::var_os("HOME")?).join("Downloads");
        dir.is_dir().then_some(Dest { dir, reveal: true })
    }
    fn reveal(&self, file: &Path) {
        let _ = Command::new("/usr/bin/open").arg("-R").arg(file).status();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_dragged_files() {
        let pb = NSPasteboard::pasteboardWithUniqueName();
        let file = std::env::temp_dir().canonicalize().unwrap().join(format!("flingdesk è {}.txt", std::process::id()));
        std::fs::write(&file, "x").unwrap();
        let url = NSURL::fileURLWithPath(&NSString::from_str(file.to_str().unwrap()));
        pb.clearContents();
        pb.setString_forType(&url.absoluteString().unwrap(), unsafe { NSPasteboardTypeFileURL });
        // macOS may decompose accents in the path: what counts is that it's the same file.
        let got = file_paths(&pb);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].canonicalize().unwrap(), file.canonicalize().unwrap());
        std::fs::remove_file(file).unwrap();
    }
}
