//! Messages exchanged by the Mac (which has the mouse and keyboard) and the Windows PC.
use crate::layout::Side;
use serde::{Deserialize, Serialize};

pub const VERSION: u16 = 7;
pub const PORT: u16 = 47811;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Key {
    /// Windows "set 1" scancode: the physical position of the key.
    pub scan: u8,
    pub ext: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Button {
    Left,
    Right,
    Middle,
    X1,
    X2,
}

/// Clipboard and files travel on a separate connection, so they don't slow the mouse down.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Channel {
    Input,
    Bulk,
    Video,
    Audio,
}

/// What is being transferred, to show next to the cursor.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Title {
    /// Name of the first item.
    pub name: String,
    pub dir: bool,
    pub count: u32,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Msg {
    /// The client's first message: proves it has the key.
    Hello {
        version: u16,
        channel: Channel,
    },
    Ping,

    // --- Input channel ---
    /// Control goes to Windows. `side` is the side of Windows the cursor enters from. `carry`:
    /// files are being dragged, under the same number as the session.
    Enter {
        session: u32,
        side: Side,
        frac: f64,
        carry: bool,
    },
    /// Control goes back to the Mac (in both directions).
    Leave {
        session: u32,
        frac: f64,
        carry: bool,
    },
    Move {
        dx: f64,
        dy: f64,
    },
    Button {
        button: Button,
        down: bool,
    },
    Key {
        key: Key,
        down: bool,
    },
    /// Windows units: 120 = one notch. Positive = up / right.
    Wheel {
        x: i32,
        y: i32,
    },
    /// End of a file drag: dropped here, or cancelled.
    Drop {
        ok: bool,
    },
    /// Reopens Windows' front window on the Mac (shortcut). `video`: streamed, even if it could be
    /// reopened.
    PushFront {
        video: bool,
    },

    // --- Bulk channel ---
    ClipText(String),
    ClipPng(Vec<u8>),
    /// Start of a transfer; folders and files follow, then `FilesEnd`.
    FilesBegin {
        id: u32,
        kind: Kind,
        title: Title,
    },
    Dir {
        id: u32,
        path: Vec<String>,
    },
    File {
        id: u32,
        path: Vec<String>,
        mtime: Option<u64>,
    },
    Data {
        id: u32,
        bytes: Vec<u8>,
    },
    FileEnd {
        id: u32,
        size: u64,
    },
    FilesEnd {
        id: u32,
    },
    FilesAbort {
        id: u32,
    },

    // --- Windows ---
    Open {
        id: u32,
        what: Open,
        frame: Frame,
    },
    OpenDone {
        id: u32,
        ok: bool,
    },
    /// The change to document `link` is safe on the other computer.
    Returned {
        link: u32,
        hash: String,
    },
    /// Message to show next to the cursor.
    Note {
        text: String,
    },
    Fs {
        call: u32,
        share: u32,
        path: Vec<String>,
        op: FsOp,
    },
    FsReply {
        call: u32,
        result: Result<FsData, String>,
    },

    // --- Audio channel ---
    /// From the Mac: whether it wants to hear the PC.
    AudioOn {
        on: bool,
    },
    /// Sound from the PC, see `audio`.
    Audio {
        data: Vec<u8>,
    },

    // --- Video channel ---
    /// Shows a streamed window. `w` and `h` are in logical points.
    ViewOpen {
        id: u32,
        title: String,
        w: f64,
        h: f64,
        frame: Frame,
    },
    /// H.264 frame.
    ViewFrame {
        id: u32,
        seq: u32,
        data: Vec<u8>,
    },
    /// The frame is on screen: another one can be sent.
    ViewAck {
        id: u32,
        seq: u32,
    },
    /// The decoder lost track: it needs a key frame.
    ViewKey {
        id: u32,
    },
    /// The view was resized; `scale` = pixels per point.
    ViewSize {
        id: u32,
        w: f64,
        h: f64,
        scale: f64,
    },
    ViewInput {
        id: u32,
        input: ViewInput,
    },
    /// The stream ended, on either side.
    ViewClose {
        id: u32,
    },
}

/// Input in the view of a streamed window. `x` and `y` are fractions 0..1.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum ViewInput {
    Move {
        x: f64,
        y: f64,
    },
    Button {
        x: f64,
        y: f64,
        button: Button,
        down: bool,
        clicks: u8,
    },
    Wheel {
        x: f64,
        y: f64,
        dx: i32,
        dy: i32,
    },
    Key {
        key: Key,
        down: bool,
    },
    Focus(bool),
    /// The cursor left the view.
    Leave,
}

/// What the incoming files are for.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Kind {
    /// Dragged: they go where they are dropped.
    Drag,
    /// Copied: they go on the clipboard.
    Clip,
    /// Document to open. `link` ties it to the original (0 = not tied).
    Open { frame: Frame, link: u32 },
    /// Edited version of a document opened on the other computer.
    Return { link: u32 },
}

/// Position and size of a window, as fractions of the screen.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Frame {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Open {
    Web {
        browser: String,
        urls: Vec<String>,
    },
    Folder {
        share: u32,
        name: String,
    },
    Project(Project),
    /// The window was showing a copy: open the original.
    Original {
        link: u32,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Project {
    /// "Code" or "Cursor".
    pub app: String,
    pub name: String,
    pub remote: Option<String>,
    /// Open file, relative to the project.
    pub file: Option<Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum FsOp {
    Stat,
    List,
    Read { offset: u64, len: u32 },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    pub dir: bool,
    pub size: u64,
    pub mtime: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum FsData {
    Entries(Vec<Entry>),
    Bytes(Vec<u8>),
}
