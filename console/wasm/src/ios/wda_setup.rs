//! `IosSetup`: the device-level steps WebDriverAgent needs on iOS 17–26, where the page's `IosSession` (iOS 27+,
//! no WDA) doesn't open: the developer disk image, installing the signed runner, launching it in the background
//! and finding one already running. No `IosExecutor` behind it, only the WebUSB provider and, while needed, a
//! CoreDevice tunnel (opened on first use; the phone serves one CoreDeviceProxy at a time, so `closeTunnel()` it
//! before anything else opens one).
//!
//! ```js
//! const setup = await phone.openSetup({});                  // IosDevice: pairs if needed
//! // fetchFile(path, dir): bytes of `path` in the upstream DDI directory `dir`
//! // ("Xcode_iOS_DDI_Personalized" on iOS 17–18, "Xcode_iOS_DDI_Cryptex" on iOS 26+), through the gateway
//! // signTss(body: Uint8Array): the text gs.apple.com answers that XML body with, through the gateway
//! const mounted = await setup.ensureDdi(fetchFile, signTss, () => log("mounting")); // version | null
//! const app = await setup.appInstalled(bundleId, { teamId });  // {installed, version?, profile?, …}
//! if (!app.installed || app.profile?.expiresMs < Date.now() + day) {
//!   await setup.installIpa(ipaBytes, (f) => log(`${Math.round(f * 100)}%`));
//! }
//! const running = await setup.processes(bundleId);          // [{pid, executable, started}]: adopt one of these,
//! const pid = running[0]?.pid ?? await setup.launchInBackground(bundleId, { USE_PORT: "8100" }); // or launch
//! await setup.closeTunnel();
//! ```

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use js_sys::{Array, Promise, Uint8Array};
use phone_use_ios_device::{Device, Tunnel, ddi};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::future_to_promise;

use super::pairing::MuxProvider;
use crate::js;

struct Inner {
    device: Device,
    product_version: String,
    tunnel: tokio::sync::Mutex<Option<Tunnel>>,
    /// set by `close()`: every later call fails instead of opening a new tunnel
    closed: Cell<bool>,
}

impl Inner {
    fn major(&self) -> u32 {
        self.product_version.split('.').next().and_then(|m| m.parse().ok()).unwrap_or(0)
    }

    /// Runs `f` on the tunnel, opened now when there is none; a failed call drops it (the next one opens a fresh
    /// tunnel: a dropped USB connection, a phone that restarted)
    async fn with_tunnel<T>(
        &self,
        f: impl AsyncFnOnce(&mut Tunnel) -> phone_use_ios_device::Result<T>,
    ) -> Result<T, JsValue> {
        if self.closed.get() {
            return Err(js::error("iOS setup closed"));
        }
        let mut guard = self.tunnel.lock().await;
        // closed while this call waited for the lock: a tunnel opened now would outlive the setup
        if self.closed.get() {
            return Err(js::error("iOS setup closed"));
        }
        if guard.is_none() {
            *guard = Some(self.device.open_tunnel().await.map_err(|e| js::error(e.to_string()))?);
        }
        let result = f(guard.as_mut().expect("opened above")).await;
        if result.is_err()
            && let Some(t) = guard.take()
        {
            t.close().await;
        }
        result.map_err(|e| js::error(e.to_string()))
    }

    async fn close_tunnel(&self) {
        if let Some(t) = self.tunnel.lock().await.take() {
            t.close().await;
        }
    }

    fn check_open(&self) -> Result<(), JsValue> {
        if self.closed.get() { Err(js::error("iOS setup closed")) } else { Ok(()) }
    }
}

/// Developer disk image, app install and background launch on one phone (see the module docs)
#[wasm_bindgen]
pub struct IosSetup {
    inner: Rc<Inner>,
}

impl IosSetup {
    pub(crate) fn new(provider: MuxProvider, udid: String, product_version: String) -> Self {
        Self {
            inner: Rc::new(Inner {
                device: Device::with_provider(udid, Arc::new(provider)),
                product_version,
                tunnel: tokio::sync::Mutex::new(None),
                closed: Cell::new(false),
            }),
        }
    }
}

fn err(e: impl std::fmt::Display) -> JsValue {
    js::error(e.to_string())
}

/// Calls the page's `fetch_file(path, dir)` and reads the bytes it resolves to
async fn fetch(fetch_file: &JsValue, path: &str, dir: &str) -> Result<Vec<u8>, String> {
    let bytes = async { js::resolved(js::apply(fetch_file, &JsValue::UNDEFINED, &[path.into(), dir.into()])?).await }
        .await
        .map_err(|e| format!("{dir}/{path}: {}", js::message(&e)))?;
    Ok(Uint8Array::new(&bytes).to_vec())
}

/// Sends a TSS request through the page's `sign_tss(body)` (the text Apple answers) and reads Apple's answer
async fn sign(sign_tss: &JsValue, request: phone_use_ios_device::TSSRequest) -> Result<plist::Value, String> {
    let body = Uint8Array::from(request.body().as_slice());
    let reply = js::resolved(js::apply(sign_tss, &JsValue::UNDEFINED, &[body.into()]).map_err(|e| js::message(&e))?)
        .await
        .map_err(|e| js::message(&e))?;
    phone_use_ios_device::TSSRequest::parse_response(&reply.as_string().unwrap_or_default()).map_err(|e| e.to_string())
}

#[wasm_bindgen]
impl IosSetup {
    /// The phone's iOS version (`"18.6.2"`)
    #[wasm_bindgen(getter, js_name = productVersion)]
    pub fn product_version(&self) -> String {
        self.inner.product_version.clone()
    }

    /// The upstream directory of the developer disk image this phone takes: `"Xcode_iOS_DDI_Personalized"`
    /// (iOS 17–18, mounted through lockdown's mobile_image_mounter) or `"Xcode_iOS_DDI_Cryptex"` (iOS 26+, cryptexd)
    #[wasm_bindgen(getter, js_name = ddiDirectory)]
    pub fn ddi_directory(&self) -> String {
        ddi::directory(ddi::legacy(self.inner.major())).into()
    }

    /// Mounts the developer disk image if the phone has none (WDA's background launch and testmanagerd need it; it
    /// is gone after each restart). Picks the image by iOS version ([`Self::ddi_directory`]):
    /// `fetch_file(path, dir)` resolves to the bytes of `path` in that upstream directory (`BuildManifest.plist`,
    /// `Image.dmg`, `Image.dmg.trustcache`, and for the cryptex image the payloads its manifest names);
    /// `sign_tss(body)` to the text Apple's TSS controller answers that XML body with. `on_mount()` (optional) is
    /// called when a mount starts. Resolves to what was mounted (the cryptex version, or `"personalized"`), or
    /// `null` when an image was mounted already. After a mount the tunnel is reopened on next use: one opened
    /// before doesn't list the image's services (dtservicehub)
    #[wasm_bindgen(js_name = ensureDdi)]
    pub fn ensure_ddi(&self, fetch_file: JsValue, sign_tss: JsValue, on_mount: JsValue) -> Promise {
        let inner = self.inner.clone();
        future_to_promise(async move {
            inner.check_open()?;
            let legacy = ddi::legacy(inner.major());
            let dir = ddi::directory(legacy);
            let mounted = if legacy {
                if inner.device.legacy_ddi_mounted().await.map_err(err)? {
                    return Ok(JsValue::NULL);
                }
                let _ = js::apply(&on_mount, &JsValue::UNDEFINED, &[]);
                let [manifest, image, trustcache] = ddi::PERSONALIZED_FILES;
                let manifest = fetch(&fetch_file, manifest, dir).await.map_err(err)?;
                let image = fetch(&fetch_file, image, dir).await.map_err(err)?;
                let trustcache = fetch(&fetch_file, trustcache, dir).await.map_err(err)?;
                inner
                    .device
                    .mount_legacy_ddi_with(image, trustcache, &manifest, |r| async move { sign(&sign_tss, r).await })
                    .await
                    .map_err(err)?;
                "personalized".to_owned()
            } else {
                if inner.with_tunnel(async |t| t.ddi_mounted().await).await?.is_some() {
                    return Ok(JsValue::NULL);
                }
                let _ = js::apply(&on_mount, &JsValue::UNDEFINED, &[]);
                let manifest = fetch(&fetch_file, "BuildManifest.plist", dir).await.map_err(err)?;
                let assets =
                    phone_use_ios_device::Cryptex1Assets::load_with(&manifest, |path| {
                        let fetch_file = fetch_file.clone();
                        async move {
                            fetch(&fetch_file, &path, dir).await.map_err(idevice::IdeviceError::UnexpectedResponse)
                        }
                    })
                    .await
                    .map_err(|e| err(format!("developer disk image files: {e}")))?;
                inner.with_tunnel(async |t| t.mount_ddi_with(&assets, |r| sign(&sign_tss, r)).await).await?
            };
            inner.close_tunnel().await;
            Ok(mounted.into())
        })
    }

    /// Whether `bundle_id` is installed: `{installed: false}` or `{installed: true, bundleId, name, version, build,
    /// path, signerIdentity, profile}`, `profile` being the provisioning profile it was installed with on this phone
    /// (`{name, uuid, teamId, appId, expiresMs, devices}`, `expiresMs` for `new Date()`; the app no longer launches
    /// after it) or `null` when none is found. `options.teamId` (optional) only takes that team's profiles
    #[wasm_bindgen(js_name = appInstalled)]
    pub fn app_installed(&self, bundle_id: String, options: JsValue) -> Promise {
        let inner = self.inner.clone();
        let team = Some(js::text(&options, "teamId")).filter(|t| !t.is_empty());
        future_to_promise(async move {
            inner.check_open()?;
            let Some(app) = inner.device.installed_app(&bundle_id).await.map_err(err)? else {
                return Ok(js::obj(&[("installed", false.into())]));
            };
            let profile = match inner.device.app_profile(&bundle_id, team.as_deref()).await {
                Ok(p) => js::to_value(&p),
                // misagent refusing doesn't make the app less installed
                Err(e) => {
                    web_sys::console::warn_1(&format!("reading provisioning profiles failed: {e}").into());
                    JsValue::NULL
                }
            };
            let out = js::to_value(&app);
            js::set(&out, "installed", &true.into());
            js::set(&out, "profile", &profile);
            Ok(out)
        })
    }

    /// Installs (or replaces) the app in `ipa` (an .ipa's bytes): AFC upload to PublicStaging, then
    /// installation_proxy. `on_progress(fraction)` (optional) gets 0..1 (the upload is the first half). Resolves to
    /// the bundle ID read from the package
    #[wasm_bindgen(js_name = installIpa)]
    pub fn install_ipa(&self, ipa: Uint8Array, on_progress: JsValue) -> Promise {
        let inner = self.inner.clone();
        let ipa = ipa.to_vec();
        future_to_promise(async move {
            inner.check_open()?;
            let progress = |f: f64| {
                if on_progress.is_function() {
                    let _ = js::apply(&on_progress, &JsValue::UNDEFINED, &[f.into()]);
                }
            };
            let bundle_id = inner.device.install_ipa(&ipa, progress).await.map_err(err)?;
            Ok(bundle_id.into())
        })
    }

    /// Launches `bundle_id` in the background (DVT processcontrol over the tunnel; works on a locked phone), ending
    /// a running instance first, with `env` (an object of strings) as its environment. Resolves to its pid. A
    /// refusal (untrusted developer, revoked certificate) rejects with "…NSError code …"
    #[wasm_bindgen(js_name = launchInBackground)]
    pub fn launch_in_background(&self, bundle_id: String, env: JsValue) -> Promise {
        let inner = self.inner.clone();
        let env: Vec<(String, String)> = if env.is_object() {
            js_sys::Object::entries(&env.into())
                .iter()
                .filter_map(|pair| {
                    let pair = Array::from(&pair);
                    Some((pair.get(0).as_string()?, pair.get(1).as_string()?))
                })
                .collect()
        } else {
            Vec::new()
        };
        future_to_promise(async move {
            let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
            let pid = inner.with_tunnel(async |t| t.launch_in_background(&bundle_id, &env).await).await?;
            Ok(JsValue::from(pid as f64))
        })
    }

    /// The phone's running processes, `[{pid, executable, started}]` (`started`: when it started as the phone says,
    /// a text that differs for another process later given the same pid; `null` when not given). With `bundle_id`,
    /// only the processes running from that app's install directory (none when it isn't installed): how a
    /// background WDA launched earlier is found again (match its pid and `started` against what was recorded)
    pub fn processes(&self, bundle_id: Option<String>) -> Promise {
        let inner = self.inner.clone();
        future_to_promise(async move {
            inner.check_open()?;
            let app_path = match &bundle_id {
                Some(b) => match inner.device.installed_app(b).await.map_err(err)?.and_then(|a| a.path) {
                    Some(p) => Some(p),
                    None => return Ok(Array::new().into()),
                },
                None => None,
            };
            let (procs, starts) = inner
                .with_tunnel(async |t| {
                    let procs = t.processes().await?;
                    // what tells a process from a later one with the same pid; without it only the pid is known
                    let starts = t.process_starts().await.unwrap_or_default();
                    Ok((procs, starts))
                })
                .await?;
            let out = Array::new();
            for (pid, executable) in phone_use_ios_device::apps::processes_in(&procs, app_path.as_deref()) {
                let started = starts.get(&pid).cloned().map_or(JsValue::NULL, JsValue::from);
                out.push(&js::obj(&[
                    ("pid", (pid as f64).into()),
                    ("executable", executable.into()),
                    ("started", started),
                ]));
            }
            Ok(out.into())
        })
    }

    /// Sends process `pid` a signal (9 ends it) through CoreDevice AppService
    pub fn signal(&self, pid: f64, signal: u32) -> Promise {
        let inner = self.inner.clone();
        future_to_promise(async move {
            inner.with_tunnel(async |t| t.signal(pid as u64, signal).await).await?;
            Ok(JsValue::UNDEFINED)
        })
    }

    /// Closes the tunnel (the next call needing it opens a new one): do it before anything else opens one
    #[wasm_bindgen(js_name = closeTunnel)]
    pub fn close_tunnel(&self) -> Promise {
        let inner = self.inner.clone();
        future_to_promise(async move {
            inner.close_tunnel().await;
            Ok(JsValue::UNDEFINED)
        })
    }

    /// Closes the tunnel and refuses further calls (the USB session itself belongs to the `IosDevice`)
    pub fn close(&self) -> Promise {
        let inner = self.inner.clone();
        inner.closed.set(true);
        future_to_promise(async move {
            inner.close_tunnel().await;
            Ok(JsValue::UNDEFINED)
        })
    }
}
