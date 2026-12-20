// SPDX-License-Identifier: GPL-3.0-or-later
//! `gorca ctl ...`: a thin client of the Control1 D-Bus API (ADR-0011 §2.8). No direct file
//! writes and no daemon imports beyond the wire types: every operation calls Control1 through
//! `gorca_dbus::call_method` with a deadline. Exit codes: 0 success, 1 refused (diagnostics
//! printed), 2 usage, 3 unavailable/timeout/owner mismatch.

use std::collections::HashMap;
use std::io::{Read as _, Seek as _, Write as _};
use std::os::fd::OwnedFd as StdFd;
use std::time::{Duration, Instant};

use gorca_config::Value;
use gorca_config::control::{TriggerSpec, TriggerSpecKind};
use gorca_rt::Deadline;
use serde::Serialize;
use zbus::zvariant::{DynamicType, OwnedFd, OwnedValue, Type};

use crate::cli::CliError;
use crate::control::wire::{
    CmdInfoWire, CueInfoWire, DiagWire, DictInfoWire, ExtInfoWire, KeyDefWire, ProfileInfoWire,
    RuleWire, SymInfoWire, SymRuleWire, VoiceInfoWire,
};
use crate::control::{encode_trigger, value_to_wire};

const DEST: &str = "org.gorca.Control1";
const PATH: &str = "/org/gorca/Control1";
const ROOT: &str = "org.gorca.Control1";
const SETTINGS: &str = "org.gorca.Control1.Settings";
const PROFILES: &str = "org.gorca.Control1.Profiles";
const DICTS: &str = "org.gorca.Control1.Dictionaries";
const SYMBOLS: &str = "org.gorca.Control1.Symbols";
const SPEECH: &str = "org.gorca.Control1.Speech";
const COMMANDS: &str = "org.gorca.Control1.Commands";
const EXTENSIONS: &str = "org.gorca.Control1.Extensions";

/// Global options of one `gorca ctl` run.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Globals {
    pub json: bool,
    pub lang: Option<String>,
    pub ctx: Vec<(String, String)>,
}

/// A parsed `gorca ctl` command.
#[derive(Clone, Debug, PartialEq)]
pub struct CtlCmd {
    pub globals: Globals,
    pub op: Op,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    Status,
    Schema,
    Get {
        keys: Vec<String>,
    },
    GetLayer {
        target: String,
    },
    Set {
        target: String,
        key: String,
        value: String,
    },
    Reset {
        target: String,
        key: String,
    },
    Dirty,
    Save,
    Revert,
    Reload,
    Diag,
    Restart,
    SafeMode(bool),
    ProfilesList,
    ProfileCreate {
        name: String,
        triggers: Vec<TriggerSpec>,
    },
    ProfileRename {
        id: String,
        name: String,
    },
    ProfileDelete {
        id: String,
    },
    ProfileEnabled {
        id: String,
        on: bool,
    },
    Pins,
    SetPin {
        app: String,
        pin: String,
    },
    ProfileActive,
    DictList,
    DictRules {
        id: String,
        offset: u32,
        limit: u32,
    },
    DictPut {
        id: String,
        rule: HashMap<String, OwnedValue>,
    },
    DictDelete {
        id: String,
        rule_id: u32,
    },
    DictImport {
        id: String,
        format: String,
        file: String,
    },
    DictExport {
        id: String,
        format: String,
        out: Option<String>,
    },
    DictPreview {
        text: String,
        lang: String,
        app: String,
    },
    SymList,
    SymRules {
        tag: String,
        offset: u32,
        limit: u32,
    },
    SymPut {
        tag: String,
        rule: HashMap<String, OwnedValue>,
    },
    SymDelete {
        tag: String,
        rule_id: u32,
    },
    SymImport {
        tag: String,
        format: String,
        file: String,
    },
    Voices {
        lang: String,
    },
    PreviewVoice {
        voice: String,
        text: String,
    },
    CueList,
    CuePlay {
        id: String,
    },
    CommandsList {
        app: String,
    },
    CommandsBind {
        ctx: String,
        chord: String,
        cmd: String,
    },
    CommandsUnbind {
        ctx: String,
        chord: String,
    },
    ExtList,
    ExtEnabled {
        id: String,
        on: bool,
    },
    Viewer,
}

fn parse_value(text: &str) -> Value {
    if (text.starts_with('[') || text.starts_with('{'))
        && let Ok(json) = serde_json::from_str::<serde_json::Value>(text)
    {
        match json {
            serde_json::Value::Array(items) => {
                if let Some(list) = items
                    .into_iter()
                    .map(|v| v.as_str().map(str::to_owned))
                    .collect::<Option<Vec<_>>>()
                {
                    return Value::StrList(list);
                }
            }
            serde_json::Value::Object(map) => {
                if let Some(m) = map
                    .into_iter()
                    .map(|(k, v)| v.as_bool().map(|b| (k, b)))
                    .collect::<Option<std::collections::BTreeMap<_, _>>>()
                {
                    return Value::Map(m);
                }
            }
            _ => {}
        }
    }
    if text == "true" {
        Value::Bool(true)
    } else if text == "false" {
        Value::Bool(false)
    } else if let Ok(n) = text.parse::<i64>() {
        Value::Int(n)
    } else {
        Value::Str(text.to_owned())
    }
}

fn parse_owned_str(
    into: &mut HashMap<String, OwnedValue>,
    key: &str,
    value: impl Into<String>,
) -> Result<(), CliError> {
    let s = value.into();
    let v = zbus::zvariant::Value::from(s.as_str())
        .try_to_owned()
        .map_err(|_| CliError::BadValue {
            flag: "ctl",
            value: s.clone(),
            expected: "a D-Bus value",
        })?;
    into.insert(key.to_owned(), v);
    Ok(())
}

fn parse_requested_int(s: &str, what: &'static str) -> Result<u32, CliError> {
    s.parse::<u32>().map_err(|_| CliError::BadValue {
        flag: what,
        value: s.to_owned(),
        expected: "a positive integer",
    })
}

fn take_value(
    inline: Option<String>,
    it: &mut impl Iterator<Item = String>,
    name: &'static str,
) -> Result<String, CliError> {
    inline
        .or_else(|| it.next())
        .ok_or(CliError::MissingValue(name))
}

/// Parse the arguments after `gorca ctl`.
pub fn parse(args: Vec<String>) -> Result<CtlCmd, CliError> {
    let mut globals = Globals::default();
    let mut pos: Vec<String> = Vec::new();
    let mut it = args.into_iter();
    let mut format: Option<String> = None;
    let mut case = false;
    let mut level: Option<String> = None;
    let mut preserve: Option<String> = None;
    let mut app_flag: Option<String> = None;
    let mut text_flag: Option<String> = None;
    let mut out_flag: Option<String> = None;
    let mut global_flag = false;
    let mut profile_flag: Option<String> = None;
    while let Some(a) = it.next() {
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_owned(), Some(v.to_owned())),
            _ => (a.clone(), None),
        };
        match flag.as_str() {
            "--json" if inline.is_none() => globals.json = true,
            "--lang" => globals.lang = Some(take_value(inline, &mut it, "--lang")?),
            "--ctx" => {
                let v = take_value(inline, &mut it, "--ctx")?;
                let (k, val) = v.split_once('=').ok_or_else(|| CliError::BadValue {
                    flag: "--ctx",
                    value: v.clone(),
                    expected: "key=value",
                })?;
                globals.ctx.push((k.to_owned(), val.to_owned()));
            }
            "--format" => format = Some(take_value(inline, &mut it, "--format")?),
            "--case" if inline.is_none() => case = true,
            "--level" => level = Some(take_value(inline, &mut it, "--level")?),
            "--preserve" => preserve = Some(take_value(inline, &mut it, "--preserve")?),
            "--app" => {
                let v = take_value(inline, &mut it, "--app")?;
                globals.ctx.push(("app".to_owned(), v.clone()));
                app_flag = Some(v);
            }
            "--host" => {
                let v = take_value(inline, &mut it, "--host")?;
                globals.ctx.push(("host".to_owned(), v));
            }
            "--context" => {
                let v = take_value(inline, &mut it, "--context")?;
                globals.ctx.push(("context".to_owned(), v));
            }
            "--global" if inline.is_none() => global_flag = true,
            "--profile" => {
                let v = take_value(inline, &mut it, "--profile")?;
                profile_flag = Some(v.strip_prefix("profile:").unwrap_or(&v).to_owned());
            }
            "--text" => text_flag = Some(take_value(inline, &mut it, "--text")?),
            "--out" => out_flag = Some(take_value(inline, &mut it, "--out")?),
            f if f.starts_with("--") => return Err(CliError::Unknown(a)),
            _ => pos.push(a),
        }
    }
    if global_flag && profile_flag.is_some() {
        return Err(CliError::BadValue {
            flag: "--profile",
            value: profile_flag.unwrap_or_default(),
            expected: "--global or --profile, not both",
        });
    }
    let p = |i: usize| pos.get(i).cloned();
    let req = |i: usize, name: &'static str| p(i).ok_or(CliError::MissingValue(name));
    let op = match pos.first().map(String::as_str) {
        Some("status") => Op::Status,
        Some("schema") => Op::Schema,
        Some("get") => Op::Get {
            keys: pos[1..].to_vec(),
        },
        Some("layers") => Op::GetLayer {
            target: req(1, "target")?,
        },
        Some("set") => {
            let (target, key, value) = if let Some(id) = profile_flag {
                (format!("profile:{id}"), req(1, "key")?, req(2, "value")?)
            } else if global_flag || pos.len() < 4 {
                ("global".to_owned(), req(1, "key")?, req(2, "value")?)
            } else {
                (req(1, "target")?, req(2, "key")?, req(3, "value")?)
            };
            Op::Set { target, key, value }
        }
        Some("reset") => {
            let (target, key) = if let Some(id) = profile_flag {
                (format!("profile:{id}"), req(1, "key")?)
            } else if global_flag || pos.len() < 3 {
                ("global".to_owned(), req(1, "key")?)
            } else {
                (req(1, "target")?, req(2, "key")?)
            };
            Op::Reset { target, key }
        }
        Some("dirty") => Op::Dirty,
        Some("save") => Op::Save,
        Some("revert") => Op::Revert,
        Some("reload") => Op::Reload,
        Some("diag") => Op::Diag,
        Some("restart") => Op::Restart,
        Some("safe-mode") => match pos.get(1).map(String::as_str) {
            Some("on") => Op::SafeMode(true),
            Some("off") => Op::SafeMode(false),
            _ => return Err(CliError::MissingValue("safe-mode on|off")),
        },
        Some("profiles") => match pos.get(1).map(String::as_str) {
            Some("list") => Op::ProfilesList,
            Some("create") => {
                let name = req(2, "name")?;
                let mut triggers = Vec::new();
                if let Some(app) = app_flag {
                    triggers.push(TriggerSpec {
                        app_name: vec![app],
                        app_exe: Vec::new(),
                        app_desktop_id: Vec::new(),
                        kind: TriggerSpecKind::App,
                    });
                }
                for (k, v) in &globals.ctx {
                    if k == "context"
                        && let Some(c) = gorca_config::profiles::FocusContext::ALL
                            .iter()
                            .copied()
                            .find(|c| c.name() == v)
                    {
                        triggers.push(TriggerSpec {
                            app_name: Vec::new(),
                            app_exe: Vec::new(),
                            app_desktop_id: Vec::new(),
                            kind: TriggerSpecKind::Context(c),
                        });
                    }
                }
                Op::ProfileCreate { name, triggers }
            }
            Some("rename") => Op::ProfileRename {
                id: req(2, "id")?,
                name: req(3, "name")?,
            },
            Some("delete") => Op::ProfileDelete { id: req(2, "id")? },
            Some("enable") => Op::ProfileEnabled {
                id: req(2, "id")?,
                on: true,
            },
            Some("disable") => Op::ProfileEnabled {
                id: req(2, "id")?,
                on: false,
            },
            Some("pins") => Op::Pins,
            Some("pin") => Op::SetPin {
                app: req(2, "app")?,
                pin: req(3, "pin")?,
            },
            Some("active") => Op::ProfileActive,
            _ => return Err(CliError::MissingValue("profiles subcommand")),
        },
        Some("dict") => match pos.get(1).map(String::as_str) {
            Some("list") => Op::DictList,
            Some("rules") => Op::DictRules {
                id: req(2, "id")?,
                offset: p(3)
                    .map(|s| parse_requested_int(&s, "offset"))
                    .transpose()?
                    .unwrap_or(0),
                limit: p(4)
                    .map(|s| parse_requested_int(&s, "limit"))
                    .transpose()?
                    .unwrap_or(100),
            },
            Some("add" | "put") => {
                let id = req(2, "id")?;
                let mut rule = HashMap::new();
                parse_owned_str(&mut rule, "match", req(3, "match")?)?;
                parse_owned_str(&mut rule, "pattern", req(4, "pattern")?)?;
                parse_owned_str(&mut rule, "replace", req(5, "replace")?)?;
                if case && let Ok(v) = zbus::zvariant::Value::from(true).try_to_owned() {
                    rule.insert("case".to_owned(), v);
                }
                if let Some(l) = level.or(globals.lang.clone()).or_else(|| p(6)) {
                    parse_owned_str(&mut rule, "lang", l)?;
                }
                Op::DictPut { id, rule }
            }
            Some("remove" | "delete") => Op::DictDelete {
                id: req(2, "id")?,
                rule_id: parse_requested_int(&req(3, "rule_id")?, "rule_id")?,
            },
            Some("import") => Op::DictImport {
                id: req(2, "id")?,
                format: format
                    .clone()
                    .or_else(|| p(3))
                    .ok_or(CliError::MissingValue("format"))?,
                file: if format.is_some() {
                    req(3, "file")?
                } else {
                    req(4, "file")?
                },
            },
            Some("export") => {
                let has_format = format.is_some();
                let id = req(2, "id")?;
                let fmt = if has_format {
                    format.clone().unwrap_or_default()
                } else {
                    req(3, "format")?
                };
                Op::DictExport {
                    id,
                    format: fmt,
                    out: out_flag.or_else(|| p(if has_format { 3 } else { 4 })),
                }
            }
            Some("preview") => {
                let text = text_flag
                    .or_else(|| p(2))
                    .ok_or(CliError::MissingValue("text"))?;
                let lang = globals.lang.clone().or_else(|| p(3)).unwrap_or_default();
                let app = app_flag.or_else(|| p(4)).unwrap_or_default();
                Op::DictPreview { text, lang, app }
            }
            _ => return Err(CliError::MissingValue("dict subcommand")),
        },
        Some("symbols") => match pos.get(1).map(String::as_str) {
            Some("list") => Op::SymList,
            Some("rules") => Op::SymRules {
                tag: req(2, "tag")?,
                offset: p(3)
                    .map(|s| parse_requested_int(&s, "offset"))
                    .transpose()?
                    .unwrap_or(0),
                limit: p(4)
                    .map(|s| parse_requested_int(&s, "limit"))
                    .transpose()?
                    .unwrap_or(100),
            },
            Some("add" | "put") => {
                let tag = req(2, "tag")?;
                let mut rule = HashMap::new();
                parse_owned_str(&mut rule, "key", req(3, "key")?)?;
                parse_owned_str(&mut rule, "name", req(4, "name")?)?;
                if let Some(l) = level.or_else(|| p(5)) {
                    parse_owned_str(&mut rule, "level", l)?;
                }
                if let Some(pv) = preserve.or_else(|| p(6)) {
                    parse_owned_str(&mut rule, "preserve", pv)?;
                }
                Op::SymPut { tag, rule }
            }
            Some("remove" | "delete") => Op::SymDelete {
                tag: req(2, "tag")?,
                rule_id: parse_requested_int(&req(3, "rule_id")?, "rule_id")?,
            },
            Some("import") => Op::SymImport {
                tag: req(2, "tag")?,
                format: format
                    .clone()
                    .or_else(|| p(3))
                    .ok_or(CliError::MissingValue("format"))?,
                file: if format.is_some() {
                    req(3, "file")?
                } else {
                    req(4, "file")?
                },
            },
            _ => return Err(CliError::MissingValue("symbols subcommand")),
        },
        Some("voices") => Op::Voices {
            lang: globals.lang.clone().or_else(|| p(1)).unwrap_or_default(),
        },
        Some("preview-voice") => Op::PreviewVoice {
            voice: req(1, "voice")?,
            text: text_flag.or_else(|| p(2)).unwrap_or_default(),
        },
        Some("cue") => match pos.get(1).map(String::as_str) {
            Some("list") => Op::CueList,
            Some("play") => Op::CuePlay { id: req(2, "id")? },
            _ => return Err(CliError::MissingValue("cue list|play")),
        },
        Some("commands") => match pos.get(1).map(String::as_str) {
            Some("list") => Op::CommandsList {
                app: app_flag.or_else(|| p(2)).unwrap_or_default(),
            },
            Some("bind") => Op::CommandsBind {
                ctx: req(2, "ctx")?,
                chord: req(3, "chord")?,
                cmd: req(4, "cmd")?,
            },
            Some("unbind") => Op::CommandsUnbind {
                ctx: req(2, "ctx")?,
                chord: req(3, "chord")?,
            },
            _ => return Err(CliError::MissingValue("commands subcommand")),
        },
        Some("extensions") => match pos.get(1).map(String::as_str) {
            Some("list") => Op::ExtList,
            Some("enable") => Op::ExtEnabled {
                id: req(2, "id")?,
                on: true,
            },
            Some("disable") => Op::ExtEnabled {
                id: req(2, "id")?,
                on: false,
            },
            _ => return Err(CliError::MissingValue("extensions subcommand")),
        },
        Some("viewer") => Op::Viewer,
        _ => return Err(CliError::Unknown(pos.first().cloned().unwrap_or_default())),
    };
    Ok(CtlCmd { globals, op })
}

type Res<T> = Result<T, (i32, String)>;

fn unavailable(e: impl std::fmt::Display) -> (i32, String) {
    (3, format!("gorca ctl: {e}"))
}

fn deadline_of(ms: u64) -> Deadline {
    Deadline(Instant::now() + Duration::from_millis(ms))
}

async fn call<B: Serialize + DynamicType>(
    conn: &zbus::Connection,
    iface: &str,
    member: &str,
    body: &B,
    ms: u64,
) -> Res<zbus::Message> {
    gorca_dbus::call_method(conn, deadline_of(ms), DEST, PATH, iface, member, body)
        .await
        .map_err(unavailable)
}

fn de<T: for<'de> serde::Deserialize<'de> + Type>(msg: &zbus::Message) -> Res<T> {
    msg.body()
        .deserialize::<T>()
        .map_err(|e| (3, format!("gorca ctl: bad reply: {e}")))
}

fn diag_exit(diags: &[DiagWire]) -> i32 {
    i32::from(diags.iter().any(|d| d.severity == "error"))
}

fn print_diags(diags: &[DiagWire], json: bool, lines: &mut Vec<String>) -> i32 {
    if json {
        if let Ok(s) = serde_json::to_string(diags) {
            lines.push(s);
        }
    } else {
        for d in diags {
            lines.push(format!(
                "{}\t{}\t{}\t{}",
                d.severity, d.code, d.path, d.message
            ));
        }
    }
    diag_exit(diags)
}

fn j<T: Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "null".to_owned())
}

async fn check_owner(conn: &zbus::Connection) -> Res<()> {
    let msg = gorca_dbus::call_method(
        conn,
        deadline_of(2000),
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "GetNameOwner",
        &(DEST,),
    )
    .await
    .map_err(unavailable)?;
    let owner: String = de(&msg)?;
    let msg = gorca_dbus::call_method(
        conn,
        deadline_of(2000),
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "GetConnectionUnixUser",
        &(owner,),
    )
    .await
    .map_err(unavailable)?;
    let uid: u32 = de(&msg)?;
    let me = rustix::process::geteuid().as_raw();
    if uid != me {
        return Err((3, format!("gorca ctl: daemon runs as uid {uid}, not {me}")));
    }
    Ok(())
}

fn read_memfd(data: &[u8]) -> Res<OwnedFd> {
    let fd = rustix::fs::memfd_create(
        "gorca-ctl-import",
        rustix::fs::MemfdFlags::CLOEXEC | rustix::fs::MemfdFlags::ALLOW_SEALING,
    )
    .map_err(unavailable)?;
    let mut file = std::fs::File::from(fd);
    file.write_all(data).map_err(unavailable)?;
    file.seek(std::io::SeekFrom::Start(0))
        .map_err(unavailable)?;
    let std_fd: StdFd = file.into();
    Ok(OwnedFd::from(std_fd))
}

fn read_export(fd: OwnedFd) -> Res<Vec<u8>> {
    let mut file = std::fs::File::from(StdFd::from(fd));
    file.seek(std::io::SeekFrom::Start(0))
        .map_err(unavailable)?;
    let mut buf = Vec::new();
    let limit = 4u64 * 1024 * 1024;
    file.take(limit + 1)
        .read_to_end(&mut buf)
        .map_err(unavailable)?;
    if buf.len() as u64 > limit {
        return Err((3, "gorca ctl: export exceeds 4 MiB".to_owned()));
    }
    Ok(buf)
}

fn ctx_map(globals: &Globals) -> HashMap<String, OwnedValue> {
    let mut m: HashMap<String, OwnedValue> = HashMap::new();
    for (k, v) in &globals.ctx {
        if let Ok(owned) = zbus::zvariant::Value::from(v.as_str()).try_to_owned() {
            m.insert(k.clone(), owned);
        }
    }
    m
}

/// Run one parsed command against the session bus at `session_address`.
pub fn run(cmd: CtlCmd, session_address: Option<&str>) -> (i32, String, String) {
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => return (3, String::new(), format!("gorca ctl: runtime: {e}\n")),
    };
    let out = rt.block_on(run_async(cmd, session_address));
    match out {
        Ok((code, text, err)) => (code, text, err),
        Err((code, msg)) => (code, String::new(), format!("{msg}\n")),
    }
}

async fn run_async(cmd: CtlCmd, session_address: Option<&str>) -> Res<(i32, String, String)> {
    let CtlCmd { globals, op } = cmd;
    let Some(address) = session_address.filter(|a| !a.is_empty()) else {
        return Err((
            3,
            "gorca ctl: gorca is not running (no session bus)".to_owned(),
        ));
    };
    let conn = zbus::connection::Builder::address(address)
        .map_err(unavailable)?
        .max_queued(gorca_dbus::MAX_QUEUED)
        .build()
        .await
        .map_err(unavailable)?;
    // Mutating operations verify that the daemon runs as the caller before sending anything.
    let mutating = matches!(
        op,
        Op::Save
            | Op::Revert
            | Op::Reload
            | Op::Set { .. }
            | Op::Reset { .. }
            | Op::SafeMode(_)
            | Op::Restart
            | Op::ProfileCreate { .. }
            | Op::ProfileRename { .. }
            | Op::ProfileDelete { .. }
            | Op::ProfileEnabled { .. }
            | Op::SetPin { .. }
            | Op::DictPut { .. }
            | Op::DictDelete { .. }
            | Op::DictImport { .. }
            | Op::SymPut { .. }
            | Op::SymDelete { .. }
            | Op::SymImport { .. }
            | Op::PreviewVoice { .. }
            | Op::CuePlay { .. }
            | Op::CommandsBind { .. }
            | Op::CommandsUnbind { .. }
            | Op::ExtEnabled { .. }
    );
    if mutating {
        check_owner(&conn).await?;
    }
    let mut lines: Vec<String> = Vec::new();
    let mut err = String::new();
    let mut code = 0;
    let json = globals.json;
    let lang = globals.lang.clone().unwrap_or_default();
    match op {
        Op::Status => {
            let msg = call(&conn, ROOT, "Ping", &(), 2000).await?;
            let version: u32 = de(&msg)?;
            let dirty = call_prop(&conn, "Dirty").await.unwrap_or(false);
            let safe = call_prop(&conn, "SafeMode").await.unwrap_or(false);
            let ui = call_prop_str(&conn, "UiLanguage").await.unwrap_or_default();
            if json {
                lines.push(j(&serde_json::json!({"version": version, "dirty": dirty, "safe_mode": safe, "ui_language": ui})));
            } else {
                lines.push(format!("version\t{version}"));
                lines.push(format!("dirty\t{dirty}"));
                lines.push(format!("safe-mode\t{safe}"));
                lines.push(format!("ui-language\t{ui}"));
            }
        }
        Op::Schema => {
            let msg = call(&conn, SETTINGS, "GetSchema", &(lang.as_str(),), 2000).await?;
            let (keys, sections): (Vec<KeyDefWire>, Vec<(String, String)>) = de(&msg)?;
            if json {
                lines.push(j(&serde_json::json!({"keys": keys, "sections": sections})));
            } else {
                for k in &keys {
                    lines.push(format!("{}\t{}\t{}\t{}", k.path, k.ty, k.section, k.label));
                }
                for (id, label) in &sections {
                    lines.push(format!("section\t{id}\t{label}"));
                }
            }
        }
        Op::Get { keys } => {
            let ctx = ctx_map(&globals);
            let msg = call(&conn, SETTINGS, "GetEffective", &(ctx, keys), 2000).await?;
            let map: HashMap<String, (String, String, OwnedValue, bool)> = de(&msg)?;
            if json {
                let obj: serde_json::Map<String, serde_json::Value> = map
                    .into_iter()
                    .map(|(k, (layer, source, value, dirty))| {
                        (
                            k,
                            serde_json::json!({
                                "layer": layer, "source": source, "dirty": dirty,
                                "value": format!("{:?}", value),
                            }),
                        )
                    })
                    .collect();
                lines.push(serde_json::Value::Object(obj).to_string());
            } else {
                let mut keys_sorted: Vec<_> = map.into_iter().collect();
                keys_sorted.sort_by(|a, b| a.0.cmp(&b.0));
                for (k, (layer, source, value, dirty)) in keys_sorted {
                    lines.push(format!("{k}\t{layer}\t{source}\t{dirty}\t{value:?}"));
                }
            }
        }
        Op::GetLayer { target } => {
            let msg = call(&conn, SETTINGS, "GetLayer", &(target.as_str(),), 2000).await?;
            let map: HashMap<String, OwnedValue> = de(&msg)?;
            if json {
                let obj: serde_json::Map<String, serde_json::Value> = map
                    .into_iter()
                    .map(|(k, v)| (k, serde_json::Value::String(format!("{v:?}"))))
                    .collect();
                lines.push(serde_json::Value::Object(obj).to_string());
            } else {
                let mut ks: Vec<_> = map.into_iter().collect();
                ks.sort_by(|a, b| a.0.cmp(&b.0));
                for (k, v) in ks {
                    lines.push(format!("{k}\t{v:?}"));
                }
            }
        }
        Op::Set { target, key, value } => {
            let v = value_to_wire(&parse_value(&value)).map_err(unavailable)?;
            let msg = call(
                &conn,
                SETTINGS,
                "Set",
                &(target.as_str(), key.as_str(), v),
                2000,
            )
            .await?;
            let diags: Vec<DiagWire> = de(&msg)?;
            code = print_diags(&diags, json, &mut lines);
        }
        Op::Reset { target, key } => {
            let msg = call(
                &conn,
                SETTINGS,
                "Reset",
                &(target.as_str(), key.as_str()),
                2000,
            )
            .await?;
            let diags: Vec<DiagWire> = de(&msg)?;
            code = print_diags(&diags, json, &mut lines);
        }
        Op::Dirty => {
            let msg = call(&conn, SETTINGS, "Dirty", &(), 2000).await?;
            let map: HashMap<String, Vec<String>> = de(&msg)?;
            if json {
                lines.push(j(&map));
            } else {
                let mut ks: Vec<_> = map.into_iter().collect();
                ks.sort_by(|a, b| a.0.cmp(&b.0));
                for (target, keys) in ks {
                    lines.push(format!("{target}\t{}", keys.join(",")));
                }
            }
        }
        Op::Save => {
            let msg = call(&conn, ROOT, "Save", &(), 10_000).await?;
            let diags: Vec<DiagWire> = de(&msg)?;
            code = print_diags(&diags, json, &mut lines);
        }
        Op::Revert => {
            let msg = call(&conn, ROOT, "Revert", &(), 2000).await?;
            let diags: Vec<DiagWire> = de(&msg)?;
            code = print_diags(&diags, json, &mut lines);
        }
        Op::Reload => {
            let msg = call(&conn, ROOT, "Reload", &(), 5000).await?;
            let diags: Vec<DiagWire> = de(&msg)?;
            code = print_diags(&diags, json, &mut lines);
        }
        Op::Diag => {
            let msg = call(&conn, ROOT, "Diagnostics", &(), 10_000).await?;
            let (path, diags): (String, Vec<DiagWire>) = de(&msg)?;
            if json {
                lines.push(j(&serde_json::json!({"path": path, "diags": diags})));
            } else {
                lines.push(path);
                code = print_diags(&diags, false, &mut lines);
            }
        }
        Op::Restart => {
            let msg = call(&conn, ROOT, "Restart", &(), 2000).await?;
            let diags: Vec<DiagWire> = de(&msg)?;
            code = print_diags(&diags, json, &mut lines);
        }
        Op::SafeMode(on) => {
            let msg = call(&conn, ROOT, "SetSafeMode", &(on,), 2000).await?;
            let diags: Vec<DiagWire> = de(&msg)?;
            code = print_diags(&diags, json, &mut lines);
        }
        Op::ProfilesList => {
            let msg = call(&conn, PROFILES, "List", &(), 2000).await?;
            let list: Vec<ProfileInfoWire> = de(&msg)?;
            if json {
                lines.push(j(&list));
            } else {
                for p in &list {
                    lines.push(format!(
                        "{}\t{}\t{}\t{}\t{}",
                        p.id, p.name, p.kind, p.enabled, p.dirty
                    ));
                }
            }
        }
        Op::ProfileCreate { name, triggers } => {
            let encoded: Vec<crate::control::wire::TriggerWire> = triggers
                .iter()
                .map(|t| crate::control::wire::TriggerWire {
                    fields: encode_trigger(t),
                })
                .collect();
            let msg = call(&conn, PROFILES, "Create", &(name.as_str(), encoded), 2000).await?;
            let (id, diags): (String, Vec<DiagWire>) = de(&msg)?;
            if json {
                lines.push(j(&serde_json::json!({"id": id, "diags": diags})));
            } else if !id.is_empty() {
                lines.push(id);
            }
            code = diag_exit(&diags);
            if !json {
                print_diags(&diags, false, &mut lines);
            }
        }
        Op::ProfileRename { id, name } => {
            let msg = call(
                &conn,
                PROFILES,
                "Rename",
                &(id.as_str(), name.as_str()),
                2000,
            )
            .await?;
            let diags: Vec<DiagWire> = de(&msg)?;
            code = print_diags(&diags, json, &mut lines);
        }
        Op::ProfileDelete { id } => {
            let msg = call(&conn, PROFILES, "Delete", &(id.as_str(),), 2000).await?;
            let diags: Vec<DiagWire> = de(&msg)?;
            code = print_diags(&diags, json, &mut lines);
        }
        Op::ProfileEnabled { id, on } => {
            let msg = call(&conn, PROFILES, "SetEnabled", &(id.as_str(), on), 2000).await?;
            let diags: Vec<DiagWire> = de(&msg)?;
            code = print_diags(&diags, json, &mut lines);
        }
        Op::Pins => {
            let msg = call(&conn, PROFILES, "Pins", &(), 2000).await?;
            let pins: HashMap<String, String> = de(&msg)?;
            if json {
                lines.push(j(&pins));
            } else {
                let mut ks: Vec<_> = pins.into_iter().collect();
                ks.sort_by(|a, b| a.0.cmp(&b.0));
                for (app, pin) in ks {
                    lines.push(format!("{app}\t{pin}"));
                }
            }
        }
        Op::SetPin { app, pin } => {
            let msg = call(
                &conn,
                PROFILES,
                "SetPin",
                &(app.as_str(), pin.as_str()),
                2000,
            )
            .await?;
            let diags: Vec<DiagWire> = de(&msg)?;
            code = print_diags(&diags, json, &mut lines);
        }
        Op::ProfileActive => {
            let ctx = ctx_map(&globals);
            let msg = call(&conn, PROFILES, "Active", &(ctx,), 2000).await?;
            let list: Vec<(String, String)> = de(&msg)?;
            if json {
                lines.push(j(&list));
            } else {
                for (id, name) in list {
                    lines.push(format!("{id}\t{name}"));
                }
            }
        }
        Op::DictList => {
            let msg = call(&conn, DICTS, "List", &(), 2000).await?;
            let list: Vec<DictInfoWire> = de(&msg)?;
            if json {
                lines.push(j(&list));
            } else {
                for d in &list {
                    lines.push(format!("{}\t{}\t{}\t{}", d.id, d.kind, d.rules, d.writable));
                }
            }
        }
        Op::DictRules { id, offset, limit } => {
            let msg = call(&conn, DICTS, "Rules", &(id.as_str(), offset, limit), 2000).await?;
            let (rules, total): (Vec<RuleWire>, u32) = de(&msg)?;
            if json {
                lines.push(j(&serde_json::json!({"rules": rules, "total": total})));
            } else {
                for r in &rules {
                    lines.push(format!(
                        "{}\t{}\t{}\t{}\t{}\t{}",
                        r.id, r.match_kind, r.pattern, r.replace, r.case_sensitive, r.lang
                    ));
                }
            }
        }
        Op::DictPut { id, rule } => {
            let msg = call(&conn, DICTS, "PutRule", &(id.as_str(), rule), 2000).await?;
            let (rule_id, diags): (u32, Vec<DiagWire>) = de(&msg)?;
            if json {
                lines.push(j(&serde_json::json!({"rule_id": rule_id, "diags": diags})));
            } else {
                lines.push(rule_id.to_string());
                print_diags(&diags, false, &mut lines);
            }
            code = diag_exit(&diags);
        }
        Op::DictDelete { id, rule_id } => {
            let msg = call(&conn, DICTS, "DeleteRule", &(id.as_str(), rule_id), 2000).await?;
            let diags: Vec<DiagWire> = de(&msg)?;
            code = print_diags(&diags, json, &mut lines);
        }
        Op::DictImport { id, format, file } => {
            let data = std::fs::read(&file).map_err(|e| (2, format!("gorca ctl: {file}: {e}")))?;
            if data.len() > 4 * 1024 * 1024 {
                return Err((2, "gorca ctl: import exceeds 4 MiB".to_owned()));
            }
            let fd = read_memfd(&data)?;
            let msg = call(
                &conn,
                DICTS,
                "Import",
                &(id.as_str(), format.as_str(), fd),
                10_000,
            )
            .await?;
            let (applied, imported, skipped, diags): (bool, u32, u32, Vec<DiagWire>) = de(&msg)?;
            if json {
                lines.push(j(&serde_json::json!({"applied": applied, "imported": imported, "skipped": skipped, "diags": diags})));
            } else {
                lines.push(format!("{applied}\t{imported}\t{skipped}"));
                print_diags(&diags, false, &mut lines);
            }
            code = diag_exit(&diags);
            if !applied && code == 0 {
                code = 1;
            }
        }
        Op::DictExport { id, format, out } => {
            let msg = call(
                &conn,
                DICTS,
                "Export",
                &(id.as_str(), format.as_str()),
                10_000,
            )
            .await?;
            let (fd, diags): (OwnedFd, Vec<DiagWire>) = de(&msg)?;
            let data = read_export(fd)?;
            if let Some(path) = out {
                std::fs::write(&path, &data).map_err(|e| (2, format!("gorca ctl: {path}: {e}")))?;
            } else {
                use std::io::Write as _;
                std::io::stdout().write_all(&data).map_err(unavailable)?;
            }
            if json {
                lines.push(j(&diags));
            } else {
                print_diags(&diags, false, &mut lines);
            }
            code = diag_exit(&diags);
        }
        Op::DictPreview { text, lang, app } => {
            let msg = call(
                &conn,
                DICTS,
                "Preview",
                &(text.as_str(), lang.as_str(), app.as_str()),
                2000,
            )
            .await?;
            let result: String = de(&msg)?;
            if json {
                lines.push(j(&serde_json::json!({"result": result})));
            } else {
                lines.push(result);
            }
        }
        Op::SymList => {
            let msg = call(&conn, SYMBOLS, "List", &(), 2000).await?;
            let list: Vec<SymInfoWire> = de(&msg)?;
            if json {
                lines.push(j(&list));
            } else {
                for s in &list {
                    lines.push(format!(
                        "{}\t{}\t{}\t{}",
                        s.tag, s.rules, s.writable, s.shipped
                    ));
                }
            }
        }
        Op::SymRules { tag, offset, limit } => {
            let msg = call(
                &conn,
                SYMBOLS,
                "Rules",
                &(tag.as_str(), offset, limit),
                2000,
            )
            .await?;
            let (rules, total): (Vec<SymRuleWire>, u32) = de(&msg)?;
            if json {
                lines.push(j(&serde_json::json!({"rules": rules, "total": total})));
            } else {
                for r in &rules {
                    lines.push(format!(
                        "{}\t{}\t{}\t{}\t{}",
                        r.id, r.key, r.name, r.level, r.preserve
                    ));
                }
            }
        }
        Op::SymPut { tag, rule } => {
            let msg = call(&conn, SYMBOLS, "PutRule", &(tag.as_str(), rule), 2000).await?;
            let (rule_id, diags): (u32, Vec<DiagWire>) = de(&msg)?;
            if json {
                lines.push(j(&serde_json::json!({"rule_id": rule_id, "diags": diags})));
            } else {
                lines.push(rule_id.to_string());
                print_diags(&diags, false, &mut lines);
            }
            code = diag_exit(&diags);
        }
        Op::SymDelete { tag, rule_id } => {
            let msg = call(&conn, SYMBOLS, "DeleteRule", &(tag.as_str(), rule_id), 2000).await?;
            let diags: Vec<DiagWire> = de(&msg)?;
            code = print_diags(&diags, json, &mut lines);
        }
        Op::SymImport { tag, format, file } => {
            let data = std::fs::read(&file).map_err(|e| (2, format!("gorca ctl: {file}: {e}")))?;
            if data.len() > 4 * 1024 * 1024 {
                return Err((2, "gorca ctl: import exceeds 4 MiB".to_owned()));
            }
            let fd = read_memfd(&data)?;
            let msg = call(
                &conn,
                SYMBOLS,
                "Import",
                &(tag.as_str(), format.as_str(), fd),
                10_000,
            )
            .await?;
            let (applied, imported, skipped, diags): (bool, u32, u32, Vec<DiagWire>) = de(&msg)?;
            if json {
                lines.push(j(&serde_json::json!({"applied": applied, "imported": imported, "skipped": skipped, "diags": diags})));
            } else {
                lines.push(format!("{applied}\t{imported}\t{skipped}"));
                print_diags(&diags, false, &mut lines);
            }
            code = diag_exit(&diags);
            if !applied && code == 0 {
                code = 1;
            }
        }
        Op::Voices { lang } => {
            let mut all: Vec<VoiceInfoWire> = Vec::new();
            let mut total: u32;
            let mut complete: bool;
            let mut offset = 0u32;
            loop {
                let msg = call(
                    &conn,
                    SPEECH,
                    "Voices",
                    &(lang.as_str(), offset, 200u32),
                    2000,
                )
                .await?;
                let (page, t, c): (Vec<VoiceInfoWire>, u32, bool) = de(&msg)?;
                total = t;
                complete = c;
                let n = u32::try_from(page.len()).unwrap_or(u32::MAX);
                all.extend(page);
                offset += n;
                if n == 0 || offset >= total || all.len() >= 4096 {
                    break;
                }
            }
            if json {
                lines.push(j(
                    &serde_json::json!({"voices": all, "total": total, "complete": complete}),
                ));
            } else {
                for v in &all {
                    lines.push(format!(
                        "{}\t{}\t{}\t{}",
                        v.name, v.language, v.variant, v.source
                    ));
                }
            }
        }
        Op::PreviewVoice { voice, text } => {
            let msg = call(
                &conn,
                SPEECH,
                "PreviewVoice",
                &(voice.as_str(), text.as_str()),
                2000,
            )
            .await?;
            let diags: Vec<DiagWire> = de(&msg)?;
            code = print_diags(&diags, json, &mut lines);
        }
        Op::CueList => {
            let msg = call(&conn, SPEECH, "Cues", &(), 2000).await?;
            let list: Vec<CueInfoWire> = de(&msg)?;
            if json {
                lines.push(j(&list));
            } else {
                for c in &list {
                    lines.push(format!("{}\t{}\t{}", c.id, c.audible, c.label));
                }
            }
        }
        Op::CuePlay { id } => {
            let msg = call(&conn, SPEECH, "PlayCue", &(id.as_str(),), 2000).await?;
            let diags: Vec<DiagWire> = de(&msg)?;
            code = print_diags(&diags, json, &mut lines);
        }
        Op::CommandsList { app } => {
            let msg = call(
                &conn,
                COMMANDS,
                "List",
                &(lang.as_str(), app.as_str()),
                2000,
            )
            .await?;
            let list: Vec<CmdInfoWire> = de(&msg)?;
            if json {
                lines.push(j(&list));
            } else {
                for c in &list {
                    lines.push(format!(
                        "{}\t{}\t{}\t{}\t{}",
                        c.name, c.chord, c.available, c.overridden, c.help
                    ));
                }
            }
        }
        Op::CommandsBind { ctx, chord, cmd } => {
            let msg = call(
                &conn,
                COMMANDS,
                "Bind",
                &(ctx.as_str(), chord.as_str(), cmd.as_str()),
                2000,
            )
            .await?;
            let diags: Vec<DiagWire> = de(&msg)?;
            code = print_diags(&diags, json, &mut lines);
        }
        Op::CommandsUnbind { ctx, chord } => {
            let msg = call(
                &conn,
                COMMANDS,
                "Unbind",
                &(ctx.as_str(), chord.as_str()),
                2000,
            )
            .await?;
            let diags: Vec<DiagWire> = de(&msg)?;
            code = print_diags(&diags, json, &mut lines);
        }
        Op::ExtList => {
            let msg = call(&conn, EXTENSIONS, "List", &(), 2000).await?;
            let list: Vec<ExtInfoWire> = de(&msg)?;
            if json {
                lines.push(j(&list));
            } else {
                for e in &list {
                    lines.push(format!(
                        "{}\t{}\t{}\t{}\t{}\t{}",
                        e.id, e.name, e.version, e.kind, e.enabled, e.running
                    ));
                }
            }
        }
        Op::ExtEnabled { id, on } => {
            let msg = call(&conn, EXTENSIONS, "SetEnabled", &(id.as_str(), on), 2000).await?;
            let diags: Vec<DiagWire> = de(&msg)?;
            code = print_diags(&diags, json, &mut lines);
        }
        Op::Viewer => {
            let msg = call(&conn, SPEECH, "OpenSpeechViewer", &(), 2000).await?;
            let fd: OwnedFd = de(&msg)?;
            let mut file = std::fs::File::from(StdFd::from(fd));
            let mut buf = [0u8; 4096];
            loop {
                match file.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        use std::io::Write as _;
                        std::io::stdout()
                            .write_all(&buf[..n])
                            .map_err(unavailable)?;
                        let _ = std::io::stdout().flush();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(e) => return Err(unavailable(e)),
                }
            }
        }
    }
    let mut text = lines.join("\n");
    if !text.is_empty() {
        text.push('\n');
    }
    if !err.is_empty() && !err.ends_with('\n') {
        err.push('\n');
    }
    Ok((code, text, err))
}

async fn call_prop(conn: &zbus::Connection, name: &str) -> Res<bool> {
    let msg = gorca_dbus::call_method(
        conn,
        deadline_of(2000),
        DEST,
        PATH,
        "org.freedesktop.DBus.Properties",
        "Get",
        &(ROOT, name),
    )
    .await
    .map_err(unavailable)?;
    let v: OwnedValue = de(&msg)?;
    bool::try_from(v).map_err(unavailable)
}

async fn call_prop_str(conn: &zbus::Connection, name: &str) -> Res<String> {
    let msg = gorca_dbus::call_method(
        conn,
        deadline_of(2000),
        DEST,
        PATH,
        "org.freedesktop.DBus.Properties",
        "Get",
        &(ROOT, name),
    )
    .await
    .map_err(unavailable)?;
    let v: OwnedValue = de(&msg)?;
    String::try_from(v).map_err(unavailable)
}

/// `gorca settings [page]`: launch or raise the settings window through the shared P-13 path.
pub fn run_settings(
    page: Option<&str>,
    session_address: Option<&str>,
    settings_bin: Option<&std::path::Path>,
) -> (i32, String, String) {
    let page = crate::state_launch::clean_page(page);
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => return (3, String::new(), format!("gorca settings: {e}\n")),
    };
    match rt.block_on(crate::state_launch::launch_settings(
        session_address,
        page.as_deref(),
        settings_bin,
        crate::state_launch::launch_deadline(),
    )) {
        Ok(
            crate::state_launch::LaunchOutcome::Activated(_)
            | crate::state_launch::LaunchOutcome::Spawned,
        ) => (0, String::new(), String::new()),
        Err(e) => (3, String::new(), format!("gorca settings: {e}\n")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_ok(args: &[&str]) -> CtlCmd {
        parse(args.iter().map(|s| (*s).to_owned()).collect()).unwrap()
    }

    #[test]
    fn global_flags_and_core_commands_parse() {
        let c = parse_ok(&["--json", "status"]);
        assert!(c.globals.json);
        assert!(matches!(c.op, Op::Status));
        let c = parse_ok(&["get", "speech.rate", "--ctx", "app=firefox", "--lang", "ru"]);
        assert_eq!(c.globals.lang.as_deref(), Some("ru"));
        assert_eq!(
            c.globals.ctx,
            vec![("app".to_owned(), "firefox".to_owned())]
        );
        assert!(matches!(c.op, Op::Get { ref keys } if keys == &["speech.rate"]));
        let c = parse_ok(&[
            "get",
            "speech.rate",
            "--app",
            "firefox",
            "--host",
            "example.org",
            "--context",
            "BrowseMode",
        ]);
        assert_eq!(
            c.globals.ctx,
            vec![
                ("app".to_owned(), "firefox".to_owned()),
                ("host".to_owned(), "example.org".to_owned()),
                ("context".to_owned(), "BrowseMode".to_owned()),
            ]
        );
        let c = parse_ok(&["set", "speech.rate", "70"]);
        assert!(
            matches!(c.op, Op::Set { ref target, ref key, ref value } if target == "global" && key == "speech.rate" && value == "70")
        );
        assert_eq!(
            parse_value("[\"ext-a\", \"ext-b\"]"),
            Value::StrList(vec!["ext-a".to_owned(), "ext-b".to_owned()])
        );
        assert_eq!(
            parse_value("{\"a\": true, \"b\": false}"),
            Value::Map(std::collections::BTreeMap::from([
                ("a".to_owned(), true),
                ("b".to_owned(), false)
            ]))
        );
        let c = parse_ok(&["set", "extensions.disabled", "[\"ext-a\"]"]);
        assert!(matches!(
            c.op,
            Op::Set { ref value, .. } if value == "[\"ext-a\"]"
        ));
        let c = parse_ok(&["set", "speech.rate", "70", "--profile", "firefox"]);
        assert!(
            matches!(c.op, Op::Set { ref target, ref key, ref value } if target == "profile:firefox" && key == "speech.rate" && value == "70")
        );
        let c = parse_ok(&["reset", "speech.rate", "--global"]);
        assert!(
            matches!(c.op, Op::Reset { ref target, ref key } if target == "global" && key == "speech.rate")
        );
        let c = parse_ok(&["reset", "speech.rate", "--profile", "firefox"]);
        assert!(
            matches!(c.op, Op::Reset { ref target, ref key } if target == "profile:firefox" && key == "speech.rate")
        );
        let c = parse_ok(&["set", "profile:firefox", "speech.rate", "70"]);
        assert!(
            matches!(c.op, Op::Set { target, key, value } if target == "profile:firefox" && key == "speech.rate" && value == "70")
        );
        assert!(matches!(parse_ok(&["save"]).op, Op::Save));
        assert!(matches!(parse_ok(&["revert"]).op, Op::Revert));
        assert!(matches!(parse_ok(&["reload"]).op, Op::Reload));
        assert!(matches!(
            parse_ok(&["safe-mode", "on"]).op,
            Op::SafeMode(true)
        ));
    }

    #[test]
    fn dictionary_symbol_profile_and_command_subcommands_parse() {
        assert!(matches!(parse_ok(&["dict", "list"]).op, Op::DictList));
        let c = parse_ok(&["dict", "rules", "default", "10", "20"]);
        assert!(matches!(c.op, Op::DictRules { ref id, offset: 10, limit: 20 } if id == "default"));
        let c = parse_ok(&["dict", "add", "default", "word", "tea", "tee", "--case"]);
        match c.op {
            Op::DictPut { id, rule } => {
                assert_eq!(id, "default");
                assert_eq!(rule.len(), 4);
                assert!(rule.contains_key("match"));
                assert!(rule.contains_key("case"));
            }
            _ => panic!("expected dict put"),
        }
        let c = parse_ok(&["dict", "import", "default", "nvda", "/tmp/x.tsv"]);
        assert!(
            matches!(c.op, Op::DictImport { ref id, ref format, ref file } if id == "default" && format == "nvda" && file == "/tmp/x.tsv")
        );
        let c = parse_ok(&["dict", "export", "default", "orca", "--out", "/tmp/x"]);
        assert!(
            matches!(c.op, Op::DictExport { ref format, ref out, .. } if format == "orca" && out.as_deref() == Some("/tmp/x"))
        );
        let c = parse_ok(&["symbols", "add", "en", "!", "bang", "all", "always"]);
        match c.op {
            Op::SymPut { tag, rule } => {
                assert_eq!(tag, "en");
                assert_eq!(rule.len(), 4);
            }
            _ => panic!("expected symbols put"),
        }
        assert!(matches!(
            parse_ok(&["profiles", "list"]).op,
            Op::ProfilesList
        ));
        assert!(matches!(
            parse_ok(&["profiles", "enable", "firefox"]).op,
            Op::ProfileEnabled { on: true, .. }
        ));
        assert!(matches!(
            parse_ok(&[
                "commands",
                "bind",
                "global",
                "gorca+ctrl+k",
                "settings.open"
            ])
            .op,
            Op::CommandsBind { .. }
        ));
        assert!(matches!(
            parse_ok(&["extensions", "disable", "ext-test"]).op,
            Op::ExtEnabled { on: false, .. }
        ));
        assert!(matches!(parse_ok(&["viewer"]).op, Op::Viewer));
    }

    #[test]
    fn bad_usage_is_reported() {
        assert!(parse(vec!["nope".to_owned()]).is_err());
        assert!(parse(vec!["set".to_owned(), "global".to_owned()]).is_err());
        assert!(
            parse(vec![
                "set".to_owned(),
                "speech.rate".to_owned(),
                "70".to_owned(),
                "--global".to_owned(),
                "--profile".to_owned(),
                "firefox".to_owned()
            ])
            .is_err()
        );
        assert!(
            parse(vec![
                "dict".to_owned(),
                "rules".to_owned(),
                "default".to_owned(),
                "x".to_owned()
            ])
            .is_err()
        );
        assert!(
            parse(vec![
                "get".to_owned(),
                "--ctx".to_owned(),
                "noequals".to_owned()
            ])
            .is_err()
        );
    }
}
