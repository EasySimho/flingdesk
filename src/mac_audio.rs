//! Plays the Windows PC's sound on the Mac, through the current default output.
use crate::{
    audio::{FRAME, Player, RATE},
    net::Sender,
    proto::Msg,
};
use std::{
    ffi::c_void,
    ptr,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

type Ref = *mut c_void;

#[repr(C)]
struct Format {
    rate: f64,
    id: u32,
    flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels: u32,
    bits: u32,
    reserved: u32,
}
/// Start of AudioQueueBuffer: the rest isn't needed.
#[repr(C)]
struct Buffer {
    capacity: u32,
    data: *mut c_void,
    size: u32,
}

#[link(name = "AudioToolbox", kind = "framework")]
unsafe extern "C" {
    fn AudioQueueNewOutput(
        f: *const Format,
        cb: extern "C" fn(*mut c_void, Ref, *mut Buffer),
        user: *mut c_void,
        run_loop: *const c_void,
        mode: *const c_void,
        flags: u32,
        out: *mut Ref,
    ) -> i32;
    fn AudioQueueAllocateBuffer(q: Ref, bytes: u32, out: *mut *mut Buffer) -> i32;
    fn AudioQueueEnqueueBuffer(q: Ref, b: *mut Buffer, n: u32, d: *const c_void) -> i32;
    fn AudioQueueStart(q: Ref, at: *const c_void) -> i32;
    fn AudioQueueDispose(q: Ref, now: u8) -> i32;
}

/// Ten milliseconds at a time, three in the queue.
const BYTES: u32 = RATE / 100 * FRAME as u32;

extern "C" fn fill(user: *mut c_void, q: Ref, b: *mut Buffer) {
    unsafe {
        let player = &*user.cast::<Mutex<Player>>();
        let out = std::slice::from_raw_parts_mut((*b).data.cast::<i16>(), BYTES as usize / 2);
        player.lock().unwrap().pull(out, Instant::now());
        (*b).size = BYTES;
        AudioQueueEnqueueBuffer(q, b, 0, ptr::null());
    }
}

struct Queue(Ref);
unsafe impl Send for Queue {}

impl Queue {
    /// `player` must outlive the queue: `MacAudio` guarantees it.
    fn start(player: &Mutex<Player>) -> Result<Queue, i32> {
        let f = Format {
            rate: RATE as f64,
            id: u32::from_be_bytes(*b"lpcm"),
            flags: 4 | 8, // signed integers, packed
            bytes_per_packet: FRAME as u32,
            frames_per_packet: 1,
            bytes_per_frame: FRAME as u32,
            channels: 2,
            bits: 16,
            reserved: 0,
        };
        let ok = |r: i32| if r == 0 { Ok(()) } else { Err(r) };
        unsafe {
            let mut q = ptr::null_mut();
            let user = ptr::from_ref(player).cast_mut().cast();
            ok(AudioQueueNewOutput(&f, fill, user, ptr::null(), ptr::null(), 0, &mut q))?;
            let q = Queue(q);
            for _ in 0..3 {
                let mut b = ptr::null_mut();
                ok(AudioQueueAllocateBuffer(q.0, BYTES, &mut b))?;
                fill(user, q.0, b);
            }
            ok(AudioQueueStart(q.0, ptr::null()))?;
            Ok(q)
        }
    }
}

impl Drop for Queue {
    fn drop(&mut self) {
        unsafe { AudioQueueDispose(self.0, 1) };
    }
}

pub struct MacAudio {
    // Order matters: the queue closes before the sound goes away.
    queue: Mutex<Option<Queue>>,
    player: Box<Mutex<Player>>,
    on: Mutex<bool>,
    tx: Mutex<Option<(u32, Sender)>>,
}

impl MacAudio {
    pub fn new(on: bool) -> Arc<MacAudio> {
        let a = Arc::new(MacAudio {
            queue: Mutex::default(),
            player: Box::default(),
            on: Mutex::new(on),
            tx: Mutex::default(),
        });
        let weak = Arc::downgrade(&a);
        thread::spawn(move || {
            while let Some(a) = weak.upgrade() {
                // With no sound, free the audio output, which would otherwise stay on.
                if a.player.lock().unwrap().idle(Instant::now()) > Duration::from_secs(5) {
                    a.queue.lock().unwrap().take();
                }
                drop(a);
                thread::sleep(Duration::from_secs(1));
            }
        });
        a
    }

    pub fn attach(&self, id: u32, tx: Sender) {
        let _ = tx.try_send(Msg::AudioOn { on: *self.on.lock().unwrap() });
        *self.tx.lock().unwrap() = Some((id, tx));
    }
    pub fn detach(&self, id: u32) {
        let mut tx = self.tx.lock().unwrap();
        if tx.as_ref().is_some_and(|t| t.0 == id) {
            *tx = None;
        }
    }

    /// Turns the sound on or off; returns the new state.
    pub fn toggle(&self) -> bool {
        let mut on = self.on.lock().unwrap();
        *on = !*on;
        if let Some((_, tx)) = &*self.tx.lock().unwrap() {
            let _ = tx.try_send(Msg::AudioOn { on: *on });
        }
        *on
    }

    pub fn message(&self, id: u32, m: Msg) {
        let Msg::Audio { data } = m else { return };
        if !*self.on.lock().unwrap() || self.tx.lock().unwrap().as_ref().is_none_or(|t| t.0 != id) {
            return;
        }
        self.player.lock().unwrap().push(&data, Instant::now());
        let mut q = self.queue.lock().unwrap();
        if q.is_none() {
            match Queue::start(&self.player) {
                Ok(new) => *q = Some(new),
                Err(e) => crate::log!("The Mac can't play the PC's sound (error {e})."),
            }
        }
    }

    /// The audio output is open.
    pub fn is_playing(&self) -> bool {
        self.queue.lock().unwrap().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    /// When off it plays nothing, and it tells Windows about every change.
    #[test]
    fn on_and_off() {
        let a = MacAudio::new(false);
        let (tx, rx) = mpsc::sync_channel(8);
        a.attach(3, tx);
        a.message(3, Msg::Audio { data: vec![1; 1920] });
        assert!(!a.is_playing());
        assert!(a.toggle() && !a.toggle());
        // An old connection no longer counts.
        a.detach(2);
        assert!(a.toggle());
        a.message(2, Msg::Audio { data: vec![1; 1920] });
        assert!(!a.is_playing());
        let on = |on| Msg::AudioOn { on };
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [on(false), on(true), on(false), on(true)]);
    }
}
