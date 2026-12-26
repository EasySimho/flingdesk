//! Diary of what happens, for bug reports. It never holds window titles, web
//! addresses or file contents; an error may name the file it happened to.
use std::{fs::File, io::Write, sync::Mutex, time::SystemTime};

static FILE: Mutex<Option<File>> = Mutex::new(None);
const MAX: u64 = 1 << 20;

/// Starts writing to the file as well; when it gets long it starts over.
pub fn open() {
    let Ok(p) = crate::config::log() else { return };
    let long = std::fs::metadata(&p).is_ok_and(|m| m.len() > MAX);
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let f = File::options().create(true).append(!long).write(true).truncate(long).open(p);
    *FILE.lock().unwrap() = f.ok();
}

pub fn line(s: std::fmt::Arguments) {
    eprintln!("{s}");
    if let Some(f) = FILE.lock().unwrap().as_mut() {
        let t = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs();
        let _ = writeln!(f, "{:02}:{:02}:{:02} UTC  {s}", t / 3600 % 24, t / 60 % 60, t % 60);
    }
}

#[macro_export]
macro_rules! log {
    ($($a:tt)*) => { $crate::log::line(format_args!($($a)*)) };
}
