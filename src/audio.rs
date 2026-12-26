//! Sound from the Windows PC: 48 kHz, stereo, 16-bit, uncompressed.
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

pub const RATE: u32 = 48_000;
/// Bytes per frame: two 16-bit channels.
pub const FRAME: usize = 4;

const fn frames(ms: usize) -> usize {
    RATE as usize / 1000 * ms
}

/// Sound kept in reserve to cover Wi-Fi delays. Grows only when it falls short.
const START: usize = frames(50);
const GROW: usize = frames(20);
const MAX: usize = frames(200);

pub struct Player {
    /// The first element has already been played: interpolation needs it.
    buf: VecDeque<[i16; 2]>,
    pos: f64,
    target: usize,
    /// Average fill level, used to follow the other computer's clock.
    level: f64,
    playing: bool,
    starved: bool,
    last_in: Option<Instant>,
}

impl Default for Player {
    fn default() -> Self {
        Player {
            buf: VecDeque::new(),
            pos: 0.0,
            target: START,
            level: START as f64,
            playing: false,
            starved: false,
            last_in: None,
        }
    }
}

impl Player {
    pub fn push(&mut self, data: &[u8], now: Instant) {
        let gap = self.last_in.replace(now).map(|t| now.saturating_duration_since(t));
        // It ran dry because of a delay, not because the sound had ended.
        if std::mem::take(&mut self.starved) && gap.is_some_and(|g| g < Duration::from_millis(400)) {
            self.target = (self.target + GROW).min(MAX);
        }
        let le = |a, b| i16::from_le_bytes([a, b]);
        self.buf.extend(data.as_chunks::<FRAME>().0.iter().map(|&[a, b, c, d]| [le(a, b), le(c, d)]));
        // After a network stall everything arrives at once: skip the backlog.
        if self.buf.len() > self.target + frames(150) {
            self.buf.drain(..self.buf.len() - self.target);
            self.level = self.target as f64;
        }
    }

    /// Current reserve in milliseconds.
    pub fn reserve_ms(&self) -> usize {
        self.target / frames(1)
    }

    pub fn idle(&self, now: Instant) -> Duration {
        self.last_in.map_or(Duration::MAX, |t| now.saturating_duration_since(t))
    }

    /// Fills `out` (interleaved left/right samples).
    pub fn pull(&mut self, out: &mut [i16], now: Instant) {
        out.fill(0);
        if !self.playing {
            // A sound shorter than the reserve must still be played.
            let short = self.buf.len() >= 4 && self.idle(now) > Duration::from_millis(80);
            if self.buf.len() < self.target && !short {
                return;
            }
            self.playing = true;
            self.level = self.buf.len() as f64;
        }
        self.level += (self.buf.len() as f64 - self.level) * 0.02;
        // The two clocks are never identical: speed up or slow down imperceptibly (0.5% at most).
        let drift = (self.level - self.target as f64) / self.target as f64;
        let step = 1.0 + (drift * 0.01).clamp(-0.005, 0.005);
        for o in out.as_chunks_mut::<2>().0 {
            if self.buf.len() < 4 {
                self.buf.clear();
                self.pos = 0.0;
                self.playing = false;
                self.starved = true;
                return;
            }
            let t = self.pos;
            for (c, o) in o.iter_mut().enumerate() {
                let p = |i: usize| self.buf[i][c] as f64;
                let (a, b, d, e) = (p(0), p(1), p(2), p(3));
                // Catmull-Rom curve between b and d.
                let v = b + 0.5 * t * (d - a + t * (2.0 * a - 5.0 * b + 4.0 * d - e + t * (3.0 * (b - d) + e - a)));
                *o = v.round().clamp(-32768.0, 32767.0) as i16;
            }
            self.pos += step;
            while self.pos >= 1.0 {
                self.pos -= 1.0;
                self.buf.pop_front();
            }
        }
    }
}

/// Decides what to send: after a second of silence nothing is sent.
#[derive(Default)]
pub struct Gate {
    silent: usize,
}

impl Gate {
    pub fn pass(&mut self, data: &[u8]) -> bool {
        if data.iter().any(|b| *b != 0) {
            self.silent = 0;
        } else {
            self.silent += data.len() / FRAME;
        }
        self.silent < RATE as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(from: usize, n: usize) -> Vec<u8> {
        let s = |i: usize| ((i as f64 * 440.0 * std::f64::consts::TAU / RATE as f64).sin() * 8000.0) as i16;
        (from..from + n).flat_map(|i| [s(i).to_le_bytes(), s(i).to_le_bytes()].concat()).collect()
    }

    /// Advances time in 10 ms steps; `speed` is the sender's clock error.
    fn run(p: &mut Player, steps: usize, speed: f64, stall: std::ops::Range<usize>) -> Vec<i16> {
        let (t0, mut sent, mut out) = (Instant::now(), 0usize, vec![]);
        for i in 0..steps {
            let now = t0 + Duration::from_millis(i as u64 * 10);
            if !stall.contains(&i) {
                let want = ((i + 1) as f64 * 480.0 * speed) as usize;
                p.push(&tone(sent, want - sent), now);
                sent = want;
            }
            let mut b = [0; 960];
            p.pull(&mut b, now);
            out.extend(b.iter().step_by(2));
        }
        out
    }

    /// Largest jump between neighbouring samples: a dropout produces a big one.
    fn jump(s: &[i16]) -> i32 {
        s.windows(2).map(|w| (w[0] as i32 - w[1] as i32).abs()).max().unwrap()
    }

    #[test]
    fn steady_sound_with_different_clocks() {
        for speed in [0.9995, 1.0, 1.0005] {
            let mut p = Player::default();
            let out = run(&mut p, 6000, speed, 0..0);
            assert_eq!(p.target, START, "never dry");
            // 440 Hz at 8000: neighbouring samples differ by about 461 at most.
            assert!(jump(&out[4800..]) < 480, "{speed}: {}", jump(&out[4800..]));
            assert!((p.buf.len() as f64 - START as f64).abs() < START as f64 * 0.8, "{}", p.buf.len());
        }
    }

    #[test]
    fn a_stall_grows_the_reserve_not_the_delay() {
        let mut p = Player::default();
        run(&mut p, 300, 1.0, 100..120);
        assert_eq!(p.target, START + GROW);
        assert!(p.buf.len() < p.target + frames(150));
        // A long stall leaves no backlog.
        run(&mut p, 300, 1.0, 100..200);
        assert!(p.buf.len() < p.target + frames(150));
    }

    #[test]
    fn short_sounds_and_silence() {
        let mut p = Player::default();
        let t = Instant::now();
        p.push(&tone(0, 960), t);
        let mut b = [0; 960];
        p.pull(&mut b, t);
        assert!(b.iter().all(|v| *v == 0));
        p.pull(&mut b, t + Duration::from_millis(100));
        assert!(b.iter().any(|v| *v != 0));
        // The sound ended normally: the reserve must not grow.
        p.pull(&mut b, t + Duration::from_millis(110));
        p.push(&tone(0, 960), t + Duration::from_secs(2));
        assert_eq!(p.target, START);

        let mut g = Gate::default();
        assert!((0..99).all(|_| g.pass(&[0; 1920])));
        assert!(!g.pass(&[0; 1920]) && !g.pass(&[0; 1920]) && g.pass(&tone(1, 480)) && g.pass(&[0; 1920]));
    }
}
