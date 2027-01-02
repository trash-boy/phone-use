//! Every environment variable of this project, in one place: the code reads them through these names, and the
//! tests below keep the list, the code and the documentation in step (a name only in the code, or a setting the
//! configuration page doesn't mention, fails them).
//!
//! `PHONE_USE_*` names are used in settings files (`~/.config/phone-use/env`), services and scripts.
//! The unprefixed ones (`IPHONE_UDID`, `SCREEN_W`, `BARK_KEY`…) and `ICTL_*` come from earlier versions.
//! System and other programs' variables (`HOME`, `PATH`, `XDG_*`, `CODEX_HOME`…) aren't listed.

/// What a variable is for, which says where it is documented
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The user's setting: on the configuration page (website/guide/configuration.md, and the English one)
    Setting,
    /// Where notifications go: on the notifications page
    Notify,
    /// An experiment that is off by default: in docs/architecture.md
    Experiment,
    /// Set by this program for a command it starts (`task run`, the control page's agent), read by
    /// `phone-use` inside it
    Given,
    /// Build and release inputs: source revision, publisher and signing configuration
    /// (docs/dev/release-updates.md)
    Build,
    /// For diagnostics and tests only
    Dev,
}

/// One variable: its name, what it is for, and whether `packaging/env.example` (the settings file's template)
/// lists it
#[derive(Debug, Clone, Copy)]
pub struct Var {
    pub name: &'static str,
    pub kind: Kind,
    pub in_settings_file: bool,
}

pub const WIFI_ONLY: &str = "PHONE_USE_WIFI_ONLY";
pub const MANAGE_USBMUXD: &str = "PHONE_USE_MANAGE_USBMUXD";

/// `1` when the browser gateway runs `setup` for the phone it relays: the phone part of the guide
/// (pair, Developer Mode, Apple ID, sign and install WDA) reads its answers from the gateway's pipe.
/// The rest of the guide (language, proxy, background services, MCP registration) does not apply in
/// the gateway's container and still needs a terminal.
pub const REMOTE_SETUP: &str = "PHONE_USE_REMOTE_SETUP";

pub const USBMUXD_BIN: &str = "PHONE_USE_USBMUXD_BIN";

pub const CAPTURE_POLICY: &str = "PHONE_USE_CAPTURE_POLICY";

pub const LOW_LATENCY: &str = "PHONE_USE_LOW_LATENCY";

/// Absolute path to the optional Android 14+ window reader loaded by the native daemon.
pub const ANDROID_UI_DEX: &str = "PHONE_USE_ANDROID_UI_DEX";

/// Milliseconds each iOS 27 accessibility (remoteAXService) request may take, instead of 2 s: the browser gateway
/// raises it for the phones it relays
pub const AX_REQUEST_TIMEOUT_MS: &str = "PHONE_USE_AX_REQUEST_TIMEOUT_MS";

/// `1` skips DisplayService audio setup when testing native iOS 27 HID with video alone.
pub const IOS_EXPERIMENTAL_VIDEO_ONLY: &str = "PHONE_USE_IOS_EXPERIMENTAL_VIDEO_ONLY";

pub const SIGNING_ROOT: &str = "PHONE_USE_SIGNING_ROOT";

pub const SIGNING_LEGACY_DATA_ROOT: &str = "PHONE_USE_SIGNING_LEGACY_DATA_ROOT";

pub const XCTEST_REPORT_ACTIVITIES: &str = "PHONE_USE_XCTEST_REPORT_ACTIVITIES";

// the device and the daemon
pub const UDID: &str = "IPHONE_UDID";
pub const SCREEN_W: &str = "SCREEN_W";
pub const SCREEN_H: &str = "SCREEN_H";
pub const RESIGN_CHECK_HOURS: &str = "RESIGN_CHECK_HOURS";
pub const RESIGN_MIN_DAYS: &str = "RESIGN_MIN_DAYS";
pub const OFFLINE_ALERT_MIN: &str = "OFFLINE_ALERT_MIN";
pub const DATA_DIR: &str = "PHONE_USE_DATA_DIR";
pub const SOCKET: &str = "PHONE_USE_SOCKET";
pub const LOG: &str = "PHONE_USE_LOG";
pub const ANISETTE_URL: &str = "PHONE_USE_ANISETTE_URL";
pub const DDI_URL: &str = "PHONE_USE_DDI_URL";
pub const DDI_DIR: &str = "PHONE_USE_DDI_DIR";
pub const FFMPEG: &str = "PHONE_USE_FFMPEG";
pub const WDA_UNSIGNED: &str = "PHONE_USE_WDA_UNSIGNED";
/// The browser gateway: an existing account directory (v1's `<data dir>/account`) whose Apple ID signs WDA for every
/// access account, instead of the one signed in on the gateway's page
pub const APPLE_ACCOUNT_DIR: &str = "PHONE_USE_APPLE_ACCOUNT_DIR";
/// `1`: the browser gateway fakes the Apple ID and WDA signing (contract tests); never set it in production
pub const FIXTURE_WDA_SIGN: &str = "PHONE_USE_FIXTURE_WDA_SIGN";
/// How iOS 27 and later are driven: `auto` (the default: natively, without WDA), `native`, `wda`
pub const IOS_BACKEND: &str = "PHONE_USE_IOS_BACKEND";
/// Read by `phone_use_l10n` (below this crate), so its name is kept there
pub const LANG: &str = phone_use_l10n::ENV;
/// Enable developer tools.
pub const DEV_TOOLS: &str = "PHONE_USE_DEV_TOOLS";
/// Advertise permanent legacy MCP names instead of canonical names (exactly `1`).
pub const LEGACY_TOOL_NAMES: &str = "PHONE_USE_LEGACY_TOOL_NAMES";

// notifications
pub const TG_BOT_TOKEN: &str = "TG_BOT_TOKEN";
pub const TG_CHAT_ID: &str = "TG_CHAT_ID";
pub const BARK_SERVER: &str = "BARK_SERVER";
pub const BARK_KEY: &str = "BARK_KEY";

// the control page
pub const CONSOLE_DIR: &str = "PHONE_USE_CONSOLE_DIR";
pub const VIEWER_PORT: &str = "PHONE_USE_VIEWER_PORT";
pub const VIEWER_LAN: &str = "PHONE_USE_VIEWER_LAN";
pub const VIEWER_LAN_HOSTS: &str = "PHONE_USE_VIEWER_LAN_HOSTS";
pub const VIEWER_MCP: &str = "PHONE_USE_VIEWER_MCP";
pub const VIEWER_TLS: &str = "PHONE_USE_VIEWER_TLS";
pub const VIEWER_TLS_CERT: &str = "PHONE_USE_VIEWER_TLS_CERT";
pub const VIEWER_TLS_KEY: &str = "PHONE_USE_VIEWER_TLS_KEY";
pub const VIEWER_CODEC: &str = "PHONE_USE_VIEWER_CODEC";
pub const VIEWER_QP: &str = "PHONE_USE_VIEWER_QP";

// instances (docs/dev/multi-instance-plan.md): which one a command, service or MCP server is for, and the id
// `instance add` gives it (in its registry file, `instances/<name>.env`)
pub const INSTANCE: &str = "PHONE_USE_INSTANCE";
pub const INSTANCE_ID: &str = "PHONE_USE_INSTANCE_ID";

// another machine's control page (`--url`)
pub const URL: &str = "PHONE_USE_URL";
pub const CA: &str = "PHONE_USE_CA";
pub const VIEWER_TOKEN: &str = "PHONE_USE_VIEWER_TOKEN";

// given to a task's command
pub const TASK_TOKEN: &str = "PHONE_USE_TASK_TOKEN";
pub const TASK_ID: &str = "PHONE_USE_TASK_ID";
pub const MCP_URL: &str = "PHONE_USE_MCP_URL";

// diagnostics (`cargo test … -- --ignored`)
pub const RECORDING: &str = "PHONE_USE_RECORDING";
pub const QPS: &str = "PHONE_USE_QPS";

/// A directory where the browser gateway keeps a copy of its stderr in daily files
pub const EVENT_LOG_DIR: &str = "PHONE_USE_EVENT_LOG_DIR";

// Bounds for the embedded and standalone gateway.
pub const MAX_SESSIONS: &str = "PHONE_USE_MAX_SESSIONS";
pub const QUEUE_DEPTH: &str = "PHONE_USE_QUEUE_DEPTH";
pub const REPLY_CACHE: &str = "PHONE_USE_REPLY_CACHE";
pub const COMMAND_ID_LIMIT: &str = "PHONE_USE_COMMAND_ID_LIMIT";
pub const DEVICE_TIMEOUT_SECS: &str = "PHONE_USE_DEVICE_TIMEOUT_SECS";
pub const TASK_TIMEOUT_SECS: &str = "PHONE_USE_TASK_TIMEOUT_SECS";

const fn var(name: &'static str, kind: Kind, in_settings_file: bool) -> Var {
    Var { name, kind, in_settings_file }
}

/// All of them
pub const ALL: &[Var] = &[
    var(MAX_SESSIONS, Kind::Setting, false),
    var(QUEUE_DEPTH, Kind::Setting, false),
    var(REPLY_CACHE, Kind::Setting, false),
    var(COMMAND_ID_LIMIT, Kind::Setting, false),
    var(DEVICE_TIMEOUT_SECS, Kind::Setting, false),
    var(TASK_TIMEOUT_SECS, Kind::Setting, false),
    var(REMOTE_SETUP, Kind::Given, false),
    var(XCTEST_REPORT_ACTIVITIES, Kind::Experiment, false),
    var(SIGNING_LEGACY_DATA_ROOT, Kind::Given, false),
    var(SIGNING_ROOT, Kind::Given, false),
    var(LOW_LATENCY, Kind::Experiment, false),
    var(ANDROID_UI_DEX, Kind::Experiment, false),
    var(CAPTURE_POLICY, Kind::Experiment, false),
    var(AX_REQUEST_TIMEOUT_MS, Kind::Experiment, false),
    var(IOS_EXPERIMENTAL_VIDEO_ONLY, Kind::Experiment, false),
    var(USBMUXD_BIN, Kind::Setting, false),
    var(WIFI_ONLY, Kind::Setting, false),
    var(MANAGE_USBMUXD, Kind::Setting, false),
    var(UDID, Kind::Setting, true),
    var(SCREEN_W, Kind::Setting, true),
    var(SCREEN_H, Kind::Setting, true),
    var(RESIGN_CHECK_HOURS, Kind::Setting, true),
    var(RESIGN_MIN_DAYS, Kind::Setting, true),
    var(OFFLINE_ALERT_MIN, Kind::Setting, true),
    var(DATA_DIR, Kind::Setting, true),
    var(SOCKET, Kind::Setting, true),
    var(LOG, Kind::Setting, true),
    var(ANISETTE_URL, Kind::Setting, true),
    var(DDI_URL, Kind::Setting, true),
    var(DDI_DIR, Kind::Setting, true),
    var(FFMPEG, Kind::Setting, false),
    var(WDA_UNSIGNED, Kind::Setting, true),
    var(APPLE_ACCOUNT_DIR, Kind::Setting, false),
    var(IOS_BACKEND, Kind::Setting, true),
    var(LANG, Kind::Setting, true),
    var(DEV_TOOLS, Kind::Setting, true),
    var(LEGACY_TOOL_NAMES, Kind::Setting, true),
    var(TG_BOT_TOKEN, Kind::Notify, true),
    var(TG_CHAT_ID, Kind::Notify, true),
    var(BARK_SERVER, Kind::Notify, true),
    var(BARK_KEY, Kind::Notify, true),
    var(CONSOLE_DIR, Kind::Setting, true),
    var(VIEWER_PORT, Kind::Setting, true),
    var(VIEWER_LAN, Kind::Setting, true),
    var(VIEWER_LAN_HOSTS, Kind::Setting, true),
    var(VIEWER_MCP, Kind::Setting, true),
    var(VIEWER_TLS, Kind::Setting, true),
    var(VIEWER_TLS_CERT, Kind::Setting, true),
    var(VIEWER_TLS_KEY, Kind::Setting, true),
    var(VIEWER_CODEC, Kind::Setting, true),
    var(VIEWER_QP, Kind::Setting, true),
    var(INSTANCE, Kind::Setting, false),
    var(INSTANCE_ID, Kind::Given, false),
    var(URL, Kind::Setting, false),
    var(CA, Kind::Setting, false),
    var(VIEWER_TOKEN, Kind::Setting, false),
    var(TASK_TOKEN, Kind::Given, false),
    var(TASK_ID, Kind::Given, false),
    var(MCP_URL, Kind::Given, false),
    var("PHONE_USE_CONSOLE_EMBED", Kind::Build, false),
    var("PHONE_USE_BUILD_REVISION", Kind::Build, false),
    var("PHONE_USE_UNATTENDED_TAG", Kind::Build, false),
    var("PHONE_USE_UPDATE_SIGNING_KEY", Kind::Build, false),
    var("PHONE_USE_UPDATE_PUBLISHER", Kind::Build, false),
    var("PHONE_USE_UPDATE_PUBLIC_KEYS", Kind::Build, false),
    var("PHONE_USE_UPDATE_TAP", Kind::Build, false),
    var(RECORDING, Kind::Dev, false),
    var(QPS, Kind::Dev, false),
    var(EVENT_LOG_DIR, Kind::Dev, false),
    var(FIXTURE_WDA_SIGN, Kind::Dev, false),
];

/// Runtime aliases only. Never infer aliases for arbitrary prefixed names: removed options must
/// remain inert, and release inputs (especially signing keys) do not belong in runtime settings.
const ALIASES: &[(&str, &str)] = &[
    (MANAGE_USBMUXD, "ICTL_MANAGE_USBMUXD"),
    (REMOTE_SETUP, "ICTL_REMOTE_SETUP"),
    (USBMUXD_BIN, "ICTL_USBMUXD_BIN"),
    (CAPTURE_POLICY, "ICTL_CAPTURE_POLICY"),
    (LOW_LATENCY, "ICTL_LOW_LATENCY"),
    (AX_REQUEST_TIMEOUT_MS, "ICTL_AX_REQUEST_TIMEOUT_MS"),
    (SIGNING_ROOT, "ICTL_SIGNING_ROOT"),
    (SIGNING_LEGACY_DATA_ROOT, "ICTL_SIGNING_LEGACY_DATA_ROOT"),
    (XCTEST_REPORT_ACTIVITIES, "ICTL_XCTEST_REPORT_ACTIVITIES"),
    (DATA_DIR, "ICTL_DATA_DIR"),
    (SOCKET, "ICTL_SOCKET"),
    (LOG, "ICTL_LOG"),
    (ANISETTE_URL, "ICTL_ANISETTE_URL"),
    (DDI_URL, "ICTL_DDI_URL"),
    (DDI_DIR, "ICTL_DDI_DIR"),
    (FFMPEG, "ICTL_FFMPEG"),
    (WDA_UNSIGNED, "ICTL_WDA_UNSIGNED"),
    (APPLE_ACCOUNT_DIR, "ICTL_APPLE_ACCOUNT_DIR"),
    (FIXTURE_WDA_SIGN, "ICTL_FIXTURE_WDA_SIGN"),
    (IOS_BACKEND, "ICTL_IOS_BACKEND"),
    (RECORDING, "ICTL_RECORDING"),
    (QPS, "ICTL_QPS"),
    (EVENT_LOG_DIR, "ICTL_EVENT_LOG_DIR"),
    (VIEWER_TOKEN, "ICTL_VIEWER_TOKEN"),
];

pub fn canonical(name: &str) -> &str {
    ALIASES.iter().find(|(_, old)| *old == name).map_or(name, |(new, _)| new)
}

/// Raw path values need not be UTF-8. A present canonical value, even empty, masks the alias.
pub fn get_os(name: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(name).or_else(|| {
        let (_, old) = ALIASES.iter().find(|(new, _)| *new == name)?;
        std::env::var_os(old)
    })
}

/// Promote inherited settings before loading a lower-priority source (e.g. `.env`) and before
/// clap or children read them. Drop the aliases so stale values can't resurface in a child
/// when a canonical key is replaced or stripped (notably a viewer login in `task run`).
///
/// # Safety
/// Only at process startup, before any other thread can read or write the environment.
pub unsafe fn normalize_process() {
    for &(new, old) in ALIASES {
        if let Some(value) = std::env::var_os(old) {
            // SAFETY: the caller guarantees single-threaded startup.
            unsafe {
                if std::env::var_os(new).is_none() {
                    std::env::set_var(new, value);
                }
                std::env::remove_var(old);
            }
        }
    }
}

/// A removed environment variable kept here only so the daemon and `doctor` can gently remind users who still have a
/// non-empty value set in `~/.config/phone-use/env` or their shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemovedVar {
    pub name: &'static str,
    pub reason_zh: &'static str,
    pub reason_en: &'static str,
}

impl RemovedVar {
    /// Human-readable reason in the current request/thread language (`phone_use_l10n::lang()`).
    pub fn reason(&self) -> &'static str {
        if phone_use_l10n::is_en() { self.reason_en } else { self.reason_zh }
    }
}

/// Environment variables removed in earlier releases: non-empty values trigger a gentle notice in daemon startup logs
/// and `doctor` instead of failing or being silently ignored.
pub const REMOVED: &[RemovedVar] = &[
    RemovedVar {
        name: "ICTL_WDA_DETACHED",
        reason_zh: "WDA 现已固定在后台启动，该项不再起作用",
        reason_en: "WDA now always launches in the background; this setting no longer has any effect",
    },
    RemovedVar {
        name: "ICTL_AGENT_GATE",
        reason_zh: "已由任务口令机制（PHONE_USE_TASK_TOKEN）取代，该项不再起作用",
        reason_en: "replaced by the task token mechanism (PHONE_USE_TASK_TOKEN); this setting no longer has any effect",
    },
    RemovedVar {
        name: "ICTL_AGENT_TOKEN",
        reason_zh: "已由 PHONE_USE_TASK_TOKEN 取代，该项不再起作用",
        reason_en: "replaced by PHONE_USE_TASK_TOKEN; this setting no longer has any effect",
    },
];

/// A variable's value, trimmed; `None` when it isn't set or is empty
pub fn get(name: &str) -> Option<String> {
    get_os(name)?.into_string().ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

/// Removed variables currently set to a non-empty value in this process's environment.
pub fn active_removed() -> Vec<&'static RemovedVar> {
    active_removed_with(get)
}

/// Removed variables that are non-empty under `lookup` (for tests and inspecting parsed env files without mutating
/// the process environment).
pub fn active_removed_with(mut lookup: impl FnMut(&str) -> Option<String>) -> Vec<&'static RemovedVar> {
    REMOVED.iter().filter(|v| lookup(v.name).is_some_and(|s| !s.trim().is_empty())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    fn root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    fn read(rel: &str) -> String {
        std::fs::read_to_string(root().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
    }

    fn known() -> BTreeSet<&'static str> {
        ALL.iter().map(|v| v.name).collect()
    }

    /// Every name a text mentions that looks like one of ours (`PHONE_USE_…`, `ICTL_…` and the earlier
    /// unprefixed ones)
    fn mentioned(text: &str) -> BTreeSet<String> {
        let unprefixed: BTreeSet<&str> =
            ALL.iter().map(|v| v.name).filter(|n| !n.starts_with("PHONE_USE_") && !n.starts_with("ICTL_")).collect();
        let mut out = BTreeSet::new();
        for word in text.split(|c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')) {
            let word = word.trim_matches('_');
            if ((word.starts_with("PHONE_USE_") || word.starts_with("ICTL_")) && !word.ends_with('_'))
                || unprefixed.contains(word)
            {
                out.insert(word.to_owned());
            }
        }
        out
    }

    #[test]
    fn each_name_once() {
        assert_eq!(known().len(), ALL.len());
    }

    #[test]
    fn only_active_runtime_settings_have_aliases() {
        let mut names = BTreeSet::new();
        for &(new, old) in ALIASES {
            assert!(names.insert(old) && names.insert(new));
            assert!(ALL.iter().any(|v| v.name == new && v.kind != Kind::Build));
            assert_eq!(canonical(old), new);
            assert_eq!(old.replacen("ICTL_", "PHONE_USE_", 1), new);
        }
        for v in REMOVED {
            assert_eq!(canonical(v.name), v.name);
        }
        assert!(ALL.iter().all(|v| !v.name.starts_with("ICTL_")));
        assert_eq!(canonical("ICTL_BIN"), "ICTL_BIN"); // legacy gateway, not a daemon setting
        assert_eq!(canonical("ICTL_UPDATE_SIGNING_KEY"), "ICTL_UPDATE_SIGNING_KEY");
    }

    #[test]
    fn library_reads_accept_runtime_aliases_without_cli_startup() {
        // Direct platform users (signing, WDA) don't go through the CLI's startup normalization.
        // A child keeps these fixtures out of the rest of the parallel test suite.
        const CHILD: &str = "PHONE_USE_TEST_ENV_ALIASES";
        if std::env::var_os(CHILD).is_some() {
            for &(new, _) in ALIASES {
                let expected = match new {
                    DDI_DIR => None,
                    SIGNING_ROOT => Some("new"),
                    _ => Some("legacy"),
                };
                assert_eq!(get(new).as_deref(), expected, "{new}");
            }
            return;
        }
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "env::tests::library_reads_accept_runtime_aliases_without_cli_startup"])
            .env_clear()
            .env(CHILD, "1")
            .envs(ALIASES.iter().map(|(_, old)| (*old, " legacy ")))
            .env(DDI_DIR, "")
            .env(SIGNING_ROOT, "new")
            .output()
            .unwrap();
        assert!(child.status.success(), "{child:?}");
    }

    #[test]
    fn removed_env_vars_are_reported_when_non_empty_and_disjoint_from_all() {
        let active = known();
        let mut seen = BTreeSet::new();
        for v in REMOVED {
            assert!(seen.insert(v.name), "duplicate removed env var {}", v.name);
            assert!(!active.contains(v.name), "removed env var {} must not also be in env::ALL", v.name);
            assert!(!v.reason_zh.trim().is_empty() && !v.reason_en.trim().is_empty(), "empty reason for {}", v.name);
        }
        let hit = active_removed_with(|name| match name {
            "ICTL_WDA_DETACHED" => Some("0".into()),
            "PHONE_USE_MANAGE_USBMUXD" => Some("   ".into()),
            "PHONE_USE_USBMUXD_BIN" => Some(String::new()),
            "ICTL_AGENT_TOKEN" => Some("legacy".into()),
            _ => None,
        });
        let names: Vec<&str> = hit.iter().map(|v| v.name).collect();
        assert_eq!(names, vec!["ICTL_WDA_DETACHED", "ICTL_AGENT_TOKEN"]);
        phone_use_l10n::with_lang(phone_use_l10n::Lang::Zh, || {
            assert_eq!(hit[0].reason(), hit[0].reason_zh);
        });
        phone_use_l10n::with_lang(phone_use_l10n::Lang::En, || {
            assert_eq!(hit[0].reason(), hit[0].reason_en);
        });
    }

    /// The pages describe what there is, and nothing that isn't there any more
    #[test]
    fn the_documentation_matches_the_list() {
        let check = |page: &str, kinds: &[Kind]| {
            let text = read(page);
            let on_page = mentioned(&text);
            for v in ALL.iter().filter(|v| kinds.contains(&v.kind)) {
                assert!(on_page.contains(v.name), "{page} doesn't mention {}", v.name);
            }
            on_page
        };
        for page in ["website/guide/configuration.md", "website/en/guide/configuration.md"] {
            let on_page = check(page, &[Kind::Setting]);
            // a mention of the task's variables, given to `task run`'s command, is fine on this page too
            for name in on_page {
                assert!(known().contains(name.as_str()), "{page} mentions {name}, which isn't in env::ALL");
            }
        }
        for page in ["website/guide/notifications.md", "website/en/guide/notifications.md"] {
            check(page, &[Kind::Notify]);
        }
        check("docs/architecture.md", &[Kind::Experiment]);
        check("docs/dev/release-updates.md", &[Kind::Build]);
        let template = read("packaging/env.example");
        let in_template = mentioned(&template);
        for v in ALL {
            assert_eq!(in_template.contains(v.name), v.in_settings_file, "packaging/env.example and {}", v.name);
        }
    }

    fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                sources(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }

    /// The code reads them through the names here (`env::VIEWER_PORT`), so this list is all there is: a name in a
    /// string elsewhere fails this. Build-time ones (`env!` / `option_env!`, or registered Build variables in build.rs)
    /// and the test harnesses' own (`ICTL_TEST_…`, integration tests) are the exceptions
    #[test]
    fn the_code_uses_the_names_from_here() {
        let mut files = Vec::new();
        for dir in ["apps", "core", "platforms", "interfaces", "console/wasm"] {
            sources(&root().join(dir), &mut files);
        }
        let this = Path::new(file!()).file_name().unwrap();
        let mut found = Vec::new();
        for f in files {
            let rel = f.strip_prefix(root()).unwrap().display().to_string();
            // phone-use-l10n is below this crate: it keeps the language's name itself, and LANG is that one.
            // The browser node has its own gateway connection settings, outside the local daemon registry.
            if f.file_name() == Some(this) && rel.starts_with("core/protocol/")
                || rel.contains("/tests/")
                || rel.starts_with("core/l10n/")
                || rel.starts_with("apps/node/")
            {
                continue;
            }
            let text = std::fs::read_to_string(&f).unwrap();
            for (n, l) in text.lines().enumerate() {
                if l.contains("env!(") || l.trim_start().starts_with("//") {
                    continue;
                }
                for quoted in l.split('"').skip(1).step_by(2) {
                    let ours = known().contains(quoted)
                        || (quoted.starts_with("PHONE_USE_") || quoted.starts_with("ICTL_"))
                            && quoted.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
                            && !quoted.starts_with("ICTL_TEST_");
                    let build_input = f.file_name().is_some_and(|name| name == "build.rs")
                        && ALL.iter().any(|v| v.name == quoted && v.kind == Kind::Build);
                    if ours && !build_input {
                        found.push(format!("{rel}:{}: \"{quoted}\"", n + 1));
                    }
                }
            }
        }
        assert!(found.is_empty(), "use the names in phone_use_protocol::env instead:\n{}", found.join("\n"));
    }
}
