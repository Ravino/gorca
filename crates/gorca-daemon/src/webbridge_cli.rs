// SPDX-License-Identifier: GPL-3.0-or-later
//! `gorca webbridge install|uninstall|status`: explicit user-level native-messaging manifests
//! (ADR-0040 §2.9). Never runs from package post-install and never edits browser profiles.

use std::path::PathBuf;

use gorca_webbridge::admin::{self, Browser, DEFAULT_HOST_PATH, InstallEnv, render_results};

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum WebBridgeAction {
    Install,
    Uninstall,
    Status,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WebBridgeCmd {
    pub action: WebBridgeAction,
    pub browsers: Vec<Browser>,
    pub host: Option<PathBuf>,
    pub home: Option<PathBuf>,
    pub chromium_user_data_dir: Option<PathBuf>,
    pub google_chrome_user_data_dir: Option<PathBuf>,
    pub extension_id: Option<String>,
}

impl WebBridgeCmd {
    pub fn new(action: WebBridgeAction, browsers: Vec<Browser>) -> Self {
        Self {
            action,
            browsers,
            host: None,
            home: None,
            chromium_user_data_dir: None,
            google_chrome_user_data_dir: None,
            extension_id: None,
        }
    }
}

/// Resolve `--home`, `--chromium-user-data-dir`, etc. from flags/environment without touching
/// browser state. `get` is the environment lookup (`std::env::var(...).ok()`).
pub fn resolve_env(
    cmd: &WebBridgeCmd,
    get: &dyn Fn(&str) -> Option<String>,
) -> Result<InstallEnv, String> {
    let home = cmd
        .home
        .clone()
        .or_else(|| get("HOME").filter(|v| !v.is_empty()).map(PathBuf::from))
        .ok_or_else(|| "HOME is not set and --home was not given".to_owned())?;
    let mut env = InstallEnv::new(
        home,
        cmd.host
            .clone()
            .unwrap_or_else(|| PathBuf::from(DEFAULT_HOST_PATH)),
    );
    env.chromium_user_data_dir
        .clone_from(&cmd.chromium_user_data_dir);
    env.google_chrome_user_data_dir
        .clone_from(&cmd.google_chrome_user_data_dir);
    if let Some(id) = &cmd.extension_id {
        if !id.chars().all(|c| c.is_ascii_lowercase()) || id.len() != 32 {
            return Err(format!("invalid Chromium extension id: {id}"));
        }
        env.chromium_extension_id.clone_from(id);
    }
    Ok(env)
}

/// Run the command; returns `(stdout, stderr, success)` like the other CLI helpers.
pub fn run_webbridge_cmd(
    cmd: &WebBridgeCmd,
    get: &dyn Fn(&str) -> Option<String>,
) -> (String, String, bool) {
    let env = match resolve_env(cmd, get) {
        Ok(e) => e,
        Err(e) => return (String::new(), format!("gorca: webbridge: {e}\n"), false),
    };
    match cmd.action {
        WebBridgeAction::Install => match admin::install(&env, &cmd.browsers) {
            Ok(res) => (render_results("install", &res), String::new(), true),
            Err(e) => (String::new(), format!("gorca: webbridge: {e}\n"), false),
        },
        WebBridgeAction::Uninstall => {
            let res = admin::uninstall(&env, &cmd.browsers);
            let failed = res.iter().any(|r| r.detail.is_some());
            let err: String = res
                .iter()
                .filter_map(|r| {
                    r.detail
                        .as_ref()
                        .map(|d| format!("gorca: webbridge: {}: {d}\n", r.path.display()))
                })
                .collect();
            (render_results("uninstall", &res), err, !failed)
        }
        WebBridgeAction::Status => (
            format!(
                "{}\n",
                serde_json::to_string_pretty(&admin::status(&env, &cmd.browsers))
                    .unwrap_or_else(|_| "{}".to_owned())
            ),
            String::new(),
            true,
        ),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;

    #[test]
    fn resolve_env_uses_flags_and_default_host() {
        let mut cmd = WebBridgeCmd::new(WebBridgeAction::Status, vec![Browser::Firefox]);
        cmd.home = Some("/tmp/home".into());
        let e = resolve_env(&cmd, &|_| None).unwrap();
        assert_eq!(e.host_path, PathBuf::from(DEFAULT_HOST_PATH));
        assert_eq!(e.home, PathBuf::from("/tmp/home"));
        let mut bad = cmd.clone();
        bad.extension_id = Some("XYZ".into());
        assert!(resolve_env(&bad, &|_| None).is_err());
        assert!(
            resolve_env(
                &WebBridgeCmd::new(WebBridgeAction::Status, vec![Browser::Firefox]),
                &|_| None
            )
            .is_err()
        );
    }

    #[test]
    fn status_is_json_and_uninstall_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let cmd = WebBridgeCmd {
            action: WebBridgeAction::Uninstall,
            browsers: vec![Browser::Firefox, Browser::Chromium],
            host: None,
            home: Some(home.clone()),
            chromium_user_data_dir: None,
            google_chrome_user_data_dir: None,
            extension_id: None,
        };
        let (out, err, ok) = run_webbridge_cmd(&cmd, &|_| None);
        assert!(ok, "{err}");
        assert!(out.contains("absent firefox") && out.contains("absent chromium"));
        let mut st = cmd.clone();
        st.action = WebBridgeAction::Status;
        let (out, err, ok) = run_webbridge_cmd(&st, &|_| None);
        assert!(ok, "{err}");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["manifests"].as_array().unwrap().len(), 2);
    }
}
