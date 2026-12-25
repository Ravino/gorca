// SPDX-License-Identifier: GPL-3.0-or-later
//! Command line. Hand-rolled: the surface is a handful of flags and the binary must not grow a
//! parser dependency for them.

use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::notify::NotifyConfig;
use crate::platform::PlatformOverrides;
use crate::state::{SafeModeCmd, StateLayout};

/// Which speech backends may be used (`--speech`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum SpeechMode {
    /// voicego first, speech-dispatcher when voicego is unreachable, switching back when it returns.
    #[default]
    Auto,
    /// voicego only: no fallback.
    Voicego,
    /// speech-dispatcher (SSIP) only.
    Ssip,
}

/// Which fill policy the apps run. The product runs [`FillChoice::Prefetch`] (B-1 decision,
/// 2026-10-14); `--bench-fill-policy=r0` is the bake-off baseline.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum FillChoice {
    /// R0: nothing is prefetched; the cache serves revisits. The B-1 baseline.
    R0,
    /// `gorca_mirror::fill::FocusPrefetch`: focus-window prefetch (the adopted arm C).
    /// `--bench-fill-policy=candidate` is the bake-off name for it.
    #[default]
    Prefetch,
}

/// The flags are independent switches mirrored from the command line, not a state machine.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Options {
    /// `--cpu-disable` list (ADR-0027); `GORCA_CPU_DISABLE` is the fallback in `with_env`.
    pub cpu_disable: Option<String>,
    pub speech: SpeechMode,
    /// The speech language the user's locale gives (`ru` for `ru_RU.UTF-8`); `[speech] language`
    /// overrides it. Empty: `en`.
    pub env_language: String,
    /// Do not start keyboard monitoring.
    pub no_keyboard: bool,
    /// Do not connect to the GNOME Shell helper (no mouse emulation, ADR-0025).
    pub no_pointer: bool,
    /// Own `org.gnome.Orca.KeyboardMonitor` so that Mutter authorises our key monitor (ID-1). Off
    /// by default: a running Orca is never replaced.
    pub impersonate_orca: bool,
    pub voicego_socket: Option<PathBuf>,
    pub ssip_socket: Option<PathBuf>,
    /// Audio cues are off (`--no-cues`). They go through the speech server, never to the audio
    /// device (ADR-0033).
    pub no_cues: bool,
    /// Candidate directories of the sound theme, best first (`--sound-theme`, then
    /// `GORCA_SOUND_THEME`, then the user's and the system's data directories). The first one
    /// that holds every cue's file is offered to voicego.
    pub sound_theme_dirs: Vec<PathBuf>,
    /// Address of the a11y bus; default is discovery through `org.a11y.Bus`.
    pub a11y_address: Option<String>,
    /// Address of the session bus (testing); default is `DBUS_SESSION_BUS_ADDRESS`.
    pub session_address: Option<String>,
    /// Where applications' peer-to-peer sockets live (`XDG_RUNTIME_DIR`): browse mode talks to
    /// a browser over them. Without it browse mode stays off.
    pub runtime_dir: Option<std::path::PathBuf>,
    /// Do not touch `org.a11y.Status` (ID-5).
    pub no_enable: bool,
    /// Extra uids whose speech server is trusted (`--speech-peer-uid`, repeatable). By default
    /// only a server running as our own user is used, because everything read is sent to it.
    pub speech_peer_uids: Vec<u32>,
    /// The settings file. `None`: built-in defaults, nothing is read, watched or saved.
    pub config_path: Option<PathBuf>,
    /// `--weights-pack=PATH` / `GORCA_WEIGHTS_PACK` / user weights directory: `gorca.weights.v1`
    /// pack loaded only when `experimental.learned_weights` is on (ADR-0039 §6). Resolved in
    /// `with_env`; the file is read under the hard 64 MiB cap and is never fetched at runtime.
    pub weights_pack: Option<PathBuf>,
    /// Do not run `gsettings` to learn the desktop's repeat delay, XKB options and clock format.
    pub no_probe: bool,
    /// Desktop facts given from outside (flags and environment), replacing the probe.
    pub platform: PlatformOverrides,
    /// `--bench-present-log=<path>`: record every node presentation as a JSON line (B-1 PW-10).
    /// Only a command-line flag turns it on, never the environment or a config file: the log
    /// holds what the screen reader presents (secret text is redacted, see `PresentLog`).
    /// Passive: no behaviour depends on it.
    pub present_log: Option<PathBuf>,
    /// `GORCA_SHADOW=1`: read-only beside the user's real screen reader (B-1 PW-11): no keyboard
    /// monitor, no Orca identity, no `org.a11y.Status` writes, no event registration, speech
    /// to a null sink, and only the read calls of the connector's allowlist.
    pub shadow: bool,
    /// `GORCA_LAZY_ATTRS=1`: the M-6b fallback, the cold focus fetch leaves `ATTRS` out.
    pub lazy_attrs: bool,
    /// `--bench-fill-policy=r0|prefetch|candidate`: default is the adopted focus-window prefetch.
    pub fill_policy: FillChoice,
    /// `--topology=...` / `GORCA_TOPOLOGY`: where the lanes run (bake-off B-5). Default `auto`:
    /// `lanes-rt` when rtkit grants real-time, else `single`.
    pub topology: crate::topology::Arm,
    /// `--topology-report=PATH` / `GORCA_TOPOLOGY_REPORT`: JSON of what was granted to which
    /// lane (`%p` in the path becomes the pid). Passive; benchmarks read it.
    pub topology_report: Option<String>,
    /// `--shell-cache-dump`: let the prefetch policy dump a verified-complete app (gnome-shell)
    /// with one `Cache.GetItems` after the first focus. Off by default until the Shell main-loop
    /// stall of a dump is measured (B-1 judgement, finding 2).
    pub shell_dump: bool,
    /// `--ext-dir=DIR` / `GORCA_EXT_DIR`: load extensions from `DIR/<name>/ext.toml` (ADR-0001
    /// section 10). Off unless given: the daemon never scans a directory nobody named.
    pub ext_dir: Option<PathBuf>,
    /// `--ext-settings=PATH` / `GORCA_EXT_SETTINGS`: where the extensions' settings KV lives
    /// (default: `$XDG_STATE_HOME/gorca/ext-settings.toml`, only when extensions are loaded).
    pub ext_settings: Option<PathBuf>,
    /// `--shell-policy=auto|native` / `GORCA_SHELL_POLICY`: where the GNOME Shell presentation
    /// policy runs. `auto` (default): the `ext-gnome-shell` WASM component when the extension
    /// host loaded it, else the native build linked into the daemon. `native`: always the native
    /// build (the component is not loaded).
    pub shell_policy: ShellPolicyMode,
    /// `--terminal-policy=auto|native` / `GORCA_TERMINAL_POLICY`: where the terminal policy runs,
    /// with the same meaning as `--shell-policy` for the `ext-vte` component.
    pub terminal_policy: ShellPolicyMode,
    /// Where the plugin runtime (`[plugins] enabled`) looks for packages and what it adds for
    /// private-session tests. The directories default from the XDG variables in
    /// [`Options::with_env`]; nothing is read unless the setting turns plugins on.
    pub plugins: crate::plugins::PluginOptions,
    /// `--state-dir=PATH`: explicit state directory (tests; wins over the environment).
    pub state_dir: Option<PathBuf>,
    /// `--safe-mode` / `GORCA_SAFE_MODE=1`: start in safe mode for this run.
    pub safe_mode: bool,
    /// `GORCA_ONBOARDING=0` (or a private-session run without an explicit `=1`): the daemon never
    /// starts automatic onboarding or writes `onboarding.toml`. Safe mode implies the same.
    pub onboarding_disabled: bool,
    /// Resolved state/configuration/cache directories (`with_env`); empty when isolated.
    pub layout: StateLayout,
    /// `$HOME` as resolved in `with_env` (used by the bundle redactor).
    pub home: Option<PathBuf>,
    /// `$XDG_DATA_HOME` (or `$HOME/.local/share`) as resolved in `with_env`; used for the
    /// read-only Orca import candidate and the user weights directory.
    pub data_home: Option<PathBuf>,
    /// Environment values `gorca-diag` needs for `versions.toml` (captured in `main`).
    pub version_env: BTreeMap<String, String>,
    /// `GORCA_TEST_STALL=<lane>[:ms]` (M11 test knob).
    pub test_stall: Option<(String, Option<u64>)>,
    /// `GORCA_TEST_PANIC=<lane>` (M11 test knob).
    pub test_panic: Option<String>,
    /// `GORCA_TEST_PLUGIN_TRAP=1` (M11 test knob).
    pub test_plugin_trap: bool,
    /// `GORCA_TEST_NO_LIVENESS=1` (M2 test knob: no-probe baseline arm).
    pub test_no_liveness: bool,
    /// `GORCA_SETTINGS_BIN` (tests): the settings launcher binary override resolved in `with_env`.
    pub settings_bin: Option<PathBuf>,
    /// `GORCA_BRAILLE_HELPER`: explicit `gorca-braille-helper` path resolved in `with_env`.
    pub braille_helper: Option<PathBuf>,
    /// `sd_notify` destination and watchdog settings resolved in `with_env`.
    pub notify: NotifyConfig,
}

/// The plugin directories and test knobs from the environment, over `base`:
/// `GORCA_PLUGINS_DIR` (user packages, default `$XDG_DATA_HOME/gorca/plugins`),
/// `GORCA_PLUGINS_TRUST_FILE` (the trust record, default `$XDG_CONFIG_HOME/gorca/plugin-trust.toml`),
/// `GORCA_PLUGINS_FIRST_PARTY_DIR` (default `/usr/lib/gorca/addons`), `GORCA_PLUGINS_CACHE_DIR`
/// (default `$XDG_CACHE_HOME/gorca/plugins-cwasm`) and `GORCA_PLUGINS_URL_EXTRA`
/// (`id=pattern,id=pattern`: extra URL patterns for a loaded plugin, `file://` allowed; the
/// private-session test knob) and `GORCA_SCHED_LOG` (a file the SPS input log is appended to when
/// a scope closes; numbers only).
fn plugin_options_from_env(
    mut o: crate::plugins::PluginOptions,
    get: &impl Fn(&str) -> Option<String>,
) -> crate::plugins::PluginOptions {
    let var = |k: &str| get(k).filter(|s| !s.is_empty());
    let xdg = |xdg: &str, home_rel: &str| {
        var(xdg)
            .map(PathBuf::from)
            .or_else(|| var("HOME").map(|h| PathBuf::from(h).join(home_rel)))
    };
    if o.user_dir.is_none() {
        o.user_dir = var("GORCA_PLUGINS_DIR")
            .map(PathBuf::from)
            .or_else(|| xdg("XDG_DATA_HOME", ".local/share").map(|d| d.join("gorca/plugins")));
    }
    if o.trust_file.is_none() {
        o.trust_file = var("GORCA_PLUGINS_TRUST_FILE")
            .map(PathBuf::from)
            .or_else(|| {
                xdg("XDG_CONFIG_HOME", ".config").map(|d| d.join("gorca/plugin-trust.toml"))
            });
    }
    if o.first_party_dir.is_none() {
        o.first_party_dir = Some(
            var("GORCA_PLUGINS_FIRST_PARTY_DIR")
                .map_or_else(|| PathBuf::from("/usr/lib/gorca/addons"), PathBuf::from),
        );
    }
    if o.cache_dir.is_none() {
        o.cache_dir = var("GORCA_PLUGINS_CACHE_DIR")
            .map(PathBuf::from)
            .or_else(|| xdg("XDG_CACHE_HOME", ".cache").map(|d| d.join("gorca/plugins-cwasm")));
    }
    if o.url_extra.is_empty()
        && let Some(v) = var("GORCA_PLUGINS_URL_EXTRA")
    {
        o.url_extra = v
            .split(',')
            .filter_map(|p| p.split_once('='))
            .map(|(id, pat)| (id.trim().to_owned(), pat.trim().to_owned()))
            .collect();
    }
    if o.sched_log.is_none() {
        o.sched_log = var("GORCA_SCHED_LOG").map(PathBuf::from);
    }
    o
}

/// Where the Shell policy runs (ADR-0008 amendment 1: one source, two builds).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum ShellPolicyMode {
    /// The component if the host loaded it, else the native build.
    #[default]
    Auto,
    /// The native build only.
    Native,
}

impl ShellPolicyMode {
    fn parse(v: &str) -> Option<Self> {
        match v {
            "auto" | "wasm" => Some(Self::Auto),
            "native" => Some(Self::Native),
            _ => None,
        }
    }
}

/// Where the shipped extensions are looked for when no directory is named, first match wins:
/// next to the binary (the build tree: `target/<profile>/extensions`, written by `cargo xtask
/// build-ext`), the prefix layout beside `bin/`, then the system locations.
pub fn default_ext_dirs() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(PathBuf::from))
    {
        v.push(dir.join("extensions"));
        v.push(dir.join("../lib/gorca/extensions"));
    }
    v.push(PathBuf::from("/usr/local/lib/gorca/extensions"));
    v.push(PathBuf::from("/usr/lib/gorca/extensions"));
    v
}

/// `gorca input ...`: the user input profiles (ADR-0032 UP-7).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InputCmd {
    /// Print every entry, or reset one key / all entries.
    pub action: InputAction,
    /// `--config PATH` after the subcommand; the default comes from the environment.
    pub config_path: Option<PathBuf>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InputAction {
    /// `gorca input list`: every entry with its key, mode and verification.
    List,
    /// `gorca input reset <key>`: remove the entry of `key` (a site origin or app identity).
    ResetKey(String),
    /// `gorca input reset --all`: remove every entry.
    ResetAll,
}

/// `gorca config ...`: tools around the settings file (ADR-0005 7.4, CV-3).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConfigCmd {
    /// Print the diagnostics of a file (the default path when none is given); exit non-zero if
    /// there are any. The only place where a bad file is an error.
    Check(Option<PathBuf>),
    /// Print the built-in defaults as TOML.
    Defaults,
    /// Print the complete default configuration with a comment per key.
    PrintDefault,
}

/// `gorca dict add` arguments.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DictAdd {
    pub file: PathBuf,
    pub kind: gorca_speech::dict::RuleKind,
    pub pattern: String,
    pub replace: String,
    pub case: bool,
    pub lang: Option<String>,
    pub force: bool,
    pub config_path: Option<PathBuf>,
}

/// `gorca dict remove` arguments.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DictRemove {
    pub file: PathBuf,
    pub selector: String,
    pub force: bool,
    pub config_path: Option<PathBuf>,
}

/// `gorca dict list`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DictList {
    pub file: Option<PathBuf>,
    pub config_path: Option<PathBuf>,
}

/// `gorca dict check [PATH]`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DictCheck {
    pub path: Option<PathBuf>,
    pub config_path: Option<PathBuf>,
}

/// Which interchange format `import` and `export` use.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DictFormat {
    Nvda,
    Orca,
}

/// `gorca dict import`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DictImport {
    pub format: DictFormat,
    /// `default`, `voice:<id>`, `profile:<id>` or `symbols:<tag>` (`temporary` is rejected).
    pub into: String,
    pub file: PathBuf,
    pub lang: Option<String>,
    pub force: bool,
    pub config_path: Option<PathBuf>,
}

/// `gorca dict export`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DictExport {
    pub format: DictFormat,
    pub from: String,
    pub out: Option<PathBuf>,
    pub config_path: Option<PathBuf>,
}

/// `gorca dict preview`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DictPreview {
    pub text: String,
    pub lang: Option<String>,
    pub punct: Option<String>,
    pub files: Vec<PathBuf>,
    pub config_path: Option<PathBuf>,
}

/// `gorca dict ...` (ADR-0017 section 2.8); never contacts a running daemon.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DictCmd {
    List(DictList),
    Check(DictCheck),
    Add(DictAdd),
    Remove(DictRemove),
    Import(DictImport),
    Export(DictExport),
    Preview(DictPreview),
}

/// `gorca weights ...` arguments.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WeightsCmd {
    /// `gorca weights verify [PATH] [--json]`: verify and print metadata only.
    Verify {
        /// Pack path; default is the resolved user weights pack.
        path: Option<PathBuf>,
        /// Emit one JSON object instead of `key = value` lines.
        json: bool,
    },
}

// `Options` is parsed once at startup; boxing it would only add an allocation and a deref.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, PartialEq)]
pub enum Parsed {
    Run(Options),
    Config(ConfigCmd),
    /// `gorca diag ...`: write a diagnostics bundle (ADR-0013 section 2.10).
    Diag(gorca_diag::DiagCli),
    /// `gorca safe-mode status|on|off`.
    SafeMode(SafeModeCmd),
    /// `gorca plugin ...`: local third-party packages (ADR-0031).
    Plugin(gorca_plugin_host::admin::Cmd),
    /// `gorca plugin pins`: the compiled-in first-party pin list (used by installers to verify
    /// a packed binary without relying on the uncompressed ELF).
    PluginPins,
    /// `gorca input list|reset` (ADR-0032 UP-7).
    Input(InputCmd),
    /// `gorca dict list|check|add|remove|import|export|preview` (ADR-0017 section 2.8).
    Dict(DictCmd),
    /// `gorca ctl ...`: Control1 client (ADR-0011 §2.8).
    Ctl(crate::ctl_cli::CtlCmd),
    /// `gorca settings [page]`: launch or raise the settings window.
    Settings(Option<String>),
    /// `gorca debug graph-export ...`: read-only graph snapshot export (GV-3).
    Debug(crate::graph_export::GraphExportCmd),
    /// `gorca debug field-export ...`: read-only presentation-field JSONL export (ADR-0036 §4.4).
    FieldExport(crate::field_export::FieldExportCmd),
    /// `gorca debug content-export ...`: fixture-only content JSONL export (ADR-0037 §4.4).
    ContentExport(crate::content_export::ContentExportCmd),
    /// `gorca weights verify ...`: weights pack metadata check (ADR-0039 §6.2).
    Weights(WeightsCmd),
    /// `gorca webbridge install|uninstall|status` (ADR-0040 §2.9).
    WebBridge(crate::webbridge_cli::WebBridgeCmd),
    /// `gorca takeover enable|disable|status` (ADR-0012 §2.7).
    Takeover(crate::takeover::TakeoverCmd),
    /// `gorca import-orca [--dry-run] [--yes]` (ADR-0012 §2.8).
    ImportOrca(crate::orca_import::ImportOrcaCmd),
    /// `gorca tutorial`: start the first-run onboarding tutorial (`onboarding start`).
    Tutorial,
    /// `gorca onboarding start|reset|status` (ADR-0012 §2.9).
    Onboarding(crate::onboarding::OnboardingCliAction),
    /// `gorca help [topic]`: print the local user guide page.
    Guide(Option<String>),
    /// `gorca doctor`: pending restart, first-party pins and old-install checks (ADR-0012 §2.10).
    Doctor,
    Help,
}

#[derive(Debug, Eq, PartialEq, thiserror::Error)]
pub enum CliError {
    #[error("unknown argument `{0}`")]
    Unknown(String),
    #[error("`{0}` needs a value")]
    MissingValue(&'static str),
    #[error("invalid value `{value}` for `{flag}` (expected {expected})")]
    BadValue {
        flag: &'static str,
        value: String,
        expected: &'static str,
    },
}

pub const USAGE: &str = "\
gorca - a screen reader for Linux

USAGE: gorca [OPTIONS]
       gorca config check [PATH]   report problems in a settings file (exit 1 if any)
       gorca config defaults       print the default settings
       gorca config print-default  print every setting with its default and a comment
       gorca plugin list [--json]  local add-ons and their state
       gorca plugin info ID|DIR    review an add-on (hosts, permissions, digest)
       gorca plugin install DIR    copy an add-on into ~/.local/share/gorca/plugins (never trusts it)
       gorca plugin trust ID [--digest HEX --yes] [--consent act]
                                   show the review, ask you to type the id, record the digest
       gorca plugin untrust|enable|disable|remove ID
       gorca plugin check ID|DIR   validate the package and check it links against this gorca
       gorca plugin digest DIR     print the package digest
       gorca plugin sdk --out DIR  write the plugin SDK (WIT, codes, manifest schema)
       gorca plugin new ID --site URL_PATTERN | --app SELECTOR [--out DIR]
                                   scaffold a standalone plugin project
       gorca plugin build [DIR] [--install] [--trust]
                                   build the component, assemble and check the package
       gorca plugin pins           print the compiled-in first-party plugin pins
       gorca diag [--out PATH] [--no-journal]
                                   write a local, redacted diagnostics bundle
       gorca input list            list the input profiles (key, mode, verified or not)
       gorca input reset <key>     remove the input profile of a site origin or app identity
       gorca input reset --all     remove every input profile
       gorca dict list [--file PATH]
       gorca dict check [PATH]     parse + silence-guard diagnostics (exit 1 on errors)
       gorca dict add --file PATH --match KIND --pattern P --replace R [--case] [--lang TAG]
       gorca dict remove --file PATH RULE_ID|PATTERN
       gorca dict import --format nvda|orca --into TARGET FILE
       gorca dict export --format nvda|orca --from TARGET [--out FILE]
       gorca dict preview --text TEXT [--lang TAG] [--punct LEVEL] [--file PATH]...
                                   TARGET: default | voice:<id> | profile:<id> | symbols:<tag>
       gorca safe-mode status|on|off
                                   show or set the safe-mode marker
       gorca weights verify [PATH] [--json]
                                   verify a gorca.weights.v1 pack and print metadata only
       gorca webbridge install|uninstall|status [--browser firefox,chromium]
                                   explicitly write or remove user-level native-messaging
                                   manifests for the Web Bridge (never automatic)
       gorca takeover enable|disable|status
                                   enable or disable taking over the GNOME screen-reader
                                   autostart switch for this user; status shows the mode
       gorca import-orca [--dry-run] [--yes]
                                   read Orca's settings and report or (with --yes) apply the
                                   supported subset; never modifies Orca's files
       gorca tutorial              start or resume the first-run onboarding tutorial
       gorca onboarding start|reset|status
                                   start, reset to not started, or print onboarding state
       gorca help [topic]          show the local user guide (getting-started, commands,
                                   install, braille, quick-reference, ...)
       gorca doctor                check pending restart, first-party add-on pins and old
                                   /usr/local installs
       gorca debug graph-export [--scope surface:<c>:<s>:<l>|doc:<id>|desktop]
                                [--format jsonl] [--out PATH] [--fixture PATH]
                                [--max-nodes N] [--state-dir DIR]
                                   write a read-only graph snapshot as JSONL (GV-3); JSONL
                                   hashes use a per-run key derived deterministically from the
                                   state-dir key, so the same input and state dir are byte-equal
       gorca debug field-export [--scope surface:<c>:<s>:<l>|doc:<id>|desktop]
                                [--format jsonl] [--out PATH] [--fixture PATH]
                                [--max-nodes N] [--state-dir DIR]
                                   write a read-only, text-free presentation field
                                   (gorca.field.v1) as deterministic JSONL (ADR-0036 §4.4)
       gorca debug content-export --fixture PATH [--scope ...] [--format jsonl]
                                [--out PATH] [--max-nodes N] [--state-dir DIR] [--include-eval]
                                   write a fixture-only, text-free content export
                                   (gorca.content.v1) as deterministic JSONL (ADR-0037 §4.4)

OPTIONS:
    --speech=voicego|ssip|auto   speech backend (default: auto = voicego, then speech-dispatcher)
    --voicego-socket=PATH        voicego socket (default: $XDG_RUNTIME_DIR/voicego.sock)
    --ssip-socket=PATH           speech-dispatcher socket (default: from SPEECHD_ADDRESS or
                                 $XDG_RUNTIME_DIR/speech-dispatcher/speechd.sock)
    --sound-theme=DIR            cue sound theme offered to voicego (default: the first of
                                 $XDG_DATA_HOME/gorca/sounds/default,
                                 /usr/share/gorca/sounds/default that is complete)
    --no-cues                    no audio cues (they are played by the speech server only)
    --no-keyboard                do not start keyboard monitoring
    --no-pointer                 do not use the GNOME Shell helper (no mouse emulation)
    --impersonate-orca           own org.gnome.Orca.KeyboardMonitor (never replaces a running Orca)
    --a11y-address=ADDRESS       a11y bus address (default: ask org.a11y.Bus)
    --session-address=ADDRESS    session bus address (testing; default: $DBUS_SESSION_BUS_ADDRESS)
    --speech-peer-uid=UID        also trust a speech server running as UID (repeatable; default:
                                 only our own user)
    --cpu-disable=LIST           diagnostic: run these CPU extensions' kernels portable (comma
                                 list such as avx2,bmi2, or all); same as GORCA_CPU_DISABLE
    --no-enable                  do not set org.a11y.Status IsEnabled (gorca never writes
                                 ScreenReaderEnabled: that would make GNOME autostart Orca)
    --config=PATH                settings file (default: $XDG_CONFIG_HOME/gorca/gorca.toml)
    --weights-pack=PATH          learned weights pack (default: $GORCA_WEIGHTS_PACK or
                                 $XDG_DATA_HOME/gorca/weights/gorca-weights-v1.gwgt)
    --no-probe                   do not ask gsettings about the keyboard and clock
    --bench-present-log=PATH     benchmarks only: write the presentation log (absolute PATH, mode
                                 0600, created anew; secret text is redacted)
    --topology=auto|single|lanes|lanes-rt
                                 where the lanes run (bake-off B-5; default: auto = lanes-rt when
                                 rtkit grants real-time, else single = one multi-threaded
                                 runtime). lanes: input and speech on their own
                                 threads, workers and a bulk pool apart. lanes-rt: lanes plus
                                 real-time scheduling through rtkit and pinning to the fast cores, with a
                                 fallback to the plain lanes when rtkit refuses
    --topology-report=PATH       write what each lane was granted as JSON (`%p` = pid)
    --bench-fill-policy=r0|prefetch|candidate
                                 the fill policy of every app (default: prefetch; r0 = no
                                 prefetch, the B-1 baseline; candidate = prefetch)
    --shell-cache-dump           let the prefetch policy dump gnome-shell with one Cache.GetItems
                                 (off: the dump stalls the Shell main loop, not yet measured)
    --ext-dir=DIR                load extensions from DIR/<name>/ext.toml (WASM components; a
                                 broken extension is reported and skipped, never fatal). Default:
                                 the first of <exe dir>/extensions, <exe dir>/../lib/gorca/extensions,
                                 /usr/local/lib/gorca/extensions, /usr/lib/gorca/extensions that
                                 exists; `--ext-dir=` (empty) loads none
    --shell-policy=auto|native   where the GNOME Shell presentation policy runs: the ext-gnome-shell
                                 WASM component when it is installed (auto, default), or the
                                 native build linked into the daemon (native)
    --terminal-policy=auto|native  where the terminal policy runs: the ext-vte WASM component
                                 when it is installed (auto, default), or the native build
                                 linked into the daemon (native)
    --ext-settings=PATH          the extensions' settings file (default:
                                 $XDG_STATE_HOME/gorca/ext-settings.toml)
    --state-dir=PATH             state directory (default: $STATE_DIRECTORY or
                                 $XDG_STATE_HOME/gorca)
    --safe-mode                  start without extensions, add-ons or user settings
    -h, --help                   print this help

ENVIRONMENT:
    GORCA_ONBOARDING=0           disable automatic first-run onboarding (tests and private
                                 sessions; private sessions are quiet unless GORCA_ONBOARDING=1)
";

impl Options {
    /// The extensions' settings file defaults next to the other state (only when extensions are
    /// loaded, i.e. a directory is named).
    fn default_ext_settings(&mut self, get: &impl Fn(&str) -> Option<String>) {
        if self.ext_dir.is_some() && self.ext_settings.is_none() {
            let base = self.layout.state_dir.clone().or_else(|| {
                let xdg = get("XDG_STATE_HOME")
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
                    .or_else(|| {
                        get("HOME")
                            .filter(|s| !s.is_empty())
                            .map(|h| PathBuf::from(h).join(".local/state"))
                    });
                xdg.map(|b| b.join("gorca"))
            });
            self.ext_settings = base.map(|b| b.join("ext-settings.toml"));
        }
    }

    /// When no extension directory was named, use the first of `candidates` that is a directory
    /// (the installed or build-tree extensions next to the binary). Called by `main` only: a
    /// library user or a test never picks up a directory nobody named.
    #[must_use]
    pub fn with_default_ext_dir(
        mut self,
        candidates: &[PathBuf],
        get: impl Fn(&str) -> Option<String>,
    ) -> Self {
        if self.ext_dir.is_none() {
            self.ext_dir = candidates.iter().find(|p| p.is_dir()).cloned();
            self.default_ext_settings(&get);
        }
        self
    }

    /// Append the default sound theme directories after the ones given: the environment variable,
    /// the data directory of the user, then the one of the system.
    fn default_sound_theme_dirs(&mut self, get: &impl Fn(&str) -> Option<String>) {
        if let Some(d) = get("GORCA_SOUND_THEME").filter(|d| !d.is_empty()) {
            self.sound_theme_dirs.push(PathBuf::from(d));
        }
        let data_home = get("XDG_DATA_HOME")
            .filter(|d| !d.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                get("HOME")
                    .filter(|d| !d.is_empty())
                    .map(|h| PathBuf::from(h).join(".local/share"))
            });
        if let Some(d) = data_home {
            self.sound_theme_dirs.push(d.join("gorca/sounds/default"));
        }
        self.sound_theme_dirs
            .push(PathBuf::from("/usr/share/gorca/sounds/default"));
    }

    /// Fill unset fields from the environment (the seam of the e2e latency harness and of
    /// service managers). Command-line flags win.
    ///
    /// - `GORCA_IMPERSONATE_ORCA=1`: same as `--impersonate-orca`.
    /// - `GORCA_A11Y_BUS_ADDRESS` or `AT_SPI_BUS_ADDRESS`: a11y bus (no
    ///   `org.a11y.Bus.GetAddress` call is made when it is set).
    /// - `DBUS_SESSION_BUS_ADDRESS`, `XDG_RUNTIME_DIR`, `SPEECHD_ADDRESS`, `SPEECHD_SOCKET`:
    ///   the session bus and the default speech sockets.
    /// - `GORCA_SPEECH_BACKEND=voicego|ssip`: backend, unless `--speech` was given.
    /// - `GORCA_SPEECH_SOCKET`: socket of the selected backend instead of its default.
    /// - `GORCA_CONFIG`, `XDG_CONFIG_HOME`, `HOME`: the settings file.
    /// - `GORCA_REPEAT_DELAY_MS`, `GORCA_XKB_OPTIONS`, `GORCA_CLOCK_24H`: desktop facts that
    ///   replace the `gsettings` probe (the e2e harness and tests use them).
    /// - `GORCA_TOPOLOGY`, `GORCA_TOPOLOGY_REPORT`: same as `--topology`, `--topology-report`.
    /// - `GORCA_SHADOW=1`: shadow mode (PW-11).
    /// - `GORCA_LAZY_ATTRS=1`: the M-6b fallback (no `ATTRS` in the cold focus fetch).
    /// - `GORCA_SOUND_THEME`, `XDG_DATA_HOME`: where the cue sound theme is looked for.
    #[must_use]
    pub fn with_env(self, get: impl Fn(&str) -> Option<String>) -> Self {
        let mut o = self;
        if o.speech == SpeechMode::Auto {
            match get("GORCA_SPEECH_BACKEND").as_deref() {
                Some("voicego") => o.speech = SpeechMode::Voicego,
                Some("ssip") => o.speech = SpeechMode::Ssip,
                Some(_) | None => {}
            }
        }
        if let Some(sock) = get("GORCA_SPEECH_SOCKET").filter(|s| !s.is_empty()) {
            let path = PathBuf::from(sock);
            match o.speech {
                SpeechMode::Ssip => {
                    o.ssip_socket.get_or_insert(path);
                }
                SpeechMode::Voicego | SpeechMode::Auto => {
                    o.voicego_socket.get_or_insert(path);
                }
            }
        }
        if o.topology == crate::topology::Arm::default()
            && let Some(arm) = get("GORCA_TOPOLOGY").and_then(|v| crate::topology::Arm::parse(&v))
        {
            o.topology = arm;
        }
        if o.topology_report.is_none() {
            o.topology_report = get("GORCA_TOPOLOGY_REPORT").filter(|s| !s.is_empty());
        }
        if o.ext_dir.is_none() {
            o.ext_dir = get("GORCA_EXT_DIR")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from);
        }
        if o.ext_settings.is_none() {
            o.ext_settings = get("GORCA_EXT_SETTINGS")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from);
        }
        o.plugins = plugin_options_from_env(o.plugins.clone(), &get);
        // The plugin engine follows the same list as the Rust kernels (ADR-0027 CD-W4): only
        // `all` (or `portable`) changes how guest code is compiled. The list is the one
        // `main` gave `gorca_cpu::init` (flag over environment).
        let cpu_list = o.cpu_disable.clone().or_else(|| get("GORCA_CPU_DISABLE"));
        o.plugins.portable = gorca_cpu::DisableList::parse(cpu_list.as_deref().unwrap_or("")).all;
        if o.shell_policy == ShellPolicyMode::Auto
            && let Some(p) = get("GORCA_SHELL_POLICY").and_then(|v| ShellPolicyMode::parse(&v))
        {
            o.shell_policy = p;
        }
        if o.terminal_policy == ShellPolicyMode::Auto
            && let Some(p) = get("GORCA_TERMINAL_POLICY").and_then(|v| ShellPolicyMode::parse(&v))
        {
            o.terminal_policy = p;
        }
        if o.state_dir.is_none() {
            o.state_dir = get("GORCA_STATE_DIR")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from);
        }
        if o.settings_bin.is_none() {
            o.settings_bin = get("GORCA_SETTINGS_BIN")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from);
        }
        if o.braille_helper.is_none() {
            o.braille_helper = get("GORCA_BRAILLE_HELPER")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from);
        }
        o.layout = StateLayout::resolve(o.state_dir.as_deref(), &get);
        o.home = get("HOME").filter(|s| !s.is_empty()).map(PathBuf::from);
        o.data_home = get("XDG_DATA_HOME")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| o.home.as_ref().map(|h| h.join(".local/share")));
        if o.weights_pack.is_none() {
            o.weights_pack = get("GORCA_WEIGHTS_PACK")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .or_else(|| {
                    get("XDG_DATA_HOME")
                        .filter(|s| !s.is_empty())
                        .map(PathBuf::from)
                        .or_else(|| {
                            get("HOME")
                                .filter(|s| !s.is_empty())
                                .map(|h| PathBuf::from(h).join(".local/share"))
                        })
                        .map(|d| {
                            d.join("gorca/weights")
                                .join(crate::weights::DEFAULT_WEIGHTS_FILE)
                        })
                });
        }
        if get("GORCA_SAFE_MODE").is_some_and(|v| v == "1") {
            o.safe_mode = true;
        }
        let onboarding_env = get("GORCA_ONBOARDING").filter(|v| !v.is_empty());
        o.onboarding_disabled = match onboarding_env.as_deref() {
            Some("0" | "off" | "false" | "no") => true,
            Some("1" | "on" | "true" | "yes") => false,
            // Private sessions and tests historically do not set GORCA_ONBOARDING: stay quiet
            // unless such a run explicitly opts in with `GORCA_ONBOARDING=1`.
            _ => get("GORCA_PRIVATE_SESSION").is_some_and(|v| v == "1"),
        };
        if let Some(stall) = get("GORCA_TEST_STALL").filter(|s| !s.is_empty()) {
            let (lane, ms) = match stall.split_once(':') {
                Some((l, m)) => (l.to_owned(), m.parse::<u64>().ok()),
                None => (stall.clone(), None),
            };
            o.test_stall = Some((lane, ms));
        }
        if let Some(panic) = get("GORCA_TEST_PANIC").filter(|s| !s.is_empty()) {
            o.test_panic = Some(panic.clone());
        }
        if get("GORCA_TEST_PLUGIN_TRAP").is_some_and(|v| v == "1") {
            o.test_plugin_trap = true;
        }
        if get("GORCA_TEST_NO_LIVENESS").is_some_and(|v| v == "1") {
            o.test_no_liveness = true;
        }
        for k in [
            "GORCA_SPEECH_BACKEND",
            "XDG_SESSION_TYPE",
            "XDG_CURRENT_DESKTOP",
            "SPEECHD_ADDRESS",
            "XDG_RUNTIME_DIR",
        ] {
            if let Some(v) = get(k).filter(|s| !s.is_empty()) {
                o.version_env.insert(k.to_owned(), v);
            }
        }
        o.notify = NotifyConfig::from_env(&get, std::process::id());
        o.default_ext_settings(&get);
        if get("GORCA_IMPERSONATE_ORCA").is_some_and(|v| v == "1") {
            o.impersonate_orca = true;
        }
        if get("GORCA_LAZY_ATTRS").is_some_and(|v| v == "1") {
            o.lazy_attrs = true;
        }
        if get("GORCA_SHADOW").is_some_and(|v| v == "1") {
            o.shadow = true;
        }
        // Last, so nothing above can switch it back on: shadow mode never impersonates Orca,
        // never grabs keys and never writes the a11y status.
        if o.shadow {
            o.impersonate_orca = false;
            o.no_keyboard = true;
            o.no_enable = true;
        }
        // Defaults for what is still open. The daemon's `main` is the only place that reads the
        // environment; everything below this point receives resolved values.
        o.env_language = gorca_config::resolve_language("", &get);
        let xdg = get("XDG_RUNTIME_DIR");
        if o.voicego_socket.is_none() {
            o.voicego_socket = gorca_speech_voicego::default_voicego_path(xdg.as_deref());
        }
        if o.ssip_socket.is_none() {
            o.ssip_socket = gorca_speech_ssip::ssip_path_from_env_values(
                get("SPEECHD_ADDRESS").as_deref(),
                get("SPEECHD_SOCKET").as_deref(),
                xdg.as_deref(),
            );
        }
        o.default_sound_theme_dirs(&get);
        if o.a11y_address.is_none() {
            o.a11y_address = get("GORCA_A11Y_BUS_ADDRESS")
                .or_else(|| get("AT_SPI_BUS_ADDRESS"))
                .filter(|s| !s.is_empty());
        }
        if o.runtime_dir.is_none() {
            o.runtime_dir = get("XDG_RUNTIME_DIR")
                .filter(|s| s.starts_with('/'))
                .map(std::path::PathBuf::from);
        }
        if o.session_address.is_none() {
            o.session_address = get("DBUS_SESSION_BUS_ADDRESS").filter(|s| !s.is_empty());
        }
        if o.config_path.is_none() {
            o.config_path = get("GORCA_CONFIG")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .or_else(|| o.layout.config_dir.as_ref().map(|d| d.join("gorca.toml")));
        }
        if let Some(v) = get("GORCA_REPEAT_DELAY_MS").and_then(|v| v.parse().ok()) {
            o.platform.repeat_delay_ms = Some(v);
        }
        if let Some(v) = get("GORCA_XKB_OPTIONS") {
            o.platform.xkb_options = Some(v);
        }
        if let Some(v) = get("GORCA_CLOCK_24H") {
            o.platform.clock_24h = Some(v != "0");
        }
        if let Some(v) = get("GORCA_LAYOUTS").filter(|v| !v.is_empty()) {
            o.platform.layouts = Some(v);
        }
        o
    }

    /// Everything explicit, nothing from the environment: the constructor tests use, so that a
    /// forgotten field cannot fall back to the real desktop.
    #[must_use]
    pub fn isolated(
        a11y_address: &str,
        session_address: &str,
        voicego_socket: &std::path::Path,
        ssip_socket: &std::path::Path,
    ) -> Self {
        Self {
            no_keyboard: true,
            no_probe: true,
            a11y_address: Some(a11y_address.to_owned()),
            session_address: Some(session_address.to_owned()),
            voicego_socket: Some(voicego_socket.to_owned()),
            ssip_socket: Some(ssip_socket.to_owned()),
            ..Self::default()
        }
    }
}

/// The `--cpu-disable` value in `args`, found by a plain scan that runs no kernel (ADR-0027
/// CD-1: `gorca_cpu::init` is the first statement of `main`, before `parse`).
pub fn cpu_disable_arg(args: &[String]) -> Option<String> {
    // Last one wins, the same rule `parse` applies to every repeated flag.
    let mut found = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if let Some(v) = a.strip_prefix("--cpu-disable=") {
            found = Some(v.to_owned());
        } else if a == "--cpu-disable" {
            found = it.next().cloned();
        }
    }
    found
}

/// Parse `args` (without the program name).
/// `gorca plugin <subcommand> ...`.
fn parse_plugin(args: Vec<String>) -> Result<gorca_plugin_host::admin::Cmd, CliError> {
    use gorca_plugin_host::admin::Cmd;
    let mut it = args.into_iter();
    let sub = it.next().ok_or(CliError::MissingValue("plugin"))?;
    let mut positional: Vec<String> = Vec::new();
    let (mut json, mut yes) = (false, false);
    let mut digest: Option<String> = None;
    let mut consent: Vec<String> = Vec::new();
    let mut site: Option<String> = None;
    let mut app: Option<String> = None;
    let mut out_dir: Option<PathBuf> = None;
    let (mut install, mut trust_flag) = (false, false);
    while let Some(a) = it.next() {
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_owned(), Some(v.to_owned())),
            _ => (a.clone(), None),
        };
        match flag.as_str() {
            "--json" if inline.is_none() => json = true,
            "--yes" if inline.is_none() => yes = true,
            "--install" if inline.is_none() => install = true,
            "--trust" if inline.is_none() => trust_flag = true,
            "--digest" => {
                digest = Some(
                    inline
                        .or_else(|| it.next())
                        .ok_or(CliError::MissingValue("--digest"))?,
                );
            }
            "--consent" => {
                consent.push(
                    inline
                        .or_else(|| it.next())
                        .ok_or(CliError::MissingValue("--consent"))?,
                );
            }
            "--site" => {
                site = Some(
                    inline
                        .or_else(|| it.next())
                        .ok_or(CliError::MissingValue("--site"))?,
                );
            }
            "--app" => {
                app = Some(
                    inline
                        .or_else(|| it.next())
                        .ok_or(CliError::MissingValue("--app"))?,
                );
            }
            "--out" => {
                out_dir = Some(PathBuf::from(
                    inline
                        .or_else(|| it.next())
                        .ok_or(CliError::MissingValue("--out"))?,
                ));
            }
            f if f.starts_with("--") => return Err(CliError::Unknown(a)),
            _ => positional.push(a),
        }
    }
    let flags_ok = |allowed_json: bool, allowed_trust: bool| {
        (allowed_json || !json)
            && (allowed_trust || (!yes && digest.is_none() && consent.is_empty()))
            && (site.is_none() && app.is_none() && out_dir.is_none() && !install && !trust_flag)
    };
    let sdk_ok = |allowed_out: bool| {
        !json
            && !yes
            && digest.is_none()
            && consent.is_empty()
            && site.is_none()
            && app.is_none()
            && (!allowed_out || out_dir.is_some())
            && !install
            && !trust_flag
    };
    let one = |name: &'static str, p: &[String]| -> Result<String, CliError> {
        match p {
            [x] => Ok(x.clone()),
            [] => Err(CliError::MissingValue(name)),
            [_, extra, ..] => Err(CliError::Unknown(extra.clone())),
        }
    };
    let bad = || CliError::Unknown(format!("plugin {sub}: unexpected option"));
    match sub.as_str() {
        "list" if positional.is_empty() && flags_ok(true, false) => Ok(Cmd::List { json }),
        "info" if flags_ok(false, false) => Ok(Cmd::Info(one("plugin info", &positional)?)),
        "install" if flags_ok(false, false) => Ok(Cmd::Install(PathBuf::from(one(
            "plugin install",
            &positional,
        )?))),
        "trust" if flags_ok(false, true) => Ok(Cmd::Trust {
            id: one("plugin trust", &positional)?,
            digest,
            yes,
            consent,
        }),
        "untrust" if flags_ok(false, false) => {
            Ok(Cmd::Untrust(one("plugin untrust", &positional)?))
        }
        "enable" if flags_ok(false, false) => Ok(Cmd::Enable(one("plugin enable", &positional)?)),
        "disable" if flags_ok(false, false) => {
            Ok(Cmd::Disable(one("plugin disable", &positional)?))
        }
        "remove" if flags_ok(false, false) => Ok(Cmd::Remove(one("plugin remove", &positional)?)),
        "check" if flags_ok(false, false) => Ok(Cmd::Check(one("plugin check", &positional)?)),
        "digest" if flags_ok(false, false) => Ok(Cmd::Digest(PathBuf::from(one(
            "plugin digest",
            &positional,
        )?))),
        "sdk" if positional.is_empty() && sdk_ok(true) => Ok(Cmd::Sdk {
            out: out_dir.unwrap_or_default(),
        }),
        "new"
            if !json
                && !yes
                && digest.is_none()
                && consent.is_empty()
                && !install
                && !trust_flag
                && (site.is_some() ^ app.is_some())
                && positional.len() == 1 =>
        {
            Ok(Cmd::New {
                id: one("plugin new", &positional)?,
                site,
                app,
                out: out_dir,
            })
        }
        "build"
            if !json
                && !yes
                && digest.is_none()
                && consent.is_empty()
                && site.is_none()
                && app.is_none()
                && out_dir.is_none()
                && positional.len() <= 1 =>
        {
            Ok(Cmd::Build {
                dir: positional.first().map(PathBuf::from),
                install,
                trust: trust_flag,
            })
        }
        "list" | "info" | "install" | "trust" | "untrust" | "enable" | "disable" | "remove"
        | "check" | "digest" | "sdk" | "new" | "build" => Err(bad()),
        other => Err(CliError::Unknown(format!("plugin {other}"))),
    }
}

/// `gorca input list|reset ... [--config PATH]`.
fn parse_input(args: Vec<String>) -> Result<InputCmd, CliError> {
    let mut config_path = None;
    let mut positional: Vec<String> = Vec::new();
    let mut all = false;
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_owned(), Some(v.to_owned())),
            _ => (a.clone(), None),
        };
        match flag.as_str() {
            "--config" => {
                config_path = Some(PathBuf::from(
                    inline
                        .or_else(|| it.next())
                        .ok_or(CliError::MissingValue("--config"))?,
                ));
            }
            "--all" if inline.is_none() => all = true,
            f if f.starts_with("--") => return Err(CliError::Unknown(a)),
            _ => positional.push(a),
        }
    }
    let action = match positional.first().map(String::as_str) {
        Some("list") if positional.len() == 1 && !all => InputAction::List,
        Some("reset") if all && positional.len() == 1 => InputAction::ResetAll,
        Some("reset") if !all && positional.len() == 2 => {
            InputAction::ResetKey(positional[1].clone())
        }
        Some("reset") => {
            return Err(CliError::Unknown(
                "input reset: expected <key> or --all".to_owned(),
            ));
        }
        Some("list") => {
            return Err(CliError::Unknown(
                "input list: unexpected argument".to_owned(),
            ));
        }
        Some(other) => return Err(CliError::Unknown(format!("input {other}"))),
        None => return Err(CliError::MissingValue("input")),
    };
    Ok(InputCmd {
        action,
        config_path,
    })
}

#[allow(clippy::too_many_lines)] // one arm per subcommand, flat on purpose
fn parse_dict(args: Vec<String>) -> Result<DictCmd, CliError> {
    let mut sub: Option<String> = None;
    let mut positional: Vec<String> = Vec::new();
    let mut files: Vec<PathBuf> = Vec::new();
    let mut file: Option<PathBuf> = None;
    let mut config_path: Option<PathBuf> = None;
    let mut kind: Option<String> = None;
    let mut pattern: Option<String> = None;
    let mut replace: Option<String> = None;
    let mut lang: Option<String> = None;
    let mut format: Option<String> = None;
    let mut into: Option<String> = None;
    let mut from: Option<String> = None;
    let mut out: Option<PathBuf> = None;
    let mut text: Option<String> = None;
    let mut punct: Option<String> = None;
    let mut case = false;
    let mut force = false;
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_owned(), Some(v.to_owned())),
            _ => (a.clone(), None),
        };
        if flag.starts_with("--") {
            let mut value = |name: &'static str| -> Result<String, CliError> {
                inline
                    .clone()
                    .or_else(|| it.next())
                    .ok_or(CliError::MissingValue(name))
            };
            match flag.as_str() {
                "--file" => {
                    let p = PathBuf::from(value("--file")?);
                    files.push(p.clone());
                    file = Some(p);
                }
                "--config" => config_path = Some(PathBuf::from(value("--config")?)),
                "--match" => kind = Some(value("--match")?),
                "--pattern" => pattern = Some(value("--pattern")?),
                "--replace" => replace = Some(value("--replace")?),
                "--lang" => lang = Some(value("--lang")?),
                "--format" => format = Some(value("--format")?),
                "--into" => into = Some(value("--into")?),
                "--from" => from = Some(value("--from")?),
                "--out" => out = Some(PathBuf::from(value("--out")?)),
                "--text" => text = Some(value("--text")?),
                "--punct" => punct = Some(value("--punct")?),
                "--case" if inline.is_none() => case = true,
                "--force" if inline.is_none() => force = true,
                f => return Err(CliError::Unknown(format!("dict {f}"))),
            }
        } else if sub.is_none() {
            sub = Some(a);
        } else {
            positional.push(a);
        }
    }
    let fmt = |f: Option<String>| -> Result<DictFormat, CliError> {
        match f.as_deref() {
            Some("nvda") => Ok(DictFormat::Nvda),
            Some("orca") => Ok(DictFormat::Orca),
            Some(other) => Err(CliError::BadValue {
                flag: "--format",
                value: other.to_owned(),
                expected: "nvda or orca",
            }),
            None => Err(CliError::MissingValue("--format")),
        }
    };
    let rule_kind = |k: Option<String>| -> Result<gorca_speech::dict::RuleKind, CliError> {
        match k.as_deref() {
            Some(s) => gorca_speech::dict::RuleKind::parse(s).ok_or_else(|| CliError::BadValue {
                flag: "--match",
                value: s.to_owned(),
                expected: "anywhere, word, prefix, suffix or regex",
            }),
            None => Err(CliError::MissingValue("--match")),
        }
    };
    match sub.as_deref() {
        Some("list") => {
            if !positional.is_empty()
                || kind.is_some()
                || pattern.is_some()
                || replace.is_some()
                || lang.is_some()
                || format.is_some()
                || into.is_some()
                || from.is_some()
                || out.is_some()
                || text.is_some()
                || punct.is_some()
                || force
                || case
            {
                return Err(CliError::Unknown(
                    "dict list: unexpected argument".to_owned(),
                ));
            }
            Ok(DictCmd::List(DictList { file, config_path }))
        }
        Some("check") => {
            if positional.len() > 1
                || file.is_some()
                || kind.is_some()
                || pattern.is_some()
                || replace.is_some()
                || lang.is_some()
                || format.is_some()
                || into.is_some()
                || from.is_some()
                || out.is_some()
                || text.is_some()
                || punct.is_some()
                || force
                || case
            {
                return Err(CliError::Unknown(
                    "dict check: unexpected argument".to_owned(),
                ));
            }
            Ok(DictCmd::Check(DictCheck {
                path: positional.into_iter().next().map(PathBuf::from),
                config_path,
            }))
        }
        Some("add") => {
            if !positional.is_empty()
                || format.is_some()
                || into.is_some()
                || from.is_some()
                || out.is_some()
                || text.is_some()
                || punct.is_some()
            {
                return Err(CliError::Unknown(
                    "dict add: unexpected argument".to_owned(),
                ));
            }
            let Some(file) = file else {
                return Err(CliError::MissingValue("--file"));
            };
            let pattern = pattern.ok_or(CliError::MissingValue("--pattern"))?;
            let replace = replace.ok_or(CliError::MissingValue("--replace"))?;
            Ok(DictCmd::Add(DictAdd {
                file,
                kind: rule_kind(kind)?,
                pattern,
                replace,
                case,
                lang,
                force,
                config_path,
            }))
        }
        Some("remove") => {
            if positional.len() != 1
                || kind.is_some()
                || pattern.is_some()
                || replace.is_some()
                || lang.is_some()
                || format.is_some()
                || into.is_some()
                || from.is_some()
                || out.is_some()
                || text.is_some()
                || punct.is_some()
                || case
            {
                return Err(CliError::Unknown(
                    "dict remove: expected --file PATH RULE_ID|PATTERN".to_owned(),
                ));
            }
            let Some(file) = file else {
                return Err(CliError::MissingValue("--file"));
            };
            Ok(DictCmd::Remove(DictRemove {
                file,
                selector: positional[0].clone(),
                force,
                config_path,
            }))
        }
        Some("import") => {
            if positional.len() != 1
                || file.is_some()
                || kind.is_some()
                || pattern.is_some()
                || replace.is_some()
                || from.is_some()
                || out.is_some()
                || text.is_some()
                || punct.is_some()
                || case
            {
                return Err(CliError::Unknown(
                    "dict import: expected --format FORMAT --into TARGET FILE".to_owned(),
                ));
            }
            let into = into.ok_or(CliError::MissingValue("--into"))?;
            Ok(DictCmd::Import(DictImport {
                format: fmt(format)?,
                into,
                file: PathBuf::from(&positional[0]),
                lang,
                force,
                config_path,
            }))
        }
        Some("export") => {
            if !positional.is_empty()
                || file.is_some()
                || kind.is_some()
                || pattern.is_some()
                || replace.is_some()
                || lang.is_some()
                || into.is_some()
                || text.is_some()
                || punct.is_some()
                || case
                || force
            {
                return Err(CliError::Unknown(
                    "dict export: unexpected argument".to_owned(),
                ));
            }
            let from = from.ok_or(CliError::MissingValue("--from"))?;
            Ok(DictCmd::Export(DictExport {
                format: fmt(format)?,
                from,
                out,
                config_path,
            }))
        }
        Some("preview") => {
            if !positional.is_empty()
                || kind.is_some()
                || pattern.is_some()
                || replace.is_some()
                || format.is_some()
                || into.is_some()
                || from.is_some()
                || out.is_some()
                || case
                || force
            {
                return Err(CliError::Unknown(
                    "dict preview: unexpected argument".to_owned(),
                ));
            }
            let text = text.ok_or(CliError::MissingValue("--text"))?;
            Ok(DictCmd::Preview(DictPreview {
                text,
                lang,
                punct,
                files,
                config_path,
            }))
        }
        Some(other) => Err(CliError::Unknown(format!("dict {other}"))),
        None => Err(CliError::MissingValue("dict")),
    }
}

fn parse_weights(args: Vec<String>) -> Result<WeightsCmd, CliError> {
    let mut it = args.into_iter();
    let sub = it.next().ok_or(CliError::MissingValue("weights"))?;
    if sub != "verify" {
        return Err(CliError::Unknown(format!("weights {sub}")));
    }
    let mut path = None;
    let mut json = false;
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--json" => json = true,
            "--weights-pack" => {
                let Some(value) = it.next() else {
                    return Err(CliError::MissingValue("--weights-pack"));
                };
                if path.is_some() {
                    return Err(CliError::Unknown(value));
                }
                path = Some(PathBuf::from(value));
            }
            a if a.starts_with("--weights-pack=") => {
                let value = &a["--weights-pack=".len()..];
                if value.is_empty() {
                    return Err(CliError::MissingValue("--weights-pack"));
                }
                if path.is_some() {
                    return Err(CliError::Unknown(arg));
                }
                path = Some(PathBuf::from(value));
            }
            a if a.starts_with('-') => return Err(CliError::Unknown(arg)),
            a => {
                if path.is_some() {
                    return Err(CliError::Unknown(arg));
                }
                path = Some(PathBuf::from(a));
            }
        }
    }
    Ok(WeightsCmd::Verify { path, json })
}

fn parse_webbridge(args: Vec<String>) -> Result<crate::webbridge_cli::WebBridgeCmd, CliError> {
    use crate::webbridge_cli::{WebBridgeAction, WebBridgeCmd};
    fn value(
        it: &mut impl Iterator<Item = String>,
        inline: Option<&str>,
        flag: &'static str,
    ) -> Result<String, CliError> {
        if let Some(v) = inline {
            if v.is_empty() {
                return Err(CliError::MissingValue(flag));
            }
            return Ok(v.to_owned());
        }
        it.next().ok_or(CliError::MissingValue(flag))
    }
    let mut it = args.into_iter();
    let sub = it.next().ok_or(CliError::MissingValue("webbridge"))?;
    let action = match sub.as_str() {
        "install" => WebBridgeAction::Install,
        "uninstall" => WebBridgeAction::Uninstall,
        "status" => WebBridgeAction::Status,
        other => return Err(CliError::Unknown(format!("webbridge {other}"))),
    };
    let mut browsers = gorca_webbridge::admin::parse_browsers("firefox,chromium")
        .map_err(|e| CliError::Unknown(format!("webbridge {e}")))?;
    let mut cmd = WebBridgeCmd::new(action, browsers.clone());
    let mut explicit_browsers = false;
    while let Some(arg) = it.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) => (f, Some(v)),
            None => (arg.as_str(), None),
        };
        match flag {
            "--browser" => {
                let v = value(&mut it, inline, "--browser")?;
                if !explicit_browsers {
                    browsers.clear();
                    explicit_browsers = true;
                }
                let mut parsed = gorca_webbridge::admin::parse_browsers(&v)
                    .map_err(|e| CliError::Unknown(format!("webbridge {e}")))?;
                browsers.append(&mut parsed);
            }
            "--host" => cmd.host = Some(PathBuf::from(value(&mut it, inline, "--host")?)),
            "--home" => cmd.home = Some(PathBuf::from(value(&mut it, inline, "--home")?)),
            "--chromium-user-data-dir" => {
                cmd.chromium_user_data_dir = Some(PathBuf::from(value(
                    &mut it,
                    inline,
                    "--chromium-user-data-dir",
                )?));
            }
            "--google-chrome-user-data-dir" => {
                cmd.google_chrome_user_data_dir = Some(PathBuf::from(value(
                    &mut it,
                    inline,
                    "--google-chrome-user-data-dir",
                )?));
            }
            "--extension-id" => {
                cmd.extension_id = Some(value(&mut it, inline, "--extension-id")?);
            }
            _ => return Err(CliError::Unknown(format!("webbridge {arg}"))),
        }
    }
    if explicit_browsers {
        cmd.browsers = browsers;
    }
    Ok(cmd)
}

pub fn parse<I: IntoIterator<Item = String>>(args: I) -> Result<Parsed, CliError> {
    let mut opts = Options::default();
    let mut it = args.into_iter().peekable();
    if it.peek().is_some_and(|a| a == "weights") {
        it.next();
        return parse_weights(it.collect()).map(Parsed::Weights);
    }
    if it.peek().is_some_and(|a| a == "webbridge") {
        it.next();
        return parse_webbridge(it.collect()).map(Parsed::WebBridge);
    }
    if it.peek().is_some_and(|a| a == "takeover") {
        it.next();
        let cmd = match (it.next().as_deref(), it.next()) {
            (Some("enable"), None) => crate::takeover::TakeoverCmd::Enable,
            (Some("disable"), None) => crate::takeover::TakeoverCmd::Disable,
            (Some("status"), None) => crate::takeover::TakeoverCmd::Status,
            (Some(other), _) => return Err(CliError::Unknown(format!("takeover {other}"))),
            (None, _) => return Err(CliError::MissingValue("takeover")),
        };
        return Ok(Parsed::Takeover(cmd));
    }
    if it.peek().is_some_and(|a| a == "tutorial") {
        it.next();
        if let Some(extra) = it.next() {
            return Err(CliError::Unknown(format!("tutorial {extra}")));
        }
        return Ok(Parsed::Tutorial);
    }
    if it.peek().is_some_and(|a| a == "onboarding") {
        it.next();
        let action = match (it.next().as_deref(), it.next()) {
            (Some("start"), None) => crate::onboarding::OnboardingCliAction::Start,
            (Some("reset"), None) => crate::onboarding::OnboardingCliAction::Reset,
            (Some("status"), None) => crate::onboarding::OnboardingCliAction::Status,
            (Some(other), _) => return Err(CliError::Unknown(format!("onboarding {other}"))),
            (None, _) => return Err(CliError::MissingValue("onboarding")),
        };
        return Ok(Parsed::Onboarding(action));
    }
    if it.peek().is_some_and(|a| a == "help") {
        it.next();
        let rest: Vec<String> = it.collect();
        if rest.len() > 1 {
            return Err(CliError::Unknown(format!("help {}", rest.join(" "))));
        }
        if rest.first().is_some_and(|a| a.starts_with('-')) {
            return Err(CliError::Unknown(format!("help {}", rest.join(" "))));
        }
        return Ok(Parsed::Guide(rest.into_iter().next()));
    }
    if it.peek().is_some_and(|a| a == "doctor") {
        it.next();
        if let Some(extra) = it.next() {
            return Err(CliError::Unknown(format!("doctor {extra}")));
        }
        return Ok(Parsed::Doctor);
    }
    if it.peek().is_some_and(|a| a == "import-orca") {
        it.next();
        let mut cmd = crate::orca_import::ImportOrcaCmd::default();
        for arg in it {
            match arg.as_str() {
                "--dry-run" => cmd.dry_run = true,
                "--yes" => cmd.yes = true,
                other => return Err(CliError::Unknown(format!("import-orca {other}"))),
            }
        }
        return Ok(Parsed::ImportOrca(cmd));
    }
    if it.peek().is_some_and(|a| a == "debug") {
        it.next();
        return match it.next().as_deref() {
            Some("graph-export") => crate::graph_export::parse_debug_args(it).map(Parsed::Debug),
            Some("field-export") => {
                crate::field_export::parse_debug_args(it).map(Parsed::FieldExport)
            }
            Some("content-export") => {
                crate::content_export::parse_debug_args(it).map(Parsed::ContentExport)
            }
            Some(other) => Err(CliError::Unknown(format!("debug {other}"))),
            None => Err(CliError::MissingValue("debug")),
        };
    }
    if it.peek().is_some_and(|a| a == "diag") {
        it.next();
        return gorca_diag::parse_diag_args(it)
            .map(Parsed::Diag)
            .map_err(|e| CliError::Unknown(format!("diag: {e}")));
    }
    if it.peek().is_some_and(|a| a == "safe-mode") {
        it.next();
        return match (it.next().as_deref(), it.next()) {
            (Some("status"), None) => Ok(Parsed::SafeMode(SafeModeCmd::Status)),
            (Some("on"), None) => Ok(Parsed::SafeMode(SafeModeCmd::On)),
            (Some("off"), None) => Ok(Parsed::SafeMode(SafeModeCmd::Off)),
            (Some(other), _) => Err(CliError::Unknown(format!("safe-mode {other}"))),
            (None, _) => Err(CliError::MissingValue("safe-mode")),
        };
    }
    if it.peek().is_some_and(|a| a == "plugin") {
        it.next();
        let rest: Vec<String> = it.collect();
        if rest.len() == 1 && rest[0] == "pins" {
            return Ok(Parsed::PluginPins);
        }
        return parse_plugin(rest).map(Parsed::Plugin);
    }
    if it.peek().is_some_and(|a| a == "input") {
        it.next();
        return parse_input(it.collect()).map(Parsed::Input);
    }
    if it.peek().is_some_and(|a| a == "dict") {
        it.next();
        return parse_dict(it.collect()).map(Parsed::Dict);
    }
    if it.peek().is_some_and(|a| a == "ctl") {
        it.next();
        return crate::ctl_cli::parse(it.collect()).map(Parsed::Ctl);
    }
    if it.peek().is_some_and(|a| a == "settings") {
        it.next();
        let rest: Vec<String> = it.collect();
        if rest.len() > 1 || rest.first().is_some_and(|a| a.starts_with('-')) {
            return Err(CliError::Unknown(format!("settings {}", rest.join(" "))));
        }
        return Ok(Parsed::Settings(rest.into_iter().next()));
    }
    if it.peek().is_some_and(|a| a == "config") {
        it.next();
        return match (it.next().as_deref(), it.next(), it.next()) {
            (Some("check"), path, None) => {
                Ok(Parsed::Config(ConfigCmd::Check(path.map(PathBuf::from))))
            }
            (Some("defaults"), None, None) => Ok(Parsed::Config(ConfigCmd::Defaults)),
            (Some("print-default" | "--print-default"), None, None) => {
                Ok(Parsed::Config(ConfigCmd::PrintDefault))
            }
            (Some(other), _, _) => Err(CliError::Unknown(format!("config {other}"))),
            (None, _, _) => Err(CliError::MissingValue("config")),
        };
    }
    while let Some(arg) = it.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_owned(), Some(v.to_owned())),
            _ => (arg.clone(), None),
        };
        if inline.is_some()
            && matches!(
                flag.as_str(),
                "--no-keyboard"
                    | "--no-cues"
                    | "--no-pointer"
                    | "--impersonate-orca"
                    | "--no-enable"
                    | "--no-probe"
                    | "--safe-mode"
                    | "--help"
            )
        {
            return Err(CliError::Unknown(arg));
        }
        let mut value = |name: &'static str| -> Result<String, CliError> {
            inline
                .clone()
                .or_else(|| it.next())
                .ok_or(CliError::MissingValue(name))
        };
        match flag.as_str() {
            "-h" | "--help" => return Ok(Parsed::Help),
            "--no-keyboard" => opts.no_keyboard = true,
            "--no-cues" => opts.no_cues = true,
            "--sound-theme" => {
                opts.sound_theme_dirs
                    .insert(0, PathBuf::from(value("--sound-theme")?));
            }
            "--no-pointer" => opts.no_pointer = true,
            "--impersonate-orca" => opts.impersonate_orca = true,
            "--no-enable" => opts.no_enable = true,
            "--no-probe" => opts.no_probe = true,
            "--config" => opts.config_path = Some(PathBuf::from(value("--config")?)),
            "--weights-pack" => {
                opts.weights_pack = Some(PathBuf::from(value("--weights-pack")?));
            }
            "--state-dir" => opts.state_dir = Some(PathBuf::from(value("--state-dir")?)),
            "--safe-mode" => opts.safe_mode = true,
            "--speech" => {
                let v = value("--speech")?;
                opts.speech = match v.as_str() {
                    "auto" => SpeechMode::Auto,
                    "voicego" => SpeechMode::Voicego,
                    "ssip" => SpeechMode::Ssip,
                    _ => {
                        return Err(CliError::BadValue {
                            flag: "--speech",
                            value: v,
                            expected: "voicego, ssip or auto",
                        });
                    }
                };
            }
            "--voicego-socket" => {
                opts.voicego_socket = Some(PathBuf::from(value("--voicego-socket")?));
            }
            "--ssip-socket" => opts.ssip_socket = Some(PathBuf::from(value("--ssip-socket")?)),
            "--speech-peer-uid" => {
                let v = value("--speech-peer-uid")?;
                let uid = v.parse::<u32>().map_err(|_| CliError::BadValue {
                    flag: "--speech-peer-uid",
                    value: v,
                    expected: "a numeric uid",
                })?;
                opts.speech_peer_uids.push(uid);
            }
            "--bench-present-log" => {
                let v = value("--bench-present-log")?;
                let path = PathBuf::from(&v);
                let plain = path.is_absolute()
                    && path
                        .components()
                        .all(|c| !matches!(c, std::path::Component::ParentDir))
                    && path.file_name().is_some();
                if !plain {
                    return Err(CliError::BadValue {
                        flag: "--bench-present-log",
                        value: v,
                        expected: "an absolute path to a file without `..`",
                    });
                }
                opts.present_log = Some(path);
            }
            "--bench-fill-policy" => {
                let v = value("--bench-fill-policy")?;
                opts.fill_policy = match v.as_str() {
                    "r0" => FillChoice::R0,
                    "prefetch" | "candidate" => FillChoice::Prefetch,
                    _ => {
                        return Err(CliError::BadValue {
                            flag: "--bench-fill-policy",
                            value: v,
                            expected: "r0, prefetch or candidate",
                        });
                    }
                };
            }
            "--topology" => {
                let v = value("--topology")?;
                opts.topology = crate::topology::Arm::parse(&v).ok_or(CliError::BadValue {
                    flag: "--topology",
                    value: v,
                    expected: crate::topology::Arm::EXPECTED,
                })?;
            }
            "--topology-report" => opts.topology_report = Some(value("--topology-report")?),
            "--shell-cache-dump" => opts.shell_dump = true,
            "--ext-dir" => opts.ext_dir = Some(PathBuf::from(value("--ext-dir")?)),
            "--shell-policy" => {
                let v = value("--shell-policy")?;
                opts.shell_policy = ShellPolicyMode::parse(&v).ok_or(CliError::BadValue {
                    flag: "--shell-policy",
                    value: v,
                    expected: "auto or native",
                })?;
            }
            "--terminal-policy" => {
                let v = value("--terminal-policy")?;
                opts.terminal_policy = ShellPolicyMode::parse(&v).ok_or(CliError::BadValue {
                    flag: "--terminal-policy",
                    value: v,
                    expected: "auto or native",
                })?;
            }
            "--ext-settings" => {
                opts.ext_settings = Some(PathBuf::from(value("--ext-settings")?));
            }
            // Consumed at the top of `main` by `cpu_disable_arg`; kept for the plugin engine.
            "--cpu-disable" => opts.cpu_disable = Some(value("--cpu-disable")?),
            "--a11y-address" => opts.a11y_address = Some(value("--a11y-address")?),
            "--session-address" => opts.session_address = Some(value("--session-address")?),
            _ => return Err(CliError::Unknown(arg)),
        }
    }
    Ok(Parsed::Run(opts))
}

/// Result of `gorca doctor` (ADR-0012 §2.10): pending restart, first-party pin mismatches and
/// migration warnings for an old `/usr/local` or user-unit/extension install.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DoctorReport {
    pub pending_restart: bool,
    pub pin_mismatches: Vec<String>,
    pub warnings: Vec<String>,
}

/// True when another running `gorca` process executes a different (or unlinked) binary, which is
/// what an upgraded package looks like until the user restarts the daemon. Read-only `/proc`
/// observation; never signals or stops anything.
#[must_use]
pub fn running_gorca_pending_restart() -> bool {
    use std::os::unix::fs::MetadataExt as _;
    let Ok(current) = std::env::current_exe() else {
        return false;
    };
    let current = std::fs::canonicalize(&current).unwrap_or(current);
    let current_meta = std::fs::metadata(&current).ok();
    let self_pid = std::process::id();
    let Ok(rd) = std::fs::read_dir("/proc") else {
        return false;
    };
    for entry in rd.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == self_pid {
            continue;
        }
        let Ok(exe) = std::fs::read_link(entry.path().join("exe")) else {
            continue;
        };
        let Some(file_name) = exe.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let base = file_name.strip_suffix(" (deleted)").unwrap_or(file_name);
        if base != "gorca" {
            continue;
        }
        if file_name.ends_with(" (deleted)") {
            return true;
        }
        let canon = std::fs::canonicalize(&exe).unwrap_or(exe);
        if canon != current {
            return true;
        }
        if let (Some(cur), Ok(proc_meta)) =
            (&current_meta, std::fs::metadata(entry.path().join("exe")))
            && (cur.ino() != proc_meta.ino() || cur.dev() != proc_meta.dev())
        {
            return true;
        }
    }
    false
}

/// Compare installed first-party add-on packages against the compiled-in pin list. Returns one
/// short issue per unpinned or mismatched package under `first_party_dir`.
#[must_use]
pub fn pin_mismatches(first_party_dir: Option<&std::path::Path>) -> Vec<String> {
    let Some(dir) = first_party_dir else {
        return Vec::new();
    };
    let pins = gorca_plugin_host::package::parse_pins(crate::plugins::first_party_pins_text());
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut issues = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Ok(digest) = gorca_plugin_host::package::digest_dir(&path) else {
            continue;
        };
        match pins.iter().find(|p| p.id == name) {
            None => issues.push(format!("{name}: unpinned")),
            Some(pin) if pin.digest != digest => issues.push(format!("{name}: mismatch")),
            Some(_) => {}
        }
    }
    issues.sort();
    issues
}

/// Collect the doctor report from the resolved options and `/proc` (read-only).
#[must_use]
pub fn doctor_report(opts: &Options) -> DoctorReport {
    let pending_restart = running_gorca_pending_restart();
    let pin_mismatches = pin_mismatches(opts.plugins.first_party_dir.as_deref());
    let mut warnings = Vec::new();
    if std::path::Path::new("/usr/local/bin/gorca").exists() {
        warnings.push("/usr/local/bin/gorca".to_owned());
    }
    if let Some(home) = &opts.home {
        let unit_dir = home.join(".config/systemd/user");
        if let Ok(rd) = std::fs::read_dir(&unit_dir) {
            for entry in rd.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let ext = std::path::Path::new(&name)
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(str::to_ascii_lowercase);
                let is_unit = ext.as_deref() == Some("service") || ext.as_deref() == Some("timer");
                if is_unit && name.starts_with("gorca") {
                    warnings.push(entry.path().display().to_string());
                }
            }
        }
        let ext_dir = home.join(".local/share/gnome-shell/extensions");
        if let Ok(rd) = std::fs::read_dir(&ext_dir) {
            for entry in rd.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with("gorca") && entry.path().is_dir() {
                    warnings.push(entry.path().display().to_string());
                }
            }
        }
    }
    warnings.sort();
    DoctorReport {
        pending_restart,
        pin_mismatches,
        warnings,
    }
}

/// Render the doctor report as `key = value` lines with localized warnings.
#[must_use]
pub fn render_doctor_report(report: &DoctorReport, lang: gorca_i18n::Lang) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(out, "version = {}", gorca_core::onboarding::CURRENT_VERSION);
    let _ = writeln!(out, "pending_restart = {}", report.pending_restart);
    if report.pending_restart {
        let _ = writeln!(
            out,
            "warning = {}",
            gorca_i18n::t_in(lang, gorca_i18n::MsgId::DoctorPendingRestart)
        );
    }
    let _ = writeln!(out, "pin_mismatch = {}", !report.pin_mismatches.is_empty());
    for issue in &report.pin_mismatches {
        let _ = writeln!(out, "pin_issue = {issue}");
    }
    if !report.pin_mismatches.is_empty() {
        let ids = report.pin_mismatches.join(", ");
        let _ = writeln!(
            out,
            "warning = {}",
            gorca_i18n::tf_in(
                lang,
                gorca_i18n::MsgId::DoctorPinMismatch,
                &[("ids", gorca_i18n::Arg::from(ids.as_str()))]
            )
        );
    }
    let _ = writeln!(out, "diagnostics = gorca diag");
    for path in &report.warnings {
        let message = if path == "/usr/local/bin/gorca" {
            gorca_i18n::t_in(lang, gorca_i18n::MsgId::DoctorLocalBin).to_owned()
        } else if path.contains("/systemd/user/") {
            gorca_i18n::tf_in(
                lang,
                gorca_i18n::MsgId::DoctorUserUnit,
                &[("path", gorca_i18n::Arg::from(path.as_str()))],
            )
        } else {
            gorca_i18n::tf_in(
                lang,
                gorca_i18n::MsgId::DoctorExtensionCopy,
                &[("path", gorca_i18n::Arg::from(path.as_str()))],
            )
        };
        let _ = writeln!(out, "warning = {message}");
    }
    out
}

/// `gorca doctor`: print the report and succeed even when warnings are present.
#[must_use]
pub fn run_doctor_cmd(opts: &Options) -> (String, String, bool) {
    let lang = gorca_i18n::Lang::from_code(&opts.env_language);
    let report = doctor_report(opts);
    (render_doctor_report(&report, lang), String::new(), true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(args: &[&str]) -> Result<Parsed, CliError> {
        parse(args.iter().map(|s| (*s).to_owned()))
    }

    fn opts(args: &[&str]) -> Options {
        match p(args).unwrap() {
            Parsed::Run(o) => o,
            Parsed::Help
            | Parsed::Config(_)
            | Parsed::Plugin(_)
            | Parsed::PluginPins
            | Parsed::Input(_)
            | Parsed::Diag(_)
            | Parsed::SafeMode(_)
            | Parsed::Dict(_)
            | Parsed::Ctl(_)
            | Parsed::Settings(_)
            | Parsed::Debug(_)
            | Parsed::FieldExport(_)
            | Parsed::ContentExport(_)
            | Parsed::Weights(_)
            | Parsed::WebBridge(_)
            | Parsed::Takeover(_)
            | Parsed::Tutorial
            | Parsed::Onboarding(_)
            | Parsed::Guide(_)
            | Parsed::Doctor
            | Parsed::ImportOrca(_) => {
                panic!("unexpected help, config, plugin, input, diag, safe-mode or dict")
            }
        }
    }

    #[test]
    fn cpu_disable_flag_is_scanned_and_drives_the_plugin_engine() {
        let a = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            cpu_disable_arg(&a(&["--cpu-disable=avx2"])),
            Some("avx2".into())
        );
        assert_eq!(
            cpu_disable_arg(&a(&["--x", "--cpu-disable", "all"])),
            Some("all".into())
        );
        assert_eq!(cpu_disable_arg(&a(&["--cpu-disable"])), None);
        assert_eq!(cpu_disable_arg(&a(&[])), None);
        // Repeated: the last one wins in the scan and in `parse` (plugin engine).
        let twice = ["--cpu-disable=all", "--cpu-disable=avx2"];
        assert_eq!(cpu_disable_arg(&a(&twice)), Some("avx2".into()));
        assert!(!opts(&twice).with_env(|_| None).plugins.portable);
        let twice = ["--cpu-disable=avx2", "--cpu-disable=all"];
        assert_eq!(cpu_disable_arg(&a(&twice)), Some("all".into()));
        assert!(opts(&twice).with_env(|_| None).plugins.portable);
        // Repeated: the last one wins in the scan and in `parse` (plugin engine).
        let twice = ["--cpu-disable=all", "--cpu-disable=avx2"];
        assert_eq!(cpu_disable_arg(&a(&twice)), Some("avx2".into()));
        assert!(!opts(&twice).with_env(|_| None).plugins.portable);
        let twice = ["--cpu-disable=avx2", "--cpu-disable=all"];
        assert_eq!(cpu_disable_arg(&a(&twice)), Some("all".into()));
        assert!(opts(&twice).with_env(|_| None).plugins.portable);
        let env = |k: &str| (k == "GORCA_CPU_DISABLE").then(|| "all".to_owned());
        assert!(opts(&[]).with_env(env).plugins.portable);
        let partial = |k: &str| (k == "GORCA_CPU_DISABLE").then(|| "avx2".to_owned());
        assert!(!opts(&[]).with_env(partial).plugins.portable);
        // The flag wins over the environment.
        let o = opts(&["--cpu-disable=avx2"]).with_env(env);
        assert!(!o.plugins.portable);
        assert!(
            opts(&["--cpu-disable=portable"])
                .with_env(|_| None)
                .plugins
                .portable
        );
    }

    #[test]
    fn defaults_are_auto_speech_and_no_impersonation() {
        let o = opts(&[]);
        assert_eq!(o.speech, SpeechMode::Auto);
        assert!(!o.impersonate_orca && !o.no_keyboard && !o.no_enable);
    }

    #[test]
    fn speech_modes_parse_with_equals_and_space() {
        assert_eq!(opts(&["--speech=voicego"]).speech, SpeechMode::Voicego);
        assert_eq!(opts(&["--speech", "ssip"]).speech, SpeechMode::Ssip);
        assert_eq!(opts(&["--speech=auto"]).speech, SpeechMode::Auto);
    }

    #[test]
    fn the_presentation_log_needs_the_bench_flag_and_a_plain_absolute_path() {
        let o = opts(&["--bench-present-log=/run/user/1/p.jsonl"]);
        assert_eq!(
            o.present_log.as_deref(),
            Some(std::path::Path::new("/run/user/1/p.jsonl"))
        );
        assert!(opts(&[]).present_log.is_none());
        // The environment never switches it on.
        let env = |k: &str| (k == "GORCA_PRESENT_LOG").then(|| "/tmp/x.jsonl".to_owned());
        assert!(opts(&[]).with_env(env).present_log.is_none());
        for bad in ["rel.jsonl", "/a/../etc/x", "/", ""] {
            assert!(
                matches!(
                    p(&[&format!("--bench-present-log={bad}")]),
                    Err(CliError::BadValue { .. })
                ),
                "{bad}"
            );
        }
    }

    #[test]
    fn the_fill_policy_is_the_prefetch_unless_the_flag_asks_for_r0() {
        assert_eq!(opts(&[]).fill_policy, FillChoice::Prefetch);
        assert!(!opts(&[]).shell_dump);
        assert!(opts(&["--shell-cache-dump"]).shell_dump);
        assert_eq!(opts(&[]).ext_dir, None);
        assert_eq!(
            opts(&["--ext-dir=/x", "--ext-settings", "/y.toml"]).ext_dir,
            Some(PathBuf::from("/x"))
        );
        let from_env = opts(&[]).with_env(|k| (k == "GORCA_EXT_DIR").then(|| "/e".to_owned()));
        assert_eq!(from_env.ext_dir, Some(PathBuf::from("/e")));
        assert_eq!(
            opts(&["--bench-fill-policy=candidate"]).fill_policy,
            FillChoice::Prefetch
        );
        assert_eq!(
            opts(&["--bench-fill-policy=prefetch"]).fill_policy,
            FillChoice::Prefetch
        );
        assert_eq!(
            opts(&["--bench-fill-policy", "r0"]).fill_policy,
            FillChoice::R0
        );
        // The environment never changes it.
        let env = |k: &str| (k == "GORCA_FILL_POLICY").then(|| "r0".to_owned());
        assert_eq!(opts(&[]).with_env(env).fill_policy, FillChoice::Prefetch);
        assert!(matches!(
            p(&["--bench-fill-policy=zzz"]),
            Err(CliError::BadValue { .. })
        ));
    }

    #[test]
    fn sound_theme_candidates_are_the_flag_then_the_environment_then_the_data_dirs() {
        let env = |k: &str| match k {
            "GORCA_SOUND_THEME" => Some("/e/theme".to_owned()),
            "XDG_DATA_HOME" => Some("/xdg".to_owned()),
            _ => None,
        };
        let o = opts(&["--sound-theme=/f/theme"]).with_env(env);
        assert!(!o.no_cues);
        assert_eq!(
            o.sound_theme_dirs,
            [
                PathBuf::from("/f/theme"),
                PathBuf::from("/e/theme"),
                PathBuf::from("/xdg/gorca/sounds/default"),
                PathBuf::from("/usr/share/gorca/sounds/default"),
            ]
        );
        let home = |k: &str| (k == "HOME").then(|| "/home/u".to_owned());
        assert_eq!(
            opts(&["--no-cues"]).with_env(home).sound_theme_dirs[0],
            PathBuf::from("/home/u/.local/share/gorca/sounds/default")
        );
        assert!(opts(&["--no-cues"]).no_cues);
    }

    #[test]
    fn flags_and_paths() {
        let o = opts(&[
            "--no-keyboard",
            "--impersonate-orca",
            "--voicego-socket=/run/v.sock",
            "--ssip-socket",
            "/run/s.sock",
            "--a11y-address=unix:path=/x",
            "--no-enable",
        ]);
        assert!(o.no_keyboard && o.impersonate_orca && o.no_enable);
        assert_eq!(
            o.voicego_socket.as_deref(),
            Some(std::path::Path::new("/run/v.sock"))
        );
        assert_eq!(
            o.ssip_socket.as_deref(),
            Some(std::path::Path::new("/run/s.sock"))
        );
        assert_eq!(o.a11y_address.as_deref(), Some("unix:path=/x"));
    }

    #[test]
    fn environment_fills_only_what_flags_left_open() {
        let env = |k: &str| match k {
            "GORCA_SPEECH_BACKEND" => Some("ssip".to_owned()),
            "GORCA_SPEECH_SOCKET" => Some("/run/e.sock".to_owned()),
            "GORCA_A11Y_BUS_ADDRESS" => Some("unix:path=/e".to_owned()),
            _ => None,
        };
        let o = opts(&[]).with_env(env);
        assert_eq!(o.speech, SpeechMode::Ssip);
        assert_eq!(
            o.ssip_socket.as_deref(),
            Some(std::path::Path::new("/run/e.sock"))
        );
        assert_eq!(o.a11y_address.as_deref(), Some("unix:path=/e"));
        // Flags win.
        let o = opts(&[
            "--speech=voicego",
            "--voicego-socket=/f.sock",
            "--a11y-address=unix:path=/f",
        ])
        .with_env(env);
        assert_eq!(o.speech, SpeechMode::Voicego);
        assert_eq!(
            o.voicego_socket.as_deref(),
            Some(std::path::Path::new("/f.sock"))
        );
        assert_eq!(o.a11y_address.as_deref(), Some("unix:path=/f"));
        // A socket without a backend goes to voicego, the primary.
        let only_sock = |k: &str| (k == "GORCA_SPEECH_SOCKET").then(|| "/s.sock".to_owned());
        assert_eq!(
            opts(&[]).with_env(only_sock).voicego_socket.as_deref(),
            Some(std::path::Path::new("/s.sock"))
        );
    }

    #[test]
    fn config_paths_and_platform_facts_come_from_flags_then_the_environment() {
        let env = |k: &str| match k {
            "XDG_CONFIG_HOME" => Some("/xdg".to_owned()),
            "HOME" => Some("/home/u".to_owned()),
            "GORCA_REPEAT_DELAY_MS" => Some("300".to_owned()),
            "GORCA_XKB_OPTIONS" => Some("grp:caps_toggle".to_owned()),
            "GORCA_CLOCK_24H" => Some("0".to_owned()),
            _ => None,
        };
        let o = opts(&[]).with_env(env);
        assert_eq!(
            o.config_path.as_deref(),
            Some(std::path::Path::new("/xdg/gorca/gorca.toml"))
        );
        assert_eq!(o.platform.repeat_delay_ms, Some(300));
        assert_eq!(o.platform.xkb_options.as_deref(), Some("grp:caps_toggle"));
        assert_eq!(o.platform.clock_24h, Some(false));
        let home_only = |k: &str| (k == "HOME").then(|| "/home/u".to_owned());
        assert_eq!(
            opts(&[]).with_env(home_only).config_path.as_deref(),
            Some(std::path::Path::new("/home/u/.config/gorca/gorca.toml"))
        );
        assert_eq!(
            opts(&["--config=/etc/g.toml"])
                .with_env(env)
                .config_path
                .as_deref(),
            Some(std::path::Path::new("/etc/g.toml"))
        );
        assert!(opts(&["--no-probe"]).no_probe);
        assert!(
            Options::isolated(
                "a",
                "b",
                std::path::Path::new("/v"),
                std::path::Path::new("/s")
            )
            .config_path
            .is_none()
        );
    }

    #[test]
    fn plugin_subcommands() {
        use gorca_plugin_host::admin::Cmd;
        assert_eq!(
            p(&["plugin", "list"]),
            Ok(Parsed::Plugin(Cmd::List { json: false }))
        );
        assert_eq!(
            p(&["plugin", "list", "--json"]),
            Ok(Parsed::Plugin(Cmd::List { json: true }))
        );
        assert_eq!(
            p(&["plugin", "trust", "example.a", "--digest", "ab", "--yes"]),
            Ok(Parsed::Plugin(Cmd::Trust {
                id: "example.a".into(),
                digest: Some("ab".into()),
                yes: true,
                consent: vec![]
            }))
        );
        assert_eq!(
            p(&["plugin", "trust", "example.a", "--consent=act"]),
            Ok(Parsed::Plugin(Cmd::Trust {
                id: "example.a".into(),
                digest: None,
                yes: false,
                consent: vec!["act".into()]
            }))
        );
        assert_eq!(
            p(&["plugin", "install", "/x"]),
            Ok(Parsed::Plugin(Cmd::Install(PathBuf::from("/x"))))
        );
        assert_eq!(p(&["plugin", "pins"]), Ok(Parsed::PluginPins));
        assert!(p(&["plugin", "pins", "extra"]).is_err());
        assert!(p(&["plugin"]).is_err());
        assert!(p(&["plugin", "frob"]).is_err());
        assert!(p(&["plugin", "info"]).is_err());
        assert!(p(&["plugin", "info", "a", "b"]).is_err());
        assert!(p(&["plugin", "info", "a", "--yes"]).is_err());
        assert!(p(&["plugin", "list", "extra"]).is_err());
    }

    #[test]
    fn config_subcommands() {
        assert_eq!(
            p(&["config", "check"]),
            Ok(Parsed::Config(ConfigCmd::Check(None)))
        );
        assert_eq!(
            p(&["config", "check", "/x.toml"]),
            Ok(Parsed::Config(ConfigCmd::Check(Some(PathBuf::from(
                "/x.toml"
            )))))
        );
        assert_eq!(
            p(&["config", "defaults"]),
            Ok(Parsed::Config(ConfigCmd::Defaults))
        );
        assert_eq!(
            p(&["config", "print-default"]).unwrap(),
            Parsed::Config(ConfigCmd::PrintDefault)
        );
        assert!(p(&["config"]).is_err());
        assert!(p(&["config", "frob"]).is_err());
    }

    #[test]
    fn peer_uids_are_explicit_and_repeatable() {
        assert!(opts(&[]).speech_peer_uids.is_empty(), "same-uid default");
        let o = opts(&["--speech-peer-uid=0", "--speech-peer-uid", "115"]);
        assert_eq!(o.speech_peer_uids, [0, 115]);
        assert!(matches!(
            p(&["--speech-peer-uid=root"]),
            Err(CliError::BadValue { .. })
        ));
    }

    #[test]
    fn errors_are_specific() {
        assert_eq!(
            p(&["--bogus"]),
            Err(CliError::Unknown("--bogus".to_owned()))
        );
        assert_eq!(p(&["--speech"]), Err(CliError::MissingValue("--speech")));
        assert!(matches!(
            p(&["--speech=festival"]),
            Err(CliError::BadValue {
                flag: "--speech",
                ..
            })
        ));
        assert_eq!(p(&["--help"]), Ok(Parsed::Help));
        // A value-less switch must not swallow `=`-less lookalikes.
        assert_eq!(
            p(&["--no-keyboard=1"]),
            Err(CliError::Unknown("--no-keyboard=1".to_owned()))
        );
    }

    #[test]
    fn state_dir_safe_mode_and_test_knobs() {
        let o = opts(&["--state-dir", "/run/user/1000/gorca-test"]).with_env(|_| None);
        assert_eq!(
            o.state_dir.as_deref(),
            Some(std::path::Path::new("/run/user/1000/gorca-test"))
        );
        assert_eq!(o.layout.state_dir, Some(o.state_dir.clone().unwrap()));
        let env = |k: &str| match k {
            "GORCA_SAFE_MODE" | "GORCA_TEST_PLUGIN_TRAP" => Some("1".to_owned()),
            "GORCA_TEST_STALL" => Some("reader:250".to_owned()),
            "GORCA_TEST_PANIC" => Some("speech".to_owned()),
            "STATE_DIRECTORY" => Some("/srv/state".to_owned()),
            _ => None,
        };
        let o = opts(&[]).with_env(env);
        assert!(o.safe_mode);
        assert_eq!(o.test_stall, Some(("reader".to_owned(), Some(250))));
        assert_eq!(o.test_panic.as_deref(), Some("speech"));
        assert!(o.test_plugin_trap);
        assert_eq!(
            o.layout.state_dir,
            Some(std::path::PathBuf::from("/srv/state"))
        );
        let o = opts(&["--safe-mode"]).with_env(|_| None);
        assert!(o.safe_mode);
        assert!(p(&["--safe-mode=1"]).is_err(), "a switch takes no value");
    }

    #[test]
    fn diag_and_safe_mode_subcommands() {
        let Parsed::Diag(d) = p(&["diag", "--out", "/tmp/b.tar.zst", "--no-journal"]).unwrap()
        else {
            panic!("diag");
        };
        assert_eq!(
            d.out.as_deref(),
            Some(std::path::Path::new("/tmp/b.tar.zst"))
        );
        assert!(d.no_journal);
        assert!(
            p(&["diag", "--with-presentation-log"]).is_err(),
            "the presentation log opt-in was removed from the CLI"
        );
        assert!(p(&["diag", "--bogus"]).is_err());
        assert_eq!(
            p(&["safe-mode", "status"]),
            Ok(Parsed::SafeMode(SafeModeCmd::Status))
        );
        assert_eq!(
            p(&["safe-mode", "on"]),
            Ok(Parsed::SafeMode(SafeModeCmd::On))
        );
        assert_eq!(
            p(&["safe-mode", "off"]),
            Ok(Parsed::SafeMode(SafeModeCmd::Off))
        );
        assert!(p(&["safe-mode"]).is_err());
        assert!(p(&["safe-mode", "maybe"]).is_err());
        assert!(p(&["safe-mode", "off", "extra"]).is_err());
    }

    #[test]
    fn input_subcommand_lists_and_resets_with_an_optional_config_path() {
        assert_eq!(
            p(&["input", "list"]),
            Ok(Parsed::Input(InputCmd {
                action: InputAction::List,
                config_path: None,
            }))
        );
        assert_eq!(
            p(&["input", "list", "--config=/tmp/g.toml"]),
            Ok(Parsed::Input(InputCmd {
                action: InputAction::List,
                config_path: Some(std::path::PathBuf::from("/tmp/g.toml")),
            }))
        );
        assert_eq!(
            p(&[
                "input",
                "--config",
                "/tmp/g",
                "reset",
                "https://term.example.org"
            ]),
            Ok(Parsed::Input(InputCmd {
                action: InputAction::ResetKey("https://term.example.org".to_owned()),
                config_path: Some(std::path::PathBuf::from("/tmp/g")),
            }))
        );
        assert_eq!(
            p(&["input", "reset", "name:Game"]),
            Ok(Parsed::Input(InputCmd {
                action: InputAction::ResetKey("name:Game".to_owned()),
                config_path: None,
            }))
        );
        assert_eq!(
            p(&["input", "reset", "--all"]),
            Ok(Parsed::Input(InputCmd {
                action: InputAction::ResetAll,
                config_path: None,
            }))
        );
    }

    #[test]
    fn dict_commands_parse_their_flags_and_reject_stray_ones() {
        use std::path::PathBuf;
        let kind = gorca_speech::dict::RuleKind::Word;
        assert_eq!(
            p(&["dict", "list"]),
            Ok(Parsed::Dict(DictCmd::List(DictList {
                file: None,
                config_path: None,
            })))
        );
        assert_eq!(
            p(&[
                "dict",
                "list",
                "--file",
                "/tmp/d.toml",
                "--config=/tmp/g.toml"
            ]),
            Ok(Parsed::Dict(DictCmd::List(DictList {
                file: Some(PathBuf::from("/tmp/d.toml")),
                config_path: Some(PathBuf::from("/tmp/g.toml")),
            })))
        );
        assert_eq!(
            p(&["dict", "check", "/tmp/d.toml"]),
            Ok(Parsed::Dict(DictCmd::Check(DictCheck {
                path: Some(PathBuf::from("/tmp/d.toml")),
                config_path: None,
            })))
        );
        assert_eq!(
            p(&[
                "dict",
                "add",
                "--file",
                "/tmp/d.toml",
                "--match=word",
                "--pattern",
                "a",
                "--replace",
                "b",
                "--case",
                "--lang",
                "ru",
                "--force"
            ]),
            Ok(Parsed::Dict(DictCmd::Add(DictAdd {
                file: PathBuf::from("/tmp/d.toml"),
                kind,
                pattern: "a".to_owned(),
                replace: "b".to_owned(),
                case: true,
                lang: Some("ru".to_owned()),
                force: true,
                config_path: None,
            })))
        );
        assert_eq!(
            p(&["dict", "remove", "--file", "/tmp/d.toml", "3"]),
            Ok(Parsed::Dict(DictCmd::Remove(DictRemove {
                file: PathBuf::from("/tmp/d.toml"),
                selector: "3".to_owned(),
                force: false,
                config_path: None,
            })))
        );
        assert_eq!(
            p(&[
                "dict",
                "import",
                "--format",
                "nvda",
                "--into",
                "voice:milena",
                "--lang",
                "ru",
                "--force",
                "/tmp/in.tsv"
            ]),
            Ok(Parsed::Dict(DictCmd::Import(DictImport {
                format: DictFormat::Nvda,
                into: "voice:milena".to_owned(),
                file: PathBuf::from("/tmp/in.tsv"),
                lang: Some("ru".to_owned()),
                force: true,
                config_path: None,
            })))
        );
        assert_eq!(
            p(&[
                "dict",
                "export",
                "--format=orca",
                "--from",
                "default",
                "--out",
                "/tmp/o.tsv"
            ]),
            Ok(Parsed::Dict(DictCmd::Export(DictExport {
                format: DictFormat::Orca,
                from: "default".to_owned(),
                out: Some(PathBuf::from("/tmp/o.tsv")),
                config_path: None,
            })))
        );
        assert_eq!(
            p(&[
                "dict",
                "preview",
                "--text",
                "hello",
                "--lang",
                "en",
                "--punct",
                "all",
                "--file",
                "/tmp/a.toml",
                "--file=/tmp/b.dic"
            ]),
            Ok(Parsed::Dict(DictCmd::Preview(DictPreview {
                text: "hello".to_owned(),
                lang: Some("en".to_owned()),
                punct: Some("all".to_owned()),
                files: vec![PathBuf::from("/tmp/a.toml"), PathBuf::from("/tmp/b.dic"),],
                config_path: None,
            })))
        );
        for bad in [
            vec!["dict"],
            vec!["dict", "bogus"],
            vec![
                "dict",
                "add",
                "--file",
                "/tmp/d.toml",
                "--match",
                "word",
                "--pattern",
                "a",
            ],
            vec![
                "dict",
                "add",
                "--file",
                "/tmp/d.toml",
                "--match",
                "bogus",
                "--pattern",
                "a",
                "--replace",
                "b",
            ],
            vec!["dict", "remove", "--file", "/tmp/d.toml"],
            vec!["dict", "import", "--into", "default", "/tmp/in.tsv"],
            vec![
                "dict",
                "import",
                "--format",
                "bogus",
                "--into",
                "default",
                "/tmp/in.tsv",
            ],
            vec!["dict", "export", "--format", "nvda"],
            vec![
                "dict", "export", "--format", "nvda", "--from", "default", "--force",
            ],
            vec!["dict", "preview"],
            vec!["dict", "list", "--force"],
            vec!["dict", "check", "a", "b"],
            vec![
                "dict",
                "add",
                "--file",
                "/tmp/d.toml",
                "--match",
                "word",
                "--pattern",
                "a",
                "--replace",
                "b",
                "--out",
                "/tmp/x",
            ],
        ] {
            assert!(p(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn input_commands_parse_reset_variants() {
        for bad in [
            vec!["input"],
            vec!["input", "reset"],
            vec!["input", "reset", "--all", "https://a.example"],
            vec!["input", "reset", "a", "b"],
            vec!["input", "reset", "a", "--all"],
            vec!["input", "list", "extra"],
            vec!["input", "list", "--all"],
            vec!["input", "bogus"],
            vec!["input", "list", "--config"],
            vec!["input", "list", "--bogus"],
        ] {
            assert!(p(&bad).is_err(), "{bad:?}");
        }
    }
    #[test]
    fn weights_verify_parses_and_pack_path_resolves() {
        assert_eq!(
            p(&["weights", "verify", "/w.gwgt"]),
            Ok(Parsed::Weights(WeightsCmd::Verify {
                path: Some(PathBuf::from("/w.gwgt")),
                json: false,
            }))
        );
        assert_eq!(
            p(&["weights", "verify", "--json"]),
            Ok(Parsed::Weights(WeightsCmd::Verify {
                path: None,
                json: true,
            }))
        );
        assert_eq!(
            p(&["weights", "verify", "--weights-pack=/w.gwgt"]),
            Ok(Parsed::Weights(WeightsCmd::Verify {
                path: Some(PathBuf::from("/w.gwgt")),
                json: false,
            }))
        );
        for bad in [
            vec!["weights"],
            vec!["weights", "bogus"],
            vec!["weights", "verify", "a", "b"],
            vec!["weights", "verify", "--bogus"],
        ] {
            assert!(p(&bad).is_err(), "{bad:?}");
        }
        let from_flag = opts(&["--weights-pack", "/flag.gwgt"]);
        assert_eq!(
            from_flag.weights_pack.as_deref(),
            Some(std::path::Path::new("/flag.gwgt"))
        );
        let from_env = Options::default()
            .with_env(|k| (k == "GORCA_WEIGHTS_PACK").then(|| "/env.gwgt".to_owned()));
        assert_eq!(
            from_env.weights_pack.as_deref(),
            Some(std::path::Path::new("/env.gwgt"))
        );
        let from_xdg =
            Options::default().with_env(|k| (k == "XDG_DATA_HOME").then(|| "/data".to_owned()));
        assert_eq!(
            from_xdg.data_home.as_deref(),
            Some(std::path::Path::new("/data"))
        );
        assert_eq!(
            from_xdg.weights_pack.as_deref(),
            Some(std::path::Path::new(
                "/data/gorca/weights/gorca-weights-v1.gwgt"
            ))
        );
        let from_home =
            Options::default().with_env(|k| (k == "HOME").then(|| "/home/u".to_owned()));
        assert_eq!(
            from_home.weights_pack.as_deref(),
            Some(std::path::Path::new(
                "/home/u/.local/share/gorca/weights/gorca-weights-v1.gwgt"
            ))
        );
    }

    #[test]
    fn braille_helper_override_comes_from_the_environment() {
        let o = Options::default()
            .with_env(|k| (k == "GORCA_BRAILLE_HELPER").then(|| "/opt/gorca/helper".to_owned()));
        assert_eq!(
            o.braille_helper.as_deref(),
            Some(std::path::Path::new("/opt/gorca/helper"))
        );
        let empty =
            Options::default().with_env(|k| (k == "GORCA_BRAILLE_HELPER").then(String::new));
        assert!(empty.braille_helper.is_none());
    }

    #[test]
    fn takeover_and_import_orca_parse() {
        assert_eq!(
            p(&["takeover", "enable"]),
            Ok(Parsed::Takeover(crate::takeover::TakeoverCmd::Enable))
        );
        assert_eq!(
            p(&["takeover", "disable"]),
            Ok(Parsed::Takeover(crate::takeover::TakeoverCmd::Disable))
        );
        assert_eq!(
            p(&["takeover", "status"]),
            Ok(Parsed::Takeover(crate::takeover::TakeoverCmd::Status))
        );
        assert_eq!(
            p(&["import-orca", "--dry-run"]),
            Ok(Parsed::ImportOrca(crate::orca_import::ImportOrcaCmd {
                dry_run: true,
                yes: false,
            }))
        );
        assert_eq!(
            p(&["import-orca", "--yes"]),
            Ok(Parsed::ImportOrca(crate::orca_import::ImportOrcaCmd {
                dry_run: false,
                yes: true,
            }))
        );
        assert_eq!(
            p(&["import-orca"]),
            Ok(Parsed::ImportOrca(
                crate::orca_import::ImportOrcaCmd::default()
            ))
        );
        for bad in [
            vec!["takeover"],
            vec!["takeover", "bogus"],
            vec!["takeover", "enable", "extra"],
            vec!["import-orca", "--bogus"],
            vec!["import-orca", "file"],
        ] {
            assert!(p(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn onboarding_tutorial_help_and_doctor_parse() {
        assert_eq!(p(&["tutorial"]), Ok(Parsed::Tutorial));
        assert_eq!(
            p(&["onboarding", "start"]),
            Ok(Parsed::Onboarding(
                crate::onboarding::OnboardingCliAction::Start
            ))
        );
        assert_eq!(
            p(&["onboarding", "reset"]),
            Ok(Parsed::Onboarding(
                crate::onboarding::OnboardingCliAction::Reset
            ))
        );
        assert_eq!(
            p(&["onboarding", "status"]),
            Ok(Parsed::Onboarding(
                crate::onboarding::OnboardingCliAction::Status
            ))
        );
        assert_eq!(p(&["help"]), Ok(Parsed::Guide(None)));
        assert_eq!(
            p(&["help", "getting-started"]),
            Ok(Parsed::Guide(Some("getting-started".to_owned())))
        );
        assert_eq!(p(&["doctor"]), Ok(Parsed::Doctor));
        assert_eq!(
            p(&["webbridge", "status", "--browser", "firefox"]),
            Ok(Parsed::WebBridge(crate::webbridge_cli::WebBridgeCmd {
                action: crate::webbridge_cli::WebBridgeAction::Status,
                browsers: vec![gorca_webbridge::admin::Browser::Firefox],
                host: None,
                home: None,
                chromium_user_data_dir: None,
                google_chrome_user_data_dir: None,
                extension_id: None,
            }))
        );
        assert!(matches!(
            p(&["webbridge", "install", "--host=/usr/libexec/gorca/gorca-webbridge"]),
            Ok(Parsed::WebBridge(cmd)) if cmd.host.is_some()
        ));
        assert!(p(&["webbridge", "bogus"]).is_err());
        assert!(p(&["webbridge", "install", "--browser", "mosaic"]).is_err());
        for bad in [
            vec!["tutorial", "extra"],
            vec!["onboarding"],
            vec!["onboarding", "bogus"],
            vec!["onboarding", "start", "extra"],
            vec!["help", "a", "b"],
            vec!["help", "--bad"],
            vec!["doctor", "extra"],
        ] {
            assert!(p(&bad).is_err(), "{bad:?}");
        }
        assert!(USAGE.contains("gorca tutorial"));
        assert!(USAGE.contains("gorca onboarding start|reset|status"));
        assert!(USAGE.contains("gorca help [topic]"));
        assert!(USAGE.contains("gorca doctor"));
        assert!(USAGE.contains("GORCA_ONBOARDING=0"));
    }

    #[test]
    fn onboarding_env_matrix_and_doctor_report() {
        let off =
            Options::default().with_env(|k| (k == "GORCA_ONBOARDING").then(|| "0".to_owned()));
        assert!(off.onboarding_disabled);
        let private =
            Options::default().with_env(|k| (k == "GORCA_PRIVATE_SESSION").then(|| "1".to_owned()));
        assert!(private.onboarding_disabled);
        let forced = Options::default().with_env(|k| match k {
            "GORCA_PRIVATE_SESSION" | "GORCA_ONBOARDING" => Some("1".to_owned()),
            _ => None,
        });
        assert!(!forced.onboarding_disabled);
        let on =
            Options::default().with_env(|k| (k == "GORCA_ONBOARDING").then(|| "on".to_owned()));
        assert!(!on.onboarding_disabled);

        let dir = std::env::temp_dir().join(format!("gorca-doctor-cli-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let unit = dir.join(".config/systemd/user/gorca.service");
        let ext = dir.join(".local/share/gnome-shell/extensions/gorca@local");
        std::fs::create_dir_all(unit.parent().expect("parent")).expect("dirs");
        std::fs::create_dir_all(&ext).expect("dirs");
        std::fs::write(&unit, "").expect("unit");
        let opts = Options {
            home: Some(dir.clone()),
            env_language: "en".to_owned(),
            ..Options::default()
        };
        let warnings = doctor_report(&opts).warnings;
        assert!(
            warnings.iter().any(|w| w == &unit.display().to_string()),
            "{warnings:?}"
        );
        assert!(
            warnings.iter().any(|w| w == &ext.display().to_string()),
            "{warnings:?}"
        );

        let report = DoctorReport {
            pending_restart: false,
            pin_mismatches: vec!["gorca.x: mismatch".to_owned()],
            warnings: vec!["/usr/local/bin/gorca".to_owned()],
        };
        let text = render_doctor_report(&report, gorca_i18n::Lang::En);
        assert!(text.contains("pending_restart = false"), "{text}");
        assert!(text.contains("pin_mismatch = true"), "{text}");
        assert!(text.contains("pin_issue = gorca.x: mismatch"), "{text}");
        assert!(text.contains("First-party add-on"), "{text}");
        assert!(text.contains("/usr/local/bin/gorca"), "{text}");
        let ru = render_doctor_report(&report, gorca_i18n::Lang::Ru);
        assert!(ru.contains("Несовпадение"), "{ru}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
