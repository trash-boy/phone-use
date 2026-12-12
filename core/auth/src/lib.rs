//! Native, framework-neutral console authentication (docs/task-control.md 7.5, 7.6).
//!
//! `TokenStore::new` takes an explicit file path for gateway tokens; `TokenStore::viewer` preserves the
//! viewer migration and data-directory conventions described below. Gateway route grants are server policy.
//!
//! Every HTTP request needs it, from this machine too: a reverse proxy or tunnel on this machine (frp, nginx,
//! cloudflared, `tailscale serve`) makes every visitor's connection come from `127.0.0.1`, so the page can't tell
//! the user at their own browser from someone on the internet. The Unix socket (the CLI, `phone-use mcp` over
//! stdio, `task run`) isn't HTTP and doesn't need it.
//!
//! Tokens have a name and a role ([`Role`]). In the viewer, `operate` may do everything, `view` may only look (the picture, the
//! device's state, tasks and their events). They are kept in `<data dir>/viewer-tokens.json` (0600); the first one,
//! `owner`, is made on the first start (from the single `viewer-token` of earlier versions, if there is one).
//! `phone-use viewer token …` shows, adds, replaces and removes them; the viewer reads the file again when it
//! changes, so that takes effect at once. Who did what goes into a task's log by the token's name.
//!
//! A browser logs in once (the login page, or the link with `?token=`) and gets a session cookie: `HttpOnly`,
//! `SameSite=Strict`, `Secure` over HTTPS, 30 days. Its value is an HMAC of the token, so it shows nothing of the token
//! and ends when the token is replaced or removed. Programs send `Authorization: Bearer <token>`.
//!
//! Wrong tokens are counted for the whole page, not per address (behind a proxy every address is `127.0.0.1`): after
//! [`MAX_FAILURES`] in a minute, a wrong one is answered with 429 until the minute is over. A right token always gets
//! in: a token is 256 random bits, so nobody guesses one, and refusing right tokens too would let anyone who can reach
//! the page lock out every program (`mcp --url`, remote tasks) by sending wrong ones.

use std::collections::VecDeque;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;

/// Under the data directory: the tokens
pub const TOKENS_FILE: &str = "viewer-tokens.json";
/// Under the data directory: the single token of earlier versions, which becomes [`OWNER`]
const OLD_TOKEN_FILE: &str = "viewer-token";
/// The first token's name
pub const OWNER: &str = "owner";
/// Wrong tokens in [`WINDOW`] before wrong ones are answered with 429 until it is over
const MAX_FAILURES: usize = 20;
const WINDOW: Duration = Duration::from_secs(60);
/// How long a browser stays logged in
const SESSION_DAYS: u64 = 30;

/// What a token may do
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Device operation authority. Each server maps it to its route classes; viewer permits all actions.
    Operate,
    /// Administrative authority (gateway bootstrap and named administrators).
    Owner,
    /// Only look: the picture, the device's state, tasks and their events
    View,
}

impl Role {
    pub fn name(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Operate => "operate",
            Self::View => "view",
        }
    }
}

/// A token in [`TOKENS_FILE`]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    pub role: Role,
    pub token: String,
    /// Unix seconds
    #[serde(default)]
    pub created: u64,
}

/// A native token file. The caller chooses its full path; no global configuration is read.
#[derive(Clone)]
pub struct TokenStore {
    file: PathBuf,
    viewer: bool,
}
impl TokenStore {
    /// Named gateway tokens start empty; the bootstrap owner stays outside the file.
    pub fn new(file: impl Into<PathBuf>) -> Self {
        Self { file: file.into(), viewer: false }
    }
    /// Preserve the viewer's filename, legacy migration and first-start owner.
    pub fn viewer(data_dir: &Path) -> Self {
        Self { file: tokens_file(data_dir), viewer: true }
    }
    pub fn path(&self) -> &Path {
        &self.file
    }
    pub fn load(&self) -> anyhow::Result<Vec<Entry>> {
        load(self)
    }
    pub fn add(&self, name: &str, role: Role) -> anyhow::Result<Entry> {
        add(self, name, role)
    }
    pub fn get(&self, name: &str) -> anyhow::Result<Entry> {
        get(self, name)
    }
    pub fn renew(&self, name: &str) -> anyhow::Result<Entry> {
        renew(self, name)
    }
    pub fn remove(&self, name: &str) -> anyhow::Result<()> {
        remove(self, name)
    }
}
pub fn tokens_file(data_dir: &Path) -> PathBuf {
    data_dir.join(TOKENS_FILE)
}

/// Runs `f` holding the lock beside the tokens file: commands changing tokens at once (and the first start making
/// them) read and write one after the other instead of one losing the other's change
fn locked<T>(store: &TokenStore, f: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<T> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::create_dir_all(store.file.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")))?;
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(store.file.clone().with_extension("lock"))?;
    while unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
        let e = io::Error::last_os_error();
        // a signal while waiting: wait again
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e.into());
        }
    }
    f()
}

/// The tokens; the first start makes [`OWNER`] (from the earlier single token if there is one)
fn load(store: &TokenStore) -> anyhow::Result<Vec<Entry>> {
    if let Some(v) = read(store)? {
        return Ok(v);
    }
    locked(store, || load_unlocked(store))
}

/// [`load`] with the lock held
fn load_unlocked(store: &TokenStore) -> anyhow::Result<Vec<Entry>> {
    if let Some(v) = read(store)? {
        return Ok(v);
    }
    if !store.viewer {
        return Ok(Vec::new());
    }
    let old = store.file.with_file_name(OLD_TOKEN_FILE);
    let token = match std::fs::read_to_string(&old) {
        Ok(t) if valid_token(t.trim()) => t.trim().to_owned(),
        _ => new_token()?,
    };
    let v = vec![Entry { name: OWNER.into(), role: Role::Operate, token, created: now() }];
    save(store, &v)?;
    let _ = std::fs::remove_file(old);
    Ok(v)
}

/// The tokens as they are on disk; `None` when there is no file yet
/// The tokens and the stamp of the very file they were read from (one open file: a save in between can't give one
/// file's tokens with another's stamp, which would keep the newer tokens from being read)
fn read_stamped(store: &TokenStore) -> anyhow::Result<Option<(Vec<Entry>, Option<Stamp>)>> {
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;
    let file = store.file.clone();
    let mut f = match std::fs::File::open(&file) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(anyhow::Error::new(e).context(file.display().to_string())),
    };
    let m = f.metadata()?;
    let stamp = m.modified().ok().map(|modified| Stamp { modified, len: m.len(), ino: m.ino() });
    let mut b = Vec::new();
    f.read_to_end(&mut b)?;
    let v: Vec<Entry> = serde_json::from_slice(&b).with_context(|| file.display().to_string())?;
    Ok(Some((v.into_iter().filter(|e| valid_token(&e.token)).collect(), stamp)))
}

fn read(store: &TokenStore) -> anyhow::Result<Option<Vec<Entry>>> {
    let file = store.file.clone();
    match std::fs::read(&file) {
        Ok(b) => {
            let v: Vec<Entry> = serde_json::from_slice(&b).with_context(|| file.display().to_string())?;
            Ok(Some(v.into_iter().filter(|e| valid_token(&e.token)).collect()))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(anyhow::Error::new(e).context(file.display().to_string())),
    }
}

fn save(store: &TokenStore, v: &[Entry]) -> anyhow::Result<()> {
    let mut json = serde_json::to_vec_pretty(v)?;
    json.push(b'\n');
    write_private(&store.file.clone(), &json)?;
    Ok(())
}

/// A name the CLI and the task log can show: letters, digits, `-`, `_`, `.`, at most 40
pub fn valid_name(name: &str) -> bool {
    (1..=40).contains(&name.chars().count()) && name.chars().all(|c| c.is_alphanumeric() || "-_.".contains(c))
}

/// A new token named `name`
fn add(store: &TokenStore, name: &str, role: Role) -> anyhow::Result<Entry> {
    if !valid_name(name) {
        bail!(phone_use_l10n::trf!(
            "名字只能用字母、数字和 - _ .，最多 40 个字：{name}",
            "A name takes letters, digits and - _ . only, 40 at most: {name}"
        ));
    }
    locked(store, || add_unlocked(store, name, role))
}

fn add_unlocked(store: &TokenStore, name: &str, role: Role) -> anyhow::Result<Entry> {
    let mut v = load_unlocked(store)?;
    if !store.viewer && v.iter().any(|e| e.name == name) {
        bail!("There is already a token named {name}; to replace it: phone-use-gateway token show {name} --new");
    }
    if v.iter().any(|e| e.name == name) {
        bail!(phone_use_l10n::trf!(
            "已经有叫 {name} 的令牌了；要换新的用 viewer token show {name} --new",
            "There is already a token named {name}; to replace it: viewer token show {name} --new"
        ));
    }
    let e = Entry { name: name.into(), role, token: new_token()?, created: now() };
    v.push(e.clone());
    save(store, &v)?;
    Ok(e)
}

/// The token named `name`
fn get(store: &TokenStore, name: &str) -> anyhow::Result<Entry> {
    load(store)?.into_iter().find(|e| e.name == name).ok_or_else(|| missing_token(store, name))
}
fn missing_token(store: &TokenStore, name: &str) -> anyhow::Error {
    if store.viewer {
        no_such(name)
    } else {
        anyhow::anyhow!("No token named {name} (phone-use-gateway token list shows them)")
    }
}

/// A new token in place of `name`'s; its browsers have to log in again
fn renew(store: &TokenStore, name: &str) -> anyhow::Result<Entry> {
    locked(store, || renew_unlocked(store, name))
}

fn renew_unlocked(store: &TokenStore, name: &str) -> anyhow::Result<Entry> {
    let mut v = load_unlocked(store)?;
    let e = v.iter_mut().find(|e| e.name == name).ok_or_else(|| missing_token(store, name))?;
    e.token = new_token()?;
    e.created = now();
    let e = e.clone();
    save(store, &v)?;
    Ok(e)
}

/// Removes `name`; the last token that may operate stays (nobody could act otherwise)
fn remove(store: &TokenStore, name: &str) -> anyhow::Result<()> {
    locked(store, || remove_unlocked(store, name))
}

fn remove_unlocked(store: &TokenStore, name: &str) -> anyhow::Result<()> {
    let mut v = load_unlocked(store)?;
    let Some(i) = v.iter().position(|e| e.name == name) else { return Err(missing_token(store, name)) };
    if store.viewer && v[i].role != Role::View && v.iter().filter(|e| e.role != Role::View).count() == 1 {
        bail!(phone_use_l10n::trf!(
            "{name} 是最后一个能操作的令牌，不能删；要换掉它用 viewer token show {name} --new",
            "{name} is the last token that may operate, so it stays; to replace it: viewer token show {name} --new"
        ));
    }
    v.remove(i);
    save(store, &v)
}

fn no_such(name: &str) -> anyhow::Error {
    anyhow::anyhow!(phone_use_l10n::trf!(
        "没有叫 {name} 的令牌（viewer token list 列出所有令牌）",
        "No token named {name} (viewer token list shows them)"
    ))
}

fn valid_token(t: &str) -> bool {
    t.len() >= 32 && t.bytes().all(|b| b.is_ascii_alphanumeric())
}

pub fn new_token() -> io::Result<String> {
    use ring::rand::SecureRandom;
    let mut b = [0u8; 32];
    ring::rand::SystemRandom::new().fill(&mut b).map_err(|_| io::Error::other("no random numbers"))?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

fn now() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Only this user may read it; written whole or not at all
fn write_private(file: &Path, data: &[u8]) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    if let Some(dir) = file.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    // a name of its own: two commands changing tokens at once must not write into the same temporary file
    let tmp = file.with_extension(format!("{}.{}.tmp", std::process::id(), &new_token()?[..8]));
    let written = (|| {
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        f.write_all(data)?;
        f.sync_all()?;
        std::fs::rename(&tmp, file)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// Who a request is logged in as
#[derive(Debug, Clone)]
pub struct Who {
    pub name: String,
    pub role: Role,
    /// With `Authorization: Bearer` (a program), not a session cookie (a browser): no `Origin` needed, since a web
    /// page can't make a browser send it
    pub bearer: bool,
    /// The token's session value: tells whether this very token is still there ([`Auth::knows`])
    session: String,
}

impl PartialEq for Who {
    fn eq(&self, other: &Self) -> bool {
        (&self.name, self.role, self.bearer) == (&other.name, other.role, other.bearer)
    }
}

impl Eq for Who {}

/// What a request shows of the login
#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    /// A valid session cookie or `Authorization: Bearer` token
    Ok(Who),
    /// Nothing (or only a stale cookie): log in
    Missing,
    /// A wrong token
    Wrong,
    /// Too many wrong tokens just now (valid credentials are still accepted)
    Limited,
}

/// Which viewer a session is for (docs/dev/multi-instance-plan.md 4.7): every instance's viewer takes the same
/// tokens, but a browser's session is bound to the instance (by its id: a name can be used again) and the port
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    pub instance: String,
    pub id: String,
    pub port: u16,
}

impl Scope {
    /// The default instance's viewer on `port`
    pub fn default_instance(port: u16) -> Self {
        Self { instance: "default".into(), id: "default".into(), port }
    }

    fn is_default(&self) -> bool {
        self.instance == "default"
    }
}

/// A token as the viewer checks it
struct Known {
    name: String,
    role: Role,
    token: String,
    /// The session cookie's value: HMAC-SHA256, under the token, of a text naming the viewer ([`Scope`])
    session: String,
    /// The value of before (the same text for every viewer), still taken by the default instance's viewer, where
    /// browsers logged in before
    v1: Option<String>,
}

impl Known {
    fn of(e: Entry, scope: &Scope) -> Self {
        let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, e.token.as_bytes());
        let hex = |text: &[u8]| ring::hmac::sign(&key, text).as_ref().iter().map(|x| format!("{x:02x}")).collect();
        let v2 = format!("phone-use viewer session v2 instance={} id={} port={}", scope.instance, scope.id, scope.port);
        let session = hex(v2.as_bytes());
        let v1 = scope.is_default().then(|| hex(b"phone-use viewer session v1"));
        Self { name: e.name, role: e.role, token: e.token, session, v1 }
    }

    /// Whether `session` is this token's, for this viewer
    fn has(&self, session: &str) -> bool {
        same(session, &self.session) || self.v1.as_deref().is_some_and(|v| same(session, v))
    }

    fn who(&self, bearer: bool) -> Who {
        Who { name: self.name.clone(), role: self.role, bearer, session: self.session.clone() }
    }
}

/// The tokens, read again when the file changes (`viewer token …` while the viewer runs)
struct Tokens {
    known: Vec<Known>,
    modified: Option<Stamp>,
}

/// What tells that the tokens file changed: its time alone misses a change within the same second on file systems
/// that keep whole seconds (a token removed right after another change would stay valid). Each save is a new file
/// renamed into place, so its inode changes every time
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    modified: SystemTime,
    len: u64,
    ino: u64,
}

fn stamp(store: &TokenStore) -> Option<Stamp> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(&store.file).ok()?;
    Some(Stamp { modified: m.modified().ok()?, len: m.len(), ino: m.ino() })
}

pub struct Auth {
    /// `None`: fixed tokens (tests)
    store: Option<TokenStore>,
    bootstrap: Vec<Entry>,
    scope: Scope,
    tokens: Mutex<Tokens>,
    /// One per port: cookies aren't separated by port, and another viewer on this machine has other tokens
    cookie: String,
    failures: Mutex<VecDeque<Instant>>,
}

impl Auth {
    /// `<instance> <id>`: whose viewer this is, for the login page's header
    pub fn instance_header(&self) -> String {
        format!("{} {}", self.scope.instance, self.scope.id)
    }

    /// The tokens in `data_dir` ([`load`]), for the default instance's viewer on `port`
    pub fn load(data_dir: &Path, port: u16) -> anyhow::Result<Self> {
        Self::load_for(data_dir, Scope::default_instance(port))
    }

    /// The tokens in `data_dir` ([`load`]), for the viewer `scope` says
    pub fn load_for(data_dir: &Path, scope: Scope) -> anyhow::Result<Self> {
        Self::from_store(Some(TokenStore::viewer(data_dir)), Vec::new(), scope)
    }

    /// Reloadable named tokens plus immutable bootstrap credentials, scoped to this server.
    pub fn from_store(store: Option<TokenStore>, bootstrap: Vec<Entry>, scope: Scope) -> anyhow::Result<Self> {
        let (mut entries, modified) = match &store {
            Some(s) => {
                let initial = s.load()?;
                // Read tokens and metadata from one open file: a concurrent rename cannot hide a revocation.
                read_stamped(s)?.unwrap_or((initial, None))
            }
            None => (Vec::new(), None),
        };
        entries.extend(bootstrap.clone());
        let known = entries.into_iter().map(|e| Known::of(e, &scope)).collect();
        let mut auth = Self::with(store, Tokens { known, modified }, scope);
        auth.bootstrap = bootstrap;
        Ok(auth)
    }

    /// These tokens and no file
    pub fn fixed(entries: Vec<Entry>, port: u16) -> Self {
        let scope = Scope::default_instance(port);
        let known = entries.into_iter().map(|e| Known::of(e, &scope)).collect();
        Self::with(None, Tokens { known, modified: None }, scope)
    }

    fn with(store: Option<TokenStore>, tokens: Tokens, scope: Scope) -> Self {
        let cookie = format!("ictl_viewer_{}", scope.port);
        Self { store, bootstrap: Vec::new(), scope, tokens: Mutex::new(tokens), cookie, failures: Mutex::default() }
    }

    /// The tokens, read again if the file changed. A file that can't be read leaves them as they were
    fn tokens(&self) -> std::sync::MutexGuard<'_, Tokens> {
        let mut t = self.tokens.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(dir) = &self.store
            && stamp(dir) != t.modified
            && let Ok(Some((mut v, modified))) =
                read_stamped(dir).map(|v| if dir.viewer { v } else { Some(v.unwrap_or_default()) })
        {
            v.extend(self.bootstrap.clone());
            *t = Tokens { known: v.into_iter().map(|e| Known::of(e, &self.scope)).collect(), modified };
        }
        t
    }

    /// Whether the token `who` logged in with is still there (not removed or replaced since): a stream it opened
    /// ends when it isn't
    pub fn knows(&self, who: &Who) -> bool {
        self.tokens().known.iter().any(|k| k.has(&who.session))
    }

    /// The request's session cookie or `Authorization: Bearer` token
    pub fn check(&self, head: &[u8]) -> Verdict {
        self.check_raw(head, true)
    }

    fn check_raw(&self, head: &[u8], count_failure: bool) -> Verdict {
        let text = String::from_utf8_lossy(head);
        let mut bearer = None;
        for line in text.split("\r\n").skip(1) {
            let Some((k, v)) = line.split_once(':') else { continue };
            let k = k.trim();
            if k.eq_ignore_ascii_case("cookie") {
                let ours = v.split(';').filter_map(|c| c.trim().split_once('=')).find(|(n, _)| *n == self.cookie);
                if let Some((_, v)) = ours
                    && let Some(k) = self.tokens().known.iter().find(|k| k.has(v.trim()))
                {
                    // the value it came with: an earlier login's (v1) is known by it too ([`Self::knows`])
                    return Verdict::Ok(Who { session: v.trim().to_owned(), ..k.who(false) });
                }
            } else if k.eq_ignore_ascii_case("authorization") {
                let v = v.trim();
                if v.len() > 7 && v.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("bearer ")) {
                    bearer = Some(v[7..].trim().to_owned());
                }
            }
        }
        match bearer {
            Some(t) => self
                .verify_token(&t)
                .map(Verdict::Ok)
                .unwrap_or_else(|| if count_failure { self.failed() } else { Verdict::Wrong }),
            None => Verdict::Missing,
        }
    }

    /// Authenticate an HTTP header map without depending on hyper or axum.
    pub fn check_headers(&self, headers: &http::HeaderMap) -> Verdict {
        self.headers(headers, true)
    }

    /// Identify global credentials without counting scoped capability requests as failed logins.
    pub fn identify_headers(&self, headers: &http::HeaderMap) -> Verdict {
        if headers.contains_key(http::header::AUTHORIZATION) {
            let mut explicit = headers.clone();
            explicit.remove(http::header::COOKIE);
            return self.headers(&explicit, false);
        }
        self.headers(headers, false)
    }

    fn headers(&self, headers: &http::HeaderMap, count_failure: bool) -> Verdict {
        let mut raw = b"GET / HTTP/1.1\r\n".to_vec();
        for (name, value) in headers {
            raw.extend_from_slice(name.as_str().as_bytes());
            raw.extend_from_slice(b": ");
            raw.extend_from_slice(value.as_bytes());
            raw.extend_from_slice(b"\r\n");
        }
        self.check_raw(&raw, count_failure)
    }

    /// A token someone typed or sent: right, or wrong (counted; [`Verdict::Limited`] after too many)
    pub fn try_token(&self, presented: &str) -> Verdict {
        self.verify_token(presented).map(Verdict::Ok).unwrap_or_else(|| self.failed())
    }

    /// Constant-time verification without login failure accounting (scoped API credentials).
    pub fn verify_token(&self, presented: &str) -> Option<Who> {
        let tokens = self.tokens();
        tokens
            .known
            .iter()
            .fold(None, |found, k| if same(presented.trim(), &k.token) { Some(k.who(true)) } else { found })
    }

    /// A wrong token (or task token, see `viewer::login_gate`) was sent: [`Verdict::Wrong`], or
    /// [`Verdict::Limited`] once there were too many. Checked and counted under one lock: two wrong tokens at the
    /// same moment can't both slip under the limit
    pub fn failed(&self) -> Verdict {
        let mut f = self.failures.lock().unwrap_or_else(|p| p.into_inner());
        let now = Instant::now();
        if recent_failures(&mut f, now) >= MAX_FAILURES {
            return Verdict::Limited;
        }
        // counted up to the limit only: a flood doesn't keep it going after the minute
        f.push_back(now);
        Verdict::Wrong
    }

    /// `Set-Cookie` for a browser that logged in with the token named `name`; `secure` over HTTPS (the browser then
    /// only sends it there)
    pub fn set_cookie(&self, name: &str, secure: bool) -> String {
        let session =
            self.tokens().known.iter().find(|k| k.name == name).map(|k| k.session.clone()).unwrap_or_default();
        self.cookie_value(&session, secure)
    }

    pub fn cookie_for(&self, who: &Who, secure: bool) -> String {
        self.cookie_value(&who.session, secure)
    }

    fn cookie_value(&self, session: &str, secure: bool) -> String {
        format!(
            "{}={}; Path=/; Max-Age={}; HttpOnly; SameSite=Strict{}",
            self.cookie,
            session,
            SESSION_DAYS * 24 * 60 * 60,
            if secure { "; Secure" } else { "" }
        )
    }
}

/// A framework-neutral login response. Callers enforce Host/Origin and bound the form body first.
pub fn login_response(auth: &Auth, verdict: Verdict, secure: bool) -> http::Response<String> {
    login_response_with_command(auth, verdict, secure, "phone-use viewer token")
}

pub fn login_response_with_command(
    auth: &Auth,
    verdict: Verdict,
    secure: bool,
    command: &str,
) -> http::Response<String> {
    if let Verdict::Ok(who) = verdict {
        return http::Response::builder()
            .status(303)
            .header("location", "/")
            .header("set-cookie", auth.cookie_for(&who, secure))
            .header("cache-control", "no-store")
            .body(String::new())
            .expect("static login response");
    }
    let (status, why) = match verdict {
        Verdict::Wrong => (401, Some(LoginError::Wrong)),
        Verdict::Limited => (429, Some(LoginError::Limited)),
        _ => (401, None),
    };
    let mut response = http::Response::builder()
        .status(status)
        .header("content-type", "text/html; charset=utf-8")
        .header("cache-control", "no-store")
        .header("referrer-policy", "same-origin")
        .header("x-content-type-options", "nosniff");
    if status == 429 {
        response = response.header("retry-after", "60");
    }
    response.body(login_page_with_command(why, command)).expect("static login response")
}

/// Drops the failures older than [`WINDOW`] and counts the rest
fn recent_failures(f: &mut std::collections::VecDeque<Instant>, now: Instant) -> usize {
    while f.front().is_some_and(|t| now.duration_since(*t) > WINDOW) {
        f.pop_front();
    }
    f.len()
}

/// Equal, in a time that doesn't depend on where they differ (ring's `verify_slices_are_equal` is deprecated in
/// 0.17 and promises nothing about side channels)
pub fn same(a: &str, b: &str) -> bool {
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

/// Accept only same-origin browser fetches (or non-browser clients).
pub fn fetch_site_allowed(site: Option<&str>) -> bool {
    site.is_none_or(|s| matches!(s, "same-origin" | "none"))
}

/// A configured authority matches Host, ignoring DNS case.
pub fn host_allowed(headers: &http::HeaderMap, allowed: impl IntoIterator<Item = impl AsRef<str>>) -> bool {
    headers
        .get(http::header::HOST)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|host| allowed.into_iter().any(|a| host.eq_ignore_ascii_case(a.as_ref())))
}

/// Validate browser origin metadata, including Safari's same-origin null form origin.
pub fn origin_allowed(headers: &http::HeaderMap, allow: impl FnOnce(&str) -> bool, require: bool) -> bool {
    let site = headers.get("sec-fetch-site").and_then(|h| h.to_str().ok());
    if !fetch_site_allowed(site) {
        return false;
    }
    match headers.get("origin").and_then(|h| h.to_str().ok()) {
        Some("null") => site == Some("same-origin"),
        Some(origin) => allow(origin),
        None => !require,
    }
}

/// The login page ([`login_page`]); its words are filled in from [`LOGIN_TEXT`]
const LOGIN_PAGE: &str = include_str!("login.html");

/// The login page's words: key, Chinese, English. The page is sent in the viewer's language and switches to the
/// other when the browser chose it on the control page (`ictl.lang`), so it carries both
const LOGIN_TEXT: &[(&str, &str, &str)] = &[
    ("page_title", "登录 · phone-use", "Log in · phone-use"),
    ("sub", "控制台", "Control page"),
    ("title", "登录控制台", "Log in to the control page"),
    ("lead", "输入令牌后，就能看画面、操作手机。", "Enter the token to watch and control the phone."),
    ("label", "令牌", "Token"),
    ("placeholder", "粘贴令牌", "Paste the token"),
    ("show", "显示令牌", "Show the token"),
    ("hide", "隐藏令牌", "Hide the token"),
    ("submit", "登录", "Log in"),
    ("busy", "正在登录…", "Logging in…"),
    ("help_title", "还没有令牌？", "No token yet?"),
    ("help_run", "在接着手机的那台机器上运行：", "On the machine the phone is connected to, run:"),
    (
        "help_after",
        "它会显示令牌，还有一个点开就能直接登录的链接。",
        "It shows the token, and a link that logs you in directly.",
    ),
    ("copy", "复制", "Copy"),
    ("copied", "已复制", "Copied"),
    ("remember", "登录后这个浏览器会记住 30 天", "This browser stays logged in for 30 days"),
    ("other_lang", "English", "中文"),
    ("err_wrong", "令牌不对：检查一下有没有复制完整。", "That isn't the token: check that it was copied in full."),
    ("err_limited", "错误次数太多，一分钟后再试。", "Too many wrong tokens: try again in a minute."),
];

/// Why the login page is shown again
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginError {
    /// The token sent isn't one of them
    Wrong,
    /// Too many wrong tokens just now ([`Verdict::Limited`])
    Limited,
}

/// The login page, in the viewer's language ([`LOGIN_TEXT`])
pub fn login_page(error: Option<LoginError>) -> String {
    login_page_with_command(error, "phone-use viewer token")
}

pub fn login_page_with_command(error: Option<LoginError>, command: &str) -> String {
    let en = matches!(phone_use_l10n::lang(), phone_use_l10n::Lang::En);
    let text = |zh: &str, e: &str| html_escape(if en { e } else { zh });
    let error = error.map_or_else(String::new, |e| {
        let key = match e {
            LoginError::Wrong => "err_wrong",
            LoginError::Limited => "err_limited",
        };
        let (_, zh, e) = LOGIN_TEXT.iter().find(|(k, ..)| *k == key).expect("in LOGIN_TEXT");
        format!(
            "<p class=\"err\" role=\"alert\"><svg viewBox=\"0 0 16 16\" fill=\"none\" stroke=\"currentColor\" \
             stroke-width=\"1.5\" stroke-linecap=\"round\" aria-hidden=\"true\"><circle cx=\"8\" cy=\"8\" r=\"6.5\"/>\
             <path d=\"M8 4.75v3.75M8 11h.01\"/></svg><span data-t=\"{key}\">{}</span></p>",
            text(zh, e)
        )
    });
    let both: serde_json::Map<String, serde_json::Value> =
        LOGIN_TEXT.iter().map(|(k, zh, e)| ((*k).to_owned(), serde_json::json!([zh, e]))).collect();
    // inside <script>: no "</" that could end it
    let strings = serde_json::Value::Object(both).to_string().replace("</", "<\\/");
    let mut page = LOGIN_PAGE
        .replace("phone-use viewer token", &html_escape(command))
        .replace("{{error}}", &error)
        .replace("{{strings}}", &strings)
        .replace("{{lang}}", if en { "en" } else { "zh" })
        .replace("{{html_lang}}", if en { "en" } else { "zh-CN" });
    for (key, zh, e) in LOGIN_TEXT {
        page = page.replace(&format!("{{{{{key}}}}}"), &text(zh, e));
    }
    page
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// `token=…` from a login form (`application/x-www-form-urlencoded`)
pub fn form_token(body: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(body).ok()?;
    text.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k == "token").then(|| percent_decode(&v.replace('+', " ")))
    })
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            // two hex digits exactly (`u8::from_str_radix` would also take `+1`); otherwise the `%` stays as it is
            b'%' if i + 2 < b.len() && b[i + 1].is_ascii_hexdigit() && b[i + 2].is_ascii_hexdigit() => {
                let hex = |c: u8| (c as char).to_digit(16).unwrap_or(0) as u8;
                out.push(hex(b[i + 1]) << 4 | hex(b[i + 2]));
                i += 2;
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub mod viewer {
    use super::*;
    pub fn load(dir: &Path) -> anyhow::Result<Vec<Entry>> {
        TokenStore::viewer(dir).load()
    }
    pub fn add(dir: &Path, name: &str, role: Role) -> anyhow::Result<Entry> {
        TokenStore::viewer(dir).add(name, role)
    }
    pub fn get(dir: &Path, name: &str) -> anyhow::Result<Entry> {
        TokenStore::viewer(dir).get(name)
    }
    pub fn renew(dir: &Path, name: &str) -> anyhow::Result<Entry> {
        TokenStore::viewer(dir).renew(name)
    }
    pub fn remove(dir: &Path, name: &str) -> anyhow::Result<()> {
        TokenStore::viewer(dir).remove(name)
    }
}

/// Match a viewer origin against its serving scheme, port and caller-provided local names.
pub fn viewer_origin_allowed(origin: &str, port: u16, tls: bool, knows: impl FnOnce(&str) -> bool) -> bool {
    let (rest, https) = match (origin.strip_prefix("http://"), origin.strip_prefix("https://")) {
        (Some(r), _) => (r, false),
        (_, Some(r)) => (r, true),
        _ => return false,
    };
    let rest = rest.to_ascii_lowercase();
    // a browser leaves the scheme's default port out
    let default = if https { 443 } else { 80 };
    // `[::1]` has colons but no port: what follows the last one isn't a number there
    let (name, p) = match rest.rsplit_once(':').and_then(|(n, p)| Some((n, p.parse::<u16>().ok()?))) {
        Some(np) => np,
        None => (rest.as_str(), default),
    };
    let scheme_served = match (tls, https) {
        (true, true) | (false, false) => true,
        // plain HTTP with HTTPS on: from this machine only
        (true, false) => ["localhost", "127.0.0.1", "[::1]"].contains(&name),
        (false, true) => false,
    };
    p == port && scheme_served && knows(name)
}

pub fn host_header(head: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(head);
    let host = text.split("\r\n").skip(1).find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim().eq_ignore_ascii_case("host").then(|| v.trim().to_ascii_lowercase())
    })?;
    Some(match host.strip_prefix('[') {
        Some(rest) => format!("[{}]", rest.split(']').next().unwrap_or_default()),
        None => {
            let name = host.split(':').next().unwrap_or_default();
            name.strip_suffix('.').unwrap_or(name).to_owned()
        }
    })
}

#[cfg(test)]
mod tests {
    use super::viewer::{add, get, load, remove, renew};
    use super::*;

    fn head(lines: &[&str]) -> Vec<u8> {
        let mut h = String::from("GET /api/info HTTP/1.1\r\nHost: 127.0.0.1:8202\r\n");
        for l in lines {
            h.push_str(l);
            h.push_str("\r\n");
        }
        h.push_str("\r\n");
        h.into_bytes()
    }

    fn entry(name: &str, role: Role, c: char) -> Entry {
        Entry { name: name.into(), role, token: c.to_string().repeat(64), created: 0 }
    }

    fn who(name: &str, role: Role, bearer: bool) -> Verdict {
        Verdict::Ok(Who { name: name.into(), role, bearer, session: String::new() })
    }

    #[test]
    fn explicit_store_reloads_removal_without_losing_bootstrap_owner() {
        let dir = tempfile::tempdir().unwrap();
        let store = TokenStore::new(dir.path().join("custom.json"));
        assert!(store.load().unwrap().is_empty());
        let scope = Scope { instance: "gateway".into(), id: "test".into(), port: 8787 };
        let auth = Auth::from_store(Some(store.clone()), vec![entry("bootstrap", Role::Owner, 'a')], scope).unwrap();
        let view = store.add("view", Role::View).unwrap();
        assert!(auth.verify_token(&view.token).is_some());
        let response = login_response(&auth, auth.try_token(&view.token), true);
        let cookie = response.headers()["set-cookie"].to_str().unwrap();
        assert!(cookie.ends_with("; Secure") && cookie.contains("SameSite=Strict"));
        std::fs::remove_file(store.path()).unwrap();
        assert!(auth.verify_token(&view.token).is_none());
        assert_eq!(auth.verify_token(&"a".repeat(64)).unwrap().role, Role::Owner);
        let owner = store.add("owner", Role::Owner).unwrap();
        store.remove("owner").unwrap();
        assert!(auth.verify_token(&owner.token).is_none(), "bootstrap lets the last named owner be removed");
    }

    #[test]
    fn constant_time_helper_and_http_header_adapter() {
        assert!(same("secret", "secret"));
        assert!(!same("secret", "Secret") && !same("secret", "secret-extra"));
        let auth = Auth::fixed(vec![entry("viewer", Role::View, 'b')], 8202);
        let mut headers = http::HeaderMap::new();
        headers.insert("authorization", format!("bEaReR {}", "b".repeat(64)).parse().unwrap());
        assert!(matches!(auth.check_headers(&headers), Verdict::Ok(_)));
        headers.insert("authorization", "💥Bearer".parse().unwrap());
        assert_eq!(auth.check_headers(&headers), Verdict::Missing, "non-ASCII doesn't panic");
        headers.insert("host", "Console.example:8787".parse().unwrap());
        assert!(host_allowed(&headers, ["console.example:8787"]));
        assert!(!host_allowed(&headers, ["elsewhere:8787"]));
        assert!(!origin_allowed(&headers, |_| true, true));
        headers.insert("origin", "null".parse().unwrap());
        headers.insert("sec-fetch-site", "same-origin".parse().unwrap());
        assert!(origin_allowed(&headers, |_| false, true));
    }

    #[test]
    fn the_owner_is_made_once_from_the_earlier_single_token() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join(OLD_TOKEN_FILE), format!("{}\n", "a".repeat(64))).unwrap();
        let v = load(tmp.path()).unwrap();
        assert_eq!((v.len(), v[0].name.as_str(), v[0].role), (1, OWNER, Role::Operate));
        assert_eq!(v[0].token, "a".repeat(64), "upgrading keeps the token: nobody logs in again");
        assert!(!tmp.path().join(OLD_TOKEN_FILE).exists());
        let mode = std::fs::metadata(tokens_file(tmp.path())).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(load(tmp.path()).unwrap()[0].token, v[0].token, "kept");

        let fresh = tempfile::tempdir().unwrap();
        let t = &load(fresh.path()).unwrap()[0].token;
        assert!(t.len() == 64 && valid_token(t));
    }

    /// Commands adding tokens at once each keep theirs: the read-change-write is done one after the other
    #[test]
    fn tokens_added_at_once_are_all_kept() {
        let tmp = tempfile::tempdir().unwrap();
        load(tmp.path()).unwrap();
        let dir = tmp.path().to_owned();
        let threads: Vec<_> = (0..8)
            .map(|i| {
                let dir = dir.clone();
                std::thread::spawn(move || add(&dir, &format!("t{i}"), Role::View).unwrap())
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let names: Vec<String> = load(&dir).unwrap().into_iter().map(|e| e.name).collect();
        for i in 0..8 {
            assert!(names.contains(&format!("t{i}")), "{names:?}");
        }
    }

    /// A token removed is let go of at once, also when the file's time reads the same (a file system keeping whole
    /// seconds, a change within the same one)
    #[test]
    fn a_removed_token_is_noticed_within_the_same_second() {
        let tmp = tempfile::tempdir().unwrap();
        load(tmp.path()).unwrap();
        let tv = add(tmp.path(), "tv", Role::View).unwrap();
        let auth = Auth::load(tmp.path(), 8200).unwrap();
        let Verdict::Ok(who) = auth.try_token(&tv.token) else { panic!("logs in") };
        assert!(auth.knows(&who));
        let file = tokens_file(tmp.path());
        let before = std::fs::metadata(&file).unwrap().modified().unwrap();
        remove(tmp.path(), "tv").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(before))
            .unwrap();
        assert_eq!(std::fs::metadata(&file).unwrap().modified().unwrap(), before, "the same time");
        assert!(!auth.knows(&who), "noticed all the same");
    }

    #[test]
    fn tokens_are_added_renewed_and_removed_by_name() {
        let tmp = tempfile::tempdir().unwrap();
        let owner = load(tmp.path()).unwrap().remove(0);
        let tv = add(tmp.path(), "客厅电视", Role::View).unwrap();
        assert_eq!(tv.role, Role::View);
        assert!(add(tmp.path(), "客厅电视", Role::Operate).is_err(), "taken");
        assert!(add(tmp.path(), "has space", Role::View).is_err());
        assert!(add(tmp.path(), "", Role::View).is_err());
        assert_eq!(get(tmp.path(), "客厅电视").unwrap().token, tv.token);
        let renewed = renew(tmp.path(), "客厅电视").unwrap();
        assert_ne!(renewed.token, tv.token);
        assert_eq!(get(tmp.path(), OWNER).unwrap().token, owner.token, "the others stay");
        assert!(remove(tmp.path(), OWNER).is_err(), "the last that may operate");
        remove(tmp.path(), "客厅电视").unwrap();
        assert!(get(tmp.path(), "客厅电视").is_err());
        add(tmp.path(), "ci", Role::Operate).unwrap();
        remove(tmp.path(), OWNER).unwrap();
        assert!(remove(tmp.path(), "nobody").is_err());
    }

    #[test]
    fn a_session_cookie_or_a_bearer_token_says_who() {
        let auth = Auth::fixed(vec![entry(OWNER, Role::Operate, 'a'), entry("tv", Role::View, 'b')], 8202);
        let cookie = auth.set_cookie("tv", false);
        let pair = cookie.split(';').next().unwrap();
        assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict") && !cookie.contains("Secure"));
        assert!(auth.set_cookie(OWNER, true).ends_with("; Secure"));
        assert!(!pair.contains(&"b".repeat(64)), "the cookie doesn't carry the token");
        assert_ne!(pair, auth.set_cookie(OWNER, false).split(';').next().unwrap(), "one session per token");

        assert_eq!(auth.check(&head(&[])), Verdict::Missing);
        assert_eq!(auth.check(&head(&[&format!("Cookie: theme=dark; {pair}")])), who("tv", Role::View, false));
        assert_eq!(auth.check(&head(&["Cookie: ictl_viewer_8202=deadbeef"])), Verdict::Missing, "stale: log in");
        assert_eq!(auth.check(&head(&[&format!("Cookie: {}", pair.replace("8202", "8203"))])), Verdict::Missing);
        let bearer = |t: char| format!("Authorization: Bearer {}", t.to_string().repeat(64));
        assert_eq!(auth.check(&head(&[&bearer('a')])), who(OWNER, Role::Operate, true));
        assert_eq!(auth.check(&head(&[&bearer('b').to_lowercase()])), who("tv", Role::View, true));
        assert_eq!(auth.check(&head(&["Authorization: Bearer nope"])), Verdict::Wrong);
        assert_eq!(auth.check(&head(&["Authorization: Basic Zm9vOmJhcg=="])), Verdict::Missing);
        // another set of tokens: the old sessions end
        let other = Auth::fixed(vec![entry(OWNER, Role::Operate, 'c')], 8202);
        assert_eq!(other.check(&head(&[&format!("Cookie: {pair}")])), Verdict::Missing);
    }

    /// A session belongs to the viewer it was made by: its instance (by id) and port. Another instance's viewer, or a
    /// new instance given the port of one removed, doesn't take it; the value of before (v1) is still taken by the
    /// default instance's viewer only
    #[test]
    fn a_session_is_the_instance_s_it_was_made_for() {
        let tokens = || vec![entry(OWNER, Role::Operate, 'a')];
        let scoped = |instance: &str, id: &str, port| {
            let scope = Scope { instance: instance.into(), id: id.into(), port };
            let known = tokens().into_iter().map(|e| Known::of(e, &scope)).collect();
            Auth::with(None, Tokens { known, modified: None }, scope)
        };
        let cookie = |a: &Auth| a.set_cookie(OWNER, false).split(';').next().unwrap().to_owned();
        let default = Auth::fixed(tokens(), 8200);
        let ipad = scoped("ipad", "3f2a", 8203);
        let ok = |a: &Auth, c: &str| matches!(a.check(&head(&[&format!("Cookie: {c}")])), Verdict::Ok(_));
        assert!(ok(&ipad, &cookie(&ipad)) && ok(&default, &cookie(&default)));
        let moved = cookie(&default).replace("8200", "8203");
        assert!(!ok(&ipad, &moved), "the default instance's session isn't the instance's");
        let reused = scoped("ipad", "77aa", 8203);
        assert!(!ok(&reused, &cookie(&ipad)), "removed and added again: a new id, the old sessions end");
        let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, "a".repeat(64).as_bytes());
        let v1: String = ring::hmac::sign(&key, b"phone-use viewer session v1")
            .as_ref()
            .iter()
            .map(|x| format!("{x:02x}"))
            .collect();
        assert!(ok(&default, &format!("ictl_viewer_8200={v1}")), "logged in before: still in");
        assert!(!ok(&ipad, &format!("ictl_viewer_8203={v1}")));
        let Verdict::Ok(w) = default.check(&head(&[&format!("Cookie: ictl_viewer_8200={v1}")])) else { panic!() };
        assert!(default.knows(&w));
    }

    /// `viewer token …` while the viewer runs takes effect without a restart
    #[test]
    fn the_viewer_follows_changes_to_the_file() {
        let tmp = tempfile::tempdir().unwrap();
        let auth = Auth::load(tmp.path(), 8202).unwrap();
        let owner = get(tmp.path(), OWNER).unwrap();
        let session = auth.set_cookie(OWNER, false).split(';').next().unwrap().to_owned();
        let Verdict::Ok(was) = auth.try_token(&owner.token) else { panic!("the owner's token") };
        assert!(auth.knows(&was));
        // a file's time is often only accurate to the second
        std::thread::sleep(Duration::from_millis(1100));
        let tv = add(tmp.path(), "tv", Role::View).unwrap();
        let Verdict::Ok(watching) = auth.try_token(&tv.token) else { panic!("tv's token") };
        assert_eq!(watching, Who { name: "tv".into(), role: Role::View, bearer: true, session: String::new() });
        std::thread::sleep(Duration::from_millis(1100));
        let renewed = renew(tmp.path(), OWNER).unwrap();
        assert_eq!(auth.try_token(&owner.token), Verdict::Wrong, "the old token");
        assert_eq!(auth.check(&head(&[&format!("Cookie: {session}")])), Verdict::Missing, "and its sessions");
        assert!(!auth.knows(&was), "what it opened ends: the token was replaced");
        let Verdict::Ok(now) = auth.try_token(&renewed.token) else { panic!("the new token") };
        assert!(auth.knows(&now) && auth.knows(&watching));
        std::thread::sleep(Duration::from_millis(1100));
        remove(tmp.path(), "tv").unwrap();
        assert!(!auth.knows(&watching), "and when it was removed");
    }

    #[test]
    fn wrong_tokens_are_limited_but_right_ones_get_in() {
        let auth = Auth::fixed(vec![entry(OWNER, Role::Operate, 'a')], 8202);
        let session = auth.set_cookie(OWNER, false).split(';').next().unwrap().to_owned();
        for _ in 0..MAX_FAILURES {
            assert_eq!(auth.try_token("guess"), Verdict::Wrong);
        }
        assert_eq!(auth.try_token("guess"), Verdict::Limited);
        // sending wrong tokens doesn't lock out those who have the right one
        assert!(matches!(auth.try_token(&"a".repeat(64)), Verdict::Ok(_)), "a right token gets in");
        assert!(
            matches!(auth.check(&head(&[&format!("Cookie: {session}")])), Verdict::Ok(_)),
            "logged-in browsers go on"
        );
        for _ in 0..100 {
            auth.try_token("guess");
        }
        assert_eq!(auth.failures.lock().unwrap().len(), MAX_FAILURES, "a flood isn't counted past the limit");
        // the minute is over
        auth.failures.lock().unwrap().iter_mut().for_each(|t| *t -= WINDOW + Duration::from_secs(1));
        assert_eq!(auth.try_token("guess"), Verdict::Wrong);
    }

    #[test]
    fn the_login_form_and_page() {
        assert_eq!(form_token(b"token=abc%2Bd+e&x=1").as_deref(), Some("abc+d e"));
        assert_eq!(form_token(b"x=1"), None);
        let page = login_page(Some(LoginError::Wrong));
        assert!(page.contains("action=\"/login\"") && page.contains("role=\"alert\""));
        assert!(!page.contains("{{"), "every placeholder is filled in");
        assert!(!login_page(None).contains("role=\"alert\""));
        // both languages ride along for the page to switch to the browser's choice
        for (key, zh, en) in LOGIN_TEXT {
            assert!(page.contains(&format!("\"{key}\":")), "{key}");
            assert!(!zh.contains('<') && !en.contains('<'), "{key}: plain text, set with textContent");
        }
        let keys: Vec<&str> = LOGIN_TEXT.iter().map(|(k, ..)| *k).collect();
        for used in LOGIN_PAGE.split("data-t=\"").skip(1).filter_map(|s| s.split('"').next()) {
            assert!(keys.contains(&used), "the page uses {used}, which LOGIN_TEXT doesn't have");
        }
    }
}
