use crate::layout::Side;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs, io, path::PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Secret shared by the two computers, from pairing.
    pub code: String,
    /// Name of the other computer.
    pub peer: String,
    /// Mac only: which side of the Mac the Windows PC is on.
    pub side: Side,
    /// Mac only: mouse speed on Windows.
    pub speed: f64,
    /// Mac only: plays the Windows PC's sound.
    pub audio: bool,
    /// Windows only: the Mac's address, if automatic discovery doesn't work.
    pub mac: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Config { code: String::new(), peer: String::new(), side: Side::Right, speed: 1.0, audio: true, mac: None }
    }
}

pub fn path() -> io::Result<PathBuf> {
    let (var, sub) = if cfg!(windows) { ("APPDATA", "") } else { ("HOME", "Library/Application Support") };
    let base = std::env::var_os(var).ok_or_else(|| io::Error::other(format!("missing variable {var}")))?;
    Ok(PathBuf::from(base).join(sub).join("Flingdesk").join("config.toml"))
}

pub fn log() -> io::Result<PathBuf> {
    if cfg!(windows) {
        return Ok(path()?.with_file_name("log.txt"));
    }
    let home = std::env::var_os("HOME").ok_or_else(|| io::Error::other("missing variable HOME"))?;
    Ok(PathBuf::from(home).join("Library/Logs/Flingdesk.log"))
}

/// Staging folder for incoming files.
pub fn stage() -> io::Result<PathBuf> {
    Ok(path()?.with_file_name("incoming"))
}

/// Documents received from the other computer.
pub fn documents() -> io::Result<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let home = std::env::var_os(var).ok_or_else(|| io::Error::other(format!("missing variable {var}")))?;
    Ok(PathBuf::from(home).join("Flingdesk"))
}

/// What protects the connection, and how the two computers recognise each other on the network.
#[derive(Clone, Copy)]
pub struct Key {
    pub psk: [u8; 32],
    pub id: [u8; 8],
}

impl Config {
    /// `None` if the two computers aren't paired yet.
    pub fn key(&self) -> Option<Key> {
        let psk = psk(&self.code)?;
        let id = Sha256::new().chain_update(b"flingdesk-id").chain_update(psk).finalize();
        Some(Key { psk, id: id[..8].try_into().unwrap() })
    }

    pub fn load() -> io::Result<Config> {
        match fs::read_to_string(path()?) {
            Ok(s) => toml::from_str(&s).map_err(|e| io::Error::other(format!("invalid config.toml: {e}"))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(e),
        }
    }

    pub fn save(&self) -> io::Result<()> {
        use io::Write;
        let p = path()?;
        fs::create_dir_all(p.parent().unwrap())?;
        let mut o = fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        // The secret lets you control the PC: only the user may read it.
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        o.open(p)?.write_all(toml::to_string(self).map_err(io::Error::other)?.as_bytes())
    }
}

const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const CODE_LEN: usize = 20;

/// 100 random bits: too many to guess, even with a recording of the traffic.
pub fn new_code() -> String {
    let mut b = [0u8; CODE_LEN];
    getrandom::fill(&mut b).expect("no random generator available");
    let s: Vec<u8> = b.iter().map(|x| ALPHABET[(x & 31) as usize]).collect();
    s.chunks(5).map(|c| std::str::from_utf8(c).unwrap()).collect::<Vec<_>>().join("-")
}

/// Key derived from the secret; forgives lower case, dashes, spaces and O/0, I/L/1.
pub fn psk(code: &str) -> Option<[u8; 32]> {
    let norm: String = code
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| match c.to_ascii_uppercase() {
            'O' => '0',
            'I' | 'L' => '1',
            c => c,
        })
        .collect();
    if norm.len() != CODE_LEN || !norm.bytes().all(|b| ALPHABET.contains(&b)) {
        return None;
    }
    Some(Sha256::digest(format!("flingdesk-v1:{norm}")).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code() {
        let c = new_code();
        assert_eq!(c.len(), 23);
        assert_eq!(psk(&c), psk(&c.to_lowercase().replace('-', " ")));
        assert!(psk("0000O-1111L-22222-33333") == psk("00000-11111-22222-33333"));
        assert!(psk("too-short").is_none() && psk("").is_none());
        assert_ne!(psk(&c), psk(&new_code()));
    }

    #[test]
    fn config_toml() {
        let c = Config { code: "x".into(), peer: String::new(), side: Side::Left, speed: 1.5, audio: false, mac: None };
        let s = toml::to_string(&c).unwrap();
        assert!(s.contains("side = \"left\""), "{s}");
        assert_eq!(toml::from_str::<Config>(&s).unwrap().side, Side::Left);
        // A file saved by an earlier version still works.
        assert!(toml::from_str::<Config>("code = 'x'").unwrap().audio);
    }
}
