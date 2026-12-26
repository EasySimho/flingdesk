//! Windows streamed as video: the app stays on its computer, the other one shows and controls it.
use crate::{
    codec::{Decoder, Encoder, MIN, Nv12, Pool},
    net::Sender,
    proto::{Frame, Msg, ViewInput},
    reopen::Win,
};
use std::{
    collections::HashMap,
    sync::{
        Arc, Condvar, Mutex, OnceLock,
        atomic::{AtomicU32, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

pub use crate::codec::Image;

/// Last captured frame: when a new one arrives, the old one is no longer needed.
#[derive(Default)]
pub struct Slot {
    state: Mutex<SlotState>,
    ring: Condvar,
}
#[derive(Default)]
struct SlotState {
    image: Option<Image>,
    closed: bool,
    in_flight: u32,
    key: bool,
}

impl Slot {
    /// BGRA frame, just captured.
    pub fn put(&self, i: Image) {
        self.state.lock().unwrap().image = Some(i);
        self.ring.notify_all();
    }
    pub fn close(&self) {
        self.state.lock().unwrap().closed = true;
        self.ring.notify_all();
    }
    pub fn is_closed(&self) -> bool {
        self.state.lock().unwrap().closed
    }
}

/// System functions to capture, control and show windows.
pub trait Screen: Send + Sync + 'static {
    /// Starts filling `slot`; stops when `slot` closes, and closes it if the window goes away.
    fn capture(&self, win: Win, slot: Arc<Slot>) -> Result<(), String>;
    /// Title, and size in logical points.
    fn describe(&self, win: Win) -> Option<(String, f64, f64)>;
    fn input(&self, win: Win, input: ViewInput);
    fn resize(&self, win: Win, w: f64, h: f64, scale: f64);
    /// Brings the original window to the front.
    fn raise(&self, win: Win);
    /// Opens the view that shows the other computer's window.
    fn view(&self, video: &Arc<Video>, id: u32, title: &str, size: (f64, f64), frame: Frame) -> Result<(), String>;
    /// Shows a BGRA frame.
    fn show(&self, id: u32, image: Image);
    fn unview(&self, id: u32);
}

struct Source {
    win: Win,
    slot: Arc<Slot>,
    sent: Mutex<HashMap<u32, Instant>>,
    /// Sum and count of the measured delays, in milliseconds.
    delay: Mutex<(f64, u32)>,
}

pub struct Video {
    tx: Mutex<Option<(u32, Sender)>>,
    ids: AtomicU32,
    sources: Mutex<HashMap<u32, Arc<Source>>>,
    views: Mutex<HashMap<u32, (Decoder, Pool)>>,
    screen: Box<dyn Screen>,
}

/// Frames sent but not yet shown: two are enough to never stall.
const MAX_IN_FLIGHT: u32 = 2;

impl Video {
    /// The two computers use different numbers: one has an odd `first`, the other an even one.
    pub fn new(screen: impl Screen, first: u32) -> Arc<Video> {
        Arc::new(Video {
            tx: Mutex::default(),
            ids: AtomicU32::new(first),
            sources: Mutex::default(),
            views: Mutex::default(),
            screen: Box::new(screen),
        })
    }

    pub fn attach(&self, id: u32, tx: Sender) {
        self.reset();
        *self.tx.lock().unwrap() = Some((id, tx));
    }
    pub fn detach(&self, id: u32) {
        let mut tx = self.tx.lock().unwrap();
        if tx.as_ref().is_some_and(|t| t.0 == id) {
            *tx = None;
            drop(tx);
            self.reset();
        }
    }
    pub fn is_current(&self, id: u32) -> bool {
        self.tx.lock().unwrap().as_ref().is_some_and(|t| t.0 == id)
    }
    pub fn ready(&self) -> bool {
        self.tx.lock().unwrap().is_some()
    }
    fn reset(&self) {
        for (_, s) in self.sources.lock().unwrap().drain() {
            s.slot.close();
        }
        let views: Vec<u32> = self.views.lock().unwrap().drain().map(|v| v.0).collect();
        for id in views {
            self.screen.unview(id);
        }
    }
    fn send(&self, m: Msg) -> bool {
        let tx = self.tx.lock().unwrap().as_ref().map(|t| t.1.clone());
        tx.is_some_and(|tx| tx.send(m).is_ok())
    }

    // --- Computer running the app ---

    pub fn start(self: &Arc<Self>, win: Win, frame: Frame) -> Result<(), String> {
        if !self.ready() {
            return Err("The other computer isn't connected".into());
        }
        if self.sources.lock().unwrap().values().any(|s| s.win == win) {
            return Err("This window is already being streamed".into());
        }
        let (title, w, h) = self.screen.describe(win).ok_or("The window is gone")?;
        let slot = Arc::new(Slot::default());
        self.screen.capture(win, slot.clone())?;
        let id = self.ids.fetch_add(2, Ordering::Relaxed);
        let s = Arc::new(Source { win, slot, sent: Mutex::default(), delay: Mutex::default() });
        self.sources.lock().unwrap().insert(id, s.clone());
        crate::log!("Streaming a window.");
        self.send(Msg::ViewOpen { id, title, w, h, frame });
        let me = self.clone();
        thread::spawn(move || {
            if let Err(e) = me.encode(id, &s) {
                crate::log!("Stream stopped: {e}");
            }
            s.slot.close();
            let (sum, n) = *s.delay.lock().unwrap();
            if n > 0 {
                crate::log!("Stream ended: {n} frames, average delay {:.0} ms.", sum / n as f64);
            }
            if me.sources.lock().unwrap().remove(&id).is_some() {
                me.send(Msg::ViewClose { id });
            }
        });
        Ok(())
    }

    /// Average delay of a stream in progress, from encoding to acknowledgement.
    pub fn delay(&self) -> Option<(f64, u32)> {
        let s = self.sources.lock().unwrap();
        s.values().map(|s| *s.delay.lock().unwrap()).find(|d| d.1 > 0).map(|(sum, n)| (sum / n as f64, n))
    }

    fn encode(&self, id: u32, s: &Source) -> Result<(), String> {
        let mut enc: Option<(Encoder, (usize, usize))> = None;
        let mut last: Option<Image> = None;
        let mut yuv = Nv12::default();
        let (mut refine, mut seq, mut failures) = (0, 0u32, 0);
        loop {
            let (image, key) = {
                let mut st = s.slot.state.lock().unwrap();
                loop {
                    if st.closed {
                        return Ok(());
                    }
                    let free = st.in_flight < MAX_IN_FLIGHT;
                    if free && (st.image.is_some() || (st.key && last.is_some())) {
                        break;
                    }
                    // When nothing moves, the last frame is refined: text gets sharp again.
                    let wait = if refine > 0 && free { 60 } else { 1000 };
                    let (g, t) = s.slot.ring.wait_timeout(st, Duration::from_millis(wait)).unwrap();
                    st = g;
                    if t.timed_out() && refine > 0 && st.in_flight < MAX_IN_FLIGHT && st.image.is_none() {
                        break;
                    }
                }
                st.in_flight += 1;
                (st.image.take(), std::mem::take(&mut st.key))
            };
            let start = Instant::now();
            match image {
                Some(i) => {
                    refine = 6;
                    last = Some(i);
                }
                None => refine -= (refine > 0) as i32,
            }
            let Some(img) = &last else { continue };
            let dim = (img.w & !1, img.h & !1);
            if dim.0 < MIN || dim.1 < MIN {
                s.slot.state.lock().unwrap().in_flight -= 1;
                continue;
            }
            if enc.as_ref().is_none_or(|e| e.1 != dim) {
                // Free the old one first: graphics cards only handle a few at a time.
                drop(enc.take());
                let e = Encoder::new(dim.0, dim.1)?;
                enc = Some((e, dim));
            }
            yuv.fill(img);
            let data = match enc.as_mut().unwrap().0.encode(&yuv, key) {
                Ok(d) => d,
                Err(e) => {
                    // For instance the graphics driver restarted: start over.
                    failures += 1;
                    if failures > 3 {
                        return Err(e);
                    }
                    enc = None;
                    let mut st = s.slot.state.lock().unwrap();
                    st.in_flight -= 1;
                    st.key = true;
                    continue;
                }
            };
            if data.is_empty() {
                s.slot.state.lock().unwrap().in_flight -= 1;
                continue;
            }
            failures = 0;
            seq = seq.wrapping_add(1);
            s.sent.lock().unwrap().insert(seq, start);
            if !self.send(Msg::ViewFrame { id, seq, data }) {
                return Err("connection lost".into());
            }
        }
    }

    // --- Messages from the other computer ---

    fn source(&self, id: u32) -> Option<Arc<Source>> {
        self.sources.lock().unwrap().get(&id).cloned()
    }

    pub fn message(self: &Arc<Self>, m: Msg) {
        match m {
            Msg::ViewOpen { id, title, w, h, frame } => {
                let ok = [w, h, frame.x, frame.y].iter().all(|v| v.is_finite()) && w >= 1.0 && h >= 1.0;
                let r = Decoder::new().and_then(|d| {
                    self.views.lock().unwrap().insert(id, (d, Pool::default()));
                    if !ok {
                        return Err("invalid size".into());
                    }
                    self.screen.view(self, id, &title, (w, h), frame)
                });
                if let Err(e) = r {
                    crate::log!("Window not shown: {e}");
                    self.close_view(id);
                }
            }
            Msg::ViewFrame { id, seq, data } => {
                let mut views = self.views.lock().unwrap();
                let Some((d, pool)) = views.get_mut(&id) else { return };
                let image = match d.decode(&data) {
                    Ok(y) => y.map(|y| y.to_image(pool)),
                    Err(e) => {
                        crate::log!("Invalid frame: {e}");
                        self.send(Msg::ViewKey { id });
                        None
                    }
                };
                drop(views);
                if let Some(i) = image {
                    self.screen.show(id, i);
                }
                self.send(Msg::ViewAck { id, seq });
            }
            Msg::ViewAck { id, seq } => {
                let Some(s) = self.source(id) else { return };
                let Some(t) = s.sent.lock().unwrap().remove(&seq) else { return };
                let mut d = s.delay.lock().unwrap();
                *d = (d.0 + t.elapsed().as_secs_f64() * 1000.0, d.1 + 1);
                let mut st = s.slot.state.lock().unwrap();
                st.in_flight = st.in_flight.saturating_sub(1);
                s.slot.ring.notify_all();
            }
            Msg::ViewKey { id } => {
                if let Some(s) = self.source(id) {
                    s.slot.state.lock().unwrap().key = true;
                    s.slot.ring.notify_all();
                }
            }
            Msg::ViewSize { id, w, h, scale } => {
                if let Some(s) = self.source(id)
                    && w.is_finite()
                    && h.is_finite()
                    && (0.5..=4.0).contains(&scale)
                {
                    self.screen.resize(s.win, w.clamp(100.0, 8000.0), h.clamp(60.0, 8000.0), scale);
                }
            }
            Msg::ViewInput { id, input } => {
                if let Some(s) = self.source(id) {
                    self.screen.input(s.win, input);
                }
            }
            Msg::ViewClose { id } => {
                let source = self.sources.lock().unwrap().remove(&id);
                if let Some(s) = source {
                    s.slot.close();
                    self.screen.input(s.win, ViewInput::Focus(false));
                    self.screen.raise(s.win);
                }
                if self.views.lock().unwrap().remove(&id).is_some() {
                    self.screen.unview(id);
                }
            }
            _ => {}
        }
    }

    // --- Computer showing the window ---

    /// From the view: input, size. Never waits: on the Mac it's called by the thread that also
    /// captures input.
    pub fn from_view(&self, m: Msg) {
        if let Some((_, tx)) = &*self.tx.lock().unwrap() {
            let _ = tx.try_send(m);
        }
    }

    /// The view was closed or sent back.
    pub fn close_view(&self, id: u32) {
        if self.views.lock().unwrap().remove(&id).is_some() {
            self.screen.unview(id);
            self.send(Msg::ViewClose { id });
        }
    }
}

static GLOBAL: OnceLock<Arc<Video>> = OnceLock::new();

/// This program's streams, used by the rest of the app.
pub fn set_global(v: Arc<Video>) {
    let _ = GLOBAL.set(v);
}
pub fn global() -> Option<&'static Arc<Video>> {
    GLOBAL.get()
}

/// Rectangle the image takes up in a view, undistorted: (x, y, w, h).
pub fn fit((vw, vh): (f64, f64), (iw, ih): (f64, f64)) -> (f64, f64, f64, f64) {
    let k = (vw / iw.max(1.0)).min(vh / ih.max(1.0));
    let (w, h) = (iw * k, ih * k);
    ((vw - w) / 2.0, (vh - h) / 2.0, w, h)
}

/// Point in the view -> fraction of the image.
pub fn place(p: (f64, f64), view: (f64, f64), image: (f64, f64)) -> (f64, f64) {
    let (x, y, w, h) = fit(view, image);
    (((p.0 - x) / w.max(1.0)).clamp(0.0, 1.0), ((p.1 - y) / h.max(1.0)).clamp(0.0, 1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fake screen: produces a frame and records what is shown.
    #[derive(Clone, Default)]
    struct Fake {
        slot: Arc<Mutex<Option<Arc<Slot>>>>,
        shown: Arc<Mutex<Vec<Image>>>,
        log: Arc<Mutex<Vec<String>>>,
    }
    impl Fake {
        fn log(&self, s: String) {
            self.log.lock().unwrap().push(s);
        }
        fn has(&self, s: &str) -> bool {
            self.log.lock().unwrap().iter().any(|l| l == s)
        }
    }
    impl Screen for Fake {
        fn capture(&self, _: Win, slot: Arc<Slot>) -> Result<(), String> {
            *self.slot.lock().unwrap() = Some(slot);
            Ok(())
        }
        fn describe(&self, _: Win) -> Option<(String, f64, f64)> {
            Some(("test".into(), 640.0, 400.0))
        }
        fn input(&self, w: Win, i: ViewInput) {
            self.log(format!("{w} {i:?}"));
        }
        fn resize(&self, _: Win, w: f64, h: f64, _: f64) {
            self.log(format!("size {w}x{h}"));
        }
        fn raise(&self, w: Win) {
            self.log(format!("front {w}"));
        }
        fn view(&self, _: &Arc<Video>, id: u32, t: &str, _: (f64, f64), _: Frame) -> Result<(), String> {
            self.log(format!("open {id} {t}"));
            Ok(())
        }
        fn show(&self, _: u32, i: Image) {
            self.shown.lock().unwrap().push(i);
        }
        fn unview(&self, id: u32) {
            self.log(format!("close {id}"));
        }
    }

    fn until(what: &str, f: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !f() {
            assert!(Instant::now() < end, "timed out: {what}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// A different colour in each corner, in BGRA.
    fn corners(w: usize, h: usize) -> Image {
        let c = [[20, 40, 230], [30, 200, 40], [220, 60, 30], [245, 245, 245]];
        let data = (0..w * h).flat_map(|i| {
            let k = c[(i % w >= w / 2) as usize + 2 * (i / w >= h / 2) as usize];
            [k[0], k[1], k[2], 255]
        });
        Image::new(w, h, data.collect())
    }

    #[test]
    fn full_stream() {
        let (fa, fb) = (Fake::default(), Fake::default());
        let (a, b) = (Video::new(fa.clone(), 1), Video::new(fb.clone(), 2));
        let (ta, ra) = std::sync::mpsc::sync_channel(64);
        let (tb, rb) = std::sync::mpsc::sync_channel(64);
        a.attach(1, ta);
        b.attach(1, tb);
        let (a2, b2) = (a.clone(), b.clone());
        thread::spawn(move || ra.iter().for_each(|m| b2.message(m)));
        thread::spawn(move || rb.iter().for_each(|m| a2.message(m)));

        a.start(42, Frame { x: 0.0, y: 0.0, w: 0.5, h: 0.5 }).unwrap();
        assert!(a.start(42, Frame { x: 0.0, y: 0.0, w: 0.5, h: 0.5 }).is_err(), "only once");
        let slot = fa.slot.lock().unwrap().clone().unwrap();
        // Odd sizes: at most one pixel is lost.
        slot.put(corners(641, 401));
        until("frame", || !fb.shown.lock().unwrap().is_empty());
        until("refining when still", || fb.shown.lock().unwrap().len() >= 5);
        let img = fb.shown.lock().unwrap().last().unwrap().clone();
        assert_eq!((img.w, img.h), (640, 400));
        // BGRA out: red, green, blue, white.
        for ((x, y), want) in [
            ((100, 100), [20, 40, 230]),
            ((500, 100), [30, 200, 40]),
            ((100, 300), [220, 60, 30]),
            ((500, 300), [245; 3]),
        ] {
            let p = &img.data[(y * 640 + x) * 4..][..3];
            assert!(p.iter().zip(want).all(|(a, b)| (*a as i32 - b).abs() < 8), "{p:?} instead of {want:?}");
        }
        // Size change halfway through.
        slot.put(corners(800, 600));
        until("new size", || fb.shown.lock().unwrap().last().unwrap().w == 800);
        // The receiver asks for a key frame and gets it.
        until("at rest", || slot.state.lock().unwrap().in_flight == 0);
        let n = fb.shown.lock().unwrap().len();
        b.from_view(Msg::ViewKey { id: 1 });
        until("key frame", || fb.shown.lock().unwrap().len() > n);

        b.from_view(Msg::ViewInput { id: 1, input: ViewInput::Focus(true) });
        b.from_view(Msg::ViewSize { id: 1, w: 900.0, h: 500.0, scale: 1.0 });
        until("input", || fa.has("42 Focus(true)") && fa.has("size 900x500"));
        assert!(a.delay().unwrap().0 < 200.0);

        // Closing the view stops capture and brings the window back to the front.
        b.close_view(1);
        until("end", || slot.is_closed() && fa.has("front 42") && fb.has("close 1"));
        // If the connection drops, the view disappears.
        a.start(43, Frame { x: 0.0, y: 0.0, w: 0.5, h: 0.5 }).unwrap();
        until("reopening", || fb.has("open 3 test"));
        b.detach(1);
        assert!(fb.has("close 3"));
    }

    #[test]
    fn position_with_bars() {
        assert_eq!(fit((200.0, 100.0), (100.0, 100.0)), (50.0, 0.0, 100.0, 100.0));
        assert_eq!(place((100.0, 25.0), (200.0, 100.0), (100.0, 100.0)), (0.5, 0.25));
        assert_eq!(place((10.0, 99.0), (200.0, 100.0), (100.0, 100.0)).0, 0.0);
    }
}
