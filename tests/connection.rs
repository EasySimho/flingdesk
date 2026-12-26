//! Full test over the local network: the Mac's server, encryption and the Windows logic.
use flingdesk::{
    bulk::{Bulk, Desk, Dest},
    client::{Client, Injector},
    keymap::CTRL,
    layout::{Layout, Point, Rect, Side},
    net::{self, Host, Sender},
    proto::{Button, Channel, Frame, Key, Kind, Msg},
    reopen::{Content, Target, Win},
};
use std::{
    net::{SocketAddr, TcpListener},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Debug, PartialEq, Clone)]
enum Act {
    Move(Point),
    Button(Button, bool),
    Key(Key, bool),
    Wheel(i32, i32),
    Zone(bool),
    Carry(u32),
    Left(bool),
    Window(bool),
    Dropped(u32, Point),
}
#[derive(Clone, Default)]
struct Fake(Arc<Mutex<Vec<Act>>>, Arc<AtomicBool>, Arc<AtomicBool>);
impl Fake {
    fn log(&self, a: Act) {
        self.0.lock().unwrap().push(a)
    }
    fn take(&self) -> Vec<Act> {
        std::mem::take(&mut self.0.lock().unwrap())
    }
}
impl Injector for Fake {
    fn edge_zone(&mut self, z: Option<Rect>) {
        if z.is_some() {
            self.log(Act::Zone(true))
        }
    }
    fn files_over_edge(&self) -> bool {
        self.1.load(Ordering::Relaxed)
    }
    fn label(&mut self, _: Option<Point>, _: Option<u32>) {}
    fn grab(&mut self, _: Point) {}
    fn window_moving(&self, _: Point) -> bool {
        self.2.load(Ordering::Relaxed)
    }
    fn push_window(&mut self, front: bool, _: bool) {
        self.log(Act::Window(front))
    }
    fn hint(&mut self, _: Point) {}
    fn show_cursor(&mut self, _: bool) {}
    fn left(&mut self, carry: bool) {
        self.log(Act::Left(carry))
    }
    fn begin_carry(&mut self, s: u32) {
        self.log(Act::Carry(s))
    }
    fn dropped(&mut self, s: u32, p: Point) {
        self.log(Act::Dropped(s, p))
    }
    fn layout(&self) -> Layout {
        Layout(vec![Rect { x: 0.0, y: 0.0, w: 1920.0, h: 1080.0 }])
    }
    fn cursor(&self) -> Option<Point> {
        None
    }
    fn move_to(&mut self, p: Point) {
        self.log(Act::Move(p))
    }
    fn button(&mut self, b: Button, d: bool) {
        self.log(Act::Button(b, d))
    }
    fn key(&mut self, k: Key, d: bool) {
        self.log(Act::Key(k, d))
    }
    fn wheel(&mut self, x: i32, y: i32) {
        self.log(Act::Wheel(x, y))
    }
}

enum Ev {
    On(u32, Sender),
    Msg(u32, Msg),
    Off,
}
struct TestHost(Mutex<mpsc::Sender<Ev>>);
impl Host for TestHost {
    fn connected(&self, _: Channel, id: u32, _: SocketAddr, tx: Sender) {
        let _ = self.0.lock().unwrap().send(Ev::On(id, tx));
    }
    fn message(&self, _: Channel, id: u32, m: Msg) {
        let _ = self.0.lock().unwrap().send(Ev::Msg(id, m));
    }
    fn disconnected(&self, _: Channel, _: u32) {
        let _ = self.0.lock().unwrap().send(Ev::Off);
    }
}

const PSK: [u8; 32] = [7; 32];
const WAIT: Duration = Duration::from_secs(5);

fn server() -> (SocketAddr, mpsc::Receiver<Ev>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || net::serve(l, || Some(PSK), Arc::new(TestHost(Mutex::new(tx))), drop));
    (addr, rx)
}
fn windows(addr: SocketAddr) -> (Fake, thread::JoinHandle<()>) {
    let fake = Fake::default();
    let f = fake.clone();
    let h = thread::spawn(move || {
        let (r, tx) = net::connect(addr, &PSK, Channel::Input).unwrap();
        Client::new(f).run(r, tx);
    });
    (fake, h)
}
fn on(rx: &mpsc::Receiver<Ev>) -> (u32, Sender) {
    loop {
        if let Ev::On(id, tx) = rx.recv_timeout(WAIT).expect("no connection") {
            return (id, tx);
        }
    }
}

#[test]
fn round_trip() {
    let (addr, rx) = server();
    let (fake, _h) = windows(addr);
    let (id, tx) = on(&rx);
    let c = Key { scan: 0x2E, ext: false };
    // Ignored: the Mac is still in control.
    tx.send(Msg::Move { dx: 9.0, dy: 9.0 }).unwrap();
    tx.send(Msg::Enter { session: 5, side: Side::Left, frac: 0.5, carry: false }).unwrap();
    tx.send(Msg::Move { dx: 100.0, dy: 10.0 }).unwrap();
    for (key, down) in [(CTRL, true), (c, true), (c, false), (CTRL, false)] {
        tx.send(Msg::Key { key, down }).unwrap();
    }
    // Dragging past the edge stays on Windows; releasing the button lets it leave.
    tx.send(Msg::Button { button: Button::Left, down: true }).unwrap();
    tx.send(Msg::Move { dx: -5000.0, dy: 0.0 }).unwrap();
    tx.send(Msg::Button { button: Button::Left, down: false }).unwrap();
    tx.send(Msg::Wheel { x: 0, y: -120 }).unwrap();
    tx.send(Msg::Move { dx: -5.0, dy: 0.0 }).unwrap();
    let frac = loop {
        match rx.recv_timeout(WAIT).unwrap() {
            Ev::Msg(i, Msg::Leave { session, frac, .. }) => {
                assert_eq!((i, session), (id, 5));
                break frac;
            }
            Ev::Off => panic!("disconnected"),
            _ => {}
        }
    };
    assert!((frac - 550.0 / 1080.0).abs() < 1e-9);
    assert_eq!(
        fake.take(),
        [
            Act::Move((2.0, 540.0)),
            Act::Move((102.0, 550.0)),
            Act::Key(CTRL, true),
            Act::Key(c, true),
            Act::Key(c, false),
            Act::Key(CTRL, false),
            Act::Button(Button::Left, true),
            Act::Zone(true),
            Act::Move((0.0, 550.0)),
            Act::Button(Button::Left, false),
            Act::Wheel(0, -120),
            Act::Left(false),
        ]
    );
}

#[test]
fn losing_the_connection_releases_everything() {
    let (addr, rx) = server();
    let (fake, h) = windows(addr);
    let (_, tx) = on(&rx);
    tx.send(Msg::Enter { session: 1, side: Side::Left, frac: 0.0, carry: false }).unwrap();
    tx.send(Msg::Key { key: CTRL, down: true }).unwrap();
    tx.send(Msg::Button { button: Button::Right, down: true }).unwrap();
    drop(tx);
    h.join().unwrap();
    let acts = fake.take();
    assert!(acts.ends_with(&[Act::Button(Button::Right, false), Act::Key(CTRL, false)]), "{acts:?}");
}

#[test]
fn wrong_secret_is_refused() {
    let (addr, rx) = server();
    assert!(net::connect(addr, &[8; 32], Channel::Input).is_err());
    assert!(rx.recv_timeout(Duration::from_millis(300)).is_err(), "should not have connected");
    // The server stays available to whoever has the right secret.
    let _w = windows(addr);
    on(&rx);
}

#[test]
fn stays_connected_when_idle_and_reconnects() {
    let (addr, rx) = server();
    let _a = windows(addr);
    let (first, _tx) = on(&rx);
    let end = Instant::now() + Duration::from_secs(5);
    while let Ok(e) = rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
        assert!(!matches!(e, Ev::Off), "disconnected while idle");
    }
    let _b = windows(addr);
    assert_ne!(on(&rx).0, first);
}

#[test]
fn drags_files_between_computers() {
    let fake = Fake::default();
    let mut c = Client::new(fake.clone());
    let mv = |dx| Msg::Move { dx, dy: 0.0 };
    // From the Mac: files are dropped on Windows, and until then there's no going back.
    c.handle(Msg::Enter { session: 3, side: Side::Left, frac: 0.0, carry: true });
    assert_eq!(c.handle(mv(-50.0)), None);
    c.handle(mv(100.0));
    c.handle(Msg::Drop { ok: true });
    assert_eq!(fake.take().last(), Some(&Act::Dropped(3, (100.0, 0.0))));
    // From Windows: the strip is ready as soon as a drag starts.
    c.handle(mv(900.0));
    c.handle(Msg::Button { button: Button::Left, down: true });
    c.handle(mv(-100.0));
    assert!(fake.take().contains(&Act::Zone(true)));
    c.handle(mv(-1000.0));
    fake.1.store(true, Ordering::Relaxed);
    let out = c.handle(mv(-100.0));
    assert_eq!(out, Some(Msg::Leave { session: 3, frac: 0.0, carry: true }));
    // First the transfer is announced, then the button is released on the strip.
    assert!(fake.take().ends_with(&[Act::Carry(3), Act::Button(Button::Left, false), Act::Left(true)]));
}

struct TestDesk(PathBuf);
impl Desk for TestDesk {
    fn folder_at(&self, _: Point) -> Option<Dest> {
        Some(Dest { dir: self.0.clone(), reveal: false })
    }
    fn reveal(&self, _: &Path) {}
}
struct BulkHost(Arc<Bulk>);
impl Host for BulkHost {
    fn connected(&self, _: Channel, id: u32, _: SocketAddr, tx: Sender) {
        self.0.attach(id, tx)
    }
    fn message(&self, _: Channel, _: u32, m: Msg) {
        self.0.message(m)
    }
    fn disconnected(&self, _: Channel, id: u32) {
        self.0.detach(id)
    }
}
fn until(what: &str, f: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !f() {
        assert!(Instant::now() < end, "timed out: {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn files_and_folders_over_encrypted_network() {
    use std::fs;
    let base = std::env::temp_dir().join(format!("flingdesk-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let (src, dst) = (base.join("da"), base.join("a"));
    fs::create_dir_all(src.join("album/empty")).unwrap();
    fs::create_dir_all(&dst).unwrap();
    let big: Vec<u8> = (0..20_000_000u32).map(|i| (i.wrapping_mul(2654435761) >> 24) as u8).collect();
    fs::write(src.join("large.bin"), &big).unwrap();
    fs::write(src.join("album/perche\u{300}.txt"), "hello").unwrap();
    fs::write(src.join("album/zero"), "").unwrap();
    fs::write(dst.join("large.bin"), "do not touch").unwrap();

    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let receiver = Bulk::new(base.join("stage-a"), std::env::temp_dir().join("flingdesk-doc"), TestDesk(dst.clone()));
    let host = Arc::new(BulkHost(receiver.clone()));
    thread::spawn(move || net::serve(l, || Some(PSK), host, drop));
    let sender = Bulk::new(base.join("stage-b"), std::env::temp_dir().join("flingdesk-doc"), TestDesk(dst.clone()));
    let (mut r, tx) = net::connect(addr, &PSK, Channel::Bulk).unwrap();
    sender.attach(1, tx);
    thread::spawn(move || while r.recv().is_ok() {});
    until("connection", || receiver.ready());

    // Dropped before the transfer ends.
    let start = Instant::now();
    sender.send_files(7, vec![src.join("large.bin"), src.join("album")], Kind::Drag);
    receiver.dropped(7, (0.0, 0.0));
    until("arrival", || dst.join("large (2).bin").exists() && dst.join("album/zero").exists());
    println!("20 MB in {:?}", start.elapsed());
    assert!(fs::read(dst.join("large (2).bin")).unwrap() == big);
    assert_eq!(fs::read(dst.join("large.bin")).unwrap(), b"do not touch");
    assert_eq!(fs::read(dst.join("album/perch\u{e8}.txt")).unwrap(), b"hello");
    assert!(dst.join("album/empty").is_dir());
    until("cleanup", || !base.join("stage-a/7").exists());

    // Dropped after the end; then a cancelled transfer leaves nothing behind.
    sender.send_files(8, vec![src.join("album/zero")], Kind::Drag);
    thread::sleep(Duration::from_millis(300));
    assert!(!dst.join("zero").exists());
    receiver.dropped(8, (0.0, 0.0));
    until("second arrival", || dst.join("zero").exists());
    sender.send_files(9, vec![src.join("manca.txt")], Kind::Drag);
    receiver.dropped(9, (0.0, 0.0));
    thread::sleep(Duration::from_millis(500));
    until("cancellation", || !base.join("stage-a/9").exists());
    fs::remove_dir_all(&base).unwrap();
}

/// Uses the real clipboard: run it only where it bothers nobody.
#[test]
#[ignore]
fn files_copied_and_pasted() {
    use arboard::Clipboard;
    use std::fs;
    let base = std::env::temp_dir().join(format!("flingdesk-clip-{}", std::process::id()));
    fs::create_dir_all(&base).unwrap();
    let file = base.join("copied è.txt");
    fs::write(&file, "content").unwrap();
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let receiver = Bulk::new(base.join("stage-a"), std::env::temp_dir().join("flingdesk-doc"), TestDesk(base.clone()));
    let host = Arc::new(BulkHost(receiver.clone()));
    thread::spawn(move || net::serve(l, || Some(PSK), host, drop));
    let sender = Bulk::new(base.join("stage-b"), std::env::temp_dir().join("flingdesk-doc"), TestDesk(base.clone()));
    let (mut r, tx) = net::connect(addr, &PSK, Channel::Bulk).unwrap();
    sender.attach(1, tx);
    thread::spawn(move || while r.recv().is_ok() {});
    until("connection", || receiver.ready());
    sender.clip.poll();
    Clipboard::new().unwrap().set().file_list(std::slice::from_ref(&file)).unwrap();
    assert_eq!(sender.clip.poll(), None);
    thread::sleep(Duration::from_millis(600));
    assert!(!base.join("stage-a").exists(), "sent only when moving to the other computer");
    sender.crossed();
    let got = || Clipboard::new().ok()?.get().file_list().ok()?.pop().filter(|p| p.starts_with(base.join("stage-a")));
    until("files on the clipboard", || got().is_some());
    assert_eq!(fs::read(got().unwrap()).unwrap(), b"content");
    Clipboard::new().unwrap().clear().unwrap();
    fs::remove_dir_all(&base).unwrap();
}

#[test]
fn window_pushed_past_the_edge() {
    let fake = Fake::default();
    let mut c = Client::new(fake.clone());
    let mv = |dx| Msg::Move { dx, dy: 0.0 };
    c.handle(Msg::Enter { session: 4, side: Side::Left, frac: 0.0, carry: false });
    c.handle(mv(500.0));
    c.handle(Msg::Button { button: Button::Left, down: true });
    c.handle(mv(-600.0));
    // Selecting text does nothing, however hard you push.
    assert_eq!(c.handle(mv(-900.0)), None);
    fake.2.store(true, Ordering::Relaxed);
    c.handle(mv(5.0));
    assert_eq!(c.handle(mv(-100.0)), None, "a short push isn't enough");
    fake.take();
    let out = c.handle(mv(-100.0));
    assert_eq!(out, Some(Msg::Leave { session: 4, frac: 0.0, carry: false }));
    // First the window goes back to its place, then the button is released.
    assert_eq!(
        fake.take(),
        [
            Act::Zone(true),
            Act::Move((502.0, 0.0)),
            Act::Button(Button::Left, false),
            Act::Window(false),
            Act::Left(false)
        ]
    );
}

#[derive(Clone, Default)]
struct AppDesk {
    show: Arc<Mutex<Option<Content>>>,
    log: Arc<Mutex<Vec<String>>>,
    opened: Arc<Mutex<Option<Target>>>,
}
impl Desk for AppDesk {
    fn folder_at(&self, _: Point) -> Option<Dest> {
        None
    }
    fn reveal(&self, _: &Path) {}
    fn capture(&self, _: Win) -> Result<Content, String> {
        self.show.lock().unwrap().clone().ok_or("nothing".into())
    }
    fn open(&self, t: &Target, _: Frame) -> Result<(), String> {
        *self.opened.lock().unwrap() = Some(t.clone());
        Ok(())
    }
    fn minimize(&self, w: Win) {
        self.log.lock().unwrap().push(format!("minimize {w}"));
    }
    fn stream(&self, w: Win, _: Frame) -> Result<(), String> {
        self.log.lock().unwrap().push(format!("video {w}"));
        Ok(())
    }
}
impl AppDesk {
    fn wait(&self) -> Target {
        until("opening", || self.opened.lock().unwrap().is_some());
        self.opened.lock().unwrap().take().unwrap()
    }
}

struct Pair {
    a: Arc<Bulk>,
    b: Arc<Bulk>,
    da: AppDesk,
    db: AppDesk,
    base: PathBuf,
}
fn pair(name: &str) -> Pair {
    let base = std::env::temp_dir().join(format!("flingdesk-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let (da, db) = (AppDesk::default(), AppDesk::default());
    let a = Bulk::new(base.join("data-a/incoming"), base.join("doc-a"), da.clone());
    let b = Bulk::new(base.join("data-b/incoming"), base.join("doc-b"), db.clone());
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let host = Arc::new(BulkHost(a.clone()));
    thread::spawn(move || net::serve(l, || Some(PSK), host, drop));
    let (mut r, tx) = net::connect(addr, &PSK, Channel::Bulk).unwrap();
    b.attach(1, tx);
    let b2 = b.clone();
    thread::spawn(move || {
        while let Ok(m) = r.recv() {
            b2.message(m)
        }
    });
    until("connection", || a.ready());
    Pair { a, b, da, db, base }
}
const F: Frame = Frame { x: 0.1, y: 0.1, w: 0.5, h: 0.5 };

#[test]
fn document_opened_edited_and_sent_back() {
    use std::fs;
    let p = pair("document");
    let orig = p.base.join("report.txt");
    fs::write(&orig, "one").unwrap();
    thread::spawn({
        let b = p.b.clone();
        move || b.watch_documents()
    });
    *p.da.show.lock().unwrap() = Some(Content::Document(orig.clone()));
    p.a.push_window(42, F, false);
    let copy = p.base.join("doc-b/report.txt");
    assert_eq!(p.db.wait(), Target::Document(copy.clone()));
    assert_eq!(fs::read(&copy).unwrap(), b"one");
    until("minimising", || *p.da.log.lock().unwrap() == ["minimize 42"]);

    // The edit goes back into the original and the previous version can be recovered.
    fs::write(&copy, "two").unwrap();
    until("return", || fs::read(&orig).unwrap() == b"two");
    let old: Vec<_> = fs::read_dir(p.base.join("data-a/versions")).unwrap().flatten().collect();
    assert_eq!((old.len(), fs::read(old[0].path()).unwrap()), (1, b"one".to_vec()));

    // Sending the copy's window back opens the original, already up to date.
    fs::write(&copy, "three").unwrap();
    *p.db.show.lock().unwrap() = Some(Content::Document(copy.clone()));
    p.b.push_window(7, F, false);
    assert_eq!(p.da.wait(), Target::Document(orig.clone()));
    assert_eq!(fs::read(&orig).unwrap(), b"three");

    // Changed on both: nothing is lost.
    thread::sleep(Duration::from_millis(200));
    fs::write(&orig, "mine").unwrap();
    fs::write(&copy, "yours").unwrap();
    let both = p.base.join("report (other computer).txt");
    until("separate copy", || both.exists());
    assert_eq!((fs::read(&orig).unwrap(), fs::read(&both).unwrap()), (b"mine".to_vec(), b"yours".to_vec()));
    // Reopening the original updates the copy: its version is already safe.
    thread::sleep(Duration::from_millis(200));
    p.a.push_window(43, F, false);
    assert_eq!(p.db.wait(), Target::Document(copy.clone()));
    assert_eq!((fs::read(&copy).unwrap(), fs::read(&both).unwrap()), (b"mine".to_vec(), b"yours".to_vec()));

    // Edited while disconnected: the copy must not be overwritten.
    p.b.detach(1);
    fs::write(&copy, "alone").unwrap();
    let (tx, _rx) = mpsc::sync_channel(100);
    p.b.attach(2, tx);
    let link = fs::read_to_string(p.base.join("data-b/links.toml")).unwrap();
    let link = link.lines().find_map(|l| l.strip_prefix("id = ")).unwrap().parse().unwrap();
    p.b.message(Msg::FilesBegin { id: 5, kind: Kind::Open { frame: F, link }, title: Default::default() });
    p.b.message(Msg::File { id: 5, path: vec!["report.txt".into()], mtime: None });
    p.b.message(Msg::Data { id: 5, bytes: b"new".to_vec() });
    p.b.message(Msg::FileEnd { id: 5, size: 3 });
    p.b.message(Msg::FilesEnd { id: 5 });
    assert_eq!(p.db.wait(), Target::Document(p.base.join("doc-b/report (2).txt")));
    assert_eq!(fs::read(&copy).unwrap(), b"alone");
    fs::remove_dir_all(&p.base).unwrap();
}

#[test]
fn what_cannot_reopen_is_streamed() {
    let p = pair("video");
    let done = |l: &str| p.da.log.lock().unwrap().iter().any(|x| x == l);
    // The app isn't one we recognise.
    p.a.push_window(8, F, false);
    until("streaming", || done("video 8"));
    // Explicit request, even if it could be reopened.
    *p.da.show.lock().unwrap() = Some(Content::Web { browser: "chrome".into(), urls: vec!["https://a.it".into()] });
    p.a.push_window(9, F, true);
    until("streaming on request", || done("video 9"));
    assert!(p.db.opened.lock().unwrap().is_none());
    p.a.push_window(10, F, false);
    p.db.wait();
    until("minimising", || done("minimize 10"));
    assert!(!done("video 10"));
    std::fs::remove_dir_all(&p.base).unwrap();
}

/// Folder with a large file, seen from the other computer. `None` if it doesn't open.
fn shared_folder(name: &str) -> (Pair, u16, Vec<String>, Vec<u8>) {
    use std::fs;
    let p = pair(name);
    let dir = p.base.join("My things");
    fs::create_dir_all(dir.join("però & more")).unwrap();
    let big: Vec<u8> = (0..3_000_000u32).map(|i| (i.wrapping_mul(2654435761) >> 24) as u8).collect();
    fs::write(dir.join("però & more/large.bin"), &big).unwrap();
    fs::write(dir.join("hello.txt"), "hello").unwrap();
    *p.da.show.lock().unwrap() = Some(Content::Folder(dir));
    p.a.push_window(1, F, false);
    let Target::Folder { port, path, name } = p.db.wait() else { panic!() };
    assert_eq!(name, "My things");
    (p, port, path, big)
}

#[test]
fn remote_folder() {
    use std::io::{Read, Write};
    let (p, port, path, big) = shared_folder("folder");
    let ask = |head: String| {
        let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(s, "{head}Host: x\r\n\r\n").unwrap();
        s.shutdown(std::net::Shutdown::Write).unwrap();
        let mut b = vec![];
        s.read_to_end(&mut b).unwrap();
        let i = b.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        (String::from_utf8(b[..i].to_vec()).unwrap(), b[i + 4..].to_vec())
    };
    let root = format!("/{}/{}", path[0], path[1]);
    let (h, b) = ask(format!("PROPFIND {root}/ HTTP/1.1\r\nDepth: 1\r\n"));
    let b = String::from_utf8(b).unwrap();
    assert!(
        h.starts_with("HTTP/1.1 207") && b.contains("hello.txt") && b.contains("per%C3%B2%20%26%20more/"),
        "{h} {b}"
    );
    let f = format!("{root}/per%C3%B2%20%26%20more/large.bin");
    assert!(ask(format!("GET {f} HTTP/1.1\r\n")).1 == big);
    let (h, b) = ask(format!("GET {f} HTTP/1.1\r\nRange: bytes=1000-1999\r\n"));
    assert!(h.contains("206") && b == big[1000..2000]);
    assert!(ask(format!("GET /sbagliato/{}/hello.txt HTTP/1.1\r\n", path[1])).0.contains("404"));
    assert!(ask(format!("GET {root}/%2e%2e/data-a HTTP/1.1\r\n")).0.contains("404"));
    assert!(ask(format!("PUT {root}/hello.txt HTTP/1.1\r\n")).0.contains("403"));
    std::fs::remove_dir_all(&p.base).unwrap();
}

/// Really uses Finder or File Explorer: run it by hand.
#[test]
#[ignore]
fn folder_as_a_drive() {
    let (p, port, path, big) = shared_folder("drive");
    #[cfg(target_os = "macos")]
    let dir = flingdesk::mac_apps::mount(port, &path, "My things").unwrap();
    #[cfg(windows)]
    let dir = PathBuf::from(flingdesk::win_apps::remote_folder(port, &path).unwrap());
    let mut n: Vec<_> =
        std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().into_string().unwrap()).collect();
    n.sort();
    assert_eq!(n.len(), 2, "{n:?}");
    assert!(std::fs::read(dir.join("però & more/large.bin")).unwrap() == big);
    assert!(std::fs::write(dir.join("new.txt"), "x").is_err(), "must be read-only");
    #[cfg(target_os = "macos")]
    assert!(std::process::Command::new("umount").arg(&dir).status().unwrap().success());
    std::fs::remove_dir_all(&p.base).unwrap();
}
