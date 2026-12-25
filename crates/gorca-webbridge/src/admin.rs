// SPDX-License-Identifier: GPL-3.0-or-later
//! Explicit native-messaging manifest installer (ADR-0040 §2.9, W-2).
//!
//! Manifests are written only by `gorca webbridge install` and removed by `uninstall`; never by
//! package post-install and never automatically. Paths follow the prototype installer:
//! Firefox `<home>/.mozilla/native-messaging-hosts/`, Chromium/Chrome
//! `<user-data-dir>/NativeMessagingHosts/`.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::protocol::{CHROMIUM_EXT_ID, FIREFOX_EXT_ID, HOST_NAME};

/// Default installed native-host executable path (ADR-0012 FHS, ADR-0040 §2.9).
pub const DEFAULT_HOST_PATH: &str = "/usr/libexec/gorca/gorca-webbridge";

#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum Browser {
    Firefox,
    Chromium,
    Chrome,
}

impl Browser {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Browser::Firefox => "firefox",
            Browser::Chromium => "chromium",
            Browser::Chrome => "chrome",
        }
    }

    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "firefox" => Some(Browser::Firefox),
            "chromium" => Some(Browser::Chromium),
            "chrome" => Some(Browser::Chrome),
            _ => None,
        }
    }
}

/// Parse a comma-separated browser list (`firefox,chromium`); empty means both default browsers.
pub fn parse_browsers(list: &str) -> Result<Vec<Browser>, String> {
    let mut out = Vec::new();
    for part in list.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let b = Browser::parse(part).ok_or_else(|| format!("unknown browser: {part}"))?;
        if !out.contains(&b) {
            out.push(b);
        }
    }
    if out.is_empty() {
        return Err("no browser named".to_owned());
    }
    Ok(out)
}

/// Where the user-level manifests go and which executable they point at.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstallEnv {
    pub home: PathBuf,
    pub chromium_user_data_dir: Option<PathBuf>,
    pub google_chrome_user_data_dir: Option<PathBuf>,
    pub host_path: PathBuf,
    pub chromium_extension_id: String,
}

impl InstallEnv {
    #[must_use]
    pub fn new(home: PathBuf, host_path: PathBuf) -> Self {
        Self {
            home,
            chromium_user_data_dir: None,
            google_chrome_user_data_dir: None,
            host_path,
            chromium_extension_id: CHROMIUM_EXT_ID.to_owned(),
        }
    }
}

/// Manifest path of one browser.
#[must_use]
pub fn manifest_path(env: &InstallEnv, browser: Browser) -> PathBuf {
    match browser {
        Browser::Firefox => env
            .home
            .join(".mozilla")
            .join("native-messaging-hosts")
            .join(format!("{HOST_NAME}.json")),
        Browser::Chromium => env
            .chromium_user_data_dir
            .clone()
            .unwrap_or_else(|| env.home.join(".config").join("chromium"))
            .join("NativeMessagingHosts")
            .join(format!("{HOST_NAME}.json")),
        Browser::Chrome => env
            .google_chrome_user_data_dir
            .clone()
            .unwrap_or_else(|| env.home.join(".config").join("google-chrome"))
            .join("NativeMessagingHosts")
            .join(format!("{HOST_NAME}.json")),
    }
}

/// Manifest object for one browser.
#[must_use]
pub fn manifest_json(env: &InstallEnv, browser: Browser) -> Value {
    let host = env.host_path.to_string_lossy();
    match browser {
        Browser::Firefox => json!({
            "name": HOST_NAME,
            "description": "gorca Web Bridge native host (activation intents only)",
            "path": host,
            "type": "stdio",
            "allowed_extensions": [FIREFOX_EXT_ID],
        }),
        Browser::Chromium | Browser::Chrome => json!({
            "name": HOST_NAME,
            "description": "gorca Web Bridge native host (activation intents only)",
            "path": host,
            "type": "stdio",
            "allowed_origins": [format!("chrome-extension://{}/", env.chromium_extension_id)],
        }),
    }
}

fn write_json(path: &Path, value: &Value) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
        let _ =
            std::fs::set_permissions(parent, std::os::unix::fs::PermissionsExt::from_mode(0o700));
    }
    let mut bytes =
        serde_json::to_vec_pretty(value).map_err(|e| std::io::Error::other(e.to_string()))?;
    bytes.push(b'\n');
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::set_permissions(&tmp, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    std::fs::rename(tmp, path)
}

/// One install result line.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BrowserResult {
    pub browser: Browser,
    pub path: PathBuf,
    pub changed: bool,
    pub detail: Option<String>,
}

/// Explicitly write the user-level native-messaging manifests. Refuses a missing or
/// non-executable host, and never touches a browser profile beyond the manifest file.
pub fn install(env: &InstallEnv, browsers: &[Browser]) -> Result<Vec<BrowserResult>, String> {
    let meta = std::fs::metadata(&env.host_path).map_err(|_| {
        format!(
            "host is not an executable file: {}",
            env.host_path.display()
        )
    })?;
    if !meta.is_file() || meta.permissions().mode() & 0o111 == 0 {
        return Err(format!(
            "host is not an executable file: {}",
            env.host_path.display()
        ));
    }
    let mut out = Vec::new();
    for &b in browsers {
        let path = manifest_path(env, b);
        write_json(&path, &manifest_json(env, b))
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        out.push(BrowserResult {
            browser: b,
            path,
            changed: true,
            detail: None,
        });
    }
    Ok(out)
}

/// Remove the manifests written by [`install`]. Absent manifests are reported, not errors.
pub fn uninstall(env: &InstallEnv, browsers: &[Browser]) -> Vec<BrowserResult> {
    let mut out = Vec::new();
    for &b in browsers {
        let path = manifest_path(env, b);
        let changed = match std::fs::remove_file(&path) {
            Ok(()) => true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => {
                out.push(BrowserResult {
                    browser: b,
                    path,
                    changed: false,
                    detail: Some(e.to_string()),
                });
                continue;
            }
        };
        out.push(BrowserResult {
            browser: b,
            path,
            changed,
            detail: None,
        });
    }
    out
}

/// Read-only status of the user-level manifests.
pub fn status(env: &InstallEnv, browsers: &[Browser]) -> Value {
    let mut manifests = Vec::new();
    for &b in browsers {
        let path = manifest_path(env, b);
        let mut entry = serde_json::Map::new();
        entry.insert("browser".into(), json!(b.name()));
        entry.insert("path".into(), json!(path.to_string_lossy()));
        let present = path.is_file();
        entry.insert("present".into(), json!(present));
        if present {
            match std::fs::read_to_string(&path) {
                Ok(text) => match serde_json::from_str::<Value>(&text) {
                    Ok(v) => {
                        if let Some(h) = v.get("path").and_then(Value::as_str) {
                            entry.insert("host_path".into(), json!(h));
                        }
                        if let Some(h) = v
                            .get("allowed_extensions")
                            .or_else(|| v.get("allowed_origins"))
                        {
                            entry.insert("allowed".into(), h.clone());
                        }
                    }
                    Err(e) => {
                        entry.insert("error".into(), json!(e.to_string()));
                    }
                },
                Err(e) => {
                    entry.insert("error".into(), json!(e.to_string()));
                }
            }
        }
        manifests.push(Value::Object(entry));
    }
    json!({
        "host": env.host_path.to_string_lossy(),
        "manifests": manifests,
    })
}

/// Format install/uninstall results as user-facing lines.
#[must_use]
pub fn render_results(action: &str, results: &[BrowserResult]) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for r in results {
        let verb = if let Some(d) = &r.detail {
            format!("failed {d}")
        } else {
            match action {
                "install" => "installed".to_owned(),
                "uninstall" if r.changed => "removed".to_owned(),
                "uninstall" => "absent".to_owned(),
                _ => "checked".to_owned(),
            }
        };
        let _ = writeln!(out, "{verb} {}: {}", r.browser.name(), r.path.display());
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn env(dir: &Path) -> InstallEnv {
        let host = dir.join("gorca-webbridge");
        std::fs::write(&host, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&host, std::fs::Permissions::from_mode(0o755)).unwrap();
        InstallEnv::new(dir.join("home"), host)
    }

    #[test]
    fn install_writes_manifests_and_uninstall_removes_them() {
        let dir = tempfile::tempdir().unwrap();
        let e = env(dir.path());
        let browsers = parse_browsers("firefox,chromium").unwrap();
        let res = install(&e, &browsers).unwrap();
        assert_eq!(res.len(), 2);
        let ff = manifest_path(&e, Browser::Firefox);
        let cr = manifest_path(&e, Browser::Chromium);
        let ff_v: Value = serde_json::from_str(&std::fs::read_to_string(&ff).unwrap()).unwrap();
        assert_eq!(ff_v["name"], HOST_NAME);
        assert_eq!(ff_v["allowed_extensions"][0], FIREFOX_EXT_ID);
        assert_eq!(ff_v["path"], e.host_path.to_string_lossy().as_ref());
        let cr_v: Value = serde_json::from_str(&std::fs::read_to_string(&cr).unwrap()).unwrap();
        assert_eq!(
            cr_v["allowed_origins"][0],
            format!("chrome-extension://{CHROMIUM_EXT_ID}/")
        );
        let mode = std::fs::metadata(&cr).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let st = status(&e, &browsers);
        assert_eq!(st["manifests"].as_array().unwrap().len(), 2);
        assert_eq!(st["manifests"][0]["present"], true);
        uninstall(&e, &browsers);
        assert!(!ff.exists() && !cr.exists());
        let st = status(&e, &browsers);
        assert_eq!(st["manifests"][0]["present"], false);
    }

    #[test]
    fn install_refuses_a_missing_or_non_executable_host() {
        let dir = tempfile::tempdir().unwrap();
        let mut e = env(dir.path());
        std::fs::set_permissions(&e.host_path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(install(&e, &[Browser::Firefox]).is_err());
        e.host_path = dir.path().join("missing");
        assert!(install(&e, &[Browser::Firefox]).is_err());
        assert!(matches!(
            parse_browsers("firefox,netscape"),
            Err(ref s) if s.contains("netscape")
        ));
        assert!(parse_browsers("").is_err());
    }

    #[test]
    fn custom_profiles_use_their_own_native_hosts_directory() {
        let dir = tempfile::tempdir().unwrap();
        let mut e = env(dir.path());
        e.chromium_user_data_dir = Some(dir.path().join("cr"));
        e.google_chrome_user_data_dir = Some(dir.path().join("ch"));
        let p = manifest_path(&e, Browser::Chrome);
        assert!(p.starts_with(dir.path().join("ch")));
        assert_eq!(p.file_name().unwrap(), format!("{HOST_NAME}.json").as_str());
        assert!(manifest_path(&e, Browser::Chromium).starts_with(dir.path().join("cr")));
    }
}
