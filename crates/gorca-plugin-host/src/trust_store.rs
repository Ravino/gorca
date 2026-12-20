// SPDX-License-Identifier: GPL-3.0-or-later
//! The trust record of local third-party packages (ADR-0031 §2.3): `plugin-trust.toml` in the
//! user's configuration directory. One module for the reader (the daemon, read-only) and the
//! writer (the `gorca plugin` command, outside the sandbox, TP-5).
//!
//! ```toml
//! version = 1
//!
//! [[plugin]]
//! id = "example.helpdesk"
//! digest = "sha256:<64 hex>"      # the PD-1 package digest
//! manifest = "sha256:<64 hex>"    # SHA-256 of manifest.toml alone
//! level = "trusted"
//! enabled = true
//! consent = ["act"]
//! trusted-on = "2026-10-27"
//! ```
//!
//! Reading fails closed (TR-2): a file that is not a regular file owned by the user, is group- or
//! world-writable, does not parse or has an unknown `version` turns every third-party package off.
//! A single record with an unknown key, an unknown `level`, a bad digest or a duplicate id is
//! ignored (that package stays untrusted) and the rest applies.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read as _, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::path::Path;

use toml_edit::{DocumentMut, Item};

use crate::layout::PackageDigest;
use crate::trust::parse_perm;

/// File name of the record.
pub const TRUST_FILE: &str = "plugin-trust.toml";
/// File name of the advisory lock the writer holds.
pub const LOCK_FILE: &str = "plugin-trust.lock";
/// Largest record file the reader accepts.
pub const MAX_TRUST_BYTES: u64 = 1 << 20;
/// Most records the reader accepts.
pub const MAX_RECORDS: usize = 4096;
/// The only `version` this host reads.
pub const TRUST_VERSION: i64 = 1;

/// One trusted package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustRecord {
    /// Plugin id.
    pub id: String,
    /// The pinned package digest (TR-1).
    pub digest: PackageDigest,
    /// SHA-256 of `manifest.toml` alone (the cheap startup check, LS-2).
    pub manifest: [u8; 32],
    /// False: the package is known and disabled.
    pub enabled: bool,
    /// Consent-gated permissions the user confirmed at trust time.
    pub consent: Vec<String>,
    /// Informational date, `YYYY-MM-DD`.
    pub trusted_on: String,
}

/// The records of a usable file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrustSnapshot {
    /// By plugin id.
    pub records: BTreeMap<String, TrustRecord>,
    /// Records skipped because they did not validate (their packages stay untrusted).
    pub ignored: usize,
}

/// Why the whole file is unusable (every third-party package is off).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Unusable {
    /// The last path component is a symlink.
    #[error("the trust file is a symlink")]
    Symlink,
    /// Not a regular file.
    #[error("the trust file is not a regular file")]
    NotRegular,
    /// Group- or world-writable.
    #[error("the trust file is group- or world-writable")]
    Writable,
    /// Owned by someone else.
    #[error("the trust file is not owned by the user")]
    WrongOwner,
    /// Over [`MAX_TRUST_BYTES`] or more than [`MAX_RECORDS`] records.
    #[error("the trust file is too large")]
    TooLarge,
    /// Not UTF-8.
    #[error("the trust file is not UTF-8")]
    NotUtf8,
    /// Not TOML, or the wrong shape.
    #[error("the trust file does not parse")]
    Parse,
    /// `version` is missing or not the supported one.
    #[error("the trust file has an unknown version")]
    Version,
    /// An I/O error.
    #[error("the trust file cannot be read")]
    Unreadable,
}

impl Unusable {
    /// A stable code for logs.
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Self::Symlink => "symlink",
            Self::NotRegular => "not-regular",
            Self::Writable => "writable",
            Self::WrongOwner => "wrong-owner",
            Self::TooLarge => "too-large",
            Self::NotUtf8 => "not-utf8",
            Self::Parse => "parse",
            Self::Version => "version",
            Self::Unreadable => "unreadable",
        }
    }
}

/// The state of the file as the daemon sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustFile {
    /// There is no file: nothing is trusted.
    Absent,
    /// The file is usable.
    Usable(TrustSnapshot),
    /// The file is not usable: every third-party package is off.
    Unusable(Unusable),
}

impl TrustFile {
    /// The record of `id` when the file is usable.
    #[must_use]
    pub fn record(&self, id: &str) -> Option<&TrustRecord> {
        match self {
            Self::Usable(s) => s.records.get(id),
            Self::Absent | Self::Unusable(_) => None,
        }
    }
}

fn hex_digest(s: &str) -> Option<[u8; 32]> {
    PackageDigest::from_hex(s.strip_prefix("sha256:")?).map(|d| d.0)
}

fn valid_id(id: &str) -> bool {
    // The same rule as the manifest's `id`: [a-z0-9-]+(\.[a-z0-9-]+)+, at most 64 bytes.
    id.len() <= 64
        && id.split('.').count() >= 2
        && id.split('.').all(|l| {
            !l.is_empty()
                && l.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

fn valid_date(s: &str) -> bool {
    s.len() <= 10 && s.bytes().all(|b| b.is_ascii_digit() || b == b'-')
}

fn parse_record(t: &dyn toml_edit::TableLike) -> Option<TrustRecord> {
    const KEYS: [&str; 7] = [
        "id",
        "digest",
        "manifest",
        "level",
        "enabled",
        "consent",
        "trusted-on",
    ];
    if t.iter().any(|(k, _)| !KEYS.contains(&k)) {
        return None;
    }
    let id = t.get("id")?.as_str()?;
    if !valid_id(id) || t.get("level")?.as_str()? != "trusted" {
        return None;
    }
    let digest = PackageDigest(hex_digest(t.get("digest")?.as_str()?)?);
    let manifest = hex_digest(t.get("manifest")?.as_str()?)?;
    let enabled = t.get("enabled")?.as_bool()?;
    let mut consent = Vec::new();
    if let Some(c) = t.get("consent") {
        for v in c.as_array()? {
            let name = v.as_str()?;
            parse_perm(name).ok()?;
            consent.push(name.to_owned());
        }
    }
    let trusted_on = match t.get("trusted-on") {
        None => String::new(),
        Some(v) => v.as_str().filter(|s| valid_date(s))?.to_owned(),
    };
    Some(TrustRecord {
        id: id.to_owned(),
        digest,
        manifest,
        enabled,
        consent,
        trusted_on,
    })
}

/// Parse the text of a trust file (no filesystem checks).
pub fn parse(text: &str) -> Result<TrustSnapshot, Unusable> {
    let doc: DocumentMut = text.parse().map_err(|_| Unusable::Parse)?;
    match doc.get("version").and_then(Item::as_integer) {
        Some(TRUST_VERSION) => {}
        _ => return Err(Unusable::Version),
    }
    let mut snap = TrustSnapshot::default();
    let Some(plugins) = doc.get("plugin") else {
        return Ok(snap);
    };
    let tables = plugins.as_array_of_tables().ok_or(Unusable::Parse)?;
    if tables.len() > MAX_RECORDS {
        return Err(Unusable::TooLarge);
    }
    // An id that appears twice is ambiguous: both records are dropped.
    let mut dup: Vec<String> = Vec::new();
    for t in tables {
        match parse_record(t) {
            Some(r) => {
                if snap.records.contains_key(&r.id) {
                    dup.push(r.id.clone());
                }
                snap.records.insert(r.id.clone(), r);
            }
            None => snap.ignored += 1,
        }
    }
    for id in dup {
        snap.records.remove(&id);
        snap.ignored += 2;
    }
    Ok(snap)
}

fn current_uid() -> std::io::Result<u32> {
    Ok(fs::metadata("/proc/self")?.uid())
}

/// Read the trust file at `path` (TR-2). Never panics, never writes.
#[must_use]
pub fn read(path: &Path) -> TrustFile {
    let f = match crate::fsx::open_regular(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return TrustFile::Absent,
        Err(e) if e.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) => {
            return TrustFile::Unusable(Unusable::Symlink);
        }
        Err(e) if e.kind() == std::io::ErrorKind::InvalidInput => {
            return TrustFile::Unusable(Unusable::NotRegular);
        }
        Err(_) => return TrustFile::Unusable(Unusable::Unreadable),
    };
    let Ok(m) = f.metadata() else {
        return TrustFile::Unusable(Unusable::Unreadable);
    };
    if m.mode() & 0o022 != 0 {
        return TrustFile::Unusable(Unusable::Writable);
    }
    match current_uid() {
        Ok(me) if me == m.uid() => {}
        Ok(_) => return TrustFile::Unusable(Unusable::WrongOwner),
        Err(_) => return TrustFile::Unusable(Unusable::Unreadable),
    }
    if m.len() > MAX_TRUST_BYTES {
        return TrustFile::Unusable(Unusable::TooLarge);
    }
    let mut buf = Vec::new();
    if f.take(MAX_TRUST_BYTES + 1).read_to_end(&mut buf).is_err() {
        return TrustFile::Unusable(Unusable::Unreadable);
    }
    if buf.len() as u64 > MAX_TRUST_BYTES {
        return TrustFile::Unusable(Unusable::TooLarge);
    }
    let Ok(text) = String::from_utf8(buf) else {
        return TrustFile::Unusable(Unusable::NotUtf8);
    };
    match parse(&text) {
        Ok(s) => TrustFile::Usable(s),
        Err(u) => TrustFile::Unusable(u),
    }
}

/// Why a write failed.
#[derive(Debug, thiserror::Error)]
pub enum WriteError {
    /// The existing file is unusable; the writer will not overwrite what it cannot read.
    #[error("the existing trust file is unusable ({}): fix or remove it first", .0.code())]
    Unusable(Unusable),
    /// The existing file holds records this version ignores; rewriting would lose them.
    #[error("{0} record(s) of the trust file are ignored by this version: edit the file by hand")]
    IgnoredRecords(usize),
    /// I/O error.
    #[error("trust file i/o: {0}")]
    Io(#[from] std::io::Error),
}

/// Serialize `snap` as the canonical file text.
#[must_use]
pub fn render(snap: &TrustSnapshot) -> String {
    use std::fmt::Write as _;
    let mut out = String::from(
        "# Written by `gorca plugin`. The daemon only reads this file.\nversion = 1\n",
    );
    for r in snap.records.values() {
        let hex = |d: &[u8; 32]| PackageDigest(*d).to_hex();
        let consent = r
            .consent
            .iter()
            .map(|c| format!("\"{c}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let _ = write!(
            out,
            "\n[[plugin]]\nid = \"{}\"\ndigest = \"sha256:{}\"\nmanifest = \"sha256:{}\"\nlevel = \"trusted\"\nenabled = {}\nconsent = [{}]\n",
            r.id,
            hex(&r.digest.0),
            hex(&r.manifest),
            r.enabled,
            consent
        );
        if !r.trusted_on.is_empty() {
            let _ = writeln!(out, "trusted-on = \"{}\"", r.trusted_on);
        }
    }
    out
}

/// Read-modify-write the trust file under an advisory lock, atomically (temp file in the same
/// directory, `fsync`, `rename`). Two concurrent writers serialise on `plugin-trust.lock`.
/// The directory is created `0700` and the file `0600`, explicitly (the umask is not trusted).
pub fn update<R>(path: &Path, f: impl FnOnce(&mut TrustSnapshot) -> R) -> Result<R, WriteError> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(dir.join(LOCK_FILE))?;
    rustix::fs::flock(&lock, rustix::fs::FlockOperation::LockExclusive)
        .map_err(|e| std::io::Error::from_raw_os_error(e.raw_os_error()))?;
    let mut snap = match read(path) {
        TrustFile::Absent => TrustSnapshot::default(),
        TrustFile::Usable(s) => s,
        TrustFile::Unusable(u) => return Err(WriteError::Unusable(u)),
    };
    if snap.ignored > 0 {
        return Err(WriteError::IgnoredRecords(snap.ignored));
    }
    let r = f(&mut snap);
    let text = render(&snap);
    let mut rnd = [0u8; 8];
    getrandom::fill(&mut rnd).map_err(|e| std::io::Error::other(e.to_string()))?;
    let tmp = dir.join(format!(
        ".{TRUST_FILE}.{}",
        rnd.iter().fold(String::new(), |mut s, b| {
            use std::fmt::Write as _;
            let _ = write!(s, "{b:02x}");
            s
        })
    ));
    let mut out = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&tmp)?;
    let written = out.write_all(text.as_bytes()).and_then(|()| out.sync_all());
    if let Err(e) = written.and_then(|()| fs::rename(&tmp, path)) {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    // Make the rename durable.
    fs::File::open(dir)?.sync_all()?;
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    fn h(b: u8) -> String {
        format!("sha256:{}", PackageDigest([b; 32]).to_hex())
    }

    fn rec(id: &str, b: u8) -> String {
        format!(
            "[[plugin]]\nid = \"{id}\"\ndigest = \"{}\"\nmanifest = \"{}\"\nlevel = \"trusted\"\nenabled = true\nconsent = [\"act\"]\ntrusted-on = \"2026-10-27\"\n",
            h(b),
            h(b + 1)
        )
    }

    fn dir() -> tempfile::TempDir {
        let d = tempfile::tempdir().expect("tmp");
        fs::set_permissions(d.path(), fs::Permissions::from_mode(0o700)).expect("chmod");
        d
    }

    #[test]
    fn a_good_file_parses() {
        let t = format!(
            "version = 1\n\n{}\n{}",
            rec("example.a", 1),
            rec("example.b", 5)
        );
        let s = parse(&t).expect("parse");
        assert_eq!(s.records.len(), 2);
        let a = &s.records["example.a"];
        assert_eq!(a.digest, PackageDigest([1; 32]));
        assert_eq!(a.manifest, [2; 32]);
        assert!(a.enabled);
        assert_eq!(a.consent, vec!["act".to_owned()]);
        assert_eq!(s.ignored, 0);
    }

    #[test]
    fn unknown_version_or_shape_is_unusable() {
        for t in [
            "",
            "version = 2\n",
            "version = \"1\"\n",
            "version = 1\nplugin = 3\n",
            "not toml [[[",
        ] {
            assert!(parse(t).is_err(), "{t:?}");
        }
    }

    #[test]
    fn a_bad_record_is_ignored_and_the_rest_applies() {
        let bad_key = rec("example.x", 9).replace("enabled = true", "enabled = true\nextra = 1");
        let bad_level = rec("example.y", 9).replace("\"trusted\"", "\"limited\"");
        let bad_digest = rec("example.z", 9).replace("sha256:", "md5:");
        let bad_perm = rec("example.p", 9).replace("\"act\"", "\"fly\"");
        let t = format!(
            "version = 1\n{}\n{bad_key}\n{bad_level}\n{bad_digest}\n{bad_perm}",
            rec("example.ok", 1)
        );
        let s = parse(&t).expect("parse");
        assert_eq!(s.records.keys().collect::<Vec<_>>(), vec!["example.ok"]);
        assert_eq!(s.ignored, 4);
    }

    #[test]
    fn a_duplicate_id_drops_both_records() {
        let t = format!(
            "version = 1\n{}\n{}",
            rec("example.a", 1),
            rec("example.a", 3)
        );
        let s = parse(&t).expect("parse");
        assert!(s.records.is_empty());
        assert_eq!(s.ignored, 2);
    }

    #[test]
    fn the_file_checks_of_tr2() {
        let d = dir();
        let p = d.path().join(TRUST_FILE);
        assert_eq!(read(&p), TrustFile::Absent);
        fs::write(&p, "version = 1\n").expect("w");
        fs::set_permissions(&p, fs::Permissions::from_mode(0o600)).expect("chmod");
        assert!(matches!(read(&p), TrustFile::Usable(_)));
        fs::set_permissions(&p, fs::Permissions::from_mode(0o660)).expect("chmod");
        assert_eq!(read(&p), TrustFile::Unusable(Unusable::Writable));
        fs::set_permissions(&p, fs::Permissions::from_mode(0o602)).expect("chmod");
        assert_eq!(read(&p), TrustFile::Unusable(Unusable::Writable));
        fs::set_permissions(&p, fs::Permissions::from_mode(0o600)).expect("chmod");
        // A symlink in the last component, even to a good file.
        let real = d.path().join("real.toml");
        fs::write(&real, "version = 1\n").expect("w");
        fs::set_permissions(&real, fs::Permissions::from_mode(0o600)).expect("chmod");
        let link = d.path().join("link.toml");
        std::os::unix::fs::symlink(&real, &link).expect("ln");
        assert_eq!(read(&link), TrustFile::Unusable(Unusable::Symlink));
        // A directory, a FIFO.
        let sub = d.path().join("sub");
        fs::create_dir(&sub).expect("mkdir");
        assert_eq!(read(&sub), TrustFile::Unusable(Unusable::NotRegular));
        // Unparsable, unknown version, too large.
        fs::write(&p, "garbage [[[").expect("w");
        assert_eq!(read(&p), TrustFile::Unusable(Unusable::Parse));
        fs::write(&p, "version = 9\n").expect("w");
        assert_eq!(read(&p), TrustFile::Unusable(Unusable::Version));
        fs::write(
            &p,
            vec![b'#'; usize::try_from(MAX_TRUST_BYTES).expect("fits") + 1],
        )
        .expect("w");
        assert_eq!(read(&p), TrustFile::Unusable(Unusable::TooLarge));
        fs::write(&p, [0xff, 0xfe]).expect("w");
        assert_eq!(read(&p), TrustFile::Unusable(Unusable::NotUtf8));
    }

    #[test]
    fn update_round_trips_and_sets_modes() {
        let d = dir();
        let p = d.path().join("gorca").join(TRUST_FILE);
        let r = TrustRecord {
            id: "example.a".into(),
            digest: PackageDigest([7; 32]),
            manifest: [8; 32],
            enabled: true,
            consent: vec![],
            trusted_on: "2026-10-27".into(),
        };
        update(&p, |s| {
            s.records.insert(r.id.clone(), r.clone());
        })
        .expect("write");
        let TrustFile::Usable(s) = read(&p) else {
            panic!("usable");
        };
        assert_eq!(s.records["example.a"], r);
        let m = fs::metadata(&p).expect("meta").permissions().mode() & 0o777;
        assert_eq!(m, 0o600);
        let dm = fs::metadata(p.parent().expect("dir"))
            .expect("meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dm, 0o700);
        update(&p, |s| {
            s.records.remove("example.a");
        })
        .expect("write");
        let TrustFile::Usable(s) = read(&p) else {
            panic!("usable");
        };
        assert!(s.records.is_empty());
    }

    #[test]
    fn update_refuses_to_overwrite_what_it_cannot_read_or_would_lose() {
        let d = dir();
        let p = d.path().join(TRUST_FILE);
        fs::write(&p, "garbage [[[").expect("w");
        fs::set_permissions(&p, fs::Permissions::from_mode(0o600)).expect("chmod");
        assert!(matches!(
            update(&p, |_| ()),
            Err(WriteError::Unusable(Unusable::Parse))
        ));
        let t = format!(
            "version = 1\n{}",
            rec("example.x", 1).replace("enabled = true", "enabled = true\nextra = 1")
        );
        fs::write(&p, t).expect("w");
        assert!(matches!(
            update(&p, |_| ()),
            Err(WriteError::IgnoredRecords(1))
        ));
    }

    #[test]
    fn two_concurrent_writers_leave_a_valid_file_with_both_records() {
        let d = dir();
        let p = d.path().join(TRUST_FILE);
        let handles: Vec<_> = (0..8u8)
            .map(|i| {
                let p = p.clone();
                std::thread::spawn(move || {
                    update(&p, |s| {
                        let id = format!("example.w{i}");
                        s.records.insert(
                            id.clone(),
                            TrustRecord {
                                id,
                                digest: PackageDigest([i; 32]),
                                manifest: [i; 32],
                                enabled: true,
                                consent: vec![],
                                trusted_on: String::new(),
                            },
                        );
                    })
                })
            })
            .collect();
        for h in handles {
            h.join().expect("thread").expect("write");
        }
        let TrustFile::Usable(s) = read(&p) else {
            panic!("usable");
        };
        assert_eq!(s.records.len(), 8, "no lost update");
        assert_eq!(s.ignored, 0);
    }
}
