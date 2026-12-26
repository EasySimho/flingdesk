//! Shows a folder of the other computer as a read-only network drive. A tiny WebDAV server,
//! reachable only from this computer, forwards requests over the encrypted connection.
use crate::proto::{Entry, FsData, FsOp};
use std::{
    io::{self, BufRead, BufReader, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    sync::Arc,
    thread,
    time::Duration,
};

const BLOCK: u64 = 512 * 1024;

pub trait Remote: Send + Sync + 'static {
    fn fs(&self, share: u32, path: &[String], op: FsOp) -> Result<FsData, String>;
}

/// Starts the server and returns its port. `token` is the first part of the address: without it,
/// other programs can't read anything.
pub fn start(token: String, remote: Arc<dyn Remote>) -> io::Result<u16> {
    let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = l.local_addr()?.port();
    thread::spawn(move || {
        for s in l.incoming().flatten() {
            let (token, remote) = (token.clone(), remote.clone());
            thread::spawn(move || serve(s, &token, &*remote));
        }
    });
    Ok(port)
}

struct Request {
    method: String,
    path: Vec<String>,
    depth0: bool,
    range: Option<(u64, Option<u64>)>,
}

fn read_request(r: &mut impl BufRead) -> io::Result<Option<Request>> {
    let bad = || io::Error::other("invalid request");
    let line = |r: &mut dyn BufRead| -> io::Result<String> {
        let mut b = vec![];
        io::Read::take(&mut *r, 16 * 1024).read_until(b'\n', &mut b)?;
        Ok(String::from_utf8_lossy(&b).trim_end().to_string())
    };
    let first = line(r)?;
    if first.is_empty() {
        return Ok(None);
    }
    let mut w = first.split(' ');
    let (method, target) = (w.next().ok_or_else(bad)?.to_string(), w.next().ok_or_else(bad)?);
    let target = target.strip_prefix("http://").and_then(|t| t.find('/').map(|i| &t[i..])).unwrap_or(target);
    let path = target.split(['?', '#']).next().unwrap_or("");
    let path = path.split('/').filter(|p| !p.is_empty()).map(decode).collect();
    let (mut len, mut depth0, mut range) = (0u64, false, None);
    for _ in 0..100 {
        let h = line(r)?;
        if h.is_empty() {
            io::copy(&mut io::Read::take(&mut *r, len.min(1 << 20)), &mut io::sink())?;
            return Ok(Some(Request { method, path, depth0, range }));
        }
        let (k, v) = h.split_once(':').ok_or_else(bad)?;
        let v = v.trim();
        match k.to_ascii_lowercase().as_str() {
            "content-length" => len = v.parse().map_err(|_| bad())?,
            "depth" => depth0 = v == "0",
            "range" => {
                range = v
                    .strip_prefix("bytes=")
                    .and_then(|v| v.split_once('-'))
                    .and_then(|(a, b)| Some((a.parse().ok()?, if b.is_empty() { None } else { Some(b.parse().ok()?) })))
            }
            _ => {}
        }
    }
    Err(bad())
}

fn serve(stream: TcpStream, token: &str, remote: &dyn Remote) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(120)));
    let Ok(mut out) = stream.try_clone() else { return };
    let mut r = BufReader::new(stream);
    while let Ok(Some(q)) = read_request(&mut r) {
        if respond(&mut out, &q, token, remote).is_err() {
            break;
        }
    }
}

fn head(out: &mut impl Write, status: &str, extra: &str, len: u64) -> io::Result<()> {
    write!(out, "HTTP/1.1 {status}\r\nDAV: 1\r\nContent-Length: {len}\r\n{extra}\r\n")
}

fn respond(out: &mut TcpStream, q: &Request, token: &str, remote: &dyn Remote) -> io::Result<()> {
    if q.method == "OPTIONS" {
        return head(out, "200 OK", "Allow: OPTIONS, GET, HEAD, PROPFIND\r\nMS-Author-Via: DAV\r\n", 0);
    }
    if !matches!(q.method.as_str(), "GET" | "HEAD" | "PROPFIND") {
        return head(out, "403 Forbidden", "", 0);
    }
    // Windows also asks for the parent folders: they exist, but look empty.
    if q.path.is_empty() {
        let root = Entry { name: String::new(), dir: true, size: 0, mtime: 0 };
        return if q.method == "PROPFIND" {
            multistatus(out, &[("/".into(), root)])
        } else {
            head(out, "403 Forbidden", "", 0)
        };
    }
    let share = q.path.get(1).and_then(|s| s.parse::<u32>().ok());
    let (Some(share), true) = (share, q.path[0] == token) else {
        if q.path == [token] && q.method == "PROPFIND" {
            let e = Entry { name: token.into(), dir: true, size: 0, mtime: 0 };
            return multistatus(out, &[(format!("/{token}/"), e)]);
        }
        return head(out, "404 Not Found", "", 0);
    };
    let rel = &q.path[2..];
    let Ok(FsData::Entries(me)) = remote.fs(share, rel, FsOp::Stat) else {
        return head(out, "404 Not Found", "", 0);
    };
    let Some(me) = me.into_iter().next() else { return head(out, "404 Not Found", "", 0) };
    let mut href: String = q.path.iter().map(|p| format!("/{}", encode(p))).collect();
    if me.dir {
        href.push('/');
    }
    if q.method == "PROPFIND" {
        let mut all = vec![(href.clone(), me.clone())];
        if me.dir && !q.depth0 {
            match remote.fs(share, rel, FsOp::List) {
                Ok(FsData::Entries(list)) => all.extend(list.into_iter().map(|e| {
                    let slash = if e.dir { "/" } else { "" };
                    (format!("{href}{}{slash}", encode(&e.name)), e)
                })),
                _ => return head(out, "403 Forbidden", "", 0),
            }
        }
        return multistatus(out, &all);
    }
    if me.dir {
        return head(out, "403 Forbidden", "", 0);
    }
    let (from, to) = match q.range {
        Some((a, b)) if a < me.size => (a, b.map_or(me.size, |b| b.saturating_add(1).min(me.size))),
        Some(_) => {
            return head(out, "416 Range Not Satisfiable", &format!("Content-Range: bytes */{}\r\n", me.size), 0);
        }
        None => (0, me.size),
    };
    let to = to.max(from);
    let common = format!("Accept-Ranges: bytes\r\nLast-Modified: {}\r\n", http_date(me.mtime));
    if q.range.is_some() {
        let extra = format!("{common}Content-Range: bytes {from}-{}/{}\r\n", to.saturating_sub(1), me.size);
        head(out, "206 Partial Content", &extra, to - from)?;
    } else {
        head(out, "200 OK", &common, to - from)?;
    }
    if q.method == "HEAD" {
        return Ok(());
    }
    let mut at = from;
    while at < to {
        let op = FsOp::Read { offset: at, len: (to - at).min(BLOCK) as u32 };
        match remote.fs(share, rel, op) {
            Ok(FsData::Bytes(b)) if !b.is_empty() => {
                out.write_all(&b)?;
                at += b.len() as u64;
            }
            // The header is already sent: all we can do is stop.
            _ => return Err(io::Error::other("reading stopped")),
        }
    }
    Ok(())
}

fn multistatus(out: &mut impl Write, items: &[(String, Entry)]) -> io::Result<()> {
    let mut x = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?><D:multistatus xmlns:D=\"DAV:\">");
    for (href, e) in items {
        let kind = if e.dir {
            "<D:resourcetype><D:collection/></D:resourcetype>".to_string()
        } else {
            format!("<D:resourcetype/><D:getcontentlength>{}</D:getcontentlength>", e.size)
        };
        x += &format!(
            "<D:response><D:href>{}</D:href><D:propstat><D:prop><D:displayname>{}</D:displayname>\
             <D:getlastmodified>{}</D:getlastmodified>{kind}</D:prop><D:status>HTTP/1.1 200 OK</D:status>\
             </D:propstat></D:response>",
            escape(href),
            escape(&e.name),
            http_date(e.mtime)
        );
    }
    x += "</D:multistatus>";
    head(out, "207 Multi-Status", "Content-Type: application/xml; charset=\"utf-8\"\r\n", x.len() as u64)?;
    out.write_all(x.as_bytes())
}

fn escape(s: &str) -> String {
    let s: String = s.chars().filter(|c| !c.is_control()).collect();
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

pub fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

pub fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let (mut out, mut i) = (vec![], 0);
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| b.get(i + 1..i + 3)).flatten();
        match hex.and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok()) {
            Some(v) => {
                out.push(v);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn http_date(t: u64) -> String {
    let days = (t / 86400) as i64;
    // "Civil from days" algorithm (Gregorian calendar, 400-year eras).
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let y = yoe + era * 400 + (m <= 2) as i64;
    let wd = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"][(days % 7) as usize];
    let mon = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"][m as usize - 1];
    let s = t % 86400;
    format!("{wd}, {d:02} {mon} {y} {:02}:{:02}:{:02} GMT", s / 3600, s / 60 % 60, s % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_and_addresses() {
        assert_eq!(http_date(784_111_777), "Sun, 06 Nov 1994 08:49:37 GMT");
        assert_eq!(http_date(1_709_164_800), "Thu, 29 Feb 2024 00:00:00 GMT");
        assert_eq!(decode(&encode("però 100% / è.txt")), "però 100% / è.txt");
        assert_eq!(decode("a%zz%"), "a%zz%");
    }
}
