//! Shared clipboard: text and images.
use crate::{bulk::Bulk, proto::Msg};
use arboard::{Clipboard, ImageData};
use std::{
    borrow::Cow,
    path::PathBuf,
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

const MAX_TEXT: usize = 8 << 20;
const MAX_PNG: usize = 40 << 20;
const MAX_RGBA: usize = 256 << 20;

#[derive(Default)]
struct State {
    /// Last change number already seen: avoids sending back what just arrived.
    seen: Option<i64>,
    /// Files copied here, to be sent when moving to the other computer.
    files: Option<Vec<PathBuf>>,
}

#[derive(Default)]
pub struct Clip(Mutex<State>);

impl Clip {
    /// If the clipboard changed here, returns the content to send.
    pub fn poll(&self) -> Option<Msg> {
        let mut s = self.0.lock().unwrap();
        let now = sys::sequence();
        if s.seen.replace(now).is_none_or(|old| old == now) {
            return None;
        }
        s.files = None;
        if sys::concealed() {
            return None;
        }
        let mut c = Clipboard::new().ok()?;
        // Copied files: the text would just be their names.
        if let Ok(f) = c.get().file_list()
            && !f.is_empty()
        {
            s.files = Some(f);
            return None;
        }
        read(&mut c)
    }

    pub fn take_files(&self) -> Option<Vec<PathBuf>> {
        self.0.lock().unwrap().files.take()
    }

    fn change(&self, f: impl FnOnce(&mut Clipboard) -> Result<(), String>) -> Result<i64, String> {
        let mut s = self.0.lock().unwrap();
        let r = Clipboard::new().map_err(|e| e.to_string()).and_then(|mut c| f(&mut c));
        s.files = None;
        let now = sys::sequence();
        s.seen = Some(now);
        r.map(|_| now)
    }

    pub fn apply(&self, msg: Msg) -> Result<(), String> {
        self.change(|c| write(c, msg)).map(|_| ())
    }

    /// Empties the clipboard and returns its change number.
    pub fn clear(&self) -> i64 {
        self.change(|c| c.clear().map_err(|e| e.to_string())).unwrap_or_else(|_| sys::sequence())
    }

    /// Puts the files on the clipboard, unless something else was copied since `seq`.
    pub fn set_files(&self, files: &[PathBuf], seq: i64) -> Result<bool, String> {
        if sys::sequence() != seq {
            return Ok(false);
        }
        self.change(|c| c.set().file_list(files).map_err(|e| e.to_string())).map(|_| true)
    }
}

fn read(c: &mut Clipboard) -> Option<Msg> {
    if let Ok(t) = c.get_text()
        && !t.is_empty()
    {
        return (t.len() <= MAX_TEXT).then(|| Msg::ClipText(t.replace("\r\n", "\n")));
    }
    let png = to_png(&c.get_image().ok()?)?;
    (png.len() <= MAX_PNG).then_some(Msg::ClipPng(png))
}

fn write(c: &mut Clipboard, msg: Msg) -> Result<(), String> {
    match msg {
        Msg::ClipText(t) if cfg!(windows) => c.set_text(t.replace('\n', "\r\n")),
        Msg::ClipText(t) => c.set_text(t),
        Msg::ClipPng(p) => c.set_image(from_png(&p).ok_or("invalid image")?),
        _ => return Ok(()),
    }
    .map_err(|e| e.to_string())
}

fn to_png(img: &ImageData) -> Option<Vec<u8>> {
    let mut out = vec![];
    let mut e = png::Encoder::new(&mut out, img.width as u32, img.height as u32);
    e.set_color(png::ColorType::Rgba);
    e.set_depth(png::BitDepth::Eight);
    e.set_compression(png::Compression::Fast);
    e.write_header().ok()?.write_image_data(&img.bytes).ok()?;
    Some(out)
}

fn from_png(data: &[u8]) -> Option<ImageData<'static>> {
    let mut r = png::Decoder::new(std::io::Cursor::new(data)).read_info().ok()?;
    let (w, h) = (r.info().width as usize, r.info().height as usize);
    if (r.info().color_type, r.info().bit_depth) != (png::ColorType::Rgba, png::BitDepth::Eight)
        || w.checked_mul(h)?.checked_mul(4)? > MAX_RGBA
    {
        return None;
    }
    let mut buf = vec![0; w * h * 4];
    r.next_frame(&mut buf).ok()?;
    Some(ImageData { width: w, height: h, bytes: Cow::Owned(buf) })
}

/// Messages on the Bulk channel: clipboard here, everything else to files.
pub fn receive(bulk: &Arc<Bulk>, msg: Msg) {
    if !matches!(msg, Msg::ClipText(_) | Msg::ClipPng(_)) {
        bulk.message(msg);
    } else if let Err(e) = bulk.clip.apply(msg) {
        crate::log!("Clipboard not updated: {e}");
    }
}

/// Watches the clipboard and sends its changes.
pub fn watch(bulk: Arc<Bulk>) {
    loop {
        if let Some(m) = bulk.clip.poll() {
            bulk.send(m);
        }
        thread::sleep(Duration::from_millis(300));
    }
}

#[cfg(target_os = "macos")]
mod sys {
    use objc2::rc::autoreleasepool;
    use objc2_app_kit::NSPasteboard;

    pub fn sequence() -> i64 {
        autoreleasepool(|_| NSPasteboard::generalPasteboard().changeCount() as i64)
    }
    /// Password managers use these to mark what must not be copied elsewhere.
    pub fn concealed() -> bool {
        autoreleasepool(|_| {
            NSPasteboard::generalPasteboard().types().is_some_and(|t| {
                t.iter().any(|t| {
                    let t = t.to_string();
                    t == "org.nspasteboard.ConcealedType" || t == "org.nspasteboard.TransientType"
                })
            })
        })
    }
}

#[cfg(windows)]
mod sys {
    use windows_sys::Win32::System::DataExchange::*;

    pub fn sequence() -> i64 {
        unsafe { GetClipboardSequenceNumber() as i64 }
    }
    pub fn concealed() -> bool {
        ["ExcludeClipboardContentFromMonitorProcessing", "Clipboard Viewer Ignore"].iter().any(|n| {
            let w: Vec<u16> = n.encode_utf16().chain([0]).collect();
            unsafe { IsClipboardFormatAvailable(RegisterClipboardFormatW(w.as_ptr())) != 0 }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_round_trip() {
        let img = ImageData { width: 3, height: 2, bytes: Cow::Owned((0..24).collect()) };
        let back = from_png(&to_png(&img).unwrap()).unwrap();
        assert_eq!((back.width, back.height, back.bytes), (3, 2, img.bytes));
        assert!(from_png(b"not a png").is_none());
    }

    /// Uses the real clipboard: run it only where it bothers nobody.
    #[test]
    #[ignore]
    fn real_clipboard() {
        let c = Clip::default();
        assert_eq!(c.poll(), None, "nothing is sent at startup");
        c.apply(Msg::ClipText("perché così è\nline 2".into())).unwrap();
        assert_eq!(c.poll(), None, "what arrives must not be sent back");
        assert_eq!(read(&mut Clipboard::new().unwrap()), Some(Msg::ClipText("perché così è\nline 2".into())));
        Clipboard::new().unwrap().set_text("new").unwrap();
        assert_eq!(c.poll(), Some(Msg::ClipText("new".into())));
        let img = ImageData { width: 2, height: 2, bytes: Cow::Owned([200, 10, 30, 255].repeat(4)) };
        let png = Msg::ClipPng(to_png(&img).unwrap());
        c.apply(png.clone()).unwrap();
        assert_eq!(read(&mut Clipboard::new().unwrap()), Some(png));

        // Files: not sent right away, but when moving to the other computer.
        let f = std::env::temp_dir().join("flingdesk clipboard.txt");
        std::fs::write(&f, "x").unwrap();
        Clipboard::new().unwrap().set().file_list(std::slice::from_ref(&f)).unwrap();
        assert_eq!(c.poll(), None);
        assert_eq!(c.take_files().map(|v| v.len()), Some(1));
        let seq = c.clear();
        assert_eq!(c.set_files(std::slice::from_ref(&f), seq), Ok(true));
        assert_eq!((c.poll(), c.take_files()), (None, None), "received files don't go back");
        assert_eq!(c.set_files(std::slice::from_ref(&f), seq), Ok(false), "something else was copied meanwhile");
        std::fs::remove_file(f).unwrap();
    }
}
