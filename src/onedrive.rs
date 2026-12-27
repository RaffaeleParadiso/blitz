//! OneDrive, opened as a place: the files as Microsoft's service lists them.
//!
//! This is not a sync program. Nothing is mirrored to this computer and
//! nothing happens in the background: a folder is listed when a tab shows
//! it, a file is fetched when it is opened or copied, and what is copied
//! there is sent straight away. It works the same on Windows and on Linux,
//! where Microsoft offers no OneDrive program at all.
//!
//! The service is Microsoft Graph, over HTTPS. Signing in happens in the
//! user's own browser (see [`sign_in`]); Blitz never sees the password. What
//! it gets is a token that lets it read and write the user's files and
//! nothing else, which it keeps where the system keeps secrets (see
//! [`store`]), never in the settings file.
//!
//! A OneDrive folder is written `onedrive://folder/deeper` and carried
//! around as an ordinary path, the way a folder on a server is; the copying,
//! renaming and deleting are done by the same code (`remote.rs`), which
//! asks this file for the single steps.
//!
//! Nothing here overwrites: a file is created only where there is none,
//! and what is deleted goes to OneDrive's own recycle bin.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, TcpListener, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use eframe::egui::Context;
use serde_json::{Value, json};

use crate::fsx::{Entry, F_DIR, NO_TIME};

// ---------------------------------------------------------------------------
// Addresses
// ---------------------------------------------------------------------------

const SCHEME: &str = "onedrive:";

/// Whether `path` stands for a folder or file on OneDrive.
pub fn is(path: &Path) -> bool {
    matches!(path.components().next(), Some(Component::Normal(first)) if first.eq_ignore_ascii_case(SCHEME))
}

/// The folder on OneDrive that `path` stands for, always starting with '/'
/// ("/" is the top). `None` for every other path.
pub fn locate(path: &Path) -> Option<String> {
    let mut parts = path.components();
    let Component::Normal(scheme) = parts.next()? else { return None };
    if !scheme.eq_ignore_ascii_case(SCHEME) {
        return None;
    }
    let mut folder = String::new();
    for part in parts {
        let Component::Normal(name) = part else { return None };
        folder.push('/');
        folder.push_str(name.to_str()?);
    }
    if folder.is_empty() {
        folder.push('/');
    }
    Some(folder)
}

/// The top of OneDrive, as a path for a tab.
pub fn root() -> PathBuf {
    PathBuf::from(SCHEME)
}

pub fn is_root(path: &Path) -> bool {
    locate(path).is_some_and(|folder| folder == "/")
}

/// The path that stands for `folder` on OneDrive.
pub fn path_of(folder: &str) -> PathBuf {
    let mut path = root();
    for part in folder.split('/').filter(|part| !part.is_empty() && *part != ".") {
        path.push(part);
    }
    path
}

/// A OneDrive path the way it is written: `onedrive://folder/deeper`.
pub fn show(path: &Path) -> Option<String> {
    let folder = locate(path)?;
    Some(format!("onedrive:/{folder}"))
}

/// Reads an address typed by the user. `None` if it is not a OneDrive
/// address at all, an error text if it is one that cannot be used.
pub fn typed(text: &str) -> Option<Result<PathBuf, String>> {
    let text = text.trim().trim_matches('"').trim();
    let rest = match text.get(..SCHEME.len()) {
        Some(start) if start.eq_ignore_ascii_case(SCHEME) => &text[SCHEME.len()..],
        _ => return None,
    };
    // "a/../b" is worked out here, so no ".." ever reaches a path.
    let mut parts: Vec<&str> = Vec::new();
    for part in rest.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            name if !crate::remote::plain_name(name) => return Some(Err(format!("“{name}” cannot be used as a name on this computer."))),
            name => parts.push(name),
        }
    }
    Some(Ok(path_of(&parts.join("/"))))
}

/// The folder a OneDrive location lies in, and its own name.
fn split(path: &str) -> io::Result<(&str, &str)> {
    match path.trim_end_matches('/').rsplit_once('/') {
        Some((folder, name)) if !name.is_empty() => Ok((if folder.is_empty() { "/" } else { folder }, name)),
        _ => Err(io::Error::other("The top of OneDrive cannot be changed.")),
    }
}

/// `text` with everything but letters, digits and "-._~" written as %XX,
/// as one part of a web address.
fn enc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn dec(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'%' if bytes.get(at + 1..at + 3).is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit)) => {
                let hex = std::str::from_utf8(&bytes[at + 1..at + 3]).unwrap_or("00");
                out.push(u8::from_str_radix(hex, 16).unwrap_or(b'?'));
                at += 3;
            }
            b'+' => {
                out.push(b' ');
                at += 1;
            }
            other => {
                out.push(other);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

// ---------------------------------------------------------------------------
// The service
// ---------------------------------------------------------------------------

/// Read and write the signed-in person's own files, and stay signed in.
const SCOPE: &str = "Files.ReadWrite offline_access";

/// The application ID Blitz is registered under with Microsoft, once it has
/// one of its own. Until then each user enters theirs (see the README).
const BUILT_IN_APP: &str = "";

/// A stand-in for Microsoft's service on this computer, for trying things
/// out: `http://127.0.0.1:PORT`. Only an address of this computer itself is
/// accepted, so this can never send a sign-in anywhere else; and with a
/// stand-in nothing is read from or written to the saved sign-in.
#[cfg_attr(test, allow(dead_code))]
const STAND_IN_VAR: &str = "BLITZ_ONEDRIVE_STAND_IN";

struct Service {
    /// Where the files are asked for.
    api: String,
    /// Where signing in happens.
    login: String,
    stand_in: bool,
}

fn own_computer(address: &str) -> bool {
    let rest = address.strip_prefix("http://").unwrap_or("");
    let host = rest.split(['/', '?']).next().unwrap_or("");
    let name = host.rsplit_once(':').map_or(host, |(name, _)| name);
    // No "name:password@" part: with one, the real host would come after it.
    !host.contains('@') && (name == "127.0.0.1" || name == "localhost")
}

fn service() -> &'static Service {
    static SERVICE: OnceLock<Service> = OnceLock::new();
    SERVICE.get_or_init(|| {
        #[cfg(test)]
        let stand_in = Some(tests::stand_in());
        #[cfg(not(test))]
        let stand_in = std::env::var(STAND_IN_VAR).ok().map(|base| base.trim_end_matches('/').to_string()).filter(|base| own_computer(base));
        match stand_in {
            Some(base) => Service { api: format!("{base}/v1.0"), login: format!("{base}/common/oauth2/v2.0"), stand_in: true },
            None => Service { api: "https://graph.microsoft.com/v1.0".to_string(), login: "https://login.microsoftonline.com/common/oauth2/v2.0".to_string(), stand_in: false },
        }
    })
}

/// Only Microsoft's service over HTTPS is ever talked to (or the stand-in
/// on this computer). Addresses also arrive inside answers, so each is held
/// to this before anything is sent to it.
fn check_address(url: &str) -> io::Result<()> {
    if url.starts_with("https://") || (service().stand_in && own_computer(url)) {
        Ok(())
    } else {
        Err(io::Error::other("OneDrive pointed to an address that cannot be trusted."))
    }
}

fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        let tls = ureq::tls::TlsConfig::builder()
            // The certificates this system trusts, checked the way it checks them.
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .build();
        ureq::Agent::config_builder()
            .tls_config(tls)
            .https_only(!service().stand_in)
            // Answers such as "not found" are read, not turned into errors.
            .http_status_as_error(false)
            // A download is passed on to another address, which must not be
            // shown the sign-in: that step is taken by hand (see `Download`).
            .max_redirects(0)
            .timeout_connect(Some(Duration::from_secs(20)))
            .timeout_recv_response(Some(Duration::from_secs(90)))
            .timeout_per_read(Some(Duration::from_secs(60)))
            .timeout_per_write(Some(Duration::from_secs(60)))
            .user_agent("Blitz")
            .build()
            .into()
    })
}

type Reply = ureq::http::Response<ureq::Body>;

#[derive(Clone, Copy, PartialEq)]
enum Verb {
    Get,
    Delete,
    Post,
    Put,
    Patch,
}

fn trouble(e: ureq::Error) -> io::Error {
    match e {
        ureq::Error::Timeout(_) => io::Error::new(io::ErrorKind::TimedOut, "OneDrive did not answer in time."),
        ureq::Error::Io(e) => io::Error::new(e.kind(), format!("Could not reach OneDrive: {e}")),
        other => io::Error::other(format!("Could not reach OneDrive: {other}")),
    }
}

/// One request, as it is; who is asking is the caller's business.
fn send(verb: Verb, url: &str, headers: &[(&str, &str)], body: &[u8]) -> io::Result<Reply> {
    check_address(url)?;
    let agent = agent();
    let result = match verb {
        Verb::Get | Verb::Delete => {
            let mut request = if verb == Verb::Get { agent.get(url) } else { agent.delete(url) };
            for (name, value) in headers {
                request = request.header(*name, *value);
            }
            request.call()
        }
        Verb::Post | Verb::Put | Verb::Patch => {
            let mut request = match verb {
                Verb::Post => agent.post(url),
                Verb::Put => agent.put(url),
                _ => agent.patch(url),
            };
            for (name, value) in headers {
                request = request.header(*name, *value);
            }
            request.send(body)
        }
    };
    result.map_err(trouble)
}

/// What an answer says, as JSON (nothing at all reads as null).
fn read(reply: &mut Reply) -> io::Result<Value> {
    let bytes = reply.body_mut().with_config().limit(64 * 1024 * 1024).read_to_vec().map_err(trouble)?;
    Ok(serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// How long the service asked to be left alone.
fn wait_asked(reply: &Reply) -> Duration {
    let seconds = reply.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(2);
    Duration::from_secs(seconds.clamp(1, 30))
}

/// A refusal, in plain words.
fn fault(status: u16, body: &Value) -> io::Error {
    let code = body["error"]["code"].as_str().unwrap_or("");
    let said = body["error"]["message"].as_str().unwrap_or("");
    match (status, code) {
        (404, _) | (_, "itemNotFound") => io::Error::new(io::ErrorKind::NotFound, "It is not on OneDrive (any more)."),
        (409, _) | (_, "nameAlreadyExists") => io::Error::new(io::ErrorKind::AlreadyExists, "That name is already taken on OneDrive."),
        (401, _) => io::Error::new(io::ErrorKind::PermissionDenied, "OneDrive did not accept the sign-in. Sign in again."),
        (403, _) => io::Error::new(io::ErrorKind::PermissionDenied, "OneDrive does not allow that."),
        (507, _) | (_, "quotaLimitReached") => io::Error::other("There is no room left on OneDrive."),
        (429, _) => io::Error::other("OneDrive is busy and asked to wait. Try again in a moment."),
        _ => {
            let said: String = said.lines().next().unwrap_or("").chars().take(200).collect();
            io::Error::other(format!("OneDrive refused ({status} {code}): {said}").replace(" )", ")"))
        }
    }
}

/// A request in the name of the signed-in person. The sign-in is renewed
/// once if it is not accepted, and a busy service is waited for.
fn asked(verb: Verb, url: &str, kind: &str, body: &[u8]) -> io::Result<Reply> {
    // The sign-in goes to the service itself and nowhere else.
    if !url.starts_with(&service().api) {
        return Err(io::Error::other("OneDrive pointed to an address that is not its own."));
    }
    let (mut renewed, mut waits) = (false, 0);
    loop {
        let token = bearer()?;
        let authorization = format!("Bearer {token}");
        let mut headers = vec![("Authorization", authorization.as_str())];
        if !kind.is_empty() {
            headers.push(("Content-Type", kind));
        }
        let reply = send(verb, url, &headers, body)?;
        match reply.status().as_u16() {
            401 if !renewed => {
                renewed = true;
                forget(&token);
            }
            429 | 503 | 504 if waits < 4 => {
                waits += 1;
                std::thread::sleep(wait_asked(&reply));
            }
            _ => return Ok(reply),
        }
    }
}

/// A question to the service whose answer is JSON.
fn api(verb: Verb, url: &str, body: Option<&Value>) -> io::Result<Value> {
    let text = body.map(Value::to_string).unwrap_or_default();
    let kind = if body.is_some() { "application/json" } else { "" };
    let mut reply = asked(verb, url, kind, text.as_bytes())?;
    let status = reply.status().as_u16();
    let value = read(&mut reply)?;
    if status >= 400 { Err(fault(status, &value)) } else { Ok(value) }
}

// ---------------------------------------------------------------------------
// Being signed in
// ---------------------------------------------------------------------------

struct Setup {
    /// The application ID Blitz presents itself with.
    app: String,
    /// Where the sign-in is kept between runs; nowhere without it.
    home: Option<PathBuf>,
    profile: String,
}

static SETUP: Mutex<Option<Setup>> = Mutex::new(None);

#[derive(Default)]
struct Tokens {
    /// What is shown to the service, and until when it is good.
    access: Option<(String, Instant)>,
    /// What a new one is fetched with. This is the sign-in.
    lasting: Option<String>,
    /// Whether the saved sign-in has been looked for.
    looked: bool,
}

static TOKENS: Mutex<Tokens> = Mutex::new(Tokens { access: None, lasting: None, looked: false });

/// Set when something needed a sign-in and there was none.
static WANTED: AtomicBool = AtomicBool::new(false);

/// Whether `text` has the shape of an application ID: 8-4-4-4-12 hex digits.
pub fn app_id_ok(text: &str) -> bool {
    let parts: Vec<&str> = text.split('-').collect();
    parts.len() == 5 && parts.iter().zip([8, 4, 4, 4, 12]).all(|(part, length)| part.len() == length && part.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Tells this file which application ID to use (the user's own, or the
/// built-in one) and where the settings of this profile live.
pub fn configure(app: &str, profile: &str, home: Option<PathBuf>) {
    let app = if app_id_ok(app.trim()) { app.trim() } else { BUILT_IN_APP };
    *SETUP.lock().unwrap() = Some(Setup { app: app.to_string(), home, profile: profile.to_string() });
}

/// Whether an application ID is known, so that signing in can be offered.
pub fn has_app() -> bool {
    app().is_ok()
}

fn app() -> io::Result<String> {
    let known = SETUP.lock().unwrap().as_ref().map(|setup| setup.app.clone()).unwrap_or_default();
    match known.as_str() {
        "" if service().stand_in => Ok("00000000-0000-0000-0000-000000000000".to_string()),
        "" => Err(io::Error::other("OneDrive is not set up yet: an application ID is needed.")),
        _ => Ok(known),
    }
}

fn not_signed_in() -> io::Error {
    WANTED.store(true, Ordering::Relaxed);
    io::Error::new(io::ErrorKind::PermissionDenied, "Not signed in to OneDrive.")
}

/// Whether something asked for a sign-in since this was last called.
pub fn sign_in_wanted() -> bool {
    WANTED.swap(false, Ordering::Relaxed)
}

/// What the sign-in service hands out.
struct Grant {
    access: String,
    seconds: u64,
    lasting: Option<String>,
}

enum Denied {
    /// The service said no: the sign-in is used up or was taken back.
    Refused(String),
    /// It could not be asked.
    Trouble(io::Error),
}

fn redeem(form: &[(&str, &str)]) -> Result<Grant, Denied> {
    let url = format!("{}/token", service().login);
    check_address(&url).map_err(Denied::Trouble)?;
    let mut reply = agent().post(&url).send_form(form.iter().copied()).map_err(|e| Denied::Trouble(trouble(e)))?;
    let status = reply.status().as_u16();
    let said = read(&mut reply).map_err(Denied::Trouble)?;
    if status == 200 {
        let Some(access) = said["access_token"].as_str() else {
            return Err(Denied::Trouble(io::Error::other("The sign-in service gave an answer that cannot be used.")));
        };
        return Ok(Grant { access: access.to_string(), seconds: said["expires_in"].as_u64().unwrap_or(3600), lasting: said["refresh_token"].as_str().map(str::to_string) });
    }
    let why: String = said["error_description"].as_str().or(said["error"].as_str()).unwrap_or("no reason given").lines().next().unwrap_or("").chars().take(240).collect();
    if matches!(status, 400 | 401 | 403) {
        Err(Denied::Refused(why))
    } else {
        Err(Denied::Trouble(io::Error::other(format!("The sign-in service is not answering properly ({status}): {why}"))))
    }
}

fn take(tokens: &mut Tokens, grant: Grant) -> String {
    // Renewed a little early, so that nothing is sent with a token about to lapse.
    let good_for = Duration::from_secs(grant.seconds.saturating_sub(120).max(30));
    tokens.access = Some((grant.access.clone(), Instant::now() + good_for));
    if let Some(lasting) = grant.lasting {
        // A new one comes with every renewal; it is the one to keep.
        if tokens.lasting.as_deref() != Some(lasting.as_str()) {
            store::save(&lasting);
            tokens.lasting = Some(lasting);
        }
    }
    grant.access
}

/// What to show the service right now, renewing it if it has lapsed.
fn bearer() -> io::Result<String> {
    let mut tokens = TOKENS.lock().unwrap();
    if let Some((access, until)) = &tokens.access {
        if Instant::now() < *until {
            return Ok(access.clone());
        }
    }
    if !tokens.looked {
        tokens.looked = true;
        if tokens.lasting.is_none() {
            tokens.lasting = store::load();
        }
    }
    let Some(lasting) = tokens.lasting.clone() else { return Err(not_signed_in()) };
    let app = app()?;
    match redeem(&[("client_id", &app), ("grant_type", "refresh_token"), ("refresh_token", &lasting), ("scope", SCOPE)]) {
        Ok(grant) => Ok(take(&mut tokens, grant)),
        Err(Denied::Refused(_)) => {
            *tokens = Tokens { looked: true, ..Tokens::default() };
            store::clear();
            WANTED.store(true, Ordering::Relaxed);
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "The sign-in to OneDrive is no longer valid. Sign in again."))
        }
        Err(Denied::Trouble(e)) => Err(e),
    }
}

/// Drops a token the service did not accept, so the next request renews it.
fn forget(token: &str) {
    let mut tokens = TOKENS.lock().unwrap();
    if tokens.access.as_ref().is_some_and(|(access, _)| access == token) {
        tokens.access = None;
    }
}

/// Forgets the sign-in, here and where it is kept. What Microsoft holds is
/// not touched: access can be taken back there, under the account's apps.
pub fn sign_out() {
    // Not on the caller's thread: a request under way may hold the sign-in
    // for as long as the network takes.
    std::thread::spawn(|| {
        *TOKENS.lock().unwrap() = Tokens { looked: true, ..Tokens::default() };
        store::clear();
    });
}

/// A sign-in under way in the browser.
pub struct SignIn {
    /// Whose OneDrive it is, or why it did not work.
    pub done: Receiver<Result<String, String>>,
    /// The address the browser was sent to, for when it did not open.
    pub link: Arc<Mutex<Option<String>>>,
    stop: Arc<AtomicBool>,
}

impl Drop for SignIn {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// How long the browser is waited for.
const SIGN_IN_PATIENCE: Duration = Duration::from_secs(10 * 60);

/// Starts signing in: the browser opens Microsoft's sign-in page, and its
/// answer comes back to a port of this computer that only exists for that.
/// Dropping the result gives up.
pub fn sign_in(ctx: &Context) -> SignIn {
    let (tx, done) = channel();
    let link = Arc::new(Mutex::new(None));
    let stop = Arc::new(AtomicBool::new(false));
    let (shown, flag, ctx) = (link.clone(), stop.clone(), ctx.clone());
    std::thread::spawn(move || {
        let open = |url: &str| {
            *shown.lock().unwrap() = Some(url.to_string());
            ctx.request_repaint();
            if service().stand_in {
                // Nobody is there to sign in: the stand-in says yes by itself.
                let url = url.to_string();
                std::thread::spawn(move || {
                    let browser: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).max_redirects(4).build().into();
                    let _ = browser.get(&url).call();
                });
                Ok(())
            } else {
                crate::platform::open_link(url)
            }
        };
        let outcome = signing_in(&flag, &open).map_err(|e| e.to_string());
        let _ = tx.send(outcome);
        ctx.request_repaint();
    });
    SignIn { done, link, stop }
}

fn random(bytes: usize) -> io::Result<String> {
    use base64::Engine;
    let mut raw = vec![0u8; bytes];
    getrandom::fill(&mut raw).map_err(|e| io::Error::other(format!("No random numbers from the system: {e}")))?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw))
}

/// The fingerprint of the one-time secret, as the sign-in page is given it.
fn fingerprint(secret: &str) -> String {
    use base64::Engine;
    use sha2::Digest;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(secret.as_bytes()))
}

fn signing_in(stop: &AtomicBool, open: &dyn Fn(&str) -> Result<(), String>) -> io::Result<String> {
    let app = app()?;
    // The browser comes back to "localhost", which may mean either kind of
    // address of this computer: listen on both where possible.
    let first = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = first.local_addr()?.port();
    let mut doors = vec![first];
    doors.extend(TcpListener::bind((Ipv6Addr::LOCALHOST, port)).ok());
    for door in &doors {
        door.set_nonblocking(true)?;
    }
    // Only who knows the secret can turn the browser's answer into a
    // sign-in, and only an answer carrying `state` is one to this request.
    let (secret, state) = (random(48)?, random(18)?);
    let back = format!("http://localhost:{port}");
    let url = format!(
        "{}/authorize?client_id={}&response_type=code&redirect_uri={}&response_mode=query&scope={}&state={}&code_challenge={}&code_challenge_method=S256&prompt=select_account",
        service().login,
        enc(&app),
        enc(&back),
        enc(SCOPE),
        enc(&state),
        fingerprint(&secret),
    );
    check_address(&url)?;
    open(&url).map_err(|why| io::Error::other(format!("The browser could not be opened: {why}")))?;

    let since = Instant::now();
    let code = 'waiting: loop {
        if stop.load(Ordering::Relaxed) {
            return Err(io::Error::other("Signing in was cancelled."));
        }
        if since.elapsed() > SIGN_IN_PATIENCE {
            return Err(io::Error::other("Nothing came back from the browser. Try again."));
        }
        for door in &doors {
            let Ok((stream, _)) = door.accept() else { continue };
            let Some((mut stream, said)) = hear(stream) else { continue };
            if said.get("state").map(String::as_str) != Some(state.as_str()) {
                // Not the answer to this request (the browser also asks for an icon).
                let _ = page(&mut stream, "404 Not Found", "Nothing here", "This address only takes the answer of a sign-in.");
                continue;
            }
            if let Some(code) = said.get("code") {
                let _ = page(&mut stream, "200 OK", "Signed in", "Blitz is now signed in to OneDrive. You can close this tab.");
                break 'waiting code.clone();
            }
            let why = said.get("error_description").or(said.get("error")).cloned().unwrap_or_else(|| "no reason given".to_string());
            let _ = page(&mut stream, "200 OK", "Not signed in", "Signing in did not work. You can close this tab and try again in Blitz.");
            let why: String = why.lines().next().unwrap_or("").chars().take(240).collect();
            return Err(io::Error::other(format!("Microsoft did not sign you in: {why}")));
        }
        std::thread::sleep(Duration::from_millis(80));
    };
    drop(doors);

    let grant = match redeem(&[("client_id", &app), ("grant_type", "authorization_code"), ("code", &code), ("redirect_uri", &back), ("code_verifier", &secret), ("scope", SCOPE)]) {
        Ok(grant) => grant,
        Err(Denied::Refused(why)) => return Err(io::Error::other(format!("Microsoft did not sign you in: {why}"))),
        Err(Denied::Trouble(e)) => return Err(e),
    };
    if grant.lasting.is_none() {
        return Err(io::Error::other("Microsoft did not give a sign-in that lasts. Nothing was kept."));
    }
    {
        let mut tokens = TOKENS.lock().unwrap();
        *tokens = Tokens { looked: true, ..Tokens::default() };
        take(&mut tokens, grant);
    }
    WANTED.store(false, Ordering::Relaxed);
    Ok(whose().unwrap_or_else(|_| "your account".to_string()))
}

/// Reads what the browser asked for: the fields after the '?'.
fn hear(stream: TcpStream) -> Option<(TcpStream, HashMap<String, String>)> {
    stream.set_nonblocking(false).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    stream.set_write_timeout(Some(Duration::from_secs(5))).ok()?;
    let mut lines = BufReader::new(stream.try_clone().ok()?).take(64 * 1024);
    let mut first = String::new();
    lines.read_line(&mut first).ok()?;
    // The rest of the request is read too, so the browser sees its answer.
    let mut line = String::new();
    while lines.read_line(&mut line).ok()? > 2 {
        line.clear();
    }
    let target = first.split_whitespace().nth(1)?;
    let fields = target.split_once('?').map_or("", |(_, fields)| fields);
    let said = fields.split('&').filter_map(|pair| pair.split_once('=')).map(|(name, value)| (dec(name), dec(value))).collect();
    Some((stream, said))
}

fn page(stream: &mut TcpStream, status: &str, title: &str, text: &str) -> io::Result<()> {
    let body = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>Blitz</title></head><body style=\"font-family:system-ui,sans-serif;margin:15vh auto;max-width:28em;text-align:center\"><h2>{title}</h2><p>{text}</p></body></html>"
    );
    write!(stream, "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}", body.len())?;
    stream.flush()?;
    // Closed politely: the sending side first, then whatever the browser still
    // has to say is read away. A connection that is simply dropped can be cut
    // off before the browser has the page.
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
    let until = Instant::now() + Duration::from_secs(1);
    let mut rest = [0u8; 1024];
    while Instant::now() < until && matches!(stream.read(&mut rest), Ok(more) if more > 0) {}
    Ok(())
}

/// Whose OneDrive is signed in to, by name.
pub fn whose() -> io::Result<String> {
    let drive = api(Verb::Get, &format!("{}/me/drive?$select=owner,driveType", service().api), None)?;
    let owner = &drive["owner"]["user"];
    match owner["displayName"].as_str().or(owner["email"].as_str()).map(str::trim).filter(|name| !name.is_empty()) {
        Some(name) => Ok(name.chars().take(80).collect()),
        None => Ok("your account".to_string()),
    }
}

/// Where the sign-in is kept between runs.
pub mod store {
    use super::*;

    const FILE: &str = "onedrive.key";

    /// In a few words, for the sign-in dialog.
    pub fn described() -> &'static str {
        if service().stand_in {
            "This is a stand-in service: nothing is kept."
        } else if cfg!(windows) {
            "The sign-in is kept on this computer, locked by Windows to your account."
        } else {
            "The sign-in is kept in your desktop's keyring, or without one in a file only you can read."
        }
    }

    fn setup() -> Option<(Option<PathBuf>, String)> {
        if service().stand_in {
            return None;
        }
        SETUP.lock().unwrap().as_ref().map(|setup| (setup.home.clone(), setup.profile.clone()))
    }

    /// The file used on Windows (locked by the system) and, on Linux, when
    /// there is no keyring. On Linux it always lies in the home folder, never
    /// beside a program carried around on a stick.
    fn file() -> Option<PathBuf> {
        let (home, profile) = setup()?;
        if cfg!(windows) { Some(home?.join(FILE)) } else { Some(dirs::config_dir()?.join(profile).join(FILE)) }
    }

    pub fn load() -> Option<String> {
        setup()?;
        #[cfg(unix)]
        if let Some(found) = keyring::load() {
            return Some(found);
        }
        get(&file()?)
    }

    /// Reads a sign-in from its file.
    pub(super) fn get(file: &Path) -> Option<String> {
        let raw = std::fs::read(file).ok()?;
        #[cfg(windows)]
        let raw = locked::undo(&raw)?;
        String::from_utf8(raw).ok().map(|text| text.trim().to_string()).filter(|text| !text.is_empty())
    }

    /// Writes a sign-in to a file nobody else can make use of: sealed by
    /// Windows for this account, or on Linux readable by its owner alone
    /// from the moment it exists.
    pub(super) fn put(file: &Path, sign_in: &str) -> io::Result<()> {
        if let Some(folder) = file.parent() {
            std::fs::create_dir_all(folder)?;
        }
        #[cfg(windows)]
        {
            let sealed = locked::seal(sign_in.as_bytes()).ok_or_else(|| io::Error::other("Windows could not lock the sign-in."))?;
            std::fs::write(file, sealed)
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            let _ = std::fs::remove_file(file);
            let mut out = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(file)?;
            out.set_permissions(std::fs::Permissions::from_mode(0o600))?;
            out.write_all(sign_in.as_bytes())
        }
    }

    pub fn save(sign_in: &str) {
        if setup().is_none() {
            return;
        }
        #[cfg(unix)]
        if keyring::save(sign_in) {
            // In the keyring now: no copy is left lying in a file.
            if let Some(file) = file() {
                let _ = std::fs::remove_file(file);
            }
            return;
        }
        if let Some(file) = file() {
            let _ = put(&file, sign_in);
        }
    }

    pub fn clear() {
        if setup().is_none() {
            return;
        }
        #[cfg(unix)]
        keyring::clear();
        if let Some(file) = file() {
            let _ = std::fs::remove_file(file);
        }
    }

    /// Windows' own protection for data of one account (DPAPI): what is
    /// sealed can only be opened by the same user on the same computer.
    #[cfg(windows)]
    pub(super) mod locked {
        use windows_sys::Win32::Foundation::LocalFree;
        use windows_sys::Win32::Security::Cryptography::{CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData};

        fn pass(data: &[u8], open: bool) -> Option<Vec<u8>> {
            let input = CRYPT_INTEGER_BLOB { cbData: u32::try_from(data.len()).ok()?, pbData: data.as_ptr() as *mut u8 };
            let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
            let (none, flags) = (std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN);
            // SAFETY: `input` points at `data` for the length given and is only
            // read; `output` is filled by the system with memory that is copied
            // and then handed back with LocalFree, as these calls require.
            let ok = unsafe {
                if open {
                    CryptUnprotectData(&input, std::ptr::null_mut(), none, std::ptr::null(), std::ptr::null(), flags, &mut output)
                } else {
                    CryptProtectData(&input, std::ptr::null(), none, std::ptr::null(), std::ptr::null(), flags, &mut output)
                }
            };
            if ok == 0 || output.pbData.is_null() {
                return None;
            }
            let out = unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_vec();
            unsafe { LocalFree(output.pbData.cast()) };
            Some(out)
        }

        pub fn seal(data: &[u8]) -> Option<Vec<u8>> {
            pass(data, false)
        }

        pub fn undo(sealed: &[u8]) -> Option<Vec<u8>> {
            pass(sealed, true)
        }
    }

    /// The desktop's keyring (GNOME Keyring, KWallet and others), through
    /// the `secret-tool` program that comes with it.
    #[cfg(unix)]
    mod keyring {
        use std::io::{Read, Write};
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};

        fn run(action: &str, secret: Option<&str>) -> Option<String> {
            let profile = super::setup()?.1;
            let mut command = Command::new("secret-tool");
            command.arg(action);
            if action == "store" {
                command.arg("--label=Blitz: sign-in to OneDrive");
            }
            command.args(["application", profile.as_str(), "service", "onedrive"]);
            let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
            let mut input = child.stdin.take()?;
            if let Some(secret) = secret {
                let _ = input.write_all(secret.as_bytes());
            }
            drop(input);
            // A keyring may ask for its password; one that never answers is given up on.
            let since = Instant::now();
            let status = loop {
                match child.try_wait() {
                    Ok(Some(status)) => break status,
                    Ok(None) if since.elapsed() < Duration::from_secs(60) => std::thread::sleep(Duration::from_millis(40)),
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        return None;
                    }
                }
            };
            let mut out = String::new();
            child.stdout.take()?.read_to_string(&mut out).ok()?;
            status.success().then_some(out)
        }

        pub fn load() -> Option<String> {
            run("lookup", None).map(|text| text.trim().to_string()).filter(|text| !text.is_empty())
        }

        pub fn save(sign_in: &str) -> bool {
            // Believed only once it can be read back.
            run("store", Some(sign_in)).is_some() && load().as_deref() == Some(sign_in)
        }

        pub fn clear() {
            let _ = run("clear", None);
        }
    }
}

// ---------------------------------------------------------------------------
// Files
// ---------------------------------------------------------------------------

/// What is asked about each file or folder.
const FIELDS: &str = "id,name,size,folder,file,package,remoteItem,lastModifiedDateTime,fileSystemInfo";

/// A file or folder, as the service describes it.
pub struct Item {
    pub id: String,
    pub name: String,
    pub dir: bool,
    /// For a folder: everything inside it.
    pub size: u64,
    /// Unix seconds.
    pub modified: Option<i64>,
}

fn when(text: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(text).ok().map(|time| time.timestamp())
}

fn stamp(seconds: i64) -> Option<String> {
    Some(chrono::DateTime::from_timestamp(seconds, 0)?.format("%Y-%m-%dT%H:%M:%SZ").to_string())
}

fn item_of(value: &Value) -> Option<Item> {
    // A folder someone else shared shows up as a pointer to it.
    let dir = value.get("folder").is_some() || value["remoteItem"].get("folder").is_some();
    let modified = value["fileSystemInfo"]["lastModifiedDateTime"].as_str().or(value["lastModifiedDateTime"].as_str()).and_then(when);
    Some(Item { id: value["id"].as_str()?.to_string(), name: value["name"].as_str()?.to_string(), dir, size: value["size"].as_u64().unwrap_or(0), modified })
}

/// The address of what lies at `path`, followed by `what` of it.
fn at(path: &str, what: &str) -> String {
    let parts: Vec<String> = path.split('/').filter(|part| !part.is_empty()).map(enc).collect();
    if parts.is_empty() { format!("{}/me/drive/root{what}", service().api) } else { format!("{}/me/drive/root:/{}:{what}", service().api, parts.join("/")) }
}

/// The address of the item the service calls `id`. An ID is passed on as
/// it was given ("!" and all, which personal drives use); only what would
/// change the meaning of the address is written as %XX.
fn by_id(id: &str) -> String {
    let mut kept = String::with_capacity(id.len());
    for byte in id.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~!$'()*,;=@".contains(&byte) {
            kept.push(byte as char);
        } else {
            kept.push_str(&format!("%{byte:02X}"));
        }
    }
    format!("{}/me/drive/items/{kept}", service().api)
}

/// What lies at `path`; a "not found" error if nothing does.
pub fn item(path: &str) -> io::Result<Item> {
    let value = api(Verb::Get, &format!("{}?$select={FIELDS}", at(path, "")), None)?;
    item_of(&value).ok_or_else(|| io::Error::other("OneDrive gave an answer that cannot be used."))
}

/// Everything in the folder at `path`, a page at a time.
pub fn children(path: &str, cancel: &AtomicBool, each: &mut dyn FnMut(Vec<Item>)) -> io::Result<()> {
    let mut url = format!("{}?$select={FIELDS}&$top=1000", at(path, "/children"));
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        let page = api(Verb::Get, &url, None)?;
        // A name that could lead a path somewhere else is never shown or used.
        let items = page["value"].as_array().map(|all| all.iter().filter_map(item_of).filter(|item| crate::remote::plain_name(&item.name)).collect()).unwrap_or_default();
        each(items);
        match page["@odata.nextLink"].as_str() {
            Some(next) => url = next.to_string(),
            None => return Ok(()),
        }
    }
}

/// Lists a OneDrive folder for a tab.
pub fn list(folder: &str, cancel: &AtomicBool, sink: &mut dyn FnMut(Vec<Entry>)) -> io::Result<()> {
    children(folder, cancel, &mut |items| {
        sink(items.into_iter().map(|item| Entry::new(item.name, if item.dir { 0 } else { item.size }, item.modified.unwrap_or(NO_TIME), if item.dir { F_DIR } else { 0 })).collect());
    })
}

/// Makes a folder; fails if the name is taken.
pub fn make_dir(path: &str) -> io::Result<()> {
    let (folder, name) = split(path)?;
    let parent = item(folder)?;
    api(Verb::Post, &format!("{}/children", by_id(&parent.id)), Some(&json!({ "name": name, "folder": {}, "@microsoft.graph.conflictBehavior": "fail" })))?;
    Ok(())
}

/// Sends a file or a folder, with everything inside, to OneDrive's recycle bin.
pub fn delete(path: &str) -> io::Result<()> {
    split(path)?;
    let found = item(path)?;
    api(Verb::Delete, &by_id(&found.id), None)?;
    Ok(())
}

/// Gives what lies at `from` the place and name `to`, which must be free.
pub fn rename(from: &str, to: &str) -> io::Result<()> {
    let ((old_folder, _), (new_folder, new_name)) = (split(from)?, split(to)?);
    let found = item(from)?;
    match item(to) {
        // The same thing under a name that differs in capitals only is fine.
        Ok(taken) if taken.id != found.id => return Err(io::Error::new(io::ErrorKind::AlreadyExists, "That name is already taken on OneDrive.")),
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut change = json!({ "name": new_name });
    if old_folder != new_folder {
        change["parentReference"] = json!({ "id": item(new_folder)?.id });
    }
    api(Verb::Patch, &by_id(&found.id), Some(&change))?;
    Ok(())
}

/// A file on its way from OneDrive.
pub struct Download {
    path: String,
    got: u64,
    body: Option<ureq::BodyReader<'static>>,
    tries: u32,
}

/// Starts fetching the file at `path`.
pub fn download(path: &str) -> io::Result<Download> {
    let mut download = Download { path: path.to_string(), got: 0, body: None, tries: 0 };
    download.open()?;
    Ok(download)
}

impl Download {
    /// Asks for the file from where the download stands. The service
    /// answers with a short-lived address the bytes are at; that one is
    /// asked without the sign-in, as Microsoft requires.
    fn open(&mut self) -> io::Result<()> {
        let mut reply = asked(Verb::Get, &at(&self.path, "/content"), "", &[])?;
        if matches!(reply.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
            let there = reply.headers().get("location").and_then(|v| v.to_str().ok()).map(str::to_string).ok_or_else(|| io::Error::other("OneDrive did not say where the file is."))?;
            let range = format!("bytes={}-", self.got);
            let headers: &[(&str, &str)] = if self.got > 0 { &[("Range", range.as_str())] } else { &[] };
            reply = send(Verb::Get, &there, headers, &[])?;
        }
        match (reply.status().as_u16(), self.got) {
            (200, 0) | (206, 1..) => {}
            (200, _) => return Err(io::Error::other("The download broke off and could not be carried on.")),
            (status, _) => {
                let said = read(&mut reply).unwrap_or(Value::Null);
                return Err(fault(status, &said));
            }
        }
        self.body = Some(reply.into_body().into_reader());
        Ok(())
    }

    /// The next piece; an empty one at the end.
    pub fn next(&mut self) -> io::Result<Vec<u8>> {
        loop {
            let mut data = vec![0u8; 256 * 1024];
            let Some(body) = self.body.as_mut() else { return Ok(Vec::new()) };
            match body.read(&mut data) {
                Ok(n) => {
                    data.truncate(n);
                    self.got += n as u64;
                    return Ok(data);
                }
                // A connection that broke: carry on from where it stopped.
                Err(_) if self.tries < 3 => {
                    self.tries += 1;
                    self.body = None;
                    std::thread::sleep(Duration::from_secs(u64::from(self.tries)));
                    self.open()?;
                }
                Err(e) => return Err(io::Error::new(e.kind(), format!("The download broke off: {e}"))),
            }
        }
    }
}

/// How much is sent at a time. Microsoft asks for a multiple of 320 KiB.
const PIECE: usize = 16 * 320 * 1024;

fn changed() -> io::Error {
    io::Error::other("The file changed while it was being sent.")
}

/// A file on its way to OneDrive, under a name that was free.
pub struct Upload {
    /// Where the pieces go: an address made for this one file.
    session: Option<String>,
    /// For a file with nothing in it, which is made in one step instead.
    empty: Option<String>,
    size: u64,
    sent: u64,
    held: Vec<u8>,
    done: bool,
}

/// Starts sending a file of `size` bytes to `path`; fails if the name is taken.
pub fn upload(path: &str, size: u64) -> io::Result<Upload> {
    let (folder, name) = split(path)?;
    let parent = item(folder)?;
    let target = format!("{}:/{}:", by_id(&parent.id), enc(name));
    let mut upload = Upload { session: None, empty: None, size, sent: 0, held: Vec::new(), done: false };
    if size == 0 {
        upload.empty = Some(format!("{target}/content?@microsoft.graph.conflictBehavior=fail"));
        return Ok(upload);
    }
    let session = api(Verb::Post, &format!("{target}/createUploadSession"), Some(&json!({ "item": { "@microsoft.graph.conflictBehavior": "fail" } })))?;
    let url = session["uploadUrl"].as_str().ok_or_else(|| io::Error::other("OneDrive did not say where to send the file."))?;
    check_address(url)?;
    upload.session = Some(url.to_string());
    Ok(upload)
}

impl Upload {
    pub fn write(&mut self, data: &[u8]) -> io::Result<()> {
        if self.sent + (self.held.len() + data.len()) as u64 > self.size {
            return Err(changed());
        }
        self.held.extend_from_slice(data);
        // The last piece is kept for `finish`, which reads the final answer.
        while self.held.len() >= PIECE && self.sent + (PIECE as u64) < self.size {
            let piece: Vec<u8> = self.held.drain(..PIECE).collect();
            if self.put(&piece)?.is_some() {
                return Err(changed());
            }
        }
        Ok(())
    }

    /// Where the service expects the next byte.
    fn expected(&self) -> io::Result<u64> {
        let url = self.session.as_deref().unwrap_or_default();
        let mut reply = send(Verb::Get, url, &[], &[])?;
        let status = reply.status().as_u16();
        let said = read(&mut reply)?;
        if status >= 400 {
            return Err(fault(status, &said));
        }
        said["nextExpectedRanges"][0].as_str().and_then(|range| range.split('-').next()?.parse().ok()).ok_or_else(|| io::Error::other("The upload lost its place."))
    }

    /// Sends one piece, without the sign-in: the address itself is the
    /// permission. The answer to the last piece describes the new file.
    fn put(&mut self, piece: &[u8]) -> io::Result<Option<Value>> {
        let url = self.session.clone().unwrap_or_default();
        let (from, to) = (self.sent, self.sent + piece.len() as u64 - 1);
        let range = format!("bytes {from}-{to}/{}", self.size);
        let mut tries = 0;
        loop {
            let outcome = send(Verb::Put, &url, &[("Content-Range", range.as_str()), ("Content-Type", "application/octet-stream")], piece).and_then(|mut reply| Ok((reply.status().as_u16(), read(&mut reply)?)));
            match outcome {
                Ok((202, _)) => {
                    self.sent = to + 1;
                    return Ok(None);
                }
                Ok((200 | 201, made)) => {
                    self.sent = to + 1;
                    return Ok(Some(made));
                }
                Ok((status, said)) if tries >= 4 || !matches!(status, 416 | 429 | 500 | 502 | 503 | 504) => return Err(fault(status, &said)),
                Err(e) if tries >= 4 => return Err(e),
                _ => {}
            }
            // Something went wrong on the way. Ask where the service stands
            // before sending anything twice.
            tries += 1;
            std::thread::sleep(Duration::from_secs(2 * tries));
            match self.expected() {
                Ok(next) if next == to + 1 => {
                    self.sent = to + 1;
                    return Ok(None);
                }
                Ok(next) if next != from => return Err(io::Error::other("The upload lost its place.")),
                _ => {}
            }
        }
    }

    /// Sends what is left and gives the new file the time it was last changed.
    pub fn finish(mut self, modified: Option<i64>) -> io::Result<()> {
        let made = if let Some(url) = self.empty.take() {
            let mut reply = asked(Verb::Put, &url, "text/plain", &[])?;
            let status = reply.status().as_u16();
            let said = read(&mut reply)?;
            if status >= 400 {
                return Err(fault(status, &said));
            }
            said
        } else {
            if self.sent + self.held.len() as u64 != self.size {
                return Err(changed());
            }
            let piece = std::mem::take(&mut self.held);
            self.put(&piece)?.ok_or_else(|| io::Error::other("OneDrive did not confirm the file."))?
        };
        self.done = true;
        if let (Some(id), Some(time)) = (made["id"].as_str(), modified.and_then(stamp)) {
            // Worth having, not worth failing the copy for.
            let _ = api(Verb::Patch, &by_id(id), Some(&json!({ "fileSystemInfo": { "lastModifiedDateTime": time } })));
        }
        Ok(())
    }
}

impl Drop for Upload {
    fn drop(&mut self) {
        // Given up half way: tell the service, which then keeps nothing.
        if let (false, Some(url)) = (self.done, &self.session) {
            let _ = send(Verb::Delete, url, &[], &[]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::Job;
    use std::sync::atomic::AtomicUsize;

    // -----------------------------------------------------------------------
    // A stand-in for Microsoft's service: a folder of this computer served
    // the way Graph serves a drive, strict about the rules a client must keep.
    // -----------------------------------------------------------------------

    struct Session {
        rel: String,
        got: Vec<u8>,
        /// Pieces refused once, to see the client find its place again.
        hiccups: u32,
    }

    struct Drive {
        base: String,
        root: PathBuf,
        sessions: Mutex<HashMap<u64, Session>>,
        /// The fingerprints the sign-in page was given.
        challenges: Mutex<Vec<String>>,
        counter: AtomicUsize,
        cancelled: AtomicUsize,
        /// Names that were answered "busy" or cut short once already.
        seen: Mutex<Vec<String>>,
    }

    struct Request {
        verb: String,
        target: String,
        headers: HashMap<String, String>,
        body: Vec<u8>,
    }

    struct Answer {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
        /// Send only this much of the body, then hang up.
        cut: Option<usize>,
    }

    fn says(status: u16, body: Value) -> Answer {
        let body = if body.is_null() { Vec::new() } else { body.to_string().into_bytes() };
        Answer { status, headers: vec![("Content-Type".into(), "application/json".into())], body, cut: None }
    }

    fn refuses(status: u16, code: &str) -> Answer {
        says(status, json!({ "error": { "code": code, "message": format!("The stand-in says {code}.\nSecond line.") } }))
    }

    static DRIVE: OnceLock<Arc<Drive>> = OnceLock::new();

    fn drive() -> &'static Arc<Drive> {
        service();
        DRIVE.get().unwrap()
    }

    /// Starts the stand-in; called once, when the service is first asked for.
    pub(super) fn stand_in() -> String {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let folder = std::env::temp_dir().join(format!("blitz-onedrive-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let root = folder.join("drive");
        std::fs::create_dir_all(&root).unwrap();
        let drive = Arc::new(Drive { base: base.clone(), root, sessions: Mutex::default(), challenges: Mutex::default(), counter: AtomicUsize::new(1), cancelled: AtomicUsize::new(0), seen: Mutex::default() });
        let _ = DRIVE.set(drive.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let drive = drive.clone();
                std::thread::spawn(move || serve(&drive, stream));
            }
        });
        base
    }

    fn serve(drive: &Drive, mut stream: TcpStream) {
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                return;
            }
            let mut parts = line.split_whitespace();
            let (Some(verb), Some(target)) = (parts.next(), parts.next()) else { return };
            let mut headers = HashMap::new();
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header).unwrap_or(0) <= 2 {
                    break;
                }
                if let Some((name, value)) = header.split_once(':') {
                    headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
                }
            }
            if headers.get("expect").is_some_and(|v| v.eq_ignore_ascii_case("100-continue")) {
                let _ = stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
            }
            let length = headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0usize);
            let mut body = vec![0u8; length];
            if reader.read_exact(&mut body).is_err() {
                return;
            }
            let answer = drive.answer(&Request { verb: verb.to_string(), target: target.to_string(), headers, body });
            let mut head = format!("HTTP/1.1 {} Said\r\nContent-Length: {}\r\n", answer.status, answer.body.len());
            for (name, value) in &answer.headers {
                head.push_str(&format!("{name}: {value}\r\n"));
            }
            head.push_str("\r\n");
            let sent = answer.cut.unwrap_or(answer.body.len());
            if stream.write_all(head.as_bytes()).is_err() || stream.write_all(&answer.body[..sent]).is_err() || answer.cut.is_some() {
                let _ = stream.shutdown(std::net::Shutdown::Both);
                return;
            }
        }
    }

    fn hex(text: &str) -> String {
        text.bytes().map(|b| format!("{b:02x}")).collect()
    }

    fn unhex(text: &str) -> Option<String> {
        let bytes: Option<Vec<u8>> = (0..text.len() / 2).map(|i| u8::from_str_radix(text.get(2 * i..2 * i + 2)?, 16).ok()).collect();
        String::from_utf8(bytes?).ok()
    }

    fn fields(text: &str) -> HashMap<String, String> {
        text.split('&').filter_map(|pair| pair.split_once('=')).map(|(name, value)| (dec(name), dec(value))).collect()
    }

    fn total(path: &Path) -> u64 {
        match std::fs::metadata(path) {
            Ok(md) if md.is_dir() => std::fs::read_dir(path).map(|all| all.flatten().map(|entry| total(&entry.path())).sum()).unwrap_or(0),
            Ok(md) => md.len(),
            Err(_) => 0,
        }
    }

    fn seconds(path: &Path) -> i64 {
        std::fs::metadata(path).and_then(|md| md.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64)
    }

    fn under(folder: &str, name: &str) -> String {
        if folder.is_empty() { name.to_string() } else { format!("{folder}/{name}") }
    }

    impl Drive {
        fn disk(&self, rel: &str) -> PathBuf {
            let mut path = self.root.clone();
            for part in rel.split('/').filter(|part| !part.is_empty()) {
                path.push(part);
            }
            path
        }

        fn describe(&self, rel: &str) -> Option<Value> {
            let path = self.disk(rel);
            let md = std::fs::metadata(&path).ok()?;
            let time = stamp(seconds(&path))?;
            let name = if rel.is_empty() { "root" } else { rel.rsplit('/').next()? };
            let mut item = json!({ "id": format!("i{}", hex(rel)), "name": name, "size": total(&path), "lastModifiedDateTime": "2000-01-01T00:00:00Z", "fileSystemInfo": { "lastModifiedDateTime": time } });
            if md.is_dir() {
                item["folder"] = json!({ "childCount": std::fs::read_dir(&path).map_or(0, |all| all.count()) });
            } else {
                item["file"] = json!({});
            }
            Some(item)
        }

        /// True the first time `name` is asked about.
        fn first_time(&self, name: &str) -> bool {
            let mut seen = self.seen.lock().unwrap();
            if seen.iter().any(|known| known == name) {
                return false;
            }
            seen.push(name.to_string());
            true
        }

        fn tokens(&self) -> Answer {
            let n = self.counter.fetch_add(1, Ordering::Relaxed);
            says(200, json!({ "token_type": "Bearer", "expires_in": 3600, "access_token": format!("access-{n}"), "refresh_token": format!("refresh-{n}") }))
        }

        fn answer(&self, r: &Request) -> Answer {
            let (path, query) = r.target.split_once('?').unwrap_or((&r.target, ""));
            let query = fields(query);
            let signed = r.headers.get("authorization");

            if path == "/common/oauth2/v2.0/authorize" {
                let ok = query.get("response_type").is_some_and(|v| v == "code") && query.get("code_challenge_method").is_some_and(|v| v == "S256") && query.get("scope").is_some_and(|v| v == SCOPE) && query.get("client_id").is_some_and(|v| app_id_ok(v));
                let (Some(back), Some(state), Some(challenge), true) = (query.get("redirect_uri"), query.get("state"), query.get("code_challenge"), ok) else { return refuses(400, "invalid_request") };
                self.challenges.lock().unwrap().push(challenge.clone());
                return Answer { status: 302, headers: vec![("Location".into(), format!("{back}/?code=good-code&state={}", enc(state)))], body: Vec::new(), cut: None };
            }
            if path == "/common/oauth2/v2.0/token" {
                let form = fields(&String::from_utf8_lossy(&r.body));
                let said = |name: &str| form.get(name).map(String::as_str).unwrap_or("");
                let ok = match said("grant_type") {
                    "authorization_code" => said("code") == "good-code" && self.challenges.lock().unwrap().contains(&fingerprint(said("code_verifier"))) && said("redirect_uri").starts_with("http://localhost:"),
                    "refresh_token" => said("refresh_token").starts_with("refresh-"),
                    _ => false,
                };
                // A public client sends no secret, and says who it is.
                if !ok || form.contains_key("client_secret") || !app_id_ok(said("client_id")) {
                    return says(400, json!({ "error": "invalid_grant", "error_description": "AADSTS70000: The sign-in has expired.\r\nTrace ID: 1234" }));
                }
                return self.tokens();
            }
            if let Some(id) = path.strip_prefix("/download/") {
                // The address is the permission: the sign-in must not be shown here.
                let (None, Some(rel)) = (signed, id.strip_prefix('i').and_then(unhex)) else { return refuses(400, "badRequest") };
                let Ok(all) = std::fs::read(self.disk(&rel)) else { return refuses(404, "itemNotFound") };
                return match r.headers.get("range").and_then(|v| v.strip_prefix("bytes=")?.strip_suffix('-')?.parse::<usize>().ok()) {
                    Some(from) if from <= all.len() => Answer { status: 206, headers: vec![("Content-Range".into(), format!("bytes {from}-{}/{}", all.len().saturating_sub(1), all.len()))], body: all[from..].to_vec(), cut: None },
                    Some(_) => refuses(416, "invalidRange"),
                    // A file called "breaks" stops half way, the first time.
                    None if rel.contains("breaks") && self.first_time(&rel) => Answer { status: 200, headers: Vec::new(), cut: Some(all.len() / 2), body: all },
                    None => Answer { status: 200, headers: Vec::new(), body: all, cut: None },
                };
            }
            if let Some(number) = path.strip_prefix("/upload/") {
                let (None, Ok(number)) = (signed, number.parse::<u64>()) else { return refuses(400, "badRequest") };
                let mut sessions = self.sessions.lock().unwrap();
                let Some(session) = sessions.get_mut(&number) else { return refuses(404, "itemNotFound") };
                match r.verb.as_str() {
                    "GET" => return says(200, json!({ "nextExpectedRanges": [format!("{}-", session.got.len())] })),
                    "DELETE" => {
                        sessions.remove(&number);
                        self.cancelled.fetch_add(1, Ordering::Relaxed);
                        return says(204, Value::Null);
                    }
                    "PUT" => {}
                    _ => return refuses(405, "badMethod"),
                }
                let range = r.headers.get("content-range").and_then(|v| {
                    let (span, all) = v.strip_prefix("bytes ")?.split_once('/')?;
                    let (from, to) = span.split_once('-')?;
                    Some((from.parse::<u64>().ok()?, to.parse::<u64>().ok()?, all.parse::<u64>().ok()?))
                });
                let Some((from, to, all)) = range else { return refuses(400, "invalidRange") };
                let last = to + 1 == all;
                if from != session.got.len() as u64 || to + 1 - from != r.body.len() as u64 || to >= all || (!last && r.body.len() % (320 * 1024) != 0) || r.body.len() > 60 * 1024 * 1024 {
                    return refuses(416, "invalidRange");
                }
                if session.hiccups > 0 && from > 0 {
                    session.hiccups -= 1;
                    return refuses(503, "serviceNotAvailable");
                }
                session.got.extend_from_slice(&r.body);
                if !last {
                    return says(202, json!({ "nextExpectedRanges": [format!("{}-", session.got.len())] }));
                }
                let session = sessions.remove(&number).unwrap();
                let made = std::fs::OpenOptions::new().write(true).create_new(true).open(self.disk(&session.rel)).and_then(|mut file| file.write_all(&session.got));
                return match made {
                    Ok(()) => says(201, self.describe(&session.rel).unwrap()),
                    Err(_) => refuses(409, "nameAlreadyExists"),
                };
            }

            let Some(rest) = path.strip_prefix("/v1.0/me/drive") else { return refuses(404, "notFound") };
            if !signed.is_some_and(|v| v.starts_with("Bearer access-")) {
                return refuses(401, "InvalidAuthenticationToken");
            }
            if rest.is_empty() {
                return says(200, json!({ "driveType": "personal", "owner": { "user": { "displayName": "Test Person" } } }));
            }
            // Which item is meant, and what of it.
            let (start, rest) = if let Some(rest) = rest.strip_prefix("/root") {
                (String::new(), rest)
            } else if let Some(rest) = rest.strip_prefix("/items/") {
                let end = rest.find([':', '/']).unwrap_or(rest.len());
                match dec(&rest[..end]).strip_prefix('i').and_then(unhex) {
                    Some(rel) => (rel, &rest[end..]),
                    None => return refuses(404, "itemNotFound"),
                }
            } else {
                return refuses(400, "invalidRequest");
            };
            let (rel, what) = match rest.strip_prefix(":/") {
                Some(inner) => {
                    let Some(end) = inner.rfind(':') else { return refuses(400, "invalidRequest") };
                    let below: Vec<String> = inner[..end].split('/').map(dec).collect();
                    (under(&start, &below.join("/")), &inner[end + 1..])
                }
                None => (start, rest),
            };
            let disk = self.disk(&rel);
            let body: Value = serde_json::from_slice(&r.body).unwrap_or(Value::Null);
            match (r.verb.as_str(), what) {
                ("GET", "") if rel.contains("busy") && self.first_time(&rel) => {
                    let mut answer = refuses(429, "activityLimitReached");
                    answer.headers.push(("Retry-After".into(), "1".into()));
                    answer
                }
                ("GET", "") => self.describe(&rel).map_or_else(|| refuses(404, "itemNotFound"), |item| says(200, item)),
                ("GET", "/children") => {
                    let Ok(all) = std::fs::read_dir(&disk) else { return refuses(404, "itemNotFound") };
                    let mut names: Vec<String> = all.flatten().map(|entry| entry.file_name().to_string_lossy().into_owned()).collect();
                    names.sort();
                    // Three to a page, to see the client turn pages.
                    let from: usize = query.get("$skiptoken").and_then(|v| v.parse().ok()).unwrap_or(0);
                    let page: Vec<Value> = names.iter().skip(from).take(3).filter_map(|name| self.describe(&under(&rel, name))).collect();
                    let mut answer = json!({ "value": page });
                    if from + 3 < names.len() {
                        answer["@odata.nextLink"] = json!(format!("{}{path}?$skiptoken={}", self.base, from + 3));
                    }
                    says(200, answer)
                }
                ("POST", "/children") => {
                    let (Some(name), true, Some("fail")) = (body["name"].as_str(), body.get("folder").is_some(), body["@microsoft.graph.conflictBehavior"].as_str()) else { return refuses(400, "invalidRequest") };
                    match std::fs::create_dir(disk.join(name)) {
                        Ok(()) => says(201, self.describe(&under(&rel, name)).unwrap()),
                        Err(_) => refuses(409, "nameAlreadyExists"),
                    }
                }
                ("GET", "/content") if disk.is_file() => Answer { status: 302, headers: vec![("Location".into(), format!("{}/download/i{}", self.base, hex(&rel)))], body: Vec::new(), cut: None },
                ("GET", "/content") => refuses(404, "itemNotFound"),
                ("PUT", "/content") => {
                    if query.get("@microsoft.graph.conflictBehavior").map(String::as_str) != Some("fail") {
                        return refuses(400, "invalidRequest");
                    }
                    match std::fs::OpenOptions::new().write(true).create_new(true).open(&disk).and_then(|mut file| file.write_all(&r.body)) {
                        Ok(()) => says(201, self.describe(&rel).unwrap()),
                        Err(_) => refuses(409, "nameAlreadyExists"),
                    }
                }
                ("POST", "/createUploadSession") => {
                    if body["item"]["@microsoft.graph.conflictBehavior"].as_str() != Some("fail") {
                        return refuses(400, "invalidRequest");
                    }
                    if disk.exists() {
                        return refuses(409, "nameAlreadyExists");
                    }
                    let number = self.counter.fetch_add(1, Ordering::Relaxed) as u64;
                    self.sessions.lock().unwrap().insert(number, Session { rel: rel.clone(), got: Vec::new(), hiccups: u32::from(rel.contains("hiccup")) });
                    says(200, json!({ "uploadUrl": format!("{}/upload/{number}", self.base), "expirationDateTime": "2099-01-01T00:00:00Z" }))
                }
                ("PATCH", "") => {
                    if !disk.exists() || rel.is_empty() {
                        return refuses(404, "itemNotFound");
                    }
                    if let Some(time) = body["fileSystemInfo"]["lastModifiedDateTime"].as_str().and_then(when) {
                        if let Ok(file) = std::fs::OpenOptions::new().write(true).open(&disk) {
                            let _ = file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(time as u64));
                        }
                    }
                    let folder = match body["parentReference"]["id"].as_str() {
                        Some(id) => match id.strip_prefix('i').and_then(unhex) {
                            Some(folder) => folder,
                            None => return refuses(404, "itemNotFound"),
                        },
                        None => rel.rsplit_once('/').map_or(String::new(), |(folder, _)| folder.to_string()),
                    };
                    let name = body["name"].as_str().unwrap_or_else(|| rel.rsplit('/').next().unwrap());
                    let new = under(&folder, name);
                    if new != rel && (self.disk(&new).exists() || std::fs::rename(&disk, self.disk(&new)).is_err()) {
                        return refuses(409, "nameAlreadyExists");
                    }
                    says(200, self.describe(&new).unwrap())
                }
                ("DELETE", "") => {
                    let gone = if disk.is_dir() { std::fs::remove_dir_all(&disk) } else { std::fs::remove_file(&disk) };
                    if gone.is_ok() && !rel.is_empty() { says(204, Value::Null) } else { refuses(404, "itemNotFound") }
                }
                _ => refuses(400, "invalidRequest"),
            }
        }
    }

    // -----------------------------------------------------------------------

    /// Makes sure somebody is signed in to the stand-in.
    fn signed_in() {
        drive();
        let mut tokens = TOKENS.lock().unwrap();
        if tokens.lasting.is_none() {
            *tokens = Tokens { access: None, lasting: Some("refresh-0".to_string()), looked: true };
        }
    }

    /// A folder of the stand-in's drive and one of this computer, both empty.
    fn places(name: &str) -> (PathBuf, PathBuf) {
        signed_in();
        let far = drive().root.join(name);
        let near = drive().root.parent().unwrap().join("here").join(name);
        std::fs::create_dir_all(&far).unwrap();
        std::fs::create_dir_all(&near).unwrap();
        (far, near)
    }

    fn work(job: Job) -> crate::remote::Outcome {
        crate::remote::run(job, &crate::ops::Progress::default(), &Context::default())
    }

    fn pattern(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i % 251) as u8 ^ (i / 7919) as u8).collect()
    }

    #[test]
    fn addresses() {
        let deep = path_of("/Documents/Tax 2025");
        assert!(is(&deep) && is(&root()) && !is(Path::new("onedrive")) && !is(Path::new("/home/me/onedrive:")));
        assert_eq!(locate(&deep).as_deref(), Some("/Documents/Tax 2025"));
        assert_eq!(locate(&root()).as_deref(), Some("/"));
        assert!(is_root(&root()) && !is_root(&deep));
        assert_eq!(show(&deep).as_deref(), Some("onedrive://Documents/Tax 2025"));
        assert_eq!(show(&root()).as_deref(), Some("onedrive://"));
        assert_eq!(deep.parent().unwrap(), path_of("/Documents"));
        // What is written can be typed back in, in any of these spellings.
        for text in ["onedrive://Documents/Tax 2025", " OneDrive:/Documents//Tax 2025/ ", "onedrive://Documents/x/../Tax 2025", "\"onedrive://Documents/./Tax 2025\""] {
            assert_eq!(typed(text).unwrap().unwrap(), deep, "{text}");
        }
        assert_eq!(typed("onedrive://").unwrap().unwrap(), root());
        assert_eq!(typed("onedrive:").unwrap().unwrap(), root());
        assert_eq!(typed("onedrive://../..").unwrap().unwrap(), root());
        assert!(typed("sftp://me@box/x").is_none() && typed("C:/onedrive").is_none() && typed("one").is_none());
        // The settings file keeps the address as it is written.
        assert_eq!(PathBuf::from(show(&root()).unwrap()), root());
        assert_eq!(PathBuf::from(show(&deep).unwrap()), deep);
        // The shared code sees it as a place that is not this computer's.
        assert!(crate::remote::is_remote(&deep) && crate::remote::same_place(&deep, &root()));
        assert!(!crate::remote::same_place(&deep, Path::new("sftp://me@box/x")) && !crate::remote::same_place(&deep, Path::new("/tmp")));
        assert_eq!(crate::remote::show(&deep).as_deref(), Some("onedrive://Documents/Tax 2025"));
        assert!(matches!(crate::remote::typed("onedrive://a"), Some(Ok(crate::remote::Typed::Folder(path))) if path == path_of("/a")));

        assert_eq!(enc("Ryan's Files #1 100%.txt"), "Ryan%27s%20Files%20%231%20100%25.txt");
        assert_eq!(dec("Ryan%27s%20Files+%231%20100%25.txt"), "Ryan's Files #1 100%.txt");
        assert_eq!(dec("50%"), "50%");
        assert_eq!(split("/a/b").unwrap(), ("/a", "b"));
        assert_eq!(split("/a").unwrap(), ("/", "a"));
        assert!(split("/").is_err());
        assert!(at("/", "/children").ends_with("/me/drive/root/children"));
        assert!(at("/a b/c#d", "/content").ends_with("/me/drive/root:/a%20b/c%23d:/content"));
        assert!(by_id("A1B2C3!s9f8e").ends_with("/me/drive/items/A1B2C3!s9f8e"));
        assert!(by_id("a/b?c:d#e f%").ends_with("/me/drive/items/a%2Fb%3Fc%3Ad%23e%20f%25"));
    }

    #[test]
    fn application_ids_and_addresses_that_may_be_talked_to() {
        assert!(app_id_ok("1a2b3c4d-0000-0000-0000-123456789ABC"));
        for bad in ["", "1a2b3c4d", "1a2b3c4d-0000-0000-0000-123456789abz", "1a2b3c4d-0000-0000-0000-123456789abc-", "1a2b3c4d00000000000000123456789abc"] {
            assert!(!app_id_ok(bad), "{bad}");
        }
        assert!(own_computer("http://127.0.0.1:8080") && own_computer("http://localhost:1/x") && own_computer("http://127.0.0.1"));
        for other in ["https://127.0.0.1:1", "http://127.0.0.1.example.com", "http://example.com/127.0.0.1", "http://localhost.example.com:80", "http://user@example.com:127", "http://127.0.0.1@example.com/", "http://localhost:80@example.com/"] {
            assert!(!own_computer(other), "{other}");
        }
        drive();
        assert!(check_address("https://graph.microsoft.com/v1.0/me").is_ok());
        assert!(check_address("http://graph.microsoft.com/v1.0/me").is_err());
        assert!(check_address("file:///etc/passwd").is_err());
        // The sign-in is only ever shown to the service itself.
        signed_in();
        assert!(asked(Verb::Get, "https://example.com/v1.0/me/drive", "", &[]).is_err());
    }

    #[test]
    fn times() {
        assert_eq!(when("2017-07-21T17:32:28Z"), Some(1_500_658_348));
        assert_eq!(when("2017-07-21T17:32:28.123Z"), Some(1_500_658_348));
        assert_eq!(when("2017-07-21T19:32:28+02:00"), Some(1_500_658_348));
        assert_eq!(when("yesterday"), None);
        assert_eq!(stamp(1_500_658_348).as_deref(), Some("2017-07-21T17:32:28Z"));
    }

    #[test]
    fn lists_a_folder_page_by_page() {
        let (far, _) = places("listing");
        for n in 1..=7 {
            std::fs::write(far.join(format!("file {n}.txt")), vec![b'x'; n * 10]).unwrap();
        }
        std::fs::create_dir(far.join("Pictures")).unwrap();
        std::fs::write(far.join("Pictures").join("a.jpg"), [0u8; 500]).unwrap();
        let old = std::fs::OpenOptions::new().write(true).open(far.join("file 3.txt")).unwrap();
        old.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000)).unwrap();
        drop(old);

        let (mut entries, mut pages) = (Vec::new(), 0);
        list("/listing", &AtomicBool::new(false), &mut |batch| {
            pages += 1;
            entries.extend(batch);
        })
        .unwrap();
        assert_eq!(pages, 3, "eight items, three to a page");
        let names: Vec<&str> = entries.iter().map(|e| &*e.name).collect();
        assert_eq!(names, ["Pictures", "file 1.txt", "file 2.txt", "file 3.txt", "file 4.txt", "file 5.txt", "file 6.txt", "file 7.txt"]);
        assert!(entries[0].is_dir() && entries[0].size == 0 && !entries[1].is_dir());
        assert_eq!(entries[3].size, 30);
        assert_eq!(entries[3].modified, 1_000_000_000);
        // Asked about by itself, a folder says how much it holds.
        let folder = item("/listing/Pictures").unwrap();
        assert!(folder.dir && folder.size == 500);
        assert_eq!(item("/listing/nothing").err().map(|e| e.kind()), Some(io::ErrorKind::NotFound));
        assert_eq!(list("/listing/nothing", &AtomicBool::new(false), &mut |_| {}).unwrap_err().kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn copies_there_and_back_without_overwriting() {
        let (far, near) = places("copying");
        let stuff = near.join("Stuff");
        std::fs::create_dir_all(stuff.join("Deeper #1")).unwrap();
        // More than two pieces, so the sending is really cut up; and an odd tail.
        let big = pattern(2 * PIECE + 12_345);
        std::fs::write(stuff.join("big.bin"), &big).unwrap();
        std::fs::write(stuff.join("empty.txt"), b"").unwrap();
        std::fs::write(stuff.join("Deeper #1").join("50% off & more.txt"), b"hello").unwrap();
        let dated = std::fs::OpenOptions::new().write(true).open(stuff.join("big.bin")).unwrap();
        dated.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(981_173_106)).unwrap();
        drop(dated);

        let there = path_of("/copying");
        let out = work(Job::Copy { sources: vec![stuff.clone()], dest: there.clone(), moving: false });
        assert!(out.errors.is_empty(), "{:?}", out.errors);
        assert_eq!(out.created, ["Stuff"]);
        assert_eq!(std::fs::read(far.join("Stuff").join("big.bin")).unwrap(), big);
        assert_eq!(seconds(&far.join("Stuff").join("big.bin")), 981_173_106, "the time it was last changed goes along");
        assert_eq!(std::fs::read(far.join("Stuff").join("empty.txt")).unwrap(), b"");
        assert_eq!(std::fs::read(far.join("Stuff").join("Deeper #1").join("50% off & more.txt")).unwrap(), b"hello");

        // The same again lands beside the first, never on top of it.
        std::fs::write(stuff.join("empty.txt"), b"changed").unwrap();
        std::fs::write(far.join("empty.txt"), b"was here first").unwrap();
        let out = work(Job::Copy { sources: vec![stuff.clone(), stuff.join("empty.txt")], dest: there.clone(), moving: false });
        assert!(out.errors.is_empty(), "{:?}", out.errors);
        assert_eq!(out.created, ["Stuff (2)", "empty (2).txt"]);
        assert_eq!(std::fs::read(far.join("Stuff").join("empty.txt")).unwrap(), b"");
        assert_eq!(std::fs::read(far.join("Stuff (2)").join("empty.txt")).unwrap(), b"changed");
        assert_eq!(std::fs::read(far.join("empty.txt")).unwrap(), b"was here first");
        assert_eq!(std::fs::read(far.join("empty (2).txt")).unwrap(), b"changed");
        assert_eq!(upload("/copying/empty.txt", 5).err().map(|e| e.kind()), Some(io::ErrorKind::AlreadyExists));
        assert_eq!(upload("/copying/Stuff/empty.txt", 0).and_then(|file| file.finish(None)).unwrap_err().kind(), io::ErrorKind::AlreadyExists);

        // And back to this computer.
        let back = near.join("back");
        std::fs::create_dir(&back).unwrap();
        let out = work(Job::Copy { sources: vec![there.join("Stuff"), there.join("empty (2).txt")], dest: back.clone(), moving: false });
        assert!(out.errors.is_empty(), "{:?}", out.errors);
        assert_eq!(out.created, ["Stuff", "empty (2).txt"]);
        assert_eq!(std::fs::read(back.join("Stuff").join("big.bin")).unwrap(), big);
        assert_eq!(seconds(&back.join("Stuff").join("big.bin")), 981_173_106);
        assert_eq!(std::fs::read(back.join("Stuff").join("Deeper #1").join("50% off & more.txt")).unwrap(), b"hello");
        assert_eq!(std::fs::read(back.join("empty (2).txt")).unwrap(), b"changed");

        // Within OneDrive a copy passes through this computer, and works.
        std::fs::create_dir(far.join("Elsewhere")).unwrap();
        let out = work(Job::Copy { sources: vec![there.join("Stuff").join("Deeper #1")], dest: there.join("Elsewhere"), moving: false });
        assert!(out.errors.is_empty(), "{:?}", out.errors);
        assert_eq!(std::fs::read(far.join("Elsewhere").join("Deeper #1").join("50% off & more.txt")).unwrap(), b"hello");
        // A folder does not go into itself.
        let out = work(Job::Copy { sources: vec![there.join("Stuff")], dest: there.join("Stuff").join("Deeper #1"), moving: false });
        assert_eq!(out.failures, 1, "{:?}", out.errors);
    }

    #[test]
    fn renames_moves_and_deletes() {
        let (far, _) = places("changing");
        let there = path_of("/changing");
        std::fs::create_dir_all(far.join("Old").join("Inside")).unwrap();
        std::fs::write(far.join("Old").join("Inside").join("note.txt"), b"note").unwrap();
        std::fs::write(far.join("report.txt"), b"report").unwrap();
        std::fs::write(far.join("taken.txt"), b"taken").unwrap();

        let out = work(Job::NewFolder { path: there.join("New") });
        assert!(out.errors.is_empty() && far.join("New").is_dir(), "{:?}", out.errors);
        let out = work(Job::NewFolder { path: there.join("New") });
        assert_eq!(out.failures, 1, "a second folder of the same name is refused");

        let out = work(Job::Rename { from: there.join("report.txt"), to: there.join("final report.txt") });
        assert!(out.errors.is_empty(), "{:?}", out.errors);
        assert_eq!(std::fs::read(far.join("final report.txt")).unwrap(), b"report");
        assert!(!far.join("report.txt").exists());
        let out = work(Job::Rename { from: there.join("final report.txt"), to: there.join("taken.txt") });
        assert_eq!(out.failures, 1);
        assert_eq!(std::fs::read(far.join("taken.txt")).unwrap(), b"taken", "a rename never replaces");
        let out = work(Job::Rename { from: there.join("final report.txt"), to: std::env::temp_dir().join("x") });
        assert_eq!(out.failures, 1);

        // Moving is a rename on the service: nothing is fetched or sent.
        let out = work(Job::Copy { sources: vec![there.join("Old"), there.join("taken.txt")], dest: there.join("New"), moving: true });
        assert!(out.errors.is_empty(), "{:?}", out.errors);
        assert_eq!(out.created, ["Old", "taken.txt"]);
        assert!(!far.join("Old").exists() && !far.join("taken.txt").exists());
        assert_eq!(std::fs::read(far.join("New").join("Old").join("Inside").join("note.txt")).unwrap(), b"note");
        // Where the name is taken it gets a number.
        std::fs::write(far.join("taken.txt"), b"another").unwrap();
        let out = work(Job::Copy { sources: vec![there.join("taken.txt")], dest: there.join("New"), moving: true });
        assert_eq!(out.created, ["taken (2).txt"], "{:?}", out.errors);
        assert_eq!(std::fs::read(far.join("New").join("taken.txt")).unwrap(), b"taken");
        let out = work(Job::Copy { sources: vec![there.join("New")], dest: there.join("New").join("Old"), moving: true });
        assert_eq!(out.failures, 1, "a folder does not move into itself");

        // A folder is deleted in one step, with what is in it.
        let out = work(Job::Delete { paths: vec![there.join("New").join("Old"), there.join("final report.txt")] });
        assert!(out.errors.is_empty(), "{:?}", out.errors);
        assert!(!far.join("New").join("Old").exists() && !far.join("final report.txt").exists() && far.join("New").join("taken.txt").exists());
        let out = work(Job::Delete { paths: vec![there.join("nothing here")] });
        assert_eq!(out.failures, 1);
        assert!(delete("/").is_err() && rename("/", "/x").is_err(), "the top itself is left alone");
    }

    #[test]
    fn carries_on_after_trouble_on_the_way() {
        let (far, near) = places("trouble");
        // A download that breaks off half way is picked up where it stopped.
        let content = pattern(700_000);
        std::fs::write(far.join("breaks.bin"), &content).unwrap();
        let out = work(Job::Copy { sources: vec![path_of("/trouble/breaks.bin")], dest: near.clone(), moving: false });
        assert!(out.errors.is_empty(), "{:?}", out.errors);
        assert_eq!(std::fs::read(near.join("breaks.bin")).unwrap(), content);

        // A piece the service did not take is sent again, once it is clear
        // where the service stands.
        let content = pattern(PIECE + PIECE / 2);
        std::fs::write(near.join("hiccup.bin"), &content).unwrap();
        let out = work(Job::Copy { sources: vec![near.join("hiccup.bin")], dest: path_of("/trouble"), moving: false });
        assert!(out.errors.is_empty(), "{:?}", out.errors);
        assert_eq!(std::fs::read(far.join("hiccup.bin")).unwrap(), content);

        // A busy service is waited for.
        std::fs::write(far.join("busy.txt"), b"patience").unwrap();
        assert_eq!(item("/trouble/busy.txt").unwrap().size, 8);

        // A token the service no longer takes is renewed without a word.
        TOKENS.lock().unwrap().access = Some(("stale".to_string(), Instant::now() + Duration::from_secs(600)));
        assert!(item("/trouble").unwrap().dir);
    }

    #[test]
    fn giving_up_leaves_nothing_behind() {
        let (far, _) = places("given up");
        let before = drive().cancelled.load(Ordering::Relaxed);
        let mut file = upload("/given up/half.bin", 3 * PIECE as u64).unwrap();
        file.write(&pattern(PIECE + 10)).unwrap();
        drop(file);
        assert!(drive().cancelled.load(Ordering::Relaxed) > before, "the service is told");
        assert!(!far.join("half.bin").exists());
        // More or less than was announced is not passed off as the file.
        let mut file = upload("/given up/grew.bin", 10).unwrap();
        assert!(file.write(&[0u8; 11]).is_err());
        let mut file = upload("/given up/shrank.bin", 10).unwrap();
        file.write(&[0u8; 9]).unwrap();
        assert!(file.finish(None).is_err());
        assert!(!far.join("grew.bin").exists() && !far.join("shrank.bin").exists());
    }

    #[test]
    fn signs_in_through_the_browser() {
        signed_in();
        // The part of the browser: go where told, follow the way back.
        let browser = |url: &str| {
            let url = url.to_string();
            std::thread::spawn(move || {
                let agent: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).max_redirects(4).build().into();
                let mut page = agent.get(&url).call().unwrap();
                assert!(page.body_mut().read_to_string().unwrap().contains("signed in to OneDrive"));
            });
            Ok(())
        };
        assert_eq!(signing_in(&AtomicBool::new(false), &browser).unwrap(), "Test Person");
        assert!(TOKENS.lock().unwrap().lasting.as_deref().is_some_and(|kept| kept.starts_with("refresh-")));
        // Given up before the browser answers.
        let nobody = |_: &str| Ok(());
        assert!(signing_in(&AtomicBool::new(true), &nobody).unwrap_err().to_string().contains("cancelled"));
        // A sign-in that has run out is said so, in one line.
        match redeem(&[("client_id", "00000000-0000-0000-0000-000000000000"), ("grant_type", "refresh_token"), ("refresh_token", "gone")]) {
            Err(Denied::Refused(why)) => assert_eq!(why, "AADSTS70000: The sign-in has expired."),
            _ => panic!("a used-up sign-in must be refused"),
        }
    }

    #[test]
    fn hears_what_the_browser_brings_back() {
        let door = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut browser = TcpStream::connect(door.local_addr().unwrap()).unwrap();
        browser.write_all(b"GET /?error=access_denied&error_description=The+user+said+%22no%22&state=abc%2D1 HTTP/1.1\r\nHost: localhost\r\nAccept: */*\r\n\r\n").unwrap();
        let (mut stream, said) = hear(door.accept().unwrap().0).unwrap();
        assert_eq!(said["error"], "access_denied");
        assert_eq!(said["error_description"], "The user said \"no\"");
        assert_eq!(said["state"], "abc-1");
        page(&mut stream, "200 OK", "Not signed in", "Try again.").unwrap();
        drop(stream);
        let mut answer = String::new();
        browser.read_to_string(&mut answer).unwrap();
        assert!(answer.starts_with("HTTP/1.1 200 OK\r\n") && answer.ends_with("</html>") && answer.contains("Try again."));
        // The one-time secret and its fingerprint, as RFC 7636 gives them.
        assert_eq!(fingerprint("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
        assert!(random(48).unwrap().len() == 64 && random(48).unwrap() != random(48).unwrap());
    }

    #[test]
    fn the_saved_sign_in_is_for_its_owner_only() {
        let (_, near) = places("kept");
        let file = near.join("deeper").join("onedrive.key");
        let secret = "M.C123_BAY.0.U.-not-a-real-sign-in";
        store::put(&file, "an older one, which is replaced").unwrap();
        store::put(&file, secret).unwrap();
        assert_eq!(store::get(&file).as_deref(), Some(secret));
        let raw = std::fs::read(&file).unwrap();
        #[cfg(windows)]
        assert!(!raw.windows(secret.len()).any(|part| part == secret.as_bytes()), "not readable as it lies there");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600, "nobody else may read it");
            assert_eq!(raw, secret.as_bytes());
        }
        assert_eq!(store::get(&near.join("nothing")), None);
    }

    #[cfg(windows)]
    #[test]
    fn windows_locks_the_saved_sign_in() {
        let secret = "M.C123_BAY.0.U.-not-a-real-sign-in";
        let sealed = store::locked::seal(secret.as_bytes()).unwrap();
        assert!(sealed.len() > secret.len() && !sealed.windows(secret.len()).any(|part| part == secret.as_bytes()));
        assert_eq!(store::locked::undo(&sealed).unwrap(), secret.as_bytes());
        assert!(store::locked::undo(b"not sealed at all").is_none());
    }
}
