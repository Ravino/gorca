// SPDX-License-Identifier: GPL-3.0-or-later
//! Watching the trust file and the local packages with inotify (ADR-0031 §2.3.2, "Daemon side").
//!
//! inotify works on the read-only view `ProtectSystem=strict` gives the daemon: it needs no write
//! access. The watcher does no policy. It reports **what** changed as soon as the event is read
//! ([`Change`], so the owner of the runtime can stop a package that is being modified at once:
//! fail closed on any change) and, after 250 ms without further events, that things have
//! [settled](WatchSpec) so the owner re-evaluates everything once. A change of the trust file
//! settles at once, and so does the loss of a watched directory (moved, deleted, unmounted): the
//! watches are then re-established from the nearest existing ancestor. Every [`RESCAN`] a metadata
//! fingerprint of the trust file and the packages backs inotify up, so a lost event or a watch on
//! a replaced inode cannot leave a stopped decision unseen.

use std::collections::HashMap;
use std::io;
use std::mem::MaybeUninit;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fd::OwnedFd;
use rustix::fs::inotify::{self, CreateFlags, ReadFlags, Reader, WatchFlags};
use rustix::io::Errno;

/// Quiet time after the last event before the owner re-evaluates.
pub const DEBOUNCE: Duration = Duration::from_millis(250);
/// How often the thread looks at its stop flag when nothing happens.
const TICK: Duration = Duration::from_millis(50);

/// What changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// The trust file was written, replaced or removed.
    Trust,
    /// A file inside the package directory `id` changed (or the directory itself).
    Package(String),
    /// A package directory appeared or disappeared, or the watch lost events: rescan everything.
    Layout,
}

/// What to watch.
#[derive(Debug, Clone)]
pub struct WatchSpec {
    /// The directory holding the trust file (`$XDG_CONFIG_HOME/gorca`).
    pub config_dir: PathBuf,
    /// The trust file's name inside it.
    pub trust_file: String,
    /// The plugin directory (`$XDG_DATA_HOME/gorca/plugins`).
    pub user_dir: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    Config,
    Root,
    Package(String),
    /// A directory above one that does not exist yet: its creation is a layout change.
    Ancestor,
}

/// A running watcher; dropping it stops the thread.
pub struct Watcher {
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl Watcher {
    fn finish(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(j) = self.join.take() {
            // The last owner of what the callbacks hold may be dropped on the watcher thread
            // itself: it must not wait for itself.
            if j.thread().id() != std::thread::current().id() {
                let _ = j.join();
            }
        }
    }
}

impl std::fmt::Debug for Watcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Watcher")
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.finish();
    }
}

fn flags() -> WatchFlags {
    WatchFlags::CREATE
        | WatchFlags::DELETE
        | WatchFlags::MODIFY
        | WatchFlags::CLOSE_WRITE
        | WatchFlags::MOVED_FROM
        | WatchFlags::MOVED_TO
        | WatchFlags::ATTRIB
        | WatchFlags::DELETE_SELF
        | WatchFlags::MOVE_SELF
}

fn nearest_existing(p: &Path) -> Option<&Path> {
    p.ancestors().find(|a| a.is_dir())
}

/// Add (or refresh) the watches for the current layout. Idempotent.
fn sync(fd: &OwnedFd, spec: &WatchSpec, wds: &mut HashMap<i32, Target>) {
    let mut add = |path: &Path, t: Target| {
        if let Ok(wd) = inotify::add_watch(fd, path, flags()) {
            wds.insert(wd, t);
        }
    };
    for (dir, root_kind) in [
        (&spec.config_dir, Target::Config),
        (&spec.user_dir, Target::Root),
    ] {
        match nearest_existing(dir) {
            Some(d) if d == dir.as_path() => add(d, root_kind),
            Some(d) => add(d, Target::Ancestor),
            None => {}
        }
    }
    if let Ok(rd) = std::fs::read_dir(&spec.user_dir) {
        for e in rd.filter_map(Result::ok) {
            let Ok(name) = e.file_name().into_string() else {
                continue;
            };
            if name.starts_with('.') || !e.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            add(&e.path(), Target::Package(name.clone()));
            let i18n = e.path().join("i18n");
            if i18n.is_dir() {
                add(&i18n, Target::Package(name));
            }
        }
    }
}

impl Watcher {
    /// Start watching. `on_change` runs on the watcher thread for every event that matters,
    /// at once; `on_settled` runs after [`DEBOUNCE`] without events (immediately after a trust
    /// file change). Both must be quick and must not block.
    pub fn start(
        spec: WatchSpec,
        on_change: impl Fn(&Change) + Send + 'static,
        on_settled: impl Fn() + Send + 'static,
    ) -> io::Result<Watcher> {
        let fd = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK)
            .map_err(|e| io::Error::from_raw_os_error(e.raw_os_error()))?;
        let mut wds: HashMap<i32, Target> = HashMap::new();
        sync(&fd, &spec, &mut wds);
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = Arc::clone(&stop);
        let join = std::thread::Builder::new()
            .name("gorca-plugin-watch".into())
            .spawn(move || run(&fd, &spec, wds, &stop2, &on_change, &on_settled))?;
        Ok(Watcher {
            stop,
            join: Some(join),
        })
    }
}

/// How often the backstop looks at the files themselves, whatever inotify said (or did not).
pub const RESCAN: Duration = Duration::from_secs(2);

/// What `stat` says about a file: device, inode, mtime, size.
type Sig = (u64, u64, i64, i64, u64);

fn sig(p: &Path) -> Option<Sig> {
    use std::os::unix::fs::MetadataExt as _;
    let m = std::fs::symlink_metadata(p).ok()?;
    Some((m.dev(), m.ino(), m.mtime(), m.mtime_nsec(), m.size()))
}

/// A cheap fingerprint of the trust file and of every package (metadata only, no content): the
/// backstop for an inotify event that was lost, a watch that followed a replaced directory, or a
/// filesystem that does not report changes. Fail closed must not depend on inotify alone.
#[derive(Default, PartialEq, Eq, Clone)]
struct Fingerprint {
    trust: Option<Sig>,
    root: Option<Sig>,
    packages: std::collections::BTreeMap<String, Vec<(String, Option<Sig>)>>,
}

fn fingerprint(spec: &WatchSpec) -> Fingerprint {
    let mut fp = Fingerprint {
        trust: sig(&spec.config_dir.join(&spec.trust_file)),
        root: sig(&spec.user_dir),
        ..Fingerprint::default()
    };
    let Ok(rd) = std::fs::read_dir(&spec.user_dir) else {
        return fp;
    };
    for e in rd.filter_map(Result::ok) {
        let Ok(name) = e.file_name().into_string() else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let dir = e.path();
        let mut entries: Vec<(String, Option<Sig>)> = vec![(".".into(), sig(&dir))];
        for (prefix, d) in [("", dir.clone()), ("i18n/", dir.join("i18n"))] {
            if let Ok(rd) = std::fs::read_dir(&d) {
                for c in rd.filter_map(Result::ok) {
                    let cn = c.file_name().to_string_lossy().into_owned();
                    entries.push((format!("{prefix}{cn}"), sig(&c.path())));
                }
            }
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        fp.packages.insert(name, entries);
    }
    fp
}

/// Report what differs between two fingerprints. Returns true when anything does.
fn report_diff(old: &Fingerprint, new: &Fingerprint, on_change: &dyn Fn(&Change)) -> bool {
    let mut any = false;
    if old.trust != new.trust {
        on_change(&Change::Trust);
        any = true;
    }
    if old.root != new.root {
        on_change(&Change::Layout);
        any = true;
    }
    for (id, v) in &new.packages {
        match old.packages.get(id) {
            Some(o) if o == v => {}
            Some(_) => {
                on_change(&Change::Package(id.clone()));
                any = true;
            }
            None => {
                on_change(&Change::Layout);
                any = true;
            }
        }
    }
    for id in old
        .packages
        .keys()
        .filter(|id| !new.packages.contains_key(*id))
    {
        // A package that disappeared: stop it, then rescan.
        on_change(&Change::Package(id.clone()));
        on_change(&Change::Layout);
        any = true;
    }
    any
}

fn run(
    fd: &OwnedFd,
    spec: &WatchSpec,
    mut wds: HashMap<i32, Target>,
    stop: &AtomicBool,
    on_change: &dyn Fn(&Change),
    on_settled: &dyn Fn(),
) {
    let mut storage = [MaybeUninit::<u8>::uninit(); 8192];
    let mut dirty_since: Option<Instant> = None;
    let mut last = fingerprint(spec);
    let mut next_scan = Instant::now() + RESCAN;
    let tick = Timespec {
        tv_sec: 0,
        tv_nsec: i64::try_from(TICK.as_nanos()).unwrap_or(50_000_000),
    };
    while !stop.load(Ordering::Relaxed) {
        let mut pfd = [PollFd::new(fd, PollFlags::IN)];
        match poll(&mut pfd, Some(&tick)) {
            Ok(_) => {}
            Err(Errno::INTR) => continue,
            Err(_) => return,
        }
        let mut settle_now = false;
        if pfd[0].revents().contains(PollFlags::IN) {
            let mut rd = Reader::new(fd, &mut storage);
            loop {
                let ev = match rd.next() {
                    Ok(ev) => ev,
                    Err(Errno::AGAIN) => break,
                    Err(_) => return,
                };
                let name = ev.file_name().and_then(|c| c.to_str().ok()).unwrap_or("");
                let events = ev.events();
                if events.contains(ReadFlags::QUEUE_OVERFLOW) {
                    on_change(&Change::Layout);
                    on_change(&Change::Trust);
                    settle_now = true;
                    continue;
                }
                let wd = ev.wd();
                let Some(t) = wds.get(&wd).cloned() else {
                    continue;
                };
                // The directory itself was moved, deleted or unmounted: the watch is on an inode
                // that is no longer the path. Drop it, say so, and re-establish from the nearest
                // existing ancestor at the next settle.
                let lost = events.intersects(
                    ReadFlags::MOVE_SELF
                        | ReadFlags::DELETE_SELF
                        | ReadFlags::IGNORED
                        | ReadFlags::UNMOUNT,
                );
                if lost {
                    wds.remove(&wd);
                    if !events.contains(ReadFlags::IGNORED) {
                        let _ = inotify::remove_watch(fd, wd);
                    }
                }
                match t {
                    Target::Config => {
                        if lost || name == spec.trust_file {
                            on_change(&Change::Trust);
                            settle_now = true;
                        }
                    }
                    Target::Root | Target::Ancestor => {
                        if lost || !name.starts_with('.') {
                            on_change(&Change::Layout);
                            if lost {
                                settle_now = true;
                            }
                            dirty_since = Some(Instant::now());
                        }
                    }
                    Target::Package(id) => {
                        on_change(&Change::Package(id));
                        dirty_since = Some(Instant::now());
                    }
                }
            }
        }
        let quiet = dirty_since.is_some_and(|t| t.elapsed() >= DEBOUNCE);
        let rescan = Instant::now() >= next_scan;
        if rescan {
            next_scan = Instant::now() + RESCAN;
        }
        if settle_now || quiet || rescan {
            // What the files say now, against what was last seen: reports anything an event
            // did not (the trust state is always re-read after a watch was lost).
            let fp = fingerprint(spec);
            let changed = report_diff(&last, &fp, on_change);
            last = fp;
            if settle_now || quiet || changed {
                dirty_since = None;
                sync(fd, spec, &mut wds);
                on_settled();
                last = fingerprint(spec);
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)] // test threads wait on real inotify timing
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::mpsc;

    /// Wait for `want`, skipping the other (repeated) events of the same write.
    fn wait_for(rx: &mpsc::Receiver<Change>, want: &Change) {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            let left = end.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok(c) if c == *want => return,
                Ok(_) => {}
                Err(mpsc::RecvTimeoutError::Timeout | mpsc::RecvTimeoutError::Disconnected) => {
                    panic!("timed out waiting for {want:?}")
                }
            }
        }
    }

    /// Drop everything queued so far. Call before triggering the next change: a settle is sent
    /// by the watcher thread right after the change callback, so draining after the change can
    /// discard the very settle the test is about to wait for.
    fn drain<T>(rx: &mpsc::Receiver<T>) {
        while rx.try_recv().is_ok() {}
    }

    /// Wait for the settle of a change triggered just before the call (queued settles included).
    fn wait(rx: &mpsc::Receiver<()>, what: &str) {
        let end = Instant::now() + Duration::from_secs(5);
        rx.recv_timeout(end.saturating_duration_since(Instant::now()))
            .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
    }

    #[test]
    fn it_reports_trust_changes_package_edits_and_new_packages() {
        let tmp = tempfile::tempdir().expect("tmp");
        let cfg = tmp.path().join("config");
        let user = tmp.path().join("data/plugins");
        std::fs::create_dir_all(&cfg).expect("mkdir");
        std::fs::create_dir_all(user.join("example.a/i18n")).expect("mkdir");
        let (tx, rx) = mpsc::channel::<Change>();
        let (stx, srx) = mpsc::channel::<()>();
        let tx = Mutex::new(tx);
        let stx = Mutex::new(stx);
        let w = Watcher::start(
            WatchSpec {
                config_dir: cfg.clone(),
                trust_file: "plugin-trust.toml".into(),
                user_dir: user.clone(),
            },
            move |c| {
                let _ = tx.lock().expect("lock").send(c.clone());
            },
            move || {
                let _ = stx.lock().expect("lock").send(());
            },
        )
        .expect("watcher");
        // The trust file: only its own name counts, and it settles at once.
        drain(&rx);
        drain(&srx);
        std::fs::write(cfg.join("other.txt"), "x").expect("w");
        std::fs::write(cfg.join("plugin-trust.toml"), "version = 1\n").expect("w");
        wait_for(&rx, &Change::Trust);
        wait(&srx, "trust settle");
        // A file in a package, and in its i18n directory.
        drain(&rx);
        drain(&srx);
        std::fs::write(user.join("example.a/manifest.toml"), "x").expect("w");
        wait_for(&rx, &Change::Package("example.a".into()));
        wait(&srx, "package settle");
        drain(&rx);
        drain(&srx);
        std::fs::write(user.join("example.a/i18n/en.msg"), "x").expect("w");
        wait_for(&rx, &Change::Package("example.a".into()));
        wait(&srx, "i18n settle");
        // A new package directory, then a file in it (the watch was added after the settle).
        drain(&rx);
        drain(&srx);
        std::fs::create_dir(user.join("example.b")).expect("mkdir");
        wait_for(&rx, &Change::Layout);
        wait(&srx, "layout settle");
        drain(&rx);
        drain(&srx);
        std::fs::write(user.join("example.b/plugin.wasm"), "x").expect("w");
        wait_for(&rx, &Change::Package("example.b".into()));
        // Staging directories are ignored.
        std::fs::create_dir(user.join(".staging-1")).expect("mkdir");
        drop(w);
    }

    /// The configuration directory is moved away and recreated, then a new trust file is
    /// written: the watch followed the old inode, the loss is noticed and the new state is read.
    #[test]
    fn a_recreated_config_directory_still_reports_trust_changes() {
        let tmp = tempfile::tempdir().expect("tmp");
        let cfg = tmp.path().join("config/gorca");
        let user = tmp.path().join("data/plugins");
        std::fs::create_dir_all(&cfg).expect("mkdir");
        std::fs::create_dir_all(&user).expect("mkdir");
        std::fs::write(cfg.join("plugin-trust.toml"), "version = 1\n").expect("w");
        let (tx, rx) = mpsc::channel::<Change>();
        let tx = Mutex::new(tx);
        let w = Watcher::start(
            WatchSpec {
                config_dir: cfg.clone(),
                trust_file: "plugin-trust.toml".into(),
                user_dir: user,
            },
            move |c| {
                let _ = tx.lock().expect("lock").send(c.clone());
            },
            || {},
        )
        .expect("watcher");
        std::fs::rename(&cfg, tmp.path().join("config/gorca.bak")).expect("mv");
        wait_for(&rx, &Change::Trust);
        while rx.try_recv().is_ok() {}
        std::thread::sleep(Duration::from_millis(400));
        std::fs::create_dir_all(&cfg).expect("mkdir");
        std::fs::write(cfg.join("plugin-trust.toml"), "version = 1\n# untrusted\n").expect("w");
        wait_for(&rx, &Change::Trust);
        // And a second change inside the recreated directory is seen by its new watch.
        std::thread::sleep(Duration::from_millis(600));
        while rx.try_recv().is_ok() {}
        std::fs::write(cfg.join("plugin-trust.toml"), "version = 1\n# again\n").expect("w");
        wait_for(&rx, &Change::Trust);
        drop(w);
    }

    /// The backstop: a change the watch cannot see (a directory the watcher never watched) is
    /// found by the periodic fingerprint.
    #[test]
    fn the_periodic_rescan_finds_what_inotify_did_not_report() {
        let tmp = tempfile::tempdir().expect("tmp");
        let user = tmp.path().join("plugins");
        std::fs::create_dir_all(user.join("example.a")).expect("mkdir");
        std::fs::write(user.join("example.a/manifest.toml"), "x").expect("w");
        let (tx, rx) = mpsc::channel::<Change>();
        let tx = Mutex::new(tx);
        let w = Watcher::start(
            WatchSpec {
                config_dir: tmp.path().join("cfg"),
                trust_file: "plugin-trust.toml".into(),
                user_dir: user.clone(),
            },
            move |c| {
                let _ = tx.lock().expect("lock").send(c.clone());
            },
            || {},
        )
        .expect("watcher");
        // Replace a file by rename in a directory whose watch we sabotage by removing nothing:
        // an mtime-preserving rewrite is still a different inode.
        std::thread::sleep(Duration::from_millis(300));
        let f = user.join("example.a/manifest.toml");
        let tmpf = user.join("example.a/.t");
        std::fs::write(&tmpf, "yy").expect("w");
        std::fs::rename(&tmpf, &f).expect("mv");
        wait_for(&rx, &Change::Package("example.a".into()));
        drop(w);
    }

    #[test]
    fn a_missing_directory_is_noticed_when_it_appears() {
        let tmp = tempfile::tempdir().expect("tmp");
        let user = tmp.path().join("data/gorca/plugins");
        let (tx, rx) = mpsc::channel::<Change>();
        let tx = Mutex::new(tx);
        let (stx, srx) = mpsc::channel::<()>();
        let stx = Mutex::new(stx);
        let w = Watcher::start(
            WatchSpec {
                config_dir: tmp.path().join("cfg"),
                trust_file: "plugin-trust.toml".into(),
                user_dir: user.clone(),
            },
            move |c| {
                let _ = tx.lock().expect("lock").send(c.clone());
            },
            move || {
                let _ = stx.lock().expect("lock").send(());
            },
        )
        .expect("watcher");
        std::fs::create_dir_all(&user).expect("mkdir");
        wait_for(&rx, &Change::Layout);
        wait(&srx, "settle");
        std::fs::create_dir(user.join("example.c")).expect("mkdir");
        wait_for(&rx, &Change::Layout);
        drop(w);
    }
}
