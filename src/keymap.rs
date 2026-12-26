//! Turns Mac keys into Windows keys and adapts the shortcuts.
//!
//! Left Cmd and Ctrl -> Ctrl, right Cmd -> Windows key, Option + character -> AltGr (so @ # [ ]
//! work), Option + anything else -> Alt.
use crate::proto::Key;
use std::collections::{BTreeSet, HashMap};

const fn k(scan: u8) -> Key {
    Key { scan, ext: false }
}
const fn e(scan: u8) -> Key {
    Key { scan, ext: true }
}

pub const CTRL: Key = k(0x1D);
pub const LSHIFT: Key = k(0x2A);
pub const RSHIFT: Key = k(0x36);
pub const ALT: Key = k(0x38);
pub const ALTGR: Key = e(0x38);
pub const WIN: Key = e(0x5B);
pub const TAB_KEY: Key = k(0x0F);
pub const F4: Key = k(0x3E);
pub const HOME: Key = e(0x47);
pub const END: Key = e(0x4F);

pub mod mac {
    pub const CMD_R: u16 = 54;
    pub const CMD_L: u16 = 55;
    pub const SHIFT_L: u16 = 56;
    pub const CAPS: u16 = 57;
    pub const OPT_L: u16 = 58;
    pub const CTRL_L: u16 = 59;
    pub const SHIFT_R: u16 = 60;
    pub const OPT_R: u16 = 61;
    pub const CTRL_R: u16 = 62;
    pub const Q: u16 = 12;
    pub const N4: u16 = 21;
    pub const N5: u16 = 23;
    pub const M: u16 = 46;
    pub const O: u16 = 31;
    pub const V: u16 = 9;
    pub const A: u16 = 0;
    pub const TAB: u16 = 48;
    pub const SPACE: u16 = 49;
    pub const BACKSPACE: u16 = 51;
    pub const ESC: u16 = 53;
    pub const DELETE: u16 = 117;
    pub const LEFT: u16 = 123;
    pub const RIGHT: u16 = 124;
    pub const DOWN: u16 = 125;
    pub const UP: u16 = 126;

    pub fn is_modifier(code: u16) -> bool {
        matches!(code, CMD_R | CMD_L | SHIFT_L | OPT_L | CTRL_L | SHIFT_R | OPT_R | CTRL_R)
    }
}

/// Mac virtual key code -> Windows scancode, by physical position. `iso`: European keyboard, where
/// the two extra keys are swapped compared to ANSI.
pub fn scancode(code: u16, iso: bool) -> Option<Key> {
    Some(match code {
        0 => k(0x1E),
        1 => k(0x1F),
        2 => k(0x20),
        3 => k(0x21),
        4 => k(0x23),
        5 => k(0x22),
        6 => k(0x2C),
        7 => k(0x2D),
        8 => k(0x2E),
        9 => k(0x2F),
        11 => k(0x30),
        12 => k(0x10),
        13 => k(0x11),
        14 => k(0x12),
        15 => k(0x13),
        16 => k(0x15),
        17 => k(0x14),
        18 => k(0x02),
        19 => k(0x03),
        20 => k(0x04),
        21 => k(0x05),
        22 => k(0x07),
        23 => k(0x06),
        24 => k(0x0D),
        25 => k(0x0A),
        26 => k(0x08),
        27 => k(0x0C),
        28 => k(0x09),
        29 => k(0x0B),
        30 => k(0x1B),
        31 => k(0x18),
        32 => k(0x16),
        33 => k(0x1A),
        34 => k(0x17),
        35 => k(0x19),
        36 => k(0x1C),
        37 => k(0x26),
        38 => k(0x24),
        39 => k(0x28),
        40 => k(0x25),
        41 => k(0x27),
        42 => k(0x2B),
        43 => k(0x33),
        44 => k(0x35),
        45 => k(0x31),
        46 => k(0x32),
        47 => k(0x34),
        48 => k(0x0F),
        49 => k(0x39),
        51 => k(0x0E),
        53 => k(0x01),
        10 => {
            if iso {
                k(0x29)
            } else {
                k(0x56)
            }
        }
        50 => {
            if iso {
                k(0x56)
            } else {
                k(0x29)
            }
        }
        57 => k(0x3A),
        // Numeric keypad
        65 => k(0x53),
        67 => k(0x37),
        69 => k(0x4E),
        71 => k(0x45),
        75 => e(0x35),
        76 => e(0x1C),
        78 => k(0x4A),
        81 => k(0x0D),
        82 => k(0x52),
        83 => k(0x4F),
        84 => k(0x50),
        85 => k(0x51),
        86 => k(0x4B),
        87 => k(0x4C),
        88 => k(0x4D),
        89 => k(0x47),
        91 => k(0x48),
        92 => k(0x49),
        // Function keys
        122 => k(0x3B),
        120 => k(0x3C),
        99 => k(0x3D),
        118 => k(0x3E),
        96 => k(0x3F),
        97 => k(0x40),
        98 => k(0x41),
        100 => k(0x42),
        101 => k(0x43),
        109 => k(0x44),
        103 => k(0x57),
        111 => k(0x58),
        105 => e(0x37),
        110 => e(0x5D),
        114 => e(0x52),
        // Navigation
        115 => e(0x47),
        116 => e(0x49),
        117 => e(0x53),
        119 => e(0x4F),
        121 => e(0x51),
        123 => e(0x4B),
        124 => e(0x4D),
        125 => e(0x50),
        126 => e(0x48),
        _ => return None,
    })
}

/// Keys that produce a character: with Option they become AltGr.
fn is_char(key: Key) -> bool {
    !key.ext && matches!(key.scan, 0x02..=0x0D | 0x10..=0x1B | 0x1E..=0x29 | 0x2B..=0x35 | 0x56)
}

pub type Out = Vec<(Key, bool)>;

#[derive(Default)]
pub struct KeyMapper {
    phys: BTreeSet<u16>,
    mods: BTreeSet<Key>,
    held: HashMap<u16, Key>,
    /// Cmd+Tab in progress: Alt stays down until Cmd is released.
    switcher: bool,
}

impl KeyMapper {
    fn has(&self, code: u16) -> bool {
        self.phys.contains(&code)
    }

    fn base(&self) -> BTreeSet<Key> {
        let mut m = BTreeSet::new();
        if self.has(mac::SHIFT_L) {
            m.insert(LSHIFT);
        }
        if self.has(mac::SHIFT_R) {
            m.insert(RSHIFT);
        }
        if self.has(mac::CMD_L) || self.has(mac::CTRL_L) || self.has(mac::CTRL_R) {
            m.insert(CTRL);
        }
        if self.has(mac::CMD_R) {
            m.insert(WIN);
        }
        m
    }

    fn opt(&self) -> bool {
        self.has(mac::OPT_L) || self.has(mac::OPT_R)
    }

    fn resting(&self) -> BTreeSet<Key> {
        let mut m = self.base();
        if self.switcher {
            m.remove(&CTRL);
            m.insert(ALT);
        }
        // Option alone sends nothing: Alt alone would open the menus.
        m
    }

    fn set_mods(&mut self, want: BTreeSet<Key>, out: &mut Out) {
        out.extend(self.mods.difference(&want).map(|m| (*m, false)));
        out.extend(want.difference(&self.mods).map(|m| (*m, true)));
        self.mods = want;
    }

    /// Releases everything that is down and starts over.
    pub fn release_all(&mut self) -> Out {
        let old = std::mem::take(self);
        old.held.into_values().chain(old.mods).map(|k| (k, false)).collect()
    }

    pub fn modifier(&mut self, code: u16, down: bool) -> Out {
        if down {
            self.phys.insert(code);
        } else {
            self.phys.remove(&code);
        }
        if code == mac::CMD_L && !down {
            self.switcher = false;
        }
        let mut out = vec![];
        self.set_mods(self.resting(), &mut out);
        out
    }

    /// Before a click or scroll: here Option means Alt.
    pub fn before_click(&mut self) -> Out {
        let mut want = self.resting();
        if self.opt() {
            want.insert(ALT);
        }
        let mut out = vec![];
        self.set_mods(want, &mut out);
        out
    }

    pub fn key(&mut self, code: u16, down: bool, iso: bool) -> Out {
        let mut out = vec![];
        if !down {
            if let Some(key) = self.held.remove(&code) {
                out.push((key, false));
                if self.held.is_empty() {
                    self.set_mods(self.resting(), &mut out);
                }
            }
            return out;
        }
        let Some(key) = scancode(code, iso) else {
            return out;
        };
        // Holding Cmd+Q must not close one window after another.
        let is_repeat = self.held.contains_key(&code);
        if is_repeat && self.has(mac::CMD_L) && matches!(code, mac::Q | mac::SPACE) {
            return out;
        }
        let (want, key) = self.translate(code, key);
        self.set_mods(want, &mut out);
        // If the repeat changes key (a modifier changed), release the previous one.
        if let Some(old) = self.held.insert(code, key)
            && old != key
        {
            out.push((old, false));
        }
        out.push((key, true));
        out
    }

    fn translate(&mut self, code: u16, key: Key) -> (BTreeSet<Key>, Key) {
        let mut m = self.base();
        let shift = m.contains(&LSHIFT) || m.contains(&RSHIFT);
        let ctrl = self.has(mac::CTRL_L) || self.has(mac::CTRL_R);
        let (cmd, win, opt) = (self.has(mac::CMD_L), self.has(mac::CMD_R), self.opt());

        // While the window switcher is open, arrows and Esc act on it.
        if self.switcher {
            if matches!(code, mac::TAB | mac::ESC | mac::LEFT | mac::RIGHT | mac::UP | mac::DOWN) {
                return (self.resting(), key);
            }
            self.switcher = false;
        }
        if cmd && !ctrl && !opt && !win {
            match code {
                mac::TAB => {
                    self.switcher = true;
                    return (self.resting(), TAB_KEY);
                }
                mac::Q => return ([ALT].into(), F4),
                mac::SPACE => return ([CTRL].into(), k(0x01)), // Ctrl+Esc opens Start
                mac::LEFT | mac::RIGHT => {
                    m.remove(&CTRL);
                    return (m, if code == mac::LEFT { HOME } else { END });
                }
                mac::UP => return (m, HOME),
                mac::DOWN => return (m, END),
                mac::N4 | mac::N5 if shift => return ([WIN, LSHIFT].into(), k(0x1F)),
                _ => {}
            }
        }
        if opt {
            if !cmd && !ctrl && !win {
                if matches!(code, mac::LEFT | mac::RIGHT | mac::BACKSPACE | mac::DELETE) {
                    m.insert(CTRL);
                    return (m, key);
                }
                if is_char(key) {
                    m.insert(ALTGR);
                    return (m, key);
                }
            }
            m.insert(ALT);
        }
        (m, key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mac::*;

    /// Runs the sequence and checks that nothing is left down at the end.
    fn run(seq: &[(u16, bool)]) -> Vec<(Key, bool)> {
        let (mut m, mut out) = (KeyMapper::default(), vec![]);
        for &(c, d) in seq {
            out.extend(if is_modifier(c) { m.modifier(c, d) } else { m.key(c, d, true) });
        }
        let mut down = BTreeSet::new();
        for (key, d) in &out {
            if *d {
                down.insert(*key);
            } else {
                assert!(down.remove(key), "released without a press: {key:?}");
            }
        }
        assert!(down.is_empty(), "keys left down: {down:?}");
        out
    }
    fn combo(mods: &[u16], code: u16) -> (BTreeSet<Key>, Key) {
        let mut seq: Vec<_> = mods.iter().map(|m| (*m, true)).collect();
        seq.extend([(code, true), (code, false)]);
        seq.extend(mods.iter().rev().map(|m| (*m, false)));
        let out = run(&seq);
        let modkeys = [CTRL, LSHIFT, RSHIFT, ALT, ALTGR, WIN];
        let pos = out.iter().rposition(|(key, d)| *d && !modkeys.contains(key)).unwrap();
        let mut active = BTreeSet::new();
        for (key, d) in &out[..pos] {
            if *d {
                active.insert(*key);
            } else {
                active.remove(key);
            }
        }
        (active, out[pos].0)
    }

    #[test]
    fn shortcuts() {
        assert_eq!(combo(&[CMD_L], 8), ([CTRL].into(), k(0x2E))); // Cmd+C
        assert_eq!(combo(&[CMD_L, SHIFT_L], 6), ([CTRL, LSHIFT].into(), k(0x2C)));
        assert_eq!(combo(&[CTRL_L], 8), ([CTRL].into(), k(0x2E)));
        assert_eq!(combo(&[CMD_R], 14), ([WIN].into(), k(0x12)));
        assert_eq!(combo(&[CMD_L], Q), ([ALT].into(), F4));
        assert_eq!(combo(&[CMD_L], SPACE), ([CTRL].into(), k(0x01)));
        assert_eq!(combo(&[CMD_L, SHIFT_L], LEFT), ([LSHIFT].into(), HOME));
        assert_eq!(combo(&[CMD_L], DOWN), ([CTRL].into(), END));
        assert_eq!(combo(&[CMD_L, SHIFT_L], N4), ([WIN, LSHIFT].into(), k(0x1F)));
        assert_eq!(combo(&[OPT_L], RIGHT), ([CTRL].into(), e(0x4D)));
        assert_eq!(combo(&[OPT_L], 41), ([ALTGR].into(), k(0x27))); // @ on an Italian layout
        assert_eq!(combo(&[OPT_R, SHIFT_R], 33), ([ALTGR, RSHIFT].into(), k(0x1A))); // {
        assert_eq!(combo(&[OPT_L], 118), ([ALT].into(), F4));
        assert_eq!(combo(&[CMD_L, OPT_L], 53), ([CTRL, ALT].into(), k(0x01)));
    }

    #[test]
    fn window_switcher() {
        let out = run(&[(CMD_L, true), (TAB, true), (TAB, false), (TAB, true), (TAB, false), (CMD_L, false)]);
        let alt: Vec<_> = out.iter().filter(|(key, _)| *key == ALT).collect();
        assert_eq!(alt, [&(ALT, true), &(ALT, false)], "Alt must stay down");
        assert_eq!(out.last(), Some(&(ALT, false)));
        run(&[
            (CMD_L, true),
            (TAB, true),
            (TAB, false),
            (SHIFT_L, true),
            (TAB, true),
            (TAB, false),
            (SHIFT_L, false),
            (ESC, true),
            (ESC, false),
            (CMD_L, false),
        ]);
    }

    #[test]
    fn releases_in_a_different_order() {
        run(&[(CMD_L, true), (8, true), (CMD_L, false), (8, false)]);
        run(&[(CMD_L, true), (LEFT, true), (CMD_L, false), (LEFT, true), (LEFT, false)]);
        run(&[(CMD_L, true), (SPACE, true), (CMD_L, false), (SPACE, false)]);
        run(&[(OPT_L, true), (41, true), (OPT_L, false), (41, false)]);
        run(&[(CMD_L, true), (SPACE, true), (CMD_R, true), (SPACE, false), (CMD_R, false), (CMD_L, false)]);
    }

    #[test]
    fn holding_cmd_q_closes_one_window() {
        let out = run(&[(CMD_L, true), (Q, true), (Q, true), (Q, true), (Q, false), (CMD_L, false)]);
        assert_eq!(out.iter().filter(|x| **x == (F4, true)).count(), 1);
    }

    #[test]
    fn iso_keys() {
        assert_eq!(scancode(50, true), Some(k(0x56)));
        assert_eq!(scancode(50, false), Some(k(0x29)));
        assert_eq!(scancode(10, true), Some(k(0x29)));
    }
}
