//! Encrypted connection (Noise NNpsk0 over TCP) and discovery of the Mac on the network. The Mac
//! listens and Windows connects, so Windows never shows a firewall prompt.
use crate::{
    config::Key,
    pair,
    proto::{Channel, Msg, PORT, VERSION},
};
use std::{
    io::{self, Read, Write},
    net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};

const NOISE: &str = "Noise_NNpsk0_25519_ChaChaPoly_BLAKE2s";
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(3);
const PING_EVERY: Duration = Duration::from_millis(700);
/// On the file channel a slow disk can hold up reading for a while.
fn dead_after(channel: Channel) -> Duration {
    Duration::from_secs(match channel {
        Channel::Input | Channel::Video | Channel::Audio => 4,
        Channel::Bulk => 30,
    })
}
const TAG: usize = 16;
/// Longer messages travel in several pieces (Noise stops at 65535 bytes).
const PIECE: usize = 60_000;
/// Limit for a single message, meaning an image on the clipboard.
pub const MAX_MSG: usize = 64 << 20;

pub type Sender = mpsc::SyncSender<Msg>;

/// Short queue for files: whoever reads the disk waits for the network.
fn queue(channel: Channel) -> (Sender, Receiver<Msg>) {
    mpsc::sync_channel(match channel {
        Channel::Input => 4096,
        Channel::Bulk => 8,
        // Frames in flight are already limited by acknowledgements.
        Channel::Video => 256,
        // About half a second: beyond that, losing sound beats piling up delay.
        Channel::Audio => 50,
    })
}

pub(crate) fn other(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

pub(crate) fn write_frame(w: &mut impl Write, data: &[u8]) -> io::Result<()> {
    let mut f = Vec::with_capacity(data.len() + 2);
    f.extend((data.len() as u16).to_be_bytes());
    f.extend(data);
    w.write_all(&f)
}

pub(crate) fn read_frame(r: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut n = [0; 2];
    r.read_exact(&mut n)?;
    let mut b = vec![0; u16::from_be_bytes(n) as usize];
    r.read_exact(&mut b)?;
    Ok(b)
}

pub struct Reader {
    stream: TcpStream,
    noise: Arc<snow::StatelessTransportState>,
    nonce: u64,
}

impl Reader {
    fn set_timeouts(&self, t: Duration) -> io::Result<()> {
        self.stream.set_read_timeout(Some(t))?;
        self.stream.set_write_timeout(Some(t))
    }

    pub fn recv(&mut self) -> io::Result<Msg> {
        self.recv_max(MAX_MSG)
    }

    fn recv_max(&mut self, max: usize) -> io::Result<Msg> {
        let mut whole = vec![];
        loop {
            let data = read_frame(&mut self.stream)?;
            let mut buf = vec![0; data.len()];
            let n = self.noise.read_message(self.nonce, &data, &mut buf).map_err(other)?;
            self.nonce += 1;
            // The first byte says whether the message continues.
            let (more, piece) = buf[..n].split_first().ok_or_else(|| other("empty message"))?;
            if whole.len() + piece.len() > max {
                return Err(other("message too large"));
            }
            whole.extend_from_slice(piece);
            if *more == 0 {
                return postcard::from_bytes(&whole).map_err(other);
            }
        }
    }
}

/// Wi-Fi serves interactive traffic first: the mouse doesn't wait for files in transit.
#[cfg(target_os = "macos")]
fn prioritize(stream: &TcpStream, kind: i32) {
    use std::{ffi::c_void, os::fd::AsRawFd};
    unsafe extern "C" {
        fn setsockopt(fd: i32, level: i32, name: i32, value: *const c_void, len: u32) -> i32;
    }
    // SOL_SOCKET, SO_NET_SERVICE_TYPE
    unsafe { setsockopt(stream.as_raw_fd(), 0xffff, 0x1116, (&raw const kind).cast(), 4) };
}
#[cfg(not(target_os = "macos"))]
fn prioritize(_: &TcpStream, _: i32) {}

const NORMAL: i32 = 0;
const BACKGROUND: i32 = 1;
fn service(channel: Channel) -> i32 {
    match channel {
        Channel::Input => 4,                  // voice: the most urgent
        Channel::Video | Channel::Audio => 6, // interactive audio and video
        Channel::Bulk => NORMAL,
    }
}

/// The file connection, and whether the mouse is using the other computer.
static FILES: Mutex<(Option<TcpStream>, bool)> = Mutex::new((None, false));

fn classify(stream: &TcpStream, channel: Channel) {
    prioritize(stream, service(channel));
    if channel == Channel::Bulk {
        let mut f = FILES.lock().unwrap();
        f.0 = stream.try_clone().ok();
        let away = f.1;
        drop(f);
        mouse_away(away);
    }
}

/// While the mouse is on the other computer files give way, or the cursor would stutter; when it
/// comes back they go at full speed.
pub fn mouse_away(away: bool) {
    let mut f = FILES.lock().unwrap();
    f.1 = away;
    if let Some(s) = &f.0 {
        prioritize(s, if away { BACKGROUND } else { NORMAL });
    }
}

/// This thread serves the mouse, sound or video: it takes precedence even when the computer is
/// busy.
pub fn urgent() {
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn pthread_set_qos_class_self_np(class: u32, relative: i32) -> i32;
        }
        unsafe { pthread_set_qos_class_self_np(0x21, 0) }; // interactive
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::*;
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
    }
}

struct Writer {
    stream: TcpStream,
    noise: Arc<snow::StatelessTransportState>,
    nonce: u64,
}

impl Writer {
    fn send(&mut self, msgs: &[Msg]) -> io::Result<()> {
        let mut out = vec![];
        for m in msgs {
            let plain = postcard::to_allocvec(m).map_err(other)?;
            let mut pieces = plain.chunks(PIECE).peekable();
            while let Some(p) = pieces.next() {
                let mut framed = Vec::with_capacity(p.len() + 1);
                framed.push(pieces.peek().is_some() as u8);
                framed.extend_from_slice(p);
                let mut buf = vec![0; framed.len() + TAG];
                let n = self.noise.write_message(self.nonce, &framed, &mut buf).map_err(other)?;
                self.nonce += 1;
                write_frame(&mut out, &buf[..n])?;
            }
        }
        self.stream.write_all(&out)
    }

    fn run(mut self, rx: Receiver<Msg>, channel: Channel) {
        if channel != Channel::Bulk {
            urgent();
        }
        loop {
            let batch = match rx.recv_timeout(PING_EVERY) {
                Ok(m) => coalesce(std::iter::once(m).chain(rx.try_iter()).take(256)),
                Err(RecvTimeoutError::Timeout) => vec![Msg::Ping],
                Err(RecvTimeoutError::Disconnected) => break,
            };
            if self.send(&batch).is_err() {
                break;
            }
        }
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

/// If Wi-Fi slows down, queued moves add up instead of piling up.
fn coalesce(msgs: impl Iterator<Item = Msg>) -> Vec<Msg> {
    let mut out: Vec<Msg> = vec![];
    for m in msgs {
        match (out.last_mut(), &m) {
            (Some(Msg::Move { dx, dy }), Msg::Move { dx: x, dy: y }) => {
                *dx += x;
                *dy += y;
            }
            _ => out.push(m),
        }
    }
    out
}

/// `first`: frame already read from the stream.
fn handshake(
    mut stream: TcpStream,
    psk: &[u8; 32],
    client: bool,
    mut first: Option<Vec<u8>>,
) -> io::Result<(Reader, Writer)> {
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;
    let b = snow::Builder::new(NOISE.parse().map_err(other)?).psk(0, psk).map_err(other)?;
    let mut hs = if client { b.build_initiator() } else { b.build_responder() }.map_err(other)?;
    let (mut buf, mut sink) = ([0u8; 256], [0u8; 256]);
    for send in [client, !client] {
        if send {
            let n = hs.write_message(&[], &mut buf).map_err(other)?;
            write_frame(&mut stream, &buf[..n])?;
        } else {
            let f = first.take().map_or_else(|| read_frame(&mut stream), Ok)?;
            hs.read_message(&f, &mut sink).map_err(other)?;
        }
    }
    let noise = Arc::new(hs.into_stateless_transport_mode().map_err(other)?);
    let reader = Reader { stream: stream.try_clone()?, noise: noise.clone(), nonce: 0 };
    Ok((reader, Writer { stream, noise, nonce: 0 }))
}

pub fn connect(addr: SocketAddr, psk: &[u8; 32], channel: Channel) -> io::Result<(Reader, Sender)> {
    let stream = TcpStream::connect_timeout(&addr, HANDSHAKE_TIMEOUT)?;
    let (reader, mut writer) = handshake(stream, psk, true, None)?;
    writer.send(&[Msg::Hello { version: VERSION, channel }])?;
    reader.set_timeouts(dead_after(channel))?;
    classify(&reader.stream, channel);
    let (tx, rx) = queue(channel);
    thread::spawn(move || writer.run(rx, channel));
    Ok((reader, tx))
}

pub trait Host: Send + Sync + 'static {
    /// A new connection replaces the previous one.
    fn connected(&self, channel: Channel, id: u32, addr: SocketAddr, tx: Sender);
    fn message(&self, channel: Channel, id: u32, msg: Msg);
    fn disconnected(&self, channel: Channel, id: u32);
}

/// Accepts connections with the current key; pairing requests go to `pair`.
pub fn serve(listener: TcpListener, key: impl Fn() -> Option<[u8; 32]>, host: Arc<dyn Host>, pair: impl Fn(TcpStream)) {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else {
            thread::sleep(Duration::from_millis(200));
            continue;
        };
        let Ok(addr) = stream.peer_addr() else {
            continue;
        };
        let _ = stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT));
        let first = match read_frame(&mut stream) {
            Ok(f) if f == pair::MAGIC => {
                pair(stream);
                continue;
            }
            Ok(f) => f,
            Err(_) => continue,
        };
        let Some(psk) = key() else { continue };
        // The connection counts only after the first encrypted message: an old handshake recorded
        // and replayed doesn't get this far.
        let accepted = handshake(stream, &psk, false, Some(first)).and_then(|(mut r, w)| match r.recv_max(PIECE)? {
            Msg::Hello { version: VERSION, channel } => Ok((r, w, channel)),
            Msg::Hello { version, .. } => Err(other(format!("version {version} differs from mine ({VERSION})"))),
            _ => Err(other("unexpected message")),
        });
        let (mut reader, writer, channel) = match accepted {
            Ok(x) => x,
            Err(e) => {
                crate::log!("Connection refused: {e}");
                continue;
            }
        };
        let _ = reader.set_timeouts(dead_after(channel));
        classify(&reader.stream, channel);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = queue(channel);
        thread::spawn(move || writer.run(rx, channel));
        host.connected(channel, id, addr, tx);
        let host = host.clone();
        thread::spawn(move || {
            if channel != Channel::Bulk {
                urgent();
            }
            while let Ok(m) = reader.recv() {
                host.message(channel, id, m);
            }
            host.disconnected(channel, id);
        });
    }
}

/// Discovery: the PC calls the Mac it is paired with, or any Mac that is waiting to be paired.
const ASK: &[u8] = b"flingdesk?";
const REPLY: &[u8] = b"flingdesk!";
/// Instead of the pair's identifier: "who wants to pair?".
pub const ANYONE: [u8; 8] = [0; 8];

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Found {
    pub addr: SocketAddr,
    /// `VERSION` of the Mac.
    pub version: u16,
}

/// Answers PCs looking for the Mac. It gives nothing away: only the right key opens a connection.
pub fn answer_discovery(sock: UdpSocket, key: impl Fn() -> Option<Key>, pairing: impl Fn() -> bool) {
    let mut b = [0; 64];
    loop {
        match sock.recv_from(&mut b) {
            Ok((n, from)) => {
                let Some(id) = b[..n].strip_prefix(ASK) else { continue };
                if (id == ANYONE && pairing()) || key().is_some_and(|k| id == k.id) {
                    let _ = sock.send_to(&[REPLY, id, &VERSION.to_be_bytes()].concat(), from);
                }
            }
            Err(_) => thread::sleep(Duration::from_millis(200)),
        }
    }
}

pub fn discover(id: [u8; 8]) -> io::Result<Option<Found>> {
    discover_at((Ipv4Addr::BROADCAST, PORT).into(), id)
}

fn discover_at(target: SocketAddr, id: [u8; 8]) -> io::Result<Option<Found>> {
    let s = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    s.set_broadcast(true)?;
    s.set_read_timeout(Some(Duration::from_millis(300)))?;
    let end = Instant::now() + Duration::from_secs(2);
    let mut b = [0; 64];
    while Instant::now() < end {
        s.send_to(&[ASK, &id].concat(), target)?;
        if let Ok((n, from)) = s.recv_from(&mut b)
            && let Some(&[a, z]) = b[..n].strip_prefix(REPLY).and_then(|r| r.strip_prefix(&id))
        {
            let version = u16::from_be_bytes([a, z]);
            return Ok(Some(Found { addr: SocketAddr::new(from.ip(), PORT), version }));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_only_adjacent_moves() {
        let mv = |x| Msg::Move { dx: x, dy: 1.0 };
        let out = coalesce([mv(1.0), mv(2.0), Msg::Ping, mv(4.0)].into_iter());
        assert_eq!(out, [Msg::Move { dx: 3.0, dy: 2.0 }, Msg::Ping, mv(4.0)]);
    }

    /// Only the paired Mac answers, or one that wants to pair.
    #[test]
    fn discovery() {
        let key = Key { psk: [1; 32], id: [2; 8] };
        let start = |pairing: bool| {
            let s = UdpSocket::bind("127.0.0.1:0").unwrap();
            let addr = s.local_addr().unwrap();
            thread::spawn(move || answer_discovery(s, || Some(key), || pairing));
            addr
        };
        let (quiet, open) = (start(false), start(true));
        let found = discover_at(quiet, key.id).unwrap().unwrap();
        assert_eq!((found.addr.ip(), found.version), (quiet.ip(), VERSION));
        assert!(discover_at(open, ANYONE).unwrap().is_some());
        assert!(discover_at(quiet, ANYONE).unwrap().is_none());
        assert!(discover_at(open, [3; 8]).unwrap().is_none());
    }
}
