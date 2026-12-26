//! Pairing: the two computers show the same six digits, the user confirms on both, and the Mac
//! hands over the secret that protects every later connection.
//!
//! The exchange is encrypted but at first nobody knows with whom. The digits depend on the
//! encryption keys and on two random numbers; the Mac commits to its own before seeing the PC's, so
//! someone in the middle can't steer them and is caught 999,999 times out of a million.
use crate::{
    app, config,
    net::{other, read_frame, write_frame},
};
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    io,
    net::{Shutdown, SocketAddr, TcpStream},
    sync::mpsc::{Receiver, RecvTimeoutError, channel},
    thread,
    time::{Duration, Instant},
};

/// First frame of a pairing request.
pub const MAGIC: &[u8] = b"flingdesk-pair-1";
const NOISE: &str = "Noise_NN_25519_ChaChaPoly_BLAKE2s";
/// Time for the user to look at both screens and answer.
const PATIENCE: Duration = Duration::from_secs(300);
const STEP: Duration = Duration::from_secs(5);

type Nonce = [u8; 16];

struct Link {
    stream: TcpStream,
    noise: snow::TransportState,
    /// Read by a thread: a computer that leaves is noticed while the user is thinking.
    frames: Receiver<Vec<u8>>,
    hash: Vec<u8>,
}

impl Link {
    fn new(mut stream: TcpStream, client: bool) -> io::Result<Link> {
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(STEP))?;
        stream.set_write_timeout(Some(STEP))?;
        let b = snow::Builder::new(NOISE.parse().map_err(other)?);
        let mut hs = if client { b.build_initiator() } else { b.build_responder() }.map_err(other)?;
        let (mut buf, mut sink) = ([0u8; 256], [0u8; 256]);
        for send in [client, !client] {
            if send {
                let n = hs.write_message(&[], &mut buf).map_err(other)?;
                write_frame(&mut stream, &buf[..n])?;
            } else {
                hs.read_message(&read_frame(&mut stream)?, &mut sink).map_err(other)?;
            }
        }
        let hash = hs.get_handshake_hash().to_vec();
        let noise = hs.into_transport_mode().map_err(other)?;
        stream.set_read_timeout(Some(PATIENCE))?;
        let (tx, frames) = channel();
        let mut r = stream.try_clone()?;
        thread::spawn(move || {
            while let Ok(f) = read_frame(&mut r) {
                if tx.send(f).is_err() {
                    break;
                }
            }
        });
        Ok(Link { stream, noise, frames, hash })
    }

    fn send(&mut self, m: &impl Serialize) -> io::Result<()> {
        let plain = postcard::to_allocvec(m).map_err(other)?;
        let mut buf = vec![0; plain.len() + 16];
        let n = self.noise.write_message(&plain, &mut buf).map_err(other)?;
        write_frame(&mut self.stream, &buf[..n])
    }

    fn open<T: DeserializeOwned>(&mut self, f: &[u8]) -> io::Result<T> {
        let mut buf = vec![0; f.len()];
        let n = self.noise.read_message(f, &mut buf).map_err(other)?;
        postcard::from_bytes(&buf[..n]).map_err(other)
    }

    fn recv<T: DeserializeOwned>(&mut self, wait: Duration) -> io::Result<T> {
        let f = self.frames.recv_timeout(wait).map_err(|_| other("the other computer left"))?;
        self.open(&f)
    }

    fn digits(&self, mac: &Nonce, pc: &Nonce) -> String {
        let h = Sha256::new().chain_update(b"flingdesk-digits").chain_update(&self.hash).chain_update(mac);
        let h = h.chain_update(pc).finalize();
        let n = u64::from_be_bytes(h[..8].try_into().unwrap()) % 1_000_000;
        format!("{:03} {:03}", n / 1000, n % 1000)
    }

    /// Waits for the user and for the other computer's yes; `yes` runs once the user agrees.
    fn confirm(&mut self, ask: Receiver<bool>, yes: impl FnOnce(&mut Link) -> io::Result<()>) -> io::Result<Vec<u8>> {
        let end = Instant::now() + PATIENCE;
        let (mut yes, mut theirs) = (Some(yes), None);
        loop {
            if theirs.is_none() || yes.is_none() {
                match self.frames.recv_timeout(Duration::from_millis(100)) {
                    Ok(f) => theirs = Some(f),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(_) if theirs.is_none() => return Err(other("the other computer left")),
                    Err(_) => {}
                }
            } else {
                thread::sleep(Duration::from_millis(100));
            }
            match ask.try_recv() {
                Ok(true) => {
                    if let Some(f) = yes.take() {
                        f(self)?;
                    }
                }
                Ok(false) => return Err(other("the numbers don't match")),
                Err(_) => {}
            }
            if yes.is_none()
                && let Some(f) = theirs
            {
                return Ok(f);
            }
            if Instant::now() > end {
                return Err(other("nobody answered"));
            }
        }
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

fn nonce() -> Nonce {
    let mut b = [0; 16];
    getrandom::fill(&mut b).expect("no random generator available");
    b
}

/// Names come from the other computer: short, and with nothing that could confuse the screen.
fn tidy(name: String) -> String {
    let s: String = name.chars().filter(|c| !c.is_control()).take(40).collect();
    if s.trim().is_empty() { "the other computer".into() } else { s }
}

type Ask<'a> = &'a dyn Fn(String, String) -> Receiver<bool>;

/// Mac side, after `MAGIC`. Returns the new secret and the PC's name.
pub fn accept(stream: TcpStream, name: &str, ask: Ask) -> io::Result<(String, String)> {
    let mut l = Link::new(stream, false)?;
    let mine = nonce();
    let commit: [u8; 32] = Sha256::digest(mine).into();
    l.send(&(commit, name))?;
    let (theirs, peer): (Nonce, String) = l.recv(STEP)?;
    l.send(&mine)?;
    let peer = tidy(peer);
    let ask = ask(l.digits(&mine, &theirs), peer.clone());
    let f = l.confirm(ask, |_| Ok(()))?;
    if !l.open::<bool>(&f)? {
        return Err(other("refused on the PC"));
    }
    let code = config::new_code();
    l.send(&code)?;
    // The old secret stays valid until the PC has saved the new one.
    if !l.recv::<bool>(STEP)? {
        return Err(other("the PC could not save the pairing"));
    }
    Ok((code, peer))
}

/// Windows side. `save` keeps the secret and the Mac's name.
pub fn request(
    addr: SocketAddr,
    name: &str,
    ask: Ask,
    save: impl FnOnce(String, String) -> io::Result<()>,
) -> io::Result<()> {
    let mut stream = TcpStream::connect_timeout(&addr, STEP)?;
    write_frame(&mut stream, MAGIC)?;
    let mut l = Link::new(stream, true)?;
    let (commit, peer): ([u8; 32], String) = l.recv(STEP)?;
    let mine = nonce();
    l.send(&(mine, name))?;
    let theirs: Nonce = l.recv(STEP)?;
    if commit != <[u8; 32]>::from(Sha256::digest(theirs)) {
        return Err(other("the Mac changed its number"));
    }
    let peer = tidy(peer);
    let ask = ask(l.digits(&theirs, &mine), peer.clone());
    let f = l.confirm(ask, |l| l.send(&true))?;
    let code: String = l.open(&f)?;
    if config::psk(&code).is_none() {
        return Err(other("invalid secret"));
    }
    let saved = save(code, peer);
    l.send(&saved.is_ok())?;
    // Give the last message time to leave before the connection closes.
    let _ = l.frames.recv_timeout(STEP);
    saved
}

/// Handles a request that reached the Mac.
pub fn answer(stream: TcpStream, name: &str) {
    match accept(stream, name, &app::ask) {
        Ok((code, peer)) => {
            app::change(|c| {
                c.code = code;
                c.peer = peer;
            });
            app::set_pairing(false);
            crate::log!("Paired with a new PC.");
        }
        Err(e) => crate::log!("Pairing stopped: {e}"),
    }
    app::withdraw();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{net::TcpListener, sync::mpsc::sync_channel};

    fn say(yes: Option<bool>, seen: std::sync::mpsc::Sender<String>) -> impl Fn(String, String) -> Receiver<bool> {
        move |digits, peer| {
            let _ = seen.send(format!("{digits}|{peer}"));
            let (tx, rx) = sync_channel(1);
            if let Some(y) = yes {
                tx.send(y).unwrap();
            }
            std::mem::forget(tx);
            rx
        }
    }

    type Outcome = (io::Result<(String, String)>, io::Result<()>, Option<(String, String)>, Vec<String>);

    fn run(mac: Option<bool>, pc: Option<bool>) -> Outcome {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let ((a, seen_a), (b, seen_b)) = (channel(), channel());
        let t = thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            assert_eq!(read_frame(&mut s).unwrap(), MAGIC);
            accept(s, "Mac", &say(mac, a))
        });
        let mut got = None;
        let r = request(addr, "P\u{7}C", &say(pc, b), |c, p| {
            got = Some((c, p));
            Ok(())
        });
        (t.join().unwrap(), r, got, vec![seen_a.recv().unwrap(), seen_b.recv().unwrap()])
    }

    #[test]
    fn same_digits_and_same_secret() {
        let (mac, pc, got, seen) = run(Some(true), Some(true));
        pc.unwrap();
        let ((code, peer), (code2, peer2)) = (mac.unwrap(), got.unwrap());
        assert_eq!((code, peer.as_str(), peer2.as_str()), (code2, "PC", "Mac"));
        let (a, b) = (seen[0].split_once('|').unwrap(), seen[1].split_once('|').unwrap());
        assert_eq!(a.0, b.0);
        assert_eq!(a.0.len(), 7);
    }

    #[test]
    fn a_no_on_either_side_stops_everything() {
        for (m, p) in [(Some(false), Some(true)), (Some(true), Some(false)), (None, Some(false)), (Some(false), None)] {
            let (mac, pc, got, _) = run(m, p);
            assert!(mac.is_err() && pc.is_err() && got.is_none(), "{m:?} {p:?}");
        }
    }

    /// Someone in the middle with a session on each side shows different digits.
    #[test]
    fn someone_in_the_middle_is_visible() {
        let pair = || {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let c = TcpStream::connect(l.local_addr().unwrap()).unwrap();
            let t = thread::spawn(move || Link::new(l.accept().unwrap().0, false).unwrap());
            (Link::new(c, true).unwrap(), t.join().unwrap())
        };
        let ((_a, mac), (pc, _b)) = (pair(), pair());
        assert_ne!(mac.digits(&[1; 16], &[2; 16]), pc.digits(&[1; 16], &[2; 16]));
    }
}
