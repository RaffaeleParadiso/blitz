//! Test helper: performs a real mouse drag on the X server (via XTEST) from a
//! point in one window to a point in another, found by window title.
//! usage: xfake SRC_TITLE SRC_W X Y DST_TITLE DST_W X Y   (points; *_W = width the window was asked for)
use std::{thread::sleep, time::Duration};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::*;
use x11rb::protocol::xtest::ConnectionExt as _;

fn title(conn: &impl Connection, w: Window, net: Atom, utf8: Atom) -> String {
    for (prop, ty) in [(net, utf8), (AtomEnum::WM_NAME.into(), AtomEnum::ANY.into())] {
        if let Ok(Ok(r)) = conn.get_property(false, w, prop, ty, 0, 256).map(|c| c.reply()) {
            if !r.value.is_empty() {
                return String::from_utf8_lossy(&r.value).into_owned();
            }
        }
    }
    String::new()
}

fn find(conn: &impl Connection, root: Window, needle: &str, net: Atom, utf8: Atom) -> Option<Window> {
    let mut queue = vec![root];
    while let Some(w) = queue.pop() {
        if title(conn, w, net, utf8).contains(needle) {
            if let Ok(Ok(a)) = conn.get_window_attributes(w).map(|c| c.reply()) {
                if a.map_state == MapState::VIEWABLE {
                    return Some(w);
                }
            }
        }
        if let Ok(Ok(t)) = conn.query_tree(w).map(|c| c.reply()) {
            queue.extend(t.children);
        }
    }
    None
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let num = |i: usize| a[i].parse::<f32>().unwrap();
    let (conn, screen) = x11rb::connect(None)?;
    let root = conn.setup().roots[screen].root;
    let net = conn.intern_atom(false, b"_NET_WM_NAME")?.reply()?.atom;
    let utf8 = conn.intern_atom(false, b"UTF8_STRING")?.reply()?.atom;

    let place = |name: &str, asked_w: f32, x: f32, y: f32| -> Result<(i16, i16), Box<dyn std::error::Error>> {
        let w = find(&conn, root, name, net, utf8).ok_or(format!("no window titled *{name}*"))?;
        let g = conn.get_geometry(w)?.reply()?;
        let o = conn.translate_coordinates(w, root, 0, 0)?.reply()?;
        let scale = g.width as f32 / asked_w;
        println!("window *{name}*: id={w:#x} {}x{} at root ({},{}) scale {scale:.2}", g.width, g.height, o.dst_x, o.dst_y);
        Ok((o.dst_x + (x * scale) as i16, o.dst_y + (y * scale) as i16))
    };
    let from = place(&a[0], num(1), num(2), num(3))?;
    let to = place(&a[4], num(5), num(6), num(7))?;
    println!("drag {from:?} -> {to:?}");

    let motion = |x: i16, y: i16| -> Result<(), Box<dyn std::error::Error>> {
        conn.xtest_fake_input(MOTION_NOTIFY_EVENT, 0, x11rb::CURRENT_TIME, root, x, y, 0)?;
        conn.flush()?;
        Ok(())
    };
    let button = |press: bool| -> Result<(), Box<dyn std::error::Error>> {
        let kind = if press { BUTTON_PRESS_EVENT } else { BUTTON_RELEASE_EVENT };
        conn.xtest_fake_input(kind, 1, x11rb::CURRENT_TIME, root, 0, 0, 0)?;
        conn.flush()?;
        Ok(())
    };
    motion(from.0, from.1)?;
    sleep(Duration::from_millis(400));
    button(true)?;
    sleep(Duration::from_millis(200));
    for k in 1..=6 {
        motion(from.0 + k * 3, from.1 + k * 2)?;
        sleep(Duration::from_millis(40));
    }
    let steps = 30;
    for k in 1..=steps {
        let t = k as f32 / steps as f32;
        motion((from.0 as f32 + (to.0 - from.0) as f32 * t) as i16, (from.1 as f32 + (to.1 - from.1) as f32 * t) as i16)?;
        sleep(Duration::from_millis(35));
    }
    sleep(Duration::from_millis(600));
    let p = conn.query_pointer(root)?.reply()?;
    println!("pointer before release: ({},{}) mask {:#x}", p.root_x, p.root_y, u16::from(p.mask));
    button(false)?;
    sleep(Duration::from_millis(300));
    Ok(())
}
