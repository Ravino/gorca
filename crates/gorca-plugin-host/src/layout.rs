// SPDX-License-Identifier: GPL-3.0-or-later
//! The closed package layout (ADR-0031 PK-1..PK-5) and the package digest (PD-1).
//!
//! ```text
//! <id>/
//!   manifest.toml          required
//!   plugin.wasm            required, except for `world = "data"` (validated after the manifest)
//!   scopes.toml            only for `world = "data"` with `[provides] system-scopes`
//!   i18n/<lang>.msg        optional, `en` and `ru`
//!   LICENSE*, README*      optional, ignored by the host but pinned
//! ```
//!
//! [`read_package`] reads every file exactly once into memory and the digest is computed over
//! those bytes; callers use only the returned buffers, so there is no window between check and
//! use (PK-5). The digest is one function for every tier.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read as _;
use std::os::fd::OwnedFd;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags};
use rustix::io::Errno;
use sha2::{Digest as _, Sha256};

use crate::sysscope::SCOPES_PATH;

/// Manifest cap.
pub const MAX_MANIFEST_BYTES: u64 = 64 << 10;
/// Component file cap (ADR-0026 §2.5.3).
pub const MAX_COMPONENT_BYTES: u64 = 8 << 20;
/// Whole package cap (ADR-0026 §2.5.3).
pub const MAX_PACKAGE_BYTES: u64 = 16 << 20;
/// One message catalog (ADR-0031 PK-4).
pub const MAX_CATALOG_BYTES: u64 = 256 << 10;
/// `scopes.toml` of the system-scopes data package.
pub const MAX_SCOPES_BYTES: u64 = 64 << 10;
/// One `LICENSE*` or `README*` file.
pub const MAX_DOC_BYTES: u64 = 256 << 10;
/// Most entries a package may hold (a hostile directory must not make the loader read forever).
pub const MAX_PACKAGE_FILES: usize = 16;
/// Catalog languages a package may carry.
pub const CATALOG_LANGS: [&str; 2] = ["en", "ru"];
/// Domain separation prefix of the package digest.
pub const DIGEST_DOMAIN: &[u8] = b"gorca-package-v1\n";

/// Relative path of the manifest inside a package.
pub const MANIFEST_PATH: &str = "manifest.toml";
/// Relative path of the component inside a package.
pub const COMPONENT_PATH: &str = "plugin.wasm";

/// The package digest (PD-1): SHA-256 over the domain prefix and, per file in bytewise path
/// order, `path ‖ 0x00 ‖ u64_le(len) ‖ SHA-256(contents)`.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct PackageDigest(pub [u8; 32]);

impl PackageDigest {
    /// Lower-case hex.
    #[must_use]
    pub fn to_hex(&self) -> String {
        use std::fmt::Write as _;
        self.0.iter().fold(String::with_capacity(64), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
    }

    /// Parse 64 hex digits.
    #[must_use]
    pub fn from_hex(hex: &str) -> Option<Self> {
        if hex.len() != 64 || !hex.is_ascii() {
            return None;
        }
        let mut d = [0u8; 32];
        for (i, b) in d.iter_mut().enumerate() {
            *b = u8::from_str_radix(hex.get(2 * i..2 * i + 2)?, 16).ok()?;
        }
        Some(Self(d))
    }
}

impl std::fmt::Debug for PackageDigest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PackageDigest({})", self.to_hex())
    }
}

/// The verified contents of a package: relative `/`-separated path to bytes.
pub type PackageFiles = BTreeMap<String, Vec<u8>>;

/// The package digest over `files` (PD-1). Independent of mtime, mode and directory order.
#[must_use]
pub fn package_digest(files: &PackageFiles) -> PackageDigest {
    let mut h = Sha256::new();
    h.update(DIGEST_DOMAIN);
    // `BTreeMap<String, _>` iterates in bytewise (UTF-8) order of the path.
    for (path, bytes) in files {
        h.update(path.as_bytes());
        h.update([0u8]);
        h.update((bytes.len() as u64).to_le_bytes());
        h.update(Sha256::digest(bytes));
    }
    PackageDigest(h.finalize().into())
}

/// Why a package layout was refused (a stable code for tests, the CLI and the diagnostics).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefuseCode {
    /// An entry the closed layout does not name.
    ExtraEntry,
    /// A symlink (file or directory).
    Symlink,
    /// A device, FIFO or socket.
    SpecialFile,
    /// A directory other than `i18n/`, or a directory inside it.
    NestedDir,
    /// A file above its cap, or the package above its total cap.
    TooLarge,
    /// More than [`MAX_PACKAGE_FILES`] entries.
    TooManyFiles,
    /// A directory or file writable by its group or by everyone.
    Writable,
    /// A directory or file owned by someone other than the policy allows.
    WrongOwner,
    /// `manifest.toml` or `plugin.wasm` is absent.
    Missing,
    /// A catalog is not UTF-8.
    NotUtf8,
    /// The package directory is not named after its plugin id (PK-1).
    NameMismatch,
    /// I/O error while reading.
    Unreadable,
}

impl RefuseCode {
    /// The stable code.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ExtraEntry => "extra-entry",
            Self::Symlink => "symlink",
            Self::SpecialFile => "special-file",
            Self::NestedDir => "nested-dir",
            Self::TooLarge => "too-large",
            Self::TooManyFiles => "too-many-files",
            Self::Writable => "writable",
            Self::WrongOwner => "wrong-owner",
            Self::Missing => "missing",
            Self::NotUtf8 => "not-utf8",
            Self::NameMismatch => "name-mismatch",
            Self::Unreadable => "unreadable",
        }
    }
}

/// Who may own the package directory and its files (ADR-0031 PK-4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnerPolicy {
    /// root only.
    Root,
    /// The effective user of this process only (a local third-party package).
    CurrentUser,
    /// Any owner. First-party packages are installed root-owned, a development tree (and every
    /// test) is user-owned, and inside the daemon's own user namespace (`ProtectSystem=strict` in
    /// a user unit) root's files appear as the unmapped `nobody`. The pin, not the owner, is what
    /// makes a first-party package trusted; the mode rule (no group or world write) still holds.
    Any,
}

impl OwnerPolicy {
    fn allows(self, uid: u32, me: u32) -> bool {
        match self {
            Self::Root => uid == 0,
            Self::CurrentUser => uid == me,
            Self::Any => true,
        }
    }
}

/// A refused layout: a code and the entry name (a file name inside the package, never content).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("package layout refused ({}): {entry}", code.as_str())]
pub struct LayoutError {
    /// The code.
    pub code: RefuseCode,
    /// The entry (relative path) it concerns, or `.` for the package directory.
    pub entry: String,
}

fn refuse(code: RefuseCode, entry: &str) -> LayoutError {
    LayoutError {
        code,
        entry: entry.to_owned(),
    }
}

fn current_uid() -> std::io::Result<u32> {
    Ok(fs::metadata("/proc/self")?.uid())
}

fn check_meta(
    mode: u32,
    uid: u32,
    entry: &str,
    owner: OwnerPolicy,
    me: u32,
) -> Result<(), LayoutError> {
    if mode & 0o022 != 0 {
        return Err(refuse(RefuseCode::Writable, entry));
    }
    if !owner.allows(uid, me) {
        return Err(refuse(RefuseCode::WrongOwner, entry));
    }
    Ok(())
}

fn type_error(ft: FileType, entry: &str) -> LayoutError {
    match ft {
        FileType::Symlink => refuse(RefuseCode::Symlink, entry),
        FileType::Directory => refuse(RefuseCode::NestedDir, entry),
        FileType::Fifo | FileType::Socket | FileType::CharacterDevice | FileType::BlockDevice => {
            refuse(RefuseCode::SpecialFile, entry)
        }
        FileType::RegularFile | FileType::Unknown => refuse(RefuseCode::ExtraEntry, entry),
    }
}

/// Cap of a package-relative path, `None` when the closed layout does not name it.
fn cap_of(rel: &str) -> Option<u64> {
    match rel {
        MANIFEST_PATH => Some(MAX_MANIFEST_BYTES),
        COMPONENT_PATH => Some(MAX_COMPONENT_BYTES),
        SCOPES_PATH => Some(MAX_SCOPES_BYTES),
        _ => {
            if let Some(name) = rel.strip_prefix("i18n/") {
                let lang = name.strip_suffix(".msg")?;
                CATALOG_LANGS.contains(&lang).then_some(MAX_CATALOG_BYTES)
            } else if !rel.contains('/')
                && (rel.starts_with("LICENSE") || rel.starts_with("README"))
            {
                Some(MAX_DOC_BYTES)
            } else {
                None
            }
        }
    }
}

/// The directory flags: never follow a symlink, never block, close on exec.
fn dir_flags() -> OFlags {
    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
}

fn file_type_of(st: &rustix::fs::Stat) -> FileType {
    FileType::from_raw_mode(st.st_mode)
}

/// Open a directory (the package root by path, `i18n` relative to its parent's descriptor) and
/// check its type, owner and mode on the descriptor itself.
fn open_dir(
    at: Option<&OwnedFd>,
    name: &str,
    rel: &str,
    owner: OwnerPolicy,
    me: u32,
) -> Result<OwnedFd, LayoutError> {
    let r = match at {
        None => rustix::fs::open(name, dir_flags(), Mode::empty()),
        Some(d) => rustix::fs::openat(d, name, dir_flags(), Mode::empty()),
    };
    let fd = r.map_err(|e| match e {
        // `O_NOFOLLOW | O_DIRECTORY` on a symlink reports ELOOP or ENOTDIR depending on the kernel.
        Errno::LOOP => refuse(RefuseCode::Symlink, rel),
        Errno::NOTDIR => {
            // Only the error code is chosen here (the open already failed): a symlink or a file.
            let st = match at {
                None => rustix::fs::lstat(name),
                Some(d) => rustix::fs::statat(d, name, AtFlags::SYMLINK_NOFOLLOW),
            };
            match st.map(|s| file_type_of(&s)) {
                Ok(FileType::Symlink) => refuse(RefuseCode::Symlink, rel),
                _ => refuse(RefuseCode::ExtraEntry, rel),
            }
        }
        _ => refuse(RefuseCode::Unreadable, rel),
    })?;
    let st = rustix::fs::fstat(&fd).map_err(|_| refuse(RefuseCode::Unreadable, rel))?;
    check_meta(st.st_mode, st.st_uid, rel, owner, me)?;
    Ok(fd)
}

/// Read one file once, relative to the descriptor of its directory: `O_NOFOLLOW`, regular file,
/// owner, mode and size checked on the open descriptor, read with `take(cap + 1)`.
fn read_one(
    dir: &OwnedFd,
    name: &str,
    rel: &str,
    cap: u64,
    owner: OwnerPolicy,
    me: u32,
    read: bool,
) -> Result<Vec<u8>, LayoutError> {
    let fd = rustix::fs::openat(
        dir,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|e| match e {
        Errno::LOOP => refuse(RefuseCode::Symlink, rel),
        _ => refuse(RefuseCode::Unreadable, rel),
    })?;
    let st = rustix::fs::fstat(&fd).map_err(|_| refuse(RefuseCode::Unreadable, rel))?;
    let ft = file_type_of(&st);
    if ft != FileType::RegularFile {
        return Err(type_error(ft, rel));
    }
    check_meta(st.st_mode, st.st_uid, rel, owner, me)?;
    let size = u64::try_from(st.st_size).unwrap_or(u64::MAX);
    if size > cap {
        return Err(refuse(RefuseCode::TooLarge, rel));
    }
    if !read {
        return Ok(Vec::new());
    }
    let mut buf = Vec::with_capacity(usize::try_from(size).unwrap_or(0));
    fs::File::from(fd)
        .take(cap + 1)
        .read_to_end(&mut buf)
        .map_err(|_| refuse(RefuseCode::Unreadable, rel))?;
    if buf.len() as u64 > cap {
        return Err(refuse(RefuseCode::TooLarge, rel));
    }
    Ok(buf)
}

/// List the entries of an open directory: `(name, type)`, `.` and `..` skipped. An entry whose
/// type the filesystem does not report is classified with `fstatat(AT_SYMLINK_NOFOLLOW)`.
fn list(dir: &OwnedFd, rel: &str) -> Result<Vec<(String, FileType)>, LayoutError> {
    let rd = Dir::read_from(dir).map_err(|_| refuse(RefuseCode::Unreadable, rel))?;
    let mut out: Vec<(String, FileType)> = Vec::new();
    for e in rd {
        let e = e.map_err(|_| refuse(RefuseCode::Unreadable, rel))?;
        let raw = e.file_name().to_bytes();
        if raw == b"." || raw == b".." {
            continue;
        }
        let Ok(name) = std::str::from_utf8(raw) else {
            return Err(refuse(RefuseCode::ExtraEntry, "<non-utf8 name>"));
        };
        let mut ft = e.file_type();
        if ft == FileType::Unknown {
            ft = rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)
                .map(|s| file_type_of(&s))
                .map_err(|_| refuse(RefuseCode::Unreadable, rel))?;
        }
        out.push((name.to_owned(), ft));
        if out.len() > MAX_PACKAGE_FILES {
            return Err(refuse(RefuseCode::TooManyFiles, rel));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

/// Read the whole package at `dir` under the closed layout: every file once, into memory.
///
/// The walk is anchored to descriptors: the package directory is opened once with
/// `O_DIRECTORY | O_NOFOLLOW`, `i18n/` and every file are opened relative to their parent's
/// descriptor, and type, owner and mode are checked on the opened descriptor. No path is opened
/// twice, so swapping a directory for a symlink between the check and the read changes nothing.
///
/// Refuses (with a [`RefuseCode`]) any entry outside the layout, any symlink, special file or
/// nested directory, any file over its cap, any group- or world-writable directory or file and
/// any owner the policy does not allow. `manifest.toml` and `plugin.wasm` must be present.
pub fn read_package(dir: &Path, owner: OwnerPolicy) -> Result<PackageFiles, LayoutError> {
    read_package_with(dir, owner, Content::Full)
}

/// How much of a package [`read_package_with`] reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Content {
    /// Every file (the digest is meaningful).
    Full,
    /// Every file except the component: its type, owner, mode and size are checked on the
    /// descriptor but its bytes are not read, so no digest can be computed from the result.
    /// A startup scan of many packages costs the manifests and catalogs only (ADR-0031 LS-2).
    SkipComponent,
}

/// [`read_package`] with a choice of how much to read.
pub fn read_package_with(
    dir: &Path,
    owner: OwnerPolicy,
    content: Content,
) -> Result<PackageFiles, LayoutError> {
    let me = current_uid().map_err(|_| refuse(RefuseCode::Unreadable, "."))?;
    let root_name = dir
        .to_str()
        .ok_or_else(|| refuse(RefuseCode::Unreadable, "."))?;
    let root = open_dir(None, root_name, ".", owner, me)?;
    let mut files = PackageFiles::new();
    let mut total: u64 = 0;
    let mut count = 0usize;
    let mut take = |files: &mut PackageFiles,
                    d: &OwnedFd,
                    name: &str,
                    rel: String,
                    ft: FileType|
     -> Result<(), LayoutError> {
        if ft != FileType::RegularFile {
            return Err(type_error(ft, &rel));
        }
        let Some(cap) = cap_of(&rel) else {
            return Err(refuse(RefuseCode::ExtraEntry, &rel));
        };
        count += 1;
        if count > MAX_PACKAGE_FILES {
            return Err(refuse(RefuseCode::TooManyFiles, "."));
        }
        let read = !(content == Content::SkipComponent && rel == COMPONENT_PATH);
        let bytes = read_one(d, name, &rel, cap, owner, me, read)?;
        total += bytes.len() as u64;
        if total > MAX_PACKAGE_BYTES {
            return Err(refuse(RefuseCode::TooLarge, "."));
        }
        files.insert(rel, bytes);
        Ok(())
    };
    for (name, ft) in list(&root, ".")? {
        if ft == FileType::Directory {
            if name != "i18n" {
                return Err(refuse(RefuseCode::NestedDir, &name));
            }
            let sub = open_dir(Some(&root), &name, "i18n", owner, me)?;
            for (n, t) in list(&sub, "i18n")? {
                take(&mut files, &sub, &n, format!("i18n/{n}"), t)?;
            }
        } else {
            take(&mut files, &root, &name, name.clone(), ft)?;
        }
    }
    // The component presence depends on the manifest world (`data` has none) and is checked by
    // the package validator after the manifest is parsed (ADR-0031 PK layout, r2).
    if !files.contains_key(MANIFEST_PATH) {
        return Err(refuse(RefuseCode::Missing, MANIFEST_PATH));
    }
    Ok(files)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    /// The test umask may be 002 or 007: set every mode explicitly.
    pub(crate) fn put(root: &Path, rel: &str, bytes: &[u8]) {
        let p = root.join(rel);
        if let Some(d) = p.parent() {
            std::os::unix::fs::DirBuilderExt::mode(fs::DirBuilder::new().recursive(true), 0o755)
                .create(d)
                .expect("mkdir");
        }
        fs::write(&p, bytes).expect("write");
        fs::set_permissions(&p, fs::Permissions::from_mode(0o644)).expect("chmod");
    }

    pub(crate) fn tmp() -> tempfile::TempDir {
        let d = tempfile::tempdir().expect("tmp");
        fs::set_permissions(d.path(), fs::Permissions::from_mode(0o755)).expect("chmod");
        d
    }

    fn base() -> tempfile::TempDir {
        let d = tmp();
        put(d.path(), "manifest.toml", b"m");
        put(d.path(), "plugin.wasm", b"\0asm");
        put(d.path(), "i18n/en.msg", b"k = v\n");
        d
    }

    fn code(d: &tempfile::TempDir) -> RefuseCode {
        read_package(d.path(), OwnerPolicy::CurrentUser)
            .expect_err("refused")
            .code
    }

    fn sample() -> PackageFiles {
        let mut f = PackageFiles::new();
        f.insert("manifest.toml".into(), b"m".to_vec());
        f.insert("plugin.wasm".into(), b"\0asm".to_vec());
        f.insert("i18n/en.msg".into(), b"k = v\n".to_vec());
        f
    }

    /// Golden vector (G-1), computed independently with a throwaway script over the stated
    /// definition; any change of the format changes it.
    #[test]
    fn digest_golden_vectors() {
        assert_eq!(
            package_digest(&sample()).to_hex(),
            "e2ca5bdd1ec44e919b0852292e13f35203485eebf381701d9e681a1a6be207f7"
        );
        assert_eq!(
            package_digest(&PackageFiles::new()).to_hex(),
            "3f7eeb7655836958f56adb2ca89a3e9c5624ed939577a1e8a2322ff00a722ad9"
        );
    }

    #[test]
    fn digest_ignores_mtime_mode_and_directory_order() {
        let d = base();
        let a = read_package(d.path(), OwnerPolicy::CurrentUser).expect("a");
        // Touch every file with another mode and mtime, and add the files in another order.
        for p in ["manifest.toml", "plugin.wasm", "i18n/en.msg"] {
            let f = d.path().join(p);
            fs::set_permissions(&f, fs::Permissions::from_mode(0o600)).expect("chmod");
            let t = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
            fs::File::options()
                .write(true)
                .open(&f)
                .expect("open")
                .set_modified(t)
                .expect("mtime");
        }
        let b = read_package(d.path(), OwnerPolicy::CurrentUser).expect("b");
        assert_eq!(package_digest(&a), package_digest(&b));
        let e = tmp();
        put(e.path(), "i18n/en.msg", b"k = v\n");
        put(e.path(), "plugin.wasm", b"\0asm");
        put(e.path(), "manifest.toml", b"m");
        let c = read_package(e.path(), OwnerPolicy::CurrentUser).expect("c");
        assert_eq!(package_digest(&a), package_digest(&c));
    }

    #[test]
    fn every_single_byte_change_in_any_file_changes_the_digest() {
        let base = sample();
        let d0 = package_digest(&base);
        for (path, bytes) in &base {
            for i in 0..bytes.len() {
                for bit in 0..8 {
                    let mut f = base.clone();
                    if let Some(b) = f.get_mut(path) {
                        b[i] ^= 1 << bit;
                    }
                    assert_ne!(package_digest(&f), d0, "{path} byte {i} bit {bit}");
                }
            }
            // A truncation and an extension, and a rename, change it too.
            let mut f = base.clone();
            f.get_mut(path).expect("p").push(0);
            assert_ne!(package_digest(&f), d0);
            let mut f = base.clone();
            f.get_mut(path).expect("p").pop();
            assert_ne!(package_digest(&f), d0);
            let mut f = base.clone();
            let v = f.remove(path).expect("p");
            f.insert(format!("{path}x"), v);
            assert_ne!(package_digest(&f), d0);
        }
        // Content moved between files (same total bytes) changes it as well.
        let mut f = base.clone();
        f.insert("manifest.toml".into(), b"".to_vec());
        f.insert("plugin.wasm".into(), b"m\0asm".to_vec());
        assert_ne!(package_digest(&f), d0);
        // An added file (README) changes it.
        let mut f = base;
        f.insert("README".into(), Vec::new());
        assert_ne!(package_digest(&f), d0);
    }

    #[test]
    fn a_good_layout_reads_once_into_memory() {
        let d = base();
        put(d.path(), "LICENSE-MIT", b"x");
        put(d.path(), "README.md", b"y");
        put(d.path(), "i18n/ru.msg", b"k = v\n");
        let f = read_package(d.path(), OwnerPolicy::CurrentUser).expect("ok");
        assert_eq!(f.len(), 6);
        assert_eq!(f["plugin.wasm"], b"\0asm");
    }

    #[test]
    fn layout_refusals_carry_their_code() {
        let d = base();
        put(d.path(), "extra.txt", b"x");
        assert_eq!(code(&d), RefuseCode::ExtraEntry);

        let d = base();
        put(d.path(), "i18n/de.msg", b"x");
        assert_eq!(code(&d), RefuseCode::ExtraEntry);

        let d = base();
        put(d.path(), "src/lib.rs", b"x");
        assert_eq!(code(&d), RefuseCode::NestedDir);

        let d = base();
        put(d.path(), "i18n/sub/en.msg", b"x");
        assert_eq!(code(&d), RefuseCode::NestedDir);

        let d = base();
        fs::remove_file(d.path().join("plugin.wasm")).expect("rm");
        symlink(d.path().join("manifest.toml"), d.path().join("plugin.wasm")).expect("ln");
        assert_eq!(code(&d), RefuseCode::Symlink);

        let d = base();
        let other = tmp();
        symlink(other.path(), d.path().join("i18n2")).expect("ln");
        assert_eq!(code(&d), RefuseCode::Symlink);

        let d = base();
        fs::remove_dir_all(d.path().join("i18n")).expect("rm");
        symlink(other.path(), d.path().join("i18n")).expect("ln");
        assert_eq!(code(&d), RefuseCode::Symlink);

        let d = base();
        fs::remove_file(d.path().join("plugin.wasm")).expect("rm");
        let st = std::process::Command::new("mkfifo")
            .arg(d.path().join("plugin.wasm"))
            .status()
            .expect("mkfifo");
        assert!(st.success());
        assert_eq!(code(&d), RefuseCode::SpecialFile);

        let d = base();
        put(
            d.path(),
            "i18n/en.msg",
            &vec![b'a'; usize::try_from(MAX_CATALOG_BYTES + 1).unwrap()],
        );
        assert_eq!(code(&d), RefuseCode::TooLarge);

        let d = base();
        fs::set_permissions(
            d.path().join("manifest.toml"),
            fs::Permissions::from_mode(0o664),
        )
        .expect("chmod");
        assert_eq!(code(&d), RefuseCode::Writable);

        let d = base();
        fs::set_permissions(d.path().join("i18n"), fs::Permissions::from_mode(0o777))
            .expect("chmod");
        assert_eq!(code(&d), RefuseCode::Writable);

        let d = base();
        fs::set_permissions(d.path(), fs::Permissions::from_mode(0o770)).expect("chmod");
        assert_eq!(code(&d), RefuseCode::Writable);

        // Wrong owner: the files are ours, the policy demands root.
        let d = base();
        let e = read_package(d.path(), OwnerPolicy::Root).expect_err("owner");
        assert_eq!(e.code, RefuseCode::WrongOwner);

        let d = base();
        fs::remove_file(d.path().join("manifest.toml")).expect("rm");
        assert_eq!(code(&d), RefuseCode::Missing);

        let d = base();
        for i in 0..MAX_PACKAGE_FILES {
            put(d.path(), &format!("README{i}"), b"x");
        }
        assert_eq!(code(&d), RefuseCode::TooManyFiles);

        let d = tmp();
        let link = d.path().join("pkg");
        symlink(base().path(), &link).expect("ln");
        assert_eq!(
            read_package(&link, OwnerPolicy::CurrentUser)
                .expect_err("dir symlink")
                .code,
            RefuseCode::Symlink
        );
    }

    /// A deterministic mutation fuzz of the layout: random entries of random kinds never panic
    /// and a refused package never yields files (the cargo-fuzz job of G-2 is the nightly one).
    #[test]
    fn layout_fuzz_never_panics() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..200 {
            let d = base();
            for _ in 0..(next() % 4) {
                let n = format!(
                    "{}{}",
                    ["README", "x", "i18n/en.msg", "i18n/q/z", "LICENSE"][(next() % 5) as usize],
                    next() % 3
                );
                let p = d.path().join(&n);
                match next() % 4 {
                    0 => {
                        let _ = fs::create_dir_all(p.parent().unwrap_or(d.path()));
                        let _ = fs::write(&p, vec![7u8; (next() % 3000) as usize]);
                    }
                    1 => {
                        let _ = fs::create_dir_all(&p);
                    }
                    2 => {
                        if let Some(par) = p.parent() {
                            let _ = fs::create_dir_all(par);
                        }
                        let _ = symlink("/nonexistent", &p);
                    }
                    _ => {
                        let _ = fs::set_permissions(
                            d.path().join("manifest.toml"),
                            fs::Permissions::from_mode(0o600 | (next() % 0o100) as u32),
                        );
                    }
                }
            }
            let _ = read_package(d.path(), OwnerPolicy::CurrentUser);
        }
    }
}
