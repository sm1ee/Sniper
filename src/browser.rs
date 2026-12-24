//! Opens a browser that already sends its traffic through this Sniper and trusts
//! its CA, so a person or an agent can start analysing without touching proxy or
//! certificate settings.
//!
//! Chromium-family browsers all take the same switches, so this is one launch
//! path plus a per-browser list of where the executable lives. Nothing is put in
//! an OS or browser trust store: the CA is trusted by SPKI hash for this one
//! browser process. A trust-store install would outlive Sniper and widen what a
//! leaked CA key could impersonate to every application on the machine.

use std::{
    collections::HashMap,
    fs, io,
    io::{Read, Seek, SeekFrom},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{mpsc, Mutex, OnceLock},
    time::Duration,
};

#[cfg(target_os = "macos")]
use disclaimed::Child as BrowserChild;
#[cfg(not(target_os = "macos"))]
use std::process::Child as BrowserChild;

use anyhow::{anyhow, Result};
use base64::Engine as _;
use rsa::sha2::{Digest, Sha256};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};
use uuid::Uuid;
use x509_parser::parse_x509_certificate;

pub mod drive;

pub const DEVTOOLS_WAIT: Duration = Duration::from_secs(10);
const DEVTOOLS_POLL: Duration = Duration::from_millis(100);
/// How long after starting a browser to check that it is still there. A browser
/// that dies this fast has not failed slowly; it could not start.
pub const EARLY_EXIT_PROBE: Duration = Duration::from_millis(500);
/// Throwaway browsers at once. Enough for anyone driving browsers side by side, low
/// enough that a loop of requests cannot turn the launcher into a process and
/// disk-space fork bomb. Persistent profiles are bounded by the number of browsers
/// and are never counted, so a flood of throwaway ones cannot lock the button out.
const MAX_LIVE_BROWSERS: usize = 8;
/// Left in a profile so a later Sniper can tell a browser it did not start.
const OWNER_FILE: &str = "sniper-browser.json";
/// The browser's stderr. Without it a browser that cannot start leaves no trace.
const LAUNCH_LOG: &str = "sniper-launch.log";
/// A throwaway profile younger than this may belong to a launch that has made the
/// directory but not yet started its browser.
const FRESH_PROFILE_GRACE: Duration = Duration::from_secs(60);
/// A browser this young is still opening its first window. Starting the binary
/// again now could win Chromium's startup race and leave a browser nothing tracks.
pub const STARTUP_SETTLE: Duration = Duration::from_secs(2);
/// Windows being opened in one running browser at a time. Each is a full browser
/// process until it hands over and exits.
const MAX_HANDOFFS_PER_PROFILE: usize = 4;
/// A browser that ran this long before ending may have handed its profile to a
/// successor instead of quitting. ego has been seen to: in most runs on a new
/// profile, about nine seconds in, it relaunches itself, the process Sniper started
/// exits, and a detached one carries on.
const HANDOVER_MIN_LIFETIME: Duration = Duration::from_secs(2);
/// How long that successor gets to take the profile's lock. ego's appears a
/// fraction of a second after the first process lets go.
const HANDOVER_WAIT: Duration = Duration::from_secs(3);
/// How much longer it gets while a process names the profile. Chrome's successor
/// took 3.8 seconds.
const HANDOVER_SLOW_START: Duration = Duration::from_secs(30);
const HANDOVER_POLL: Duration = Duration::from_millis(100);
const LAUNCH_LOG_TAIL: u64 = 600;
const PROFILE_REMOVE_ATTEMPTS: u32 = 5;
const PROFILE_REMOVE_RETRY: Duration = Duration::from_millis(300);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BrowserKind {
    Chrome,
    Edge,
    Brave,
    Chromium,
    Ego,
    Aside,
    #[serde(rename = "browseros-neo")]
    BrowserosNeo,
}

impl BrowserKind {
    /// The order the browser menu lists them in, and the order "auto" picks in,
    /// first installed wins. The browsers built for an agent to drive come first,
    /// because someone who installed one did so to use it: ego, then Aside, then
    /// BrowserOS neo. One table, so the menu's top row is what "auto" opens.
    pub const ALL: [BrowserKind; 7] = [
        BrowserKind::Ego,
        BrowserKind::Aside,
        BrowserKind::BrowserosNeo,
        BrowserKind::Chrome,
        BrowserKind::Edge,
        BrowserKind::Brave,
        BrowserKind::Chromium,
    ];

    pub fn name(self) -> &'static str {
        match self {
            BrowserKind::Chrome => "chrome",
            BrowserKind::Edge => "edge",
            BrowserKind::Brave => "brave",
            BrowserKind::Chromium => "chromium",
            BrowserKind::Ego => "ego",
            BrowserKind::Aside => "aside",
            BrowserKind::BrowserosNeo => "browseros-neo",
        }
    }

    /// What it calls itself, for a sentence.
    pub fn title(self) -> &'static str {
        match self {
            BrowserKind::Chrome => "Chrome",
            BrowserKind::Edge => "Edge",
            BrowserKind::Brave => "Brave",
            BrowserKind::Chromium => "Chromium",
            BrowserKind::Ego => "ego lite",
            BrowserKind::Aside => "Aside",
            BrowserKind::BrowserosNeo => "BrowserOS neo",
        }
    }

    /// Every name `parse` accepts, so a message or an argument parser never carries a
    /// copy of the list that a new browser would have to remember to update.
    pub fn names() -> Vec<&'static str> {
        Self::ALL.into_iter().map(BrowserKind::name).collect()
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.name().eq_ignore_ascii_case(value.trim()))
    }

    /// How an agent drives this browser once it is open.
    pub fn driver(self) -> Driver {
        match self {
            BrowserKind::Ego => Driver::EgoCli,
            BrowserKind::Aside => Driver::AsideCli,
            BrowserKind::BrowserosNeo => Driver::BrowserosMcp,
            _ => Driver::Cdp,
        }
    }

    /// Where the browser exists at all. A browser that is not built for a platform
    /// is left out of the catalog there rather than listed as "not installed".
    pub fn platforms(self) -> &'static [&'static str] {
        match self {
            BrowserKind::Ego => &["macos"],
            BrowserKind::Aside | BrowserKind::BrowserosNeo => &["macos", "windows"],
            _ => &["macos", "windows", "linux"],
        }
    }

    /// What to tell someone who picked a browser that is missing. Only where the
    /// answer is not obvious: ego is installed by the user and never by Sniper.
    fn install_hint(self) -> Option<&'static str> {
        match self {
            BrowserKind::Ego => Some(
                "Download ego lite from https://lite.ego.app in a browser and open it as usual. \
                 Sniper does not install it.",
            ),
            BrowserKind::Aside => Some(
                "Download Aside from https://aside.com in a browser and install it as usual. \
                 Sniper does not install it.",
            ),
            BrowserKind::BrowserosNeo => Some(
                "Download BrowserOS neo from https://browseros.com/neo in a browser and install \
                 it as usual. Sniper does not install it.",
            ),
            _ => None,
        }
    }

    /// The vendor's own download page, shown where a browser is missing. A fixed
    /// https address in the program: it is never taken from anything the UI or a
    /// caller sends, so rendering it as a link cannot be turned against the person
    /// who clicks it.
    fn install_url(self) -> &'static str {
        match self {
            BrowserKind::Chrome => "https://www.google.com/chrome/",
            BrowserKind::Edge => "https://www.microsoft.com/edge/download",
            BrowserKind::Brave => "https://brave.com/download/",
            BrowserKind::Chromium => "https://www.chromium.org/getting-involved/download-chromium/",
            BrowserKind::Ego => "https://lite.ego.app/",
            BrowserKind::Aside if cfg!(windows) => "https://aside.com/download?os=win",
            BrowserKind::Aside => "https://aside.com/download?os=mac",
            BrowserKind::BrowserosNeo => "https://docs.browseros.com/neo/install",
        }
    }

    fn candidates(self) -> Vec<PathBuf> {
        if cfg!(target_os = "macos") {
            let app = match self {
                BrowserKind::Chrome => "Google Chrome",
                BrowserKind::Edge => "Microsoft Edge",
                BrowserKind::Brave => "Brave Browser",
                BrowserKind::Chromium => "Chromium",
                BrowserKind::Ego => "ego lite",
                BrowserKind::Aside => "Aside",
                // Not documented: the app is "BrowserOS neo", and its executable is
                // taken to carry the same name, as Chromium-based apps' do.
                BrowserKind::BrowserosNeo => "BrowserOS neo",
            };
            let relative = format!("{app}.app/Contents/MacOS/{app}");
            let mut found = vec![PathBuf::from("/Applications").join(&relative)];
            if let Some(home) = crate::platform::user_home_dir() {
                found.push(home.join("Applications").join(&relative));
            }
            found
        } else if cfg!(windows) {
            let relatives: &[&str] = match self {
                BrowserKind::Chrome => &[r"Google\Chrome\Application\chrome.exe"],
                BrowserKind::Edge => &[r"Microsoft\Edge\Application\msedge.exe"],
                BrowserKind::Brave => &[r"BraveSoftware\Brave-Browser\Application\brave.exe"],
                BrowserKind::Chromium => &[r"Chromium\Application\chrome.exe"],
                // ego ships for macOS only.
                BrowserKind::Ego => return Vec::new(),
                // Not documented by Aside: the usual places a per-user Chromium-based
                // installer puts its browser. Unconfirmed until someone checks one.
                BrowserKind::Aside => {
                    &[r"Aside\Application\aside.exe", r"Programs\Aside\Aside.exe"]
                }
                // Not documented either; unconfirmed the same way.
                BrowserKind::BrowserosNeo => &[
                    r"BrowserOS neo\Application\BrowserOS neo.exe",
                    r"Programs\BrowserOS neo\BrowserOS neo.exe",
                ],
            };
            ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
                .into_iter()
                .filter_map(std::env::var_os)
                .flat_map(|base| {
                    relatives
                        .iter()
                        .map(move |relative| PathBuf::from(&base).join(relative))
                })
                .collect()
        } else {
            let names: &[&str] = match self {
                BrowserKind::Chrome => &["google-chrome", "google-chrome-stable"],
                BrowserKind::Edge => &["microsoft-edge", "microsoft-edge-stable"],
                BrowserKind::Brave => &["brave-browser", "brave"],
                BrowserKind::Chromium => &["chromium", "chromium-browser"],
                BrowserKind::Ego | BrowserKind::Aside | BrowserKind::BrowserosNeo => &[],
            };
            let path = std::env::var_os("PATH").unwrap_or_default();
            std::env::split_paths(&path)
                .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
                .collect()
        }
    }
}

pub fn find_executable(kind: BrowserKind) -> Option<PathBuf> {
    first_existing(kind.candidates(), |path| path.is_file())
}

fn first_existing(candidates: Vec<PathBuf>, exists: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    candidates.into_iter().find(|path| exists(path))
}

/// How an agent drives a browser once it is open. This, not the browser's name, is
/// what differs between launches, so every decision about it lives here and
/// `launch_at` never asks which browser it has. A new browser is a row in
/// `BrowserKind`; a new way of driving one is a variant here.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Driver {
    /// Chromium's DevTools protocol on a loopback port. The agent brings the client.
    Cdp,
    /// ego's own CLI, addressed by the name of a named browser service.
    EgoCli,
    /// Aside's own CLI, used only for its scripted REPL. Aside can also run tasks
    /// with its built-in assistant on the account signed in to it; that is not a
    /// way Sniper hands it to an agent.
    AsideCli,
    /// The MCP server BrowserOS neo runs for an outside agent.
    BrowserosMcp,
}

/// What an agent is given to drive a browser, whatever the driver.
#[derive(Debug, Serialize)]
#[serde(tag = "driver", rename_all = "kebab-case")]
pub enum Control {
    Cdp {
        endpoint: String,
    },
    EgoCli {
        server_name: String,
        command: String,
    },
    AsideCli {
        command: String,
    },
    BrowserosMcp {
        endpoint: String,
    },
}

/// What a driver offers an agent beyond the wired browser itself. These describe
/// the driver as its own documentation states it; they are not a promise Sniper
/// tests for every driver.
#[derive(Debug, Serialize)]
pub struct Capabilities {
    /// `via-client`: the agent needs a CDP client such as Playwright. `built-in`:
    /// the driver ships the actions itself.
    pub ui_actions: &'static str,
    pub snapshot_refs: bool,
    pub handoff: bool,
    pub visible_cursor: bool,
}

/// Turns off the server BrowserOS neo runs beside the browser: its MCP endpoint, a
/// DevTools port of its own and a proxy for both that listens on every interface.
const BROWSEROS_SERVER_OFF: &str = "--disable-browseros-server";

impl Driver {
    /// Whether this launch has to open a port an agent drives the browser through.
    /// Off unless an agent asks: the port lets any local process drive a browser
    /// that holds the profile's logged-in sessions.
    fn opens_port(self, agent: bool) -> bool {
        matches!(self, Driver::Cdp | Driver::BrowserosMcp) && agent
    }

    /// The port named in messages, article included.
    fn port_name(self) -> &'static str {
        match self {
            Driver::BrowserosMcp => "an MCP endpoint",
            Driver::Cdp | Driver::EgoCli | Driver::AsideCli => "a DevTools port",
        }
    }

    /// Where in the profile the browser writes the port it opened.
    fn port_file(self) -> &'static str {
        match self {
            // Settings it writes for its server at every start.
            Driver::BrowserosMcp => ".browseros/config.json",
            Driver::Cdp | Driver::EgoCli | Driver::AsideCli => "DevToolsActivePort",
        }
    }

    /// Whether the port is written down before anything listens on it. BrowserOS neo
    /// writes its server's settings and then starts the server, which can fail: the
    /// server bundled with the app will not open the database in `~/.browserclaw`
    /// that every profile shares once a newer server has migrated it.
    fn port_opens_late(self) -> bool {
        self == Driver::BrowserosMcp
    }

    fn parse_port(self, text: &str) -> Option<u16> {
        let port = match self {
            Driver::BrowserosMcp => serde_json::from_str::<serde_json::Value>(text).ok()?["ports"]
                ["server"]
                .as_u64()
                .and_then(|port| u16::try_from(port).ok()),
            Driver::Cdp | Driver::EgoCli | Driver::AsideCli => text
                .lines()
                .next()
                .and_then(|line| line.trim().parse().ok()),
        };
        port.filter(|port| *port != 0)
    }

    /// Whether a browser running with this command line has the port, for one whose
    /// launch nobody recorded.
    fn has_port(self, args: &str) -> bool {
        match self {
            Driver::Cdp => args.contains("--remote-debugging-port"),
            Driver::BrowserosMcp => !args.contains(BROWSEROS_SERVER_OFF),
            Driver::EgoCli | Driver::AsideCli => false,
        }
    }

    /// The loopback port of a service the browser calls for itself, kept out of the
    /// proxy: none of it is the site under test, and all of it would land in the
    /// history. Aside's extension calls a daemon that every Aside on the machine
    /// shares, which answers with the signed-in account and its password manager.
    /// BrowserOS neo's pages poll its server every few seconds, even while the
    /// server is switched off, so Sniper picks that port to know it in advance.
    fn own_port(self) -> Option<u16> {
        match self {
            Driver::AsideCli => Some(21420),
            Driver::BrowserosMcp => free_loopback_port(),
            Driver::Cdp | Driver::EgoCli => None,
        }
    }

    /// A name that lets the agent's CLI find this instance rather than the user's
    /// own everyday one. The profile is part of it: the proxy port alone is the same
    /// for every data directory on the default settings, and a stale ego left by an
    /// earlier run would then answer to the name a new one was given. The same
    /// profile always gets the same name, so reuse and a restart keep agreeing.
    fn server_name(self, proxy_port: u16, profile: &Path) -> Option<String> {
        (self == Driver::EgoCli).then(|| {
            let digest = Sha256::digest(profile.to_string_lossy().as_bytes());
            format!("sniper-{proxy_port}-{}", &format!("{digest:x}")[..8])
        })
    }

    /// Whether this machine has been through the driver's own first-run setup.
    /// ego registers `ego-browser` when its setup ends, and nothing else does.
    fn first_run_done(self) -> bool {
        self != Driver::EgoCli || command_found("ego-browser").is_some()
    }

    /// The switches this driver adds so that something can drive the browser.
    /// `first_run_done` is `first_run_done()`, asked once per launch.
    fn launch_args(
        self,
        agent: bool,
        server_name: Option<&str>,
        own_port: Option<u16>,
        first_run_done: bool,
    ) -> Vec<String> {
        match self {
            // Port 0 lets the OS pick, and the browser writes the choice to
            // DevToolsActivePort. A fixed port would collide with any other browser
            // already holding it. Chrome 136+ honours this only with a non-default
            // profile, which this always is.
            Driver::Cdp if agent => vec!["--remote-debugging-port=0".to_string()],
            Driver::Cdp => Vec::new(),
            // Gives this instance its own name so `ego-browser` can be pointed at it
            // instead of at the user's everyday ego. It costs nothing, so it is
            // always set, which keeps an agent from reaching the wrong instance.
            // Every session has a profile of its own, and ego starts each new one
            // on its onboarding, which asks again for setup the user already
            // did and offers to import everyday browser data into a test
            // profile. It is skipped only once it has registered `ego-browser`:
            // someone who opens ego only from here would otherwise never get
            // the command an agent drives it with. `--skip-onboarding` is not
            // documented; it is a switch ego lite 0.6.4 carries, and Chromium
            // ignores a switch it lacks.
            Driver::EgoCli => server_name
                .map(|name| format!("--ego-server-name={name}"))
                .into_iter()
                .chain(first_run_done.then(|| "--skip-onboarding".to_string()))
                .collect(),
            // Aside's CLI documents no way to name or choose an instance.
            Driver::AsideCli => Vec::new(),
            Driver::BrowserosMcp => own_port
                .map(|port| format!("--browseros-server-port={port}"))
                .into_iter()
                .chain((!agent).then(|| BROWSEROS_SERVER_OFF.to_string()))
                .collect(),
        }
    }

    fn control(self, port: Option<u16>, server_name: Option<&str>) -> Option<Control> {
        match self {
            Driver::Cdp => port.map(|port| Control::Cdp {
                endpoint: format!("http://127.0.0.1:{port}"),
            }),
            Driver::EgoCli => server_name.map(|name| Control::EgoCli {
                server_name: name.to_string(),
                command: format!("ego-browser --ego-server-name={name} nodejs -e '<script>'"),
            }),
            Driver::AsideCli => Some(Control::AsideCli {
                command: "aside repl '<code>'".to_string(),
            }),
            // Each profile's server takes the next free port, so the one read back
            // reaches this browser and not another BrowserOS neo.
            Driver::BrowserosMcp => port.map(|port| Control::BrowserosMcp {
                endpoint: format!("http://127.0.0.1:{port}/mcp"),
            }),
        }
    }

    /// What an agent has to know when the driver cannot be pointed at the window
    /// Sniper opened, unlike ego's named instance or a port of its own: another copy
    /// of the same browser would be driven instead, outside Sniper's proxy.
    fn shared_instance_hint(self) -> Option<&'static str> {
        match self {
            Driver::AsideCli => Some(
                "aside's command drives the Aside that is running and cannot be pointed at a \
                 window; quit any other Aside first, or what the agent does there is not captured",
            ),
            Driver::Cdp | Driver::EgoCli | Driver::BrowserosMcp => None,
        }
    }

    fn capabilities(self) -> Capabilities {
        match self {
            Driver::Cdp => Capabilities {
                ui_actions: "via-client",
                snapshot_refs: false,
                handoff: false,
                visible_cursor: false,
            },
            Driver::EgoCli => Capabilities {
                ui_actions: "built-in",
                snapshot_refs: true,
                handoff: true,
                visible_cursor: true,
            },
            Driver::AsideCli | Driver::BrowserosMcp => Capabilities {
                ui_actions: "built-in",
                snapshot_refs: false,
                handoff: false,
                visible_cursor: false,
            },
        }
    }
}

/// Something a driver needs on this machine that Sniper can see but never installs.
#[derive(Debug, Serialize)]
pub struct Requirement {
    pub name: &'static str,
    pub found: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<&'static str>,
}

#[derive(Debug, Serialize)]
pub struct CatalogEntry {
    pub browser: &'static str,
    pub installed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub driver: Driver,
    pub platforms: &'static [&'static str],
    pub capabilities: Capabilities,
    /// The user's saved choice.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub preferred: bool,
    /// What opening without naming a browser does right now: the saved choice if it
    /// is installed, otherwise the first installed one.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub default: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub requirements: Vec<Requirement>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub install_hint: Option<&'static str>,
    /// Where to download it, for a browser that is not installed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub install_url: Option<&'static str>,
}

fn current_platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(windows) {
        "windows"
    } else {
        "linux"
    }
}

/// Every browser Sniper knows on this platform, installed or not, so a caller can
/// see what exists and how to get it instead of an empty list.
pub fn catalog(preferred: Option<BrowserKind>) -> Vec<CatalogEntry> {
    catalog_for(
        current_platform(),
        find_executable,
        driver_requirements,
        preferred,
    )
}

/// What `auto` resolves to: the saved choice when it is installed, otherwise the
/// first installed browser in `ALL`.
fn resolve_default(
    preferred: Option<BrowserKind>,
    find: impl Fn(BrowserKind) -> Option<PathBuf>,
) -> Option<BrowserKind> {
    preferred.filter(|kind| find(*kind).is_some()).or_else(|| {
        BrowserKind::ALL
            .into_iter()
            .find(|kind| find(*kind).is_some())
    })
}

fn catalog_for(
    platform: &str,
    find: impl Fn(BrowserKind) -> Option<PathBuf>,
    requirements: impl Fn(Driver) -> Vec<Requirement>,
    preferred: Option<BrowserKind>,
) -> Vec<CatalogEntry> {
    let default = resolve_default(
        preferred.filter(|kind| kind.platforms().contains(&platform)),
        |kind| {
            kind.platforms()
                .contains(&platform)
                .then(|| find(kind))
                .flatten()
        },
    );
    BrowserKind::ALL
        .into_iter()
        .filter(|kind| kind.platforms().contains(&platform))
        .map(|kind| {
            let path = find(kind);
            CatalogEntry {
                preferred: preferred == Some(kind),
                default: default == Some(kind),
                browser: kind.name(),
                installed: path.is_some(),
                install_hint: path.is_none().then(|| kind.install_hint()).flatten(),
                install_url: path.is_none().then(|| kind.install_url()),
                path: path.map(|path| path.display().to_string()),
                driver: kind.driver(),
                platforms: kind.platforms(),
                capabilities: kind.driver().capabilities(),
                requirements: requirements(kind.driver()),
            }
        })
        .collect()
}

fn driver_requirements(driver: Driver) -> Vec<Requirement> {
    match driver {
        Driver::Cdp | Driver::BrowserosMcp => Vec::new(),
        Driver::AsideCli => {
            let command = command_found("aside").is_some();
            vec![Requirement {
                name: "aside command",
                found: command,
                hint: (!command).then_some(
                    "Aside's agent command is installed separately from the browser; see https://docs.aside.com/help/developers.md",
                ),
            }]
        }
        Driver::EgoCli => {
            // Hints appear only for what is missing, and they point at where to look.
            // None of them is a command to run: this output is read by agents, and a
            // line that installs software must not read as one they may execute.
            let (command, skill) = (command_found("ego-browser").is_some(), ego_skill_found());
            vec![
                Requirement {
                    name: "ego-browser command",
                    found: command,
                    hint: (!command)
                        .then_some("ego lite registers it when its first-run setup finishes"),
                },
                Requirement {
                    name: "ego-browser agent skill",
                    found: skill,
                    hint: (!skill).then_some(
                        "ask the user to set up ego's agent skill; see https://github.com/citrolabs/ego-lite",
                    ),
                },
            ]
        }
    }
}

/// A driver's command on PATH, or in ~/.local/bin, where these CLIs' installers
/// put it and which a desktop app's PATH often lacks.
fn command_found(name: &str) -> Option<PathBuf> {
    let name = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    };
    let path = std::env::var_os("PATH").unwrap_or_default();
    let local = crate::platform::user_home_dir().map(|home| home.join(".local").join("bin"));
    first_existing(
        std::env::split_paths(&path)
            .chain(local)
            .map(|dir| dir.join(&name))
            .collect(),
        |command| command.is_file(),
    )
}

fn ego_skill_found() -> bool {
    [
        crate::skills::default_claude_skills_dir(),
        crate::skills::default_codex_skills_dir(),
        // The shared location agents that follow the open skills convention read.
        crate::platform::user_home_dir().map(|home| home.join(".agents").join("skills")),
    ]
    .into_iter()
    .flatten()
    .any(|dir| dir.join("ego-browser").join("SKILL.md").is_file())
}

/// The hash Chromium's `--ignore-certificate-errors-spki-list` takes: base64 of
/// the SHA-256 of the certificate's SubjectPublicKeyInfo (RFC 7469 §2.4).
pub fn spki_sha256_base64(cert_der: &[u8]) -> Result<String> {
    let (_, cert) = parse_x509_certificate(cert_der)
        .map_err(|error| anyhow!("could not parse the root CA certificate: {error}"))?;
    let digest = Sha256::digest(cert.tbs_certificate.subject_pki.raw);
    Ok(base64::engine::general_purpose::STANDARD.encode(digest))
}

#[derive(Debug)]
pub enum LaunchError {
    NotInstalled(String),
    BadRequest(String),
    /// A browser is already open on this profile and cannot be reused as asked.
    AlreadyRunning {
        pid: u32,
        detail: String,
    },
    TooMany(String),
    /// Refused by policy, not by a bad request: the same call would succeed once the
    /// condition changes.
    Forbidden(String),
    Failed(String),
}

impl std::fmt::Display for LaunchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LaunchError::NotInstalled(message)
            | LaunchError::BadRequest(message)
            | LaunchError::TooMany(message)
            | LaunchError::Forbidden(message)
            | LaunchError::Failed(message) => f.write_str(message),
            LaunchError::AlreadyRunning { pid, detail } => write!(
                f,
                "a browser is already open on this profile (pid {pid}) and {detail}; quit it \
                 (closing the window is not enough on macOS), then open again"
            ),
        }
    }
}

impl std::error::Error for LaunchError {}

#[derive(Debug, Default)]
pub struct LaunchRequest {
    pub browser: Option<BrowserKind>,
    pub url: Option<String>,
    /// Use a throwaway profile instead of the persistent Sniper one.
    pub fresh: bool,
    /// Ask for the way an agent drives this browser. For a driver that opens a port
    /// that is what this switches on, and it is off by default because the port lets
    /// any local process drive a browser holding the profile's logged-in sessions. A
    /// driver with no port (ego) is always reachable by its name, so this changes
    /// nothing there.
    pub agent: bool,
}

pub struct LaunchContext<'a> {
    pub data_dir: &'a Path,
    pub proxy_addr: SocketAddr,
    pub cert_der: &'a [u8],
    pub devtools_wait: Duration,
    pub early_exit_probe: Duration,
    pub startup_settle: Duration,
    /// The browser the user chose as their default. Used only when the request names
    /// none, and only if it is installed.
    pub preferred: Option<BrowserKind>,
    /// The session the browser is for, when it is not the one the main listener
    /// records into. `proxy_addr` is then that session's own port, and the browser
    /// gets a profile no other session's browser shares.
    pub session: Option<Uuid>,
    /// The main proxy listener, which is `proxy_addr` unless the browser is for a
    /// session with its own port. It is the way in from another machine, so
    /// whether a driver port may be opened is read from it.
    pub main_proxy_addr: SocketAddr,
    /// A browser starts with the cookies of all of Sniper's browsers of the
    /// same kind, so signing in once, in any of them, serves every session.
    /// Off unless the user chose it: testing as two users needs the browsers
    /// kept apart.
    pub share_sign_ins: bool,
}

impl<'a> LaunchContext<'a> {
    pub fn new(data_dir: &'a Path, proxy_addr: SocketAddr, cert_der: &'a [u8]) -> Self {
        Self {
            data_dir,
            proxy_addr,
            cert_der,
            devtools_wait: DEVTOOLS_WAIT,
            early_exit_probe: EARLY_EXIT_PROBE,
            startup_settle: STARTUP_SETTLE,
            preferred: None,
            session: None,
            main_proxy_addr: proxy_addr,
            share_sign_ins: false,
        }
    }

    /// The profile a browser has here, unless it gets a throwaway one.
    fn profile(&self, kind: BrowserKind) -> PathBuf {
        let root = self.data_dir.join("browser-profiles");
        match self.session {
            Some(session) => session_profiles_dir(&root, session),
            None => root,
        }
        .join(kind.name())
    }

    /// For a session that has its own port, which `proxy_addr` must be.
    pub fn for_session(mut self, session: Uuid, main_proxy_addr: SocketAddr) -> Self {
        self.session = Some(session);
        self.main_proxy_addr = main_proxy_addr;
        self
    }
}

/// Where the profiles of one session's browsers are kept: beside the shared
/// ones, not in the session's folder, so a session folder that is copied or
/// sent to someone carries no logged-in cookies.
fn session_profiles_dir(profiles_root: &Path, session: Uuid) -> PathBuf {
    profiles_root.join(format!("session-{session}"))
}

#[derive(Debug, Serialize)]
pub struct LaunchedBrowser {
    pub browser: &'static str,
    pub pid: u32,
    pub profile_dir: String,
    pub fresh: bool,
    pub proxy: String,
    pub url: String,
    pub driver: Driver,
    /// The browser was already running with these settings, so this opened another
    /// window in it instead of starting a second one.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub reused: bool,
    /// The colour the window wears, `#rrggbb`, and its name when Sniper gave it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color_name: Option<&'static str>,
    /// The browser started with cookies of Sniper's other browsers of the same
    /// kind, as they were on disk then.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub sign_ins_copied: bool,
    /// What an agent needs to drive it. Absent when the driver has nothing to offer
    /// unless asked (a DevTools port, BrowserOS neo's server) and was not, or when the
    /// browser ended or never reported its port (see `warnings` and `hint`). For ego
    /// it is always a name Sniper chose, present from the start, not proof the
    /// service is ready.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub control: Option<Control>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// What a running browser on a profile was started with. A later launch is
/// compared against it, because Chromium hands a second launch to the running
/// process and ignores the switches the second one carries.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Owner {
    pid: u32,
    exe: PathBuf,
    proxy: String,
    /// Whether the browser has the port an agent drives it through, which a later
    /// launch may need. The name predates BrowserOS neo's server, which counts too.
    #[serde(alias = "debug_port")]
    devtools_port: bool,
    /// When this process started the browser. Not saved: a record read back from
    /// disk is from an earlier run, long past its first window.
    #[serde(skip)]
    started: Option<std::time::Instant>,
}

/// How a browser process ended, with the tail of what it printed. The tail is read
/// by the watcher before a throwaway profile is deleted, because the log it would
/// otherwise point to goes with the profile.
struct Exit {
    status: String,
    /// Ended with status 0. A second launch handed to a running browser does.
    success: bool,
    output: String,
}

impl Exit {
    fn describe(&self) -> String {
        if self.output.is_empty() {
            self.status.clone()
        } else {
            format!("{}; it printed: {}", self.status, self.output)
        }
    }
}

/// Open the requested browser, or the default when none is named: the saved choice
/// while it is installed, otherwise the first installed browser in `ALL`.
pub async fn launch(
    ctx: &LaunchContext<'_>,
    request: LaunchRequest,
) -> Result<LaunchedBrowser, LaunchError> {
    let (kind, exe, fell_back_from) = choose(request.browser, ctx.preferred, find_executable)?;
    let mut launched = launch_at(ctx, kind, &exe, request).await?;
    if let Some(missing) = fell_back_from {
        // A choice saved on another platform (ego exists only on macOS) is not
        // "not installed" here, and saying so would send someone looking for an
        // installer that does not exist.
        let why = if missing.platforms().contains(&current_platform()) {
            "is not installed"
        } else {
            "is not available on this platform"
        };
        launched.warnings.push(format!(
            "your default browser ({}) {why}, so {} was opened instead",
            missing.name(),
            kind.name()
        ));
    }
    Ok(launched)
}

/// Which browser a request resolves to, and which saved choice, if any, had to be
/// passed over because it is not installed. A browser the caller named is never
/// replaced. A saved default is honoured while it can be; once it has gone, opening
/// something beats failing, but the caller is told so the window that appears is
/// not a surprise.
fn choose(
    named: Option<BrowserKind>,
    preferred: Option<BrowserKind>,
    find: impl Fn(BrowserKind) -> Option<PathBuf>,
) -> Result<(BrowserKind, PathBuf, Option<BrowserKind>), LaunchError> {
    if let Some(kind) = named {
        let exe =
            find(kind).ok_or_else(|| LaunchError::NotInstalled(not_installed_message(kind)))?;
        return Ok((kind, exe, None));
    }
    let fell_back_from = preferred.filter(|kind| find(*kind).is_none());
    resolve_default(preferred, &find)
        .and_then(|kind| find(kind).map(|exe| (kind, exe, fell_back_from)))
        .ok_or_else(|| {
            let looked_for: Vec<_> = BrowserKind::ALL
                .into_iter()
                .filter(|kind| kind.platforms().contains(&current_platform()))
                .map(BrowserKind::name)
                .collect();
            LaunchError::NotInstalled(format!(
                "no supported browser found (looked for {})",
                looked_for.join(", ")
            ))
        })
}

/// The same answer the catalog gives, in the one place a caller who skipped the
/// catalog will read: where the browser does not exist, and how to get it where it
/// does.
pub fn not_installed_message(kind: BrowserKind) -> String {
    if !kind.platforms().contains(&current_platform()) {
        return format!("{} is not available on {}", kind.name(), current_platform());
    }
    match kind.install_hint() {
        Some(hint) => format!("{} is not installed. {hint}", kind.name()),
        None => format!(
            "{} is not installed. Download it from {}",
            kind.name(),
            kind.install_url()
        ),
    }
}

/// What `launch` refuses before it starts anything: a browser that is not
/// installed, one that is not opened in this context, a URL it does not open.
/// A caller that must open a port for the browser asks first, so that a
/// launch refused for what it asks opens none.
pub fn refusal(ctx: &LaunchContext<'_>, request: &LaunchRequest) -> Option<LaunchError> {
    let kind = match choose(request.browser, ctx.preferred, find_executable) {
        Ok((kind, ..)) => kind,
        Err(error) => return Some(error),
    };
    refuse_before_start(ctx, kind, request).err()
}

/// The refusals that need nothing started, and the URL the browser opens.
fn refuse_before_start(
    ctx: &LaunchContext<'_>,
    kind: BrowserKind,
    request: &LaunchRequest,
) -> Result<String, LaunchError> {
    let driver = kind.driver();
    if driver.opens_port(request.agent) && !ctx.main_proxy_addr.ip().is_loopback() {
        // The header guards on the API only keep web pages out, and a proxy that
        // listens beyond loopback relays requests to local ports, including this
        // one, which hands over the browser's logged-in sessions. A session's own
        // port is always on loopback, so the main listener is what is asked.
        return Err(LaunchError::Forbidden(format!(
            "{} is only opened while the proxy listens on loopback only",
            driver.port_name()
        )));
    }
    if ctx.session.is_some() && driver.shared_instance_hint().is_some() {
        // Its command drives whichever copy of the browser runs. Two sessions
        // would each be told to use it, and one agent would drive the other's.
        return Err(LaunchError::Forbidden(format!(
            "{} cannot be pointed at one window, so it is opened only for the session the \
             proxy listener records into; name another browser for a session with its own port",
            kind.name()
        )));
    }
    validate_url(request.url.as_deref().unwrap_or("about:blank"))
}

enum Started {
    /// A new process. `exited` reports its exit status text when it ends.
    New {
        pid: u32,
        exited: mpsc::Receiver<Exit>,
        own_port: Option<u16>,
        /// The colour the profile was given, unless that failed.
        color: Option<u32>,
        sign_ins_copied: bool,
    },
    /// An already-running browser took the request.
    Reused(Owner),
    /// A browser still opening its first window, which can take the page then.
    Settling(std::time::Instant),
}

async fn launch_at(
    ctx: &LaunchContext<'_>,
    kind: BrowserKind,
    exe: &Path,
    request: LaunchRequest,
) -> Result<LaunchedBrowser, LaunchError> {
    let driver = kind.driver();
    let wants_port = driver.opens_port(request.agent);
    let url = refuse_before_start(ctx, kind, &request)?;
    let spki =
        spki_sha256_base64(ctx.cert_der).map_err(|error| LaunchError::Failed(error.to_string()))?;
    let proxy = proxy_arg(ctx.proxy_addr);

    let profiles_root = ctx.data_dir.join("browser-profiles");
    let profile = match request.fresh {
        true => profiles_root.join(format!("fresh-{}", Uuid::new_v4())),
        false => ctx.profile(kind),
    };
    let server_name = driver.server_name(ctx.proxy_addr.port(), &profile);
    let first_run_done = driver.first_run_done();

    let prepared = {
        let (root, profile) = (profiles_root.clone(), profile.clone());
        tokio::task::spawn_blocking(move || {
            sweep_stale_fresh_profiles(&root);
            prepare_profile(&profile)
        })
        .await
    };
    match prepared {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            return Err(LaunchError::Failed(format!(
                "could not prepare the browser profile: {error}"
            )))
        }
        Err(error) => return Err(LaunchError::Failed(error.to_string())),
    }

    let mut warnings = Vec::new();
    let mut watched = true;
    // Decide and start under one lock, so two launches cannot both conclude the
    // profile is free.
    let started = {
        let mut live = live_profiles()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let existing = if request.fresh {
            None
        } else {
            current_owner(&profile, &live, exe, driver)
        };
        match existing {
            Some(owner) if owner.proxy == proxy && (owner.devtools_port || !wants_port) => {
                // Same settings: the running browser is already wired correctly, so
                // starting the binary again just opens another window in it. This
                // is what makes the button work on macOS, where closing the last
                // window leaves the process running.
                let settles = owner
                    .started
                    .map(|at| at + ctx.startup_settle)
                    .filter(|at| *at > std::time::Instant::now());
                if settles.is_none() {
                    let Some(slot) = HandoffSlot::take(&profile) else {
                        return Err(LaunchError::TooMany(format!(
                            "{MAX_HANDOFFS_PER_PROFILE} windows are already being opened in \
                             this browser; wait a moment and try again"
                        )));
                    };
                    // Do not allocate a fresh `own_port` for a handoff: the running
                    // browser already owns its port and ignores launch switches.
                    let args = build_args(
                        &profile,
                        &proxy,
                        &spki,
                        None,
                        &driver.launch_args(
                            request.agent,
                            server_name.as_deref(),
                            None,
                            first_run_done,
                        ),
                        &url,
                    );
                    // No log: the running browser has that file open, and opening it
                    // again to truncate would wipe what it has printed so far.
                    let child = spawn_browser(exe, &args, &profile, false)?;
                    reap_in_background(child, slot);
                }
                match settles {
                    // Two requests that name no page are one intent.
                    Some(at) if request.url.is_some() => Started::Settling(at),
                    _ => Started::Reused(owner),
                }
            }
            Some(owner) => {
                let detail = if owner.proxy.is_empty() {
                    format!("was started without a proxy, not {proxy}")
                } else if owner.proxy != proxy {
                    format!("was started for the proxy at {}, not {proxy}", owner.proxy)
                } else {
                    format!("was started without {}", driver.port_name())
                };
                return Err(LaunchError::AlreadyRunning {
                    pid: owner.pid,
                    detail,
                });
            }
            None => {
                if request.fresh {
                    let throwaway_open = live
                        .keys()
                        .filter(|path| path.starts_with(&profiles_root) && is_throwaway(path))
                        .count();
                    if throwaway_open >= MAX_LIVE_BROWSERS {
                        let _ = fs::remove_dir_all(&profile);
                        return Err(LaunchError::TooMany(format!(
                            "{MAX_LIVE_BROWSERS} throwaway Sniper browsers are already open; quit \
                             one (closing the last window is not enough on macOS) before opening \
                             another"
                        )));
                    }
                }
                if wants_port {
                    // A leftover from an earlier run would be read as this run's
                    // port. Cleared here, after the decision above, so a launch
                    // that is refused never touches a running browser's file.
                    match fs::remove_file(profile.join(driver.port_file())) {
                        Err(error) if error.kind() != io::ErrorKind::NotFound => {
                            warnings.push(format!("could not clear a stale port file: {error}"));
                        }
                        _ => {}
                    }
                }
                // On every start, as the browser reads it only then. Chosen
                // under the lock, so two browsers started at once cannot take
                // the same free colour.
                let color = color_for(
                    ctx.proxy_addr.port(),
                    worn_color(&profile),
                    &live_browsers_in(ctx.data_dir, &live),
                );
                let color = match paint_profile(&profile, color) {
                    Ok(()) => Some(color),
                    Err(error) => {
                        warnings.push(format!("could not colour the browser: {error}"));
                        None
                    }
                };
                // Here, once no browser holds the profile: one that runs has
                // the files open, and the copy would be lost when it quits.
                let sign_ins_copied = ctx.share_sign_ins
                    && !request.fresh
                    && share_sign_ins(&signed_in_profiles(&profiles_root, kind), &profile)
                        .unwrap_or_else(|error| {
                            warnings.push(format!(
                                "could not copy the sign-ins of another {} profile: {error}",
                                kind.name()
                            ));
                            false
                        });
                let own_port = driver.own_port();
                // Guard `own_port` before spawning so remote proxy clients
                // cannot reach it during the `read_port` wait window.
                if let Some(port) = own_port {
                    remember_driver_ports(&profile, vec![port]);
                }
                let mut driver_args = driver.launch_args(
                    request.agent,
                    server_name.as_deref(),
                    own_port,
                    first_run_done,
                );
                // Chromium deletes the cookies that end with the browser when it
                // starts, unless it restores the last session. `forget_tabs`
                // cleared the tabs that would come back with them.
                if sign_ins_copied {
                    driver_args.push("--restore-last-session".to_string());
                }
                let args = build_args(&profile, &proxy, &spki, own_port, &driver_args, &url);
                let child = match spawn_browser(exe, &args, &profile, true) {
                    Ok(child) => child,
                    Err(error) => {
                        if own_port.is_some() {
                            forget_driver_ports(&profile);
                        }
                        if request.fresh {
                            let _ = fs::remove_dir_all(&profile);
                        }
                        return Err(error);
                    }
                };
                let pid = child.id();
                let owner = Owner {
                    pid,
                    exe: exe.to_path_buf(),
                    proxy: proxy.clone(),
                    devtools_port: wants_port,
                    started: Some(std::time::Instant::now()),
                };
                if let Err(error) = write_owner(&profile, &owner) {
                    // Without the record a later Sniper cannot tell this browser is
                    // open, so the caller is told rather than left to find out.
                    warn!(%error, "could not record which browser owns the profile");
                    warnings.push(format!(
                        "could not record which browser owns the profile: {error}"
                    ));
                }
                live.insert(profile.clone(), owner);
                let (exited_tx, exited) = mpsc::channel();
                if let Err(error) =
                    watch_browser(child, &profile, pid, exe, request.fresh, exited_tx)
                {
                    // Without the watcher nothing would ever clear this entry. The
                    // record stays: it is checked against the running process, so it
                    // keeps protecting a live browser and is discarded once it is not.
                    live.remove(&profile);
                    watched = false;
                    warnings.push(format!("could not watch the browser process: {error}"));
                }
                Started::New {
                    pid,
                    exited,
                    own_port,
                    color,
                    sign_ins_copied,
                }
            }
        }
    };

    let mut reused_has_port = false;
    let (mut pid, mut reused, mut exited, own_port, color, sign_ins_copied) = match started {
        Started::Settling(at) => {
            tokio::time::sleep_until(at.into()).await;
            // Decided again, since the browser may have quit meanwhile.
            return Box::pin(launch_at(ctx, kind, exe, request)).await;
        }
        Started::New {
            pid,
            exited,
            own_port,
            color,
            sign_ins_copied,
        } => {
            info!(
                browser = kind.name(),
                pid,
                fresh = request.fresh,
                "opened Sniper browser"
            );
            (pid, false, Some(exited), own_port, color, sign_ins_copied)
        }
        Started::Reused(owner) => {
            info!(
                browser = kind.name(),
                pid = owner.pid,
                "opened another window in the running Sniper browser"
            );
            reused_has_port = owner.devtools_port;
            (owner.pid, true, None, None, worn_color(&profile), false)
        }
    };

    let log_path = profile.join(LAUNCH_LOG);
    let mut ended = false;
    let mut port = None;
    if wants_port {
        match read_port(driver, &profile, ctx.devtools_wait, exited.as_mut()).await {
            PortWait::Port(read) => port = Some(read),
            PortWait::BrowserExited(exit) => {
                ended = true;
                warnings.push(format!(
                    "the browser exited ({}) before reporting {}{}",
                    exit.describe(),
                    driver.port_name(),
                    log_hint(request.fresh, &log_path)
                ));
            }
            PortWait::TimedOut => warnings.push(format!(
                "the browser did not report {} within {} seconds",
                driver.port_name(),
                ctx.devtools_wait.as_secs()
            )),
        }
    } else if let Some(exited) = exited.as_mut() {
        if let Some(exit) = wait_for_exit(exited, ctx.early_exit_probe).await {
            if let Some(holder) = handed_off_to(&profile, exe, &exit) {
                // The binary gave its window to a browser that holds the profile and
                // exited, which is what a second window is. It lands here when the
                // browser relaunched itself a moment before this open and no record
                // named its new process yet.
                pid = holder;
                reused = true;
            } else {
                ended = true;
                warnings.push(format!(
                    "the browser process ended within {} ms ({}): it either could not start \
                     or handed the request to a browser already running elsewhere{}",
                    ctx.early_exit_probe.as_millis(),
                    exit.describe(),
                    log_hint(request.fresh, &log_path)
                ));
            }
        }
    }
    // A browser that ended has nothing to drive, whichever driver it has. Handing
    // out its name anyway sends the agent to a command that fails.
    let control = if ended {
        None
    } else {
        driver.control(port, server_name.as_deref())
    };
    if !ended {
        // Synchronize with `watch_browser`'s cleanup under `live_profiles()` so
        // an already-exited browser can never re-insert leaked ports into the
        // global guard set after `forget_driver_ports` has already run.
        let live = live_profiles()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if reused {
            // Preserve the ports already guarded for the running browser; only
            // merge a newly read driver port if this reuse asked for one and
            // the profile still has a live owner.
            if let Some(port) = port {
                if live.contains_key(&profile) || read_owner(&profile).is_some() {
                    merge_driver_ports(&profile, vec![port]);
                }
            }
        } else {
            let ports: Vec<u16> = own_port.into_iter().chain(port).collect();
            // A browser nothing watches has no cleanup to race with, and its
            // entry is gone from `live` although it runs.
            // ponytail: its ports then stay guarded until Sniper stops, as those
            // `recover_driver_ports` finds do; nothing sees that browser quit.
            if !ports.is_empty()
                && (!watched || live.get(&profile).is_some_and(|owner| owner.pid == pid))
            {
                remember_driver_ports(&profile, ports);
            }
        }
    }
    let hint = if ended {
        Some("the browser ended at once, so there is nothing to drive; see warnings".to_string())
    } else if let Some(hint) = driver.shared_instance_hint() {
        Some(hint.to_string())
    } else if control.is_none() && !request.agent {
        // Asking again is refused while this browser runs, because it was started
        // without the port; saying so here saves the round trip that finds out.
        Some(if reused_has_port {
            format!(
                "this browser already has {} from an earlier agent open; open again with \
                 agent to get its endpoint",
                driver.port_name()
            )
        } else {
            "opened without agent control; to get it, quit this browser (closing the window \
             is not enough on macOS) and open again with agent, or add fresh for a separate \
             throwaway browser"
                .to_string()
        })
    } else {
        None
    };

    Ok(LaunchedBrowser {
        browser: kind.name(),
        pid,
        profile_dir: profile.display().to_string(),
        fresh: request.fresh,
        proxy,
        url,
        driver,
        reused,
        color: color.map(color_css),
        color_name: color.and_then(color_name),
        sign_ins_copied,
        control,
        hint,
        warnings,
    })
}

/// A throwaway profile, and the log inside it, is gone by the time anyone reads the
/// warning, so only a persistent profile's log is worth naming.
fn log_hint(fresh: bool, log_path: &Path) -> String {
    if fresh {
        String::new()
    } else {
        format!("; full output in {}", log_path.display())
    }
}

/// Polls rather than sleeping once: a browser that dies at once is reported at once,
/// and only a healthy one costs the full probe.
async fn wait_for_exit(exited: &mut mpsc::Receiver<Exit>, within: Duration) -> Option<Exit> {
    let deadline = tokio::time::Instant::now() + within;
    loop {
        if let Ok(exit) = exited.try_recv() {
            return Some(exit);
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The browser a launch that ended at once gave its window to: one that exited
/// cleanly while a live browser of the same executable holds the profile's lock.
/// Anything else that ends this fast is a browser that could not start.
fn handed_off_to(profile: &Path, exe: &Path, exit: &Exit) -> Option<u32> {
    exit.success.then(|| lock_holder(profile, exe)).flatten()
}

fn is_throwaway(profile: &Path) -> bool {
    profile
        .file_name()
        .is_some_and(|name| name.to_string_lossy().starts_with("fresh-"))
}

/// Only http(s) URLs. The value becomes a command-line argument, and a string that
/// parses as an absolute URL cannot also be read as a switch.
fn validate_url(raw: &str) -> Result<String, LaunchError> {
    if raw == "about:blank" {
        return Ok(raw.to_string());
    }
    let parsed = url::Url::parse(raw)
        .map_err(|_| LaunchError::BadRequest(format!("not an absolute URL: {raw}")))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(LaunchError::BadRequest(
            "only http and https URLs can be opened".to_string(),
        ));
    }
    Ok(parsed.to_string())
}

/// A port nothing listens on at this moment.
// ponytail: another process can take it in the moment before the browser binds it.
// Holding it until then would need a browser that accepts an open socket.
fn free_loopback_port() -> Option<u16> {
    std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .and_then(|listener| listener.local_addr())
        .map(|addr| addr.port())
        .ok()
}

/// A wildcard bind is reachable at loopback, but `0.0.0.0` is not an address a
/// browser can connect to.
fn proxy_arg(addr: SocketAddr) -> String {
    let ip = match addr.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::from([127, 0, 0, 1]),
        IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        ip => ip,
    };
    SocketAddr::new(ip, addr.port()).to_string()
}

fn build_args(
    profile: &Path,
    proxy: &str,
    spki: &str,
    own_port: Option<u16>,
    driver_args: &[String],
    url: &str,
) -> Vec<String> {
    let mut args = vec![
        format!("--user-data-dir={}", profile.display()),
        format!("--proxy-server={proxy}"),
        // Chromium sends loopback traffic direct regardless of --proxy-server, which
        // would leave anything the tester runs locally out of the history. A later
        // rule wins in Chromium, so the browser's own port goes after it.
        match own_port {
            Some(port) => {
                format!("--proxy-bypass-list=<-loopback>;127.0.0.1:{port};localhost:{port}")
            }
            None => "--proxy-bypass-list=<-loopback>".to_string(),
        },
        format!("--ignore-certificate-errors-spki-list={spki}"),
        "--no-first-run".to_string(),
        "--no-default-browser-check".to_string(),
        // What a browser asks for by itself says nothing about a site, and all of it
        // would land in the history. Updates of its components stay on: a site with
        // DRM needs the Widevine part that comes that way.
        "--disable-background-networking".to_string(),
        "--disable-features=AutofillServerCommunication,OptimizationHints".to_string(),
    ];
    args.extend(driver_args.iter().cloned());
    args.push(url.to_string());
    args
}

fn prepare_profile(profile: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        // The profile holds cookies and saved logins.
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(profile)
    }
    #[cfg(not(unix))]
    fs::create_dir_all(profile)
}

/// The colours a browser's window wears, so the window says which session it
/// sends to. Each reads on the dark and the light themes, and in this order
/// a colour and the next are far apart on the colour wheel.
/// The name is what an agent tells the person: "the green window".
const BROWSER_COLORS: [(u32, &str); 8] = [
    (0x307acd, "blue"),
    (0xb96215, "orange"),
    (0x288b39, "green"),
    (0xcc3f8a, "pink"),
    (0x917608, "yellow"),
    (0x9a5cd0, "purple"),
    (0x14858a, "teal"),
    (0xda413b, "red"),
];

/// The colour a browser started for `port` wears. One already sending to
/// the port gives its own, so a session's windows match. Otherwise the
/// profile keeps the one it wore last, then the port's own by number, then
/// the next after it, whichever no other session's browser wears now; with
/// every colour worn, the port's own.
fn color_for(port: u16, own: Option<u32>, live: &[LiveBrowser]) -> u32 {
    if let Some(color) = port_color(live, port) {
        return color;
    }
    let worn: Vec<u32> = live.iter().filter_map(|browser| browser.color).collect();
    let start = usize::from(port) % BROWSER_COLORS.len();
    let by_number = (0..BROWSER_COLORS.len())
        .map(|step| BROWSER_COLORS[(start + step) % BROWSER_COLORS.len()].0);
    own.into_iter()
        .chain(by_number)
        .find(|color| !worn.contains(color))
        .unwrap_or(BROWSER_COLORS[start].0)
}

/// The colour the browsers sending to `port` wear, if one of them wears one.
pub fn port_color(live: &[LiveBrowser], port: u16) -> Option<u32> {
    live.iter()
        .filter(|browser| browser.proxy_port == port)
        .find_map(|browser| browser.color)
}

/// A colour as the session list draws it.
pub fn color_css(color: u32) -> String {
    format!("#{color:06x}")
}

/// The name of a colour Sniper gives. One picked in the browser's own menu has
/// none.
pub fn color_name(color: u32) -> Option<&'static str> {
    BROWSER_COLORS
        .iter()
        .find(|(given, _)| *given == color)
        .map(|(_, name)| *name)
}

/// The theme colour a profile's window wears, if it wears one: the one
/// `paint_profile` gave it, or one picked in the browser's own menu.
fn worn_color(profile: &Path) -> Option<u32> {
    let prefs: serde_json::Value =
        serde_json::from_slice(&fs::read(profile.join("Default").join("Preferences")).ok()?)
            .ok()?;
    if prefs["extensions"]["theme"]["id"] != "user_color_theme_id" {
        return None;
    }
    // Chromium reads a transparent colour, zero, as none.
    let argb = prefs["browser"]["theme"]["user_color2"]
        .as_i64()
        .filter(|argb| *argb != 0)?;
    Some(argb as u32 & 0xff_ffff)
}

/// Gives the profile Chromium's own theme colour, as choosing one in
/// "Customize Chrome" does. Chromium reads it only when it starts, so this is
/// written before then, into the same file ChromeDriver seeds a new profile's
/// settings in. The rest of the file is kept: it is the browser's settings.
fn paint_profile(profile: &Path, color: u32) -> io::Result<()> {
    let dir = profile.join("Default");
    let path = dir.join("Preferences");
    let mut prefs = match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => serde_json::json!({}),
        Err(error) => return Err(error),
    };
    // Each step is an object Chromium wrote, or one that is not there yet.
    fn object_at<'a>(
        mut value: &'a mut serde_json::Value,
        keys: &[&str],
    ) -> io::Result<&'a mut serde_json::Map<String, serde_json::Value>> {
        let unexpected = || io::Error::new(io::ErrorKind::InvalidData, "unexpected Preferences");
        for key in keys {
            value = value
                .as_object_mut()
                .ok_or_else(unexpected)?
                .entry(*key)
                .or_insert_with(|| serde_json::json!({}));
        }
        value.as_object_mut().ok_or_else(unexpected)
    }
    object_at(&mut prefs, &["extensions", "theme"])?
        .insert("id".into(), "user_color_theme_id".into());
    let theme = object_at(&mut prefs, &["browser", "theme"])?;
    // An opaque ARGB colour as a signed number, as Chromium keeps it, and
    // the variant Chromium gives a colour picked in its own menu.
    theme.insert("user_color2".into(), ((0xff00_0000 | color) as i32).into());
    theme.insert("color_variant2".into(), 1.into());

    fs::create_dir_all(&dir)?;
    let temporary = dir.join("Preferences.sniper-tmp");
    fs::write(
        &temporary,
        serde_json::to_vec(&prefs).map_err(io::Error::other)?,
    )?;
    crate::platform::rename(&temporary, &path)
}

/// Where in a profile its cookies are kept: `Default/Network` where Chromium
/// moved them so its network service can run sandboxed (Windows, and macOS in
/// newer versions), `Default` elsewhere.
fn cookie_store(profile: &Path) -> Option<PathBuf> {
    let default = PathBuf::from("Default");
    [default.join("Network"), default]
        .into_iter()
        .find(|dir| profile.join(dir).join("Cookies").is_file())
}

/// The profiles of `kind` that hold cookies, the one whose browser saved them
/// last first: the main one and each session's. A throwaway profile is clean
/// on purpose, so it is never one.
fn signed_in_profiles(profiles_root: &Path, kind: BrowserKind) -> Vec<PathBuf> {
    let saved = |profile: &Path| {
        let store = profile.join(cookie_store(profile)?);
        ["Cookies", "Cookies-journal", "Cookies-wal"]
            .iter()
            .filter_map(|name| fs::metadata(store.join(name)).ok()?.modified().ok())
            .max()
    };
    let sessions = fs::read_dir(profiles_root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("session-"))
        .map(|entry| entry.path().join(kind.name()));
    let mut profiles: Vec<_> = std::iter::once(profiles_root.join(kind.name()))
        .chain(sessions)
        .filter_map(|profile| Some((saved(&profile)?, profile)))
        .collect();
    profiles.sort_by_key(|(saved, _)| std::cmp::Reverse(*saved));
    profiles.into_iter().map(|(_, profile)| profile).collect()
}

/// Gives a browser about to start on `profile` the cookies of every one of
/// `from`, as `signed_in_profiles` lists them. Where they cannot be merged it
/// gets those of the first alone. Whether it shares any now, and so has to
/// keep them all when it starts.
fn share_sign_ins(from: &[PathBuf], profile: &Path) -> io::Result<bool> {
    if from.iter().all(|from| from == profile) {
        return Ok(false);
    }
    merge_sign_ins(from, profile).or_else(|error| {
        warn!(%error, "could not merge the browsers' cookies; taking the newest store alone");
        if from[0] == profile {
            return forget_tabs(profile).map(|_| true);
        }
        copy_sign_ins(&from[0], profile)
    })
}

/// SQLite's own command, which macOS has and a Linux system may. Windows has
/// none, and there each profile encrypts its cookies with a key of its own, so
/// those of two profiles cannot be in one store.
const SQLITE_PATH: &str = "/usr/bin/sqlite3";

/// Puts the cookies of all of `from` into `profile`: where two hold the same
/// one, the one updated last. The store saved last alone is not enough, as any
/// page sets cookies: it is often that of a browser that never signed in.
fn merge_sign_ins(from: &[PathBuf], profile: &Path) -> io::Result<bool> {
    // In the profile, so the copies are as private as the store they become.
    let work = profile.join("sniper-sign-ins");
    let merged = merge_cookies(from, &work).and_then(|added| {
        if added == 0 && from[0] == profile {
            return forget_tabs(profile).map(|_| true);
        }
        copy_sign_ins(&work.join("0"), profile)
    });
    let _ = fs::remove_dir_all(&work);
    merged
}

/// Adds the cookies of the rest of `from` to a copy of the first one's store,
/// in `work/0`. How many cookies that added or replaced.
fn merge_cookies(from: &[PathBuf], work: &Path) -> io::Result<u64> {
    ignore_missing(fs::remove_dir_all(work))?;
    // A browser that runs has its store open, so each is read from a copy.
    let mut stores = Vec::new();
    for (index, from) in from.iter().enumerate() {
        let copy = PathBuf::from(index.to_string());
        match copy_sign_ins(from, &work.join(&copy)) {
            Err(error) if index == 0 => return Err(error),
            // One of the others that cannot be read is left out.
            Err(_) => {}
            Ok(_) => stores
                .extend(cookie_store(&work.join(&copy)).map(|dir| copy.join(dir).join("Cookies"))),
        }
    }
    let (first, others) = stores.split_first().ok_or(io::ErrorKind::NotFound)?;
    let sqlite = |script: &str| -> io::Result<String> {
        let path = work.join("merge.sql");
        fs::write(&path, script)?;
        let output = Command::new(SQLITE_PATH)
            // Not the person's `.sqliterc`, which can change what is printed.
            .args(["-batch", "-init", "/dev/null"])
            .arg(first)
            .current_dir(work)
            .stdin(fs::File::open(&path)?)
            .output()?;
        if !output.stderr.is_empty() {
            let error = String::from_utf8_lossy(&output.stderr);
            warn!(%error, "some of the browsers' cookies could not be read");
        }
        String::from_utf8(output.stdout).map_err(io::Error::other)
    };
    // By name: a store Chromium brought up to date from an older version may
    // have its columns in another order.
    let columns =
        sqlite("SELECT group_concat('\"' || name || '\"') FROM pragma_table_info('cookies');")?;
    let columns = columns.trim();
    let newer = columns.replace("\",\"", "\",excluded.\"");
    let mut script = String::new();
    // Read from a file, the script goes on after a store that is not readable.
    // A store of another version may encrypt its cookies another way.
    for store in others {
        script.push_str(&format!(
            "ATTACH '{}' AS other;
             INSERT INTO cookies ({columns}) SELECT {columns} FROM other.cookies
               WHERE (SELECT value FROM other.meta WHERE key = 'version')
                 = (SELECT value FROM main.meta WHERE key = 'version')
               ON CONFLICT DO UPDATE SET ({columns}) = (excluded.{newer})
               WHERE excluded.last_update_utc > cookies.last_update_utc;
             DETACH other;\n",
            store.display()
        ));
    }
    script.push_str("SELECT total_changes(); PRAGMA quick_check;");
    let result = sqlite(&script)?;
    match result.trim().split_once('\n') {
        Some((added, "ok")) => added.parse().map_err(io::Error::other),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the merged cookie store is not sound",
        )),
    }
}

/// Gives a browser about to start on `profile` the sign-ins of `from`, a
/// profile of the same browser: its cookie store as it is on disk, and the
/// key the store is encrypted with where the profile keeps one. Chromium
/// writes cookies about every thirty seconds, so one set a moment ago may
/// not be there. Whether `from` had a store to copy.
fn copy_sign_ins(from: &Path, profile: &Path) -> io::Result<bool> {
    let Some(store) = cookie_store(from) else {
        return Ok(false);
    };
    // Where the profile has one already: a browser updated to keep it elsewhere
    // moves it there itself, over any that is there. Else where `from` has it.
    let to = profile.join(cookie_store(profile).unwrap_or_else(|| store.clone()));
    let store = from.join(store);
    fs::create_dir_all(&to)?;
    // The journal or log of a store being written holds part of it, so it
    // goes with it; one the profile kept from its own last run would be read
    // against the copy. SQLite rebuilds the shared-memory index.
    for name in ["Cookies", "Cookies-journal", "Cookies-wal", "Cookies-shm"] {
        let source = store.join(name);
        if name != "Cookies-shm" && source.is_file() {
            let temporary = to.join(format!("{name}.sniper-tmp"));
            fs::copy(&source, &temporary)?;
            crate::platform::rename(&temporary, &to.join(name))?;
        } else {
            ignore_missing(fs::remove_file(to.join(name)))?;
        }
    }
    copy_cookie_key(from, profile)?;
    forget_tabs(profile)?;
    Ok(true)
}

/// The browser is started to restore its last session, which keeps the
/// cookies; the tabs that session left would come back with them.
fn forget_tabs(profile: &Path) -> io::Result<()> {
    if !brings_tabs_back(profile) {
        for tabs in ["Sessions", "Sessions_Encrypted"] {
            ignore_missing(fs::remove_dir_all(profile.join("Default").join(tabs)))?;
        }
    }
    Ok(())
}

/// Whether the person set the browser to continue where it left off.
fn brings_tabs_back(profile: &Path) -> bool {
    fs::read(profile.join("Default").join("Preferences"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        // The last session, and the last session with pages of their choice.
        .is_some_and(|prefs| matches!(prefs["session"]["restore_on_startup"].as_i64(), Some(1 | 6)))
}

/// On Windows the key a profile's cookies are encrypted with is the
/// profile's own, kept in `Local State`, and a copied store cannot be read
/// without it. Elsewhere the key is the browser's and the file holds none.
fn copy_cookie_key(from: &Path, profile: &Path) -> io::Result<()> {
    fn read(path: &Path) -> io::Result<Option<serde_json::Value>> {
        match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(io::Error::other),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }
    let Some(key) = read(&from.join("Local State"))?
        .and_then(|mut state| state.get_mut("os_crypt").map(serde_json::Value::take))
    else {
        return Ok(());
    };
    let path = profile.join("Local State");
    let mut state = read(&path)?.unwrap_or_else(|| serde_json::json!({}));
    state
        .as_object_mut()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "unexpected Local State"))?
        .insert("os_crypt".into(), key);
    let temporary = profile.join("Local State.sniper-tmp");
    fs::write(
        &temporary,
        serde_json::to_vec(&state).map_err(io::Error::other)?,
    )?;
    crate::platform::rename(&temporary, &path)
}

/// Removing what is not there is no failure.
fn ignore_missing(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// The browser's stderr goes to a file in its profile, so a browser that cannot
/// start (a sandboxed package that cannot write the profile, a bad flag) leaves a
/// reason behind instead of silence.
fn spawn_browser(
    exe: &Path,
    args: &[String],
    profile: &Path,
    keep_log: bool,
) -> Result<BrowserChild, LaunchError> {
    let log = keep_log
        .then(|| fs::File::create(profile.join(LAUNCH_LOG)).ok())
        .flatten();
    #[cfg(target_os = "macos")]
    let spawned = disclaimed::spawn(exe, args, log.as_ref());
    #[cfg(not(target_os = "macos"))]
    let spawned = Command::new(exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log.map_or_else(Stdio::null, Stdio::from))
        .spawn();
    spawned
        .map_err(|error| LaunchError::Failed(format!("could not start {}: {error}", exe.display())))
}

/// On macOS a browser Sniper starts answers for itself. macOS asks the process
/// responsible for a child about the privacy permissions the child uses (screen
/// recording, input monitoring), and Sniper's ad-hoc signature changes with every
/// build, so a browser answering as Sniper lost each grant at the next build. As
/// its own responsible process it is asked under its maker's signature, which
/// keeps. Chromium and LLDB start processes this way. It stays Sniper's child.
#[cfg(target_os = "macos")]
mod disclaimed {
    use std::{
        ffi::{c_char, c_int, CString},
        fs, io, iter,
        os::unix::{
            ffi::{OsStrExt, OsStringExt},
            io::AsRawFd,
            process::ExitStatusExt,
        },
        path::Path,
        process::ExitStatus,
        ptr,
    };

    pub(super) struct Child {
        pid: libc::pid_t,
    }

    impl Child {
        pub(super) fn id(&self) -> u32 {
            self.pid as u32
        }

        pub(super) fn wait(&mut self) -> io::Result<ExitStatus> {
            let mut status = 0;
            loop {
                if unsafe { libc::waitpid(self.pid, &mut status, 0) } == self.pid {
                    return Ok(ExitStatus::from_raw(status));
                }
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error);
                }
            }
        }
    }

    /// What `std::process::Command` does with stdin and stdout on /dev/null, plus
    /// the disclaim, which it has no way to ask for.
    pub(super) fn spawn(
        exe: &Path,
        args: &[String],
        stderr: Option<&fs::File>,
    ) -> io::Result<Child> {
        let program = CString::new(exe.as_os_str().as_bytes())?;
        let argv = iter::once(Ok(program.clone()))
            .chain(args.iter().map(|arg| CString::new(arg.as_str())))
            .collect::<Result<Vec<_>, _>>()?;
        // std copies the environment under its lock; `environ` read directly
        // could be changing under another thread.
        let env: Vec<CString> = std::env::vars_os()
            .filter_map(|(key, value)| {
                let mut pair = key.into_vec();
                pair.push(b'=');
                pair.extend(value.into_vec());
                CString::new(pair).ok()
            })
            .collect();
        let (argv, envp) = (terminated(&argv), terminated(&env));

        let mut attr = Attr::new()?;
        let mut actions = Actions::new()?;
        let null = c"/dev/null".as_ptr();
        let mut pid = 0;
        unsafe {
            let files = &mut actions.0;
            check(libc::posix_spawn_file_actions_addopen(
                files,
                0,
                null,
                libc::O_RDONLY,
                0,
            ))?;
            check(libc::posix_spawn_file_actions_addopen(
                files,
                1,
                null,
                libc::O_WRONLY,
                0,
            ))?;
            check(match stderr {
                Some(log) => libc::posix_spawn_file_actions_adddup2(files, log.as_raw_fd(), 2),
                None => libc::posix_spawn_file_actions_addopen(files, 2, null, libc::O_WRONLY, 0),
            })?;
            // Rust ignores SIGPIPE and Command gives it back to the child. Nothing
            // but the three descriptors above is inherited.
            let mut sigpipe = 0;
            libc::sigemptyset(&mut sigpipe);
            libc::sigaddset(&mut sigpipe, libc::SIGPIPE);
            check(libc::posix_spawnattr_setsigdefault(&mut attr.0, &sigpipe))?;
            check(libc::posix_spawnattr_setflags(
                &mut attr.0,
                (libc::POSIX_SPAWN_SETSIGDEF | libc::POSIX_SPAWN_CLOEXEC_DEFAULT) as libc::c_short,
            ))?;
            // Private, so looked up rather than linked: where it is missing the
            // browser still opens, answering as Sniper.
            let symbol = libc::dlsym(
                libc::RTLD_DEFAULT,
                c"responsibility_spawnattrs_setdisclaim".as_ptr(),
            );
            if !symbol.is_null() {
                let disclaim: unsafe extern "C" fn(*mut libc::posix_spawnattr_t, c_int) -> c_int =
                    std::mem::transmute(symbol);
                let _ = disclaim(&mut attr.0, 1);
            }
            check(libc::posix_spawnp(
                &mut pid,
                program.as_ptr(),
                &actions.0,
                &attr.0,
                argv.as_ptr(),
                envp.as_ptr(),
            ))?;
        }
        Ok(Child { pid })
    }

    /// The NULL-terminated array exec takes; `strings` must outlive it.
    fn terminated(strings: &[CString]) -> Vec<*mut c_char> {
        strings
            .iter()
            .map(|string| string.as_ptr().cast_mut())
            .chain(iter::once(ptr::null_mut()))
            .collect()
    }

    fn check(code: c_int) -> io::Result<()> {
        match code {
            0 => Ok(()),
            code => Err(io::Error::from_raw_os_error(code)),
        }
    }

    struct Attr(libc::posix_spawnattr_t);

    impl Attr {
        fn new() -> io::Result<Self> {
            let mut attr = ptr::null_mut();
            check(unsafe { libc::posix_spawnattr_init(&mut attr) })?;
            Ok(Self(attr))
        }
    }

    impl Drop for Attr {
        fn drop(&mut self) {
            unsafe { libc::posix_spawnattr_destroy(&mut self.0) };
        }
    }

    struct Actions(libc::posix_spawn_file_actions_t);

    impl Actions {
        fn new() -> io::Result<Self> {
            let mut actions = ptr::null_mut();
            check(unsafe { libc::posix_spawn_file_actions_init(&mut actions) })?;
            Ok(Self(actions))
        }
    }

    impl Drop for Actions {
        fn drop(&mut self) {
            unsafe { libc::posix_spawn_file_actions_destroy(&mut self.0) };
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Makes the next `watch_browser` on this thread fail, as it does when no
    /// thread can be started for the watcher.
    static WATCHER_CANNOT_START: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Waits on the process so it is reaped, then forgets it: clears the registry and
/// owner record under the same lock a launch takes, and deletes a throwaway profile.
fn watch_browser(
    mut child: BrowserChild,
    profile: &Path,
    pid: u32,
    exe: &Path,
    fresh: bool,
    exited: mpsc::Sender<Exit>,
) -> io::Result<()> {
    #[cfg(test)]
    if WATCHER_CANNOT_START.take() {
        return Err(io::Error::other("no thread for the watcher"));
    }
    let profile = profile.to_path_buf();
    let exe = exe.to_path_buf();
    let started = std::time::Instant::now();
    std::thread::Builder::new()
        .name("sniper-browser-wait".to_string())
        .spawn(move || {
            let (status, success) = match child.wait() {
                Ok(status) => (status.to_string(), status.success()),
                Err(error) => (format!("wait failed: {error}"), false),
            };
            // Read before the profile, and the log in it, can be deleted below.
            let _ = exited.send(Exit {
                status,
                success,
                output: read_log_tail(&profile),
            });
            // A handover is a clean exit after a while. A browser that failed, or
            // that never got going, has no successor to wait for.
            if fresh {
                // A throwaway profile is deleted below, and that must not happen
                // under a browser that is still using it.
                if cfg!(unix) && success && started.elapsed() >= HANDOVER_MIN_LIFETIME {
                    wait_out_successor(&profile, &exe, HANDOVER_WAIT);
                }
                {
                    let mut live = live_profiles()
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if live.get(&profile).is_some_and(|owner| owner.pid == pid) {
                        live.remove(&profile);
                        let _ = fs::remove_file(profile.join(OWNER_FILE));
                        forget_driver_ports(&profile);
                    }
                }
                // A throwaway profile holds whatever the session logged into;
                // leaving it behind would make "fresh" mean "unlisted".
                remove_profile_with_retry(&profile);
            } else {
                // Release `live` immediately so a prompt relaunch does not treat
                // the exited pid as still running, while checking whether a
                // self-relaunched successor took over the persistent profile.
                let removed = {
                    let mut live = live_profiles()
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if live.get(&profile).is_some_and(|owner| owner.pid == pid) {
                        live.remove(&profile)
                    } else {
                        None
                    }
                };
                if let Some(mut owner) = removed {
                    let successor =
                        if cfg!(unix) && success && started.elapsed() >= HANDOVER_MIN_LIFETIME {
                            wait_for_successor_pid(&profile, &exe, HANDOVER_WAIT)
                        } else {
                            None
                        };
                    let live = live_profiles()
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if !live.contains_key(&profile) {
                        if let Some(successor_pid) = successor {
                            owner.pid = successor_pid;
                            owner.started = None;
                            let _ = write_owner(&profile, &owner);
                        } else if read_owner(&profile).is_none_or(|on_disk| on_disk.pid == pid) {
                            let _ = fs::remove_file(profile.join(OWNER_FILE));
                            forget_driver_ports(&profile);
                        }
                    }
                }
            }
        })
        .map(|_| ())
}

fn read_log_tail(profile: &Path) -> String {
    let Ok(mut file) = fs::File::open(profile.join(LAUNCH_LOG)) else {
        return String::new();
    };
    let length = file.metadata().map(|meta| meta.len()).unwrap_or(0);
    if file
        .seek(SeekFrom::Start(length.saturating_sub(LAUNCH_LOG_TAIL)))
        .is_err()
    {
        return String::new();
    }
    let mut bytes = Vec::new();
    let _ = file.take(LAUNCH_LOG_TAIL).read_to_end(&mut bytes);
    String::from_utf8_lossy(&bytes)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// A browser's helper processes can still hold files for a moment after the main
/// process is gone, and Windows will not delete an open file, so one attempt is
/// not enough.
fn remove_profile_with_retry(profile: &Path) {
    for attempt in 1..=PROFILE_REMOVE_ATTEMPTS {
        match fs::remove_dir_all(profile) {
            Ok(()) => return,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return,
            Err(error) if attempt == PROFILE_REMOVE_ATTEMPTS => {
                warn!(%error, profile = %profile.display(), "could not remove the throwaway browser profile");
            }
            Err(_) => std::thread::sleep(PROFILE_REMOVE_RETRY),
        }
    }
}

/// Detached handoffs: the process exits as soon as the running browser takes the
/// request, and something has to collect it.
fn reap_in_background(mut child: BrowserChild, slot: HandoffSlot) {
    let _ = std::thread::Builder::new()
        .name("sniper-browser-reap".to_string())
        .spawn(move || {
            let _slot = slot;
            let _ = child.wait();
        });
}

/// One of the few windows that may be opening in a profile's running browser.
struct HandoffSlot(PathBuf);

fn handoffs() -> &'static Mutex<HashMap<PathBuf, usize>> {
    static HANDOFFS: OnceLock<Mutex<HashMap<PathBuf, usize>>> = OnceLock::new();
    HANDOFFS.get_or_init(Default::default)
}

impl HandoffSlot {
    fn take(profile: &Path) -> Option<Self> {
        let mut open = handoffs()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let count = open.entry(profile.to_path_buf()).or_insert(0);
        if *count >= MAX_HANDOFFS_PER_PROFILE {
            return None;
        }
        *count += 1;
        Some(Self(profile.to_path_buf()))
    }
}

impl Drop for HandoffSlot {
    fn drop(&mut self) {
        let mut open = handoffs()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(count) = open.get_mut(&self.0) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                open.remove(&self.0);
            }
        }
    }
}

/// Written to a temporary name and renamed, so a reader sees the old record or the
/// new one and never a half-written file that would parse as "no browser".
fn write_owner(profile: &Path, owner: &Owner) -> io::Result<()> {
    let json = serde_json::to_vec(owner).map_err(io::Error::other)?;
    let temporary = profile.join(format!("{OWNER_FILE}.tmp"));
    fs::write(&temporary, json)?;
    crate::platform::rename(&temporary, profile.join(OWNER_FILE))
}

fn read_owner(profile: &Path) -> Option<Owner> {
    serde_json::from_slice(&fs::read(profile.join(OWNER_FILE)).ok()?).ok()
}

/// The browser running on a profile, whether this process started it or an earlier
/// Sniper did. The record alone is not trusted: the pid must still be running that
/// same executable, because a recycled pid would otherwise refuse the profile for
/// good on the strength of a process that is not a browser. When no record names a
/// live browser, the profile's own lock is asked: a browser that relaunched itself
/// is running under a pid nobody wrote down.
fn current_owner(
    profile: &Path,
    live: &HashMap<PathBuf, Owner>,
    exe: &Path,
    driver: Driver,
) -> Option<Owner> {
    if let Some(owner) = live.get(profile) {
        return Some(owner.clone());
    }
    if let Some(owner) = read_owner(profile) {
        if process_runs_as(owner.pid, &owner.exe) {
            return Some(owner);
        }
        let _ = fs::remove_file(profile.join(OWNER_FILE));
    }
    adopt_holder(profile, exe, driver)
}

/// Whether a browser runs on the profile that a launch here would use.
#[derive(Debug)]
pub enum Running {
    No,
    Here(Control),
    /// It was opened for a person alone, or for another proxy.
    OutOfReach,
}

/// Looks for that browser and the way to drive it, and starts nothing.
pub async fn running(ctx: &LaunchContext<'_>, kind: BrowserKind) -> Running {
    let (profile, driver) = (ctx.profile(kind), kind.driver());
    let written = profile.join(driver.port_file());
    let server_name = driver.server_name(ctx.proxy_addr.port(), &profile);
    let owner = tokio::task::spawn_blocking(move || {
        // Held over what follows, as a launch does: a record that is found dead is
        // removed, and that one must not be the launch's new one.
        let live = live_profiles()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let exe = find_executable(kind).unwrap_or_default();
        current_owner(&profile, &live, &exe, driver)
    });
    let Ok(Some(owner)) = owner.await else {
        return Running::No;
    };
    if owner.proxy != proxy_arg(ctx.proxy_addr) {
        return Running::OutOfReach;
    }
    let mut port = None;
    if owner.devtools_port {
        let text = tokio::fs::read_to_string(written).await.unwrap_or_default();
        port = driver.parse_port(&text);
    }
    if let Some(port) = port {
        // What a browser that has ended wrote stays there.
        let answers = tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port));
        if !matches!(
            tokio::time::timeout(DEVTOOLS_POLL * 10, answers).await,
            Ok(Ok(_))
        ) {
            return Running::OutOfReach;
        }
    }
    match driver.control(port, server_name.as_deref()) {
        Some(control) => Running::Here(control),
        None => Running::OutOfReach,
    }
}

/// The browser for an agent that is driven from here (`drive`): the one it has
/// used, else what opens by default. With it the default, where that one
/// cannot be driven so.
pub fn drivable(
    ctx: &LaunchContext<'_>,
    used: Option<BrowserKind>,
) -> Option<(BrowserKind, Option<BrowserKind>)> {
    choose_drivable(used, ctx.preferred, |kind| {
        let installed = find_executable(kind).is_some()
            // One that runs is there, wherever it was installed.
            || read_owner(&ctx.profile(kind)).is_some();
        installed && kind.driver().first_run_done()
    })
}

fn choose_drivable(
    used: Option<BrowserKind>,
    preferred: Option<BrowserKind>,
    usable: impl Fn(BrowserKind) -> bool,
) -> Option<(BrowserKind, Option<BrowserKind>)> {
    let can =
        |kind: &BrowserKind| matches!(kind.driver(), Driver::Cdp | Driver::EgoCli) && usable(*kind);
    if let Some(used) = used.filter(can) {
        return Some((used, None));
    }
    let default = preferred.or_else(|| BrowserKind::ALL.into_iter().find(|kind| usable(*kind)));
    let kind = default
        .filter(can)
        .or_else(|| BrowserKind::ALL.into_iter().find(can))?;
    Some((kind, default.filter(|default| *default != kind)))
}

/// The pid Chromium recorded as holding a profile. Its lock is a symlink whose
/// target is `<host>-<pid>`; the host can contain dashes itself, so the pid is what
/// follows the last one. macOS and Linux only: Windows keeps its lock elsewhere and
/// nothing is found there.
#[cfg(unix)]
fn singleton_lock_pid(profile: &Path) -> Option<u32> {
    let target = fs::read_link(profile.join("SingletonLock")).ok()?;
    target.to_str()?.rsplit('-').next()?.parse().ok()
}

#[cfg(not(unix))]
fn singleton_lock_pid(_profile: &Path) -> Option<u32> {
    None
}

/// The live browser holding the profile. The lock alone could name a recycled pid
/// after a crash, so the process must also be the executable expected.
fn lock_holder(profile: &Path, exe: &Path) -> Option<u32> {
    singleton_lock_pid(profile).filter(|pid| process_runs_as(*pid, exe))
}

/// A browser that holds the profile although no record names it: one a Sniper
/// started and lost track of when the browser relaunched itself, or that a crashed
/// Sniper never finished recording. Its wiring is read from its command line, not
/// assumed, because Chromium ignores the switches of a second launch and a window
/// opened in a browser pointed at another proxy would capture nothing.
fn adopt_holder(profile: &Path, exe: &Path, driver: Driver) -> Option<Owner> {
    let pid = lock_holder(profile, exe)?;
    let args = process_args(pid)?;
    // A stale lock can name a pid that has since been given to the same browser
    // running some other profile (the everyday one). The executable matches, so the
    // command line is what says whose it is.
    if !args.contains(&format!("--user-data-dir={}", profile.display())) {
        return None;
    }
    let owner = Owner {
        pid,
        exe: exe.to_path_buf(),
        proxy: switch_value(&args, "--proxy-server")
            .unwrap_or_default()
            .to_string(),
        devtools_port: driver.has_port(&args),
        started: None,
    };
    // Recorded, so a restart of Sniper finds it without asking the process again.
    let _ = write_owner(profile, &owner);
    Some(owner)
}

fn switch_value<'a>(args: &'a str, switch: &str) -> Option<&'a str> {
    let prefix = format!("{switch}=");
    args.split(prefix.as_str())
        .nth(1)?
        .split_whitespace()
        .next()
}

/// A process's command line as one string. Only read here to find which proxy a
/// running browser was started for; it is not logged or returned to a caller.
#[cfg(unix)]
fn process_args(pid: u32) -> Option<String> {
    let output = Command::new("ps")
        .args(["-ww", "-o", "args=", "-p", &pid.to_string()])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

#[cfg(not(unix))]
fn process_args(_pid: u32) -> Option<String> {
    None
}

/// Waits briefly for a self-relaunched browser to take the profile's lock,
/// returning its pid if one appears before `appear_within`, or a while later if a
/// process already names the profile by then.
fn wait_for_successor_pid(profile: &Path, exe: &Path, appear_within: Duration) -> Option<u32> {
    let mut deadline = std::time::Instant::now() + appear_within;
    let mut starting = false;
    loop {
        if let Some(holder) = lock_holder(profile, exe) {
            return Some(holder);
        }
        if std::time::Instant::now() >= deadline {
            if starting || !named_by_a_process(profile) {
                return None;
            }
            starting = true;
            deadline += HANDOVER_SLOW_START;
        }
        std::thread::sleep(HANDOVER_POLL);
    }
}

/// Whether a process names the profile on its command line, as a browser does
/// before it takes the lock, and as Chromium's helper that starts it again does.
fn named_by_a_process(profile: &Path) -> bool {
    Command::new("ps")
        .args(["-A", "-ww", "-o", "args="])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .is_ok_and(|output| {
            String::from_utf8_lossy(&output.stdout)
                .contains(&format!("--user-data-dir={}", profile.display()))
        })
}

/// Blocks until no browser holds the profile. A browser that relaunches itself
/// ends the process we waited on, and its successor takes the lock a moment later.
/// That one can relaunch itself too, so an empty lock is the end only when nobody
/// takes it again.
fn wait_out_successor(profile: &Path, exe: &Path, appear_within: Duration) {
    while wait_for_successor_pid(profile, exe, appear_within).is_some() {
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// Throwaway profiles are deleted by a thread inside this process, which dies with
/// it. Anything left by a crash or a quit is removed here on the next launch, unless
/// its browser is still running or it is too new to be sure it is abandoned.
fn sweep_stale_fresh_profiles(root: &Path) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let live: Vec<PathBuf> = live_profiles()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .keys()
        .cloned()
        .collect();
    for entry in entries.flatten() {
        let path = entry.path();
        let is_fresh_dir = entry.file_name().to_string_lossy().starts_with("fresh-")
            && entry.file_type().is_ok_and(|kind| kind.is_dir());
        if !is_fresh_dir || live.contains(&path) {
            continue;
        }
        let recent = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age < FRESH_PROFILE_GRACE);
        if !recent && !profile_is_held(&path) {
            remove_profile_with_retry(&path);
        }
    }
}

/// Whether a browser still runs on the profile, started by this Sniper or by
/// an earlier one.
fn profile_is_held(profile: &Path) -> bool {
    let live = live_profiles()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains_key(profile);
    // The record names the process Sniper started, which a browser that
    // relaunched itself has left behind; its lock names the one that carries on.
    live || read_owner(profile).is_some_and(|owner| {
        process_runs_as(owner.pid, &owner.exe) || lock_holder(profile, &owner.exe).is_some()
    })
        // The record itself goes when the process Sniper started ends, so
        // after a relaunch only the lock is left. With no executable to check
        // its pid against, the process must be running on this profile.
        || singleton_lock_pid(profile)
            .and_then(process_args)
            .is_some_and(|args| args.contains(&format!("--user-data-dir={}", profile.display())))
}

/// Removes the profiles in one session's directory, and the directory once it
/// is empty. A profile a browser still holds is left for a later call: its
/// files are in use, and removing them would break the browser.
fn remove_idle_session_profiles(dir: &Path) {
    // A link with a session's name leads somewhere that is not Sniper's.
    if !fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir()) {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for profile in entries.flatten().map(|entry| entry.path()) {
        if !profile_is_held(&profile) {
            remove_profile_with_retry(&profile);
        }
    }
    // Fails while a profile is left in it, which is what keeps that one.
    let _ = fs::remove_dir(dir);
}

/// Removes a deleted session's browser profiles. They hold the logged-in
/// sessions of whoever used them, and nothing would open them again.
pub fn remove_session_profiles(data_dir: &Path, session: Uuid) {
    remove_idle_session_profiles(&session_profiles_dir(
        &data_dir.join("browser-profiles"),
        session,
    ));
}

/// Removes the browser profiles of sessions that are gone: what
/// `remove_session_profiles` left because a browser still held it, and what a
/// session deleted while Sniper was not running left behind. Run at start-up
/// and before each launch.
pub fn sweep_session_profiles(data_dir: &Path, exists: impl Fn(Uuid) -> bool) {
    let Ok(entries) = fs::read_dir(data_dir.join("browser-profiles")) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let session = name
            .to_string_lossy()
            .strip_prefix("session-")
            .and_then(|id| Uuid::parse_str(id).ok());
        if session.is_some_and(|session| !exists(session)) {
            remove_idle_session_profiles(&entry.path());
        }
    }
}

enum PortWait {
    Port(u16),
    BrowserExited(Exit),
    TimedOut,
}

// `&mut` rather than `&`: a std Receiver is not Sync, and a shared reference held
// across an await would make the whole request handler not Send.
async fn read_port(
    driver: Driver,
    profile: &Path,
    wait: Duration,
    mut exited: Option<&mut mpsc::Receiver<Exit>>,
) -> PortWait {
    let file = profile.join(driver.port_file());
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        // A file caught half written does not parse, and the next poll reads it whole.
        if let Ok(text) = tokio::fs::read_to_string(&file).await {
            if let Some(port) = driver.parse_port(&text) {
                if !driver.port_opens_late()
                    || tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port))
                        .await
                        .is_ok()
                {
                    return PortWait::Port(port);
                }
            }
        }
        // Waiting out the full limit on a browser that is already gone only delays
        // the answer to "why".
        if let Some(exit) = exited.as_mut().and_then(|channel| channel.try_recv().ok()) {
            return PortWait::BrowserExited(exit);
        }
        if tokio::time::Instant::now() >= deadline {
            return PortWait::TimedOut;
        }
        tokio::time::sleep(DEVTOOLS_POLL).await;
    }
}

#[cfg(target_os = "macos")]
fn process_exe(pid: u32) -> Option<PathBuf> {
    const PROC_PIDPATHINFO_MAXSIZE: usize = 4096;
    let mut buffer = vec![0_u8; PROC_PIDPATHINFO_MAXSIZE];
    // SAFETY: the buffer outlives the call and its length is passed alongside it.
    let length = unsafe {
        libc::proc_pidpath(
            pid as libc::c_int,
            buffer.as_mut_ptr().cast::<libc::c_void>(),
            buffer.len() as u32,
        )
    };
    (length > 0)
        .then(|| PathBuf::from(String::from_utf8_lossy(&buffer[..length as usize]).into_owned()))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn process_exe(pid: u32) -> Option<PathBuf> {
    fs::read_link(format!("/proc/{pid}/exe")).ok()
}

#[cfg(windows)]
fn process_exe(pid: u32) -> Option<PathBuf> {
    crate::platform::running_process_path(pid)
}

#[cfg(not(any(unix, windows)))]
fn process_exe(_pid: u32) -> Option<PathBuf> {
    None
}

fn process_runs_as(pid: u32, expected: &Path) -> bool {
    if pid == 0 {
        return false;
    }
    let Some(actual) = process_exe(pid) else {
        return false;
    };
    let resolved = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    resolved(&actual) == resolved(expected)
}

/// Profiles with a live browser started by this process.
fn live_profiles() -> &'static Mutex<HashMap<PathBuf, Owner>> {
    static LIVE: OnceLock<Mutex<HashMap<PathBuf, Owner>>> = OnceLock::new();
    LIVE.get_or_init(Default::default)
}

/// Every browser profile Sniper keeps: the shared ones, and each session's,
/// which are one level down in the session's own directory.
fn profile_dirs(data_dir: &Path) -> Vec<PathBuf> {
    let Ok(profiles) = fs::read_dir(data_dir.join("browser-profiles")) else {
        return Vec::new();
    };
    profiles
        .flatten()
        .flat_map(|entry| {
            let path = entry.path();
            if entry.file_name().to_string_lossy().starts_with("session-") {
                fs::read_dir(&path)
                    .map(|inner| inner.flatten().map(|entry| entry.path()).collect())
                    .unwrap_or_default()
            } else {
                vec![path]
            }
        })
        .collect()
}

/// A browser Sniper opened that still runs: started by this Sniper or by an
/// earlier one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveBrowser {
    /// The proxy port it sends to. A browser is wired to one proxy for its
    /// life, so the port says whose traffic it is: the main listener's, or a
    /// session's own. The profile's place does not, because a throwaway
    /// profile is at the top level whichever proxy it was opened for.
    pub proxy_port: u16,
    /// The theme colour its window wears, if it wears one.
    pub color: Option<u32>,
}

pub fn live_browsers(data_dir: &Path) -> Vec<LiveBrowser> {
    let live = live_profiles()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    live_browsers_in(data_dir, &live)
}

/// `live` is what `live_profiles` holds, for a caller that holds its lock.
fn live_browsers_in(data_dir: &Path, live: &HashMap<PathBuf, Owner>) -> Vec<LiveBrowser> {
    profile_dirs(data_dir)
        .into_iter()
        .filter_map(|profile| {
            let proxy = match live.get(&profile) {
                Some(owner) => owner.proxy.clone(),
                None => {
                    let owner = read_owner(&profile)?;
                    // The record names the process Sniper started, which a
                    // browser that relaunched itself has left behind; its
                    // lock names the one that carries on.
                    (process_runs_as(owner.pid, &owner.exe)
                        || lock_holder(&profile, &owner.exe).is_some())
                    .then_some(owner.proxy)?
                }
            };
            Some(LiveBrowser {
                proxy_port: proxy.rsplit(':').next()?.parse().ok()?,
                color: worn_color(&profile),
            })
        })
        .collect()
}

/// Writes the record of a browser on a shared profile that sends to `proxy`
/// and wears `color`, with the test process standing in for the browser.
#[cfg(test)]
pub(crate) fn stand_in_for_a_running_browser(data_dir: &Path, proxy: &str, color: Option<u32>) {
    let profile = data_dir.join("browser-profiles").join("example");
    fs::create_dir_all(&profile).unwrap();
    match color {
        Some(color) => paint_profile(&profile, color).unwrap(),
        None => {
            let _ = fs::remove_file(profile.join("Default").join("Preferences"));
        }
    }
    write_owner(
        &profile,
        &Owner {
            pid: std::process::id(),
            exe: std::env::current_exe().unwrap(),
            proxy: proxy.to_string(),
            devtools_port: false,
            started: None,
        },
    )
    .unwrap();
}

/// The loopback ports a browser Sniper opened is driven through, by profile: its
/// DevTools or MCP port, and the daemon its driver calls. Each hands over the
/// browser's logged-in sessions, so while the browser runs the proxy refuses them
/// to a client on another machine. A launch refuses to open one while the proxy
/// listens beyond loopback, but the proxy can be moved there afterwards.
fn driver_ports_by_profile() -> &'static Mutex<HashMap<PathBuf, Vec<u16>>> {
    static PORTS: OnceLock<Mutex<HashMap<PathBuf, Vec<u16>>>> = OnceLock::new();
    PORTS.get_or_init(Default::default)
}

/// The driver ports the browser on this profile wrote down. It picks a new one at
/// each start, and it can start itself again.
fn written_driver_ports(profile: &Path) -> impl Iterator<Item = u16> + '_ {
    [Driver::Cdp, Driver::BrowserosMcp]
        .into_iter()
        .filter_map(|driver| {
            let text = fs::read_to_string(profile.join(driver.port_file())).ok()?;
            driver.parse_port(&text)
        })
}

pub fn driver_ports() -> Vec<u16> {
    let mut ports: Vec<u16> = driver_ports_by_profile()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .iter()
        .flat_map(|(profile, ports)| ports.iter().copied().chain(written_driver_ports(profile)))
        .collect();
    ports.sort_unstable();
    ports.dedup();
    ports
}

pub(crate) fn remember_driver_ports(profile: &Path, ports: Vec<u16>) {
    driver_ports_by_profile()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(profile.to_path_buf(), ports);
}

fn merge_driver_ports(profile: &Path, ports: Vec<u16>) {
    let mut map = driver_ports_by_profile()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let entry = map.entry(profile.to_path_buf()).or_default();
    for port in ports {
        if !entry.contains(&port) {
            entry.push(port);
        }
    }
}

pub(crate) fn forget_driver_ports(profile: &Path) {
    driver_ports_by_profile()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(profile);
}

/// The port of the service a browser calls for itself, as its command line names
/// it: `build_args` puts it in the bypass list.
fn bypassed_own_port(args: &str) -> Option<u16> {
    switch_value(args, "--proxy-bypass-list")?
        .split(';')
        .find_map(|rule| rule.strip_prefix("127.0.0.1:")?.parse().ok())
}

/// Guards again the ports of browsers an earlier Sniper opened that still run. The
/// list lives in memory and is filled at launch, so without this a restart leaves
/// a running browser's DevTools port open to a client on another machine.
// ponytail: an entry found here stays until Sniper stops, even after that browser
// quits; nothing watches a process this Sniper did not start.
pub fn recover_driver_ports(data_dir: &Path) {
    for profile in profile_dirs(data_dir) {
        let Some(owner) = read_owner(&profile) else {
            continue;
        };
        let pid = if process_runs_as(owner.pid, &owner.exe) {
            owner.pid
        } else if let Some(holder) = lock_holder(&profile, &owner.exe) {
            // It relaunched itself, and the record names the process that left.
            holder
        } else {
            continue;
        };
        let mut ports = Vec::new();
        // Only a browser started with the port: a later one can sit on the file an
        // older run left in the profile.
        if owner.devtools_port {
            ports.extend(written_driver_ports(&profile));
        }
        ports.extend(process_args(pid).as_deref().and_then(bypassed_own_port));
        if !ports.is_empty() {
            remember_driver_ports(&profile, ports);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Child;

    // A browser that starts itself again keeps `--remote-debugging-port=0`, and
    // the system picks it another port.
    #[test]
    fn the_port_a_browser_picks_when_it_relaunches_is_guarded_too() {
        let profile = std::env::temp_dir().join(format!("sniper-relaunch-port-{}", Uuid::new_v4()));
        fs::create_dir_all(&profile).unwrap();
        fs::write(profile.join("DevToolsActivePort"), "45161\n/devtools/x").unwrap();
        remember_driver_ports(&profile, vec![45161]);
        assert!(driver_ports().contains(&45161));

        fs::write(profile.join("DevToolsActivePort"), "45162\n/devtools/y").unwrap();
        let ports = driver_ports();
        assert!(ports.contains(&45162), "{ports:?}");

        forget_driver_ports(&profile);
        let ports = driver_ports();
        assert!(
            !ports.contains(&45161) && !ports.contains(&45162),
            "{ports:?}"
        );
        let _ = fs::remove_dir_all(&profile);
    }

    #[test]
    fn a_browser_an_earlier_sniper_opened_has_its_ports_guarded_again() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-recover-ports-{}", Uuid::new_v4()));
        let root = data_dir.join("browser-profiles");
        let (running, gone, unasked) = (root.join("example"), root.join("gone"), root.join("old"));
        for profile in [&running, &gone, &unasked] {
            fs::create_dir_all(profile).unwrap();
        }
        // This test process stands in for a browser that is still running.
        let me = Owner {
            pid: std::process::id(),
            exe: std::env::current_exe().unwrap(),
            proxy: "127.0.0.1:8080".to_string(),
            devtools_port: true,
            started: None,
        };
        write_owner(&running, &me).unwrap();
        fs::write(
            running.join("DevToolsActivePort"),
            "45131\n/devtools/browser/example",
        )
        .unwrap();
        // A record whose process has gone guards nothing.
        write_owner(
            &gone,
            &Owner {
                pid: 0,
                ..me.clone()
            },
        )
        .unwrap();
        fs::write(gone.join("DevToolsActivePort"), "45132\n").unwrap();
        // A browser opened without the port can sit on a file an older run left.
        write_owner(
            &unasked,
            &Owner {
                devtools_port: false,
                ..me.clone()
            },
        )
        .unwrap();
        fs::write(unasked.join("DevToolsActivePort"), "45133\n").unwrap();

        recover_driver_ports(&data_dir);

        let ports = driver_ports();
        assert!(ports.contains(&45131));
        assert!(!ports.contains(&45132));
        assert!(!ports.contains(&45133));
        forget_driver_ports(&running);
        let _ = fs::remove_dir_all(data_dir);
    }

    // The session list marks the sessions a browser sends to. A browser is wired
    // to one proxy for its life, so the port of its proxy says which session.
    #[test]
    fn the_proxy_ports_of_the_browsers_that_still_run_are_listed() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-live-browsers-{}", Uuid::new_v4()));
        let root = data_dir.join("browser-profiles");
        let shared = root.join("example");
        let of_session = session_profiles_dir(&root, Uuid::new_v4()).join("example");
        // A throwaway profile is at the top level whichever proxy it was opened for.
        let throwaway = root.join(format!("fresh-{}", Uuid::new_v4()));
        let gone = root.join("gone");
        let started_here = root.join("started-here");
        for profile in [&shared, &of_session, &throwaway, &gone, &started_here] {
            fs::create_dir_all(profile).unwrap();
        }
        // This test process stands in for a browser that is still running.
        let me = Owner {
            pid: std::process::id(),
            exe: std::env::current_exe().unwrap(),
            proxy: "127.0.0.1:8080".to_string(),
            devtools_port: false,
            started: None,
        };
        let with_proxy = |proxy: &str| Owner {
            proxy: proxy.to_string(),
            ..me.clone()
        };
        write_owner(&shared, &me).unwrap();
        write_owner(&of_session, &with_proxy("127.0.0.1:18081")).unwrap();
        write_owner(&throwaway, &with_proxy("[::1]:18082")).unwrap();
        // A record whose process has gone is no browser.
        write_owner(
            &gone,
            &Owner {
                pid: 0,
                ..with_proxy("127.0.0.1:18083")
            },
        )
        .unwrap();
        // One this Sniper started is known before its record is read.
        live_profiles()
            .lock()
            .unwrap()
            .insert(started_here.clone(), with_proxy("127.0.0.1:18084"));

        // The colour a window wears is the one its profile says.
        paint_profile(&shared, TEAL).unwrap();
        paint_profile(&gone, PINK).unwrap();

        let mut browsers = live_browsers(&data_dir);
        browsers.sort_unstable_by_key(|browser| browser.proxy_port);
        live_profiles().lock().unwrap().remove(&started_here);

        let ports: Vec<u16> = browsers.iter().map(|browser| browser.proxy_port).collect();
        assert_eq!(ports, [8080, 18081, 18082, 18084]);
        assert_eq!(browsers[0].color, Some(TEAL));
        assert!(browsers[1..].iter().all(|browser| browser.color.is_none()));
        assert!(live_browsers(&data_dir.join("nothing-here")).is_empty());
        let _ = fs::remove_dir_all(data_dir);
    }

    // A session's browser keeps its profile one level down. Read only at the top
    // level, a restart would leave its DevTools port open to another machine.
    #[test]
    fn a_running_browser_on_a_session_profile_has_its_port_guarded_again() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-recover-session-ports-{}", Uuid::new_v4()));
        let profile = session_profiles_dir(&data_dir.join("browser-profiles"), Uuid::new_v4())
            .join("example");
        fs::create_dir_all(&profile).unwrap();
        write_owner(
            &profile,
            &Owner {
                pid: std::process::id(),
                exe: std::env::current_exe().unwrap(),
                proxy: "127.0.0.1:18081".to_string(),
                devtools_port: true,
                started: None,
            },
        )
        .unwrap();
        fs::write(profile.join("DevToolsActivePort"), "45141\n/devtools/x").unwrap();

        recover_driver_ports(&data_dir);

        assert!(driver_ports().contains(&45141));
        forget_driver_ports(&profile);
        let _ = fs::remove_dir_all(data_dir);
    }

    // Profiles hold logged-in cookies, so those of a deleted session go with it.
    // One a browser still holds is left alone until that browser has quit.
    #[test]
    fn the_profiles_of_a_session_that_is_gone_are_removed_once_no_browser_holds_them() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-session-profiles-{}", Uuid::new_v4()));
        let root = data_dir.join("browser-profiles");
        let (gone, kept) = (Uuid::new_v4(), Uuid::new_v4());
        let running = Owner {
            pid: std::process::id(),
            exe: std::env::current_exe().unwrap(),
            proxy: "127.0.0.1:18081".to_string(),
            devtools_port: false,
            started: None,
        };
        let idle = session_profiles_dir(&root, gone).join("chrome");
        let held = session_profiles_dir(&root, gone).join("edge");
        let of_kept = session_profiles_dir(&root, kept).join("chrome");
        let shared = root.join("chrome");
        let stranger = root.join("session-not-an-id").join("chrome");
        for profile in [&idle, &held, &of_kept, &shared, &stranger] {
            fs::create_dir_all(profile).unwrap();
            fs::write(profile.join("Cookies"), b"logged in").unwrap();
        }
        write_owner(
            &idle,
            &Owner {
                pid: 0,
                ..running.clone()
            },
        )
        .unwrap();
        write_owner(&held, &running).unwrap();

        sweep_session_profiles(&data_dir, |session| session == kept);

        assert!(!idle.exists());
        assert!(held.exists(), "a browser still runs on it");
        assert!(of_kept.exists(), "its session exists");
        assert!(
            shared.exists() && stranger.exists(),
            "not a session's profile"
        );

        // Its browser has quit: the next sweep takes it, and the directory with it.
        write_owner(
            &held,
            &Owner {
                pid: 0,
                ..running.clone()
            },
        )
        .unwrap();
        sweep_session_profiles(&data_dir, |session| session == kept);
        assert!(!session_profiles_dir(&root, gone).exists());

        // Deleting a session removes its profiles at once, by the same rule.
        write_owner(&of_kept, &running).unwrap();
        remove_session_profiles(&data_dir, kept);
        assert!(of_kept.exists(), "a browser still runs on it");
        write_owner(&of_kept, &Owner { pid: 0, ..running }).unwrap();
        remove_session_profiles(&data_dir, kept);
        assert!(!session_profiles_dir(&root, kept).exists());
        assert!(shared.exists());
        let _ = fs::remove_dir_all(data_dir);
    }

    #[test]
    fn a_browser_s_own_port_is_read_from_its_bypass_list() {
        assert_eq!(
            bypassed_own_port(
                "/Applications/Example.app/Contents/MacOS/Example --user-data-dir=/data/p \
                 --proxy-server=127.0.0.1:8080 \
                 --proxy-bypass-list=<-loopback>;127.0.0.1:21420;localhost:21420 --no-first-run"
            ),
            Some(21420)
        );
        assert_eq!(
            bypassed_own_port("/bin/example --proxy-bypass-list=<-loopback> --no-first-run"),
            None
        );
        assert_eq!(bypassed_own_port("/bin/example"), None);
    }

    #[test]
    fn spki_hash_is_the_sha256_of_the_public_key_info() {
        // Derived from the key pair, not from the certificate, so this does not
        // share a parsing path with the code under test.
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = rcgen::CertificateParams::new(vec!["ca.example".to_string()])
            .unwrap()
            .self_signed(&key)
            .unwrap();
        let expected =
            base64::engine::general_purpose::STANDARD.encode(Sha256::digest(key.public_key_der()));
        assert_eq!(spki_sha256_base64(cert.der().as_ref()).unwrap(), expected);
        assert!(spki_sha256_base64(b"not a certificate").is_err());
    }

    #[test]
    fn launch_args_carry_the_four_switches_and_keep_the_url_last() {
        let args = build_args(
            Path::new("/data/browser-profiles/chrome"),
            "127.0.0.1:8080",
            "HASH=",
            None,
            &[],
            "https://example.com/",
        );
        assert_eq!(args[0], "--user-data-dir=/data/browser-profiles/chrome");
        assert!(args.contains(&"--proxy-server=127.0.0.1:8080".to_string()));
        assert!(args.contains(&"--proxy-bypass-list=<-loopback>".to_string()));
        assert!(args.contains(&"--ignore-certificate-errors-spki-list=HASH=".to_string()));
        assert_eq!(args.last().unwrap(), "https://example.com/");
        assert!(
            !args
                .iter()
                .any(|arg| arg.contains("remote-debugging") || arg.contains("ego-server-name")),
            "the shared switches know nothing about any driver"
        );

        // A driver's switches go in before the URL, which stays last.
        let with_driver = build_args(
            Path::new("/p"),
            "h:1",
            "H=",
            None,
            &["--remote-debugging-port=0".to_string()],
            "about:blank",
        );
        let at = with_driver
            .iter()
            .position(|a| a == "--remote-debugging-port=0")
            .unwrap();
        assert_eq!(at, with_driver.len() - 2);
        assert_eq!(with_driver.last().unwrap(), "about:blank");

        // The later rule wins in Chromium, so the browser's own port must follow the
        // rule that keeps loopback in the proxy, or it would be proxied anyway.
        let aside = build_args(
            Path::new("/p"),
            "h:1",
            "H=",
            Driver::AsideCli.own_port(),
            &[],
            "about:blank",
        );
        assert!(aside.contains(
            &"--proxy-bypass-list=<-loopback>;127.0.0.1:21420;localhost:21420".to_string()
        ));
    }

    // Of two --disable-features Chromium reads the last alone, so one that a driver
    // gives has to be joined with this one.
    #[test]
    fn every_browser_starts_without_its_background_requests() {
        for driver in BrowserKind::ALL.map(BrowserKind::driver) {
            for agent in [false, true] {
                let own = driver.launch_args(agent, Some("sniper-8080"), Some(5000), true);
                let args = build_args(Path::new("/p"), "h:1", "H=", None, &own, "about:blank");
                assert!(args.contains(&"--disable-background-networking".to_string()));
                let features: Vec<_> = args
                    .iter()
                    .filter(|arg| arg.starts_with("--disable-features="))
                    .collect();
                assert_eq!(
                    features,
                    ["--disable-features=AutofillServerCommunication,OptimizationHints"]
                );
                assert!(
                    !args.contains(&"--disable-component-update".to_string()),
                    "a site with DRM needs the Widevine part that comes that way"
                );
            }
        }
    }

    // Everything that differs between ways of driving a browser is in Driver, so
    // that is where it is pinned down.
    #[test]
    fn each_driver_adds_only_its_own_switches() {
        assert!(Driver::Cdp.launch_args(false, None, None, true).is_empty());
        assert_eq!(
            Driver::Cdp.launch_args(true, None, None, true),
            vec!["--remote-debugging-port=0".to_string()]
        );
        for agent in [false, true] {
            assert_eq!(
                Driver::EgoCli.launch_args(agent, Some("sniper-8080"), None, true),
                vec![
                    "--ego-server-name=sniper-8080".to_string(),
                    "--skip-onboarding".to_string()
                ],
                "ego is named whether or not an agent was asked for, so an agent can \
                 never be pointed at the user's own instance by omission"
            );
        }
        assert_eq!(
            Driver::EgoCli.launch_args(true, None, None, true),
            vec!["--skip-onboarding".to_string()],
            "every session's profile is new to ego, which would otherwise start each \
             one on its onboarding"
        );
        assert_eq!(
            Driver::EgoCli.launch_args(true, Some("sniper-8080"), None, false),
            vec!["--ego-server-name=sniper-8080".to_string()],
            "ego's onboarding is what registers `ego-browser`, so it is shown until \
             that command is there"
        );
        assert_eq!(
            Driver::BrowserosMcp.launch_args(true, None, Some(5000), true),
            vec!["--browseros-server-port=5000".to_string()]
        );
        assert_eq!(
            Driver::BrowserosMcp.launch_args(false, None, Some(5000), true),
            vec![
                "--browseros-server-port=5000".to_string(),
                BROWSEROS_SERVER_OFF.to_string()
            ],
            "its server opens ports of its own, so it stays off unless an agent asks"
        );
        let picked = Driver::BrowserosMcp
            .own_port()
            .expect("a free loopback port");
        assert_ne!(picked, 0);
        assert_eq!(Driver::Cdp.own_port(), None);

        assert!(Driver::Cdp.opens_port(true) && !Driver::Cdp.opens_port(false));
        assert!(Driver::BrowserosMcp.opens_port(true) && !Driver::BrowserosMcp.opens_port(false));
        assert!(
            !Driver::EgoCli.opens_port(true),
            "ego has no DevTools port to open"
        );
        assert!(Driver::BrowserosMcp.has_port("neo --user-data-dir=/p"));
        assert!(!Driver::BrowserosMcp.has_port("neo --disable-browseros-server"));
        assert!(Driver::Cdp.has_port("chrome --remote-debugging-port=0"));
        assert!(!Driver::Cdp.has_port("chrome --user-data-dir=/p"));

        let profile = Path::new("/data/a/browser-profiles/ego");
        assert_eq!(Driver::Cdp.server_name(8080, profile), None);
        let name = Driver::EgoCli.server_name(8080, profile).unwrap();
        assert!(
            name.starts_with("sniper-8080-") && name.len() <= 64,
            "{name}"
        );
        assert!(
            name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'),
            "only characters ego accepts in a name: {name}"
        );
    }

    // The proxy port alone is the same for every data directory on default settings.
    // A stale ego left by an earlier run would then answer to a new one's name.
    #[test]
    fn the_ego_name_follows_the_profile_not_just_the_proxy_port() {
        let name = |port, path: &str| Driver::EgoCli.server_name(port, Path::new(path)).unwrap();
        let one = name(8080, "/data/one/browser-profiles/ego");
        assert_eq!(
            one,
            name(8080, "/data/one/browser-profiles/ego"),
            "the same profile keeps its name, so reuse and a restart agree"
        );
        assert_ne!(one, name(8080, "/data/two/browser-profiles/ego"));
        assert_ne!(one, name(8081, "/data/one/browser-profiles/ego"));
        assert_ne!(
            name(8080, "/data/one/browser-profiles/fresh-aaaa"),
            name(8080, "/data/one/browser-profiles/fresh-bbbb"),
            "two throwaway profiles never share a name"
        );
    }

    #[test]
    fn the_browser_names_come_from_one_list() {
        assert_eq!(
            BrowserKind::names(),
            [
                "ego",
                "aside",
                "browseros-neo",
                "chrome",
                "edge",
                "brave",
                "chromium"
            ]
        );
        assert!(BrowserKind::names()
            .into_iter()
            .all(|name| BrowserKind::parse(name).is_some()));
    }

    #[test]
    fn a_missing_browser_says_where_it_does_not_exist_and_how_to_get_it() {
        let ego = not_installed_message(BrowserKind::Ego);
        if cfg!(target_os = "macos") {
            assert!(ego.contains("not installed"), "{ego}");
            assert!(ego.contains("Sniper does not install it"), "{ego}");
        } else {
            assert!(ego.contains("is not available on"), "{ego}");
        }
        assert_eq!(
            not_installed_message(BrowserKind::Edge),
            "edge is not installed. Download it from https://www.microsoft.com/edge/download"
        );
    }

    // This output is read by agents. A hint that is a command to install software
    // reads as one they may run, so the hints point at where to look, and only for
    // what is actually missing.
    #[test]
    fn requirement_hints_appear_only_when_missing_and_are_never_commands() {
        for requirement in driver_requirements(Driver::EgoCli) {
            if requirement.found {
                assert!(requirement.hint.is_none(), "{}", requirement.name);
            } else {
                let hint = requirement
                    .hint
                    .expect("a missing requirement says what to do");
                assert!(
                    !hint.contains("npx") && !hint.contains(" install "),
                    "{hint}"
                );
            }
        }
    }

    #[test]
    fn a_driver_hands_out_control_in_its_own_shape_under_one_contract() {
        let cdp = Driver::Cdp.control(Some(4242), None).unwrap();
        assert_eq!(
            serde_json::to_value(&cdp).unwrap(),
            serde_json::json!({"driver": "cdp", "endpoint": "http://127.0.0.1:4242"})
        );
        assert!(Driver::Cdp.control(None, None).is_none());

        let ego = Driver::EgoCli.control(None, Some("sniper-8080")).unwrap();
        let ego = serde_json::to_value(&ego).unwrap();
        assert_eq!(ego["driver"], "ego-cli");
        assert_eq!(ego["server_name"], "sniper-8080");
        assert!(ego["command"]
            .as_str()
            .unwrap()
            .contains("--ego-server-name=sniper-8080"));
        assert!(Driver::EgoCli.control(None, None).is_none());
    }

    fn installed(kinds: &'static [BrowserKind]) -> impl Fn(BrowserKind) -> Option<PathBuf> {
        move |kind| {
            kinds
                .contains(&kind)
                .then(|| PathBuf::from(format!("/apps/{}", kind.name())))
        }
    }

    #[test]
    fn an_agent_gets_a_browser_that_can_be_driven_from_here() {
        use BrowserKind::*;
        let of = |used, preferred, there: &[BrowserKind]| {
            choose_drivable(used, preferred, |kind| there.contains(&kind))
        };
        assert_eq!(of(None, None, &[Aside, Ego, Chrome]), Some((Ego, None)));
        assert_eq!(of(None, Some(Edge), &[Ego, Edge]), Some((Edge, None)));
        assert_eq!(
            of(Some(Chrome), Some(Edge), &[Chrome, Edge]),
            Some((Chrome, None))
        );
        // One that went away since, and one that only its own command drives.
        assert_eq!(of(Some(Chrome), None, &[Edge]), Some((Edge, None)));
        assert_eq!(
            of(None, Some(Aside), &[Aside, Brave]),
            Some((Brave, Some(Aside)))
        );
        assert_eq!(
            of(None, None, &[BrowserosNeo, Edge]),
            Some((Edge, Some(BrowserosNeo)))
        );
        assert_eq!(of(None, Some(Aside), &[Aside, BrowserosNeo]), None);
    }

    #[tokio::test]
    async fn a_running_browser_is_found_with_the_way_to_drive_it() {
        let data_dir = std::env::temp_dir().join(format!("sniper-running-{}", Uuid::new_v4()));
        let proxy: SocketAddr = "127.0.0.1:28080".parse().unwrap();
        let session = Uuid::new_v4();
        let ctx = LaunchContext::new(&data_dir, proxy, &[]);
        let owned = |profile: &Path, proxy: &str, devtools_port: bool| {
            fs::create_dir_all(profile).unwrap();
            let owner = Owner {
                pid: std::process::id(),
                exe: std::env::current_exe().unwrap(),
                proxy: proxy.to_string(),
                devtools_port,
                started: None,
            };
            write_owner(profile, &owner).unwrap();
        };
        let kind = BrowserKind::Chrome;
        assert!(matches!(running(&ctx, kind).await, Running::No));

        let profile = data_dir.join("browser-profiles").join("chrome");
        owned(&profile, "127.0.0.1:28080", false);
        assert!(matches!(running(&ctx, kind).await, Running::OutOfReach));
        // It says it has a port, and nothing answers there.
        owned(&profile, "127.0.0.1:28080", true);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let written = profile.join("DevToolsActivePort");
        fs::write(
            &written,
            format!("{}\n/devtools/browser/x", free_loopback_port().unwrap()),
        )
        .unwrap();
        assert!(matches!(running(&ctx, kind).await, Running::OutOfReach));
        fs::write(&written, format!("{port}\n/devtools/browser/x")).unwrap();
        let Running::Here(Control::Cdp { endpoint }) = running(&ctx, kind).await else {
            panic!("it runs");
        };
        assert_eq!(endpoint, format!("http://127.0.0.1:{port}"));
        owned(&profile, "127.0.0.1:28081", true);
        assert!(matches!(running(&ctx, kind).await, Running::OutOfReach));

        // A session's own browser is another one. ego is known by its name.
        let own = LaunchContext::new(&data_dir, proxy, &[]).for_session(session, proxy);
        assert!(matches!(running(&own, kind).await, Running::No));
        owned(&own.profile(BrowserKind::Ego), "127.0.0.1:28080", false);
        let Running::Here(Control::EgoCli { server_name, .. }) =
            running(&own, BrowserKind::Ego).await
        else {
            panic!("it runs");
        };
        assert!(server_name.starts_with("sniper-28080-"));
        fs::remove_dir_all(data_dir).unwrap();
    }

    #[test]
    fn the_default_is_the_saved_choice_while_it_is_installed_and_the_first_installed_otherwise() {
        use BrowserKind::*;
        let both = installed(&[Chrome, Ego]);
        assert_eq!(
            resolve_default(None, &both),
            Some(Ego),
            "ego leads the automatic order"
        );
        assert_eq!(
            resolve_default(None, installed(&[Edge, Chrome])),
            Some(Chrome),
            "without ego, Chrome comes before the other Chromium-family browsers"
        );
        assert_eq!(
            resolve_default(None, installed(&[Chrome, Aside])),
            Some(Aside),
            "without ego, Aside comes before Chrome: on Windows it is the agent browser"
        );
        assert_eq!(resolve_default(None, installed(&[Aside, Ego])), Some(Ego));
        assert_eq!(
            resolve_default(Some(Ego), &both),
            Some(Ego),
            "the saved choice wins"
        );
        let only_chrome = installed(&[Chrome]);
        assert_eq!(
            resolve_default(Some(Ego), &only_chrome),
            Some(Chrome),
            "a saved choice that is gone does not block opening something"
        );
        assert_eq!(resolve_default(Some(Ego), installed(&[])), None);
    }

    #[test]
    fn choosing_never_replaces_a_browser_that_was_named_and_says_when_a_default_was_passed_over() {
        use BrowserKind::*;
        let only_chrome = installed(&[Chrome]);

        // Named: used as asked, or refused, whatever the saved choice is.
        let (kind, _, fell_back) = choose(Some(Chrome), Some(Ego), &only_chrome).unwrap();
        assert_eq!((kind, fell_back), (Chrome, None));
        let missing = choose(Some(Ego), Some(Chrome), &only_chrome);
        assert!(
            matches!(missing, Err(LaunchError::NotInstalled(_))),
            "{missing:?}"
        );

        // Not named: the saved choice when installed, no note.
        let both = installed(&[Chrome, Ego]);
        let (kind, _, fell_back) = choose(None, Some(Ego), &both).unwrap();
        assert_eq!((kind, fell_back), (Ego, None));

        // Not named, saved choice gone: opens the first installed and reports what it passed over.
        let (kind, _, fell_back) = choose(None, Some(Ego), &only_chrome).unwrap();
        assert_eq!((kind, fell_back), (Chrome, Some(Ego)));

        // Nothing installed at all.
        let none = choose(None, None, installed(&[]));
        assert!(
            matches!(&none, Err(LaunchError::NotInstalled(message)) if message.contains("looked for")),
            "{none:?}"
        );
    }

    #[test]
    fn the_catalog_marks_the_saved_choice_and_what_opening_would_pick() {
        use BrowserKind::*;
        let find = installed(&[Chrome, Ego]);
        let flags = |preferred| {
            catalog_for("macos", &find, |_| Vec::new(), preferred)
                .into_iter()
                .map(|entry| (entry.browser, entry.preferred, entry.default))
                .collect::<Vec<_>>()
        };
        let none = flags(None);
        assert!(none.contains(&("ego", false, true)), "{none:?}");
        assert!(none.contains(&("chrome", false, false)), "{none:?}");
        assert!(none.iter().all(|(_, preferred, _)| !preferred));

        let chrome = flags(Some(Chrome));
        assert!(chrome.contains(&("chrome", true, true)), "{chrome:?}");
        assert!(chrome.contains(&("ego", false, false)));

        let ego = flags(Some(Ego));
        assert!(ego.contains(&("ego", true, true)), "{ego:?}");
        assert!(ego.contains(&("chrome", false, false)));

        // Listed in the order auto picks: the agent browsers first.
        let order: Vec<_> = none.iter().map(|(name, ..)| *name).collect();
        assert_eq!(
            order,
            [
                "ego",
                "aside",
                "browseros-neo",
                "chrome",
                "edge",
                "brave",
                "chromium"
            ]
        );

        // A saved choice that is gone is still shown as saved, but is not the default.
        let gone = catalog_for("macos", installed(&[Chrome]), |_| Vec::new(), Some(Ego));
        let ego = gone.iter().find(|entry| entry.browser == "ego").unwrap();
        assert!(ego.preferred && !ego.default);
        assert!(
            gone.iter()
                .find(|entry| entry.browser == "chrome")
                .unwrap()
                .default
        );

        // A saved choice for a browser that does not exist on this platform is ignored.
        let windows = catalog_for("windows", installed(&[Chrome]), |_| Vec::new(), Some(Ego));
        assert!(windows.iter().all(|entry| entry.browser != "ego"));
        assert!(
            windows
                .iter()
                .find(|entry| entry.browser == "chrome")
                .unwrap()
                .default
        );

        let json = serde_json::to_value(catalog_for("macos", &find, |_| Vec::new(), None)).unwrap();
        let chrome = json
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["browser"] == "chrome")
            .unwrap();
        assert!(
            chrome.get("default").is_none() && chrome.get("preferred").is_none(),
            "absent, not false"
        );
    }

    #[test]
    fn the_catalog_lists_what_exists_on_this_platform_and_says_what_is_missing() {
        let requirements = |driver: Driver| match driver {
            Driver::Cdp | Driver::AsideCli | Driver::BrowserosMcp => Vec::new(),
            Driver::EgoCli => vec![Requirement {
                name: "ego-browser command",
                found: false,
                hint: Some("registered by ego"),
            }],
        };
        let only_chrome = |kind: BrowserKind| {
            (kind == BrowserKind::Chrome).then(|| PathBuf::from("/Apps/Chrome"))
        };

        let mac = catalog_for("macos", only_chrome, requirements, None);
        let names: Vec<_> = mac.iter().map(|entry| entry.browser).collect();
        assert_eq!(
            names,
            [
                "ego",
                "aside",
                "browseros-neo",
                "chrome",
                "edge",
                "brave",
                "chromium"
            ]
        );
        let chrome = mac.iter().find(|entry| entry.browser == "chrome").unwrap();
        assert!(chrome.installed && chrome.path.as_deref() == Some("/Apps/Chrome"));
        assert_eq!(chrome.driver, Driver::Cdp);
        assert_eq!(chrome.capabilities.ui_actions, "via-client");
        assert!(chrome.requirements.is_empty() && chrome.install_hint.is_none());

        let ego = mac.iter().find(|entry| entry.browser == "ego").unwrap();
        assert!(!ego.installed && ego.path.is_none());
        assert!(ego
            .install_hint
            .unwrap()
            .contains("Sniper does not install it"));
        assert_eq!(ego.capabilities.ui_actions, "built-in");
        assert_eq!(ego.requirements.len(), 1);

        // Not built for Windows, so it is not listed as "not installed" there.
        let windows = catalog_for("windows", only_chrome, requirements, None);
        assert!(windows.iter().all(|entry| entry.browser != "ego"));
        assert_eq!(
            windows
                .iter()
                .map(|entry| entry.browser)
                .collect::<Vec<_>>(),
            [
                "aside",
                "browseros-neo",
                "chrome",
                "edge",
                "brave",
                "chromium"
            ],
            "Aside and BrowserOS neo are built for Windows; ego is not"
        );

        // Where to get a missing browser: its vendor's https page, and only for what is
        // missing. The UI renders it as a link, so it must never be anything else.
        assert_eq!(chrome.install_url, None);
        assert!(mac
            .iter()
            .filter(|entry| !entry.installed)
            .all(|entry| entry
                .install_url
                .is_some_and(|url| url.starts_with("https://"))));
        for kind in BrowserKind::ALL {
            assert!(kind.install_url().starts_with("https://"), "{kind:?}");
        }

        // An installed browser carries no install hint even if it has one to give.
        let ego_installed = catalog_for("macos", |_| Some(PathBuf::from("/x")), requirements, None);
        assert!(ego_installed
            .iter()
            .all(|entry| entry.install_hint.is_none() && entry.install_url.is_none()));

        let json = serde_json::to_value(&mac).unwrap();
        assert_eq!(json[0]["driver"], "ego-cli");
        assert_eq!(json[3]["browser"], "chrome");
        assert_eq!(json[3]["driver"], "cdp");
        assert!(json[3].get("install_hint").is_none(), "absent, not null");
        assert!(json[3].get("install_url").is_none(), "absent, not null");
        let edge = json
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["browser"] == "edge");
        assert_eq!(
            edge.unwrap()["install_url"],
            "https://www.microsoft.com/edge/download"
        );
    }

    #[test]
    fn only_http_urls_are_accepted_and_none_can_be_read_as_a_switch() {
        assert_eq!(validate_url("about:blank").unwrap(), "about:blank");
        assert_eq!(
            validate_url("https://example.com").unwrap(),
            "https://example.com/"
        );
        for bad in [
            "--remote-debugging-port=1",
            "-x",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,hi",
            "chrome://settings",
            "example.com",
            "",
        ] {
            assert!(
                matches!(validate_url(bad), Err(LaunchError::BadRequest(_))),
                "{bad:?} must be rejected"
            );
        }
    }

    #[test]
    fn a_wildcard_bind_is_dialled_at_loopback() {
        let proxy = |text: &str| proxy_arg(text.parse().unwrap());
        assert_eq!(proxy("0.0.0.0:8080"), "127.0.0.1:8080");
        assert_eq!(proxy("[::]:8080"), "[::1]:8080");
        assert_eq!(proxy("127.0.0.1:18890"), "127.0.0.1:18890");
        assert_eq!(proxy("192.0.2.7:8080"), "192.0.2.7:8080");
    }

    #[test]
    fn names_parse_case_insensitively_and_agent_browsers_come_first() {
        assert_eq!(BrowserKind::parse(" Chrome "), Some(BrowserKind::Chrome));
        assert_eq!(BrowserKind::parse("EGO"), Some(BrowserKind::Ego));
        assert_eq!(BrowserKind::parse("firefox"), None);
        assert_eq!(
            BrowserKind::ALL[..4],
            [
                BrowserKind::Ego,
                BrowserKind::Aside,
                BrowserKind::BrowserosNeo,
                BrowserKind::Chrome
            ]
        );
        assert_eq!(BrowserKind::Ego.driver(), Driver::EgoCli);
        assert_eq!(BrowserKind::Chrome.driver(), Driver::Cdp);
    }

    // ego has been seen to relaunch itself about nine seconds after it starts: the
    // process Sniper started exits and a detached one takes over the profile. These cover finding
    // that successor through the profile's lock, since the pid Sniper recorded is
    // dead by then.
    #[cfg(unix)]
    mod relaunch {
        use super::*;
        use std::os::unix::fs::symlink;

        // bash and not sh: on macOS /bin/sh turns into /bin/bash a moment after it
        // starts, and the executable is what a holder is checked against.
        const SHELL: &str = "/bin/bash";

        fn scratch(name: &str) -> PathBuf {
            let dir = std::env::temp_dir().join(format!("sniper-{name}-{}", Uuid::new_v4()));
            fs::create_dir_all(&dir).unwrap();
            dir
        }

        fn lock(profile: &Path, target: &str) {
            let _ = fs::remove_file(profile.join("SingletonLock"));
            symlink(target, profile.join("SingletonLock")).unwrap();
        }

        // A process that stays up for a few seconds with the command line a wired
        // browser would have. The compound command keeps the shell from replacing
        // itself with `sleep`, which would drop the flags from `ps`.
        fn browser_process(seconds: &str, flags: &[String]) -> Child {
            Command::new(SHELL)
                .args(["-c", &format!("sleep {seconds}; true"), "browser"])
                .args(flags)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap()
        }

        // Identity assertions need a live fixture, not an eight-second lease
        // that can expire while parallel tests keep the parent off the CPU.
        struct HeldBrowser {
            child: Child,
        }

        impl HeldBrowser {
            fn id(&self) -> u32 {
                self.child.id()
            }
        }

        impl Drop for HeldBrowser {
            fn drop(&mut self) {
                self.child.stdin.take();
                let _ = self.child.kill();
                let _ = self.child.wait();
            }
        }

        fn held_browser(flags: &[String]) -> HeldBrowser {
            let child = Command::new(SHELL)
                .args([
                    "-c",
                    "printf 'ready\\n'; IFS= read -r keep_open; true",
                    "browser",
                ])
                .args(flags)
                .env_remove("BASH_ENV")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            // Allow a busy CI worker to schedule the handshake; once ready,
            // fixture lifetime is controlled by this parent rather than time.
            await_fixture_ready(child, Duration::from_secs(30)).expect("ready browser fixture")
        }

        fn await_fixture_ready(child: Child, timeout: Duration) -> io::Result<HeldBrowser> {
            let mut holder = HeldBrowser { child };
            let mut stdout = holder
                .child
                .stdout
                .take()
                .ok_or_else(|| io::Error::other("fixture readiness pipe missing"))?;
            let (ready_tx, ready_rx) = mpsc::sync_channel(1);
            let reader = std::thread::Builder::new()
                .name("browser-fixture-ready".into())
                .spawn(move || {
                    let mut marker = [0; 6];
                    let ready = stdout.read_exact(&mut marker).and_then(|()| {
                        if marker == *b"ready\n" {
                            Ok(())
                        } else {
                            Err(io::Error::other("unexpected fixture readiness marker"))
                        }
                    });
                    let _ = ready_tx.send(ready);
                })?;
            let ready = ready_rx
                .recv_timeout(timeout)
                .map_err(|error| {
                    io::Error::new(
                        match error {
                            mpsc::RecvTimeoutError::Timeout => io::ErrorKind::TimedOut,
                            mpsc::RecvTimeoutError::Disconnected => io::ErrorKind::BrokenPipe,
                        },
                        "browser fixture did not signal readiness",
                    )
                })
                .and_then(|ready| ready);
            if let Err(error) = ready {
                // Killing/reaping the writer closes stdout before joining a
                // reader that may still be blocked on the missing marker.
                drop(holder);
                let _ = reader.join();
                return Err(error);
            }
            reader
                .join()
                .map_err(|_| io::Error::other("fixture readiness reader panicked"))?;
            if holder.child.try_wait()?.is_some() {
                return Err(io::Error::other("browser fixture exited after readiness"));
            }
            Ok(holder)
        }

        #[test]
        fn held_browser_fixtures_are_ready_and_parent_owned_in_parallel() {
            let workers: Vec<_> = (0..4)
                .map(|worker| {
                    std::thread::spawn(move || {
                        for round in 0..4 {
                            let flag = format!("--fixture-identity={worker}-{round}");
                            let holder = held_browser(std::slice::from_ref(&flag));
                            assert!(process_runs_as(holder.id(), Path::new(SHELL)));
                            assert!(process_args(holder.id()).unwrap().contains(&flag));
                            drop(holder);
                        }
                    })
                })
                .collect();
            for worker in workers {
                worker.join().unwrap();
            }
        }

        #[test]
        fn held_browser_readiness_timeout_reaps_the_unready_fixture() {
            let child = Command::new(SHELL)
                .args(["-c", "IFS= read -r keep_open; true"])
                .env_remove("BASH_ENV")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let pid = child.id();
            let result = await_fixture_ready(child, Duration::from_millis(20));
            assert!(matches!(result, Err(ref error) if error.kind() == io::ErrorKind::TimedOut));
            assert!(!process_runs_as(pid, Path::new(SHELL)));
        }

        #[test]
        fn held_browser_guard_reaps_during_unwinding() {
            let mut pid = 0;
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let holder = held_browser(&[]);
                pid = holder.id();
                panic!("synthetic assertion failure");
            }));
            assert!(result.is_err());
            assert!(!process_runs_as(pid, Path::new(SHELL)));
        }

        fn flags(profile: &Path, rest: &[&str]) -> Vec<String> {
            std::iter::once(format!("--user-data-dir={}", profile.display()))
                .chain(rest.iter().map(|flag| flag.to_string()))
                .collect()
        }

        fn stop(mut child: Child) {
            let _ = child.kill();
            let _ = child.wait();
        }

        #[test]
        fn the_lock_names_its_holder_by_what_follows_the_last_dash() {
            let profile = scratch("lock");
            lock(&profile, "example-host-79073");
            assert_eq!(singleton_lock_pid(&profile), Some(79073));
            lock(&profile, "not-a-pid");
            assert_eq!(singleton_lock_pid(&profile), None);
            fs::remove_file(profile.join("SingletonLock")).unwrap();
            assert_eq!(singleton_lock_pid(&profile), None, "no lock, no holder");
            let _ = fs::remove_dir_all(&profile);
        }

        // A browser that relaunched itself is named by no record: the record of
        // the process Sniper started went when that process ended. Deleting its
        // session must not remove the profile under it.
        #[test]
        fn a_session_profile_held_through_its_lock_alone_is_kept() {
            let data_dir = scratch("session-profile-lock");
            let session = Uuid::new_v4();
            let profile =
                session_profiles_dir(&data_dir.join("browser-profiles"), session).join("ego");
            fs::create_dir_all(&profile).unwrap();
            let successor = held_browser(&[format!("--user-data-dir={}", profile.display())]);
            lock(&profile, &format!("host-{}", successor.id()));

            remove_session_profiles(&data_dir, session);
            assert!(profile.exists(), "a browser still runs on it");

            // A lock left by a browser that has gone names nothing that holds it.
            drop(successor);
            remove_session_profiles(&data_dir, session);
            assert!(!profile.exists());
            let _ = fs::remove_dir_all(data_dir);
        }

        // The directory of a session that is gone can be a link someone put
        // there. What it points at is not Sniper's to remove.
        #[test]
        fn a_link_named_like_a_session_s_profiles_is_not_followed() {
            let data_dir = scratch("session-profile-link");
            let root = data_dir.join("browser-profiles");
            let outside = data_dir.join("elsewhere");
            fs::create_dir_all(&root).unwrap();
            fs::create_dir_all(outside.join("kept")).unwrap();
            let session = Uuid::new_v4();
            symlink(&outside, session_profiles_dir(&root, session)).unwrap();

            sweep_session_profiles(&data_dir, |_| false);
            remove_session_profiles(&data_dir, session);

            assert!(outside.join("kept").exists());
            let _ = fs::remove_dir_all(data_dir);
        }

        #[test]
        fn a_holder_no_record_names_is_adopted_with_the_wiring_it_was_started_with() {
            let shell = Path::new(SHELL);
            let profile = scratch("adopt");
            let holder = held_browser(&flags(
                &profile,
                &[
                    "--proxy-server=127.0.0.1:18890",
                    "--remote-debugging-port=0",
                ],
            ));
            lock(&profile, &format!("some-host-{}", holder.id()));

            let owner =
                current_owner(&profile, &HashMap::new(), shell, Driver::Cdp).expect("adopted");
            assert_eq!(owner.pid, holder.id());
            assert_eq!(owner.proxy, "127.0.0.1:18890");
            assert!(owner.devtools_port);
            assert!(owner.started.is_none(), "not a launch of this run");
            assert_eq!(
                read_owner(&profile).map(|record| record.pid),
                Some(holder.id()),
                "recorded, so a restart of Sniper finds it too"
            );

            // A different executable than the one expected is not adopted.
            let other = scratch("adopt-other");
            lock(&other, &format!("some-host-{}", holder.id()));
            assert!(
                current_owner(&other, &HashMap::new(), Path::new("/bin/ls"), Driver::Cdp).is_none()
            );
            // A lock left behind by a crash names a process that is gone.
            let stale = scratch("adopt-stale");
            lock(&stale, "some-host-4000000000");
            assert!(current_owner(&stale, &HashMap::new(), shell, Driver::Cdp).is_none());
            // No lock at all.
            let unlocked = scratch("adopt-unlocked");
            assert!(current_owner(&unlocked, &HashMap::new(), shell, Driver::Cdp).is_none());

            drop(holder);
            for dir in [profile, other, stale, unlocked] {
                let _ = fs::remove_dir_all(dir);
            }
        }

        #[test]
        fn a_stale_lock_whose_pid_is_now_the_same_browser_on_another_profile_is_not_adopted() {
            let shell = Path::new(SHELL);
            let ours = scratch("ours");
            let everyday = held_browser(&flags(
                Path::new("/somewhere/else"),
                &["--proxy-server=127.0.0.1:18890"],
            ));
            lock(&ours, &format!("some-host-{}", everyday.id()));
            assert!(
                current_owner(&ours, &HashMap::new(), shell, Driver::Cdp).is_none(),
                "the executable matches but the command line names another profile"
            );
            assert!(read_owner(&ours).is_none(), "nothing recorded for it");
            drop(everyday);
            let _ = fs::remove_dir_all(&ours);
        }

        #[test]
        fn an_adopted_holder_keeps_the_proxy_it_has_so_a_mismatch_is_visible() {
            let shell = Path::new(SHELL);
            let one = scratch("proxy-one");
            let two = scratch("proxy-two");
            let elsewhere = held_browser(&flags(&one, &["--proxy-server=127.0.0.1:1"]));
            let unwired = held_browser(&flags(&two, &[]));
            lock(&one, &format!("host-{}", elsewhere.id()));
            lock(&two, &format!("host-{}", unwired.id()));

            let owner = current_owner(&one, &HashMap::new(), shell, Driver::Cdp).unwrap();
            assert_eq!(owner.proxy, "127.0.0.1:1");
            assert_ne!(owner.proxy, "127.0.0.1:18890", "launch_at refuses on this");
            assert!(!owner.devtools_port);
            assert_eq!(
                current_owner(&two, &HashMap::new(), shell, Driver::Cdp)
                    .unwrap()
                    .proxy,
                "",
                "empty, so the refusal says it had no proxy rather than naming one"
            );

            drop(elsewhere);
            drop(unwired);
            let _ = fs::remove_dir_all(&one);
            let _ = fs::remove_dir_all(&two);
        }

        #[test]
        fn a_launch_that_ends_at_once_is_a_handoff_only_when_a_browser_holds_the_profile() {
            let shell = Path::new(SHELL);
            let profile = scratch("handoff");
            let holder = held_browser(&flags(&profile, &[]));
            let exit = |success| Exit {
                status: "exit status".into(),
                success,
                output: String::new(),
            };

            assert_eq!(handed_off_to(&profile, shell, &exit(true)), None, "no lock");
            lock(&profile, &format!("host-{}", holder.id()));
            assert_eq!(
                handed_off_to(&profile, shell, &exit(true)),
                Some(holder.id())
            );
            assert_eq!(
                handed_off_to(&profile, shell, &exit(false)),
                None,
                "a failure is a failure even with a browser running"
            );
            drop(holder);
            let _ = fs::remove_dir_all(&profile);
        }

        #[test]
        fn waiting_out_a_successor_covers_the_gap_before_it_takes_the_lock() {
            let shell = Path::new(SHELL);
            let profile = scratch("gap");
            // The lock is absent when the wait begins and only appears afterwards,
            // as it does between ego's first process exiting and its successor
            // starting. Without the first loop this returns at once.
            let successor = browser_process("2", &[]);
            let target = format!("host-{}", successor.id());
            let appear = {
                let profile = profile.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(300));
                    lock(&profile, &target);
                })
            };
            let reaper = std::thread::spawn(move || {
                let mut successor = successor;
                successor.wait()
            });
            let began = std::time::Instant::now();
            wait_out_successor(&profile, shell, Duration::from_secs(3));
            assert!(
                began.elapsed() >= Duration::from_millis(1500),
                "returned after {:?} while the successor was still running",
                began.elapsed()
            );
            appear.join().unwrap();
            reaper.join().unwrap().unwrap();

            // None ever appears: gives up after the time it was given.
            let alone = scratch("alone");
            let began = std::time::Instant::now();
            wait_out_successor(&alone, shell, Duration::from_millis(200));
            assert!(began.elapsed() < Duration::from_secs(2));
            let _ = fs::remove_dir_all(&profile);
            let _ = fs::remove_dir_all(&alone);
        }

        // ego relaunched a throwaway window twice in three days. The second time
        // its lock was gone for 0.6 seconds, and the profile was deleted under
        // the browser that was starting on it.
        #[test]
        fn waiting_out_a_successor_covers_its_own_relaunch() {
            let shell = Path::new(SHELL);
            let profile = scratch("twice");
            let first = browser_process("1.2", &[]);
            lock(&profile, &format!("host-{}", first.id()));
            let began = std::time::Instant::now();
            let second = {
                let profile = profile.clone();
                std::thread::spawn(move || {
                    let mut first = first;
                    first.wait().unwrap();
                    std::thread::sleep(Duration::from_millis(1100));
                    let mut second = browser_process("1.5", &[]);
                    lock(&profile, &format!("host-{}", second.id()));
                    second.wait().unwrap();
                    began.elapsed()
                })
            };
            wait_out_successor(&profile, shell, Duration::from_millis(1500));
            let returned = began.elapsed();
            let ended = second.join().unwrap();
            assert!(
                returned >= ended,
                "returned after {returned:?}, and the last browser ended after {ended:?}"
            );
            let _ = fs::remove_dir_all(&profile);
        }

        // Chrome took 3.8 seconds from its exit to its successor's lock.
        #[test]
        fn a_successor_that_is_slow_to_take_the_lock_is_waited_for_while_it_starts() {
            let shell = Path::new(SHELL);
            let profile = scratch("slow");
            let starting = held_browser(&flags(&profile, &[]));
            let target = format!("host-{}", starting.id());
            let appear = {
                let profile = profile.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(1500));
                    lock(&profile, &target);
                })
            };
            assert_eq!(
                wait_for_successor_pid(&profile, shell, Duration::from_millis(200)),
                Some(starting.id())
            );
            appear.join().unwrap();
            drop(starting);
            let _ = fs::remove_dir_all(&profile);
        }

        // Runs the real watcher on a browser that lived `lived` and exited cleanly,
        // while a successor holds the profile for `successor_for` seconds.
        fn watch_a_throwaway(
            lived: &str,
            ends_with: &str,
            successor_for: &str,
        ) -> (PathBuf, PathBuf, Child) {
            let root = scratch("watch");
            let profile = root.join("fresh-test");
            fs::create_dir_all(&profile).unwrap();
            fs::write(profile.join("Cookies"), b"x").unwrap();
            let successor = browser_process(successor_for, &flags(&profile, &[]));
            lock(&profile, &format!("host-{}", successor.id()));
            let first = spawn_browser(
                Path::new(SHELL),
                &["-c".to_string(), format!("sleep {lived}; {ends_with}")],
                &profile,
                false,
            )
            .unwrap();
            let (tx, _rx) = mpsc::channel();
            let pid = first.id();
            watch_browser(first, &profile, pid, Path::new(SHELL), true, tx).unwrap();
            (root, profile, successor)
        }

        // macOS asks the process responsible for a child about the privacy
        // permissions the child uses. A browser that answered as Sniper lost each
        // grant at the next build, since Sniper's ad-hoc signature changes with it.
        #[cfg(target_os = "macos")]
        #[test]
        fn a_browser_answers_for_itself_on_macos() {
            let symbol = unsafe {
                libc::dlsym(
                    libc::RTLD_DEFAULT,
                    c"responsibility_get_pid_responsible_for_pid".as_ptr(),
                )
            };
            assert!(!symbol.is_null());
            let responsible: unsafe extern "C" fn(libc::pid_t) -> libc::pid_t =
                unsafe { std::mem::transmute(symbol) };
            let mut child = spawn_browser(
                Path::new("/bin/sleep"),
                &["5".to_string()],
                &std::env::temp_dir(),
                false,
            )
            .unwrap();
            let pid = child.id() as libc::pid_t;
            let answers = unsafe { responsible(pid) };
            unsafe { libc::kill(pid, libc::SIGKILL) };
            let _ = child.wait();
            assert_eq!(answers, pid, "the browser answers as Sniper");
        }

        fn wait_until_gone(path: &Path, within: Duration) -> bool {
            let deadline = std::time::Instant::now() + within;
            while path.exists() {
                if std::time::Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            true
        }

        #[test]
        fn a_throwaway_profile_outlives_the_process_that_handed_it_over() {
            // Lived past the gate, then exited; the successor runs 5 s in all.
            let (root, profile, successor) = watch_a_throwaway("2.2", "true", "5");
            std::thread::sleep(Duration::from_millis(3000));
            assert!(profile.exists(), "deleted under the browser still using it");
            assert!(
                wait_until_gone(&profile, Duration::from_secs(30)),
                "left behind after the browser ended"
            );
            stop(successor);
            let _ = fs::remove_dir_all(&root);
        }

        #[test]
        fn a_throwaway_browser_that_died_at_once_is_cleaned_up_without_waiting() {
            // Ended before the gate: it did not hand anything over, whoever else
            // holds the lock, so there is nothing to wait for.
            let (root, profile, successor) = watch_a_throwaway("0.3", "true", "60");
            assert!(
                wait_until_gone(&profile, Duration::from_secs(30)),
                "waited for a successor that a browser which never started cannot have"
            );
            stop(successor);
            let _ = fs::remove_dir_all(&root);
        }

        #[test]
        fn a_throwaway_browser_that_failed_is_cleaned_up_however_long_it_ran() {
            // Past the lifetime gate but not a clean exit: nothing was handed over.
            let (root, profile, successor) = watch_a_throwaway("2.2", "false", "60");
            assert!(
                wait_until_gone(&profile, Duration::from_secs(30)),
                "waited for a successor after a failure"
            );
            stop(successor);
            let _ = fs::remove_dir_all(&root);
        }

        #[test]
        fn the_sweep_leaves_a_throwaway_profile_whose_successor_is_still_running() {
            let shell = Path::new(SHELL);
            let root = scratch("sweep");
            let abandoned = root.join("fresh-abandoned");
            let carried_on = root.join("fresh-carried-on");
            fs::create_dir_all(&abandoned).unwrap();
            fs::create_dir_all(&carried_on).unwrap();

            // The record names the process Sniper started, long gone; the lock names
            // the one that took over, still up.
            let gone = browser_process("0", &[]);
            let dead_pid = gone.id();
            stop(gone);
            let record = |dir: &Path| {
                write_record_for(
                    dir,
                    &Owner {
                        pid: dead_pid,
                        exe: shell.to_path_buf(),
                        proxy: PROXY_FOR_TESTS.to_string(),
                        devtools_port: false,
                        started: None,
                    },
                )
            };
            record(&abandoned);
            record(&carried_on);
            let successor = browser_process("8", &flags(&carried_on, &[]));
            lock(&carried_on, &format!("host-{}", successor.id()));
            for dir in [&abandoned, &carried_on] {
                fs::File::open(dir)
                    .unwrap()
                    .set_modified(std::time::SystemTime::now() - Duration::from_secs(600))
                    .unwrap();
            }

            sweep_stale_fresh_profiles(&root);
            assert!(carried_on.exists(), "deleted under its running browser");
            assert!(!abandoned.exists(), "an abandoned profile is still swept");
            stop(successor);
            let _ = fs::remove_dir_all(&root);
        }

        // What was left of that window: a browser on a profile it had made again
        // for itself, with no record in it.
        #[test]
        fn the_sweep_leaves_a_throwaway_profile_that_lost_its_record_to_its_browser() {
            let root = scratch("sweep-unrecorded");
            let running = root.join("fresh-unrecorded");
            fs::create_dir_all(&running).unwrap();
            let browser = held_browser(&flags(&running, &[]));
            lock(&running, &format!("host-{}", browser.id()));
            let long_ago = std::time::SystemTime::now() - Duration::from_secs(600);
            let backdate = || fs::File::open(&running).unwrap().set_modified(long_ago);

            backdate().unwrap();
            sweep_stale_fresh_profiles(&root);
            assert!(running.exists(), "deleted under its running browser");

            drop(browser);
            backdate().unwrap();
            sweep_stale_fresh_profiles(&root);
            assert!(!running.exists(), "swept once the browser has ended");
            let _ = fs::remove_dir_all(&root);
        }

        const PROXY_FOR_TESTS: &str = "127.0.0.1:18890";

        fn write_record_for(profile: &Path, owner: &Owner) {
            write_owner(profile, owner).unwrap();
        }
    }

    // Aside is handed to an agent only through its CLI's scripted REPL. Its built-in
    // assistant, which works on the account signed in to Aside, is not a driver.
    #[test]
    fn aside_is_driven_through_its_cli_repl_and_says_it_cannot_pick_a_window() {
        let driver = BrowserKind::Aside.driver();
        assert_eq!(driver, Driver::AsideCli);
        assert!(
            !driver.opens_port(true),
            "no DevTools port, even when an agent asks"
        );
        assert_eq!(driver.server_name(8080, Path::new("/p")), None);
        assert_eq!(
            driver.own_port(),
            Some(21420),
            "its daemon stays out of the proxy"
        );
        assert!(driver.launch_args(true, None, Some(21420), true).is_empty());
        let control = serde_json::to_value(driver.control(None, None).unwrap()).unwrap();
        assert_eq!(control["driver"], "aside-cli");
        assert_eq!(control["command"], "aside repl '<code>'");
        assert!(control.get("server_name").is_none());
        assert_eq!(BrowserKind::Aside.platforms(), ["macos", "windows"]);
        assert!(BrowserKind::Aside
            .install_url()
            .starts_with("https://aside.com/download?os="));
        assert_eq!(BrowserKind::parse("Aside"), Some(BrowserKind::Aside));
    }

    // Each BrowserOS neo profile runs its own server on the next free port, so the
    // endpoint is the one this profile's server wrote down, not a fixed address.
    #[test]
    fn browseros_neo_is_driven_through_the_mcp_endpoint_its_profile_reports() {
        let driver = BrowserKind::BrowserosNeo.driver();
        assert_eq!(driver, Driver::BrowserosMcp);
        assert!(driver.control(None, None).is_none());
        let control = serde_json::to_value(driver.control(Some(9210), None).unwrap()).unwrap();
        assert_eq!(control["driver"], "browseros-mcp");
        assert_eq!(control["endpoint"], "http://127.0.0.1:9210/mcp");
        assert_eq!(driver.port_file(), ".browseros/config.json");
        assert_eq!(
            driver.parse_port(r#"{"ports":{"cdp":9110,"proxy":9010,"server":9210}}"#),
            Some(9210)
        );
        for unusable in [
            r#"{"ports":{"server":0}}"#,
            r#"{"ports":{"server":70000}}"#,
            r#"{"ports":{}}"#,
            r#"{"ports":{"ser"#,
        ] {
            assert_eq!(driver.parse_port(unusable), None, "{unusable}");
        }
        assert_eq!(
            Driver::Cdp.parse_port("4242\n/devtools/browser/x\n"),
            Some(4242)
        );
        assert!(driver.shared_instance_hint().is_none());
        assert!(Driver::AsideCli.shared_instance_hint().is_some());
        assert!(Driver::Cdp.shared_instance_hint().is_none());
        assert!(Driver::EgoCli.shared_instance_hint().is_none());
        assert_eq!(
            BrowserKind::parse("BrowserOS-Neo"),
            Some(BrowserKind::BrowserosNeo)
        );
        assert_eq!(
            serde_json::to_value(BrowserKind::BrowserosNeo).unwrap(),
            "browseros-neo"
        );
        // No Linux build exists, so it is not offered there as missing either.
        assert!(!BrowserKind::BrowserosNeo.platforms().contains(&"linux"));
    }

    #[test]
    fn detection_takes_the_first_candidate_that_exists() {
        let candidates = vec![
            PathBuf::from("/a"),
            PathBuf::from("/b"),
            PathBuf::from("/c"),
        ];
        let found = first_existing(candidates.clone(), |path| path != Path::new("/a"));
        assert_eq!(found, Some(PathBuf::from("/b")));
        assert_eq!(first_existing(candidates, |_| false), None);
    }

    // The process that runs these tests is a live process with a known executable,
    // which is all the ownership check looks at.
    #[cfg(any(unix, windows))]
    #[test]
    fn a_pid_is_only_trusted_while_it_still_runs_the_recorded_executable() {
        let me = std::process::id();
        let exe = std::env::current_exe().unwrap();
        assert!(process_runs_as(me, &exe));
        assert!(
            !process_runs_as(me, Path::new("/definitely/not/this/binary")),
            "a recycled pid must not vouch for a different program"
        );
        assert!(!process_runs_as(0, &exe));
    }

    // WCAG's contrast ratio between two colours.
    fn contrast(a: u32, b: u32) -> f64 {
        let luminance = |color: u32| {
            let channel = |shift: u32| {
                let c = f64::from((color >> shift) & 0xff) / 255.0;
                if c <= 0.03928 {
                    c / 12.92
                } else {
                    ((c + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
        };
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    const ORANGE: u32 = 0xb96215;
    const GREEN: u32 = 0x288b39;
    const PINK: u32 = 0xcc3f8a;
    const TEAL: u32 = 0x14858a;

    fn wearing(proxy_port: u16, color: u32) -> LiveBrowser {
        LiveBrowser {
            proxy_port,
            color: Some(color),
        }
    }

    #[test]
    fn with_no_other_browser_open_a_browser_wears_its_ports_own_colour() {
        assert_eq!(color_for(18890, None, &[]), GREEN);
        for port in [8080, 18081, 18089, u16::MAX - 1] {
            assert_ne!(
                color_for(port, None, &[]),
                color_for(port + 1, None, &[]),
                "{port}"
            );
        }
        // The lightest dark ground and the darkest light ground of the themes.
        for (color, _) in BROWSER_COLORS {
            assert!(contrast(color, 0x1c2229) >= 3.0, "{color:06x} on dark");
            assert!(contrast(color, 0xe6e2da) >= 3.0, "{color:06x} on light");
        }
        assert_eq!(color_css(GREEN), "#288b39");
    }

    // 18097 and 18089 share a colour by number; open at once they must not.
    #[test]
    fn a_browser_does_not_wear_a_colour_another_sessions_browser_wears() {
        assert_eq!(color_for(18097, None, &[]), ORANGE);
        assert_eq!(color_for(18097, None, &[wearing(18089, ORANGE)]), GREEN);
        assert_eq!(
            color_for(
                18097,
                None,
                &[wearing(18089, ORANGE), wearing(18090, GREEN)]
            ),
            PINK
        );
    }

    #[test]
    fn the_browsers_of_one_session_wear_one_colour() {
        assert_eq!(
            color_for(18097, None, &[wearing(18089, ORANGE), wearing(18097, TEAL)]),
            TEAL
        );
        // One that wears none, opened before there were colours, gives none.
        let unpainted = LiveBrowser {
            proxy_port: 18097,
            color: None,
        };
        assert_eq!(color_for(18097, None, &[unpainted]), ORANGE);
    }

    #[test]
    fn a_profile_keeps_the_colour_it_wore_while_no_other_session_wears_it() {
        assert_eq!(color_for(18097, Some(TEAL), &[]), TEAL);
        assert_eq!(
            color_for(18097, Some(TEAL), &[wearing(18090, TEAL)]),
            ORANGE
        );
    }

    #[test]
    fn when_every_colour_is_worn_a_browser_wears_its_ports_own() {
        let all: Vec<LiveBrowser> = BROWSER_COLORS
            .iter()
            .zip(18000..)
            .map(|((color, _), port)| wearing(port, *color))
            .collect();
        assert_eq!(color_for(18097, None, &all), ORANGE);
    }

    fn painted(profile: &Path) -> serde_json::Value {
        serde_json::from_slice(&fs::read(profile.join("Default").join("Preferences")).unwrap())
            .unwrap()
    }

    #[test]
    fn painting_a_profile_sets_its_theme_colour_and_keeps_its_other_settings() {
        let profile = std::env::temp_dir().join(format!("sniper-paint-{}", Uuid::new_v4()));
        fs::create_dir_all(profile.join("Default")).unwrap();
        fs::write(
            profile.join("Default").join("Preferences"),
            r#"{"browser":{"show_home_button":true,"theme":{"color_scheme2":2}},
                "extensions":{"theme":{"id":""}},"homepage":"https://example.com/"}"#,
        )
        .unwrap();

        paint_profile(&profile, 0x307acd).unwrap();

        let prefs = painted(&profile);
        // Chromium keeps a colour as a signed 32-bit ARGB number.
        assert_eq!(prefs["browser"]["theme"]["user_color2"], -13_600_051);
        assert_eq!(prefs["browser"]["theme"]["color_variant2"], 1);
        assert_eq!(prefs["extensions"]["theme"]["id"], "user_color_theme_id");
        assert_eq!(prefs["browser"]["theme"]["color_scheme2"], 2);
        assert_eq!(prefs["browser"]["show_home_button"], true);
        assert_eq!(prefs["homepage"], "https://example.com/");
        fs::remove_dir_all(profile).unwrap();
    }

    #[test]
    fn a_profile_no_browser_has_started_in_is_painted_before_it_starts() {
        let profile = std::env::temp_dir().join(format!("sniper-paint-{}", Uuid::new_v4()));
        fs::create_dir_all(&profile).unwrap();

        paint_profile(&profile, 0xda413b).unwrap();

        let prefs = painted(&profile);
        assert_eq!(prefs["browser"]["theme"]["user_color2"], -2_473_669);
        assert_eq!(prefs["extensions"]["theme"]["id"], "user_color_theme_id");
        fs::remove_dir_all(profile).unwrap();
    }

    // A file Sniper cannot read as Chromium writes it is the browser's to
    // repair; writing over it would lose every setting in it.
    #[test]
    fn a_preferences_file_sniper_cannot_read_is_left_as_it_is() {
        for text in ["{\"browser\":", r#"{"browser":{"theme":7}}"#] {
            let profile = std::env::temp_dir().join(format!("sniper-paint-{}", Uuid::new_v4()));
            fs::create_dir_all(profile.join("Default")).unwrap();
            let path = profile.join("Default").join("Preferences");
            fs::write(&path, text).unwrap();

            assert!(paint_profile(&profile, 0x307acd).is_err(), "{text}");

            assert_eq!(fs::read_to_string(&path).unwrap(), text);
            fs::remove_dir_all(profile).unwrap();
        }
    }

    #[test]
    fn only_the_colours_sniper_gives_have_names() {
        assert_eq!(color_name(0x307acd), Some("blue"));
        assert_eq!(color_name(TEAL), Some("teal"));
        assert_eq!(
            color_name(0x123456),
            None,
            "one picked in the browser's own menu"
        );
    }

    /// A main profile whose cookie store is part-way through a write, with the
    /// key it is encrypted with, and a session profile with leftovers of its own.
    fn sign_in_profiles() -> (PathBuf, PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!("sniper-sign-ins-{}", Uuid::new_v4()));
        let main = root.join("chrome");
        let session = root.join("session-a").join("chrome");
        let main_store = main.join("Default").join("Network");
        let own_store = session.join("Default").join("Network");
        fs::create_dir_all(&main_store).unwrap();
        fs::write(main_store.join("Cookies"), "main store").unwrap();
        fs::write(main_store.join("Cookies-journal"), "main journal").unwrap();
        fs::write(
            main.join("Local State"),
            r#"{"os_crypt":{"encrypted_key":"main key"},"other":1}"#,
        )
        .unwrap();
        fs::create_dir_all(&own_store).unwrap();
        fs::write(own_store.join("Cookies"), "own store").unwrap();
        fs::write(own_store.join("Cookies-wal"), "own log").unwrap();
        fs::write(
            session.join("Local State"),
            r#"{"os_crypt":{"encrypted_key":"own key"},"browser":{"kept":true}}"#,
        )
        .unwrap();
        for tabs in ["Sessions", "Sessions_Encrypted"] {
            let tabs = session.join("Default").join(tabs);
            fs::create_dir_all(&tabs).unwrap();
            fs::write(tabs.join("Session_1"), "tabs").unwrap();
        }
        (root, main, session)
    }

    #[test]
    fn sharing_sign_ins_gives_a_profile_the_main_profiles_cookies_and_their_key() {
        let (root, main, session) = sign_in_profiles();

        assert!(copy_sign_ins(&main, &session).unwrap());

        let store = session.join("Default").join("Network");
        assert_eq!(
            fs::read_to_string(store.join("Cookies")).unwrap(),
            "main store"
        );
        assert_eq!(
            fs::read_to_string(store.join("Cookies-journal")).unwrap(),
            "main journal"
        );
        assert!(
            !store.join("Cookies-wal").exists(),
            "its own log would be read against the copy"
        );
        let state: serde_json::Value =
            serde_json::from_slice(&fs::read(session.join("Local State")).unwrap()).unwrap();
        assert_eq!(state["os_crypt"]["encrypted_key"], "main key");
        assert_eq!(state["browser"]["kept"], true);
        assert!(state.get("other").is_none(), "only the key is taken");
        for tabs in ["Sessions", "Sessions_Encrypted"] {
            assert!(
                !session.join("Default").join(tabs).exists(),
                "the browser is started to restore its last session, and its own tabs are not \
                 wanted: {tabs}"
            );
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_main_profile_with_no_cookies_yet_leaves_the_session_profile_alone() {
        let (root, main, session) = sign_in_profiles();
        fs::remove_dir_all(main.join("Default")).unwrap();

        assert!(!copy_sign_ins(&main, &session).unwrap());

        let store = session.join("Default").join("Network");
        assert_eq!(
            fs::read_to_string(store.join("Cookies")).unwrap(),
            "own store"
        );
        assert!(store.join("Cookies-wal").exists());
        assert!(session.join("Default").join("Sessions").exists());
        fs::remove_dir_all(root).unwrap();
    }

    // On macOS the key is the browser's, in the keychain, and `Local State`
    // holds none to copy.
    #[test]
    fn a_main_profile_that_keeps_no_key_leaves_the_session_profiles_local_state_alone() {
        let (root, main, session) = sign_in_profiles();
        fs::write(main.join("Local State"), r#"{"other":1}"#).unwrap();
        let before = fs::read(session.join("Local State")).unwrap();

        assert!(copy_sign_ins(&main, &session).unwrap());

        assert_eq!(fs::read(session.join("Local State")).unwrap(), before);
        fs::remove_dir_all(root).unwrap();
    }

    /// Writes a cookie store into `profile` where macOS and Linux keep it,
    /// saved `age` seconds ago.
    fn saved_sign_ins(profile: &Path, text: &str, age: u64) -> PathBuf {
        let store = profile.join("Default");
        fs::create_dir_all(&store).unwrap();
        let path = store.join("Cookies");
        fs::write(&path, text).unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(age))
            .unwrap();
        path
    }

    // Only Windows moved the store into `Default/Network`.
    #[test]
    fn sign_ins_kept_beside_the_profiles_settings_are_copied_there() {
        let root = std::env::temp_dir().join(format!("sniper-sign-ins-{}", Uuid::new_v4()));
        let (from, session) = (root.join("ego"), root.join("session-a").join("ego"));
        saved_sign_ins(&from, "main store", 0);
        fs::write(from.join("Default").join("Cookies-journal"), "main journal").unwrap();
        saved_sign_ins(&session, "own store", 0);
        fs::write(session.join("Default").join("Cookies-wal"), "own log").unwrap();

        assert!(copy_sign_ins(&from, &session).unwrap());

        let store = session.join("Default");
        assert_eq!(
            fs::read_to_string(store.join("Cookies")).unwrap(),
            "main store"
        );
        assert_eq!(
            fs::read_to_string(store.join("Cookies-journal")).unwrap(),
            "main journal"
        );
        assert!(!store.join("Cookies-wal").exists());
        assert!(!store.join("Network").exists(), "the browser reads it here");
        fs::remove_dir_all(root).unwrap();
    }

    // A browser updated to keep its cookies in `Default/Network` moves them
    // there when it starts, over what is there already.
    #[test]
    fn a_profile_not_moved_yet_gets_the_store_where_its_browser_will_take_it_from() {
        let root = std::env::temp_dir().join(format!("sniper-sign-ins-{}", Uuid::new_v4()));
        let (from, own) = (root.join("a"), root.join("b"));
        saved_sign_ins(&from, "updated", 0);
        fs::create_dir_all(from.join("Default").join("Network")).unwrap();
        fs::rename(
            from.join("Default").join("Cookies"),
            from.join("Default").join("Network").join("Cookies"),
        )
        .unwrap();
        let store = saved_sign_ins(&own, "own", 0);

        assert!(copy_sign_ins(&from, &own).unwrap());

        assert_eq!(fs::read_to_string(store).unwrap(), "updated");
        assert!(!own.join("Default").join("Network").exists());
        fs::remove_dir_all(root).unwrap();
    }

    // Signing in once, in any of them, is what sharing is for.
    #[test]
    fn sign_ins_come_from_every_browser_of_the_kind_the_last_saved_first() {
        let root = std::env::temp_dir().join(format!("sniper-sign-ins-{}", Uuid::new_v4()));
        let main = root.join("ego");
        let (a, b) = (
            root.join("session-a").join("ego"),
            root.join("session-b").join("ego"),
        );
        saved_sign_ins(&main, "main", 300);
        saved_sign_ins(&a, "a", 10);
        saved_sign_ins(&b, "b", 100);
        fs::create_dir_all(root.join("session-c").join("ego").join("Default")).unwrap();
        saved_sign_ins(&root.join("session-c").join("chrome"), "chrome", 1);
        saved_sign_ins(&root.join(format!("fresh-{}", Uuid::new_v4())), "clean", 0);

        assert_eq!(
            signed_in_profiles(&root, BrowserKind::Ego),
            [a, b, main],
            "not one of another kind, one with no cookies yet, or a throwaway"
        );
        assert!(signed_in_profiles(&root, BrowserKind::Aside).is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    /// Runs `sql` on the cookie store of `profile`, and gives what it prints.
    #[cfg(unix)]
    fn cookie_sql(profile: &Path, sql: &str) -> String {
        let output = Command::new("/usr/bin/sqlite3")
            .arg(profile.join("Default").join("Cookies"))
            .arg(sql)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    /// A cookie store like Chromium's, saved `age` seconds ago: each cookie's
    /// name, its value, and when it was last updated. False where there is no
    /// `sqlite3` to make one with.
    #[cfg(unix)]
    fn signed_in(profile: &Path, age: u64, cookies: &[(&str, &str, u32)]) -> bool {
        if !Path::new("/usr/bin/sqlite3").exists() {
            return false;
        }
        fs::create_dir_all(profile.join("Default")).unwrap();
        let rows: String = cookies
            .iter()
            .map(|(name, value, updated)| {
                format!(
                    "INSERT INTO cookies VALUES('example.com','{name}','{value}','/',{updated});"
                )
            })
            .collect();
        cookie_sql(
            profile,
            &format!(
                "CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT);
                 INSERT INTO meta VALUES('version','24');
                 CREATE TABLE cookies(host_key TEXT NOT NULL, name TEXT NOT NULL,
                   value TEXT NOT NULL, path TEXT NOT NULL, last_update_utc INTEGER NOT NULL);
                 CREATE UNIQUE INDEX cookies_unique_index ON cookies(host_key, name, path);
                 {rows}"
            ),
        );
        fs::File::options()
            .write(true)
            .open(profile.join("Default").join("Cookies"))
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(age))
            .unwrap();
        true
    }

    /// The cookies of `profile`, `name=value` in order of their names.
    #[cfg(unix)]
    fn cookies_of(profile: &Path) -> String {
        cookie_sql(
            profile,
            "SELECT group_concat(pair, ' ') FROM
               (SELECT name || '=' || value AS pair FROM cookies ORDER BY name);",
        )
    }

    #[cfg(unix)]
    #[test]
    fn of_a_cookie_two_browsers_hold_the_one_updated_last_is_taken() {
        let root = std::env::temp_dir().join(format!("sniper-sign-ins-{}", Uuid::new_v4()));
        let (first, second, own) = (root.join("a"), root.join("b"), root.join("c"));
        if !signed_in(&first, 0, &[("login", "old", 10), ("visits", "9", 90)]) {
            return;
        }
        signed_in(&second, 0, &[("login", "new", 20), ("visits", "1", 1)]);
        signed_in(&own, 0, &[("mine", "kept", 5)]);

        assert!(share_sign_ins(&[first.clone(), second, own.clone()], &own).unwrap());

        assert_eq!(cookies_of(&own), "login=new mine=kept visits=9");
        assert_eq!(
            cookies_of(&first),
            "login=old visits=9",
            "another browser's store is only read"
        );
        assert!(!own.join("sniper-sign-ins").exists());
        fs::remove_dir_all(root).unwrap();
    }

    // Chromium changes how it encrypts a cookie from one version to the next.
    #[cfg(unix)]
    #[test]
    fn a_store_of_another_version_and_one_that_cannot_be_read_are_left_out() {
        let root = std::env::temp_dir().join(format!("sniper-sign-ins-{}", Uuid::new_v4()));
        let (first, broken, older, last) = (
            root.join("a"),
            root.join("b"),
            root.join("c"),
            root.join("d"),
        );
        if !signed_in(&first, 0, &[("login", "a", 10)]) {
            return;
        }
        saved_sign_ins(&broken, "no store at all", 0);
        signed_in(&older, 0, &[("login", "c", 99)]);
        cookie_sql(&older, "UPDATE meta SET value = '23';");
        signed_in(&last, 0, &[("more", "d", 1)]);
        let own = root.join("e");

        let from = [first, broken, root.join("gone"), older, last];
        assert!(share_sign_ins(&from, &own).unwrap());

        assert_eq!(cookies_of(&own), "login=a more=d");
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn stores_are_merged_wherever_each_version_of_the_browser_keeps_its_own() {
        let root = std::env::temp_dir().join(format!("sniper-sign-ins-{}", Uuid::new_v4()));
        let (first, second, own) = (root.join("a"), root.join("b"), root.join("c"));
        if !signed_in(&first, 0, &[("visits", "9", 90)]) {
            return;
        }
        signed_in(&second, 0, &[("login", "b", 10)]);
        let moved = second.join("Default").join("Network");
        fs::create_dir_all(&moved).unwrap();
        fs::rename(
            second.join("Default").join("Cookies"),
            moved.join("Cookies"),
        )
        .unwrap();

        assert!(share_sign_ins(&[first, second], &own).unwrap());

        assert_eq!(cookies_of(&own), "login=b visits=9");
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_browser_that_has_every_cookie_already_keeps_them() {
        let root = std::env::temp_dir().join(format!("sniper-sign-ins-{}", Uuid::new_v4()));
        let (own, other) = (root.join("a"), root.join("b"));
        if !signed_in(&own, 0, &[("login", "new", 20), ("mine", "kept", 5)]) {
            return;
        }
        signed_in(&other, 0, &[("login", "old", 10)]);
        let tabs = own.join("Default").join("Sessions");
        fs::create_dir_all(&tabs).unwrap();

        // The only one starts as it would without Sniper.
        assert!(!share_sign_ins(&[own.clone()], &own).unwrap());
        assert!(tabs.exists());

        // Else it would lose those that end with the browser, which the
        // others were given.
        assert!(share_sign_ins(&[own.clone(), other], &own).unwrap());

        assert_eq!(cookies_of(&own), "login=new mine=kept");
        assert!(!tabs.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_browser_set_to_continue_where_it_left_off_keeps_its_tabs() {
        let (root, main, session) = sign_in_profiles();
        let default = session.join("Default");
        for (at_start, kept) in [(1, true), (5, false)] {
            fs::write(
                default.join("Preferences"),
                format!(r#"{{"session":{{"restore_on_startup":{at_start}}}}}"#),
            )
            .unwrap();

            assert!(copy_sign_ins(&main, &session).unwrap());

            assert_eq!(default.join("Sessions").exists(), kept, "{at_start}");
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    mod spawn {
        use super::*;
        use std::os::unix::fs::PermissionsExt;
        use std::time::SystemTime;

        const PROXY: &str = "127.0.0.1:18890";

        struct Fixture {
            dir: PathBuf,
            cert: Vec<u8>,
        }

        impl Fixture {
            fn new() -> Self {
                let dir = std::env::temp_dir().join(format!("sniper-browser-{}", Uuid::new_v4()));
                fs::create_dir_all(&dir).unwrap();
                let key = rcgen::KeyPair::generate().unwrap();
                let cert = rcgen::CertificateParams::new(vec!["ca.example".to_string()])
                    .unwrap()
                    .self_signed(&key)
                    .unwrap();
                Self {
                    dir,
                    cert: cert.der().as_ref().to_vec(),
                }
            }

            fn script(&self, body: &str) -> PathBuf {
                let path = self.dir.join(format!("fake-browser-{}", Uuid::new_v4()));
                fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
                path
            }

            // A browser that stays open for exactly as long as the test does. A fixed
            // `sleep` made these tests depend on the loop finishing before it ended,
            // which a loaded machine does not guarantee.
            fn open_browser(&self, before: &str) -> PathBuf {
                self.script(&format!(
                    "{before}\nwhile [ -d '{}' ]; do sleep 0.05; done",
                    self.dir.display()
                ))
            }

            fn profile(&self, name: &str) -> PathBuf {
                self.dir.join("browser-profiles").join(name)
            }

            fn ctx(&self) -> LaunchContext<'_> {
                self.build(PROXY, Duration::from_secs(30), Duration::from_millis(50))
            }

            // The waits only cost time when the thing they wait for never happens,
            // so a test that expects it gets a generous limit and only the tests for
            // "never happens" use a short one. Short limits everywhere failed under
            // parallel load, and so did five seconds for the DevTools port while the
            // whole suite ran. The startup settle is zero so a second launch is a
            // handoff unless a test is about the settle itself.
            fn build(
                &self,
                proxy: &str,
                devtools_wait: Duration,
                early_exit_probe: Duration,
            ) -> LaunchContext<'_> {
                LaunchContext {
                    data_dir: &self.dir,
                    proxy_addr: proxy.parse().unwrap(),
                    cert_der: &self.cert,
                    devtools_wait,
                    early_exit_probe,
                    startup_settle: Duration::ZERO,
                    preferred: None,
                    session: None,
                    main_proxy_addr: proxy.parse().unwrap(),
                    share_sign_ins: false,
                }
            }
        }

        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.dir);
            }
        }

        // Generous because it only costs time when the file never comes: a two-second
        // limit failed once right after a compile, when the machine was busy.
        async fn wait_for(path: &Path) -> String {
            for _ in 0..1_500 {
                if let Ok(text) = fs::read_to_string(path) {
                    if !text.is_empty() {
                        return text;
                    }
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            panic!("{} never appeared", path.display());
        }

        // Written to a temporary name and renamed, so `wait_for` never reads a file
        // the script is still part-way through writing. Reading at the first
        // non-empty moment saw only some of the arguments under full-suite load.
        fn recording_script(out: &Path) -> String {
            format!(
                "printf '%s\\n' \"$@\" > '{out}.tmp' && mv '{out}.tmp' '{out}'",
                out = out.display()
            )
        }

        fn age_directory(dir: &Path, seconds: u64) {
            fs::File::open(dir)
                .unwrap()
                .set_modified(SystemTime::now() - Duration::from_secs(seconds))
                .unwrap();
        }

        fn write_record(profile: &Path, owner: &Owner) {
            fs::create_dir_all(profile).unwrap();
            write_owner(profile, owner).unwrap();
        }

        fn this_process(proxy: &str, devtools_port: bool) -> Owner {
            Owner {
                pid: std::process::id(),
                exe: std::env::current_exe().unwrap(),
                proxy: proxy.to_string(),
                devtools_port,
                started: None,
            }
        }

        // A real browser cannot run in a test, so a script records what it was
        // handed. What matters is that the argv is what the browser would need.
        #[tokio::test]
        async fn the_browser_is_started_with_the_proxy_the_ca_hash_and_a_private_profile() {
            let fixture = Fixture::new();
            let out = fixture.dir.join("argv.txt");
            // Open for the whole test: the record exists only while the browser does.
            let exe = fixture.open_browser(&recording_script(&out));

            let launched = launch_at(
                &fixture.ctx(),
                BrowserKind::Chrome,
                &exe,
                LaunchRequest {
                    url: Some("https://example.com".to_string()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

            let argv = wait_for(&out).await;
            let profile = fixture.profile("chrome");
            assert!(argv.contains(&format!("--user-data-dir={}", profile.display())));
            assert!(argv.contains("--proxy-server=127.0.0.1:18890"));
            assert!(argv.contains("--ignore-certificate-errors-spki-list="));
            assert!(argv.trim_end().ends_with("https://example.com/"));
            assert_eq!(launched.browser, "chrome");
            assert!(launched.control.is_none(), "no agent asked, so no port");
            assert!(!launched.reused);
            assert!(launched.hint.as_deref().unwrap().contains("agent"));
            let mode = fs::metadata(&profile).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "the profile holds logged-in sessions");
            assert!(
                profile.join(LAUNCH_LOG).exists(),
                "stderr needs somewhere to go"
            );
            assert_eq!(
                read_owner(&profile).map(|owner| owner.pid),
                Some(launched.pid)
            );
            assert!(
                !profile.join(format!("{OWNER_FILE}.tmp")).exists(),
                "the record is renamed into place, not left beside it"
            );
        }

        // The browser reads its theme when it starts, so the colour must be in
        // the profile before then: the fake browser copies what it finds.
        #[tokio::test]
        async fn a_new_browser_wears_the_colour_of_the_port_it_sends_to() {
            let fixture = Fixture::new();
            let prefs = fixture.profile("ego").join("Default").join("Preferences");
            let seen = fixture.dir.join("seen.json");
            let exe = fixture.open_browser(&format!(
                "cp '{prefs}' '{seen}.tmp' && mv '{seen}.tmp' '{seen}'",
                prefs = prefs.display(),
                seen = seen.display()
            ));

            launch_at(
                &fixture.ctx(),
                BrowserKind::Ego,
                &exe,
                LaunchRequest::default(),
            )
            .await
            .unwrap();

            let seen: serde_json::Value = serde_json::from_str(&wait_for(&seen).await).unwrap();
            assert_eq!(seen["browser"]["theme"]["user_color2"], argb(GREEN));
        }

        fn argb(color: u32) -> i32 {
            (0xff00_0000 | color) as i32
        }

        // 18890 and 18898 share a colour by number; the third browser is a
        // second one of the first session.
        #[tokio::test]
        async fn browsers_open_at_once_wear_one_colour_for_each_session() {
            let fixture = Fixture::new();
            let exe = fixture.open_browser("");
            for (kind, proxy) in [
                (BrowserKind::Chrome, "127.0.0.1:18890"),
                (BrowserKind::Brave, "127.0.0.1:18898"),
                (BrowserKind::Edge, "127.0.0.1:18890"),
            ] {
                let ctx = fixture.build(proxy, Duration::from_secs(30), Duration::from_millis(50));
                launch_at(&ctx, kind, &exe, LaunchRequest::default())
                    .await
                    .unwrap();
            }

            let color =
                |name| painted(&fixture.profile(name))["browser"]["theme"]["user_color2"].clone();
            assert_eq!(color("chrome"), argb(GREEN));
            assert_eq!(color("brave"), argb(PINK));
            assert_eq!(color("edge"), argb(GREEN));
        }

        // The case that made a plain "already open" refusal wrong: on macOS closing
        // the last window leaves the browser process running, so pressing the button
        // again is a request for a new window in it, not an error.
        #[tokio::test]
        async fn a_second_launch_with_the_same_settings_reuses_the_running_browser() {
            let fixture = Fixture::new();
            let exe = fixture.open_browser("");

            let first = launch_at(
                &fixture.ctx(),
                BrowserKind::Brave,
                &exe,
                LaunchRequest::default(),
            )
            .await
            .unwrap();
            let second = launch_at(
                &fixture.ctx(),
                BrowserKind::Brave,
                &exe,
                LaunchRequest::default(),
            )
            .await
            .unwrap();
            assert!(second.reused);
            assert_eq!(second.pid, first.pid);
            assert!(second.warnings.is_empty(), "{:?}", second.warnings);

            // A different browser has its own profile and is independent.
            let edge = launch_at(
                &fixture.ctx(),
                BrowserKind::Edge,
                &exe,
                LaunchRequest::default(),
            )
            .await
            .unwrap();
            assert!(!edge.reused);
        }

        // Two requests in quick succession are one intent. Starting the binary again
        // while the first is still opening its window can win Chromium's startup
        // race, and the browser that results is one nothing tracks.
        #[tokio::test]
        async fn a_launch_while_the_browser_is_still_starting_does_not_start_another() {
            let fixture = Fixture::new();
            let calls = fixture.dir.join("calls.txt");
            let exe = fixture.open_browser(&format!("echo started >> '{}'", calls.display()));
            let mut ctx = fixture.ctx();
            ctx.startup_settle = Duration::from_secs(30);

            let first = launch_at(&ctx, BrowserKind::Chromium, &exe, LaunchRequest::default())
                .await
                .unwrap();
            let second = launch_at(&ctx, BrowserKind::Chromium, &exe, LaunchRequest::default())
                .await
                .unwrap();
            assert!(second.reused);
            assert_eq!(second.pid, first.pid);

            wait_for(&calls).await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert_eq!(
                fs::read_to_string(&calls).unwrap().lines().count(),
                1,
                "the second request started nothing"
            );
        }

        // The answer named the page as opened, and nothing had opened it.
        #[tokio::test]
        async fn a_page_asked_for_while_the_browser_starts_is_opened_once_it_has_settled() {
            let fixture = Fixture::new();
            let calls = fixture.dir.join("calls.txt");
            let exe = fixture.open_browser(&format!(
                "for page; do :; done; echo \"$page\" >> '{}'",
                calls.display()
            ));
            let mut ctx = fixture.ctx();
            ctx.startup_settle = Duration::from_millis(1500);
            let page = |name: &str| LaunchRequest {
                url: Some(format!("https://example.com/{name}")),
                ..LaunchRequest::default()
            };

            let started = std::time::Instant::now();
            let first = launch_at(&ctx, BrowserKind::Chromium, &exe, page("a"))
                .await
                .unwrap();
            let second = launch_at(&ctx, BrowserKind::Chromium, &exe, page("b"))
                .await
                .unwrap();
            assert!(second.reused);
            assert_eq!(second.pid, first.pid);

            for _ in 0..1_500 {
                if fs::read_to_string(&calls).is_ok_and(|text| text.lines().count() == 2) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            // In either order: on a busy machine the first script writes late.
            let opened = fs::read_to_string(&calls).unwrap();
            let mut opened: Vec<_> = opened.lines().collect();
            opened.sort_unstable();
            assert_eq!(opened, ["https://example.com/a", "https://example.com/b"]);
            assert!(
                started.elapsed() > ctx.startup_settle,
                "not while the first window opens"
            );
        }

        // A reused launch is a full browser process until it hands over and exits,
        // so a loop of requests must not be able to start an unbounded number.
        #[tokio::test]
        async fn windows_opening_in_one_browser_are_capped() {
            let fixture = Fixture::new();
            let exe = fixture.open_browser("");
            launch_at(
                &fixture.ctx(),
                BrowserKind::Brave,
                &exe,
                LaunchRequest::default(),
            )
            .await
            .unwrap();
            for _ in 0..MAX_HANDOFFS_PER_PROFILE {
                let again = launch_at(
                    &fixture.ctx(),
                    BrowserKind::Brave,
                    &exe,
                    LaunchRequest::default(),
                )
                .await
                .unwrap();
                assert!(again.reused);
            }
            let over = launch_at(
                &fixture.ctx(),
                BrowserKind::Brave,
                &exe,
                LaunchRequest::default(),
            )
            .await;
            assert!(matches!(over, Err(LaunchError::TooMany(_))), "{over:?}");
        }

        // The running browser has its stderr on this file. Reopening it to truncate
        // would wipe what the browser printed and leave its later writes at a stale
        // offset.
        #[tokio::test]
        async fn a_reused_launch_leaves_the_running_browsers_log_alone() {
            let fixture = Fixture::new();
            let exe = fixture.open_browser("echo 'printed at startup' >&2");
            launch_at(
                &fixture.ctx(),
                BrowserKind::Edge,
                &exe,
                LaunchRequest::default(),
            )
            .await
            .unwrap();
            let log = fixture.profile("edge").join(LAUNCH_LOG);
            assert!(wait_for(&log).await.contains("printed at startup"));

            let again = launch_at(
                &fixture.ctx(),
                BrowserKind::Edge,
                &exe,
                LaunchRequest::default(),
            )
            .await
            .unwrap();
            assert!(again.reused);
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert!(fs::read_to_string(&log)
                .unwrap()
                .contains("printed at startup"));
        }

        // Chromium ignores a second launch's switches, so reusing a browser that was
        // wired differently would look like success and capture nothing.
        #[tokio::test]
        async fn a_second_launch_wired_differently_is_refused_with_the_reason() {
            let fixture = Fixture::new();
            let exe = fixture.open_browser("");
            let first = launch_at(
                &fixture.ctx(),
                BrowserKind::Chromium,
                &exe,
                LaunchRequest::default(),
            )
            .await
            .unwrap();

            let other_proxy = fixture.build(
                "127.0.0.1:18891",
                Duration::from_secs(5),
                Duration::from_millis(50),
            );
            let refused = launch_at(
                &other_proxy,
                BrowserKind::Chromium,
                &exe,
                LaunchRequest::default(),
            )
            .await;
            assert!(
                matches!(&refused, Err(LaunchError::AlreadyRunning { pid, detail })
                    if *pid == first.pid && detail.contains("18890")),
                "{refused:?}"
            );
        }

        // The port file is how a running browser's DevTools port is found. A launch
        // that is going to be refused must not have deleted it on the way.
        #[tokio::test]
        async fn a_refused_launch_leaves_the_running_browsers_port_file_alone() {
            let fixture = Fixture::new();
            let exe = fixture.open_browser("");
            launch_at(
                &fixture.ctx(),
                BrowserKind::Brave,
                &exe,
                LaunchRequest::default(),
            )
            .await
            .unwrap();
            let port_file = fixture.profile("brave").join("DevToolsActivePort");
            fs::write(&port_file, "5555\n/devtools/browser/keep\n").unwrap();

            let refused = launch_at(
                &fixture.ctx(),
                BrowserKind::Brave,
                &exe,
                LaunchRequest {
                    agent: true,
                    ..Default::default()
                },
            )
            .await;
            assert!(
                matches!(&refused, Err(LaunchError::AlreadyRunning { detail, .. })
                    if detail.contains("DevTools")),
                "{refused:?}"
            );
            assert_eq!(
                fs::read_to_string(&port_file).unwrap(),
                "5555\n/devtools/browser/keep\n"
            );
        }

        // After Sniper restarts its in-memory list is empty, but the browser it
        // started is still open. The record in the profile is how it is recognised.
        #[tokio::test]
        async fn a_browser_left_by_an_earlier_sniper_is_recognised_from_its_record() {
            let fixture = Fixture::new();
            let exe = fixture.script("exit 0");
            write_record(&fixture.profile("chrome"), &this_process(PROXY, false));

            let reused = launch_at(
                &fixture.ctx(),
                BrowserKind::Chrome,
                &exe,
                LaunchRequest::default(),
            )
            .await
            .unwrap();
            assert!(reused.reused);
            assert_eq!(reused.pid, std::process::id());

            let moved = fixture.build(
                "127.0.0.1:18891",
                Duration::from_secs(5),
                Duration::from_millis(50),
            );
            let refused =
                launch_at(&moved, BrowserKind::Chrome, &exe, LaunchRequest::default()).await;
            assert!(
                matches!(&refused, Err(LaunchError::AlreadyRunning { detail, .. })
                    if detail.contains("18890")),
                "{refused:?}"
            );
        }

        // A record is not proof of a browser: the pid may have been recycled. One
        // that no longer runs the recorded executable must not refuse the profile.
        #[tokio::test]
        async fn a_record_for_a_process_that_is_gone_is_ignored() {
            let fixture = Fixture::new();
            let exe = fixture.open_browser("");
            let mut gone = std::process::Command::new("sh")
                .args(["-c", "exit 0"])
                .spawn()
                .unwrap();
            gone.wait().unwrap();
            let stale = Owner {
                pid: gone.id(),
                exe: PathBuf::from("/bin/sh"),
                proxy: "127.0.0.1:9".to_string(),
                devtools_port: false,
                started: None,
            };
            write_record(&fixture.profile("edge"), &stale);

            let launched = launch_at(
                &fixture.ctx(),
                BrowserKind::Edge,
                &exe,
                LaunchRequest::default(),
            )
            .await
            .unwrap();
            assert!(!launched.reused);
            assert_ne!(launched.pid, stale.pid);
            assert_eq!(
                read_owner(&fixture.profile("edge")).map(|owner| owner.pid),
                Some(launched.pid),
                "the stale record is replaced by this launch's"
            );
        }

        #[tokio::test]
        async fn old_throwaway_profiles_are_swept_but_live_and_recent_ones_are_kept() {
            let fixture = Fixture::new();
            let exe = fixture.script("exit 0");
            let root = fixture.dir.join("browser-profiles");
            let orphan = root.join("fresh-orphan");
            let recent = root.join("fresh-recent");
            let running = root.join("fresh-running");
            let persistent = root.join("chrome");
            for dir in [&orphan, &recent, &running, &persistent] {
                fs::create_dir_all(dir.join("Default")).unwrap();
            }
            write_record(&running, &this_process(PROXY, false));
            for dir in [&orphan, &running, &persistent] {
                age_directory(dir, 3600);
            }

            launch_at(
                &fixture.ctx(),
                BrowserKind::Edge,
                &exe,
                LaunchRequest::default(),
            )
            .await
            .unwrap();

            assert!(
                !orphan.exists(),
                "an abandoned throwaway profile is removed"
            );
            assert!(
                recent.exists(),
                "one this young may belong to a launch in flight"
            );
            assert!(running.exists(), "its browser is still running");
            assert!(
                persistent.exists(),
                "only throwaway profiles are ever swept"
            );
        }

        // Persistent profiles are bounded by the number of browsers, so only
        // throwaway ones count. Otherwise eight of them would answer "too many" to
        // the button, which opens a persistent profile.
        #[tokio::test]
        async fn throwaway_browsers_are_capped_without_locking_out_the_persistent_one() {
            let fixture = Fixture::new();
            let exe = fixture.open_browser("");
            let fresh = || LaunchRequest {
                fresh: true,
                ..Default::default()
            };
            for _ in 0..MAX_LIVE_BROWSERS {
                launch_at(&fixture.ctx(), BrowserKind::Chromium, &exe, fresh())
                    .await
                    .unwrap();
            }
            let refused = launch_at(&fixture.ctx(), BrowserKind::Chromium, &exe, fresh()).await;
            assert!(
                matches!(&refused, Err(LaunchError::TooMany(message)) if message.contains("quit")),
                "{refused:?}"
            );
            let directories = fs::read_dir(fixture.dir.join("browser-profiles"))
                .unwrap()
                .count();
            assert_eq!(
                directories, MAX_LIVE_BROWSERS,
                "the refused launch left no profile behind"
            );

            let persistent = launch_at(
                &fixture.ctx(),
                BrowserKind::Chromium,
                &exe,
                LaunchRequest::default(),
            )
            .await;
            assert!(persistent.is_ok(), "{persistent:?}");
        }

        #[tokio::test]
        async fn a_browser_that_exits_at_once_is_reported_with_what_it_printed() {
            let fixture = Fixture::new();
            let dies = fixture.script("echo 'cannot write the profile' >&2; exit 3");
            // A generous probe costs nothing: the exit is seen and reported at once.
            let ctx = fixture.build(PROXY, Duration::from_secs(30), Duration::from_secs(30));

            let launched = launch_at(&ctx, BrowserKind::Chrome, &dies, LaunchRequest::default())
                .await
                .unwrap();
            assert_eq!(launched.warnings.len(), 1, "{:?}", launched.warnings);
            assert!(launched.warnings[0].contains("ended within"));
            assert!(
                launched.warnings[0].contains("cannot write the profile"),
                "the warning carries the output itself: {:?}",
                launched.warnings
            );
            assert!(
                launched.warnings[0].contains(LAUNCH_LOG),
                "a persistent profile keeps its log"
            );
            let log = fs::read_to_string(fixture.profile("chrome").join(LAUNCH_LOG)).unwrap();
            assert!(log.contains("cannot write the profile"), "{log}");

            // Asking for a DevTools port must not sit out the whole wait for a
            // browser that is already gone.
            let started = std::time::Instant::now();
            let quick = launch_at(
                &fixture.build(PROXY, Duration::from_secs(60), Duration::from_millis(50)),
                BrowserKind::Edge,
                &dies,
                LaunchRequest {
                    agent: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            assert!(
                started.elapsed() < Duration::from_secs(30),
                "waited out the DevTools limit"
            );
            assert!(quick.warnings[0].contains("exited"), "{:?}", quick.warnings);
            assert!(quick.control.is_none());
        }

        // A throwaway profile is deleted the moment its browser dies, log included,
        // so the warning cannot point at it. The output has to travel in the warning.
        #[tokio::test]
        async fn a_throwaway_browser_that_fails_still_reports_why() {
            let fixture = Fixture::new();
            let dies = fixture.script("echo 'unknown flag' >&2; exit 2");
            let ctx = fixture.build(PROXY, Duration::from_secs(30), Duration::from_secs(30));

            let launched = launch_at(
                &ctx,
                BrowserKind::Chromium,
                &dies,
                LaunchRequest {
                    fresh: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            assert_eq!(launched.warnings.len(), 1, "{:?}", launched.warnings);
            assert!(
                launched.warnings[0].contains("unknown flag"),
                "{:?}",
                launched.warnings
            );
            assert!(
                !launched.warnings[0].contains(LAUNCH_LOG),
                "it must not name a file that is about to be deleted"
            );
            for _ in 0..1_500 {
                if !Path::new(&launched.profile_dir).exists() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            panic!("the throwaway profile was left behind");
        }

        #[tokio::test]
        async fn a_failed_start_of_a_throwaway_browser_leaves_no_profile_behind() {
            let fixture = Fixture::new();
            let not_executable = fixture.dir.join("not-a-program");
            fs::write(&not_executable, "text").unwrap();

            let result = launch_at(
                &fixture.ctx(),
                BrowserKind::Chromium,
                &not_executable,
                LaunchRequest {
                    fresh: true,
                    ..Default::default()
                },
            )
            .await;
            assert!(matches!(result, Err(LaunchError::Failed(_))), "{result:?}");
            let leftovers = fs::read_dir(fixture.dir.join("browser-profiles"))
                .map(|entries| entries.count())
                .unwrap_or(0);
            assert_eq!(leftovers, 0);
        }

        // No browser or credentials: the fixture writes an ordinary sentinel in
        // its selected user data directory, then exits. A second launch must see
        // the same bytes after the watcher has forgotten the first process.
        #[tokio::test]
        async fn aside_and_ego_keep_their_saved_profile_after_exit_and_relaunch() {
            for kind in [BrowserKind::Aside, BrowserKind::Ego] {
                let fixture = Fixture::new();
                let profile = fixture.profile(kind.name());
                let out = fixture.dir.join("profile-visits.txt");
                let exe = fixture.script(&format!(
                    "for a in \"$@\"; do case \"$a\" in --user-data-dir=*) d=\"${{a#--user-data-dir=}}\";; esac; done\n\
                     mkdir -p \"$d/Default\"\n\
                     if [ -f \"$d/Default/synthetic-state.txt\" ]; then\n\
                       cat \"$d/Default/synthetic-state.txt\" >> '{out}'\n\
                     else\n\
                       printf 'synthetic-state\\n' > \"$d/Default/synthetic-state.txt\"\n\
                       printf 'created\\n' >> '{out}'\n\
                     fi",
                    out = out.display()
                ));
                let mut names = Vec::new();
                for _ in 0..2 {
                    let launched = launch_at(&fixture.ctx(), kind, &exe, LaunchRequest::default())
                        .await
                        .unwrap();
                    assert_eq!(Path::new(&launched.profile_dir), profile);
                    assert!(!launched.fresh);
                    assert!(!launched.reused, "the previous fixture has exited");
                    names.push(
                        kind.driver()
                            .server_name(18890, Path::new(&launched.profile_dir)),
                    );
                    wait_for_profile_release(&profile).await;
                    assert_eq!(
                        fs::read_to_string(profile.join("Default/synthetic-state.txt")).unwrap(),
                        "synthetic-state\n"
                    );
                }
                assert_eq!(names[0], names[1], "ego's instance name is stable too");
                assert_eq!(
                    fs::read_to_string(out).unwrap(),
                    "created\nsynthetic-state\n"
                );

                // A deliberate clean launch gets its own directory and its cleanup
                // must not erase the saved profile that will be used next time.
                let fresh = launch_at(
                    &fixture.ctx(),
                    kind,
                    &exe,
                    LaunchRequest {
                        fresh: true,
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
                assert!(fresh.fresh);
                assert_ne!(Path::new(&fresh.profile_dir), profile);
                for _ in 0..1_500 {
                    if !Path::new(&fresh.profile_dir).exists() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                assert!(!Path::new(&fresh.profile_dir).exists());
                assert_eq!(
                    fs::read_to_string(profile.join("Default/synthetic-state.txt")).unwrap(),
                    "synthetic-state\n"
                );
            }
        }

        async fn wait_for_profile_release(profile: &Path) {
            for _ in 0..1_500 {
                let registered = live_profiles()
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .contains_key(profile);
                if !registered && !profile.join(OWNER_FILE).exists() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            panic!("the synthetic browser did not release its profile");
        }

        #[tokio::test]
        async fn a_fresh_profile_is_unique_and_removed_when_the_browser_exits() {
            let fixture = Fixture::new();
            let exe = fixture.script("exit 0");

            let request = || LaunchRequest {
                fresh: true,
                ..Default::default()
            };
            let a = launch_at(&fixture.ctx(), BrowserKind::Chromium, &exe, request())
                .await
                .unwrap();
            let b = launch_at(&fixture.ctx(), BrowserKind::Chromium, &exe, request())
                .await
                .unwrap();
            assert_ne!(a.profile_dir, b.profile_dir);

            // A thread deletes each profile once its browser exits, and one that
            // ran for HANDOVER_MIN_LIFETIME first waits out a handover; under a
            // loaded test run that outlasts two seconds, so allow what
            // wait_for_profile_release does.
            for _ in 0..1_500 {
                if !Path::new(&a.profile_dir).exists() && !Path::new(&b.profile_dir).exists() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            panic!("fresh profiles were left behind");
        }

        #[tokio::test]
        async fn the_devtools_port_is_read_from_this_run_not_a_stale_file() {
            let fixture = Fixture::new();
            let profile = fixture.profile("chrome");
            fs::create_dir_all(&profile).unwrap();
            fs::write(
                profile.join("DevToolsActivePort"),
                "1111\n/devtools/browser/old\n",
            )
            .unwrap();

            let reports = fixture.open_browser(
                "for a in \"$@\"; do case \"$a\" in --user-data-dir=*) d=\"${a#--user-data-dir=}\";; esac; done\n\
                 printf '4242\\n/devtools/browser/new\\n' > \"$d/DevToolsActivePort\"",
            );
            let with_port = LaunchRequest {
                agent: true,
                ..Default::default()
            };
            let launched = launch_at(&fixture.ctx(), BrowserKind::Chrome, &reports, with_port)
                .await
                .unwrap();
            assert!(
                matches!(&launched.control, Some(Control::Cdp { endpoint })
                    if endpoint == "http://127.0.0.1:4242"),
                "{:?}",
                launched.control
            );

            // A browser that never reports a port yields a warning, not a stale value.
            let silent = fixture.open_browser("");
            let launched = launch_at(
                &fixture.build(PROXY, Duration::from_millis(300), Duration::from_millis(50)),
                BrowserKind::Edge,
                &silent,
                LaunchRequest {
                    agent: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            assert!(launched.control.is_none());
            assert_eq!(launched.warnings.len(), 1);
        }

        // The proxy refuses these to another machine for as long as the browser runs.
        #[tokio::test]
        async fn the_ports_a_launched_browser_is_driven_through_are_known_while_it_runs() {
            let fixture = Fixture::new();
            let reports = fixture.open_browser(
                "for a in \"$@\"; do case \"$a\" in --user-data-dir=*) d=\"${a#--user-data-dir=}\";; esac; done\n\
                 printf '47123\\n/devtools/browser/x\\n' > \"$d/DevToolsActivePort\"",
            );
            let with_port = LaunchRequest {
                agent: true,
                ..Default::default()
            };
            let launched = launch_at(&fixture.ctx(), BrowserKind::Chromium, &reports, with_port)
                .await
                .unwrap();
            assert!(launched.control.is_some(), "{:?}", launched.warnings);
            // Aside's extension calls the daemon every Aside on the machine shares.
            let aside = fixture.open_browser("");
            launch_at(
                &fixture.ctx(),
                BrowserKind::Aside,
                &aside,
                LaunchRequest::default(),
            )
            .await
            .unwrap();
            let ports = driver_ports();
            assert!(ports.contains(&47123), "{ports:?}");
            assert!(ports.contains(&21420), "{ports:?}");

            drop(fixture);
            for _ in 0..1_500 {
                if !driver_ports().contains(&47123) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            panic!("the port of a browser that exited is still listed");
        }

        // No thread could be started for the watcher, so the browser runs and
        // nothing waits on it. It is driven through its ports all the same.
        #[tokio::test]
        async fn the_ports_of_a_browser_nothing_watches_are_guarded() {
            let fixture = Fixture::new();
            let guarded = |name: &str| {
                driver_ports_by_profile()
                    .lock()
                    .unwrap()
                    .get(&fixture.profile(name))
                    .cloned()
            };

            // The daemon Aside calls is guarded before the browser starts.
            let aside = fixture.open_browser("");
            WATCHER_CANNOT_START.set(true);
            let launched = launch_at(
                &fixture.ctx(),
                BrowserKind::Aside,
                &aside,
                LaunchRequest::default(),
            )
            .await
            .unwrap();
            assert!(
                launched
                    .warnings
                    .iter()
                    .any(|warning| warning.contains("could not watch")),
                "{:?}",
                launched.warnings
            );
            assert_eq!(guarded("aside"), Some(vec![21420]));

            // A DevTools port is known only once the browser has reported it.
            let reports = fixture.open_browser(
                "for a in \"$@\"; do case \"$a\" in --user-data-dir=*) d=\"${a#--user-data-dir=}\";; esac; done\n\
                 printf '47321\\n/devtools/browser/x\\n' > \"$d/DevToolsActivePort\"",
            );
            WATCHER_CANNOT_START.set(true);
            let launched = launch_at(
                &fixture.ctx(),
                BrowserKind::Chromium,
                &reports,
                LaunchRequest {
                    agent: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            assert!(launched.control.is_some(), "{:?}", launched.warnings);
            assert_eq!(guarded("chromium"), Some(vec![47321]));

            // No watcher forgets them when these browsers end.
            forget_driver_ports(&fixture.profile("aside"));
            forget_driver_ports(&fixture.profile("chromium"));
        }

        // Neo writes the port down before its server starts, and the server can fail to
        // start, so the endpoint is only handed out once something answers there.
        #[tokio::test]
        async fn browseros_neo_hands_out_the_mcp_port_of_a_server_that_answers() {
            let fixture = Fixture::new();
            let profile = fixture.profile("browseros-neo");
            fs::create_dir_all(profile.join(".browseros")).unwrap();
            fs::write(
                profile.join(".browseros/config.json"),
                r#"{"ports":{"server":1111}}"#,
            )
            .unwrap();
            let server = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let port = server.local_addr().unwrap().port();
            let writes = |port: u16| {
                fixture.open_browser(&format!(
                    "for a in \"$@\"; do case \"$a\" in --user-data-dir=*) d=\"${{a#--user-data-dir=}}\";; esac; done\n\
                     mkdir -p \"$d/.browseros\"\n\
                     printf '{{\"ports\":{{\"server\":{port}}}}}' > \"$d/.browseros/config.json\""
                ))
            };

            let reports = writes(port);
            let agent = || LaunchRequest {
                agent: true,
                ..Default::default()
            };
            let launched = launch_at(&fixture.ctx(), BrowserKind::BrowserosNeo, &reports, agent())
                .await
                .unwrap();
            let expected = format!("http://127.0.0.1:{port}/mcp");
            assert!(
                matches!(&launched.control, Some(Control::BrowserosMcp { endpoint })
                    if *endpoint == expected),
                "{:?}",
                launched.control
            );
            assert!(launched.hint.is_none(), "{:?}", launched.hint);

            // A plain open of the same browser is another window in it, and says the
            // endpoint is there for an agent open to fetch.
            let window = launch_at(
                &fixture.ctx(),
                BrowserKind::BrowserosNeo,
                &reports,
                LaunchRequest::default(),
            )
            .await
            .unwrap();
            assert!(window.reused && window.control.is_none());
            assert!(
                window
                    .hint
                    .as_deref()
                    .is_some_and(|hint| hint.contains("already has an MCP endpoint")),
                "{:?}",
                window.hint
            );

            // A server that never starts leaves a warning, not an address nobody answers.
            let closed = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let dead_port = closed.local_addr().unwrap().port();
            drop(closed);
            let dead = launch_at(
                &fixture.build(PROXY, Duration::from_millis(300), Duration::from_millis(50)),
                BrowserKind::BrowserosNeo,
                &writes(dead_port),
                LaunchRequest {
                    fresh: true,
                    ..agent()
                },
            )
            .await
            .unwrap();
            assert!(dead.control.is_none(), "{:?}", dead.control);
            assert!(
                dead.warnings
                    .iter()
                    .any(|warning| warning.contains("did not report an MCP endpoint")),
                "{:?}",
                dead.warnings
            );
            drop(server);
        }

        // For ego the name exists before the process does, so `control` has to be
        // withheld when the process turns out to have ended, or an agent is sent to a
        // command against an instance that is not there.
        #[tokio::test]
        async fn a_browser_that_ended_at_once_hands_out_no_control_whatever_its_driver() {
            let fixture = Fixture::new();
            let dies = fixture.script("echo 'cannot start' >&2; exit 2");
            let ctx = fixture.build(PROXY, Duration::from_secs(30), Duration::from_secs(30));

            let ego = launch_at(&ctx, BrowserKind::Ego, &dies, LaunchRequest::default())
                .await
                .unwrap();
            assert!(ego.control.is_none(), "{:?}", ego.control);
            assert!(
                ego.hint.as_deref().unwrap().contains("ended"),
                "{:?}",
                ego.hint
            );
            assert!(
                ego.warnings[0].contains("cannot start"),
                "{:?}",
                ego.warnings
            );

            let chrome = launch_at(
                &ctx,
                BrowserKind::Chrome,
                &dies,
                LaunchRequest {
                    agent: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            assert!(chrome.control.is_none());
            assert!(chrome.hint.as_deref().unwrap().contains("ended"));
        }

        // Asking again is refused while the browser runs, so the hint has to say what
        // actually works, not just "open again".
        #[tokio::test]
        async fn the_hint_states_what_getting_control_takes() {
            let fixture = Fixture::new();
            let exe = fixture.open_browser("");

            let plain = launch_at(
                &fixture.ctx(),
                BrowserKind::Edge,
                &exe,
                LaunchRequest::default(),
            )
            .await
            .unwrap();
            let hint = plain.hint.unwrap();
            assert!(hint.contains("quit") && hint.contains("fresh"), "{hint}");

            // The advice must be true: opening again with agent really is refused.
            let again = launch_at(
                &fixture.ctx(),
                BrowserKind::Edge,
                &exe,
                LaunchRequest {
                    agent: true,
                    ..Default::default()
                },
            )
            .await;
            assert!(
                matches!(again, Err(LaunchError::AlreadyRunning { .. })),
                "{again:?}"
            );

            // ...and the fresh alternative it names really works. This browser never
            // reports a port, so the wait for one is short.
            let fresh = launch_at(
                &fixture.build(PROXY, Duration::from_millis(300), Duration::from_millis(50)),
                BrowserKind::Edge,
                &exe,
                LaunchRequest {
                    agent: true,
                    fresh: true,
                    ..Default::default()
                },
            )
            .await;
            assert!(fresh.is_ok(), "{fresh:?}");
        }

        // A plain open of a browser an earlier agent open gave a port is not the same
        // case as one with no port, and the hint must not claim otherwise.
        #[tokio::test]
        async fn a_plain_open_of_a_browser_that_already_has_a_port_says_so() {
            let fixture = Fixture::new();
            let exe = fixture.open_browser(
                "for a in \"$@\"; do case \"$a\" in --user-data-dir=*) d=\"${a#--user-data-dir=}\";; esac; done\n\
                 printf '4242\\n/devtools/browser/x\\n' > \"$d/DevToolsActivePort\"",
            );
            let with_agent = launch_at(
                &fixture.ctx(),
                BrowserKind::Brave,
                &exe,
                LaunchRequest {
                    agent: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            assert!(with_agent.control.is_some());

            let plain = launch_at(
                &fixture.ctx(),
                BrowserKind::Brave,
                &exe,
                LaunchRequest::default(),
            )
            .await
            .unwrap();
            assert!(plain.reused && plain.control.is_none());
            let hint = plain.hint.unwrap();
            assert!(hint.contains("already has a DevTools port"), "{hint}");
        }

        #[test]
        fn a_record_written_under_the_earlier_field_name_still_reads() {
            let fixture = Fixture::new();
            let profile = fixture.profile("chrome");
            fs::create_dir_all(&profile).unwrap();
            fs::write(
                profile.join(OWNER_FILE),
                r#"{"pid":4242,"exe":"/x","proxy":"127.0.0.1:1","debug_port":true}"#,
            )
            .unwrap();
            let owner = read_owner(&profile).expect("the old field name is still understood");
            assert!(owner.devtools_port);
        }

        // ego is always given a name of its own and `agent` changes nothing for it:
        // there is no port to open. An agent is handed the same `control` either way.
        #[tokio::test]
        async fn ego_always_gets_a_name_of_its_own_and_agent_changes_nothing() {
            let fixture = Fixture::new();
            let out = fixture.dir.join("ego-argv.txt");
            let exe = fixture.open_browser(&recording_script(&out));

            let launched = launch_at(
                &fixture.ctx(),
                BrowserKind::Ego,
                &exe,
                LaunchRequest::default(),
            )
            .await
            .unwrap();
            assert_eq!(launched.driver, Driver::EgoCli);
            let expected = Driver::EgoCli
                .server_name(18890, &fixture.profile("ego"))
                .unwrap();
            assert!(wait_for(&out)
                .await
                .contains(&format!("--ego-server-name={expected}")));
            assert!(
                matches!(&launched.control, Some(Control::EgoCli { server_name, command })
                    if *server_name == expected
                        && command.contains(&format!("--ego-server-name={expected}"))),
                "{:?}",
                launched.control
            );
            assert!(launched.hint.is_none(), "control is already there");

            let with_agent = launch_at(
                &fixture.ctx(),
                BrowserKind::Ego,
                &exe,
                LaunchRequest {
                    agent: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            assert!(
                with_agent.reused,
                "same settings, so another window in the same ego"
            );
            assert!(matches!(with_agent.control, Some(Control::EgoCli { .. })));
        }

        // The DevTools port hands over the browser's sessions, and a proxy that
        // listens beyond loopback relays requests to local ports. The check sits
        // with the driver, which is what knows whether a port is opened.
        #[tokio::test]
        async fn a_devtools_port_is_withheld_while_the_proxy_listens_beyond_loopback() {
            let fixture = Fixture::new();
            let exe = fixture.open_browser("");
            let network = fixture.build(
                "0.0.0.0:18890",
                Duration::from_secs(5),
                Duration::from_millis(50),
            );

            let refused = launch_at(
                &network,
                BrowserKind::Chrome,
                &exe,
                LaunchRequest {
                    agent: true,
                    ..Default::default()
                },
            )
            .await;
            assert!(
                matches!(refused, Err(LaunchError::Forbidden(_))),
                "{refused:?}"
            );

            // No port is involved without an agent, or for a driver with no port.
            let plain =
                launch_at(&network, BrowserKind::Edge, &exe, LaunchRequest::default()).await;
            assert!(plain.is_ok(), "{plain:?}");
            let ego = launch_at(
                &network,
                BrowserKind::Ego,
                &exe,
                LaunchRequest {
                    agent: true,
                    ..Default::default()
                },
            )
            .await;
            assert!(ego.is_ok(), "{ego:?}");
            assert!(
                !fixture.profile("chrome").exists(),
                "nothing was started for the refused one"
            );
        }

        // A session with its own port has a browser of its own: pointed at that
        // port, and on a profile no other session's browser shares.
        #[tokio::test]
        async fn a_browser_for_a_session_uses_its_port_and_a_profile_of_its_own() {
            let fixture = Fixture::new();
            let out = fixture.dir.join("argv.txt");
            let exe = fixture.open_browser(&recording_script(&out));
            let session = Uuid::new_v4();
            let main: SocketAddr = PROXY.parse().unwrap();
            let ctx = fixture
                .build(
                    "127.0.0.1:18081",
                    Duration::from_secs(30),
                    Duration::from_millis(50),
                )
                .for_session(session, main);

            let launched = launch_at(&ctx, BrowserKind::Chrome, &exe, LaunchRequest::default())
                .await
                .unwrap();

            let profile = fixture
                .profile(&format!("session-{session}"))
                .join("chrome");
            let argv = wait_for(&out).await;
            assert!(argv.contains(&format!("--user-data-dir={}", profile.display())));
            assert!(argv.contains("--proxy-server=127.0.0.1:18081"));
            assert_eq!(launched.proxy, "127.0.0.1:18081");
            assert_eq!(launched.profile_dir, profile.display().to_string());
            assert!(
                !fixture.profile("chrome").exists(),
                "the shared profile belongs to the main listener's session"
            );

            // A throwaway profile stays a throwaway, on the session's port.
            let fresh = launch_at(
                &ctx,
                BrowserKind::Chrome,
                &exe,
                LaunchRequest {
                    fresh: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            assert!(
                fresh.profile_dir.contains("fresh-"),
                "{}",
                fresh.profile_dir
            );
            assert_eq!(fresh.proxy, "127.0.0.1:18081");
        }

        fn restores_last_session(argv: &str) -> bool {
            argv.lines().any(|arg| arg == "--restore-last-session")
        }

        #[tokio::test]
        async fn a_browser_starts_with_the_newest_sign_ins_of_its_kind_when_they_are_shared() {
            let fixture = Fixture::new();
            saved_sign_ins(&fixture.profile("chrome"), "main store", 300);
            let newest = saved_sign_ins(
                &fixture.profile("session-a").join("chrome"),
                "store of a",
                10,
            );
            let out = fixture.dir.join("argv.txt");
            let exe = fixture.open_browser(&recording_script(&out));
            let session = Uuid::new_v4();
            let mut ctx = fixture
                .build(
                    "127.0.0.1:18081",
                    Duration::from_secs(30),
                    Duration::from_millis(50),
                )
                .for_session(session, PROXY.parse().unwrap());
            ctx.share_sign_ins = true;

            let launched = launch_at(&ctx, BrowserKind::Chrome, &exe, LaunchRequest::default())
                .await
                .unwrap();

            let store = fixture
                .profile(&format!("session-{session}"))
                .join("chrome")
                .join("Default")
                .join("Cookies");
            let argv = wait_for(&out).await;
            // Chromium drops the cookies that end with the browser when it
            // starts, unless it restores the last session.
            assert!(restores_last_session(&argv), "{argv}");
            assert_eq!(fs::read_to_string(&store).unwrap(), "store of a");
            assert!(launched.sign_ins_copied);

            // A window opened in the running browser copies nothing: the browser
            // reads its cookies only when it starts, and they are in use now.
            fs::write(&newest, "newer store").unwrap();
            fs::remove_file(&out).unwrap();
            let again = launch_at(&ctx, BrowserKind::Chrome, &exe, LaunchRequest::default())
                .await
                .unwrap();
            assert!(again.reused);
            assert!(!again.sign_ins_copied);
            assert!(!restores_last_session(&wait_for(&out).await));
            assert_eq!(fs::read_to_string(&store).unwrap(), "store of a");
        }

        // The browser that saved its cookies last is often one that never signed
        // in: any page sets cookies.
        #[tokio::test]
        async fn a_sign_in_reaches_the_next_browser_whichever_saved_its_cookies_last() {
            let fixture = Fixture::new();
            if !signed_in(&fixture.profile("ego"), 300, &[("login", "main", 10)]) {
                return;
            }
            signed_in(
                &fixture.profile("session-a").join("ego"),
                5,
                &[("visits", "1", 50)],
            );
            let exe = fixture.open_browser("");
            let session = Uuid::new_v4();
            let mut ctx = fixture
                .build(
                    "127.0.0.1:18081",
                    Duration::from_secs(30),
                    Duration::from_millis(50),
                )
                .for_session(session, PROXY.parse().unwrap());
            ctx.share_sign_ins = true;

            let launched = launch_at(&ctx, BrowserKind::Ego, &exe, LaunchRequest::default())
                .await
                .unwrap();

            assert!(launched.sign_ins_copied);
            assert_eq!(launched.warnings, Vec::<String>::new());
            assert_eq!(
                cookies_of(&PathBuf::from(&launched.profile_dir)),
                "login=main visits=1"
            );
        }

        // The active session's browser is one of them.
        #[tokio::test]
        async fn the_main_browser_takes_a_sessions_newer_sign_ins() {
            let fixture = Fixture::new();
            saved_sign_ins(&fixture.profile("chrome"), "main store", 300);
            saved_sign_ins(
                &fixture.profile("session-a").join("chrome"),
                "store of a",
                10,
            );
            let out = fixture.dir.join("argv.txt");
            let exe = fixture.open_browser(&recording_script(&out));
            let mut ctx = fixture.ctx();
            ctx.share_sign_ins = true;

            let launched = launch_at(&ctx, BrowserKind::Chrome, &exe, LaunchRequest::default())
                .await
                .unwrap();

            assert!(launched.sign_ins_copied);
            assert!(restores_last_session(&wait_for(&out).await));
            assert_eq!(
                fs::read_to_string(fixture.profile("chrome").join("Default").join("Cookies"))
                    .unwrap(),
                "store of a"
            );
        }

        // A throwaway profile is clean on purpose, and a browser whose own
        // sign-ins are the newest keeps them.
        #[tokio::test]
        async fn sign_ins_are_copied_only_when_shared_newer_and_not_into_a_throwaway() {
            let fixture = Fixture::new();
            saved_sign_ins(&fixture.profile("chrome"), "main store", 0);
            let out = fixture.dir.join("argv.txt");
            let exe = fixture.open_browser(&recording_script(&out));
            let main: SocketAddr = PROXY.parse().unwrap();
            let for_session = |session| {
                fixture
                    .build(
                        "127.0.0.1:18081",
                        Duration::from_secs(30),
                        Duration::from_millis(50),
                    )
                    .for_session(session, main)
            };
            let unshared = Uuid::new_v4();
            let mut throwaway = for_session(Uuid::new_v4());
            throwaway.share_sign_ins = true;
            let mut main_ctx = fixture.ctx();
            main_ctx.share_sign_ins = true;

            for (ctx, fresh) in [
                (for_session(unshared), false),
                (throwaway, true),
                (main_ctx, false),
            ] {
                let _ = fs::remove_file(&out);
                let launched = launch_at(
                    &ctx,
                    BrowserKind::Chrome,
                    &exe,
                    LaunchRequest {
                        fresh,
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
                assert!(!launched.reused, "{}", launched.profile_dir);
                assert!(!launched.sign_ins_copied, "{}", launched.profile_dir);
                assert!(!restores_last_session(&wait_for(&out).await));
            }
            assert!(!fixture
                .profile(&format!("session-{unshared}"))
                .join("chrome")
                .join("Default")
                .join("Cookies")
                .exists());
        }

        // An agent tells the person which window to look at by its colour.
        #[tokio::test]
        async fn the_launch_says_which_colour_the_window_wears() {
            let fixture = Fixture::new();
            let exe = fixture.open_browser("");

            let first = launch_at(
                &fixture.ctx(),
                BrowserKind::Ego,
                &exe,
                LaunchRequest::default(),
            )
            .await
            .unwrap();
            let again = launch_at(
                &fixture.ctx(),
                BrowserKind::Ego,
                &exe,
                LaunchRequest::default(),
            )
            .await
            .unwrap();

            assert!(again.reused);
            for launched in [first, again] {
                assert_eq!(launched.color.as_deref(), Some("#288b39"));
                assert_eq!(launched.color_name, Some("green"));
            }
        }

        // Aside's command drives whichever Aside runs and cannot be pointed at a
        // window, so an agent given it for one session would drive another's.
        #[tokio::test]
        async fn a_browser_that_cannot_be_told_apart_is_not_opened_for_a_session() {
            let fixture = Fixture::new();
            let exe = fixture.open_browser("");
            let main: SocketAddr = PROXY.parse().unwrap();
            let session = Uuid::new_v4();
            let for_session = fixture.ctx().for_session(session, main);

            let refused = launch_at(
                &for_session,
                BrowserKind::Aside,
                &exe,
                LaunchRequest::default(),
            )
            .await;
            let Err(LaunchError::Forbidden(why)) = refused else {
                panic!("{refused:?}");
            };
            assert!(why.contains("aside"), "{why}");
            assert!(
                !fixture
                    .profile(&format!("session-{session}"))
                    .join("aside")
                    .exists(),
                "nothing was started for the refused one"
            );

            // Without a session it opens as before, and the others open for one.
            let shared = launch_at(
                &fixture.ctx(),
                BrowserKind::Aside,
                &exe,
                LaunchRequest::default(),
            )
            .await;
            assert!(shared.is_ok(), "{shared:?}");
            let ego = launch_at(
                &for_session,
                BrowserKind::Ego,
                &exe,
                LaunchRequest::default(),
            )
            .await;
            assert!(ego.is_ok(), "{ego:?}");
        }

        // A session port is always on loopback. The way in from another machine is
        // the main listener, so that is the one the refusal must look at.
        #[tokio::test]
        async fn a_devtools_port_for_a_session_is_withheld_while_the_main_listener_is_exposed() {
            let fixture = Fixture::new();
            let exe = fixture.open_browser("");
            let session = Uuid::new_v4();
            let exposed = fixture
                .build(
                    "127.0.0.1:18081",
                    Duration::from_secs(5),
                    Duration::from_millis(50),
                )
                .for_session(session, "0.0.0.0:18890".parse().unwrap());

            let refused = launch_at(
                &exposed,
                BrowserKind::Chrome,
                &exe,
                LaunchRequest {
                    agent: true,
                    ..Default::default()
                },
            )
            .await;
            assert!(
                matches!(refused, Err(LaunchError::Forbidden(_))),
                "{refused:?}"
            );

            let plain = launch_at(
                &exposed,
                BrowserKind::Chrome,
                &exe,
                LaunchRequest::default(),
            )
            .await;
            assert!(plain.is_ok(), "{plain:?}");
        }

        #[tokio::test]
        async fn a_missing_executable_is_reported_not_panicked() {
            let fixture = Fixture::new();
            let missing = fixture.dir.join("does-not-exist");
            let result = launch_at(
                &fixture.ctx(),
                BrowserKind::Chrome,
                &missing,
                LaunchRequest::default(),
            )
            .await;
            assert!(matches!(result, Err(LaunchError::Failed(_))), "{result:?}");
        }
    }
}
