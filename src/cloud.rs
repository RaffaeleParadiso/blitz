//! Sync status of the files in a cloud folder, on Linux.
//!
//! Windows marks a cloud file in the file system itself, so there the lister
//! already knows (`fsx::F_ONLINE`). On Linux the sync programs keep that
//! knowledge to themselves and answer questions about it on a socket in the
//! user's own folders, which is how the file managers of the desktop get the
//! little marks they draw. This module asks the same questions:
//!
//! - **Dropbox**: `~/.dropbox/command_socket`. A request is a command name, one
//!   line per argument (`name<TAB>value`) and `done`; the answer is `ok`, lines
//!   of the same shape and `done`.
//! - **Nextcloud** and **ownCloud**: `$XDG_RUNTIME_DIR/<name>/socket`. One line
//!   per request (`RETRIEVE_FILE_STATUS:<path>`), answered by
//!   `STATUS:<state>:<path>`; the program also sends lines nobody asked for.
//! - **MEGA**: `<data folder>/data/Mega Limited/MEGAsync/mega.socket`. A request
//!   is `P:<path>`, a separator byte and a flag, with no line end; the answer
//!   is a number on a line.
//!
//! Nothing here runs on the UI thread except a look into a table: the list asks
//! for the rows on screen, a worker thread does the asking, and the answers show
//! up a frame later. A computer without any of these programs pays for one
//! check of four paths every few seconds while a folder is on screen.
//!
//! Only sockets that belong to the user are spoken to, and only where the
//! system keeps them for that user alone; the path of a folder being looked at
//! is not something to hand to whoever leaves a socket in `/tmp`.

#![cfg_attr(not(unix), allow(dead_code))]

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant};

use eframe::egui::Context;

/// How a file stands with its cloud.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    /// The same here and in the cloud.
    Synced,
    /// Being sent or fetched, or waiting for its turn.
    Syncing,
    /// Syncing of this folder is paused.
    Paused,
    /// Left out of syncing on purpose (an ignore rule, a folder not selected).
    Ignored,
    /// The sync program could not sync it.
    Error,
    /// A stand-in for a file that is in the cloud only.
    Online,
}

impl State {
    /// In a few words, for the status bar.
    pub fn label(self) -> &'static str {
        match self {
            State::Synced => "up to date",
            State::Syncing => "syncing",
            State::Paused => "sync paused",
            State::Ignored => "not synced",
            State::Error => "could not be synced",
            State::Online => "online only",
        }
    }
}

/// How long an answer is good for before the row is asked about again.
fn good_for(state: Option<State>) -> Duration {
    match state {
        Some(State::Syncing) => Duration::from_millis(1500),
        // A file the sync program does not know yet: usually brand new.
        None => Duration::from_secs(3),
        Some(_) => Duration::from_secs(8),
    }
}

/// A question that got no answer is put again after this long.
const ASK_AGAIN: Duration = Duration::from_secs(3);
/// A folder that no program claimed is offered again after this long.
const PROBE_AGAIN: Duration = Duration::from_secs(30);
/// How often to look whether a sync program has appeared at all.
const CHECK_EVERY: Duration = Duration::from_secs(10);
/// Folders nobody has looked at for this long are forgotten when the table grows.
const KEEP: Duration = Duration::from_secs(120);
const MANY_FOLDERS: usize = 48;
/// No line of any of the three protocols comes near this.
const LINE_MAX: u64 = 64 * 1024;

// ---------------------------------------------------------------- the three protocols

/// A socket read line by line.
struct Wire<S: Read + Write> {
    io: BufReader<S>,
}

impl<S: Read + Write> Wire<S> {
    fn new(stream: S) -> Self {
        Wire { io: BufReader::new(stream) }
    }

    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        let stream = self.io.get_mut();
        stream.write_all(bytes)?;
        stream.flush()
    }

    /// One line, without its end.
    fn line(&mut self) -> io::Result<Vec<u8>> {
        let mut line = Vec::new();
        (&mut self.io).take(LINE_MAX).read_until(b'\n', &mut line)?;
        if line.pop() != Some(b'\n') {
            return Err(odd("the answer broke off"));
        }
        Ok(line)
    }
}

fn odd(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

fn bytes(path: &Path) -> &[u8] {
    path.as_os_str().as_encoded_bytes()
}

/// Dropbox: `icon_overlay_file_status`, as its own file manager extension asks.
fn dropbox<S: Read + Write>(wire: &mut Wire<S>, path: &[u8]) -> io::Result<Option<State>> {
    let mut request = b"icon_overlay_file_status\npath\t".to_vec();
    // A tab or a line end inside a name would otherwise read as the end of the value.
    for &b in path {
        match b {
            b'\\' => request.extend_from_slice(b"\\\\"),
            b'\n' => request.extend_from_slice(b"\\n"),
            b'\t' => request.extend_from_slice(b"\\t"),
            _ => request.push(b),
        }
    }
    request.extend_from_slice(b"\ndone\n");
    wire.send(&request)?;

    let ok = wire.line()? == b"ok";
    let mut state = None;
    // The program itself never sends more than twenty lines.
    for _ in 0..32 {
        let line = wire.line()?;
        if line == b"done" {
            return Ok(if ok { state } else { None });
        }
        if let Some(value) = line.strip_prefix(b"status\t") {
            state = match value {
                b"up to date" => Some(State::Synced),
                b"syncing" => Some(State::Syncing),
                b"unsyncable" => Some(State::Error),
                // "selective sync" is what older versions say.
                b"ignored" | b"selective sync" => Some(State::Ignored),
                // "unwatched": not a Dropbox file at all.
                _ => None,
            };
        }
    }
    Err(odd("an answer without an end"))
}

/// Nextcloud and ownCloud: every path in one go.
///
/// The program answers requests in the order they came, but it also sends
/// lines of its own in between (folders it syncs, files whose state changed),
/// and it tidies a path before repeating it. So the answers are matched by the
/// path they carry, and a last request with an unmistakable answer marks the
/// end: a path that came back changed is then simply left without a state
/// instead of being waited for.
fn nextcloud<S: Read + Write>(wire: &mut Wire<S>, paths: &[&[u8]]) -> io::Result<Vec<Option<State>>> {
    let mut request = Vec::new();
    for path in paths {
        if !path.contains(&b'\n') {
            request.extend_from_slice(b"RETRIEVE_FILE_STATUS:");
            request.extend_from_slice(path);
            request.push(b'\n');
        }
    }
    request.extend_from_slice(b"VERSION:\n");
    wire.send(&request)?;

    let mut states = vec![None; paths.len()];
    for _ in 0..paths.len() * 4 + 256 {
        let line = wire.line()?;
        if line.starts_with(b"VERSION:") {
            return Ok(states);
        }
        let Some(rest) = line.strip_prefix(b"STATUS:") else { continue };
        let Some(colon) = rest.iter().position(|&b| b == b':') else { continue };
        let (tag, path) = (&rest[..colon], &rest[colon + 1..]);
        if let Some(i) = paths.iter().position(|p| *p == path) {
            // "+SWM" behind the state says the file is shared with others.
            let tag = tag.split(|&b| b == b'+').next().unwrap_or(tag);
            states[i] = match tag {
                b"OK" => Some(State::Synced),
                b"SYNC" | b"NEW" => Some(State::Syncing),
                b"IGNORE" => Some(State::Ignored),
                b"ERROR" => Some(State::Error),
                // "NOP": not in a synced folder.
                _ => None,
            };
        }
    }
    Err(odd("answers without an end"))
}

/// MEGA: one path, one number.
fn mega<S: Read + Write>(wire: &mut Wire<S>, path: &[u8]) -> io::Result<Option<State>> {
    // The program reads a request into a buffer of 1024 bytes and cuts the path
    // at the separator; a path that does not fit that is not asked about.
    if path.len() > 900 || path.contains(&b'\n') || path.contains(&0x1C) {
        return Ok(None);
    }
    let mut request = b"P:".to_vec();
    request.extend_from_slice(path);
    // The flag: 0 leaves it to MEGA's own setting whether file managers get marks.
    // No line end, as MEGA's own extensions send it.
    request.extend_from_slice(&[0x1C, b'0']);
    wire.send(&request)?;
    Ok(match wire.line()?.as_slice() {
        b"0" => Some(State::Synced),
        // Waiting for its turn, or on its way.
        b"1" | b"2" => Some(State::Syncing),
        b"3" => Some(State::Ignored),
        b"4" => Some(State::Paused),
        // 9: not in a synced folder. 10: marks are switched off in MEGA.
        _ => None,
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Dropbox,
    Nextcloud,
    OwnCloud,
    Mega,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Dropbox => "Dropbox",
            Kind::Nextcloud => "Nextcloud",
            Kind::OwnCloud => "ownCloud",
            Kind::Mega => "MEGA",
        }
    }

    /// What these programs put at the end of the name of a file they keep in
    /// the cloud only: the stand-in is one byte long.
    fn stand_in(self) -> Option<&'static str> {
        match self {
            Kind::Nextcloud => Some(".nextcloud"),
            Kind::OwnCloud => Some(".owncloud"),
            _ => None,
        }
    }

    fn ask<S: Read + Write>(self, wire: &mut Wire<S>, paths: &[PathBuf]) -> io::Result<Vec<Option<State>>> {
        match self {
            Kind::Dropbox => paths.iter().map(|p| dropbox(wire, bytes(p))).collect(),
            Kind::Nextcloud | Kind::OwnCloud => nextcloud(wire, &paths.iter().map(|p| bytes(p)).collect::<Vec<_>>()),
            Kind::Mega => paths.iter().map(|p| mega(wire, bytes(p))).collect(),
        }
    }
}

// ---------------------------------------------------------------- what is known

#[derive(Clone, Copy)]
enum Who {
    /// Not asked yet.
    Unknown,
    /// No sync program claimed the folder when last asked.
    Nobody(Instant),
    /// The program (its place in the worker's list) that syncs the folder.
    Client(usize, &'static str),
}

struct Item {
    state: Option<State>,
    asked: Instant,
    answered: Option<Instant>,
}

impl Item {
    fn due(&self, now: Instant) -> bool {
        match self.answered {
            Some(at) if at >= self.asked => now.duration_since(at) > good_for(self.state),
            // A question is on its way.
            _ => now.duration_since(self.asked) > ASK_AGAIN,
        }
    }
}

struct Folder {
    who: Who,
    asked: Option<Instant>,
    used: Instant,
    items: HashMap<Box<str>, Item>,
}

struct Shared {
    folders: Mutex<HashMap<PathBuf, Folder>>,
    /// Whether any sync program is there to ask.
    present: AtomicBool,
}

impl Shared {
    fn folders(&self) -> MutexGuard<'_, HashMap<PathBuf, Folder>> {
        self.folders.lock().unwrap_or_else(|e| e.into_inner())
    }
}

enum Ask {
    /// Is any sync program running?
    Check,
    /// Does a sync program look after this folder?
    Folder(PathBuf),
    /// How do these names in the folder stand?
    Items(PathBuf, Vec<Box<str>>),
}

/// The states of the rows on screen, in the order they were asked for.
#[derive(Default)]
pub struct Marks {
    states: Vec<Option<State>>,
    /// When to draw again even if nothing else happens, so a change shows up.
    pub again: Option<Duration>,
}

impl Marks {
    pub fn get(&self, row: usize) -> Option<State> {
        self.states.get(row).copied().flatten()
    }
}

pub struct Cloud {
    shared: Arc<Shared>,
    tx: Option<mpsc::Sender<Ask>>,
    checked: Option<Instant>,
    #[cfg(unix)]
    clients: Option<Vec<live::Client>>,
}

impl Cloud {
    pub fn new() -> Cloud {
        Cloud {
            shared: Arc::new(Shared { folders: Mutex::new(HashMap::new()), present: AtomicBool::new(false) }),
            tx: None,
            checked: None,
            #[cfg(unix)]
            clients: None,
        }
    }

    #[cfg(unix)]
    fn worker(&mut self, ctx: &Context) -> Option<&mpsc::Sender<Ask>> {
        if self.tx.is_none() {
            let ctx = ctx.clone();
            let clients = self.clients.take().unwrap_or_else(live::clients);
            self.tx = Some(live::spawn(self.shared.clone(), clients, Box::new(move || ctx.request_repaint())));
        }
        self.tx.as_ref()
    }

    #[cfg(not(unix))]
    fn worker(&mut self, _ctx: &Context) -> Option<&mpsc::Sender<Ask>> {
        None
    }

    /// The states of `names` in `folder`, as far as they are known, and a
    /// request to find out the rest. Cheap enough for every frame.
    pub fn marks<'a>(&mut self, ctx: &Context, folder: &Path, names: impl Iterator<Item = &'a str>) -> Marks {
        let mut marks = Marks::default();
        let now = Instant::now();
        let look = !self.shared.present.load(Ordering::Relaxed) && self.checked.is_none_or(|at| now.duration_since(at) > CHECK_EVERY);
        if look {
            self.checked = Some(now);
        }
        let shared = self.shared.clone();
        let Some(tx) = self.worker(ctx) else { return marks };
        if !shared.present.load(Ordering::Relaxed) {
            if look {
                let _ = tx.send(Ask::Check);
            }
            return marks;
        }

        let mut folders = shared.folders();
        if !folders.contains_key(folder) {
            if folders.len() >= MANY_FOLDERS {
                folders.retain(|_, f| now.duration_since(f.used) < KEEP);
            }
            folders.insert(folder.to_path_buf(), Folder { who: Who::Unknown, asked: None, used: now, items: HashMap::new() });
        }
        let Some(known) = folders.get_mut(folder) else { return marks };
        known.used = now;
        let due = match known.who {
            Who::Client(..) => false,
            Who::Unknown => true,
            Who::Nobody(at) => now.duration_since(at) > PROBE_AGAIN,
        };
        if due && known.asked.is_none_or(|at| now.duration_since(at) > ASK_AGAIN) {
            known.asked = Some(now);
            let _ = tx.send(Ask::Folder(folder.to_path_buf()));
        }
        if !matches!(known.who, Who::Client(..)) {
            return marks;
        }

        let mut want: Vec<Box<str>> = Vec::new();
        let mut soon = false;
        for name in names {
            let state = match known.items.get_mut(name) {
                Some(item) => {
                    if item.due(now) {
                        item.asked = now;
                        want.push(name.into());
                    }
                    soon |= item.answered.is_none();
                    item.state
                }
                None => {
                    known.items.insert(name.into(), Item { state: None, asked: now, answered: None });
                    want.push(name.into());
                    soon = true;
                    None
                }
            };
            soon |= state == Some(State::Syncing);
            marks.states.push(state);
        }
        if !want.is_empty() {
            let _ = tx.send(Ask::Items(folder.to_path_buf(), want));
        }
        marks.again = Some(Duration::from_secs(if soon { 2 } else { 10 }));
        marks
    }

    /// What is already known about one item, and which program said so.
    pub fn peek(&self, folder: &Path, name: &str) -> Option<(State, &'static str)> {
        if !self.shared.present.load(Ordering::Relaxed) {
            return None;
        }
        let folders = self.shared.folders();
        let known = folders.get(folder)?;
        let Who::Client(_, program) = known.who else { return None };
        Some((known.items.get(name)?.state?, program))
    }
}

// ---------------------------------------------------------------- asking, on Linux

#[cfg(unix)]
mod live {
    use super::*;
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    use std::os::unix::net::UnixStream;

    /// A sync program that is slow to answer is not waited for any longer than this...
    const PATIENCE: Duration = Duration::from_millis(800);
    /// ...and is then left alone for this long.
    const REST: Duration = Duration::from_secs(5);

    pub struct Client {
        pub kind: Kind,
        socket: PathBuf,
        wire: Option<Wire<UnixStream>>,
        rest: Option<Instant>,
    }

    impl Client {
        pub fn new(kind: Kind, socket: PathBuf) -> Client {
            Client { kind, socket, wire: None, rest: None }
        }

        /// A socket of the user's own. Another user's would learn which
        /// folders are being looked at.
        pub fn there(&self) -> bool {
            let Ok(socket) = std::fs::metadata(&self.socket) else { return false };
            let own = dirs::home_dir().and_then(|home| std::fs::metadata(home).ok()).is_some_and(|home| home.uid() == socket.uid());
            socket.file_type().is_socket() && own
        }

        pub fn ask(&mut self, paths: &[PathBuf]) -> io::Result<Vec<Option<State>>> {
            if self.rest.is_some_and(|until| Instant::now() < until) {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "left alone for a moment"));
            }
            // A connection kept from before may have died with the program: once more on a new one.
            let kept = self.wire.is_some();
            let mut answer = self.once(paths);
            if answer.is_err() && kept {
                answer = self.once(paths);
            }
            if answer.is_err() {
                self.rest = Some(Instant::now() + REST);
            }
            answer
        }

        fn once(&mut self, paths: &[PathBuf]) -> io::Result<Vec<Option<State>>> {
            let mut wire = match self.wire.take() {
                Some(wire) => wire,
                None => {
                    let stream = UnixStream::connect(&self.socket)?;
                    stream.set_read_timeout(Some(PATIENCE))?;
                    stream.set_write_timeout(Some(PATIENCE))?;
                    Wire::new(stream)
                }
            };
            let answer = self.kind.ask(&mut wire, paths)?;
            // Kept only after a clean exchange: after a failure nobody knows what is still on the line.
            self.wire = Some(wire);
            Ok(answer)
        }
    }

    /// Where each program listens. Only places that belong to the user alone.
    pub fn clients() -> Vec<Client> {
        let mut out = Vec::new();
        if let Some(home) = dirs::home_dir() {
            out.push(Client::new(Kind::Dropbox, home.join(".dropbox/command_socket")));
        }
        if let Some(runtime) = dirs::runtime_dir() {
            out.push(Client::new(Kind::Nextcloud, runtime.join("Nextcloud/socket")));
            out.push(Client::new(Kind::OwnCloud, runtime.join("ownCloud/socket")));
        }
        if let Some(data) = dirs::data_dir() {
            out.push(Client::new(Kind::Mega, data.join("data/Mega Limited/MEGAsync/mega.socket")));
        }
        out
    }

    pub fn spawn(shared: Arc<Shared>, mut clients: Vec<Client>, wake: Box<dyn Fn() + Send>) -> mpsc::Sender<Ask> {
        let (tx, rx) = mpsc::channel();
        let _ = std::thread::Builder::new().name("cloud".into()).spawn(move || {
            for ask in rx {
                match ask {
                    Ask::Check => {
                        let any = clients.iter().any(|c| c.there());
                        if shared.present.swap(any, Ordering::Relaxed) != any {
                            wake();
                        }
                    }
                    Ask::Folder(folder) => {
                        // The program that has something to say about the folder itself is the one that syncs it.
                        let found = clients.iter_mut().position(|c| c.there() && matches!(c.ask(std::slice::from_ref(&folder)).as_deref(), Ok([Some(_)])));
                        if let Some(known) = shared.folders().get_mut(&folder) {
                            known.who = match found {
                                Some(i) => Who::Client(i, clients[i].kind.name()),
                                None => Who::Nobody(Instant::now()),
                            };
                        }
                        if found.is_some() {
                            wake();
                        }
                    }
                    Ask::Items(folder, names) => {
                        let who = shared.folders().get(&folder).map(|known| known.who);
                        let Some(Who::Client(i, _)) = who else { continue };
                        let paths: Vec<PathBuf> = names.iter().map(|name| folder.join(&**name)).collect();
                        let answer = clients[i].ask(&paths);
                        let stand_in = clients[i].kind.stand_in();
                        let online = |name: &str, path: &Path| stand_in.is_some_and(|end| name.ends_with(end)) && std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() == 1);
                        let answer = answer.map(|states| states.into_iter().zip(&names).zip(&paths).map(|((state, name), path)| if online(name, path) { Some(State::Online) } else { state }).collect::<Vec<_>>());
                        let now = Instant::now();
                        let mut folders = shared.folders();
                        let Some(known) = folders.get_mut(&folder) else { continue };
                        match answer {
                            Ok(states) => {
                                for (name, state) in names.into_iter().zip(states) {
                                    match known.items.get_mut(&*name) {
                                        Some(item) => {
                                            item.state = state;
                                            item.answered = Some(now);
                                        }
                                        None => {
                                            known.items.insert(name, Item { state, asked: now, answered: Some(now) });
                                        }
                                    }
                                }
                            }
                            // The program is gone or stuck: no marks rather than old ones.
                            Err(_) => {
                                known.items.clear();
                                known.who = Who::Nobody(now);
                            }
                        }
                        drop(folders);
                        wake();
                    }
                }
            }
        });
        tx
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sync program that has its answers ready and keeps what it was sent.
    struct Scripted {
        answers: io::Cursor<Vec<u8>>,
        sent: Vec<u8>,
    }

    impl Read for Scripted {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.answers.read(buf)
        }
    }

    impl Write for Scripted {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.sent.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn scripted(answers: &str) -> Wire<Scripted> {
        Wire::new(Scripted { answers: io::Cursor::new(answers.as_bytes().to_vec()), sent: Vec::new() })
    }

    fn sent(wire: &Wire<Scripted>) -> String {
        String::from_utf8_lossy(&wire.io.get_ref().sent).into_owned()
    }

    #[test]
    fn dropbox_says_how_a_file_stands() {
        let mut wire = scripted("ok\nstatus\tup to date\ndone\nok\nstatus\tsyncing\ndone\nok\nstatus\tunsyncable\ndone\nok\nstatus\tignored\ndone\nok\nstatus\tselective sync\ndone\nok\nstatus\tunwatched\ndone\nnotok\nNo command exists by that name\ndone\n");
        assert_eq!(dropbox(&mut wire, b"/home/me/Dropbox/a.txt").unwrap(), Some(State::Synced));
        assert_eq!(sent(&wire), "icon_overlay_file_status\npath\t/home/me/Dropbox/a.txt\ndone\n");
        assert_eq!(dropbox(&mut wire, b"/b").unwrap(), Some(State::Syncing));
        assert_eq!(dropbox(&mut wire, b"/c").unwrap(), Some(State::Error));
        assert_eq!(dropbox(&mut wire, b"/d").unwrap(), Some(State::Ignored));
        assert_eq!(dropbox(&mut wire, b"/e").unwrap(), Some(State::Ignored));
        // Outside Dropbox, and a program too old to know the question.
        assert_eq!(dropbox(&mut wire, b"/f").unwrap(), None);
        assert_eq!(dropbox(&mut wire, b"/g").unwrap(), None);
        // Nothing more to read: an error, not a wait and not a state.
        assert!(dropbox(&mut wire, b"/h").is_err());
    }

    #[test]
    fn a_name_cannot_end_a_dropbox_request_early() {
        let mut wire = scripted("ok\nstatus\tup to date\ndone\n");
        dropbox(&mut wire, b"/d/a\tb\nstatus\tc\\d").unwrap();
        // One line for the path, whatever the name holds.
        assert_eq!(sent(&wire), "icon_overlay_file_status\npath\t/d/a\\tb\\nstatus\\tc\\\\d\ndone\n");
    }

    #[test]
    fn nextcloud_answers_are_matched_by_path() {
        // Lines nobody asked for come first and in between, one answer is for a
        // path that was tidied on the way, and a path may hold a colon.
        let mut wire = scripted(
            "REGISTER_PATH:/home/me/Nextcloud\nSTATUS:OK:/home/me/Nextcloud/a.txt\nUPDATE_VIEW:/home/me/Nextcloud\nSTATUS:SYNC:/home/me/Nextcloud/other\nSTATUS:SYNC+SWM:/home/me/Nextcloud/b:c.txt\nSTATUS:IGNORE:/home/me/Nextcloud/tidied\nSTATUS:ERROR:/home/me/Nextcloud/d\nSTATUS:NOP:/home/me/Nextcloud/e\nVERSION:3.14.0:1.1\n",
        );
        let paths: [&[u8]; 5] = [b"/home/me/Nextcloud/a.txt", b"/home/me/Nextcloud/b:c.txt", b"/home/me/Nextcloud/tidied ", b"/home/me/Nextcloud/d", b"/home/me/Nextcloud/e"];
        let states = nextcloud(&mut wire, &paths).unwrap();
        assert_eq!(states, [Some(State::Synced), Some(State::Syncing), None, Some(State::Error), None]);
        assert_eq!(
            sent(&wire),
            "RETRIEVE_FILE_STATUS:/home/me/Nextcloud/a.txt\nRETRIEVE_FILE_STATUS:/home/me/Nextcloud/b:c.txt\nRETRIEVE_FILE_STATUS:/home/me/Nextcloud/tidied \nRETRIEVE_FILE_STATUS:/home/me/Nextcloud/d\nRETRIEVE_FILE_STATUS:/home/me/Nextcloud/e\nVERSION:\n"
        );
    }

    #[test]
    fn a_nextcloud_name_cannot_smuggle_a_request() {
        let mut wire = scripted("STATUS:OK:/n/a\nVERSION:3:1.1\n");
        let paths: [&[u8]; 2] = [b"/n/x\nSHARE:/n/secret", b"/n/a"];
        assert_eq!(nextcloud(&mut wire, &paths).unwrap(), [None, Some(State::Synced)]);
        assert_eq!(sent(&wire), "RETRIEVE_FILE_STATUS:/n/a\nVERSION:\n");
        // A program that stops in the middle is an error, not a wait.
        let mut wire = scripted("STATUS:OK:/n/a\n");
        assert!(nextcloud(&mut wire, &paths[1..]).is_err());
    }

    #[test]
    fn mega_answers_with_a_number() {
        let mut wire = scripted("0\n1\n2\n3\n4\n9\n10\nhello\n");
        assert_eq!(mega(&mut wire, b"/home/me/MEGA/a.txt").unwrap(), Some(State::Synced));
        assert_eq!(wire.io.get_ref().sent, b"P:/home/me/MEGA/a.txt\x1c0");
        let rest: Vec<_> = (0..7).map(|_| mega(&mut wire, b"/x").unwrap()).collect();
        // Words instead of a number are no state, where a careless reader would take them for "synced".
        assert_eq!(rest, [Some(State::Syncing), Some(State::Syncing), Some(State::Ignored), Some(State::Paused), None, None, None]);
        // Paths MEGA would cut or misread are not sent at all.
        let before = wire.io.get_ref().sent.len();
        assert_eq!(mega(&mut wire, b"/x/a\nb").unwrap(), None);
        assert_eq!(mega(&mut wire, b"/x/a\x1c1").unwrap(), None);
        assert_eq!(mega(&mut wire, &[b'a'; 2000]).unwrap(), None);
        assert_eq!(wire.io.get_ref().sent.len(), before);
    }

    #[test]
    fn answers_grow_old() {
        let start = Instant::now();
        let item = |state, answered: Option<u64>| Item { state, asked: start, answered: answered.map(|ms| start + Duration::from_millis(ms)) };
        let at = |ms| start + Duration::from_millis(ms);
        // A file on its way is asked about often, a settled one seldom.
        assert!(!item(Some(State::Syncing), Some(10)).due(at(1000)));
        assert!(item(Some(State::Syncing), Some(10)).due(at(1600)));
        assert!(!item(Some(State::Synced), Some(10)).due(at(1600)));
        assert!(item(Some(State::Synced), Some(10)).due(at(9000)));
        // A question without an answer is not repeated every frame.
        assert!(!item(None, None).due(at(100)));
        assert!(item(None, None).due(at(3100)));
    }

    #[cfg(unix)]
    mod with_a_program {
        use super::super::*;
        use std::io::{BufRead, BufReader, Read, Write};
        use std::os::unix::net::{UnixListener, UnixStream};

        fn scratch(name: &str) -> PathBuf {
            let dir = std::env::temp_dir().join(format!("blitz-cloud-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            dir
        }

        /// Serves every connection to `socket` with `serve`, for as long as the test runs.
        fn program(socket: &Path, serve: fn(UnixStream)) {
            let listener = UnixListener::bind(socket).unwrap();
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    std::thread::spawn(move || serve(stream));
                }
            });
        }

        fn state_by_name(path: &str) -> &'static str {
            match path.rsplit('/').next().unwrap_or("") {
                name if name.starts_with("done") => "synced",
                name if name.starts_with("busy") => "syncing",
                name if name.starts_with("bad") => "error",
                name if name.starts_with("skip") => "ignored",
                // The synced folder itself.
                name if name.starts_with("blitz-cloud-") => "synced",
                _ => "none",
            }
        }

        fn like_nextcloud(stream: UnixStream) {
            let mut out = stream.try_clone().unwrap();
            out.write_all(b"REGISTER_PATH:/somewhere/else\n").unwrap();
            for line in BufReader::new(stream).lines().map_while(Result::ok) {
                let answer = match line.split_once(':') {
                    Some(("RETRIEVE_FILE_STATUS", path)) => {
                        let tag = match state_by_name(path) {
                            "synced" => "OK",
                            "syncing" => "SYNC",
                            "error" => "ERROR",
                            "ignored" => "IGNORE",
                            _ => "NOP",
                        };
                        format!("STATUS:{tag}:{path}\n")
                    }
                    Some(("VERSION", _)) => "VERSION:3.14.0:1.1\n".to_string(),
                    _ => continue,
                };
                if out.write_all(answer.as_bytes()).is_err() {
                    return;
                }
            }
        }

        fn like_dropbox(stream: UnixStream) {
            let mut out = stream.try_clone().unwrap();
            let mut lines = BufReader::new(stream).lines().map_while(Result::ok);
            while let Some(command) = lines.next() {
                let mut path = String::new();
                for line in lines.by_ref() {
                    if line == "done" {
                        break;
                    }
                    if let Some(value) = line.strip_prefix("path\t") {
                        path = value.to_string();
                    }
                }
                let status = match state_by_name(&path) {
                    "synced" => "up to date",
                    "syncing" => "syncing",
                    "error" => "unsyncable",
                    "ignored" => "ignored",
                    _ => "unwatched",
                };
                let answer = if command == "icon_overlay_file_status" { format!("ok\nstatus\t{status}\ndone\n") } else { "notok\nNo command exists by that name\ndone\n".to_string() };
                if out.write_all(answer.as_bytes()).is_err() {
                    return;
                }
            }
        }

        /// Like MEGA, a request ends where the bytes end: there is no line end to wait for.
        fn like_mega(mut stream: UnixStream) {
            let mut buf = [0u8; 1024];
            loop {
                let n = match stream.read(&mut buf) {
                    Ok(n) if n > 0 => n,
                    _ => return,
                };
                let request = String::from_utf8_lossy(&buf[..n]).into_owned();
                let path = request.strip_prefix("P:").and_then(|rest| rest.split('\u{1c}').next()).unwrap_or("");
                let answer = match state_by_name(path) {
                    "synced" => "0\n",
                    "syncing" => "2\n",
                    "ignored" => "3\n",
                    _ => "9\n",
                };
                if stream.write_all(answer.as_bytes()).is_err() {
                    return;
                }
            }
        }

        /// Asks the way the file list does, frame after frame, until the answers are in.
        fn settle(cloud: &mut Cloud, folder: &Path, names: &[&str]) -> Vec<Option<State>> {
            let ctx = Context::default();
            let mut last = Vec::new();
            for _ in 0..300 {
                let marks = cloud.marks(&ctx, folder, names.iter().copied());
                last = (0..names.len()).map(|i| marks.get(i)).collect();
                let answered = cloud.shared.folders().get(folder).is_some_and(|known| names.iter().all(|name| known.items.get(*name).is_some_and(|item| item.answered.is_some())));
                if answered {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            last
        }

        fn cloud_with(kind: Kind, socket: &Path) -> Cloud {
            let mut cloud = Cloud::new();
            cloud.clients = Some(vec![live::Client::new(kind, socket.to_path_buf())]);
            cloud
        }

        const NAMES: [&str; 5] = ["done.txt", "busy.txt", "bad.txt", "skip.txt", "new.txt"];

        #[test]
        fn nextcloud_marks_reach_the_list() {
            let dir = scratch("nextcloud");
            let socket = dir.join("socket");
            program(&socket, like_nextcloud);
            // A file kept in the cloud only is a stand-in of one byte; a real file with that ending is not.
            std::fs::write(dir.join("done-film.mkv.nextcloud"), b" ").unwrap();
            std::fs::write(dir.join("done-notes.nextcloud"), b"real words").unwrap();
            let mut cloud = cloud_with(Kind::Nextcloud, &socket);
            let mut names = NAMES.to_vec();
            names.extend(["done-film.mkv.nextcloud", "done-notes.nextcloud"]);
            let states = settle(&mut cloud, &dir, &names);
            assert_eq!(states, [Some(State::Synced), Some(State::Syncing), Some(State::Error), Some(State::Ignored), None, Some(State::Online), Some(State::Synced)]);
            assert_eq!(cloud.peek(&dir, "busy.txt"), Some((State::Syncing, "Nextcloud")));
            assert_eq!(cloud.peek(&dir, "new.txt"), None);
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn dropbox_marks_reach_the_list() {
            let dir = scratch("dropbox");
            let socket = dir.join("command_socket");
            program(&socket, like_dropbox);
            let mut cloud = cloud_with(Kind::Dropbox, &socket);
            assert_eq!(settle(&mut cloud, &dir, &NAMES), [Some(State::Synced), Some(State::Syncing), Some(State::Error), Some(State::Ignored), None]);
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn mega_marks_reach_the_list() {
            let dir = scratch("mega");
            let socket = dir.join("mega.socket");
            program(&socket, like_mega);
            let mut cloud = cloud_with(Kind::Mega, &socket);
            assert_eq!(settle(&mut cloud, &dir, &NAMES), [Some(State::Synced), Some(State::Syncing), None, Some(State::Ignored), None]);
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn a_folder_nobody_syncs_gets_no_marks_and_no_questions() {
            // The program says the folder is none of its business (its name does not start as the synced ones do).
            let dir = scratch("plain");
            let plain = dir.join("elsewhere");
            std::fs::create_dir_all(&plain).unwrap();
            let socket = dir.join("socket");
            program(&socket, like_nextcloud);
            let mut cloud = cloud_with(Kind::Nextcloud, &socket);
            let ctx = Context::default();
            for _ in 0..40 {
                let marks = cloud.marks(&ctx, &plain, NAMES.iter().copied());
                assert_eq!(marks.get(0), None);
                assert!(marks.again.is_none());
                std::thread::sleep(Duration::from_millis(10));
            }
            let folders = cloud.shared.folders();
            let known = folders.get(&plain).unwrap();
            assert!(matches!(known.who, Who::Nobody(_)));
            assert!(known.items.is_empty());
        }

        #[test]
        fn a_program_that_is_not_there_costs_nothing() {
            let dir = scratch("absent");
            let mut cloud = cloud_with(Kind::Dropbox, &dir.join("no-such-socket"));
            let ctx = Context::default();
            for _ in 0..20 {
                assert_eq!(cloud.marks(&ctx, &dir, NAMES.iter().copied()).get(0), None);
                std::thread::sleep(Duration::from_millis(5));
            }
            // Not even a note that the folder was looked at.
            assert!(cloud.shared.folders().is_empty());
            // A plain file where the socket should be is not spoken to either.
            std::fs::write(dir.join("fake"), b"").unwrap();
            assert!(!live::Client::new(Kind::Dropbox, dir.join("fake")).there());
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn a_program_that_goes_quiet_is_not_waited_for() {
            let dir = scratch("quiet");
            let socket = dir.join("socket");
            // Accepts, reads, never answers.
            program(&socket, |mut stream| {
                let mut buf = [0u8; 256];
                while matches!(stream.read(&mut buf), Ok(n) if n > 0) {}
            });
            let mut client = live::Client::new(Kind::Mega, socket);
            let started = Instant::now();
            assert!(client.ask(&[dir.join("done.txt")]).is_err());
            assert!(started.elapsed() < Duration::from_secs(3));
            // And it is left alone for a while instead of being asked again at once.
            let again = Instant::now();
            assert!(client.ask(&[dir.join("done.txt")]).is_err());
            assert!(again.elapsed() < Duration::from_millis(100));
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
