//! The Apple ID the gateway signs WebDriverAgent with (iOS 17–26 need WDA; iOS 27+ is driven natively), and the
//! signed WDA packages it hands to the browser.
//!
//! One Apple ID per access account. Its files are v1's account directory (`phone_use_ios_sign::AccountDir`: `accounts.json`,
//! `keys/<team>/key.pem`, the anisette state) under `RUNTIME_DIR/apple/<account hash>/account/`, or the directory
//! `PHONE_USE_APPLE_ACCOUNT_DIR` names (an existing v1 account, shared by every access account). Signed packages are cached
//! per device under `RUNTIME_DIR/apple/<account hash>/wda/` and signed again when the provisioning profile has less
//! than [`RESIGN_BEFORE`] left, when this machine's certificate is gone from the team, or on request.
//!
//! Signing in with two-factor authentication spans two requests: `phone_use_ios_sign` asks for the code through a callback
//! while its login runs on a blocking thread; the callback announces the prompt and waits for the code that
//! `POST /api/apple/code` sends ([`Apple::code`]). The password is never logged, stored or echoed.
use crate::error::ApiError;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex as StdMutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::{Mutex, mpsc, oneshot};

/// Where the Docker image keeps the unsigned WDA package (`PHONE_USE_WDA_UNSIGNED` overrides it).
pub const DEFAULT_WDA_UNSIGNED: &str = "/usr/share/phone-use/WDA-unsigned.ipa";
/// Prefix of the `wdaSign` error that means the user has to sign in to an Apple ID first.
pub const SIGNIN_REQUIRED: &str = "apple_signin_required:";
/// How long a login or code request waits for Apple before answering.
const LOGIN_WAIT: Duration = Duration::from_secs(90);
/// How long a sign-in waits for its verification code.
const CODE_WAIT: Duration = Duration::from_secs(10 * 60);
/// Sign-in attempts allowed per [`LOGIN_WINDOW`].
const LOGIN_LIMIT: usize = 5;
const LOGIN_WINDOW: Duration = Duration::from_secs(15 * 60);
/// A whole signing (session, device registration, certificate, profile, codesign).
const SIGN_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// A cached package whose profile expires sooner than this is signed again.
const RESIGN_BEFORE: Duration = Duration::from_secs(24 * 3600);
/// How often a cached package's certificate is checked against the team (revoked elsewhere: WDA won't launch).
const CERT_CHECK_EVERY: Duration = Duration::from_secs(6 * 3600);
const FIXTURE_TEAM: &str = "FIXTURETM1";
const FIXTURE_CODE: &str = "123456";

pub struct AppleConfig {
    /// `PHONE_USE_APPLE_ACCOUNT_DIR`: an existing v1 account directory used for every access account.
    pub account_dir: Option<PathBuf>,
    /// `PHONE_USE_ANISETTE_URL`
    pub anisette_url: Option<String>,
    /// `PHONE_USE_WDA_UNSIGNED`, else [`DEFAULT_WDA_UNSIGNED`].
    pub wda_unsigned: PathBuf,
    /// `PHONE_USE_FIXTURE_WDA_SIGN=1`: an in-memory Apple ID and dummy packages, for tests; never talks to Apple.
    pub fixture: bool,
}
impl Default for AppleConfig {
    fn default() -> Self {
        Self { account_dir: None, anisette_url: None, wda_unsigned: DEFAULT_WDA_UNSIGNED.into(), fixture: false }
    }
}

type LoginResult = Result<Result<String, phone_use_ios_sign::SignError>, tokio::time::error::Elapsed>;

/// A login running on its blocking thread.
struct Flow {
    code: std::sync::mpsc::SyncSender<String>,
    prompts: mpsc::UnboundedReceiver<()>,
    done: oneshot::Receiver<LoginResult>,
    expires: Instant,
    generation: u64,
}

/// The cached package's record next to it.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
struct Meta {
    email: String,
    team: String,
    #[serde(rename = "bundleId")]
    bundle_id: String,
    /// Profile expiry, seconds since the epoch.
    expires: u64,
    size: u64,
    sha256: String,
    /// Public keys (hex, PKCS#1 DER) of the certificates the profile allows.
    #[serde(default, rename = "certKeys")]
    cert_keys: Vec<String>,
}
impl Meta {
    fn result(&self, session_id: &str) -> Value {
        let expires = chrono::DateTime::from_timestamp(self.expires as i64, 0).unwrap_or_default();
        json!({
            "bundleId": self.bundle_id,
            "expiresAt": expires.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            "size": self.size,
            "sha256": self.sha256,
            "url": format!("/api/sessions/{session_id}/wda.ipa"),
        })
    }
}

pub struct Apple {
    account: phone_use_ios_sign::AccountDir,
    shared: bool,
    cache: PathBuf,
    unsigned: PathBuf,
    /// The signed-in email in fixture mode.
    fixture: Option<StdMutex<Option<String>>>,
    /// One sign-in request at a time.
    busy: Mutex<()>,
    /// Invalidated before logout or a replacement login, also while a blocking worker is still running.
    generation: Arc<StdMutex<u64>>,
    #[cfg(test)]
    sign_hook: StdMutex<Option<SignHook>>,
    pending: StdMutex<Option<Flow>>,
    attempts: StdMutex<VecDeque<Instant>>,
    signing: StdMutex<HashMap<String, Arc<Mutex<()>>>>,
    cert_checked: StdMutex<Option<Instant>>,
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}
fn english<T>(f: impl FnOnce() -> T) -> T {
    phone_use_l10n::with_lang(phone_use_l10n::Lang::En, f)
}

#[cfg(test)]
type SignHook = Arc<dyn Fn(&Path) + Send + Sync>;

struct SigningFiles {
    ipa: PathBuf,
    meta: PathBuf,
    // The files are removed before the device lock is released, including an abandoned worker result.
    _guard: tokio::sync::OwnedMutexGuard<()>,
}
impl Drop for SigningFiles {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.ipa);
        let _ = std::fs::remove_file(&self.meta);
    }
}

impl Apple {
    /// `scope` is the access account's directory name (a hash of it).
    pub fn new(runtime: &Path, scope: &str, config: AppleConfig) -> Self {
        let root = runtime.join("apple").join(scope);
        let dir = config.account_dir.clone().unwrap_or_else(|| root.join("account"));
        Self {
            account: phone_use_ios_sign::AccountDir {
                dir,
                anisette_url: config.anisette_url,
                require_known_origin: false,
            },
            shared: config.account_dir.is_some(),
            cache: root.join("wda"),
            unsigned: config.wda_unsigned,
            fixture: config.fixture.then(|| StdMutex::new(None)),
            busy: Mutex::new(()),
            generation: Arc::new(StdMutex::new(0)),
            #[cfg(test)]
            sign_hook: StdMutex::new(None),
            pending: StdMutex::new(None),
            attempts: StdMutex::new(VecDeque::new()),
            signing: StdMutex::new(HashMap::new()),
            cert_checked: StdMutex::new(None),
        }
    }

    /// The signed-in Apple ID (email, team), from disk.
    async fn selected(&self) -> Result<Option<(String, String)>, String> {
        if let Some(fixture) = &self.fixture {
            return Ok(fixture.lock().unwrap().clone().map(|e| (e, FIXTURE_TEAM.to_owned())));
        }
        self.account.selected_account().await.map_err(|e| sign_error(&e))
    }

    fn pending_code(&self) -> bool {
        let mut pending = self.pending.lock().unwrap();
        if pending.as_ref().is_some_and(|p| p.expires <= Instant::now()) {
            // Dropping the code sender ends the waiting login.
            *pending = None;
        }
        pending.is_some()
    }

    /// `GET /api/apple`
    pub async fn status(&self) -> Value {
        let mut out = json!({"signedIn": false});
        if let Ok(Some((email, team))) = self.selected().await {
            out = json!({"signedIn": true, "email": email});
            if !team.is_empty() {
                out["team"] = json!(team);
            }
        }
        if self.pending_code() {
            out["pending"] = json!("code");
        }
        out
    }

    /// `POST /api/apple/login`
    pub async fn login(&self, input: &Value) -> Result<Value, ApiError> {
        let fields = input.as_object().ok_or_else(|| ApiError::new(400, "Invalid sign-in request"))?;
        if fields.keys().any(|k| !["email", "password"].contains(&k.as_str())) {
            return Err(ApiError::new(400, "Invalid sign-in request"));
        }
        let email = input["email"].as_str().map(str::trim).unwrap_or("");
        let password = input["password"].as_str().unwrap_or("");
        if email.is_empty() || email.len() > 254 || !email.contains('@') || email.chars().any(char::is_control) {
            return Err(ApiError::new(400, "Enter the Apple ID's email address"));
        }
        if password.is_empty() || password.len() > 256 {
            return Err(ApiError::new(400, "Enter the Apple ID's password"));
        }
        let _busy = self.busy.try_lock().map_err(|_| ApiError::new(409, "A sign-in is already in progress"))?;
        {
            let mut attempts = self.attempts.lock().unwrap();
            let now = Instant::now();
            while attempts.front().is_some_and(|t| now.duration_since(*t) >= LOGIN_WINDOW) {
                attempts.pop_front();
            }
            if attempts.len() >= LOGIN_LIMIT {
                let wait = LOGIN_WINDOW.saturating_sub(now.duration_since(attempts[0]));
                return Err(ApiError::new(
                    429,
                    format!("Too many sign-in attempts; try again in {} min", wait.as_secs().div_ceil(60).max(1)),
                ));
            }
            attempts.push_back(now);
        }
        let generation = {
            let mut generation = self.generation.lock().unwrap();
            *generation += 1;
            *generation
        };
        // A new sign-in replaces one waiting for its code.
        self.pending.lock().unwrap().take();
        let (prompt_tx, prompts) = mpsc::unbounded_channel();
        let (code, code_rx) = std::sync::mpsc::sync_channel::<String>(1);
        let (done_tx, done) = oneshot::channel();
        if self.fixture.is_some() {
            // Fixture: always asks for a code; FIXTURE_CODE signs in.
            let (email, code_rx) = (email.to_owned(), code_rx);
            std::thread::spawn(move || {
                let _ = prompt_tx.send(());
                let r = match code_rx.recv_timeout(CODE_WAIT) {
                    Ok(c) if c == FIXTURE_CODE => Ok(email),
                    Ok(_) => {
                        Err(phone_use_ios_sign::SignError::Developer("Incorrect verification code".to_owned().into()))
                    }
                    Err(_) => Err(phone_use_ios_sign::SignError::Developer("No verification code".to_owned().into())),
                };
                let _ = done_tx.send(Ok(r));
            });
        } else {
            let account = self.account.clone();
            let current = self.generation.clone();
            let (email, password) = (email.to_owned(), password.to_owned());
            tokio::task::spawn_blocking(move || {
                let two_factor = move |_: phone_use_ios_sign::TwoFactorRequest| {
                    prompt_tx.send(()).map_err(|_| "Sign-in cancelled".to_owned())?;
                    match code_rx.recv_timeout(CODE_WAIT) {
                        Ok(code) => Ok(phone_use_ios_sign::TwoFactorAction::SubmitCode(code)),
                        Err(_) => Err("No verification code was entered".to_owned()),
                    }
                };
                // plume's login future isn't Send: run it on this thread (as v1's re-signing does).
                let r = tokio::runtime::Handle::current().block_on(tokio::time::timeout(
                    CODE_WAIT + LOGIN_WAIT * 2,
                    account.login_guarded(&email, &password, two_factor, || {
                        let current = current.lock().unwrap();
                        (*current == generation).then_some(current)
                    }),
                ));
                let _ = done_tx.send(r);
            });
        }
        let flow = Flow { code, prompts, done, expires: Instant::now() + CODE_WAIT, generation };
        self.wait(flow).await
    }

    /// `POST /api/apple/code`
    pub async fn code(&self, input: &Value) -> Result<Value, ApiError> {
        let fields = input.as_object().ok_or_else(|| ApiError::new(400, "Invalid verification code request"))?;
        if fields.keys().any(|k| k != "code") {
            return Err(ApiError::new(400, "Invalid verification code request"));
        }
        let code: String = input["code"].as_str().unwrap_or("").chars().filter(|c| !c.is_whitespace()).collect();
        if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
            return Err(ApiError::new(400, "Enter the 6-digit verification code"));
        }
        let _busy = self.busy.try_lock().map_err(|_| ApiError::new(409, "A sign-in is already in progress"))?;
        let flow = self
            .pending_code()
            .then(|| self.pending.lock().unwrap().take())
            .flatten()
            .ok_or_else(|| ApiError::new(409, "No sign-in is waiting for a verification code; sign in again"))?;
        flow.code
            .try_send(code)
            .map_err(|_| ApiError::new(409, "The sign-in is no longer waiting for a code; sign in again"))?;
        self.wait(flow).await
    }

    /// The login's next step: a code prompt (kept pending), its result, or a timeout.
    async fn wait(&self, mut flow: Flow) -> Result<Value, ApiError> {
        enum Step {
            Prompt,
            Done(Result<LoginResult, oneshot::error::RecvError>),
            Timeout,
        }
        let step = tokio::select! {
            Some(()) = flow.prompts.recv() => Step::Prompt,
            r = &mut flow.done => Step::Done(r),
            _ = tokio::time::sleep(LOGIN_WAIT) => Step::Timeout,
        };
        let mut generation = self.generation.lock().unwrap();
        if *generation != flow.generation {
            return Err(ApiError::new(409, phone_use_l10n::tr!("登录已被取消", "Sign-in was cancelled")));
        }
        match step {
            Step::Prompt => {
                flow.expires = Instant::now() + CODE_WAIT;
                *self.pending.lock().unwrap() = Some(flow);
                Ok(json!({"state":"needs_code"}))
            }
            Step::Done(Ok(Ok(Ok(email)))) => {
                if let Some(fixture) = &self.fixture {
                    *fixture.lock().unwrap() = Some(email);
                }
                self.attempts.lock().unwrap().clear();
                eprintln!("{} event=apple_signed_in", chrono::Utc::now().to_rfc3339());
                Ok(json!({"state":"signed_in"}))
            }
            Step::Done(Ok(Ok(Err(e)))) => Err(login_error(&e)),
            Step::Done(Ok(Err(_))) => Err(ApiError::new(504, "The sign-in took too long; sign in again")),
            Step::Done(Err(_)) => Err(ApiError::new(500, "The sign-in stopped unexpectedly; sign in again")),
            Step::Timeout => {
                // No queryable login job exists yet: a failed HTTP waiter revokes this worker's commit permit.
                *generation += 1;
                Err(ApiError::new(504, "Apple did not answer in time; sign in again"))
            }
        }
    }

    /// `POST /api/apple/logout`
    pub async fn logout(&self) -> Result<Value, ApiError> {
        if self.shared && self.fixture.is_none() {
            return Err(ApiError::new(
                409,
                "This gateway uses the Apple ID configured by PHONE_USE_APPLE_ACCOUNT_DIR; sign out where it is managed",
            ));
        }
        {
            let mut generation = self.generation.lock().unwrap();
            *generation += 1;
            self.pending.lock().unwrap().take();
            if let Some(fixture) = &self.fixture {
                fixture.lock().unwrap().take();
            }
        }
        if self.fixture.is_none() {
            self.account.logout().await.map_err(|e| ApiError::unavailable(sign_error(&e)))?;
        }
        let _ = tokio::fs::remove_dir_all(&self.cache).await;
        Ok(json!({"signedIn": false}))
    }

    fn cache_paths(&self, udid: &str) -> (PathBuf, PathBuf) {
        let key = hex::encode(Sha256::digest(udid.as_bytes()));
        (self.cache.join(format!("{key}.ipa")), self.cache.join(format!("{key}.json")))
    }
    fn read_meta(&self, udid: &str) -> Option<Meta> {
        let (ipa, meta) = self.cache_paths(udid);
        let meta: Meta = serde_json::from_slice(&std::fs::read(meta).ok()?).ok()?;
        (std::fs::metadata(ipa).ok()?.len() == meta.size).then_some(meta)
    }

    /// The signed package for `udid`: its path and size, if it was signed for the current Apple ID.
    pub async fn signed_ipa(&self, udid: &str) -> Option<(PathBuf, u64)> {
        let (email, _) = self.selected().await.ok().flatten()?;
        let meta = self.read_meta(udid).filter(|m| m.email == email)?;
        Some((self.cache_paths(udid).0, meta.size))
    }

    /// Whether a cached package can still be handed out without signing again.
    async fn usable(&self, meta: &Meta, email: &str) -> bool {
        if meta.email != email || meta.expires < now_secs() + RESIGN_BEFORE.as_secs() {
            return false;
        }
        if self.fixture.is_some() {
            return true;
        }
        // Another key signed it (the account directory changed): its certificate may be revoked.
        let keys: Vec<String> = self.account.local_public_keys().iter().map(hex::encode).collect();
        if !meta.cert_keys.is_empty() && !meta.cert_keys.iter().any(|k| keys.contains(k)) {
            return false;
        }
        // This machine's certificate revoked elsewhere: WDA signed with it won't launch.
        let due = self.cert_checked.lock().unwrap().is_none_or(|t| t.elapsed() >= CERT_CHECK_EVERY);
        if due {
            let account = self.account.clone();
            let listed = tokio::task::spawn_blocking(move || {
                tokio::runtime::Handle::current().block_on(tokio::time::timeout(Duration::from_secs(90), async {
                    account.session().await?.own_certificate_listed().await
                }))
            })
            .await;
            match listed {
                Ok(Ok(Ok(Some(false)))) => {
                    eprintln!("{} event=wda_certificate_revoked", chrono::Utc::now().to_rfc3339());
                    return false;
                }
                // Listed, or the check failed (offline, session expired): the cached package is still the best bet.
                Ok(Ok(Ok(_))) => *self.cert_checked.lock().unwrap() = Some(Instant::now()),
                _ => {}
            }
        }
        true
    }

    /// The `wdaSign` service: a package signed for `udid`, from the cache or signed now.
    pub async fn wda_sign(&self, session_id: &str, udid: &str, force: bool) -> Result<Value, String> {
        let disk_generation = self.account.credentials_generation().await.map_err(|e| sign_error(&e))?;
        let Some((email, _)) = self.selected().await? else {
            return Err(format!(
                "{SIGNIN_REQUIRED} Sign in with an Apple ID on the gateway first (iPhones on iOS 26 and earlier need it)"
            ));
        };
        let generation = *self.generation.lock().unwrap();
        let lock = self.signing.lock().unwrap().entry(udid.to_owned()).or_default().clone();
        // Held through publication; a detached blocking worker keeps it until its temporary files are cleaned.
        let guard = lock.lock_owned().await;
        if !force
            && let Some(meta) = self.read_meta(udid)
            && self.usable(&meta, &email).await
        {
            return Ok(meta.result(session_id));
        }
        let (ipa, meta_path) = self.cache_paths(udid);
        std::fs::create_dir_all(&self.cache).map_err(|_| "Could not prepare the WDA cache".to_owned())?;
        let tmp = self.cache.join(format!("{}.signing.ipa", uuid::Uuid::new_v4().simple()));
        let files = SigningFiles { meta: tmp.with_extension("json"), ipa: tmp, _guard: guard };
        let started = Instant::now();
        let fixture = self.fixture.is_some();
        let (account, unsigned, udid, signing_email) =
            (self.account.clone(), self.unsigned.clone(), udid.to_owned(), email.clone());
        #[cfg(test)]
        let hook = self.sign_hook.lock().unwrap().clone();
        let (signed, files) = tokio::task::spawn_blocking(move || {
            // Return ownership of both the lock and files to the publisher. If its future was cancelled, the
            // unused worker result drops them; errors and panics clean up on this thread as well.
            let signed = if fixture {
                fixture_sign(&files.ipa, &udid)
            } else if !unsigned.is_file() {
                Err("The unsigned WDA package is missing on the gateway (PHONE_USE_WDA_UNSIGNED)".into())
            } else {
                english(|| {
                    tokio::runtime::Handle::current().block_on(async {
                        let signing = async {
                            let session = account.session_for(&signing_email).await?;
                            session.ensure_device(&udid, "phone-use").await?;
                            session.sign_ipa(&unsigned, &files.ipa, &udid).await
                        };
                        match tokio::time::timeout(SIGN_TIMEOUT, signing).await {
                            Ok(r) => r.map_err(|e| sign_error(&e)),
                            Err(_) => Err(format!(
                                "WDA signing did not finish within {} minutes (Apple's servers are slow or stuck); try again",
                                SIGN_TIMEOUT.as_secs() / 60
                            )),
                        }
                    })
                })
            }?;
            #[cfg(test)]
            if let Some(hook) = hook {
                hook(&files.ipa);
            }
            Ok::<_, String>((signed, files))
        })
        .await
        .map_err(|_| "The signing task stopped unexpectedly".to_owned())
        .and_then(|result| result)
        .inspect_err(|_| {
            eprintln!(
                "{} event=wda_sign ok=false duration_ms={}",
                chrono::Utc::now().to_rfc3339(),
                started.elapsed().as_millis()
            );
        })?;
        if self.selected().await?.as_ref().map(|(e, _)| e) != Some(&email) {
            return Err(phone_use_l10n::tr!(
                "签名期间 Apple ID 已变化，请重试",
                "The Apple ID changed during signing; try again"
            )
            .to_owned());
        }
        // Hold the account lock through publication so an external login/logout cannot race this check.
        let account_lock = self.account.lock().await.map_err(|e| sign_error(&e))?;
        let disk_current = self.account.generation_locked(&account_lock).map_err(|e| sign_error(&e))?;
        let current = self.generation.lock().unwrap();
        if *current != generation || disk_current != disk_generation {
            return Err(phone_use_l10n::tr!(
                "签名期间 Apple ID 已变化，请重试",
                "The Apple ID changed during signing; try again"
            )
            .to_owned());
        }
        let bytes = std::fs::read(&files.ipa).map_err(|_| "Could not read the signed WDA package".to_owned())?;
        let meta = Meta {
            email,
            team: signed.team_id,
            bundle_id: signed.bundle_id,
            expires: signed.profile.expires.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs(),
            size: bytes.len() as u64,
            sha256: hex::encode(Sha256::digest(&bytes)),
            cert_keys: signed
                .profile
                .certificates
                .iter()
                .filter_map(|c| phone_use_ios_sign::certificate_public_key(c))
                .map(hex::encode)
                .collect(),
        };
        let stored = std::fs::write(&files.meta, serde_json::to_vec(&meta).unwrap_or_default())
            .and_then(|_| std::fs::rename(&files.ipa, &ipa))
            .and_then(|_| std::fs::rename(&files.meta, &meta_path));
        if stored.is_err() {
            return Err("Could not store the signed WDA package".into());
        }
        if signed.new_certificate {
            eprintln!(
                "{} event=wda_certificate_created revoked_old={}",
                chrono::Utc::now().to_rfc3339(),
                signed.revoked_certificate
            );
        }
        *self.cert_checked.lock().unwrap() = Some(Instant::now());
        eprintln!(
            "{} event=wda_sign ok=true duration_ms={}",
            chrono::Utc::now().to_rfc3339(),
            started.elapsed().as_millis()
        );
        Ok(meta.result(session_id))
    }
}

/// A dummy package in fixture mode, different on every signing.
fn fixture_sign(out: &Path, udid: &str) -> Result<phone_use_ios_sign::Signed, String> {
    let body = format!("PK\u{3}\u{4}fixture-wda {udid} {}", uuid::Uuid::new_v4());
    std::fs::write(out, body).map_err(|_| "Could not write the fixture package".to_owned())?;
    Ok(phone_use_ios_sign::Signed {
        team_id: FIXTURE_TEAM.into(),
        bundle_id: format!("com.facebook.WebDriverAgentRunner.xctrunner.{FIXTURE_TEAM}"),
        profile: phone_use_ios_sign::Profile {
            expires: SystemTime::now() + Duration::from_secs(7 * 24 * 3600),
            devices: vec![udid.to_owned()],
            get_task_allow: true,
            application_identifier: String::new(),
            certificates: vec![],
        },
        new_certificate: false,
        revoked_certificate: false,
    })
}

fn login_error(e: &phone_use_ios_sign::SignError) -> ApiError {
    use phone_use_ios_sign::SignError as E;

    match e {
        E::Transient(_) | E::AccountBusy => {
            ApiError::unavailable("Apple's sign-in service is unavailable right now; try again later")
        }
        E::LoginSuperseded => {
            ApiError::new(409, "The same Apple ID was signed in again elsewhere meanwhile; sign in again if needed")
        }
        E::AnisetteOriginUnknown | E::AnisetteOriginMismatch { .. } => {
            ApiError::unavailable("Anisette origin needs confirmation or reprovisioning on the gateway")
        }
        E::Io(_) => ApiError::unavailable("Could not save the Apple ID on the gateway"),
        _ => ApiError::new(400, "Apple rejected the sign-in (wrong password or verification code?); sign in again."),
    }
}

/// A signing failure as the `wdaSign` error: sign-in problems carry [`SIGNIN_REQUIRED`].
fn sign_error(e: &phone_use_ios_sign::SignError) -> String {
    use phone_use_ios_sign::SignError as E;

    match e {
        E::NotLoggedIn => format!("{SIGNIN_REQUIRED} Sign in with an Apple ID on the gateway first"),
        E::SessionInvalid(_) => format!("{SIGNIN_REQUIRED} The Apple ID session expired; sign in again"),
        E::NoTeam => "Apple: the Apple ID has no usable development team".to_owned(),
        E::Transient(_) | E::AccountBusy => "Apple's services are unavailable right now; try again later".into(),
        E::Io(_) => "Signing WDA failed on the gateway".into(),
        _ => format!("Apple signing failed ({})", e.code()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const UDID: &str = "00008110-001234567890001E";

    fn fixture(dir: &Path) -> Apple {
        Apple::new(dir, "scope", AppleConfig { fixture: true, ..Default::default() })
    }

    #[tokio::test(start_paused = true)]
    async fn p2_http_timeout_revokes_late_login_commit() {
        let dir = tempfile::tempdir().unwrap();
        let a = fixture(dir.path());
        let (code, _code_rx) = std::sync::mpsc::sync_channel(1);
        let (_prompts, prompts) = mpsc::unbounded_channel();
        let (done, result) = oneshot::channel();
        let flow = Flow { code, prompts, done: result, expires: Instant::now() + CODE_WAIT, generation: 0 };
        assert_eq!(a.wait(flow).await.unwrap_err().status, 504);
        assert_ne!(*a.generation.lock().unwrap(), 0, "late worker must lose commit eligibility");
        assert!(done.send(Ok(Ok("late@example.com".into()))).is_err());
        assert_eq!(a.status().await, json!({"signedIn":false}));
    }

    #[test]
    fn p2_apple_errors_never_return_upstream_secrets() {
        for error in [
            phone_use_ios_sign::SignError::Transient("https://internal/SECRET?token=SECRET".into()),
            phone_use_ios_sign::SignError::SessionInvalid("SECRET@example.com".into()),
            phone_use_ios_sign::SignError::AnisetteOriginMismatch {
                recorded: "https://internal/SECRET?token=SECRET".into(),
                configured: "https://internal/SECRET".into(),
            },
        ] {
            assert!(!login_error(&error).message.contains("SECRET"));
            assert!(!sign_error(&error).contains("SECRET"));
        }
    }

    #[tokio::test]
    async fn p2_signing_checks_disk_generation_before_publication() {
        let dir = tempfile::tempdir().unwrap();
        let a = Arc::new(fixture(dir.path()));
        *a.fixture.as_ref().unwrap().lock().unwrap() = Some("a@example.com".into());
        a.account.credentials_generation().await.unwrap();
        let account_dir = a.account.dir.clone();
        *a.sign_hook.lock().unwrap() = Some(Arc::new(move |_| {
            std::fs::write(account_dir.join("accounts.json"), br#"{"selected_account":"a@example.com","accounts":{}}"#)
                .unwrap();
        }));
        assert!(a.wda_sign("s1", UDID, true).await.is_err());
        assert!(a.read_meta(UDID).is_none());
        assert_eq!(std::fs::read_dir(&a.cache).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn logout_cancels_a_login_already_waiting_for_apple() {
        let dir = tempfile::tempdir().unwrap();
        let a = fixture(dir.path());
        a.login(&json!({"email":"a@example.com","password":"pw"})).await.unwrap();
        let flow = a.pending.lock().unwrap().take().unwrap();
        flow.code.try_send(FIXTURE_CODE.to_owned()).unwrap();
        // The code is already handed to the worker; dropping pending no longer cancels it.
        a.logout().await.unwrap();
        let e = a.wait(flow).await.unwrap_err();
        assert_eq!(e.status, 409);
        assert_eq!(a.status().await, json!({"signedIn": false}));
        assert!(!a.pending_code());
    }

    #[tokio::test]
    async fn signing_rejects_an_account_changed_before_publication() {
        let dir = tempfile::tempdir().unwrap();
        let a = Arc::new(fixture(dir.path()));
        *a.fixture.as_ref().unwrap().lock().unwrap() = Some("a@example.com".into());
        let weak = Arc::downgrade(&a);
        *a.sign_hook.lock().unwrap() = Some(Arc::new(move |_| {
            let a = weak.upgrade().unwrap();
            *a.fixture.as_ref().unwrap().lock().unwrap() = Some("b@example.com".into());
        }));
        let e = a.wda_sign("s1", UDID, true).await.unwrap_err();
        assert!(e.contains("changed") || e.contains("变化"), "{e}");
        assert!(a.read_meta(UDID).is_none());
        assert_eq!(std::fs::read_dir(&a.cache).unwrap().count(), 0);
        a.sign_hook.lock().unwrap().take();
        a.wda_sign("s1", UDID, true).await.unwrap();
        assert_eq!(a.read_meta(UDID).unwrap().email, "b@example.com");
    }

    #[tokio::test]
    async fn a_cancelled_signing_cleans_its_temporary_files_when_the_worker_finishes() {
        let dir = tempfile::tempdir().unwrap();
        let a = Arc::new(fixture(dir.path()));
        *a.fixture.as_ref().unwrap().lock().unwrap() = Some("a@example.com".into());
        let (started, ready) = oneshot::channel();
        let started = StdMutex::new(Some(started));
        let (release, resume) = std::sync::mpsc::sync_channel(1);
        let resume = StdMutex::new(resume);
        *a.sign_hook.lock().unwrap() = Some(Arc::new(move |path| {
            started.lock().unwrap().take().unwrap().send(path.to_owned()).unwrap();
            resume.lock().unwrap().recv_timeout(Duration::from_secs(10)).unwrap();
        }));
        let signing = {
            let a = a.clone();
            tokio::spawn(async move { a.wda_sign("s1", UDID, true).await })
        };
        let tmp = ready.await.unwrap();
        assert!(tmp.is_file());
        signing.abort();
        assert!(signing.await.unwrap_err().is_cancelled());
        release.send(()).unwrap();
        let lock = a.signing.lock().unwrap().get(UDID).unwrap().clone();
        let _guard = tokio::time::timeout(Duration::from_secs(5), lock.lock_owned()).await.unwrap();
        assert!(!tmp.exists());
        assert!(!a.cache_paths(UDID).0.exists());
        assert!(a.read_meta(UDID).is_none());
        assert_eq!(std::fs::read_dir(&a.cache).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn fixture_login_needs_a_code_and_then_signs_in() {
        let dir = tempfile::tempdir().unwrap();
        let a = fixture(dir.path());
        assert_eq!(a.status().await, json!({"signedIn": false}));
        let r = a.login(&json!({"email":"a@example.com","password":"pw"})).await.unwrap();
        assert_eq!(r, json!({"state":"needs_code"}));
        assert_eq!(a.status().await["pending"], "code");
        assert_eq!(a.code(&json!({"code":"12"})).await.unwrap_err().status, 400);
        assert_eq!(a.code(&json!({"code":"123 456"})).await.unwrap(), json!({"state":"signed_in"}));
        assert_eq!(a.status().await, json!({"signedIn": true, "email": "a@example.com", "team": FIXTURE_TEAM}));
        assert_eq!(a.code(&json!({"code":"123456"})).await.unwrap_err().status, 409);
        // A wrong code fails the sign-in.
        a.login(&json!({"email":"b@example.com","password":"pw"})).await.unwrap();
        assert_eq!(a.code(&json!({"code":"000000"})).await.unwrap_err().status, 400);
        assert!(a.status().await.get("pending").is_none());
        a.logout().await.unwrap();
        assert_eq!(a.status().await, json!({"signedIn": false}));
    }

    #[tokio::test]
    async fn login_requests_are_validated_and_rate_limited() {
        let dir = tempfile::tempdir().unwrap();
        let a = fixture(dir.path());
        for bad in [
            json!({"email":"x","password":"p"}),
            json!({"email":"a@b","password":""}),
            json!({"email":"a@b","password":"p","x":1}),
        ] {
            assert_eq!(a.login(&bad).await.unwrap_err().status, 400, "{bad}");
        }
        for _ in 0..LOGIN_LIMIT {
            a.login(&json!({"email":"a@b","password":"p"})).await.unwrap();
        }
        let e = a.login(&json!({"email":"a@b","password":"p"})).await.unwrap_err();
        assert_eq!(e.status, 429);
    }

    #[tokio::test]
    async fn wda_sign_requires_sign_in_then_caches_per_device() {
        let dir = tempfile::tempdir().unwrap();
        let a = fixture(dir.path());
        let e = a.wda_sign("s1", UDID, false).await.unwrap_err();
        assert!(e.starts_with(SIGNIN_REQUIRED), "{e}");
        a.login(&json!({"email":"a@example.com","password":"pw"})).await.unwrap();
        a.code(&json!({"code":FIXTURE_CODE})).await.unwrap();
        let first = a.wda_sign("s1", UDID, false).await.unwrap();
        assert_eq!(first["url"], "/api/sessions/s1/wda.ipa");
        assert!(first["bundleId"].as_str().unwrap().ends_with(FIXTURE_TEAM));
        assert!(first["expiresAt"].as_str().unwrap().ends_with('Z'));
        let (path, size) = a.signed_ipa(UDID).await.unwrap();
        assert_eq!(std::fs::read(path).unwrap().len() as u64, size);
        assert_eq!(first["size"], size);
        // Cached; forced signs again.
        assert_eq!(a.wda_sign("s2", UDID, false).await.unwrap()["sha256"], first["sha256"]);
        let forced = a.wda_sign("s2", UDID, true).await.unwrap();
        assert_ne!(forced["sha256"], first["sha256"]);
        // Expiring within a day: signed again.
        let (_, meta_path) = a.cache_paths(UDID);
        let mut meta = a.read_meta(UDID).unwrap();
        meta.expires = now_secs() + 3600;
        std::fs::write(&meta_path, serde_json::to_vec(&meta).unwrap()).unwrap();
        assert_ne!(a.wda_sign("s2", UDID, false).await.unwrap()["sha256"], forced["sha256"]);
        // Another device has none yet; signing out drops the cache.
        assert!(a.signed_ipa("00008110-0012345678900002").await.is_none());
        a.logout().await.unwrap();
        assert!(a.signed_ipa(UDID).await.is_none());
    }

    #[tokio::test]
    async fn real_account_reads_v1_files_and_refuses_to_sign_out_a_shared_one() {
        let dir = tempfile::tempdir().unwrap();
        let shared = dir.path().join("v1-account");
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::write(
            shared.join("accounts.json"),
            json!({"selected_account":"v1@example.com","accounts":{"v1@example.com":{
                "email":"v1@example.com","first_name":"V","adsid":"A","xcode_gs_token":"T","team_id":"TEAM123"}}})
            .to_string(),
        )
        .unwrap();
        let a = Apple::new(dir.path(), "scope", AppleConfig { account_dir: Some(shared), ..Default::default() });
        assert_eq!(a.status().await, json!({"signedIn": true, "email": "v1@example.com", "team": "TEAM123"}));
        assert_eq!(a.logout().await.unwrap_err().status, 409);
        let own = Apple::new(dir.path(), "scope", AppleConfig::default());
        assert_eq!(own.status().await, json!({"signedIn": false}));
        let e = own.wda_sign("s", UDID, false).await.unwrap_err();
        assert!(e.starts_with(SIGNIN_REQUIRED), "{e}");
    }
}
