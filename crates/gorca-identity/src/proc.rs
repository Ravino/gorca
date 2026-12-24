// SPDX-License-Identifier: GPL-3.0-or-later
//! Process identity beyond the pid.
//!
//! A pid alone is not an identity: pids are reused. A process is identified by `(pid, start
//! time)`, the start time being field 22 of `/proc/<pid>/stat` in clock ticks since boot, which
//! never repeats for one pid. The process group (field 5) is what the application cap groups by:
//! a fork attack shares its group, a legitimately launched application does not.

use gorca_model::IdentityEvidence;

/// What `/proc/<pid>/stat` tells about a process.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ProcInfo {
    /// Process group id.
    pub pgrp: Option<u32>,
    /// Start time in clock ticks since boot.
    pub start: Option<u64>,
    /// The systemd unit the process runs in (`app-gnome-firefox-123.scope`, a service), from
    /// `/proc/<pid>/cgroup`. `None` when there is none (root cgroup, no systemd).
    pub scope: Option<String>,
    /// The executable name from field 2 of `/proc/<pid>/stat` (`comm`, capped by the kernel to
    /// 15 bytes). Fresh evidence for the X-5 denylist before `Appeared`; never the verified
    /// identity (that is [`verified_identity`]).
    pub comm: Option<String>,
    /// The file name of `/proc/<pid>/exe` when a caller asked for process evidence
    /// ([`read_proc_evidence`]); not the verified identity. `None` outside that read.
    pub exe_name: Option<String>,
    /// True when the process belongs to the same uid as this process (`SS-0`). Computed in
    /// [`read_proc_info`]; `false` on any error (fail closed).
    pub same_uid: bool,
}

/// A same-uid verified process identity: the pid and its `/proc/<pid>/stat` start time. Pids are
/// reused; `(pid, start)` never repeats for one pid. Derived only when [`ProcInfo::same_uid`] is
/// true, so a peer of another uid never gets a usable identity.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct ProcessIdentity {
    /// The process id.
    pub pid: u32,
    /// Field 22 of `/proc/<pid>/stat` in clock ticks since boot.
    pub start: u64,
}

impl ProcInfo {
    /// The key the application cap groups by: the systemd unit if there is one (GNOME starts
    /// every application in its own scope, while all of them share the shell's process group),
    /// else the process group.
    pub fn group_key(&self) -> Option<u64> {
        match (&self.scope, self.pgrp) {
            (Some(unit), _) => Some(fnv(unit.as_bytes()) | (1 << 63)),
            (None, Some(g)) => Some(u64::from(g)),
            (None, None) => None,
        }
    }
}

fn fnv(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// The innermost `.scope` or `.service` component of the cgroup path in the contents of
/// `/proc/<pid>/cgroup` (cgroup v2: `0::/user.slice/.../app-foo-1.scope`), else `None`.
#[allow(clippy::case_sensitive_file_extension_comparisons)]
pub fn parse_cgroup(contents: &str) -> Option<String> {
    contents.lines().find_map(|line| {
        let path = line.rsplit(':').next()?;
        path.rsplit('/')
            // Unit names are case-sensitive; this is not a file extension.
            .find(|c| c.ends_with(".scope") || c.ends_with(".service"))
            .map(str::to_owned)
    })
}

/// Parse the contents of `/proc/<pid>/stat`. The command name (field 2) is in parentheses and
/// may itself contain spaces and parentheses, so fields are counted from the last `)`.
pub fn parse_stat(contents: &str) -> ProcInfo {
    let Some(rest) = contents.rfind(')').map(|i| &contents[i + 1..]) else {
        return ProcInfo::default();
    };
    // After the comm: state(3) ppid(4) pgrp(5) ... starttime(22).
    let fields: Vec<&str> = rest.split_whitespace().collect();
    if fields.get(19).is_none() {
        // Not a complete stat line: treat as unknown rather than a half-filled record.
        return ProcInfo::default();
    }
    let comm = contents
        .find('(')
        .and_then(|i| {
            contents
                .rfind(')')
                .and_then(|j| (j > i).then(|| &contents[i + 1..j]))
        })
        .filter(|c| !c.is_empty())
        .map(str::to_owned);
    ProcInfo {
        pgrp: fields.get(2).and_then(|f| f.parse().ok()),
        start: fields.get(19).and_then(|f| f.parse().ok()),
        scope: None,
        comm,
        exe_name: None,
        same_uid: false,
    }
}

/// Read `/proc/<pid>/stat`. Unknown (not running, not readable) is `ProcInfo::default()`.
pub fn read_proc_info(pid: u32) -> ProcInfo {
    let mut info = std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .map(|s| parse_stat(&s))
        .unwrap_or_default();
    info.scope = std::fs::read_to_string(format!("/proc/{pid}/cgroup"))
        .ok()
        .and_then(|s| parse_cgroup(&s));
    info.same_uid = same_uid(pid);
    info
}

/// The same-uid verified identity of `pid` at `start`, or `None` when the process belongs to
/// another uid, is gone, or started at another time (a recycled pid). Reads `/proc` synchronously;
/// offload it under a deadline when called from an async context.
#[must_use]
pub fn process_identity(pid: u32, start: u64) -> Option<ProcessIdentity> {
    let info = read_proc_info(pid);
    (info.same_uid && info.start == Some(start)).then_some(ProcessIdentity { pid, start })
}

/// The file name of `/proc/<pid>/exe`, kernel-resolved, for conservative X-5 matching before
/// `Appeared`. Not a verified identity: a same-user process can name its own binary; it only
/// adds evidence to the denylist question (never grants a capability or plugin scope).
pub fn read_exe_name(pid: u32) -> Option<String> {
    let target = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    let s = target.to_str()?;
    let s = s.strip_suffix(" (deleted)").unwrap_or(s);
    std::path::Path::new(s)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .map(str::to_owned)
}

/// [`read_proc_info`] plus the `/proc/<pid>/exe` file name, for the registration placeholder
/// identity: the X-5 denylist is evaluated on process evidence from the first contact.
pub fn read_proc_evidence(pid: u32) -> ProcInfo {
    let mut info = read_proc_info(pid);
    info.exe_name = read_exe_name(pid);
    info
}

/// Prefixes of the root-owned system trees a native application's executable may live in.
const SYSTEM_PREFIXES: &[&str] = &["/usr/", "/opt/"];

/// True when `path` (absolute, canonical) is a regular file in a system tree that only root can
/// change: under `/usr` or `/opt`, and the file and every directory above it owned by root, not
/// writable by anyone else (group-writable only for group 0). A binary a user copied to `~/bin`
/// or `/tmp` fails, whatever it is called.
pub fn is_trusted_system_path(path: &std::path::Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Some(text) = path.to_str() else {
        return false;
    };
    if text.ends_with(" (deleted)") || !SYSTEM_PREFIXES.iter().any(|p| text.starts_with(p)) {
        return false;
    }
    let root_only = |m: &std::fs::Metadata| {
        let mode = m.mode();
        m.uid() == 0 && mode & 0o002 == 0 && (mode & 0o020 == 0 || m.gid() == 0)
    };
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_file() && root_only(&m) => {}
        _ => return false,
    }
    path.ancestors()
        .skip(1)
        .filter(|a| !a.as_os_str().is_empty())
        .all(|a| {
            std::fs::symlink_metadata(a)
                .is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink() && root_only(&m))
        })
}

/// The `[Application] name=` of the contents of a `.flatpak-info` file.
pub fn parse_flatpak_info(text: &str) -> Option<String> {
    let mut in_app = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_app = line == "[Application]";
        } else if in_app && let Some(v) = line.strip_prefix("name=") {
            let ok = !v.is_empty()
                && v.len() <= 255
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-');
            return ok.then(|| v.to_owned());
        }
    }
    None
}

/// The flatpak application id when the process is a flatpak sandbox: `.flatpak-info` names it
/// and the systemd scope of the process agrees (`app-flatpak-<id>-<n>.scope`). Case-sensitive.
pub fn flatpak_identity(info: &str, cgroup_scope: Option<&str>) -> Option<String> {
    let id = parse_flatpak_info(info)?;
    let scope = cgroup_scope?;
    let rest = scope.strip_prefix("app-flatpak-")?;
    let n = rest
        .strip_prefix(&format!("{id}-"))?
        .strip_suffix(".scope")?;
    (!n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())).then_some(id)
}

/// The snap name in an AppArmor label (`snap.<name>.<app> (enforce)`). Only an **enforced**
/// confinement counts: the kernel sets the label, a process cannot choose it, but a profile in
/// complain mode confines nothing.
pub fn snap_identity(label: &str) -> Option<String> {
    let label = label.trim();
    let rest = label.strip_prefix("snap.")?;
    if !label.ends_with("(enforce)") {
        return None;
    }
    let name = rest.split(['.', ' ']).next()?;
    (!name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
    .then(|| name.to_owned())
}

/// True when the file `/proc/<pid>/exe` really is (same device, same inode) the file at `path`
/// as gorca sees it. The `exe` link is resolved in the process's own mount namespace, so a
/// process that bind-mounted a look-alike over a system path, or runs in a namespace where
/// `/usr/bin/firefox` is something else, does not match.
pub fn exe_is_file(pid: u32, path: &std::path::Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let (Ok(theirs), Ok(ours)) = (
        std::fs::metadata(format!("/proc/{pid}/exe")),
        std::fs::metadata(path),
    ) else {
        return false;
    };
    theirs.dev() == ours.dev() && theirs.ino() == ours.ino()
}

/// The mount namespace of a process (the target of `/proc/<pid>/ns/mnt`).
fn mount_ns(pid: &str) -> Option<std::path::PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/ns/mnt")).ok()
}

/// The verified identity of process `pid`, or `None` (unverified). The process must still be the
/// one that started at `start` (pids are reused). Evidence, in order:
///
/// 1. a **snap**: an enforced AppArmor label `snap.<name>.<app>` (only
///    `/proc/<pid>/attr/apparmor/current`), and an executable under `/snap/<name>/` that is the
///    same file (device and inode) as that path in gorca's namespace: identity `snap:<name>`;
/// 2. a **native** application, in gorca's own mount namespace: `/proc/<pid>/exe`
///    canonicalised, a live file in a root-owned system tree ([`is_trusted_system_path`]) that is
///    the same file as the process runs ([`exe_is_file`]): identity is the file's name, which is
///    trustworthy because only root could have put it there;
/// 3. a **flatpak** sandbox (another mount namespace with a `.flatpak-info` naming the app and
///    a matching systemd scope): identity `flatpak:<app id>`, which the caller treats as
///    **sandboxed-unverified** (the core never treats a `flatpak:` identity as verified).
///
/// Anything else (a copy under `$HOME` or `/tmp`, a deleted binary, another mount namespace
/// without the evidence above, an unreadable `/proc`) is unverified. The self-reported
/// application name is never consulted. Comparison with a manifest's `[match] apps` is
/// case-sensitive.
///
/// Threat model: this stops accidental misattribution and cheap spoofing. A determined process
/// of the same user can already present any accessibility tree it likes, so impersonating an
/// application gains it nothing it could not do without a plugin. It is not a defence against a
/// same-user adversary (ADR-0026 section 2.7).
///
/// TODO(portal): a flatpak or snap application id from the portal (`org.freedesktop.portal`
/// `GetHostAppInfo`/`GetAppInfo`) is the backed evidence; until it is read, a flatpak sandbox
/// stays sandboxed-unverified because `.flatpak-info` can be forged with a user namespace.
pub fn verified_identity(pid: u32, start: u64) -> Option<String> {
    verified_evidence(pid, start)
        .as_ref()
        .and_then(identity_of_evidence)
}

fn evidence_unchecked(pid: u32) -> Option<IdentityEvidence> {
    evidence_in(
        pid,
        mount_ns(&pid.to_string()).as_deref(),
        mount_ns("self").as_deref(),
        std::fs::read_link(format!("/proc/{pid}/ns/user"))
            .ok()
            .as_deref(),
    )
}

/// The old identity string of evidence (ADR-0026 §2.7: file name, `snap:<name>`,
/// `flatpak:<id>`, `desktop:<id>`), or `None` for `Unknown`.
#[must_use]
pub fn identity_of_evidence(ev: &IdentityEvidence) -> Option<String> {
    match ev {
        IdentityEvidence::Unknown => None,
        IdentityEvidence::Exe { name, .. } => Some(name.to_string()),
        IdentityEvidence::Snap(n) => Some(format!("snap:{n}")),
        IdentityEvidence::Flatpak(i) => Some(format!("flatpak:{i}")),
        IdentityEvidence::Desktop(i) => Some(format!("desktop:{i}")),
    }
}

/// Convert an identity string into the evidence class it names (for the helper path, whose
/// old `ID` reply carries the identity string; a native name has no canonical path there).
#[must_use]
pub fn evidence_from_identity(id: &str) -> IdentityEvidence {
    if let Some(n) = id.strip_prefix("snap:") {
        IdentityEvidence::Snap(n.into())
    } else if let Some(i) = id.strip_prefix("flatpak:") {
        IdentityEvidence::Flatpak(i.into())
    } else if let Some(i) = id.strip_prefix("desktop:") {
        IdentityEvidence::Desktop(i.into())
    } else if !id.is_empty() {
        IdentityEvidence::Exe {
            name: id.into(),
            path: "".into(),
        }
    } else {
        IdentityEvidence::Unknown
    }
}

/// True when `/proc/<pid>` belongs to the same uid as this process (SS-0: a peer of another uid
/// is never `Ordinary`). `false` on any read error (fail closed).
#[must_use]
pub fn same_uid(pid: u32) -> bool {
    use std::os::unix::fs::MetadataExt;
    let (Ok(me), Ok(peer)) = (
        std::fs::metadata("/proc/self"),
        std::fs::metadata(format!("/proc/{pid}")),
    ) else {
        return false;
    };
    me.uid() == peer.uid()
}

/// True when this process is in a user namespace of its own. Then the kernel refuses the
/// ptrace-class `/proc/<pid>/{exe,ns/*,root}` reads of every process outside it, so no peer can be
/// verified: gorca runs this way under a systemd *user* unit with any mount-namespace sandboxing
/// (`PrivateTmp=`, `ProtectSystem=`, `ProtectKernelTunables=`, `ProtectControlGroups=`, ...).
pub fn in_private_user_ns() -> bool {
    std::fs::read_link("/proc/self/ns/user").is_ok_and(|l| l != std::path::Path::new(INIT_USER_NS))
}

/// The initial user namespace (`PROC_USER_INIT_INO`): where the session's own processes live.
const INIT_USER_NS: &str = "user:[4026531837]";

/// [`evidence_unchecked`] with the namespaces given: the peer's mount namespace, gorca's own and
/// the peer's user namespace.
fn evidence_in(
    pid: u32,
    theirs: Option<&std::path::Path>,
    ours: Option<&std::path::Path>,
    peer_user_ns: Option<&std::path::Path>,
) -> Option<IdentityEvidence> {
    let same_ns = theirs.is_some() && theirs == ours;
    let privileged_ns = peer_user_ns == Some(std::path::Path::new(INIT_USER_NS));
    // Snap: the kernel's enforced confinement label, then the executable under /snap/<name>/.
    if let Ok(label) = std::fs::read_to_string(format!("/proc/{pid}/attr/apparmor/current"))
        && let Some(name) = snap_identity(&label)
    {
        let target = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
        let canon = std::fs::canonicalize(&target).ok()?;
        let under = canon.starts_with(format!("/snap/{name}/"));
        return (under && exe_is_file(pid, &canon)).then(|| IdentityEvidence::Snap(name.into()));
    }
    if !same_ns {
        // Another mount namespace without a snap label: a flatpak sandbox, or an impostor, or
        // (when it is in the initial user namespace) software started by privileged code.
        let info = std::fs::read_to_string(format!("/proc/{pid}/root/.flatpak-info"));
        match info {
            Ok(info) => {
                let scope = std::fs::read_to_string(format!("/proc/{pid}/cgroup"))
                    .ok()
                    .and_then(|s| parse_cgroup(&s));
                return flatpak_identity(&info, scope.as_deref())
                    .map(|id| IdentityEvidence::Flatpak(id.into()));
            }
            Err(_) if privileged_ns && theirs.is_some() => {}
            Err(_) => return None,
        }
    }
    let target = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    if target.to_str()?.ends_with(" (deleted)") {
        return None;
    }
    let canon = std::fs::canonicalize(&target).ok()?;
    if !is_trusted_system_path(&canon) || !exe_is_file(pid, &canon) {
        return None;
    }
    let name = canon.file_name()?.to_str()?;
    Some(IdentityEvidence::Exe {
        name: name.into(),
        path: canon.to_string_lossy().into_owned().into(),
    })
}

/// The verified identity of process `pid` as evidence (ADR-0031 §2.11.1), or `None`.
pub fn verified_evidence(pid: u32, start: u64) -> Option<IdentityEvidence> {
    if read_proc_info(pid).start != Some(start) {
        return None;
    }
    let found = evidence_unchecked(pid);
    // Re-check after the reads: the pid may have been recycled in between.
    (read_proc_info(pid).start == Some(start))
        .then_some(found)
        .flatten()
}

/// A root-owned desktop-entry attestation for an interpreter executable (ADR-0031 §2.11.1):
/// the process scope is `app-<launcher>-<desktop id>-<n>.scope`, `<desktop id>.desktop` exists
/// as a root-owned file in a root-owned `$XDG_DATA_DIRS/applications` directory (never a
/// user-writable one), its `Exec=` program resolves to a root-owned file under `/usr` or `/opt`,
/// and the process's full argument vector matches the parsed `Exec=` pattern: `argv[0]` is the
/// program itself and any fixed script/arguments of an interpreter are present in order.
///
/// Not wired into [`verified_evidence`] yet: the connector does not hold the `interpreters` list
/// of `gorca.system-scopes`, so an `Exe` on that list stays unverified until the helper/wire
/// carries the attested `Desktop` evidence. Kept hardened and tested for that wiring.
///
/// Trust note (SF-3, for the wiring owner/LPE): `argv[0]` is attacker-chosen under `execve`;
/// before this is wired the caller must pass the kernel-verified executable (`/proc/<pid>/exe`
/// canonical path, or pid+start checked by the identity helper) and the match must require
/// `program` to be that same file (device/inode), not merely an argv[0] string whose path is a
/// root-owned file. The filesystem reads here (`trusted_root_dir`, `read_trusted_desktop`) are
/// synchronous and belong off the async executor under a deadline when wired.
#[allow(dead_code)]
#[must_use]
pub fn desktop_attestation(
    scope: Option<&str>,
    argv: &[String],
    desktop_dirs: &[&std::path::Path],
) -> Option<String> {
    let scope = scope?;
    let (rest, _n) = parse_app_scope(scope)?;
    if argv.is_empty() {
        return None;
    }
    let mut ids: Vec<&str> = vec![rest];
    for prefix in ["gnome-", "kde-"] {
        if let Some(id) = rest.strip_prefix(prefix) {
            ids.push(id);
        }
    }
    for marker in ["-gnome-", "-kde-"] {
        if let Some((_, id)) = rest.rsplit_once(marker) {
            ids.push(id);
        }
    }
    ids.dedup();
    for id in ids {
        if !valid_desktop_id(id) {
            continue;
        }
        for dir in desktop_dirs {
            if !trusted_root_dir(dir) {
                continue;
            }
            let path = dir.join(format!("{id}.desktop"));
            let Some(text) = read_trusted_desktop(&path) else {
                continue;
            };
            if let Some(tokens) = desktop_exec(&text)
                && desktop_exec_matches(&tokens, argv)
            {
                return Some(id.to_owned());
            }
        }
    }
    None
}

/// `app-<launcher>-<desktop id>-<n>.scope` → (the part before `-<n>`, number).
fn parse_app_scope(scope: &str) -> Option<(&str, &str)> {
    let rest = scope.strip_prefix("app-")?.strip_suffix(".scope")?;
    let (rest, n) = rest.rsplit_once('-')?;
    if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((rest, n))
}

fn valid_desktop_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 200
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Every component from `/` to `dir` is a real, root-owned directory nobody else can change.
fn trusted_root_dir(dir: &std::path::Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    if !dir.is_absolute() {
        return false;
    }
    let root_only = |m: &std::fs::Metadata| {
        m.uid() == 0 && m.mode() & 0o022 == 0 && !m.file_type().is_symlink()
    };
    let Ok(meta) = std::fs::symlink_metadata(dir) else {
        return false;
    };
    if !meta.is_dir() || !root_only(&meta) {
        return false;
    }
    dir.ancestors()
        .skip(1)
        .filter(|a| !a.as_os_str().is_empty())
        .all(|a| std::fs::symlink_metadata(a).is_ok_and(|m| m.is_dir() && root_only(&m)))
}

/// A root-owned, non-group/world-writable regular `.desktop` file, bounded in size.
fn read_trusted_desktop(path: &std::path::Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt as _;
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.uid() != 0 || meta.mode() & 0o022 != 0 || meta.len() > (1 << 20) {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

/// One parsed `Exec=` token: a literal argument or a field-code placeholder.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ExecPart {
    Lit(String),
    /// `%f %u %d %D %n %N %c %k`: zero or one argument.
    Opt,
    /// `%F %U`: any number of arguments.
    Many,
    /// `%i`: nothing or `--icon <name>` (two arguments).
    Icon,
}

/// The parsed arguments of an `Exec=` line (desktop-entry quoting: whitespace separates, double
/// or single quotes group, backslash escapes the next character; an unclosed quote is refused).
/// Field codes are kept by the matcher; unknown `%` sequences make the line unusable.
fn parse_exec(value: &str) -> Option<Vec<ExecPart>> {
    let mut raw: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut had = false;
    for c in value.chars() {
        if escaped {
            cur.push(c);
            escaped = false;
            had = true;
        } else if c == '\\' {
            escaped = true;
            had = true;
        } else if let Some(q) = quote {
            if c == q {
                quote = None;
            } else {
                cur.push(c);
            }
            had = true;
        } else if c == '"' || c == '\'' {
            quote = Some(c);
            had = true;
        } else if c.is_whitespace() {
            if had {
                raw.push(std::mem::take(&mut cur));
                had = false;
            }
        } else {
            cur.push(c);
            had = true;
        }
    }
    if escaped || quote.is_some() {
        return None;
    }
    if had {
        raw.push(cur);
    }
    if raw.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(raw.len());
    for token in raw {
        let part = match token.as_str() {
            "%f" | "%u" | "%d" | "%D" | "%n" | "%N" | "%c" | "%k" | "%v" | "%m" => ExecPart::Opt,
            "%F" | "%U" => ExecPart::Many,
            "%i" => ExecPart::Icon,
            _ if token.contains('%') => {
                // Only a literal `%%` is allowed inside an argument; every other field code must
                // be a token of its own or the pattern is refused (fail closed).
                if token.contains("%%") {
                    ExecPart::Lit(token.replace("%%", "%"))
                } else {
                    return None;
                }
            }
            _ => ExecPart::Lit(token),
        };
        out.push(part);
    }
    Some(out)
}

/// The `Exec=` argument pattern of a `.desktop` file.
fn desktop_exec(text: &str) -> Option<Vec<ExecPart>> {
    let mut in_entry = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
        } else if in_entry && let Some(v) = line.strip_prefix("Exec=") {
            return parse_exec(v.trim());
        }
    }
    None
}

/// Full argument-vector match: `argv[0]` must be the trusted `Exec=` program, and the rest of
/// the vector must match the fixed arguments and field-code placeholders completely. An
/// interpreter launched with an arbitrary script (`-c`, a different file) therefore never
/// matches unless that exact script is in the desktop entry.
fn desktop_exec_matches(tokens: &[ExecPart], argv: &[String]) -> bool {
    let Some(ExecPart::Lit(program)) = tokens.first() else {
        return false;
    };
    if !program.starts_with('/') || !is_trusted_system_path(std::path::Path::new(program)) {
        return false;
    }
    if argv.first().map(String::as_str) != Some(program.as_str()) {
        return false;
    }
    let rest = &argv[1..];
    let pat = &tokens[1..];
    if pat
        .iter()
        .all(|p| !matches!(p, ExecPart::Many | ExecPart::Opt | ExecPart::Icon))
    {
        // No placeholder: the argument list must match exactly (fail closed).
        return pat.len() == rest.len()
            && pat
                .iter()
                .zip(rest)
                .all(|(p, a)| matches!(p, ExecPart::Lit(s) if s == a));
    }
    exec_pattern_matches(pat, rest)
}

/// Full match of the `Exec=` placeholder pattern against the arguments after the program.
/// Dynamic programming over `(pattern prefix, consumed arguments)` is O(pattern × argv), so
/// several `%U`/`%F` placeholders on a long argv cannot blow up exponentially (SF-3).
fn exec_pattern_matches(pat: &[ExecPart], argv: &[String]) -> bool {
    let n = argv.len();
    // dp[j]: the pattern prefix processed so far can account for the first j arguments.
    let mut dp = vec![false; n + 1];
    dp[0] = true;
    for part in pat {
        let mut next = vec![false; n + 1];
        match part {
            ExecPart::Lit(s) => {
                for j in 0..n {
                    if dp[j] && &argv[j] == s {
                        next[j + 1] = true;
                    }
                }
            }
            ExecPart::Opt => {
                for (j, hit) in dp.iter().copied().enumerate() {
                    if hit {
                        next[j] = true;
                        if j < n {
                            next[j + 1] = true;
                        }
                    }
                }
            }
            ExecPart::Icon => {
                for (j, hit) in dp.iter().copied().enumerate() {
                    if hit {
                        next[j] = true;
                        if j + 2 <= n && argv[j] == "--icon" {
                            next[j + 2] = true;
                        }
                    }
                }
            }
            ExecPart::Many => {
                // Any prefix of the remaining arguments: prefix OR of the reachable states.
                let mut reachable = false;
                for j in 0..=n {
                    reachable |= dp[j];
                    next[j] = reachable;
                }
            }
        }
        if !next.iter().any(|hit| *hit) {
            return false;
        }
        dp = next;
    }
    dp[n]
}

/// Kernel clock ticks per second in `/proc/<pid>/stat` times (`USER_HZ`: 100 on every Linux
/// architecture gorca targets).
const USER_HZ: u64 = 100;

/// How long ago a process started, from its start time in clock ticks since boot and
/// `/proc/uptime`. `None` when `/proc/uptime` cannot be read or the start is in the future.
pub fn age_ms(start_ticks: u64) -> Option<u64> {
    let up = std::fs::read_to_string("/proc/uptime").ok()?;
    age_ms_at(start_ticks, &up)
}

/// [`age_ms`] for the contents of `/proc/uptime` (`"<uptime secs> <idle secs>"`).
pub fn age_ms_at(start_ticks: u64, uptime: &str) -> Option<u64> {
    let first = uptime.split_whitespace().next()?;
    let (whole, frac) = first.split_once('.').unwrap_or((first, "0"));
    let secs: u64 = whole.parse().ok()?;
    // Hundredths of a second: `USER_HZ` is 100, so a tick is 10 ms.
    let hundredths: u64 = format!("{frac:0<2}").get(..2)?.parse().ok()?;
    let now_ms = secs.checked_mul(1000)?.checked_add(hundredths * 10)?;
    now_ms.checked_sub(start_ticks.saturating_mul(1000 / USER_HZ))
}

/// Start time of this process in clock ticks since boot (read once).
pub fn own_start_ticks() -> Option<u64> {
    static START: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *START.get_or_init(|| {
        std::fs::read_to_string("/proc/self/stat")
            .ok()
            .and_then(|s| parse_stat(&s).start)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Old string view of [`evidence_in`] for the existing namespace table tests.
    fn identity_in(
        pid: u32,
        theirs: Option<&std::path::Path>,
        ours: Option<&std::path::Path>,
        peer_user_ns: Option<&std::path::Path>,
    ) -> Option<String> {
        evidence_in(pid, theirs, ours, peer_user_ns)
            .as_ref()
            .and_then(identity_of_evidence)
    }

    const STAT: &str = "1234 (gnome-shell) S 1 1234 1234 0 -1 4194560 1000 0 0 0 10 5 0 0 20 0 12 0 98765 1000000 500 18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 3 0 0 0 0 0";

    use std::os::unix::fs::PermissionsExt as _;
    use std::os::unix::process::CommandExt as _;
    use std::process::{Child, Command, Stdio};

    /// A parallel test's fork can briefly hold a freshly copied executable open for writing,
    /// making the first spawn fail with ETXTBSY; retry before failing.
    #[allow(clippy::disallowed_methods)] // polling a retry in a test
    fn spawn_retry(mut cmd: Command) -> Child {
        (0..50)
            .find_map(|_| {
                cmd.spawn().ok().or_else(|| {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    None
                })
            })
            .expect("spawn")
    }

    fn spawn(path: &str) -> Child {
        let mut cmd = Command::new(path);
        cmd.arg("30").stdout(Stdio::null());
        spawn_retry(cmd)
    }

    fn start_of(c: &Child) -> u64 {
        read_proc_info(c.id()).start.expect("start")
    }

    #[test]
    fn a_system_binary_is_verified_by_its_file_name() {
        let mut c = spawn("/usr/bin/sleep");
        let id = verified_identity(c.id(), start_of(&c));
        let _ = c.kill();
        let _ = c.wait();
        assert_eq!(id.as_deref(), Some("sleep"));
    }

    #[test]
    fn a_copy_in_a_user_writable_directory_is_not_verified_whatever_it_is_called() {
        let dir = tempfile::tempdir_in("/var/tmp").expect("tmp");
        let copy = dir.path().join("firefox");
        std::fs::copy("/usr/bin/sleep", &copy).expect("copy");
        std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let mut c = spawn(copy.to_str().expect("utf8"));
        let id = verified_identity(c.id(), start_of(&c));
        assert_eq!(
            id,
            None,
            "a binary called firefox in {} is not Firefox",
            dir.path().display()
        );
        // Deleted while running: unverified as well.
        std::fs::remove_file(&copy).expect("rm");
        assert_eq!(verified_identity(c.id(), start_of(&c)), None);
        let _ = c.kill();
        let _ = c.wait();
        // And the path rules on their own.
        assert!(!is_trusted_system_path(&copy));
        assert!(!is_trusted_system_path(std::path::Path::new(
            "/usr/bin/sleep (deleted)"
        )));
        assert!(!is_trusted_system_path(std::path::Path::new("/var/tmp/x")));
        assert!(!is_trusted_system_path(std::path::Path::new(
            "/usr/bin/does-not-exist"
        )));
        let sleep = std::fs::canonicalize("/usr/bin/sleep").expect("canonical sleep");
        assert!(is_trusted_system_path(&sleep));
    }

    /// G-21: a binary copy, a spoofed argv[0]/comm/cmdline and a mismatched `app-gnome-*`
    /// scope are not evidence; the genuine system binary yields `Exe` with its canonical path.
    #[test]
    fn g21_identity_matrix_rejects_spoofs_and_keeps_the_canonical_exe_path() {
        let dir = tempfile::tempdir_in("/var/tmp").expect("tmp");
        let copy = dir.path().join("firefox-esr");
        std::fs::copy("/usr/bin/sleep", &copy).expect("copy");
        std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let mut spoof_cmd = std::process::Command::new(&copy);
        spoof_cmd
            .arg0("gnome-shell")
            .arg("30")
            .stdout(Stdio::null());
        let mut spoof = spawn_retry(spoof_cmd);
        let sid = start_of(&spoof);
        assert_eq!(verified_identity(spoof.id(), sid), None);
        assert_eq!(verified_evidence(spoof.id(), sid), None);
        let _ = spoof.kill();
        let _ = spoof.wait();
        let mut genuine = spawn("/usr/bin/sleep");
        let ev = verified_evidence(genuine.id(), start_of(&genuine));
        let _ = genuine.kill();
        let _ = genuine.wait();
        let canon = std::fs::canonicalize("/usr/bin/sleep").expect("canonical sleep");
        assert_eq!(
            ev,
            Some(IdentityEvidence::Exe {
                name: "sleep".into(),
                path: canon.to_string_lossy().into_owned().into(),
            })
        );
    }

    /// SF-3: several `%U`/`%F` placeholders with a long argument vector match in polynomial
    /// time (the old recursive splitter was exponential).
    #[test]
    fn desktop_exec_placeholders_are_polynomial_on_long_argv() {
        let Some(program) = trusted_system_program(None) else {
            return;
        };
        let p = parse_exec(&format!("{program} %U %F %U %F %U %F %U")).unwrap();
        let mut args = vec![program.clone()];
        for i in 0..64 {
            args.push(format!("arg{i}"));
        }
        assert!(desktop_exec_matches(&p, &args));
        // Fixed arguments around placeholders still must match in order.
        let q = parse_exec(&format!("{program} --profile %U --new-window %F")).unwrap();
        assert!(desktop_exec_matches(
            &q,
            &argv(&[program.as_str(), "--profile", "p", "--new-window", "a", "b"])
        ));
        assert!(!desktop_exec_matches(
            &q,
            &argv(&[program.as_str(), "--profile", "p", "a", "b"])
        ));
    }

    /// G-24 (AS-4): a flatpak proxy peer is attested by `.flatpak-info` and the shared scope,
    /// never by the process name or argv; a different id or scope is refused.
    #[test]
    fn g24_flatpak_proxy_peer_uses_info_and_scope_not_program_name() {
        let info = "[Application]\nname=org.mozilla.firefox\nruntime=runtime/x\n";
        let scope = Some("app-flatpak-org.mozilla.firefox-9.scope");
        assert_eq!(
            flatpak_identity(info, scope).as_deref(),
            Some("org.mozilla.firefox"),
            "the proxy process in the app's scope carries the same .flatpak-info"
        );
        assert_eq!(
            flatpak_identity("[Application]\nname=org.evil.proxy\n", scope),
            None,
            "the program name never substitutes for the info file"
        );
        assert_eq!(
            flatpak_identity(info, Some("app-flatpak-org.mozilla.firefox-9.scope/extra")),
            None
        );
    }

    /// Live V-1 probe (ignored; never part of the test run): `GORCA_FLATPAK_PID=<pid>` prints
    /// the evidence gorca verifies for a real flatpak application/proxy process.
    #[test]
    #[ignore = "needs a live flatpak pid"]
    fn live_flatpak_proxy_probe() {
        let Some(pid) = std::env::var("GORCA_FLATPAK_PID")
            .ok()
            .and_then(|p| p.parse::<u32>().ok())
        else {
            return;
        };
        let start = read_proc_info(pid).start.unwrap_or(0);
        println!(
            "flatpak evidence of {pid}: {:?}",
            verified_evidence(pid, start)
        );
    }

    #[test]
    fn the_executable_must_be_the_same_file_by_device_and_inode() {
        let mut c = spawn("/usr/bin/sleep");
        let pid = c.id();
        let same = exe_is_file(pid, std::path::Path::new("/usr/bin/sleep"));
        // Another file with the same content is not the process's executable.
        let other = exe_is_file(pid, std::path::Path::new("/usr/bin/true"));
        let _ = c.kill();
        let _ = c.wait();
        assert!(same);
        assert!(!other);
    }

    #[test]
    #[allow(clippy::disallowed_methods)] // polling a child process: a plain test thread
    fn a_process_in_another_mount_namespace_is_unverified_without_sandbox_evidence() {
        // `unshare` needs unprivileged user namespaces; where the kernel forbids them there is
        // nothing to test.
        let Ok(mut c) = Command::new("/usr/bin/unshare")
            .args(["-Urm", "/usr/bin/sleep", "30"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            return;
        };
        // Wait until the exec of sleep, so the namespace and the exe are the final ones.
        let pid = c.id();
        let mut ns_differs = false;
        for _ in 0..100 {
            std::thread::sleep(std::time::Duration::from_millis(20));
            if mount_ns(&pid.to_string()).is_some()
                && mount_ns(&pid.to_string()) != mount_ns("self")
            {
                ns_differs = true;
                break;
            }
        }
        let id = read_proc_info(pid)
            .start
            .and_then(|st| verified_identity(pid, st));
        let _ = c.kill();
        let _ = c.wait();
        if ns_differs {
            assert_eq!(
                id, None,
                "a system binary in a foreign mount namespace is not verified"
            );
        }
    }

    #[test]
    fn a_system_binary_is_verified_when_gorca_runs_in_a_private_unit_namespace() {
        // gorca as a hardened systemd unit: mount and user namespaces of its own; the peer is
        // an ordinary session process (foreign mount namespace, initial user namespace).
        let mut c = spawn("/usr/bin/sleep");
        let pid = c.id();
        let theirs = mount_ns(&pid.to_string());
        let other = std::path::PathBuf::from("mnt:[1]");
        let init = std::path::PathBuf::from(INIT_USER_NS);
        let sandboxed_user = std::path::PathBuf::from("user:[4026539999]");
        let unit = identity_in(pid, theirs.as_deref(), Some(&other), Some(&init));
        let impostor = identity_in(pid, theirs.as_deref(), Some(&other), Some(&sandboxed_user));
        let unknown_user = identity_in(pid, theirs.as_deref(), Some(&other), None);
        let unreadable = identity_in(pid, None, None, Some(&init));
        let _ = c.kill();
        let _ = c.wait();
        assert_eq!(unit.as_deref(), Some("sleep"));
        assert_eq!(
            impostor, None,
            "a foreign user namespace needs sandbox evidence"
        );
        assert_eq!(unknown_user, None);
        assert_eq!(unreadable, None);
    }

    /// Probe for a live session (read-only): `GORCA_PROBE_PID=<pid> GORCA_PROBE_OURS=mnt:[N]
    /// cargo test -p gorca-identity --lib live_peer -- --ignored --nocapture` prints the
    /// identity gorca would verify for `pid` when it runs in the mount namespace `OURS`.
    #[test]
    #[ignore = "needs a live pid"]
    fn live_peer_identity_probe() {
        let Some(pid) = std::env::var("GORCA_PROBE_PID")
            .ok()
            .and_then(|p| p.parse::<u32>().ok())
        else {
            return;
        };
        let ours = std::env::var("GORCA_PROBE_OURS")
            .ok()
            .map(std::path::PathBuf::from);
        if ours.is_none() {
            // Run inside a transient unit: the whole real path, no injected values.
            let start = read_proc_info(pid).start.unwrap_or(0);
            println!(
                "private user ns: {}, identity of {pid}: {:?}",
                in_private_user_ns(),
                verified_identity(pid, start)
            );
            return;
        }
        let id = identity_in(
            pid,
            mount_ns(&pid.to_string()).as_deref(),
            ours.as_deref(),
            std::fs::read_link(format!("/proc/{pid}/ns/user"))
                .ok()
                .as_deref(),
        );
        println!("identity of {pid}: {id:?}");
    }

    #[test]
    fn a_wrong_start_time_is_a_different_process() {
        let me = std::process::id();
        let start = read_proc_info(me).start.expect("own start time");
        assert_eq!(verified_identity(me, start + 1), None);
    }

    #[test]
    fn flatpak_and_snap_identities_are_ids_not_binary_names() {
        let info = "[Application]\nname=org.mozilla.firefox\nruntime=runtime/x\n[Instance]\ninstance-id=1\n";
        assert_eq!(
            parse_flatpak_info(info).as_deref(),
            Some("org.mozilla.firefox")
        );
        let scope = Some("app-flatpak-org.mozilla.firefox-1234.scope");
        assert_eq!(
            flatpak_identity(info, scope).as_deref(),
            Some("org.mozilla.firefox")
        );
        // The scope must agree with the info file; a mismatch or no scope is unverified.
        assert_eq!(
            flatpak_identity(info, Some("app-flatpak-org.evil.app-1.scope")),
            None
        );
        assert_eq!(flatpak_identity(info, None), None);
        // Case-sensitive: a differently-cased id is a different application.
        assert_eq!(
            flatpak_identity(info, Some("app-flatpak-org.mozilla.Firefox-1.scope")),
            None
        );
        assert_eq!(parse_flatpak_info("[Application]\nname=bad name\n"), None);
        assert_eq!(
            snap_identity("snap.chromium.chromium (enforce)\n").as_deref(),
            Some("chromium")
        );
        // Complain mode confines nothing: not evidence.
        assert_eq!(snap_identity("snap.chromium.chromium (complain)"), None);
        assert_eq!(snap_identity("snap.chromium.chromium"), None);
        assert_eq!(snap_identity("unconfined"), None);
        assert_eq!(snap_identity("snap..x"), None);
    }

    fn argv(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| (*a).to_owned()).collect()
    }

    fn minimal_argv(parts: &[ExecPart]) -> Option<Vec<String>> {
        let Some(ExecPart::Lit(program)) = parts.first() else {
            return None;
        };
        let mut out = vec![program.clone()];
        for p in &parts[1..] {
            match p {
                ExecPart::Lit(s) => out.push(s.clone()),
                ExecPart::Opt | ExecPart::Many | ExecPart::Icon => {}
            }
        }
        Some(out)
    }

    const TRUSTED_PROGRAM_CANDIDATES: &[&str] = &[
        "/usr/bin/sleep",
        "/usr/bin/true",
        "/usr/bin/false",
        "/usr/bin/env",
        "/usr/bin/cat",
        "/usr/bin/echo",
        "/usr/bin/printf",
        "/usr/bin/test",
        "/usr/bin/date",
        "/usr/bin/id",
        "/usr/bin/pwd",
        "/usr/bin/readlink",
        "/usr/bin/sh",
        "/usr/bin/bash",
        "/usr/bin/python3",
        "/usr/bin/python3.14",
    ];

    /// Find a root-owned, untamperable system program so the attestation tests do not assume
    /// one distro's binary layout (for example that `/usr/bin/sleep` is a regular file).
    fn trusted_system_program(exclude: Option<&str>) -> Option<String> {
        for path in TRUSTED_PROGRAM_CANDIDATES {
            if Some(*path) == exclude {
                continue;
            }
            if is_trusted_system_path(std::path::Path::new(path)) {
                return Some((*path).to_owned());
            }
        }
        let mut paths: Vec<std::path::PathBuf> = std::fs::read_dir("/usr/bin")
            .ok()?
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.to_str() != exclude)
            .collect();
        paths.sort();
        paths.into_iter().find_map(|path| {
            if is_trusted_system_path(&path) {
                Some(path.to_string_lossy().into_owned())
            } else {
                None
            }
        })
    }

    fn visible_skip(test: &str, reason: &str) {
        use std::io::Write as _;
        let line = format!("SKIP: {test}: {reason}\n");
        if let Ok(mut f) = std::fs::OpenOptions::new().write(true).open("/dev/stderr") {
            let _ = f.write_all(line.as_bytes());
        } else {
            eprintln!("{line}");
        }
    }

    /// G-21 (ADR-0031 §2.11.1): Exec parsing honours quoting and field codes; the matcher
    /// requires argv[0] to be the trusted program and the fixed arguments in order, so a program
    /// merely appearing later in an argument vector (or an interpreter running another script)
    /// is not attested.
    #[test]
    fn desktop_exec_matches_only_the_attested_program_and_arguments() {
        const TEST: &str =
            "proc::tests::desktop_exec_matches_only_the_attested_program_and_arguments";
        let Some(program) = trusted_system_program(None) else {
            visible_skip(TEST, "host has no root-owned system program fixture");
            return;
        };
        let Some(other_program) = trusted_system_program(Some(&program)) else {
            visible_skip(
                TEST,
                "host has fewer than two root-owned system program fixtures",
            );
            return;
        };
        let program = program.as_str();
        let other_program = other_program.as_str();
        let p = parse_exec(&format!("{program} 30 %U")).unwrap();
        assert!(desktop_exec_matches(&p, &argv(&[program, "30"])));
        assert!(desktop_exec_matches(&p, &argv(&[program, "30", "a", "b"])));
        assert!(!desktop_exec_matches(
            &p,
            &argv(&[other_program, program, "30"])
        ));
        assert!(!desktop_exec_matches(&p, &argv(&[program, program, "30"])));
        assert!(!desktop_exec_matches(&p, &argv(&[program, "31"])));
        // No placeholder: extra arguments are refused (an interpreter's `-c` never matches).
        let exact = parse_exec(&format!("{program} 30")).unwrap();
        assert!(desktop_exec_matches(&exact, &argv(&[program, "30"])));
        assert!(!desktop_exec_matches(
            &exact,
            &argv(&[program, "30", "-c", "x"])
        ));
        // An interpreter desktop entry fixes its script argument.
        let script = parse_exec(&format!(r#"{program} "/opt/my app/run.py" %U"#)).unwrap();
        assert!(desktop_exec_matches(
            &script,
            &argv(&[program, "/opt/my app/run.py", "x"])
        ));
        assert!(!desktop_exec_matches(
            &script,
            &argv(&[program, "-c", "print(1)"])
        ));
        // `%i` expands to `--icon <name>` or nothing; `%%` is a literal percent.
        let icon = parse_exec(&format!("{program} %i")).unwrap();
        assert!(desktop_exec_matches(&icon, &argv(&[program])));
        assert!(desktop_exec_matches(
            &icon,
            &argv(&[program, "--icon", "sleep"])
        ));
        let pct = parse_exec(&format!("{program} 100%%")).unwrap();
        assert!(desktop_exec_matches(&pct, &argv(&[program, "100%"])));
        // Unclosed quotes and unknown field codes are refused.
        assert!(parse_exec(&format!("{program} \"unclosed")).is_none());
        assert!(parse_exec(&format!("{program} %Z")).is_none());
        assert!(desktop_exec(&format!("[Desktop Entry]\nExec={program} %U\n")).is_some());
        assert!(desktop_exec(&format!("[Other]\nExec={program}\n")).is_none());
    }

    /// G-21: the desktop directory and file must be root-owned (never `~/.local/share` or a
    /// user-writable temp directory), the scope must name an existing system desktop entry, and
    /// a spoofed argv or scope without such an entry is refused.
    #[test]
    fn desktop_attestation_requires_root_owned_entries_and_matching_argv() {
        const TEST: &str =
            "proc::tests::desktop_attestation_requires_root_owned_entries_and_matching_argv";
        let Some(program) = trusted_system_program(None) else {
            visible_skip(TEST, "host has no root-owned system program fixture");
            return;
        };
        let program = program.as_str();
        let entries = std::path::Path::new("/usr/share/applications");
        // A user-writable desktop directory is never trusted, even with a look-alike entry.
        let tmp = tempfile::tempdir().unwrap();
        let text = format!("[Desktop Entry]\nExec={program} %U\n");
        std::fs::write(tmp.path().join("firefox-esr.desktop"), text).unwrap();
        assert_eq!(
            desktop_attestation(
                Some("app-gnome-firefox-esr-12.scope"),
                &argv(&[program]),
                &[tmp.path()],
            ),
            None,
            "a user-writable applications directory never attests"
        );
        let dirs = [entries];
        // No system entry for the spoofed scope, malformed scope, or argv[0] mismatch.
        assert_eq!(
            desktop_attestation(
                Some("app-gnome-org.evil.not-installed-1.scope"),
                &argv(&[program]),
                &dirs,
            ),
            None
        );
        assert_eq!(
            desktop_attestation(Some("app-gnome-firefox-esr-1"), &argv(&[program]), &dirs,),
            None
        );
        // Find an installed root-owned entry with a trusted program and exercise the genuine
        // path plus the spoofed `argv[0]`/command-line variants.
        if !trusted_root_dir(entries) {
            visible_skip(
                TEST,
                "host has no trusted root-owned applications directory",
            );
            return;
        }
        let Ok(rd) = std::fs::read_dir(entries) else {
            visible_skip(TEST, "host has no readable applications directory");
            return;
        };
        for e in rd.filter_map(Result::ok) {
            let name = e.file_name();
            let Some(id) = name.to_str().and_then(|n| n.strip_suffix(".desktop")) else {
                continue;
            };
            if !valid_desktop_id(id) {
                continue;
            }
            let Some(text) = read_trusted_desktop(&e.path()) else {
                continue;
            };
            let Some(pattern) = desktop_exec(&text) else {
                continue;
            };
            let Some(prog) = minimal_argv(&pattern) else {
                continue;
            };
            if !is_trusted_system_path(std::path::Path::new(&prog[0])) {
                continue;
            }
            let scope = format!("app-gnome-{id}-42.scope");
            assert_eq!(
                desktop_attestation(Some(&scope), &prog, &dirs).as_deref(),
                Some(id),
                "genuine {id}"
            );
            let Some(other) = trusted_system_program(Some(&prog[0])) else {
                visible_skip(
                    TEST,
                    "host has fewer than two root-owned system program fixtures for spoof cases",
                );
                return;
            };
            let mut spoof = vec![other.clone()];
            spoof.extend(prog.iter().cloned());
            assert_eq!(
                desktop_attestation(Some(&scope), &spoof, &dirs),
                None,
                "{id}: the program merely appearing in argv is not attested"
            );
            // A system entry exists for `id`, but its `Exec=` program is not this one.
            assert_eq!(
                desktop_attestation(Some(&scope), &argv(&[other.as_str()]), &dirs),
                None,
                "{id}: another trusted program is not attested"
            );
            return;
        }
        visible_skip(TEST, "host has no trusted root-owned desktop entry fixture");
    }

    #[test]
    fn the_age_of_a_process_follows_uptime_and_start_ticks() {
        // Started at tick 98_765 (987.65 s), now 990.0 s since boot: 2.35 s old.
        assert_eq!(age_ms_at(98_765, "990.00 5000.00\n"), Some(2350));
        assert_eq!(
            age_ms_at(99_100, "990.00 1.0"),
            None,
            "a start in the future is no age"
        );
        assert_eq!(age_ms_at(1, "garbage"), None);
    }

    #[test]
    fn pgrp_and_start_time_are_read() {
        let p = parse_stat(STAT);
        assert_eq!(p.pgrp, Some(1234));
        assert_eq!(p.start, Some(98_765));
    }

    #[test]
    fn a_hostile_command_name_cannot_shift_the_fields() {
        let evil = STAT.replace("(gnome-shell)", "(a) S 9 9 9 0 (b c)");
        let p = parse_stat(&evil);
        assert_eq!(p.start, Some(98_765));
        assert_eq!(p.pgrp, Some(1234));
    }

    #[test]
    fn the_systemd_unit_comes_from_the_cgroup_path() {
        let gnome = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-gnome-firefox-533563.scope\n";
        assert_eq!(
            parse_cgroup(gnome).as_deref(),
            Some("app-gnome-firefox-533563.scope")
        );
        // A process inside a service's sub-cgroup belongs to the service.
        let svc = "0::/system.slice/foo.service/sub\n";
        assert_eq!(parse_cgroup(svc).as_deref(), Some("foo.service"));
        // Only slices, or the root: no unit, the caller falls back to the process group.
        assert_eq!(parse_cgroup("0::/user.slice\n"), None);
        assert_eq!(parse_cgroup("0::/\n"), None);
        assert_eq!(parse_cgroup(""), None);
        // cgroup v1 style lines work too.
        assert_eq!(
            parse_cgroup("12:cpu:/user.slice/session-3.scope\n").as_deref(),
            Some("session-3.scope")
        );
    }

    /// Shell-launched applications share the shell's process group but not its systemd scope:
    /// the unit is the grouping key, the process group only the fallback.
    #[test]
    fn grouping_prefers_the_scope_over_the_process_group() {
        let firefox = ProcInfo {
            pgrp: Some(532_394),
            start: Some(1),
            scope: Some("app-gnome-firefox-533563.scope".to_owned()),
            ..ProcInfo::default()
        };
        let terminal = ProcInfo {
            pgrp: Some(532_394),
            start: Some(2),
            scope: Some("app-org.gnome.Terminal.slice-1.scope".to_owned()),
            ..ProcInfo::default()
        };
        let shell_pgrp_only = ProcInfo {
            pgrp: Some(532_394),
            start: Some(3),
            scope: None,
            ..ProcInfo::default()
        };
        assert_ne!(
            firefox.group_key(),
            terminal.group_key(),
            "same pgid, different scopes"
        );
        assert_ne!(firefox.group_key(), shell_pgrp_only.group_key());
        assert_eq!(
            shell_pgrp_only.group_key(),
            Some(532_394),
            "fallback: the pgid"
        );
        assert_eq!(ProcInfo::default().group_key(), None);
        // A scope key never collides with a pgid-valued key.
        assert!(firefox.group_key().is_some_and(|k| k >= 1 << 63));
    }

    #[test]
    fn garbage_is_unknown_not_a_panic() {
        assert_eq!(parse_stat(""), ProcInfo::default());
        assert_eq!(parse_stat("no parens here"), ProcInfo::default());
        assert_eq!(parse_stat("1 (x) S"), ProcInfo::default());
    }

    #[test]
    fn our_own_process_is_known() {
        let pid = std::process::id();
        let p = read_proc_info(pid);
        assert!(p.start.is_some() && p.pgrp.is_some());
        assert!(p.same_uid, "our own /proc entry belongs to our uid");
        assert_eq!(read_proc_info(u32::MAX), ProcInfo::default());
    }

    #[test]
    fn process_identity_requires_same_uid_and_matching_start() {
        let pid = std::process::id();
        let info = read_proc_info(pid);
        let start = info.start.expect("own start time");
        assert_eq!(
            process_identity(pid, start),
            Some(ProcessIdentity { pid, start })
        );
        assert_eq!(process_identity(pid, start.wrapping_add(1)), None);
        assert_eq!(process_identity(u32::MAX, start), None);
        // parse_stat never invents a uid verdict; only read_proc_info computes it.
        assert!(!parse_stat(STAT).same_uid);
        assert!(!ProcInfo::default().same_uid);
    }
    #[test]
    fn parse_stat_keeps_comm_with_spaces_and_parentheses() {
        let stat = "12 (Web Content (x)) S 1 2 2 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 4321 0 0";
        let info = parse_stat(stat);
        assert_eq!(info.comm.as_deref(), Some("Web Content (x)"));
        assert_eq!(info.pgrp, Some(2));
        assert_eq!(info.start, Some(4321));
        assert_eq!(info.exe_name, None);
    }

    #[test]
    fn proc_evidence_reads_this_process_comm_and_exe_name() {
        let pid = std::process::id();
        let info = read_proc_evidence(pid);
        assert!(
            info.comm.as_deref().is_some_and(|c| !c.is_empty()),
            "comm must be read from /proc/<pid>/stat: {info:?}"
        );
        assert!(
            info.exe_name.as_deref().is_some_and(|e| !e.is_empty()),
            "the executable file name must be read from /proc/<pid>/exe: {info:?}"
        );
        assert!(
            !info
                .exe_name
                .as_deref()
                .unwrap_or("")
                .ends_with(" (deleted)")
        );
    }
}
