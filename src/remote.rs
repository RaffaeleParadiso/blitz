//! Folders on another computer, reached over SSH (SFTP).
//!
//! Blitz does not speak SSH itself. It starts the system's own `ssh` program
//! with the "sftp" subsystem and talks the SFTP file protocol (version 3)
//! over its input and output. Signing in is therefore entirely `ssh`'s
//! business: keys, the agent, `~/.ssh/config` and the list of known hosts
//! are the ones a terminal uses, and nothing secret passes through or is
//! kept by Blitz. When `ssh` has a question (a password, the passphrase of
//! a key, whether to trust a server seen for the first time) it runs Blitz
//! again as its "askpass" helper, which hands the question to the window
//! (see [`askpass_main`]).
//!
//! A remote folder is written `sftp://user@host:port/folder` and carried
//! around as an ordinary path, the way a folder inside an archive is:
//! [`locate`] tells such a path apart and splits it.
//!
//! Nothing here overwrites: a name that is taken gets a number, a file is
//! created only where there is none, and a rename fails if the new name
//! exists. Changes on a server cannot be undone.

use std::collections::{HashMap, VecDeque};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};

use eframe::egui::Context;

use crate::fsx::{Entry, F_DIR, F_HIDDEN, F_SYMLINK, NO_TIME};
use crate::ops::Progress;

// ---------------------------------------------------------------------------
// Addresses
// ---------------------------------------------------------------------------

const SCHEME: &str = "sftp:";

/// The computer a remote folder is on, as `ssh` is told to reach it. The
/// name may be an alias from `~/.ssh/config`.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Host {
    pub user: Option<String>,
    pub name: String,
    pub port: Option<u16>,
}

impl Host {
    /// Reads `user@host:port`. Refuses anything `ssh` could take for an
    /// option or that does not look like a name: this text can come from a
    /// link or a saved place, and ends up on a command line.
    pub fn parse(text: &str) -> Option<Host> {
        let (user, rest) = match text.rsplit_once('@') {
            Some((user, rest)) => (Some(user), rest),
            None => (None, text),
        };
        let (name, port) = if let Some(inner) = rest.strip_prefix('[') {
            // An IPv6 address in brackets.
            let (address, after) = inner.split_once(']')?;
            let port = match after.strip_prefix(':') {
                Some(port) => Some(port),
                None if after.is_empty() => None,
                None => return None,
            };
            (address, port)
        } else {
            match rest.rsplit_once(':') {
                Some((name, port)) => (name, Some(port)),
                None => (rest, None),
            }
        };
        let plain = |s: &str, extra: &[char]| !s.is_empty() && !s.starts_with('-') && s.chars().all(|c| c.is_ascii_alphanumeric() || extra.contains(&c));
        if !plain(name, &['.', '-', '_', ':', '%']) || user.is_some_and(|u| !plain(u, &['.', '-', '_'])) {
            return None;
        }
        let port = match port {
            Some(p) => Some(p.parse::<u16>().ok().filter(|&p| p != 0)?),
            None => None,
        };
        Some(Host { user: user.map(str::to_string), name: name.to_string(), port })
    }

    /// `user@host:port`, as it appears in an address.
    pub fn authority(&self) -> String {
        let mut out = String::new();
        if let Some(user) = &self.user {
            out.push_str(user);
            out.push('@');
        }
        if self.name.contains(':') {
            out.push('[');
            out.push_str(&self.name);
            out.push(']');
        } else {
            out.push_str(&self.name);
        }
        if let Some(port) = self.port {
            out.push_str(&format!(":{port}"));
        }
        out
    }
}

/// Splits the path of a remote folder into the computer it is on and the
/// folder there (always starting with '/'). `None` for every other path.
pub fn locate(path: &Path) -> Option<(Host, String)> {
    let mut parts = path.components();
    let Component::Normal(scheme) = parts.next()? else { return None };
    if !scheme.eq_ignore_ascii_case(SCHEME) {
        return None;
    }
    let Component::Normal(authority) = parts.next()? else { return None };
    let host = Host::parse(authority.to_str()?)?;
    let mut folder = String::new();
    for part in parts {
        let Component::Normal(name) = part else { return None };
        folder.push('/');
        folder.push_str(name.to_str()?);
    }
    if folder.is_empty() {
        folder.push('/');
    }
    Some((host, folder))
}

/// Whether `path` is somewhere other than this computer's own folders: on
/// a server, or on OneDrive (see `onedrive.rs`), which is worked with
/// through the same jobs.
pub fn is_remote(path: &Path) -> bool {
    matches!(path.components().next(), Some(Component::Normal(first)) if first.eq_ignore_ascii_case(SCHEME)) || crate::onedrive::is(path)
}

/// Whether both paths are on the same server, or both on OneDrive: only
/// there can something be moved rather than copied.
pub fn same_place(a: &Path, b: &Path) -> bool {
    match (locate(a), locate(b)) {
        (Some((one, _)), Some((other, _))) => one == other,
        (None, None) => crate::onedrive::is(a) && crate::onedrive::is(b),
        _ => false,
    }
}

/// The path that stands for `folder` on `host`.
pub fn path_of(host: &Host, folder: &str) -> PathBuf {
    let mut path = PathBuf::from(format!("sftp://{}", host.authority()));
    for part in folder.split('/').filter(|part| !part.is_empty() && *part != ".") {
        path.push(part);
    }
    path
}

/// A remote path the way it is written: `sftp://user@host/folder`.
pub fn show(path: &Path) -> Option<String> {
    if crate::onedrive::is(path) {
        return crate::onedrive::show(path);
    }
    let (host, folder) = locate(path)?;
    Some(format!("sftp://{}{folder}", host.authority()))
}

/// What a typed `sftp://` address means.
pub enum Typed {
    /// A folder on a server.
    Folder(PathBuf),
    /// A server with no folder named: its home folder is asked for.
    Home(Host),
}

/// Reads an address typed by the user. `None` if it is not an sftp address
/// at all, an error text if it is one that cannot be used.
pub fn typed(text: &str) -> Option<Result<Typed, String>> {
    if let Some(place) = crate::onedrive::typed(text) {
        return Some(place.map(Typed::Folder));
    }
    let text = text.trim().trim_matches('"').trim();
    let rest = match text.get(..7) {
        Some(start) if start.eq_ignore_ascii_case("sftp://") => &text[7..],
        _ => return None,
    };
    let (authority, folder) = match rest.find('/') {
        Some(at) => (&rest[..at], &rest[at..]),
        None => (rest, ""),
    };
    let Some(host) = Host::parse(authority) else {
        return Some(Err("That address has no usable server name. It is written sftp://user@server/folder.".to_string()));
    };
    // "a/../b" is worked out here, so no ".." ever reaches a path.
    let mut parts: Vec<&str> = Vec::new();
    for part in folder.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            name if cfg!(windows) && !plain_name(name) => return Some(Err(format!("“{name}” cannot be used as a name on this computer."))),
            name => parts.push(name),
        }
    }
    if folder.is_empty() || (parts.len() == 1 && parts[0] == "~") {
        return Some(Ok(Typed::Home(host)));
    }
    Some(Ok(Typed::Folder(path_of(&host, &parts.join("/")))))
}

/// Whether `name` is one plain file name on this computer: not empty, not
/// "." or "..", with no separator in it and nothing that would lead a path
/// somewhere else. Names a server reports are held to this before they are
/// shown or used, so a server cannot steer a download out of its folder.
pub fn plain_name(name: &str) -> bool {
    if name.contains(['/', '\0']) {
        return false;
    }
    let mut parts = Path::new(name).components();
    matches!((parts.next(), parts.next()), (Some(Component::Normal(only)), None) if only == name)
}

// ---------------------------------------------------------------------------
// The SFTP protocol
// ---------------------------------------------------------------------------

const INIT: u8 = 1;
const VERSION: u8 = 2;
const OPEN: u8 = 3;
const CLOSE: u8 = 4;
const READ: u8 = 5;
const WRITE: u8 = 6;
const LSTAT: u8 = 7;
const FSETSTAT: u8 = 10;
const OPENDIR: u8 = 11;
const READDIR: u8 = 12;
const REMOVE: u8 = 13;
const MKDIR: u8 = 14;
const RMDIR: u8 = 15;
const REALPATH: u8 = 16;
const STAT: u8 = 17;
const RENAME: u8 = 18;
const STATUS: u8 = 101;
const HANDLE: u8 = 102;
const DATA: u8 = 103;
const NAME: u8 = 104;
const ATTRS: u8 = 105;

const FX_OK: u32 = 0;
const FX_EOF: u32 = 1;
const FX_NO_SUCH_FILE: u32 = 2;
const FX_PERMISSION_DENIED: u32 = 3;
const FX_UNSUPPORTED: u32 = 8;

const OPEN_READ: u32 = 0x01;
/// Write to a new file; fails if the name is taken.
const OPEN_NEW: u32 = 0x02 | 0x08 | 0x20;

const ATTR_SIZE: u32 = 0x1;
const ATTR_OWNER: u32 = 0x2;
const ATTR_MODE: u32 = 0x4;
const ATTR_TIMES: u32 = 0x8;
const ATTR_EXTENDED: u32 = 0x8000_0000;

const TYPE_MASK: u32 = 0o170000;
const TYPE_DIR: u32 = 0o040000;
const TYPE_LINK: u32 = 0o120000;

/// Bytes asked for or sent in one request, and how many requests are on
/// their way at once: without the second, every chunk would wait for the
/// network's round trip.
const CHUNK: usize = 32 * 1024;
const WINDOW: usize = 48;
/// No honest reply is larger than this.
const LARGEST_REPLY: usize = 4 * 1024 * 1024;

/// A request being put together.
struct Out(Vec<u8>);

impl Out {
    fn new() -> Out {
        Out(Vec::new())
    }
    fn u32(mut self, value: u32) -> Out {
        self.0.extend_from_slice(&value.to_be_bytes());
        self
    }
    fn u64(mut self, value: u64) -> Out {
        self.0.extend_from_slice(&value.to_be_bytes());
        self
    }
    fn bytes(mut self, value: &[u8]) -> Out {
        self.0.extend_from_slice(&(value.len() as u32).to_be_bytes());
        self.0.extend_from_slice(value);
        self
    }
    fn text(self, value: &str) -> Out {
        self.bytes(value.as_bytes())
    }
    /// File attributes: only the access bits and the date, where given.
    fn attrs(self, mode: Option<u32>, modified: Option<u32>) -> Out {
        let mut flags = 0;
        if mode.is_some() {
            flags |= ATTR_MODE;
        }
        if modified.is_some() {
            flags |= ATTR_TIMES;
        }
        let mut out = self.u32(flags);
        if let Some(mode) = mode {
            out = out.u32(mode);
        }
        if let Some(when) = modified {
            out = out.u32(when).u32(when);
        }
        out
    }
}

/// A reply being read.
struct In<'a> {
    data: &'a [u8],
}

fn garbled() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "The server sent an answer that makes no sense.")
}

impl<'a> In<'a> {
    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        if self.data.len() < n {
            return Err(garbled());
        }
        let (head, rest) = self.data.split_at(n);
        self.data = rest;
        Ok(head)
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_be_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn bytes(&mut self) -> io::Result<&'a [u8]> {
        let n = self.u32()? as usize;
        self.take(n)
    }
    fn text(&mut self) -> io::Result<String> {
        Ok(String::from_utf8_lossy(self.bytes()?).into_owned())
    }
    fn attrs(&mut self) -> io::Result<Attrs> {
        let flags = self.u32()?;
        let mut attrs = Attrs::default();
        if flags & ATTR_SIZE != 0 {
            attrs.size = Some(self.u64()?);
        }
        if flags & ATTR_OWNER != 0 {
            self.take(8)?;
        }
        if flags & ATTR_MODE != 0 {
            attrs.mode = Some(self.u32()?);
        }
        if flags & ATTR_TIMES != 0 {
            self.u32()?;
            attrs.modified = Some(self.u32()?);
        }
        if flags & ATTR_EXTENDED != 0 {
            for _ in 0..self.u32()? {
                self.bytes()?;
                self.bytes()?;
            }
        }
        Ok(attrs)
    }
}

/// What a server says about a file.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Attrs {
    pub size: Option<u64>,
    pub mode: Option<u32>,
    pub modified: Option<u32>,
}

impl Attrs {
    fn is_dir(&self) -> bool {
        self.mode.is_some_and(|m| m & TYPE_MASK == TYPE_DIR)
    }
    fn is_link(&self) -> bool {
        self.mode.is_some_and(|m| m & TYPE_MASK == TYPE_LINK)
    }
}

struct Reply {
    kind: u8,
    body: Vec<u8>,
}

impl Reply {
    fn read(&self) -> In<'_> {
        In { data: &self.body }
    }

    /// The error a status reply stands for (`Ok` for "done").
    fn status(&self) -> io::Result<()> {
        if self.kind != STATUS {
            return Err(garbled());
        }
        let mut input = self.read();
        let code = input.u32()?;
        let said = input.text().unwrap_or_default();
        match code {
            FX_OK => Ok(()),
            FX_EOF => Err(io::Error::new(io::ErrorKind::UnexpectedEof, "The end was reached.")),
            FX_NO_SUCH_FILE => Err(io::Error::new(io::ErrorKind::NotFound, "It is not there (any more).")),
            FX_PERMISSION_DENIED => Err(io::Error::new(io::ErrorKind::PermissionDenied, "The server does not allow that.")),
            FX_UNSUPPORTED => Err(io::Error::new(io::ErrorKind::Unsupported, "The server cannot do that.")),
            // "Failure" is all most servers say when a name is taken or a folder is not empty.
            _ if said.is_empty() || said.eq_ignore_ascii_case("failure") => Err(io::Error::other("The server refused.")),
            _ => Err(io::Error::other(format!("The server refused: {said}"))),
        }
    }

    /// The reply must be of `kind`; a status in its place is the error.
    fn expect(&self, kind: u8) -> io::Result<In<'_>> {
        if self.kind == kind {
            return Ok(self.read());
        }
        self.status()?;
        Err(garbled())
    }
}

#[derive(Default)]
struct Waiting {
    /// Requests sent and not yet answered.
    replies: HashMap<u32, Sender<Reply>>,
    /// Why the connection ended, once it has.
    ended: Option<String>,
}

/// One connection to a server. Any number of threads can use it at once:
/// requests carry a number, and a reader thread hands each reply to whoever
/// asked.
pub struct Conn {
    input: Mutex<Box<dyn Write + Send>>,
    waiting: Arc<Mutex<Waiting>>,
    next: AtomicU32,
    /// The `ssh` program carrying the connection; stopped when this is dropped.
    child: Mutex<Option<Child>>,
}

impl Drop for Conn {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

const LOST: &str = "The connection to the server was lost.";

impl Conn {
    /// Starts the conversation over a pair of streams. `said` collects what
    /// the program at the other end prints about its troubles.
    fn over(mut output: impl Read + Send + 'static, mut input: impl Write + Send + 'static, child: Option<Child>, said: Arc<Mutex<String>>, who: &str) -> io::Result<Arc<Conn>> {
        let conn = Conn { input: Mutex::new(Box::new(io::sink())), waiting: Arc::default(), next: AtomicU32::new(1), child: Mutex::new(child) };
        let hello = input.write_all(&[0, 0, 0, 5, INIT, 0, 0, 0, 3]).and_then(|()| input.flush()).and_then(|()| read_packet(&mut output));
        match hello {
            Ok(packet) if packet.first() == Some(&VERSION) => {}
            // `ssh` gave up before the file service answered: it says why.
            _ => {
                // Its last words may still be on their way.
                if let Some(child) = conn.child.lock().unwrap().as_mut() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                std::thread::sleep(std::time::Duration::from_millis(60));
                return Err(io::Error::other(explain(who, &said.lock().unwrap())));
            }
        }
        *conn.input.lock().unwrap() = Box::new(input);
        let waiting = conn.waiting.clone();
        std::thread::Builder::new()
            .name("sftp-replies".into())
            .spawn(move || {
                while let Ok(packet) = read_packet(&mut output) {
                    if packet.len() < 5 {
                        break;
                    }
                    let id = u32::from_be_bytes(packet[1..5].try_into().unwrap());
                    let asker = waiting.lock().unwrap().replies.remove(&id);
                    if let Some(asker) = asker {
                        let _ = asker.send(Reply { kind: packet[0], body: packet[5..].to_vec() });
                    }
                }
                let mut waiting = waiting.lock().unwrap();
                waiting.ended = Some(LOST.to_string());
                // Dropping the senders wakes everyone still waiting.
                waiting.replies.clear();
            })
            .expect("spawn sftp reader thread");
        Ok(Arc::new(conn))
    }

    fn alive(&self) -> bool {
        self.waiting.lock().unwrap().ended.is_none()
    }

    fn lost(&self) -> io::Error {
        let why = self.waiting.lock().unwrap().ended.clone();
        io::Error::new(io::ErrorKind::ConnectionAborted, why.unwrap_or_else(|| LOST.to_string()))
    }

    /// Sends a request; the reply arrives on the returned channel.
    fn send(&self, kind: u8, body: Out) -> io::Result<Receiver<Reply>> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = channel();
        {
            let mut waiting = self.waiting.lock().unwrap();
            if waiting.ended.is_some() {
                drop(waiting);
                return Err(self.lost());
            }
            waiting.replies.insert(id, tx);
        }
        let mut packet = Vec::with_capacity(body.0.len() + 9);
        packet.extend_from_slice(&(body.0.len() as u32 + 5).to_be_bytes());
        packet.push(kind);
        packet.extend_from_slice(&id.to_be_bytes());
        packet.extend_from_slice(&body.0);
        let mut input = self.input.lock().unwrap();
        input.write_all(&packet).and_then(|()| input.flush()).map_err(|_| self.lost())?;
        Ok(rx)
    }

    fn wait(&self, reply: Receiver<Reply>) -> io::Result<Reply> {
        reply.recv().map_err(|_| self.lost())
    }

    fn ask(&self, kind: u8, body: Out) -> io::Result<Reply> {
        let reply = self.send(kind, body)?;
        self.wait(reply)
    }

    /// The full path the server makes of `path` ("." is the home folder).
    pub fn real_path(&self, path: &str) -> io::Result<String> {
        let reply = self.ask(REALPATH, Out::new().text(path))?;
        let mut input = reply.expect(NAME)?;
        if input.u32()? == 0 {
            return Err(garbled());
        }
        input.text()
    }

    /// What `path` is. With `follow`, a link answers for what it leads to.
    pub fn stat(&self, path: &str, follow: bool) -> io::Result<Attrs> {
        let reply = self.ask(if follow { STAT } else { LSTAT }, Out::new().text(path))?;
        reply.expect(ATTRS)?.attrs()
    }

    /// Reads a folder, handing over the names as they arrive.
    pub fn read_dir(&self, path: &str, cancel: &AtomicBool, each: &mut dyn FnMut(Vec<(String, Attrs)>)) -> io::Result<()> {
        let handle = Handle::open(self, OPENDIR, Out::new().text(path))?;
        while !cancel.load(Ordering::Relaxed) {
            let reply = self.ask(READDIR, Out::new().bytes(&handle.id))?;
            if reply.kind == STATUS {
                match reply.status() {
                    Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => break,
                    other => other?,
                }
            }
            let mut input = reply.expect(NAME)?;
            let mut batch = Vec::new();
            for _ in 0..input.u32()? {
                let name = input.text()?;
                let long = input.text()?;
                let mut attrs = input.attrs()?;
                if attrs.mode.is_none() {
                    // An old server: the kind of item is only in the `ls -l` style line.
                    attrs.mode = Some(match long.as_bytes().first() {
                        Some(b'd') => TYPE_DIR,
                        Some(b'l') => TYPE_LINK,
                        _ => 0,
                    });
                }
                if plain_name(&name) {
                    batch.push((name, attrs));
                }
            }
            each(batch);
        }
        Ok(())
    }

    pub fn make_dir(&self, path: &str, mode: u32) -> io::Result<()> {
        self.ask(MKDIR, Out::new().text(path).attrs(Some(mode & 0o777), None))?.status()
    }

    pub fn remove_dir(&self, path: &str) -> io::Result<()> {
        self.ask(RMDIR, Out::new().text(path))?.status()
    }

    pub fn remove_file(&self, path: &str) -> io::Result<()> {
        self.ask(REMOVE, Out::new().text(path))?.status()
    }

    /// Renames or moves within the server. Fails if `to` exists.
    pub fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        self.ask(RENAME, Out::new().text(from).text(to))?.status()
    }
}

fn read_packet(from: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut length = [0u8; 4];
    from.read_exact(&mut length)?;
    let length = u32::from_be_bytes(length) as usize;
    if length == 0 || length > LARGEST_REPLY {
        return Err(garbled());
    }
    let mut packet = vec![0u8; length];
    from.read_exact(&mut packet)?;
    Ok(packet)
}

/// An open file or folder on the server, closed when dropped.
struct Handle<'a> {
    conn: &'a Conn,
    id: Vec<u8>,
}

impl<'a> Handle<'a> {
    fn open(conn: &'a Conn, kind: u8, body: Out) -> io::Result<Handle<'a>> {
        let reply = conn.ask(kind, body)?;
        let id = reply.expect(HANDLE)?.bytes()?.to_vec();
        Ok(Handle { conn, id })
    }

    /// Closes it and says whether that went well (for a written file, this
    /// is when a full disk shows).
    fn close(mut self) -> io::Result<()> {
        let id = std::mem::take(&mut self.id);
        self.conn.ask(CLOSE, Out::new().bytes(&id))?.status()
    }
}

impl Drop for Handle<'_> {
    fn drop(&mut self) {
        if !self.id.is_empty() {
            let _ = self.conn.ask(CLOSE, Out::new().bytes(&self.id));
        }
    }
}

/// Reads a file from the server, several requests ahead.
struct RemoteReader<'a> {
    handle: Handle<'a>,
    /// Where the next request starts.
    ahead: u64,
    /// As far as the file is known to reach; nothing is asked for beyond it
    /// until what was asked has arrived.
    size: u64,
    asked: VecDeque<(u64, usize, Receiver<Reply>)>,
    ended: bool,
}

impl RemoteReader<'_> {
    fn read_at(&self, offset: u64, length: usize) -> io::Result<Receiver<Reply>> {
        self.handle.conn.send(READ, Out::new().bytes(&self.handle.id).u64(offset).u32(length as u32))
    }

    /// The bytes of one reply; empty at the end of the file.
    fn data(reply: &Reply) -> io::Result<Vec<u8>> {
        if reply.kind == STATUS {
            return match reply.status() {
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(Vec::new()),
                Err(e) => Err(e),
                Ok(()) => Err(garbled()),
            };
        }
        Ok(reply.expect(DATA)?.bytes()?.to_vec())
    }

    /// The next stretch of the file; empty when it is all read.
    fn next(&mut self) -> io::Result<Vec<u8>> {
        if self.ended {
            return Ok(Vec::new());
        }
        while self.asked.len() < WINDOW && (self.ahead < self.size || self.asked.is_empty()) {
            self.asked.push_back((self.ahead, CHUNK, self.read_at(self.ahead, CHUNK)?));
            self.ahead += CHUNK as u64;
        }
        let (offset, wanted, reply) = self.asked.pop_front().expect("a request was just queued");
        let conn = self.handle.conn;
        let mut data = Self::data(&conn.wait(reply)?)?;
        // A server may answer with less than was asked for: ask for the rest
        // before going on, or bytes would be missing in the middle.
        while !data.is_empty() && data.len() < wanted {
            let more = Self::data(&conn.wait(self.read_at(offset + data.len() as u64, wanted - data.len())?)?)?;
            if more.is_empty() {
                self.ended = true;
                break;
            }
            data.extend_from_slice(&more);
        }
        if data.is_empty() {
            self.ended = true;
        }
        Ok(data)
    }
}

/// Writes a new file on the server, several requests ahead.
struct RemoteWriter<'a> {
    handle: Handle<'a>,
    offset: u64,
    sent: VecDeque<Receiver<Reply>>,
}

impl RemoteWriter<'_> {
    fn settle(&mut self) -> io::Result<()> {
        match self.sent.pop_front() {
            Some(reply) => self.handle.conn.wait(reply)?.status(),
            None => Ok(()),
        }
    }

    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        for chunk in data.chunks(CHUNK) {
            while self.sent.len() >= WINDOW {
                self.settle()?;
            }
            let request = Out::new().bytes(&self.handle.id).u64(self.offset).bytes(chunk);
            self.sent.push_back(self.handle.conn.send(WRITE, request)?);
            self.offset += chunk.len() as u64;
        }
        Ok(())
    }

    /// Waits until everything has arrived, gives the file its date and closes it.
    fn finish(mut self, modified: Option<i64>) -> io::Result<()> {
        while !self.sent.is_empty() {
            self.settle()?;
        }
        if let Some(when) = modified.and_then(|t| u32::try_from(t).ok()) {
            // A server that cannot set dates still has the file.
            let _ = self.handle.conn.ask(FSETSTAT, Out::new().bytes(&self.handle.id).attrs(None, Some(when)));
        }
        self.handle.close()
    }
}

// ---------------------------------------------------------------------------
// Connecting
// ---------------------------------------------------------------------------

type Slot = Arc<Mutex<Option<Arc<Conn>>>>;

/// One connection per server, kept for as long as Blitz runs.
static POOL: Mutex<Vec<(Host, Slot)>> = Mutex::new(Vec::new());

fn slot(host: &Host) -> Slot {
    let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, slot)) = pool.iter().find(|(h, _)| h == host) {
        return slot.clone();
    }
    pool.push((host.clone(), Slot::default()));
    pool.last().unwrap().1.clone()
}

/// The connection to `host`, made now if there is none (or it has died).
pub fn connect(host: &Host) -> io::Result<Arc<Conn>> {
    let slot = slot(host);
    // Held while connecting, so two tabs opening the same server sign in once.
    let mut held = slot.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(conn) = held.as_ref().filter(|conn| conn.alive()) {
        return Ok(conn.clone());
    }
    *held = None;
    let conn = start(host)?;
    *held = Some(conn.clone());
    Ok(conn)
}

/// The `ssh` program to use: the system's, unless `BLITZ_SSH` names another.
fn ssh_program() -> std::ffi::OsString {
    std::env::var_os("BLITZ_SSH").filter(|p| !p.is_empty()).unwrap_or_else(|| "ssh".into())
}

fn start(host: &Host) -> io::Result<Arc<Conn>> {
    let who = host.authority();
    let mut command = Command::new(ssh_program());
    // The same precautions OpenSSH's own sftp program takes: nothing is
    // forwarded and nothing from the configuration runs in place of the
    // file service.
    command.args(["-T", "-a", "-x", "-oForwardAgent=no", "-oPermitLocalCommand=no", "-oClearAllForwardings=yes", "-oRemoteCommand=none", "-oRequestTTY=no"]);
    command.args(["-oConnectTimeout=20", "-oServerAliveInterval=20", "-oServerAliveCountMax=3"]);
    match askpass_address() {
        Some(address) => {
            // Questions go to the window, through this same program.
            if let Ok(me) = std::env::current_exe() {
                command.env("SSH_ASKPASS", me).env("SSH_ASKPASS_REQUIRE", "force").env(ASKPASS_VAR, address);
            }
        }
        None => {
            command.arg("-oBatchMode=yes");
        }
    }
    if let Some(port) = host.port {
        command.arg("-p").arg(port.to_string());
    }
    if let Some(user) = &host.user {
        command.arg("-l").arg(user);
    }
    command.arg("-s").arg("--").arg(&host.name).arg("sftp");
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // no console window
    }
    let mut child = command.spawn().map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => io::Error::other(if cfg!(windows) {
            "The ssh program was not found. It is the “OpenSSH Client” under Optional features in the Windows settings."
        } else {
            "The ssh program was not found. It comes with the openssh-client package."
        }),
        _ => io::Error::other(format!("Could not start ssh: {e}")),
    })?;
    let (input, output, errors) = (child.stdin.take().unwrap(), child.stdout.take().unwrap(), child.stderr.take().unwrap());
    let said = Arc::new(Mutex::new(String::new()));
    let notes = said.clone();
    std::thread::spawn(move || {
        for line in BufReader::new(errors).lines().map_while(Result::ok) {
            let mut notes = notes.lock().unwrap();
            // Only the end matters, and a chatty server must not fill the memory.
            if notes.len() > 16_000 {
                notes.clear();
            }
            notes.push_str(&line);
            notes.push('\n');
        }
    });
    Conn::over(output, input, Some(child), said, &who)
}

/// Turns what `ssh` printed before giving up into one sentence.
fn explain(who: &str, said: &str) -> String {
    if said.contains("REMOTE HOST IDENTIFICATION HAS CHANGED") {
        return format!(
            "{who} is not the server it was the last time: its identity has changed, so nothing was sent to it. If the server was set up anew, remove its old line from the known_hosts file of ssh and connect again."
        );
    }
    let noise = |line: &str| line.is_empty() || line.starts_with("Warning: Permanently added") || line.starts_with("debug") || line.starts_with("Connection to ") || line.starts_with("**");
    let last = said.lines().map(str::trim).filter(|line| !noise(line)).next_back().unwrap_or("");
    let last = last.strip_prefix("ssh: ").unwrap_or(last);
    let lower = last.to_ascii_lowercase();
    let why = if lower.contains("permission denied") {
        "the server did not accept the sign-in.".to_string()
    } else if lower.contains("could not resolve hostname") {
        "there is no server by that name.".to_string()
    } else if lower.contains("timed out") {
        "the server did not answer in time.".to_string()
    } else if lower.contains("connection refused") {
        "the server refuses connections on that port.".to_string()
    } else if lower.contains("host key verification failed") {
        "the server was not trusted.".to_string()
    } else if lower.contains("subsystem request failed") {
        "the server does not offer file access (SFTP).".to_string()
    } else if last.is_empty() {
        "ssh gave no reason.".to_string()
    } else {
        last.to_string()
    };
    format!("Could not connect to {who}: {why}")
}

// ---------------------------------------------------------------------------
// Questions from ssh
// ---------------------------------------------------------------------------

const ASKPASS_VAR: &str = "BLITZ_ASKPASS";

/// Something `ssh` needs to know before it can connect.
pub struct Question {
    /// The question, in ssh's own words.
    pub prompt: String,
    /// The answer; `None` (or dropping this) gives up.
    pub reply: Sender<Option<String>>,
}

impl Question {
    /// Whether this is "do you trust this server?" rather than a secret to type.
    pub fn yes_no(&self) -> bool {
        self.prompt.contains("(yes/no")
    }
}

struct Window {
    ctx: Context,
    questions: Sender<Question>,
}

static WINDOW_LINK: OnceLock<Window> = OnceLock::new();

/// Lets `ssh` put its questions to the window. They arrive on the returned
/// channel; without this, a server that asks for anything is refused.
pub fn attach(ctx: &Context) -> Receiver<Question> {
    let (questions, rx) = channel();
    let _ = WINDOW_LINK.set(Window { ctx: ctx.clone(), questions });
    rx
}

fn random_token() -> String {
    use std::hash::{BuildHasher, Hasher};
    let part = || std::collections::hash_map::RandomState::new().build_hasher().finish();
    format!("{:016x}{:016x}", part(), part())
}

/// Where the askpass helper finds the window: a loopback port and a secret
/// only the `ssh` programs started here are told.
fn askpass_address() -> Option<&'static str> {
    static ADDRESS: OnceLock<Option<String>> = OnceLock::new();
    ADDRESS
        .get_or_init(|| {
            let window = WINDOW_LINK.get()?;
            let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).ok()?;
            let port = listener.local_addr().ok()?.port();
            let token = random_token();
            let secret = token.clone();
            std::thread::Builder::new()
                .name("ssh-questions".into())
                .spawn(move || {
                    for stream in listener.incoming().flatten() {
                        let secret = secret.clone();
                        std::thread::spawn(move || {
                            let _ = answer_helper(stream, &secret, window);
                        });
                    }
                })
                .ok()?;
            Some(format!("{port} {token}"))
        })
        .as_deref()
}

fn escape(text: &str) -> String {
    text.replace('\\', "\\\\").replace('\r', "").replace('\n', "\\n")
}

fn unescape(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some('n') => out.push('\n'),
                Some(other) => out.push(other),
                None => {}
            },
            _ => out.push(c),
        }
    }
    out
}

/// One helper has called: pass its question on and send the answer back.
fn answer_helper(stream: std::net::TcpStream, secret: &str, window: &Window) -> io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let mut line = || lines.next().unwrap_or_else(|| Err(io::ErrorKind::UnexpectedEof.into()));
    if line()? != secret {
        return Ok(());
    }
    let prompt = unescape(&line()?);
    let (reply, answer) = channel();
    let asked = window.questions.send(Question { prompt, reply }).is_ok();
    window.ctx.request_repaint();
    let answer = if asked { answer.recv().ok().flatten() } else { None };
    let mut stream = stream;
    match answer {
        Some(text) => writeln!(stream, "+{}", escape(&text)),
        None => writeln!(stream, "-"),
    }
}

/// When `ssh` runs this program to ask something, this passes the question
/// to the window that started `ssh`, prints the answer for `ssh` to read
/// and returns the exit code. `None` when the program was started normally.
pub fn askpass_main() -> Option<i32> {
    let address = std::env::var(ASKPASS_VAR).ok()?;
    let ask = || -> Option<String> {
        let (port, token) = address.split_once(' ')?;
        let prompt = std::env::args().nth(1).unwrap_or_default();
        let mut stream = std::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port.parse::<u16>().ok()?)).ok()?;
        writeln!(stream, "{token}\n{}", escape(&prompt)).ok()?;
        let mut answer = String::new();
        BufReader::new(stream).read_line(&mut answer).ok()?;
        Some(unescape(answer.trim_end_matches(['\r', '\n']).strip_prefix('+')?))
    };
    Some(match ask() {
        Some(answer) => {
            let mut out = io::stdout();
            let _ = writeln!(out, "{answer}");
            let _ = out.flush();
            0
        }
        None => 1,
    })
}

// ---------------------------------------------------------------------------
// Browsing
// ---------------------------------------------------------------------------

fn join(folder: &str, name: &str) -> String {
    if folder.ends_with('/') { format!("{folder}{name}") } else { format!("{folder}/{name}") }
}

/// Lists a folder on a server for a tab.
pub fn list(host: &Host, folder: &str, cancel: &AtomicBool, sink: &mut dyn FnMut(Vec<Entry>)) -> io::Result<()> {
    let conn = connect(host)?;
    let mut sent_any = false;
    let mut pass = |conn: &Conn, sent_any: &mut bool| {
        conn.read_dir(folder, cancel, &mut |batch| {
            // A link is shown as what it leads to; ask for all of them at once.
            let targets: Vec<Option<io::Result<Receiver<Reply>>>> =
                batch.iter().map(|(name, attrs)| attrs.is_link().then(|| conn.send(STAT, Out::new().text(&join(folder, name))))).collect();
            let mut entries = Vec::with_capacity(batch.len());
            for ((name, mut attrs), target) in batch.into_iter().zip(targets) {
                let mut flags = if name.starts_with('.') { F_HIDDEN } else { 0 };
                if let Some(target) = target {
                    flags |= F_SYMLINK;
                    let found = target.and_then(|reply| conn.wait(reply)).and_then(|reply| reply.expect(ATTRS)?.attrs());
                    if let Ok(found) = found {
                        attrs = found;
                    }
                }
                if attrs.is_dir() {
                    flags |= F_DIR;
                }
                let size = if attrs.is_dir() { 0 } else { attrs.size.unwrap_or(0) };
                entries.push(Entry::new(name, size, attrs.modified.map_or(NO_TIME, i64::from), flags));
            }
            *sent_any = true;
            sink(entries);
        })
    };
    match pass(&conn, &mut sent_any) {
        // A connection that died while nobody looked (the computer slept, the
        // network changed): connect once more before giving up.
        Err(e) if e.kind() == io::ErrorKind::ConnectionAborted && !sent_any => {
            drop(conn);
            let conn = connect(host)?;
            pass(&conn, &mut sent_any)
        }
        other => other,
    }
}

/// The home folder on `host`, as a path for a tab.
pub fn home(host: &Host) -> io::Result<PathBuf> {
    let folder = connect(host)?.real_path(".")?;
    Ok(path_of(host, &folder))
}

/// Whether opening a file by this name would run it rather than show it.
/// Such a file is not opened straight from a server: what a double click
/// starts should be something the user put on this computer on purpose.
pub fn runs_when_opened(name: &str) -> bool {
    const RUN: [&str; 27] = [
        "exe", "msi", "msp", "com", "scr", "pif", "cpl", "bat", "cmd", "ps1", "vbs", "vbe", "js", "jse", "wsf", "wsh", "hta", "lnk", "url", "reg", "jar", "appimage", "desktop", "sh", "bash", "run", "msc",
    ];
    name.rsplit_once('.').is_some_and(|(_, ending)| RUN.contains(&ending.to_ascii_lowercase().as_str()))
}

/// Fetches one file to a temporary folder and opens it with its usual
/// program. Runs on its own thread; trouble is reported through `notes`.
/// What the program then saves stays on this computer.
pub fn open_item(path: PathBuf, notes: Sender<String>) {
    std::thread::spawn(move || {
        let fetch = || -> io::Result<PathBuf> {
            let folder = crate::arcview::temp_folder();
            std::fs::create_dir_all(&folder)?;
            let from = Loc::of(&path)?;
            let to = Loc::Disk(folder.join(from.name()));
            let meta = from.meta(true)?;
            let quiet = Progress::default();
            let mut run = Run { p: &quiet, ctx: None, out: Outcome::default() };
            run.copy_file(&from, &to, &meta)?;
            Ok(folder.join(from.name()))
        };
        let outcome = match fetch() {
            Ok(file) => crate::platform::open_path(&file),
            Err(e) if crate::onedrive::is(&path) => Err(format!("Could not fetch it from OneDrive: {e}")),
            Err(e) => Err(format!("Could not fetch it from the server: {e}")),
        };
        if let Err(why) = outcome {
            let _ = notes.send(why);
        }
    });
}

// ---------------------------------------------------------------------------
// Copying, moving, deleting
// ---------------------------------------------------------------------------

/// Work on a server, run by the file-operation worker. Paths are written
/// the way tabs write them; either side of a copy may be on this computer.
#[derive(Clone)]
pub enum Job {
    /// Copy `sources` into the folder `dest`. With `moving` (both on the
    /// same server only) they are moved there instead.
    Copy { sources: Vec<PathBuf>, dest: PathBuf, moving: bool },
    Delete { paths: Vec<PathBuf> },
    Rename { from: PathBuf, to: PathBuf },
    NewFolder { path: PathBuf },
}

impl Job {
    pub fn title(&self) -> &'static str {
        match self {
            Job::Copy { moving: true, .. } => "Moving",
            Job::Copy { sources, dest, .. } => match (sources.first().is_some_and(|s| is_remote(s)), is_remote(dest)) {
                (false, true) => "Uploading",
                (true, false) => "Downloading",
                _ => "Copying",
            },
            Job::Delete { paths } if paths.first().is_some_and(|p| crate::onedrive::is(p)) => "Deleting from OneDrive",
            Job::Delete { .. } => "Deleting from the server",
            Job::Rename { .. } => "Renaming",
            Job::NewFolder { .. } => "Creating a folder",
        }
    }

    /// The folder whose listing changes.
    pub fn affects(&self) -> Option<PathBuf> {
        match self {
            Job::Copy { dest, .. } => Some(dest.clone()),
            Job::Delete { paths } => paths.first().and_then(|p| p.parent()).map(Path::to_path_buf),
            Job::Rename { to: path, .. } | Job::NewFolder { path } => path.parent().map(Path::to_path_buf),
        }
    }
}

#[derive(Default)]
pub struct Outcome {
    /// Names that appeared in the destination folder.
    pub created: Vec<String>,
    pub errors: Vec<String>,
    pub failures: u64,
}

/// A file or folder on this computer, on a server or on OneDrive.
#[derive(Clone)]
enum Loc {
    Disk(PathBuf),
    Server(Arc<Conn>, Host, String),
    /// On OneDrive, by its path there.
    Cloud(String),
}

struct Meta {
    dir: bool,
    link: bool,
    size: u64,
    modified: Option<i64>,
    /// Unix access bits, where known.
    mode: Option<u32>,
}

impl Loc {
    fn of(path: &Path) -> io::Result<Loc> {
        if crate::onedrive::is(path) {
            return crate::onedrive::locate(path).map(Loc::Cloud).ok_or_else(|| io::Error::other("That is not a usable OneDrive address."));
        }
        match locate(path) {
            Some((host, folder)) => Ok(Loc::Server(connect(&host)?, host, folder)),
            None if is_remote(path) => Err(io::Error::other("That is not a usable sftp address.")),
            None => Ok(Loc::Disk(path.to_path_buf())),
        }
    }

    fn child(&self, name: &str) -> Loc {
        match self {
            Loc::Disk(path) => Loc::Disk(path.join(name)),
            Loc::Server(conn, host, path) => Loc::Server(conn.clone(), host.clone(), join(path, name)),
            Loc::Cloud(path) => Loc::Cloud(join(path, name)),
        }
    }

    fn name(&self) -> String {
        match self {
            Loc::Disk(path) => path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            Loc::Server(_, _, path) | Loc::Cloud(path) => path.rsplit('/').next().unwrap_or_default().to_string(),
        }
    }

    /// How it is named in a message.
    fn shown(&self) -> String {
        match self {
            Loc::Disk(path) => path.display().to_string(),
            Loc::Server(_, host, path) => format!("sftp://{}{path}", host.authority()),
            Loc::Cloud(path) => format!("onedrive:/{path}"),
        }
    }

    fn same_server(&self, other: &Loc) -> bool {
        match (self, other) {
            (Loc::Server(a, ..), Loc::Server(b, ..)) => Arc::ptr_eq(a, b),
            (Loc::Cloud(_), Loc::Cloud(_)) => true,
            _ => false,
        }
    }

    /// Where it is on its server or on OneDrive, and whether names there
    /// differ by capitals. `None` on this computer.
    fn far_path(&self) -> Option<(&str, bool)> {
        match self {
            Loc::Disk(_) => None,
            Loc::Server(_, _, path) => Some((path, true)),
            Loc::Cloud(path) => Some((path, false)),
        }
    }

    /// Gives it the place and name of `to`, on the same server or on OneDrive.
    fn rename_to(&self, to: &Loc) -> io::Result<()> {
        match (self, to) {
            (Loc::Server(conn, _, old), Loc::Server(_, _, new)) if self.same_server(to) => conn.rename(old, new),
            (Loc::Cloud(old), Loc::Cloud(new)) => crate::onedrive::rename(old, new),
            _ => Err(io::Error::other("it can only be renamed or moved where it is")),
        }
    }

    /// What it is. A link answers for itself unless `follow` is set.
    fn meta(&self, follow: bool) -> io::Result<Meta> {
        match self {
            Loc::Disk(path) => {
                let md = if follow { std::fs::metadata(path)? } else { std::fs::symlink_metadata(path)? };
                let modified = md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64);
                #[cfg(unix)]
                let mode = Some(std::os::unix::fs::PermissionsExt::mode(&md.permissions()));
                #[cfg(not(unix))]
                let mode = None;
                Ok(Meta { dir: md.is_dir(), link: md.file_type().is_symlink(), size: md.len(), modified, mode })
            }
            Loc::Server(conn, _, path) => {
                let attrs = conn.stat(path, follow)?;
                Ok(Meta { dir: attrs.is_dir(), link: attrs.is_link(), size: attrs.size.unwrap_or(0), modified: attrs.modified.map(i64::from), mode: attrs.mode })
            }
            Loc::Cloud(path) => {
                let item = crate::onedrive::item(path)?;
                Ok(Meta { dir: item.dir, link: false, size: item.size, modified: item.modified, mode: None })
            }
        }
    }

    /// Whether the name is taken.
    fn exists(&self) -> io::Result<bool> {
        match self.meta(false) {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    fn list(&self, cancel: &AtomicBool) -> io::Result<Vec<String>> {
        match self {
            Loc::Disk(path) => std::fs::read_dir(path)?.map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned())).collect(),
            Loc::Server(conn, _, path) => {
                let mut names = Vec::new();
                conn.read_dir(path, cancel, &mut |batch| names.extend(batch.into_iter().map(|(name, _)| name)))?;
                Ok(names)
            }
            Loc::Cloud(path) => {
                let mut names = Vec::new();
                crate::onedrive::children(path, cancel, &mut |batch| names.extend(batch.into_iter().map(|item| item.name)))?;
                Ok(names)
            }
        }
    }

    fn make_dir(&self, mode: Option<u32>) -> io::Result<()> {
        match self {
            Loc::Disk(path) => std::fs::create_dir(path),
            // Whatever the original allows, its owner must be able to fill the copy.
            Loc::Server(conn, _, path) => conn.make_dir(path, mode.unwrap_or(0o755) | 0o700),
            Loc::Cloud(path) => crate::onedrive::make_dir(path),
        }
    }

    fn remove_file(&self) -> io::Result<()> {
        match self {
            Loc::Disk(path) => std::fs::remove_file(path),
            Loc::Server(conn, _, path) => conn.remove_file(path),
            Loc::Cloud(path) => crate::onedrive::delete(path),
        }
    }

    fn remove_dir(&self) -> io::Result<()> {
        match self {
            Loc::Disk(path) => std::fs::remove_dir(path),
            Loc::Server(conn, _, path) => conn.remove_dir(path),
            Loc::Cloud(path) => crate::onedrive::delete(path),
        }
    }

    /// Takes away what a copy that did not finish left behind. On OneDrive
    /// that is nothing: a file appears there only once it is complete, so
    /// whatever has that name now was not made by this copy.
    fn take_back(&self) {
        if !matches!(self, Loc::Cloud(_)) {
            let _ = self.remove_file();
        }
    }
}

enum Reader<'a> {
    Disk(std::fs::File),
    Server(RemoteReader<'a>),
    Cloud(crate::onedrive::Download),
}

impl Reader<'_> {
    fn next(&mut self) -> io::Result<Vec<u8>> {
        match self {
            Reader::Disk(file) => {
                let mut data = vec![0u8; 8 * CHUNK];
                let n = file.read(&mut data)?;
                data.truncate(n);
                Ok(data)
            }
            Reader::Server(reader) => reader.next(),
            Reader::Cloud(download) => download.next(),
        }
    }
}

enum Writer<'a> {
    Disk(std::fs::File),
    Server(RemoteWriter<'a>),
    Cloud(crate::onedrive::Upload),
}

impl Writer<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        match self {
            Writer::Disk(file) => file.write_all(data),
            Writer::Server(writer) => writer.write(data),
            Writer::Cloud(upload) => upload.write(data),
        }
    }

    fn finish(self, modified: Option<i64>) -> io::Result<()> {
        match self {
            Writer::Disk(file) => {
                file.sync_data()?;
                if let Some(when) = modified.and_then(|t| u64::try_from(t).ok()) {
                    let _ = file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(when));
                }
                Ok(())
            }
            Writer::Server(writer) => writer.finish(modified),
            Writer::Cloud(upload) => upload.finish(modified),
        }
    }
}

impl Loc {
    fn reader(&self, size: u64) -> io::Result<Reader<'_>> {
        Ok(match self {
            Loc::Disk(path) => Reader::Disk(std::fs::File::open(path)?),
            Loc::Server(conn, _, path) => {
                let handle = Handle::open(conn, OPEN, Out::new().text(path).u32(OPEN_READ).attrs(None, None))?;
                Reader::Server(RemoteReader { handle, ahead: 0, size, asked: VecDeque::new(), ended: false })
            }
            Loc::Cloud(path) => Reader::Cloud(crate::onedrive::download(path)?),
        })
    }

    /// A new file to write `size` bytes to; fails if the name is taken.
    fn writer(&self, mode: Option<u32>, size: u64) -> io::Result<Writer<'_>> {
        Ok(match self {
            Loc::Disk(path) => {
                let mut options = std::fs::OpenOptions::new();
                options.write(true).create_new(true);
                #[cfg(unix)]
                if let Some(mode) = mode {
                    std::os::unix::fs::OpenOptionsExt::mode(&mut options, mode & 0o777);
                }
                #[cfg(not(unix))]
                let _ = mode;
                Writer::Disk(options.open(path)?)
            }
            Loc::Server(conn, _, path) => {
                let access = mode.map_or(0o644, |m| m & 0o777);
                let handle = Handle::open(conn, OPEN, Out::new().text(path).u32(OPEN_NEW).attrs(Some(access), None))?;
                Writer::Server(RemoteWriter { handle, offset: 0, sent: VecDeque::new() })
            }
            Loc::Cloud(path) => Writer::Cloud(crate::onedrive::upload(path, size)?),
        })
    }
}

struct Run<'a> {
    p: &'a Progress,
    ctx: Option<&'a Context>,
    out: Outcome,
}

/// Carries out `job`, counting progress in `p` and stopping when it says so.
pub fn run(job: Job, p: &Progress, ctx: &Context) -> Outcome {
    let mut run = Run { p, ctx: Some(ctx), out: Outcome::default() };
    if let Err(e) = run.go(job) {
        run.out.failures += 1;
        run.out.errors.push(e.to_string());
    }
    run.out
}

impl Run<'_> {
    fn cancelled(&self) -> bool {
        self.p.cancel.load(Ordering::Relaxed)
    }

    fn fail(&mut self, at: &Loc, e: impl std::fmt::Display) {
        self.out.failures += 1;
        if self.out.errors.len() < 50 {
            self.out.errors.push(format!("{}: {e}", at.shown()));
        }
    }

    fn tick(&self) {
        self.p.done_items.fetch_add(1, Ordering::Relaxed);
        if let Some(ctx) = self.ctx {
            ctx.request_repaint();
        }
    }

    fn go(&mut self, job: Job) -> io::Result<()> {
        match job {
            Job::Copy { sources, dest, moving } => {
                let dest = Loc::of(&dest)?;
                let sources = sources.iter().map(|s| Loc::of(s)).collect::<io::Result<Vec<Loc>>>()?;
                if !moving {
                    let total: u64 = sources.iter().map(|s| self.measure(s)).sum();
                    self.p.total_bytes.store(total, Ordering::Relaxed);
                }
                for source in sources {
                    if self.cancelled() {
                        break;
                    }
                    self.place(&source, &dest, moving);
                    self.tick();
                }
            }
            Job::Delete { paths } => {
                for path in paths {
                    if self.cancelled() {
                        break;
                    }
                    let item = Loc::of(&path)?;
                    self.delete(&item);
                    self.tick();
                }
            }
            Job::Rename { from, to } => {
                let (from, to) = (Loc::of(&from)?, Loc::of(&to)?);
                match from.rename_to(&to) {
                    Ok(()) => self.out.created.push(to.name()),
                    Err(e) => self.fail(&from, e),
                }
                self.tick();
            }
            Job::NewFolder { path } => {
                let folder = Loc::of(&path)?;
                match folder.make_dir(None) {
                    Ok(()) => self.out.created.push(folder.name()),
                    Err(e) => self.fail(&folder, e),
                }
                self.tick();
            }
        }
        Ok(())
    }

    /// Puts one selected item into the folder `dest`, under a free name.
    fn place(&mut self, source: &Loc, dest: &Loc, moving: bool) {
        if let (Some((from, exact)), Some((into, _)), true) = (source.far_path(), dest.far_path(), source.same_server(dest)) {
            let (from, into) = if exact { (from.to_string(), into.to_string()) } else { (from.to_lowercase(), into.to_lowercase()) };
            if into == from || into.starts_with(&format!("{from}/")) {
                self.fail(source, "a folder cannot go into itself");
                return;
            }
        }
        let name = source.name();
        if moving {
            if !source.same_server(dest) {
                self.fail(source, "it can only be moved within one server");
                return;
            }
            if dest.child(&name).shown() == source.shown() {
                return; // already there
            }
            let moved = free_name(dest, &name).and_then(|free| {
                source.rename_to(&dest.child(&free))?;
                Ok(free)
            });
            match moved {
                Ok(free) => self.out.created.push(free),
                Err(e) => self.fail(source, e),
            }
            return;
        }
        let target = match free_name(dest, &name) {
            Ok(free) => dest.child(&free),
            Err(e) => return self.fail(dest, e),
        };
        self.copy_tree(source, &target, true);
        if target.exists().unwrap_or(false) {
            self.out.created.push(target.name());
        }
    }

    /// The bytes in everything below `item`, for the progress bar.
    fn measure(&self, item: &Loc) -> u64 {
        if self.cancelled() {
            return 0;
        }
        match item.meta(false) {
            // OneDrive knows how much a folder holds; nothing has to be walked.
            Ok(meta) if matches!(item, Loc::Cloud(_)) => meta.size,
            Ok(meta) if meta.dir && !meta.link => item.list(&self.p.cancel).unwrap_or_default().iter().map(|name| self.measure(&item.child(name))).sum(),
            Ok(meta) if !meta.link => meta.size,
            _ => 0,
        }
    }

    fn copy_tree(&mut self, from: &Loc, to: &Loc, top: bool) {
        if self.cancelled() {
            return;
        }
        // What the user picked is taken as what it shows as; links further
        // down are left out, so a loop of links cannot go on for ever.
        let meta = match from.meta(top) {
            Ok(meta) => meta,
            Err(e) => return self.fail(from, e),
        };
        if meta.link {
            return self.fail(from, "a link, which was not copied");
        }
        if matches!(to, Loc::Disk(_)) && !local_name_ok(&to.name()) {
            return self.fail(from, "its name cannot be used on this computer");
        }
        if !meta.dir {
            if let Err(e) = self.copy_file(from, to, &meta) {
                self.fail(from, e);
            }
            return;
        }
        if let Err(e) = to.make_dir(meta.mode) {
            return self.fail(to, e);
        }
        match from.list(&self.p.cancel) {
            Ok(names) => {
                for name in names {
                    self.copy_tree(&from.child(&name), &to.child(&name), false);
                }
            }
            Err(e) => self.fail(from, e),
        }
    }

    /// Copies one file to a name that must be free. Stopped or failed half
    /// way, what was written is removed again.
    fn copy_file(&mut self, from: &Loc, to: &Loc, meta: &Meta) -> io::Result<()> {
        let mut reader = from.reader(meta.size)?;
        let mut writer = to.writer(meta.mode, meta.size)?;
        let mut pump = || -> io::Result<bool> {
            loop {
                while self.p.paused.load(Ordering::Relaxed) && !self.cancelled() {
                    std::thread::sleep(std::time::Duration::from_millis(60));
                }
                if self.cancelled() {
                    return Ok(false);
                }
                let data = reader.next()?;
                if data.is_empty() {
                    return Ok(true);
                }
                writer.write(&data)?;
                self.p.done_bytes.fetch_add(data.len() as u64, Ordering::Relaxed);
                if let Some(ctx) = self.ctx {
                    ctx.request_repaint();
                }
            }
        };
        let result = match pump() {
            Ok(true) => writer.finish(meta.modified),
            Ok(false) => {
                drop(writer);
                to.take_back();
                return Ok(());
            }
            Err(e) => {
                drop(writer);
                Err(e)
            }
        };
        if result.is_err() {
            to.take_back();
        }
        result
    }

    fn delete(&mut self, item: &Loc) {
        if self.cancelled() {
            return;
        }
        let meta = match item.meta(false) {
            Ok(meta) => meta,
            Err(e) => return self.fail(item, e),
        };
        // A link is removed itself; what it leads to is never touched. On
        // OneDrive a folder goes to its recycle bin in one piece.
        if !meta.dir || meta.link || matches!(item, Loc::Cloud(_)) {
            if let Err(e) = item.remove_file() {
                self.fail(item, e);
            }
            return;
        }
        match item.list(&self.p.cancel) {
            Ok(names) => {
                for name in names {
                    self.delete(&item.child(&name));
                }
            }
            Err(e) => return self.fail(item, e),
        }
        if self.cancelled() {
            return;
        }
        if let Err(e) = item.remove_dir() {
            self.fail(item, e);
        }
    }
}

/// `name`, or "name (2)", "name (3)"… : the first that is free in `folder`.
fn free_name(folder: &Loc, name: &str) -> io::Result<String> {
    if !folder.child(name).exists()? {
        return Ok(name.to_string());
    }
    let (stem, ending) = match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    };
    for n in 2..10_000 {
        let candidate = format!("{stem} ({n}){ending}");
        if !folder.child(&candidate).exists()? {
            return Ok(candidate);
        }
    }
    Err(io::Error::other("no free name was found"))
}

/// Whether a file by this name can be made on this computer. Windows gives
/// some characters and names a meaning of their own ("a:b" writes into a
/// hidden stream of "a", "NUL" is a device), so those are refused.
fn local_name_ok(name: &str) -> bool {
    if !cfg!(windows) {
        return true;
    }
    let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.ends_with(|c: char| c.is_ascii_digit()));
    !device && !name.ends_with(['.', ' ']) && !name.contains(|c: char| c.is_control() || r#"<>:"|?*\/"#.contains(c))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Seek, SeekFrom};
    use std::net::{TcpListener, TcpStream};

    #[test]
    fn addresses() {
        let host = Host::parse("root@example.org:2222").unwrap();
        assert_eq!((host.user.as_deref(), host.name.as_str(), host.port), (Some("root"), "example.org", Some(2222)));
        assert_eq!(host.authority(), "root@example.org:2222");
        assert_eq!(Host::parse("nas").unwrap(), Host { user: None, name: "nas".into(), port: None });
        let six = Host::parse("me@[fe80::1%eth0]:22").unwrap();
        assert_eq!((six.name.as_str(), six.port), ("fe80::1%eth0", Some(22)));
        assert_eq!(six.authority(), "me@[fe80::1%eth0]:22");
        // Nothing that ssh could read as an option, or that is not a name.
        for bad in ["-oProxyCommand=calc", "me@-oProxyCommand=calc", "-l@host", "a b", "host:0", "host:99999", "host:x", "", "me@", "a;b", "$(x)", "[::1"] {
            assert!(Host::parse(bad).is_none(), "{bad}");
        }

        let path = path_of(&host, "/var/www/site");
        assert_eq!(locate(&path), Some((host.clone(), "/var/www/site".to_string())));
        assert_eq!(show(&path).as_deref(), Some("sftp://root@example.org:2222/var/www/site"));
        assert!(is_remote(&path));
        // Paths built the way the rest of the program builds them.
        assert_eq!(locate(&path.join("a.txt")), Some((host.clone(), "/var/www/site/a.txt".to_string())));
        assert_eq!(show(&path.join("a b.txt")).as_deref(), Some("sftp://root@example.org:2222/var/www/site/a b.txt"));
        assert_eq!(locate(path.parent().unwrap()), Some((host.clone(), "/var/www".to_string())));
        assert_eq!(locate(&path_of(&host, "/")), Some((host.clone(), "/".to_string())));
        assert_eq!(show(&path_of(&host, "/")).as_deref(), Some("sftp://root@example.org:2222/"));
        assert_eq!(locate(Path::new(if cfg!(windows) { r"C:\Users" } else { "/usr/lib" })), None);
        assert!(!is_remote(Path::new("sftp")));
        assert_eq!(locate(Path::new("sftp://-oProxyCommand=x/etc")), None);

        let folder = |text: &str| match typed(text) {
            Some(Ok(Typed::Folder(path))) => show(&path).unwrap(),
            Some(Ok(Typed::Home(host))) => format!("home of {}", host.authority()),
            Some(Err(_)) => "refused".to_string(),
            None => "not sftp".to_string(),
        };
        assert_eq!(folder("sftp://me@box/srv/data/"), "sftp://me@box/srv/data");
        assert_eq!(folder("  SFTP://box/a/./b/../c "), "sftp://box/a/c");
        assert_eq!(folder("sftp://box/../../etc"), "sftp://box/etc");
        assert_eq!(folder("sftp://box/"), "sftp://box/");
        assert_eq!(folder("sftp://me@box"), "home of me@box");
        assert_eq!(folder("sftp://me@box/~"), "home of me@box");
        assert_eq!(folder("sftp://-oProxyCommand=x/"), "refused");
        assert_eq!(folder("smb://box/share"), "not sftp");
        assert_eq!(folder("/home/me"), "not sftp");
    }

    #[test]
    fn names_a_server_may_not_use() {
        for good in ["a.txt", ".profile", "with space", "2026-01-31T10:00:00.log", "ünï"] {
            assert!(plain_name(good), "{good}");
        }
        for bad in ["", ".", "..", "a/b", "../x", "/etc/passwd", "nul\0"] {
            assert!(!plain_name(bad), "{bad}");
        }
        assert!(runs_when_opened("setup.EXE") && runs_when_opened("a.b.sh") && runs_when_opened("x.lnk"));
        assert!(!runs_when_opened("notes.txt") && !runs_when_opened("exe") && !runs_when_opened("photo.jpeg"));
        if cfg!(windows) {
            for bad in [r"a\b", r"..\x", "C:", "C:x", r"\\server\share"] {
                assert!(!plain_name(bad), "{bad}");
            }
            for bad in ["a:b", "what?", "NUL", "nul.txt", "COM1", "trailing.", "trailing "] {
                assert!(!local_name_ok(bad), "{bad}");
            }
            assert!(local_name_ok("COMET.txt") && local_name_ok("console") && local_name_ok("a.b.c"));
        }
    }

    #[test]
    fn what_ssh_says_in_plain_words() {
        let said = "Warning: Permanently added 'box' (ED25519) to the list of known hosts.\nme@box: Permission denied (publickey,password).\n";
        assert_eq!(explain("me@box", said), "Could not connect to me@box: the server did not accept the sign-in.");
        assert!(explain("x", "ssh: Could not resolve hostname x: Name or service not known\n").ends_with("there is no server by that name."));
        assert!(explain("x", "ssh: connect to host x port 22: Connection timed out\n").ends_with("did not answer in time."));
        assert!(explain("x", "@@@@\n@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @\nHost key verification failed.\n").contains("identity has changed"));
        assert!(explain("x", "").ends_with("ssh gave no reason."));
        assert!(explain("x", "something new\n").ends_with(": something new"));
    }

    #[test]
    fn questions_survive_the_trip() {
        for text in ["plain", "two\nlines", r"back\slash", "The authenticity of host 'x' can't be established.\nAre you sure (yes/no/[fingerprint])? ", r"\n literally"] {
            let sent = escape(text);
            assert!(!sent.contains('\n'));
            assert_eq!(unescape(&sent), text);
        }
        let (reply, _) = channel();
        assert!(Question { prompt: "Are you sure you want to continue connecting (yes/no/[fingerprint])? ".into(), reply: reply.clone() }.yes_no());
        assert!(!Question { prompt: "me@box's password: ".into(), reply }.yes_no());
    }

    // --------------------------- a server to test against ---------------------------

    #[derive(Clone, Default)]
    struct Quirks {
        /// Answer reads with at most this many bytes.
        short_reads: Option<usize>,
        /// Names added to every listing.
        planted: Vec<String>,
    }

    enum Open {
        Dir(bool),
        File(std::fs::File),
    }

    /// A small SFTP server over the folder `root` of this computer.
    fn serve(root: PathBuf, mut stream: TcpStream, quirks: Quirks) {
        let local = |path: &str| {
            let mut out = root.clone();
            out.extend(path.split('/').filter(|p| !p.is_empty() && *p != "."));
            out
        };
        let attrs = |out: Out, md: &std::fs::Metadata| {
            let kind = if md.file_type().is_symlink() { TYPE_LINK | 0o777 } else if md.is_dir() { TYPE_DIR | 0o755 } else { 0o100644 };
            let when = md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as u32);
            out.u32(ATTR_SIZE | ATTR_MODE | ATTR_TIMES).u64(md.len()).u32(kind).u32(when).u32(when)
        };
        let code = |e: &io::Error| match e.kind() {
            io::ErrorKind::NotFound => FX_NO_SUCH_FILE,
            io::ErrorKind::PermissionDenied => FX_PERMISSION_DENIED,
            _ => 4,
        };
        let mut open: HashMap<u32, (PathBuf, Open)> = HashMap::new();
        let mut next_handle = 1u32;
        while let Ok(packet) = read_packet(&mut stream) {
            let mut send = |kind: u8, body: Out| {
                let mut out = ((body.0.len() + 1) as u32).to_be_bytes().to_vec();
                out.push(kind);
                out.extend_from_slice(&body.0);
                let _ = stream.write_all(&out);
            };
            if packet[0] == INIT {
                send(VERSION, Out::new().u32(3));
                continue;
            }
            let mut input = In { data: &packet[1..] };
            let id = input.u32().unwrap();
            let status = |code: u32| Out::new().u32(id).u32(code).text(if code == 4 { "Failure" } else { "" }).text("");
            let done = |result: io::Result<()>| match result {
                Ok(()) => status(FX_OK),
                Err(e) => status(code(&e)),
            };
            let handle_of = |input: &mut In| u32::from_be_bytes(input.bytes().unwrap().try_into().unwrap());
            match packet[0] {
                REALPATH => {
                    let path = input.text().unwrap();
                    let full = if path == "." { "/".to_string() } else { path };
                    send(NAME, Out::new().u32(id).u32(1).text(&full).text(&full).u32(0));
                }
                STAT | LSTAT => {
                    let path = local(&input.text().unwrap());
                    let md = if packet[0] == STAT { std::fs::metadata(&path) } else { std::fs::symlink_metadata(&path) };
                    match md {
                        Ok(md) => send(ATTRS, attrs(Out::new().u32(id), &md)),
                        Err(e) => send(STATUS, status(code(&e))),
                    }
                }
                OPENDIR => {
                    let path = local(&input.text().unwrap());
                    if path.is_dir() {
                        open.insert(next_handle, (path, Open::Dir(false)));
                        send(HANDLE, Out::new().u32(id).bytes(&next_handle.to_be_bytes()));
                        next_handle += 1;
                    } else {
                        send(STATUS, status(FX_NO_SUCH_FILE));
                    }
                }
                READDIR => match open.get_mut(&handle_of(&mut input)) {
                    Some((path, Open::Dir(listed))) if !*listed => {
                        *listed = true;
                        let items: Vec<_> = std::fs::read_dir(&*path).unwrap().flatten().collect();
                        let mut out = Out::new().u32(id).u32((items.len() + quirks.planted.len() + 2) as u32);
                        let here = std::fs::metadata(&*path).unwrap();
                        for name in [".", ".."].into_iter().chain(quirks.planted.iter().map(String::as_str)) {
                            out = attrs(out.text(name).text(""), &here);
                        }
                        for item in items {
                            let name = item.file_name().to_string_lossy().into_owned();
                            out = attrs(out.text(&name).text(""), &std::fs::symlink_metadata(item.path()).unwrap());
                        }
                        send(NAME, out);
                    }
                    _ => send(STATUS, status(FX_EOF)),
                },
                OPEN => {
                    let path = local(&input.text().unwrap());
                    let flags = input.u32().unwrap();
                    let file = if flags == OPEN_READ { std::fs::File::open(&path) } else { std::fs::OpenOptions::new().write(true).create_new(true).open(&path) };
                    match file {
                        Ok(file) => {
                            open.insert(next_handle, (path, Open::File(file)));
                            send(HANDLE, Out::new().u32(id).bytes(&next_handle.to_be_bytes()));
                            next_handle += 1;
                        }
                        Err(e) => send(STATUS, status(code(&e))),
                    }
                }
                READ => {
                    let handle = handle_of(&mut input);
                    let (offset, wanted) = (input.u64().unwrap(), input.u32().unwrap() as usize);
                    let Some((_, Open::File(file))) = open.get_mut(&handle) else { panic!("read from what?") };
                    let mut data = vec![0u8; wanted.min(quirks.short_reads.unwrap_or(usize::MAX))];
                    file.seek(SeekFrom::Start(offset)).unwrap();
                    let mut got = 0;
                    while got < data.len() {
                        match file.read(&mut data[got..]).unwrap() {
                            0 => break,
                            n => got += n,
                        }
                    }
                    if got == 0 { send(STATUS, status(FX_EOF)) } else { send(DATA, Out::new().u32(id).bytes(&data[..got])) }
                }
                WRITE => {
                    let handle = handle_of(&mut input);
                    let (offset, data) = (input.u64().unwrap(), input.bytes().unwrap());
                    let Some((_, Open::File(file))) = open.get_mut(&handle) else { panic!("write to what?") };
                    send(STATUS, done(file.seek(SeekFrom::Start(offset)).and_then(|_| file.write_all(data))));
                }
                FSETSTAT => {
                    let handle = handle_of(&mut input);
                    let when = input.attrs().unwrap().modified.unwrap();
                    let Some((_, Open::File(file))) = open.get_mut(&handle) else { panic!("date of what?") };
                    send(STATUS, done(file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(when.into()))));
                }
                CLOSE => {
                    open.remove(&handle_of(&mut input));
                    send(STATUS, status(FX_OK));
                }
                MKDIR => send(STATUS, done(std::fs::create_dir(local(&input.text().unwrap())))),
                RMDIR => send(STATUS, done(std::fs::remove_dir(local(&input.text().unwrap())))),
                REMOVE => send(STATUS, done(std::fs::remove_file(local(&input.text().unwrap())))),
                RENAME => {
                    let (from, to) = (local(&input.text().unwrap()), local(&input.text().unwrap()));
                    let taken = std::fs::symlink_metadata(&to).is_ok();
                    send(STATUS, if taken { status(4) } else { done(std::fs::rename(from, to)) });
                }
                other => panic!("the test server was asked for {other}"),
            }
        }
    }

    /// A folder of its own, served as the server `name`, and the folder.
    fn server(name: &str, quirks: Quirks) -> (Host, PathBuf) {
        let root = std::env::temp_dir().join(format!("blitz-sftp-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("srv")).unwrap();
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let served = root.join("srv");
        std::thread::spawn(move || serve(served, listener.accept().unwrap().0, quirks));
        let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let conn = Conn::over(stream.try_clone().unwrap(), stream, None, Arc::default(), name).unwrap();
        let host = Host::parse(&format!("{name}.invalid")).unwrap();
        *slot(&host).lock().unwrap() = Some(conn);
        (host, root)
    }

    fn work(job: Job) -> Outcome {
        run(job, &Progress::default(), &Context::default())
    }

    fn pattern(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 31 % 251) as u8).collect()
    }

    fn names(host: &Host, folder: &str) -> Vec<String> {
        let mut out = Vec::new();
        list(host, folder, &AtomicBool::new(false), &mut |batch| out.extend(batch.iter().map(|e| format!("{}{}", e.name, if e.is_dir() { "/" } else { "" })))).unwrap();
        out.sort();
        out
    }

    #[test]
    fn files_go_to_a_server_and_come_back() {
        let (host, root) = server("round", Quirks { short_reads: Some(1000), ..Quirks::default() });
        let mine = root.join("mine");
        std::fs::create_dir_all(mine.join("tree/deep")).unwrap();
        std::fs::write(mine.join("tree/a.txt"), b"alpha").unwrap();
        std::fs::write(mine.join("tree/deep/big.bin"), pattern(3 * CHUNK * WINDOW + 12_345)).unwrap();
        std::fs::write(mine.join("tree/deep/empty"), b"").unwrap();
        std::fs::write(mine.join("one.txt"), b"one").unwrap();
        let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        std::fs::File::options().write(true).open(mine.join("one.txt")).unwrap().set_modified(old).unwrap();

        // Up.
        let top = path_of(&host, "/");
        let up = work(Job::Copy { sources: vec![mine.join("tree"), mine.join("one.txt")], dest: top.clone(), moving: false });
        assert!(up.errors.is_empty(), "{:?}", up.errors);
        assert_eq!(up.created, ["tree", "one.txt"]);
        assert_eq!(names(&host, "/"), ["one.txt", "tree/"]);
        assert_eq!(names(&host, "/tree/deep"), ["big.bin", "empty"]);
        assert_eq!(std::fs::read(root.join("srv/tree/deep/big.bin")).unwrap(), pattern(3 * CHUNK * WINDOW + 12_345));
        assert_eq!(std::fs::metadata(root.join("srv/one.txt")).unwrap().modified().unwrap(), old);

        // The same again: nothing is replaced, the newcomers get a number.
        let again = work(Job::Copy { sources: vec![mine.join("tree"), mine.join("one.txt")], dest: top.clone(), moving: false });
        assert_eq!(again.created, ["tree (2)", "one (2).txt"]);
        assert_eq!(std::fs::read(root.join("srv/one.txt")).unwrap(), b"one");

        // Down, from a server that answers reads in small pieces.
        let back = root.join("back");
        std::fs::create_dir_all(&back).unwrap();
        let down = work(Job::Copy { sources: vec![top.join("tree"), top.join("one.txt")], dest: back.clone(), moving: false });
        assert!(down.errors.is_empty(), "{:?}", down.errors);
        assert_eq!(std::fs::read(back.join("tree/deep/big.bin")).unwrap(), pattern(3 * CHUNK * WINDOW + 12_345));
        assert_eq!(std::fs::read(back.join("tree/a.txt")).unwrap(), b"alpha");
        assert_eq!(std::fs::read(back.join("tree/deep/empty")).unwrap(), b"");
        assert_eq!(std::fs::metadata(back.join("one.txt")).unwrap().modified().unwrap(), old);

        // Within the server: a copy, a move, a rename, a new folder.
        let copy = work(Job::Copy { sources: vec![top.join("tree").join("deep")], dest: top.clone(), moving: false });
        assert!(copy.errors.is_empty(), "{:?}", copy.errors);
        assert_eq!(names(&host, "/deep"), ["big.bin", "empty"]);
        let moved = work(Job::Copy { sources: vec![top.join("one.txt")], dest: top.join("deep"), moving: true });
        assert_eq!(moved.created, ["one.txt"]);
        assert_eq!(names(&host, "/deep"), ["big.bin", "empty", "one.txt"]);
        assert!(!root.join("srv/one.txt").exists());
        let into_itself = work(Job::Copy { sources: vec![top.join("tree")], dest: top.join("tree").join("deep"), moving: false });
        assert_eq!(into_itself.errors.len(), 1);
        let renamed = work(Job::Rename { from: top.join("deep"), to: top.join("shallow") });
        assert_eq!(renamed.created, ["shallow"]);
        let taken = work(Job::Rename { from: top.join("shallow"), to: top.join("tree") });
        assert_eq!(taken.errors.len(), 1);
        assert!(root.join("srv/shallow/one.txt").exists() && root.join("srv/tree/a.txt").exists());
        assert_eq!(work(Job::NewFolder { path: top.join("fresh") }).created, ["fresh"]);
        assert_eq!(work(Job::NewFolder { path: top.join("fresh") }).errors.len(), 1);

        // Deleting takes folders with everything in them.
        let gone = work(Job::Delete { paths: vec![top.join("tree"), top.join("tree (2)"), top.join("fresh")] });
        assert!(gone.errors.is_empty(), "{:?}", gone.errors);
        assert_eq!(names(&host, "/"), ["one (2).txt", "shallow/"]);
        assert_eq!(home(&host).unwrap(), top);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_stopped_copy_leaves_no_half_file() {
        let (host, root) = server("stop", Quirks::default());
        let big = root.join("big.bin");
        std::fs::write(&big, pattern(4 * CHUNK * WINDOW)).unwrap();
        let progress = Progress::default();
        progress.cancel.store(true, Ordering::Relaxed);
        let out = run(Job::Copy { sources: vec![big.clone()], dest: path_of(&host, "/"), moving: false }, &progress, &Context::default());
        assert!(out.created.is_empty() && out.errors.is_empty());
        assert_eq!(names(&host, "/"), [""; 0]);

        // Stopped half way through the file.
        let progress = Arc::new(Progress::default());
        let watching = progress.clone();
        let watcher = std::thread::spawn(move || {
            while watching.done_bytes.load(Ordering::Relaxed) == 0 {
                std::thread::yield_now();
            }
            watching.cancel.store(true, Ordering::Relaxed);
        });
        let out = run(Job::Copy { sources: vec![big], dest: path_of(&host, "/"), moving: false }, &progress, &Context::default());
        watcher.join().unwrap();
        assert!(out.errors.is_empty(), "{:?}", out.errors);
        assert_eq!(names(&host, "/"), [""; 0]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_server_cannot_steer_a_download_elsewhere() {
        let planted = ["../escaped.txt", "/tmp/escaped.txt", "a/b", ""].map(String::from).to_vec();
        let (host, root) = server("hostile", Quirks { planted, ..Quirks::default() });
        std::fs::create_dir_all(root.join("srv/docs")).unwrap();
        std::fs::write(root.join("srv/docs/fine.txt"), b"fine").unwrap();
        assert_eq!(names(&host, "/docs"), ["fine.txt"]);
        let into = root.join("into");
        std::fs::create_dir_all(&into).unwrap();
        let down = work(Job::Copy { sources: vec![path_of(&host, "/docs")], dest: into.clone(), moving: false });
        assert!(down.errors.is_empty(), "{:?}", down.errors);
        assert_eq!(std::fs::read(into.join("docs/fine.txt")).unwrap(), b"fine");
        assert!(!root.join("escaped.txt").exists() && !into.join("escaped.txt").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_lost_connection_is_an_error_not_a_wait() {
        let (host, root) = server("lost", Quirks::default());
        let conn = connect(&host).unwrap();
        assert!(conn.stat("/", true).unwrap().is_dir());
        // The test server stops when it is asked for something it does not know.
        let _ = conn.ask(200, Out::new());
        assert_eq!(conn.stat("/", true).unwrap_err().kind(), io::ErrorKind::ConnectionAborted);
        assert!(!conn.alive());
        let _ = std::fs::remove_dir_all(&root);
    }
}
