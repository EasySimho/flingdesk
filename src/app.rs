//! What the app knows and tells the user: settings, status and pairing questions. The menus and
//! windows of the two systems read it from here.
use crate::config::Config;
use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicBool, Ordering},
    mpsc::{Receiver, SyncSender, sync_channel},
};

#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    /// Not paired, or waiting for the other computer to appear.
    Waiting,
    Connected,
    /// Something the user can fix.
    Problem(String),
}

/// The same number must be on both screens: nobody is in between.
struct Question {
    digits: String,
    peer: String,
    answer: SyncSender<bool>,
}

static CONFIG: OnceLock<Mutex<Config>> = OnceLock::new();
static STATUS: Mutex<Status> = Mutex::new(Status::Waiting);
static QUESTION: Mutex<Option<Question>> = Mutex::new(None);
static REFRESH: OnceLock<fn()> = OnceLock::new();
/// A new computer may ask to pair.
static PAIRING: AtomicBool = AtomicBool::new(false);

pub fn init(cfg: Config) {
    PAIRING.store(cfg.key().is_none(), Ordering::Relaxed);
    let _ = CONFIG.set(Mutex::new(cfg));
}

/// `f` updates menus and windows; it's called from any thread.
pub fn on_change(f: fn()) {
    let _ = REFRESH.set(f);
}

fn changed() {
    if let Some(f) = REFRESH.get() {
        f();
    }
}

pub fn config() -> Config {
    CONFIG.get().map(|c| c.lock().unwrap().clone()).unwrap_or_default()
}

/// Changes and saves the settings.
pub fn change(f: impl FnOnce(&mut Config)) {
    if let Some(c) = CONFIG.get() {
        let mut c = c.lock().unwrap();
        f(&mut c);
        if let Err(e) = c.save() {
            crate::log!("Settings not saved: {e}");
        }
    }
    changed();
}

pub fn status() -> Status {
    STATUS.lock().unwrap().clone()
}

pub fn set_status(s: Status) {
    let mut now = STATUS.lock().unwrap();
    if *now == s {
        return;
    }
    if let Status::Problem(p) = &s {
        crate::log!("{p}");
    }
    *now = s;
    drop(now);
    changed();
}

pub fn pairing() -> bool {
    PAIRING.load(Ordering::Relaxed)
}

pub fn set_pairing(on: bool) {
    PAIRING.store(on, Ordering::Relaxed);
    changed();
}

/// Asks the user whether the other computer, called `peer`, shows the same number.
pub fn ask(digits: String, peer: String) -> Receiver<bool> {
    let (tx, rx) = sync_channel(1);
    *QUESTION.lock().unwrap() = Some(Question { digits, peer, answer: tx });
    changed();
    rx
}

/// Number and name of the other computer, while the user hasn't answered.
pub fn question() -> Option<(String, String)> {
    QUESTION.lock().unwrap().as_ref().map(|q| (q.digits.clone(), q.peer.clone()))
}

pub fn answer(yes: bool) {
    if let Some(q) = QUESTION.lock().unwrap().take() {
        let _ = q.answer.send(yes);
    }
    changed();
}

/// The other computer left before the answer.
pub fn withdraw() {
    if QUESTION.lock().unwrap().take().is_some() {
        changed();
    }
}
