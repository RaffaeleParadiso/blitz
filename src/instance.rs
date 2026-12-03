//! One window at a time: a second launch hands its folder to the window
//! that is already running (which opens it in a new tab) and exits.
//!
//! The running window listens on a loopback-only TCP port and writes the
//! port number to a small file in the user's data folder. Only this machine
//! can connect, and the only thing a caller can ask for is "open this folder".

use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use eframe::egui::Context;

const HELLO: &str = "blitz-open";

/// Set once the UI exists, so the listener can wake it when a request arrives.
static WAKER: OnceLock<Context> = OnceLock::new();

pub fn set_waker(ctx: &Context) {
    let _ = WAKER.set(ctx.clone());
}

fn port_file() -> Option<PathBuf> {
    // A self-contained folder is its own instance, apart from an installed Blitz.
    let dir = match crate::settings::portable_home("blitz") {
        Some(home) => home.join("data"),
        None => dirs::data_local_dir()?.join("blitz"),
    };
    Some(dir.join("instance.port"))
}

/// Asks an already running window to open `folder`. True if one took it.
pub fn hand_over(folder: Option<&Path>) -> bool {
    let Some(port) = port_file().and_then(|f| std::fs::read_to_string(f).ok()).and_then(|t| t.trim().parse::<u16>().ok()) else {
        return false;
    };
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(250)) else { return false };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(800)));
    let folder = folder.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    if writeln!(stream, "{HELLO}\t{folder}").is_err() {
        return false;
    }
    // Something else may be using that port now; only a proper reply counts.
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply).is_ok() && reply.trim() == "ok"
}

/// Becomes the running instance. Folders requested by later launches arrive
/// on the returned channel (an empty path means "just show yourself").
pub fn listen() -> Option<Receiver<PathBuf>> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).ok()?;
    let port = listener.local_addr().ok()?.port();
    let file = port_file()?;
    std::fs::create_dir_all(file.parent()?).ok()?;
    std::fs::write(&file, port.to_string()).ok()?;

    let (tx, rx) = channel();
    std::thread::Builder::new()
        .name("instance".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let _ = stream.set_read_timeout(Some(Duration::from_millis(800)));
                let mut line = String::new();
                let mut reader = BufReader::new(stream);
                if reader.read_line(&mut line).is_err() {
                    continue;
                }
                let Some(folder) = line.trim_end_matches(['\r', '\n']).strip_prefix(HELLO).and_then(|r| r.strip_prefix('\t')) else {
                    continue;
                };
                let _ = writeln!(reader.get_mut(), "ok");
                if tx.send(PathBuf::from(folder)).is_err() {
                    break;
                }
                if let Some(ctx) = WAKER.get() {
                    ctx.request_repaint();
                }
            }
        })
        .ok()?;
    Some(rx)
}
