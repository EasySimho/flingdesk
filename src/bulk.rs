//! File and folder transfers. Files land in a staging folder and move to their destination only
//! once complete, never overwriting anything.
use crate::{
    clip::Clip,
    layout::Point,
    net::Sender,
    proto::{Frame, Kind, Msg, Title},
    reopen::{Content, Reopen, Target, Win},
};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use unicode_normalization::UnicodeNormalization;

const CHUNK: usize = 48 * 1024;
/// Clipboard transfer numbers never clash with sessions.
const CLIP_BIT: u32 = 1 << 31;
/// Copying must not start a huge transfer by accident.
const MAX_CLIP_FILES: u64 = 2 << 30;
/// Transfers shorter than this don't show the label.
const SHOW_AFTER: Duration = Duration::from_millis(250);

/// Label next to the cursor.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Label {
    pub text: String,
    pub name: String,
    pub dir: bool,
}

struct Progress {
    title: Title,
    done: u64,
    start: Instant,
    /// Already dropped, or from the clipboard: only what is left matters.
    placed: bool,
}

/// Shortens in the middle, so the extension and percentage stay visible.
fn shorten(name: &str) -> String {
    let c: Vec<char> = name.chars().collect();
    if c.len() <= 20 {
        return name.into();
    }
    c[..10].iter().chain(&['…']).chain(&c[c.len() - 8..]).collect()
}

impl Progress {
    fn label(&self) -> Label {
        let t = &self.title;
        let mut text = shorten(&t.name);
        if t.count > 1 {
            text += &format!(" + {}", t.count - 1);
        }
        if self.placed && t.bytes > 0 {
            text += &format!("  {}%", (self.done.min(t.bytes) * 100) / t.bytes);
        }
        Label { text, name: t.name.clone(), dir: t.dir }
    }
}

/// Destination folder; `reveal` shows it when it isn't the one under the cursor.
#[derive(Debug, Clone, PartialEq)]
pub struct Dest {
    pub dir: PathBuf,
    pub reveal: bool,
}

pub trait Desk: Send + Sync + 'static {
    /// Folder under the point where the files were dropped.
    fn folder_at(&self, p: Point) -> Option<Dest>;
    fn reveal(&self, file: &Path);
    /// What the window is showing; the error is a message for the user.
    fn capture(&self, _: Win) -> Result<Content, String> {
        Err("Window not supported".into())
    }
    fn open(&self, _: &Target, _: Frame) -> Result<(), String> {
        Err("Not supported".into())
    }
    fn minimize(&self, _: Win) {}
    /// Streams the window as video.
    fn stream(&self, _: Win, _: Frame) -> Result<(), String> {
        Err("This app can't reopen on the other side".into())
    }
    /// If the window is a view, closes it: the app goes back to its own computer.
    fn send_back(&self, _: Win) -> bool {
        false
    }
}

#[derive(Default)]
struct Incoming {
    stage: Option<PathBuf>,
    file: Option<(File, PathBuf, u64, Option<u64>)>,
    complete: bool,
    dest: Option<Dest>,
    /// Copied files: the clipboard change number when they started arriving.
    clip: Option<i64>,
    kind: Option<Kind>,
}

pub struct Bulk {
    pub clip: Clip,
    clip_ids: AtomicU32,
    progress: Mutex<BTreeMap<u32, Progress>>,
    tx: Mutex<Option<(u32, Sender)>>,
    incoming: Mutex<HashMap<u32, Incoming>>,
    sending: Mutex<HashMap<u32, Arc<AtomicBool>>>,
    stage: PathBuf,
    pub(crate) desk: Box<dyn Desk>,
    pub(crate) re: Reopen,
    checked: Mutex<HashSet<u32>>,
}

impl Bulk {
    /// `stage` is entirely ours: leftovers from a previous run are deleted. `docs` holds the
    /// documents we receive.
    pub fn new(stage: PathBuf, docs: PathBuf, desk: impl Desk) -> Arc<Bulk> {
        let _ = fs::remove_dir_all(&stage);
        Arc::new(Bulk {
            clip: Clip::default(),
            clip_ids: AtomicU32::new(0),
            progress: Mutex::default(),
            tx: Mutex::default(),
            incoming: Mutex::default(),
            sending: Mutex::default(),
            re: Reopen::new(stage.with_file_name(""), docs),
            checked: Mutex::default(),
            stage,
            desk: Box::new(desk),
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
        for (_, i) in self.incoming.lock().unwrap().drain() {
            if i.stage.is_some() && !i.complete {
                crate::log!("Connection lost: some files didn't arrive in full, try again.");
            }
            i.discard();
        }
        self.progress.lock().unwrap().clear();
        self.checked.lock().unwrap().clear();
        self.re.reset();
    }

    /// True the first time this document is checked since connecting.
    pub(crate) fn first_check(&self, link: u32) -> bool {
        self.checked.lock().unwrap().insert(link)
    }

    /// Label for the files being dragged.
    pub fn carry_label(&self, id: u32) -> Label {
        let p = self.progress.lock().unwrap();
        p.get(&id).map_or_else(|| Label { text: "File".into(), ..Label::default() }, Progress::label)
    }

    /// Label for a transfer still in progress, if it lasts long enough to notice.
    pub fn busy_label(&self) -> Option<Label> {
        if let Some(n) = self.re.note_label() {
            return Some(n);
        }
        let p = self.progress.lock().unwrap();
        p.values().find(|p| p.placed && p.start.elapsed() > SHOW_AFTER).map(Progress::label)
    }

    fn forget(&self, id: u32) {
        self.progress.lock().unwrap().remove(&id);
    }

    /// May block when the network is slow: never call it from input capture.
    pub fn send(&self, m: Msg) -> bool {
        let tx = self.tx.lock().unwrap().as_ref().map(|t| t.1.clone());
        tx.is_some_and(|tx| tx.send(m).is_ok())
    }

    // --- Sending ---

    /// Moving to the other computer: time to send the files copied here.
    pub fn crossed(self: &Arc<Self>) {
        let me = self.clone();
        thread::spawn(move || {
            // Leaves time to notice a copy made just now.
            thread::sleep(Duration::from_millis(400));
            if !me.ready() {
                return;
            }
            let Some(paths) = me.clip.take_files() else { return };
            let size = paths.iter().map(|p| tree_size(p, true)).sum::<u64>();
            if size > MAX_CLIP_FILES {
                crate::log!("The copied files are over 2 GB: drag them past the edge instead.");
                return;
            }
            // A new set of copied files replaces the previous one.
            let n = me.clip_ids.fetch_add(1, Ordering::Relaxed);
            me.cancel(CLIP_BIT | (n.wrapping_sub(1) & !CLIP_BIT));
            me.send_files(CLIP_BIT | (n & !CLIP_BIT), paths, Kind::Clip);
        });
    }

    pub fn send_files(self: &Arc<Self>, id: u32, paths: Vec<PathBuf>, kind: Kind) -> thread::JoinHandle<()> {
        let stop = Arc::new(AtomicBool::new(false));
        self.sending.lock().unwrap().insert(id, stop.clone());
        let me = self.clone();
        thread::spawn(move || {
            crate::log!("Sending {} items...", paths.len());
            let mut files = 0;
            let r = me.send_all(id, &paths, kind, &stop, &mut files);
            me.sending.lock().unwrap().remove(&id);
            match r {
                Ok(()) => crate::log!("Sent {files} files."),
                Err(e) => {
                    me.send(Msg::FilesAbort { id });
                    crate::log!("Sending stopped: {e}");
                }
            }
        })
    }

    pub fn cancel(&self, id: u32) {
        if let Some(s) = self.sending.lock().unwrap().get(&id) {
            s.store(true, Ordering::Relaxed);
        }
    }

    fn send_all(&self, id: u32, paths: &[PathBuf], kind: Kind, stop: &AtomicBool, files: &mut u32) -> io::Result<()> {
        let first = paths.first().ok_or_else(|| io::Error::other("no files"))?;
        let title = Title {
            name: first.file_name().unwrap_or_default().to_string_lossy().nfc().collect(),
            dir: first.is_dir(),
            count: paths.len() as u32,
            bytes: paths.iter().map(|p| tree_size(p, true)).sum(),
        };
        self.push(Msg::FilesBegin { id, kind, title })?;
        for p in paths {
            let name = p.file_name().ok_or_else(|| io::Error::other("path without a name"))?;
            self.send_path(id, p, &[name.to_string_lossy().nfc().collect()], stop, files)?;
        }
        self.push(Msg::FilesEnd { id })
    }

    fn push(&self, m: Msg) -> io::Result<()> {
        if self.send(m) { Ok(()) } else { Err(io::Error::other("the other computer isn't connected")) }
    }

    fn send_path(&self, id: u32, p: &Path, rel: &[String], stop: &AtomicBool, files: &mut u32) -> io::Result<()> {
        let ctx = |e: io::Error| io::Error::other(format!("{}: {e}", p.display()));
        // Links inside folders are skipped: they could lead anywhere.
        let meta = if rel.len() == 1 { fs::metadata(p) } else { fs::symlink_metadata(p) }.map_err(ctx)?;
        if meta.is_dir() {
            self.push(Msg::Dir { id, path: rel.to_vec() })?;
            for e in fs::read_dir(p).map_err(ctx)? {
                let e = e.map_err(ctx)?;
                let name: String = e.file_name().to_string_lossy().nfc().collect();
                if name != ".DS_Store" {
                    self.send_path(id, &e.path(), &[rel, &[name]].concat(), stop, files)?;
                }
            }
        } else if meta.is_file() {
            let mut f = File::open(p).map_err(ctx)?;
            let mtime = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs());
            self.push(Msg::File { id, path: rel.to_vec(), mtime })?;
            let mut size = 0;
            loop {
                if stop.load(Ordering::Relaxed) {
                    return Err(io::Error::other("cancelled"));
                }
                let mut bytes = vec![0; CHUNK];
                let n = f.read(&mut bytes).map_err(ctx)?;
                if n == 0 {
                    break;
                }
                bytes.truncate(n);
                size += n as u64;
                self.push(Msg::Data { id, bytes })?;
            }
            self.push(Msg::FileEnd { id, size })?;
            *files += 1;
        }
        Ok(())
    }

    // --- Receiving ---

    pub fn message(self: &Arc<Self>, m: Msg) {
        let id = match &m {
            Msg::FilesBegin { id, .. }
            | Msg::Dir { id, .. }
            | Msg::File { id, .. }
            | Msg::Data { id, .. }
            | Msg::FileEnd { id, .. }
            | Msg::FilesEnd { id }
            | Msg::FilesAbort { id } => *id,
            _ => return self.reopen_message(m),
        };
        let mut all = self.incoming.lock().unwrap();
        if let Msg::FilesBegin { kind, title, .. } = m {
            let dir = self.stage.join(id.to_string());
            let _ = fs::remove_dir_all(&dir);
            if let Err(e) = fs::create_dir_all(&dir) {
                crate::log!("Can't receive the files: {e}");
                return;
            }
            // The drop may have come before the transfer started.
            let i = all.entry(id).or_default();
            i.stage = Some(dir);
            i.kind = Some(kind);
            let placed = kind != Kind::Drag || i.dest.is_some();
            self.progress.lock().unwrap().insert(id, Progress { title, done: 0, start: Instant::now(), placed });
            if kind == Kind::Clip {
                // Better to paste nothing than the wrong thing.
                i.clip = Some(self.clip.clear());
            }
            return;
        }
        // Transfer cancelled or failed: ignore the rest.
        let Some(i) = all.get_mut(&id).filter(|i| i.stage.is_some()) else { return };
        if let Msg::Data { bytes, .. } = &m
            && let Some(p) = self.progress.lock().unwrap().get_mut(&id)
        {
            p.done += bytes.len() as u64;
        }
        if let Err(e) = i.receive(m) {
            crate::log!("Receiving stopped: {e}");
            self.forget(id);
            if let Some(i) = all.remove(&id) {
                i.discard();
            }
            return;
        }
        drop(all);
        self.finish(id);
    }

    /// The files were dropped at `p`.
    pub fn dropped(self: &Arc<Self>, id: u32, p: Point) {
        if let Some(p) = self.progress.lock().unwrap().get_mut(&id) {
            p.placed = true;
        }
        let me = self.clone();
        thread::spawn(move || {
            let Some(dest) = me.desk.folder_at(p) else {
                crate::log!("No folder to put the files in.");
                me.forget(id);
                if let Some(i) = me.incoming.lock().unwrap().remove(&id) {
                    i.discard();
                }
                return;
            };
            if !me.ready() {
                return;
            }
            me.incoming.lock().unwrap().entry(id).or_default().dest = Some(dest);
            me.finish(id);
        });
    }

    fn finish(self: &Arc<Self>, id: u32) {
        let mut all = self.incoming.lock().unwrap();
        if !all.get(&id).is_some_and(|i| i.complete && (i.dest.is_some() || i.kind.is_some_and(|k| k != Kind::Drag))) {
            return;
        }
        let i = all.remove(&id).unwrap();
        drop(all);
        self.forget(id);
        let stage = i.stage.unwrap();
        match i.kind {
            Some(Kind::Clip) => return self.finish_clip(stage, i.clip.unwrap_or_default()),
            Some(Kind::Open { frame, link }) => return self.finish_open(id, stage, frame, link),
            Some(Kind::Return { link }) => return self.finish_return(stage, link),
            _ => {}
        }
        let Some(dest) = i.dest else { return };
        match place(&stage, &dest.dir) {
            Ok(done) => {
                crate::log!("Received {} items.", done.len());
                if let (true, Some(f)) = (dest.reveal, done.first()) {
                    self.desk.reveal(f);
                }
                let _ = fs::remove_dir_all(&stage);
            }
            // Nothing is deleted: complete files can still be recovered.
            Err(e) => {
                crate::log!("Can't write to {}: {e}. The files are in {}", dest.dir.display(), stage.display())
            }
        }
    }

    /// The copied files have arrived and can be pasted. They stay in our folder until others
    /// arrive; the previous set is kept too, in case it is being pasted.
    fn finish_clip(&self, stage: PathBuf, seq: i64) {
        let files: Vec<PathBuf> = fs::read_dir(&stage).map_or(vec![], |d| d.flatten().map(|e| e.path()).collect());
        match self.clip.set_files(&files, seq) {
            Ok(true) => crate::log!("{} items ready to paste.", files.len()),
            Ok(false) => {
                crate::log!("You copied something else meanwhile: the received files don't replace the clipboard.")
            }
            Err(e) => crate::log!("Clipboard not updated: {e}"),
        }
        let mut old: Vec<(u32, PathBuf)> = fs::read_dir(&self.stage)
            .map_or(vec![], |d| d.flatten().map(|e| e.path()).collect())
            .into_iter()
            .filter_map(|p| Some((p.file_name()?.to_str()?.parse().ok()?, p)))
            .filter(|(n, p)| n & CLIP_BIT != 0 && *p != stage)
            .collect();
        old.sort();
        old.pop();
        for (_, p) in old {
            let _ = fs::remove_dir_all(p);
        }
    }
}

/// Bytes to transfer, with the same rules used for sending.
fn tree_size(p: &Path, top: bool) -> u64 {
    let meta = if top { fs::metadata(p) } else { fs::symlink_metadata(p) };
    match meta {
        Ok(m) if m.is_dir() => fs::read_dir(p).map_or(0, |d| d.flatten().map(|e| tree_size(&e.path(), false)).sum()),
        Ok(m) if m.is_file() => m.len(),
        _ => 0,
    }
}

impl Incoming {
    fn discard(self) {
        drop(self.file);
        if let Some(d) = self.stage {
            let _ = fs::remove_dir_all(d);
        }
    }

    fn receive(&mut self, m: Msg) -> io::Result<()> {
        let stage = self.stage.as_ref().unwrap();
        match m {
            Msg::Dir { path, .. } => fs::create_dir_all(stage.join(safe_path(&path)?))?,
            Msg::File { path, mtime, .. } => {
                let p = stage.join(safe_path(&path)?);
                self.file = Some((File::create_new(&p)?, p, 0, mtime));
            }
            Msg::Data { bytes, .. } => {
                let (f, _, n, _) = self.file.as_mut().ok_or_else(|| io::Error::other("unexpected data"))?;
                f.write_all(&bytes)?;
                *n += bytes.len() as u64;
            }
            Msg::FileEnd { size, .. } => {
                let (f, p, n, mtime) = self.file.take().ok_or_else(|| io::Error::other("unexpected end"))?;
                if n != size {
                    return Err(io::Error::other(format!("{} incomplete", p.display())));
                }
                if let Some(t) = mtime.and_then(|s| SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(s))) {
                    let _ = f.set_modified(t);
                }
            }
            Msg::FilesEnd { .. } => self.complete = true,
            _ => return Err(io::Error::other("cancelled by the other computer")),
        }
        Ok(())
    }
}

/// Names valid on both systems, never outside the destination folder.
fn safe_path(parts: &[String]) -> io::Result<PathBuf> {
    if parts.is_empty() || parts.len() > 128 {
        return Err(io::Error::other("invalid path"));
    }
    Ok(parts.iter().map(|p| safe_name(p)).collect())
}

fn safe_name(name: &str) -> String {
    let bad = |c: char| c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|');
    let mut s: String = name.chars().map(|c| if bad(c) { '_' } else { c }).collect();
    let keep = s.trim_end_matches(['.', ' ']).len();
    if keep < s.len() {
        s.truncate(keep);
        s.push('_');
    }
    let stem = s.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let port =
        |p| stem.strip_prefix(p).is_some_and(|n: &str| n.len() == 1 && n != "0" && n.as_bytes()[0].is_ascii_digit());
    if s.is_empty() || matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") || port("COM") || port("LPT") {
        s.insert(0, '_');
    }
    s
}

/// "photo.jpg" -> "photo (2).jpg" if it already exists.
pub(crate) fn free_name(dir: &Path, name: &str) -> PathBuf {
    let p = Path::new(name);
    let stem = p.file_stem().unwrap_or_default().to_string_lossy();
    let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    std::iter::once(dir.join(name))
        .chain((2u32..).map(|n| dir.join(format!("{stem} ({n}){ext}"))))
        .find(|p| p.symlink_metadata().is_err())
        .unwrap()
}

pub(crate) fn place(stage: &Path, dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut done = vec![];
    for e in fs::read_dir(stage)? {
        let e = e?;
        let to = free_name(dir, &e.file_name().to_string_lossy());
        // Files can't be moved across disks: copy them.
        if fs::rename(e.path(), &to).is_err() {
            copy(&e.path(), &to)?;
        }
        done.push(to);
    }
    Ok(done)
}

fn copy(from: &Path, to: &Path) -> io::Result<()> {
    if from.is_dir() {
        fs::create_dir(to)?;
        for e in fs::read_dir(from)? {
            let e = e?;
            copy(&e.path(), &to.join(e.file_name()))?;
        }
        Ok(())
    } else {
        fs::copy(from, to).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_names() {
        for (a, b) in [
            ("foto.jpg", "foto.jpg"),
            ("..", "_"),
            (".", "_"),
            ("", "_"),
            ("a/b\\c", "a_b_c"),
            ("C:", "C_"),
            ("ora 10:30?", "ora 10_30_"),
            ("nul.txt", "_nul.txt"),
            ("com1", "_com1"),
            ("plain", "plain"),
            ("fine. ", "fine_"),
            (".hidden", ".hidden"),
        ] {
            assert_eq!(safe_name(a), b, "{a:?}");
        }
        assert!(safe_path(&[]).is_err());
    }

    #[test]
    fn long_names_are_shortened() {
        assert_eq!(shorten("foto.jpg"), "foto.jpg");
        assert_eq!(shorten("Quarterly report è done.pdf"), "Quarterly …done.pdf");
    }

    #[test]
    fn never_overwrites() {
        let d = std::env::temp_dir().join(format!("flingdesk-nomi-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("a.txt"), "x").unwrap();
        fs::write(d.join("a (2).txt"), "x").unwrap();
        assert_eq!(free_name(&d, "a.txt"), d.join("a (3).txt"));
        assert_eq!(free_name(&d, "b"), d.join("b"));
        fs::remove_dir_all(&d).unwrap();
    }
}
