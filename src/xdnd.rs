//! The source side of XDND, the X11 drag-and-drop protocol, so files can be
//! dragged out of the window into other applications on Linux.
//!
//! The windowing library offers no way to start a drag, so this runs the
//! protocol itself on a private X connection and a worker thread: it follows
//! the pointer, tells whichever window is underneath that files are hovering,
//! and on release hands them over as a `text/uri-list`. It needs an X server
//! (native X11, or XWayland as on WSLg); under pure Wayland there is no way in.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    AtomEnum, ClientMessageEvent, ConnectionExt as _, CreateWindowAux, EventMask, KeyButMask, PropMode,
    SELECTION_NOTIFY_EVENT, SelectionNotifyEvent, SelectionRequestEvent, Window, WindowClass,
};
use x11rb::wrapper::ConnectionExt as _;

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        XdndAware,
        XdndSelection,
        XdndEnter,
        XdndPosition,
        XdndStatus,
        XdndLeave,
        XdndDrop,
        XdndFinished,
        XdndActionCopy,
        TARGETS,
        UTF8_STRING,
        BLITZ_CLOCK,
        URI_LIST: b"text/uri-list",
        TEXT_PLAIN: b"text/plain",
    }
}

/// Highest protocol version we speak.
const VERSION: u32 = 5;

static RUNNING: AtomicBool = AtomicBool::new(false);

/// True while a drag started here is still being tracked or delivered.
pub fn running() -> bool {
    RUNNING.load(Ordering::Relaxed)
}

/// Starts a drag of `paths` that follows the pointer until the mouse button
/// is released. Returns false if one is already under way or no X display
/// is configured.
pub fn start(paths: Vec<PathBuf>) -> bool {
    if paths.is_empty() || std::env::var_os("DISPLAY").is_none_or(|d| d.is_empty()) {
        return false;
    }
    if RUNNING.swap(true, Ordering::SeqCst) {
        return false;
    }
    let spawned = std::thread::Builder::new().name("xdnd".into()).spawn(move || {
        let _ = drag(&paths);
        RUNNING.store(false, Ordering::SeqCst);
    });
    if spawned.is_err() {
        RUNNING.store(false, Ordering::SeqCst);
    }
    spawned.is_ok()
}

/// `file://` URIs, one per line, as drop targets expect them.
pub fn uri_list(paths: &[PathBuf]) -> Vec<u8> {
    let mut out = Vec::new();
    for path in paths {
        out.extend_from_slice(b"file://");
        for &b in path.as_os_str().as_encoded_bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~') {
                out.push(b);
            } else {
                out.extend_from_slice(format!("%{b:02X}").as_bytes());
            }
        }
        out.extend_from_slice(b"\r\n");
    }
    out
}

/// The window under the pointer that accepts drops, and the version it speaks.
struct Target {
    window: Window,
    version: u32,
    /// It said yes to the last position we reported.
    accepts: bool,
    /// A position report is out and its answer has not arrived yet.
    waiting: bool,
    reported: (i16, i16),
}

fn drag(paths: &[PathBuf]) -> Result<(), Box<dyn std::error::Error>> {
    let (conn, screen) = x11rb::connect(None)?;
    let root = conn.setup().roots[screen].root;
    let atoms = Atoms::new(&conn)?.reply()?;
    let uris = uri_list(paths);
    let plain: Vec<u8> = paths.iter().map(|p| p.to_string_lossy().into_owned()).collect::<Vec<_>>().join("\n").into_bytes();

    // An invisible window of our own to own the drag selection and receive replies.
    let me = conn.generate_id()?;
    conn.create_window(
        0,
        me,
        root,
        -10,
        -10,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        0,
        &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )?;
    // A zero-length property change is the standard way to learn the server's clock.
    conn.change_property8(PropMode::APPEND, me, atoms.BLITZ_CLOCK, AtomEnum::STRING, &[])?;
    conn.flush()?;
    let time = loop {
        if let Event::PropertyNotify(e) = conn.wait_for_event()? {
            break e.time;
        }
    };
    conn.set_selection_owner(me, atoms.XdndSelection, time)?;
    conn.flush()?;

    let send = |to: Window, kind: u32, data: [u32; 5]| -> Result<(), Box<dyn std::error::Error>> {
        conn.send_event(false, to, EventMask::NO_EVENT, ClientMessageEvent::new(32, to, kind, data))?;
        Ok(())
    };

    let mut target: Option<Target> = None;
    let mut released_at: Option<Instant> = None;
    let mut dropped_at: Option<Instant> = None;
    let started = Instant::now();

    loop {
        // Replies and data requests.
        while let Some(event) = conn.poll_for_event()? {
            match event {
                Event::ClientMessage(m) if m.type_ == atoms.XdndStatus => {
                    let data = m.data.as_data32();
                    if let Some(t) = target.as_mut().filter(|t| t.window == data[0]) {
                        t.accepts = data[1] & 1 != 0;
                        t.waiting = false;
                    }
                }
                Event::ClientMessage(m) if m.type_ == atoms.XdndFinished => {
                    conn.destroy_window(me)?;
                    conn.flush()?;
                    return Ok(());
                }
                Event::SelectionRequest(request) => serve(&conn, &atoms, &request, &uris, &plain)?,
                Event::SelectionClear(_) => return Ok(()), // someone else started a drag
                _ => {}
            }
        }

        // After the drop, just keep answering until the target says it is done.
        if let Some(at) = dropped_at {
            if at.elapsed() > Duration::from_secs(5) {
                break;
            }
            conn.flush()?;
            std::thread::sleep(Duration::from_millis(4));
            continue;
        }

        let pointer = conn.query_pointer(root)?.reply()?;
        let held = u16::from(pointer.mask) & u16::from(KeyButMask::BUTTON1) != 0;
        let here = (pointer.root_x, pointer.root_y);

        // Which drop-aware window is under the pointer now?
        let under = aware_window_at(&conn, &atoms, root, me, here)?;
        if under.map(|u| u.0) != target.as_ref().map(|t| t.window) {
            if let Some(old) = target.take() {
                send(old.window, atoms.XdndLeave, [me, 0, 0, 0, 0])?;
            }
            if let Some((window, theirs)) = under {
                let version = theirs.min(VERSION);
                send(window, atoms.XdndEnter, [me, version << 24, atoms.URI_LIST, atoms.TEXT_PLAIN, 0])?;
                target = Some(Target { window, version, accepts: false, waiting: false, reported: (i16::MIN, i16::MIN) });
            }
        }
        if let Some(t) = target.as_mut() {
            if !t.waiting && t.reported != here && released_at.is_none() {
                let xy = ((here.0 as u16 as u32) << 16) | here.1 as u16 as u32;
                send(t.window, atoms.XdndPosition, [me, 0, xy, time, atoms.XdndActionCopy])?;
                t.waiting = true;
                t.reported = here;
            }
        }

        // Button released: drop if the target wants it, otherwise call it off.
        if !held && released_at.is_none() {
            released_at = Some(Instant::now());
        }
        if let Some(at) = released_at {
            // Give a slow target a moment to answer the last position first.
            let settled = target.as_ref().is_none_or(|t| !t.waiting) || at.elapsed() > Duration::from_millis(400);
            if settled {
                match &target {
                    Some(t) if t.accepts => {
                        send(t.window, atoms.XdndDrop, [me, 0, time, 0, 0])?;
                        let _ = t.version;
                        dropped_at = Some(Instant::now());
                    }
                    Some(t) => {
                        send(t.window, atoms.XdndLeave, [me, 0, 0, 0, 0])?;
                        break;
                    }
                    None => break,
                }
            }
        }
        // A drag never lasts this long; make sure a stuck button cannot hang the thread.
        if started.elapsed() > Duration::from_secs(600) {
            break;
        }
        conn.flush()?;
        std::thread::sleep(Duration::from_millis(8));
    }
    conn.destroy_window(me)?;
    conn.flush()?;
    Ok(())
}

/// Walks down from the root to the first window at `at` that declares
/// `XdndAware`; returns it with the protocol version it supports.
fn aware_window_at(
    conn: &impl Connection,
    atoms: &Atoms,
    root: Window,
    me: Window,
    at: (i16, i16),
) -> Result<Option<(Window, u32)>, Box<dyn std::error::Error>> {
    let mut window = root;
    for _ in 0..32 {
        let child = conn.translate_coordinates(root, window, at.0, at.1)?.reply()?.child;
        if child == x11rb::NONE || child == me {
            return Ok(None);
        }
        window = child;
        let prop = conn.get_property(false, window, atoms.XdndAware, AtomEnum::ANY, 0, 1)?.reply()?;
        if let Some(version) = prop.value32().and_then(|mut v| v.next()) {
            return Ok(Some((window, version)));
        }
    }
    Ok(None)
}

/// Answers a request for the dragged data.
fn serve(
    conn: &impl Connection,
    atoms: &Atoms,
    request: &SelectionRequestEvent,
    uris: &[u8],
    plain: &[u8],
) -> Result<(), Box<dyn std::error::Error>> {
    // Old clients leave the property unset and mean "use the target's name".
    let property = if request.property == x11rb::NONE { request.target } else { request.property };
    let mut answered = x11rb::NONE;
    if request.selection == atoms.XdndSelection {
        if request.target == atoms.TARGETS {
            let offered = [atoms.TARGETS, atoms.URI_LIST, atoms.TEXT_PLAIN, atoms.UTF8_STRING];
            conn.change_property32(PropMode::REPLACE, request.requestor, property, AtomEnum::ATOM, &offered)?;
            answered = property;
        } else if request.target == atoms.URI_LIST {
            conn.change_property8(PropMode::REPLACE, request.requestor, property, atoms.URI_LIST, uris)?;
            answered = property;
        } else if request.target == atoms.TEXT_PLAIN || request.target == atoms.UTF8_STRING {
            conn.change_property8(PropMode::REPLACE, request.requestor, property, request.target, plain)?;
            answered = property;
        }
    }
    let notify = SelectionNotifyEvent {
        response_type: SELECTION_NOTIFY_EVENT,
        sequence: 0,
        time: request.time,
        requestor: request.requestor,
        selection: request.selection,
        target: request.target,
        property: answered,
    };
    conn.send_event(false, request.requestor, EventMask::NO_EVENT, notify)?;
    conn.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uris_are_escaped() {
        let list = uri_list(&[PathBuf::from("/home/me/my file (1).txt"), PathBuf::from("/tmp/ünï")]);
        assert_eq!(
            String::from_utf8(list).unwrap(),
            "file:///home/me/my%20file%20%281%29.txt\r\nfile:///tmp/%C3%BCn%C3%AF\r\n"
        );
    }
}
