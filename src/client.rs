//! Windows side: receives input and replays it. System access goes through `Injector`, so the logic
//! can be tested on the Mac too.
use crate::{
    layout::{Layout, PUSH, Point, Rect, Side, Step},
    net::{Reader, Sender},
    proto::{Button, Key, Msg},
};
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

pub trait Injector {
    fn layout(&self) -> Layout;
    fn cursor(&self) -> Option<Point>;
    fn move_to(&mut self, p: Point);
    fn button(&mut self, b: Button, down: bool);
    fn key(&mut self, k: Key, down: bool);
    fn wheel(&mut self, x: i32, y: i32);
    /// Shows or hides the strip that recognises files dragged to the edge.
    fn edge_zone(&mut self, zone: Option<Rect>);
    fn files_over_edge(&self) -> bool;
    /// The files about to fall on the strip must go to the Mac.
    fn begin_carry(&mut self, session: u32);
    /// The files that came from the Mac were dropped here.
    fn dropped(&mut self, session: u32, p: Point);
    /// Updates the label next to the cursor; `carry` is the session of the dragged files.
    fn label(&mut self, at: Option<Point>, carry: Option<u32>);
    /// Button pressed: remember the window under the cursor.
    fn grab(&mut self, p: Point);
    /// That window is moving along with the cursor.
    fn window_moving(&self, p: Point) -> bool;
    /// Reopens the dragged window, or the front one, on the Mac.
    fn push_window(&mut self, front: bool, video: bool);
    /// Suggests pushing a little more.
    fn hint(&mut self, p: Point);
    /// Control went to the Mac: puts the cursor away and sends the copied files.
    fn left(&mut self, carry: bool);
    /// Shows the cursor, or hides it where it is.
    fn show_cursor(&mut self, on: bool);
}

struct Active {
    session: u32,
    side: Side,
    layout: Layout,
    pos: Point,
    last_move: Instant,
    /// Files dragged from the Mac are arriving and haven't been dropped yet.
    carry: bool,
    /// Where the left button was pressed.
    down_at: Point,
    /// How far a window has been pushed past the edge.
    push: f64,
}

pub struct Client<I: Injector> {
    pub inj: I,
    active: Option<Active>,
    keys: HashSet<Key>,
    buttons: HashSet<Button>,
}

impl<I: Injector> Client<I> {
    pub fn new(inj: I) -> Self {
        Client { inj, active: None, keys: HashSet::new(), buttons: HashSet::new() }
    }

    /// Releases everything: otherwise a key would stay down if the connection drops.
    pub fn release_all(&mut self) {
        for b in std::mem::take(&mut self.buttons) {
            self.inj.button(b, false);
        }
        for k in std::mem::take(&mut self.keys) {
            self.inj.key(k, false);
        }
        if self.active.take().is_some() {
            self.inj.label(None, None);
        }
    }

    /// Handles a message; may return a reply for the Mac.
    pub fn handle(&mut self, msg: Msg) -> Option<Msg> {
        if let Msg::Enter { session, side, frac, carry } = msg {
            self.release_all();
            self.inj.show_cursor(true);
            self.inj.edge_zone(None);
            let layout = self.inj.layout();
            let pos = layout.entry(side, frac);
            self.inj.move_to(pos);
            self.active =
                Some(Active { session, side, layout, pos, last_move: Instant::now(), carry, down_at: pos, push: 0.0 });
            return None;
        }
        let a = self.active.as_mut()?;
        match msg {
            Msg::Leave { session, .. } if session == a.session => {
                self.release_all();
                self.inj.left(false);
            }
            Msg::Move { dx, dy } if dx.is_finite() && dy.is_finite() => {
                // After a pause, start again from the real cursor in case the PC's own mouse was
                // used.
                if a.last_move.elapsed() > Duration::from_millis(300) {
                    a.layout = self.inj.layout();
                    if let Some(p) = self.inj.cursor()
                        && ((p.0 - a.pos.0).abs() > 1.5 || (p.1 - a.pos.1).abs() > 1.5)
                    {
                        a.pos = p;
                    }
                }
                a.last_move = Instant::now();
                // While dragging, only files may leave: the edge strip recognises them.
                let dragging = self.buttons.len() == 1 && self.buttons.contains(&Button::Left);
                // Right away, not just near the edge: it must be ready even at speed.
                if dragging && let Some((strip, _)) = a.layout.edge_strip(a.side, a.pos) {
                    self.inj.edge_zone(Some(strip));
                }
                let files = dragging && self.inj.files_over_edge();
                let exit = ((self.buttons.is_empty() || files) && !a.carry).then_some(a.side);
                if dragging
                    && !files
                    && let Step::Exit(frac) = a.layout.step(a.pos, (dx, dy), Some(a.side))
                {
                    a.push += dx.abs().max(dy.abs());
                    if a.push > 20.0 && self.inj.window_moving(a.pos) {
                        if a.push < PUSH {
                            self.inj.hint(a.pos);
                            return None;
                        }
                        // Puts it back where it was, so Windows doesn't snap it to the edge.
                        let (session, home) = (a.session, a.down_at);
                        self.inj.move_to(home);
                        self.release_all();
                        self.inj.edge_zone(None);
                        self.inj.push_window(false, false);
                        self.inj.left(false);
                        return Some(Msg::Leave { session, frac, carry: false });
                    }
                } else if dragging {
                    a.push = 0.0;
                }
                match a.layout.step(a.pos, (dx, dy), exit) {
                    Step::Inside(p) => {
                        a.pos = p;
                        self.inj.move_to(p);
                        self.inj.label(Some(p), a.carry.then_some(a.session));
                    }
                    Step::Exit(frac) => {
                        let session = a.session;
                        if files {
                            self.inj.begin_carry(session);
                        }
                        // Releases the button: if there are files, they fall on the strip.
                        self.release_all();
                        self.inj.left(files);
                        return Some(Msg::Leave { session, frac, carry: files });
                    }
                }
            }
            Msg::Drop { ok } if a.carry => {
                a.carry = false;
                if ok {
                    let (session, pos) = (a.session, a.pos);
                    self.inj.dropped(session, pos);
                }
                self.inj.label(None, None);
            }
            Msg::PushFront { video } => self.inj.push_window(true, video),
            Msg::Button { button, down } => {
                if down && button == Button::Left {
                    (a.down_at, a.push) = (a.pos, 0.0);
                    self.inj.grab(a.pos);
                }
                if down && self.buttons.insert(button) {
                    self.inj.button(button, true);
                } else if !down && self.buttons.remove(&button) {
                    self.inj.button(button, false);
                    if button == Button::Left {
                        self.inj.edge_zone(None);
                    }
                }
            }
            Msg::Key { key, down } => {
                // Repeated presses pass through: they are the key's auto-repeat.
                if down {
                    self.keys.insert(key);
                    self.inj.key(key, true);
                } else if self.keys.remove(&key) {
                    self.inj.key(key, false);
                }
            }
            Msg::Wheel { x, y } => self.inj.wheel(x, y),
            _ => {}
        }
        None
    }

    /// Runs while the connection holds, then releases everything.
    pub fn run(&mut self, mut reader: Reader, tx: Sender) -> std::io::Error {
        // Right after connecting, the Mac is in control.
        self.inj.show_cursor(false);
        let err = loop {
            match reader.recv() {
                Ok(m) => {
                    if let Some(reply) = self.handle(m) {
                        let _ = tx.send(reply);
                    }
                }
                Err(e) => break e,
            }
        };
        self.release_all();
        self.inj.show_cursor(true);
        err
    }
}
