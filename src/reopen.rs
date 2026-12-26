//! Windows that reopen on the other computer.
use crate::{
    bulk::{Bulk, Label},
    dav,
    proto::{Entry, Frame, FsData, FsOp, Kind, Msg, Open, Project},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// The system's window number (CGWindowID or HWND).
pub type Win = u64;

/// What a window on this computer is showing.
#[derive(Debug, Clone, PartialEq)]
pub enum Content {
    Web { browser: String, urls: Vec<String> },
    Folder(PathBuf),
    Document(PathBuf),
    Project(Project),
}

/// What to open on this computer.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    Web {
        browser: String,
        urls: Vec<String>,
    },
    Document(PathBuf),
    /// Remote folder served by `dav` on this port.
    Folder {
        port: u16,
        path: Vec<String>,
        name: String,
    },
    Project(Project),
}

/// Document present on both computers. `hash` is the last version they shared.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Link {
    id: u32,
    path: PathBuf,
    hash: String,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Links {
    /// Originals from this computer, open on the other.
    originals: Vec<Link>,
    /// Copies of the other computer's documents.
    copies: Vec<Link>,
}

pub struct Reopen {
    /// Flingdesk's data folder.
    data: PathBuf,
    /// User-visible folder for the documents we receive.
    docs: PathBuf,
    ids: AtomicU32,
    windows: Mutex<HashMap<u32, (Win, Frame)>>,
    note: Mutex<Option<(Label, Instant)>>,
    shares: Mutex<Vec<PathBuf>>,
    calls: Mutex<HashMap<u32, mpsc::Sender<Result<FsData, String>>>>,
    server: Mutex<Option<(u16, String)>>,
    links: Mutex<Links>,
    /// Edits sent since connecting.
    sent: Mutex<HashMap<u32, String>>,
}

const NOTE_FOR: Duration = Duration::from_secs(5);
pub(crate) const OPEN_BIT: u32 = 1 << 30;

fn hash(p: &Path) -> io::Result<String> {
    let mut h = Sha256::new();
    let mut f = File::open(p)?;
    let mut b = vec![0; 256 * 1024];
    loop {
        let n = f.read(&mut b)?;
        if n == 0 {
            return Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect());
        }
        h.update(&b[..n]);
    }
}

fn random() -> u32 {
    let mut b = [0; 4];
    getrandom::fill(&mut b).expect("no random generator available");
    u32::from_le_bytes(b)
}

impl Reopen {
    pub fn new(data: PathBuf, docs: PathBuf) -> Reopen {
        let links = fs::read_to_string(data.join("links.toml")).ok().and_then(|s| toml::from_str(&s).ok());
        Reopen {
            data,
            docs,
            ids: AtomicU32::new(0),
            windows: Mutex::default(),
            note: Mutex::default(),
            shares: Mutex::default(),
            calls: Mutex::default(),
            server: Mutex::default(),
            links: Mutex::new(links.unwrap_or_default()),
            sent: Mutex::default(),
        }
    }

    fn save(&self, l: &Links) {
        let r = toml::to_string(l).map_err(io::Error::other).and_then(|s| {
            fs::create_dir_all(&self.data)?;
            fs::write(self.data.join("links.toml"), s)
        });
        if let Err(e) = r {
            crate::log!("List of linked documents not saved: {e}");
        }
    }

    pub(crate) fn reset(&self) {
        // Whoever is waiting for a reply gets an error right away.
        self.calls.lock().unwrap().clear();
        self.windows.lock().unwrap().clear();
        self.shares.lock().unwrap().clear();
        self.sent.lock().unwrap().clear();
    }

    pub(crate) fn note_label(&self) -> Option<Label> {
        let n = self.note.lock().unwrap();
        n.as_ref().filter(|n| n.1.elapsed() < NOTE_FOR).map(|n| n.0.clone())
    }

    fn note(&self, text: &str) {
        *self.note.lock().unwrap() = Some((Label { text: text.into(), ..Label::default() }, Instant::now()));
    }
}

/// Web pages only: never local files or special addresses.
fn web(urls: Vec<String>) -> Vec<String> {
    let ok = |u: &String| {
        let l = u.to_ascii_lowercase();
        (l.starts_with("https://") || l.starts_with("http://"))
            && !u.chars().any(|c| c.is_control() || c.is_whitespace() || c == '"')
    };
    urls.into_iter().filter(ok).take(40).collect()
}

/// Types that run something when opened: show them in their folder without opening them.
pub fn runs_code(p: &Path) -> bool {
    const EXT: &[&str] = &[
        "exe",
        "msi",
        "msix",
        "appx",
        "bat",
        "cmd",
        "com",
        "scr",
        "pif",
        "ps1",
        "vbs",
        "vbe",
        "js",
        "jse",
        "wsf",
        "wsh",
        "hta",
        "lnk",
        "url",
        "reg",
        "cpl",
        "jar",
        "app",
        "command",
        "tool",
        "sh",
        "zsh",
        "bash",
        "py",
        "scpt",
        "applescript",
        "workflow",
        "pkg",
        "dmg",
        "terminal",
        "inetloc",
        "webloc",
        "fileloc",
        "iso",
        "vhd",
        "vhdx",
        "chm",
        "msc",
        "settingcontent-ms",
    ];
    p.extension().is_none_or(|e| EXT.contains(&e.to_string_lossy().to_ascii_lowercase().as_str()))
}

impl Bulk {
    /// Shows a message next to the cursor for a few seconds.
    pub fn notice(&self, text: &str) {
        self.re.note(text)
    }

    // --- Computer the window leaves from ---

    /// `video`: streams the window even if it could be reopened.
    pub fn push_window(self: &Arc<Self>, win: Win, frame: Frame, video: bool) {
        let me = self.clone();
        thread::spawn(move || {
            // A view pushed back simply returns to the original app.
            if me.desk.send_back(win) {
                return;
            }
            me.send(Msg::Note { text: "Opening the window...".into() });
            let r = if video { Err(String::new()) } else { me.send_window(win, frame) };
            // What can't be reopened is streamed as video.
            if let Err(e) = r.or_else(|_| me.desk.stream(win, frame)) {
                crate::log!("Window not sent: {e}");
                me.send(Msg::Note { text: e });
            }
        });
    }

    fn send_window(self: &Arc<Self>, win: Win, frame: Frame) -> Result<(), String> {
        let content = self.desk.capture(win)?;
        let id = OPEN_BIT | (self.re.ids.fetch_add(1, Ordering::Relaxed) & (OPEN_BIT - 1));
        let what = match content {
            Content::Web { browser, urls } => {
                let urls = web(urls);
                if urls.is_empty() {
                    return Err("No web page to reopen".into());
                }
                Open::Web { browser, urls }
            }
            Content::Project(p) => Open::Project(p),
            Content::Folder(p) => {
                let name = p.file_name().map_or("Disco".into(), |n| n.to_string_lossy().into_owned());
                let mut s = self.re.shares.lock().unwrap();
                let share = s.iter().position(|x| *x == p).unwrap_or_else(|| {
                    s.push(p);
                    s.len() - 1
                });
                Open::Folder { share: share as u32, name }
            }
            Content::Document(p) => {
                let e = |e: io::Error| format!("Can't read the document: {e}");
                let copy = self.re.links.lock().unwrap().copies.iter().find(|l| l.path == p).map(|l| l.id);
                self.re.windows.lock().unwrap().insert(id, (win, frame));
                if let Some(link) = copy {
                    // It's a copy of a document from the other computer: the original opens there.
                    self.sync_copies(Some(link));
                    self.send(Msg::Open { id, what: Open::Original { link }, frame });
                    return Ok(());
                }
                let link = if p.is_dir() {
                    0
                } else {
                    let h = hash(&p).map_err(e)?;
                    let mut l = self.re.links.lock().unwrap();
                    let n = match l.originals.iter_mut().find(|l| l.path == p) {
                        Some(x) => {
                            x.hash = h;
                            x.id
                        }
                        None => {
                            let n = random() | 1;
                            l.originals.push(Link { id: n, path: p.clone(), hash: h });
                            n
                        }
                    };
                    self.re.save(&l);
                    n
                };
                self.send_files(id, vec![p], Kind::Open { frame, link });
                return Ok(());
            }
        };
        self.re.windows.lock().unwrap().insert(id, (win, frame));
        if self.send(Msg::Open { id, what, frame }) { Ok(()) } else { Err("The other computer isn't connected".into()) }
    }

    fn opened(&self, id: u32, ok: bool) {
        // The original window is minimised only if it opened on the other side.
        let Some((w, frame)) = self.re.windows.lock().unwrap().remove(&id) else { return };
        if ok {
            self.desk.minimize(w);
        } else if let Err(e) = self.desk.stream(w, frame) {
            crate::log!("Window not streamed: {e}");
            self.send(Msg::Note { text: e });
        }
    }

    // --- Computer the window opens on ---

    fn open(self: &Arc<Self>, id: u32, what: Open, frame: Frame) {
        let r = match what {
            Open::Web { browser, urls } => match web(urls) {
                u if u.is_empty() => Err("No web page to reopen".into()),
                urls => self.desk.open(&Target::Web { browser, urls }, frame),
            },
            Open::Project(p) => self.desk.open(&Target::Project(p), frame),
            Open::Folder { share, name } => {
                self.dav().map_err(|e| format!("Folder not available: {e}")).and_then(|(port, token)| {
                    let path = vec![token, share.to_string()];
                    self.desk.open(&Target::Folder { port, path, name }, frame)
                })
            }
            Open::Original { link } => {
                let p = self.re.links.lock().unwrap().originals.iter().find(|l| l.id == link).map(|l| l.path.clone());
                match p.filter(|p| p.exists()) {
                    Some(p) => self.desk.open(&Target::Document(p), frame),
                    None => Err("The original is gone".into()),
                }
            }
        };
        self.report(id, r);
    }

    fn report(&self, id: u32, r: Result<(), String>) {
        match &r {
            Ok(()) => *self.re.note.lock().unwrap() = None,
            Err(e) => self.re.note(e),
        }
        self.send(Msg::OpenDone { id, ok: r.is_ok() });
    }

    /// A complete document has arrived in `stage`.
    pub(crate) fn finish_open(self: &Arc<Self>, id: u32, stage: PathBuf, frame: Frame, link: u32) {
        let me = self.clone();
        thread::spawn(move || {
            let r = me.store(&stage, link).map_err(|e| format!("Document not saved: {e}"));
            let _ = fs::remove_dir_all(&stage);
            me.report(id, r.and_then(|p| me.desk.open(&Target::Document(p), frame)));
        });
    }

    fn store(&self, stage: &Path, link: u32) -> io::Result<PathBuf> {
        fs::create_dir_all(&self.re.docs)?;
        let new = fs::read_dir(stage)?.next().ok_or_else(|| io::Error::other("empty"))??.path();
        if link == 0 {
            return crate::bulk::place(stage, &self.re.docs).map(|mut v| v.remove(0));
        }
        let h = hash(&new)?;
        let mut l = self.re.links.lock().unwrap();
        // The earlier copy is updated only if nobody edited it here.
        let old = l.copies.iter().find(|c| c.id == link).filter(|c| hash(&c.path).is_ok_and(|x| x == c.hash || x == h));
        let path = match old.map(|c| c.path.clone()) {
            Some(p) if replace(&new, &p).is_ok() => p,
            _ => crate::bulk::place(stage, &self.re.docs)?.remove(0),
        };
        l.copies.retain(|c| c.id != link);
        l.copies.push(Link { id: link, path: path.clone(), hash: h });
        self.re.save(&l);
        Ok(path)
    }

    // --- Edits to received documents ---

    /// Keeps checking the copies and sends back the edited ones.
    pub fn watch_documents(self: Arc<Self>) {
        loop {
            thread::sleep(Duration::from_secs(2));
            if self.ready() {
                self.sync_copies(None);
            }
        }
    }

    fn sync_copies(self: &Arc<Self>, only: Option<u32>) {
        let copies = self.re.links.lock().unwrap().copies.clone();
        for c in copies.into_iter().filter(|c| only.is_none_or(|o| o == c.id)) {
            // Lets a save in progress finish.
            let quiet =
                |p: &Path| Some(fs::metadata(p).ok()?.modified().ok()?.elapsed().ok()? > Duration::from_secs(2));
            let recent =
                |p: &Path| Some(fs::metadata(p).ok()?.modified().ok()?.elapsed().ok()? < Duration::from_secs(8));
            // When idle, files aren't read again: it's enough to look at the ones touched recently,
            // and at all of them once per connection.
            let first = self.first_check(c.id);
            if only.is_none() && !(quiet(&c.path) == Some(true) && (first || recent(&c.path) == Some(true))) {
                continue;
            }
            let Ok(h) = hash(&c.path) else { continue };
            // Already sent, just waiting for confirmation.
            if h == c.hash || self.re.sent.lock().unwrap().insert(c.id, h.clone()) == Some(h) {
                continue;
            }
            let id = OPEN_BIT | (random() & (OPEN_BIT - 1));
            let sent = self.send_files(id, vec![c.path.clone()], Kind::Return { link: c.id });
            if only.is_some() {
                // The original opens afterwards: it must be up to date first.
                let _ = sent.join();
            }
        }
    }

    /// Only once confirmed does the version count as shared: if the connection drops earlier, it's
    /// sent again.
    fn returned(&self, link: u32, hash: String) {
        let mut l = self.re.links.lock().unwrap();
        if let Some(x) = l.copies.iter_mut().find(|x| x.id == link) {
            x.hash = hash;
            self.re.save(&l);
        }
    }

    /// An edited version came back from the computer it was opened on.
    pub(crate) fn finish_return(self: &Arc<Self>, stage: PathBuf, link: u32) {
        let r = self.take_back(&stage, link);
        let _ = fs::remove_dir_all(&stage);
        match r {
            Ok((text, hash)) => {
                self.re.note(&text);
                self.send(Msg::Returned { link, hash });
            }
            Err(e) => self.re.note(&format!("Edit not saved: {e}")),
        }
    }

    fn take_back(&self, stage: &Path, link: u32) -> io::Result<(String, String)> {
        let new = fs::read_dir(stage)?.next().ok_or_else(|| io::Error::other("empty"))??.path();
        let h = hash(&new)?;
        let mut l = self.re.links.lock().unwrap();
        let o = l.originals.iter_mut().find(|o| o.id == link).ok_or_else(|| io::Error::other("unknown document"))?;
        let name = o.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let now = hash(&o.path).ok();
        if now.as_ref() == Some(&h) {
            o.hash = h.clone();
        } else if now.as_ref() == Some(&o.hash) {
            // The previous version can still be recovered.
            let keep = self.re.data.join("versions");
            fs::create_dir_all(&keep)?;
            let t = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
            fs::copy(&o.path, keep.join(format!("{t} {name}")))?;
            replace(&new, &o.path)?;
            o.hash = h.clone();
        } else {
            // Changed here too (or moved): keep both.
            let dir = o.path.parent().filter(|p| p.is_dir()).unwrap_or(&self.re.docs).to_path_buf();
            fs::create_dir_all(&dir)?;
            let p = Path::new(&name);
            let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
            let other = format!("{} (other computer){ext}", p.file_stem().unwrap_or_default().to_string_lossy());
            let to = crate::bulk::free_name(&dir, &other);
            fs::copy(&new, &to)?;
            return Ok((format!("{name} changed on both computers: saved a separate copy"), h));
        }
        self.re.save(&l);
        Ok((format!("{name} updated with your edits"), h))
    }

    // --- Remote folders ---

    fn dav(self: &Arc<Self>) -> io::Result<(u16, String)> {
        let mut s = self.re.server.lock().unwrap();
        if s.is_none() {
            let token = format!("{:08x}{:08x}{:08x}{:08x}", random(), random(), random(), random());
            *s = Some((dav::start(token.clone(), self.clone())?, token));
        }
        Ok(s.clone().unwrap())
    }

    pub(crate) fn reopen_message(self: &Arc<Self>, m: Msg) {
        let me = self.clone();
        match m {
            Msg::Open { id, what, frame } => {
                thread::spawn(move || me.open(id, what, frame));
            }
            Msg::OpenDone { id, ok } => {
                thread::spawn(move || me.opened(id, ok));
            }
            Msg::Returned { link, hash } => self.returned(link, hash),
            Msg::Note { text } => self.re.note(&text.chars().take(200).collect::<String>()),
            Msg::Fs { call, share, path, op } => {
                thread::spawn(move || {
                    let root = me.re.shares.lock().unwrap().get(share as usize).cloned();
                    let r = root
                        .ok_or("folder not shared".to_string())
                        .and_then(|r| read_fs(&r, &path, op).map_err(|e| e.to_string()));
                    me.send(Msg::FsReply { call, result: r });
                });
            }
            Msg::FsReply { call, result } => {
                if let Some(tx) = self.re.calls.lock().unwrap().remove(&call) {
                    let _ = tx.send(result);
                }
            }
            _ => {}
        }
    }
}

impl dav::Remote for Bulk {
    fn fs(&self, share: u32, path: &[String], op: FsOp) -> Result<FsData, String> {
        let call = self.re.ids.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        self.re.calls.lock().unwrap().insert(call, tx);
        if !self.send(Msg::Fs { call, share, path: path.to_vec(), op }) {
            self.re.calls.lock().unwrap().remove(&call);
            return Err("not connected".into());
        }
        let r = rx.recv_timeout(Duration::from_secs(20));
        self.re.calls.lock().unwrap().remove(&call);
        r.map_err(|_| "no reply".to_string())?
    }
}

/// Replaces `to` in one go: readers see either the old version or the new one.
fn replace(from: &Path, to: &Path) -> io::Result<()> {
    let tmp = to.with_file_name(format!(".flingdesk-{:08x}", random()));
    let r = fs::copy(from, &tmp).and_then(|_| {
        if let Ok(m) = fs::metadata(to) {
            let _ = fs::set_permissions(&tmp, m.permissions());
        }
        fs::rename(&tmp, to)
    });
    if r.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    r
}

fn entry(name: String, m: &fs::Metadata) -> Entry {
    let mtime = m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
    Entry { name, dir: m.is_dir(), size: if m.is_dir() { 0 } else { m.len() }, mtime }
}

/// Reads inside the shared folder, with no way out of it (not even through links).
fn read_fs(root: &Path, path: &[String], op: FsOp) -> io::Result<FsData> {
    let no = || io::Error::other("path not allowed");
    if path.iter().any(|p| {
        p.is_empty() || p == "." || p == ".." || p.contains(['/', '\\', '\0']) || (cfg!(windows) && p.contains(':'))
    }) {
        return Err(no());
    }
    let root = root.canonicalize()?;
    let p = path.iter().fold(root.clone(), |a, b| a.join(b)).canonicalize()?;
    if !p.starts_with(&root) {
        return Err(no());
    }
    match op {
        FsOp::Stat => {
            let name = path
                .last()
                .cloned()
                .unwrap_or_else(|| root.file_name().unwrap_or_default().to_string_lossy().into_owned());
            Ok(FsData::Entries(vec![entry(name, &fs::metadata(&p)?)]))
        }
        FsOp::List => {
            let mut v = vec![];
            for e in fs::read_dir(&p)?.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                // Links leading elsewhere couldn't be opened: hide them.
                let inside = e.path().canonicalize().is_ok_and(|c| c.starts_with(&root));
                if let (true, false, Ok(m)) =
                    (inside, name == ".DS_Store" || name == "desktop.ini", fs::metadata(e.path()))
                {
                    v.push(entry(name, &m));
                }
            }
            Ok(FsData::Entries(v))
        }
        FsOp::Read { offset, len } => {
            let mut f = File::open(&p)?;
            f.seek(SeekFrom::Start(offset))?;
            let mut b = vec![];
            f.take(len.min(4 << 20) as u64).read_to_end(&mut b)?;
            Ok(FsData::Bytes(b))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_pages_only() {
        let u = [
            "https://a.it/x",
            "file:///etc/passwd",
            "--flag",
            "http://b.it",
            "javascript:1",
            "https://a b",
            "chrome://settings",
        ];
        assert_eq!(web(u.map(String::from).to_vec()), ["https://a.it/x", "http://b.it"]);
        assert!(runs_code(Path::new("a.EXE")) && runs_code(Path::new("none")) && !runs_code(Path::new("a.pdf")));
    }

    #[test]
    fn no_way_out_of_the_folder() {
        let t = std::env::temp_dir().join(format!("flingdesk-fs-{}", std::process::id()));
        fs::create_dir_all(t.join("inside/sub")).unwrap();
        fs::write(t.join("secret"), "x").unwrap();
        fs::write(t.join("inside/a.txt"), "hello").unwrap();
        let root = t.join("inside");
        #[cfg(unix)]
        std::os::unix::fs::symlink(t.join("secret"), root.join("link")).unwrap();
        let go = |p: &[&str], op| read_fs(&root, &p.iter().map(|s| s.to_string()).collect::<Vec<_>>(), op);
        assert_eq!(go(&["a.txt"], FsOp::Read { offset: 1, len: 2 }).unwrap(), FsData::Bytes(b"el".into()));
        for bad in [&["..", "secret"][..], &["../secret"], &["link"], &[""], &["sub", "..", "a.txt"]] {
            assert!(go(bad, FsOp::Stat).is_err(), "{bad:?}");
        }
        let Ok(FsData::Entries(l)) = go(&[], FsOp::List) else { panic!() };
        let mut n: Vec<_> = l.iter().map(|e| (e.name.as_str(), e.dir)).collect();
        n.sort();
        assert_eq!(n, [("a.txt", false), ("sub", true)]);
        fs::remove_dir_all(&t).unwrap();
    }
}
