#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
use flingdesk::{app, config::Config};
use std::process::exit;

const HELP: &str = "\
Flingdesk: your Mac's mouse and keyboard on your Windows PC too.

Open it on both computers and follow the setup. These options are remembered:

  --side left|right|above|below   Mac only: which side the PC is on
  --speed 1.0                     Mac only: pointer speed on the PC (0.1 to 10)
  --sound on|off                  Mac only: play the PC's sound on the Mac
  --mac ADDRESS|auto              Windows only: the Mac's address, if the PC can't find it
  --version";

fn die(msg: impl std::fmt::Display) -> ! {
    flingdesk::log!("Flingdesk can't start: {msg}");
    #[cfg(target_os = "macos")]
    flingdesk::mac_app::alert("Flingdesk can't start", &msg.to_string());
    #[cfg(windows)]
    flingdesk::win_app::alert("Flingdesk can't start", &msg.to_string());
    exit(1)
}

fn parse(cfg: &mut Config, mut args: impl Iterator<Item = String>) -> Result<(), String> {
    let mac = cfg!(target_os = "macos");
    while let Some(a) = args.next() {
        let mut value = || args.next().ok_or(format!("{a} needs a value"));
        match a.as_str() {
            "--side" if mac => {
                let v = value()?;
                cfg.side = flingdesk::layout::Side::parse(&v).ok_or(format!("unknown side: {v}"))?;
            }
            "--speed" if mac => {
                let v: f64 = value()?.parse().map_err(|_| "the speed must be a number".to_string())?;
                if !(0.1..=10.0).contains(&v) {
                    return Err("the speed must be between 0.1 and 10".into());
                }
                cfg.speed = v;
            }
            "--sound" if mac => {
                cfg.audio = match value()?.as_str() {
                    "on" => true,
                    "off" => false,
                    v => return Err(format!("--sound takes on or off, not {v}")),
                }
            }
            "--mac" if cfg!(windows) => cfg.mac = Some(value()?).filter(|v| v != "auto"),
            _ => return Err(format!("unknown option: {a}\n\n{HELP}")),
        }
    }
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(windows)]
    if flingdesk::win_app::special(&args) {
        return;
    }
    match args.first().map(String::as_str) {
        Some("--help" | "-h") => return println!("{HELP}"),
        Some("--version") => return println!("Flingdesk {}", env!("CARGO_PKG_VERSION")),
        _ => {}
    }
    flingdesk::log::open();
    let mut cfg = Config::load().unwrap_or_else(|e| die(e));
    // Opened from the Finder, an app may get arguments of the system's own.
    if let Err(e) = parse(&mut cfg, args.into_iter().filter(|a| !a.starts_with("-psn_"))) {
        eprintln!("{e}");
        exit(2);
    }
    cfg.save().unwrap_or_else(|e| die(e));
    app::init(cfg);
    start()
}

#[cfg(target_os = "macos")]
fn start() {
    use flingdesk::{
        bulk::Bulk, clip, config, mac, mac_app, mac_apps, mac_audio::MacAudio, mac_ui, mac_video, net, pair,
        proto::PORT, video, video::Video,
    };
    use std::{
        net::{Ipv4Addr, TcpListener, UdpSocket},
        sync::Arc,
        thread,
    };

    let any = (Ipv4Addr::UNSPECIFIED, PORT);
    let (tcp, udp) = TcpListener::bind(any)
        .and_then(|t| Ok((t, UdpSocket::bind(any)?)))
        .unwrap_or_else(|e| die(format!("Flingdesk is already open, or another program uses port {PORT} ({e}).")));
    let bulk = Bulk::new(
        config::stage().unwrap_or_else(|e| die(e)),
        config::documents().unwrap_or_else(|e| die(e)),
        mac_ui::MacDesk,
    );
    let video = Video::new(mac_video::MacScreen, 1);
    video::set_global(video.clone());
    let cfg = app::config();
    mac::init(&cfg, bulk.clone());
    let audio = MacAudio::new(cfg.audio);
    mac::set_audio(audio.clone());
    mac_ui::init(bulk.clone());
    mac_apps::unmount_old();
    thread::spawn({
        let bulk = bulk.clone();
        move || bulk.watch_documents()
    });
    let host = mac::MacHost { audio, video, bulk: bulk.clone() };
    thread::spawn(move || clip::watch(bulk));
    thread::spawn(|| net::answer_discovery(udp, || app::config().key(), app::pairing));
    let name = mac_app::name();
    thread::spawn(move || {
        net::serve(tcp, || app::config().key().map(|k| k.psk), Arc::new(host), |s| pair::answer(s, &name))
    });
    mac_app::run()
}

#[cfg(windows)]
fn start() {
    flingdesk::win_app::run()
}

#[cfg(not(any(target_os = "macos", windows)))]
fn start() {
    die("Flingdesk runs on macOS and Windows")
}
