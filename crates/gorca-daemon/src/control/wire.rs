// SPDX-License-Identifier: GPL-3.0-or-later
//! The zbus wire types and the eight Control1 interfaces (ADR-0011 section 2.3).
//!
//! Every method enters through [`ControlState::dispatch`]: per-caller rate buckets, the 16
//! in-flight bound, same-UID authentication and the method's deadline wrap the whole handler.
//! Reads answer from the published cells; writes validate against the pure `gorca-config` plans
//! and are forwarded to the Reader as `ControlMsg::Control` (S-3 implements the receiving side).

use std::collections::HashMap;
use std::sync::Arc;

use gorca_config::control::{self as ctl, ControlRefusal, ControlTarget, TriggerSpec};
use gorca_config::profiles::KeyRef;
use gorca_config::{ChordSpec, ContextName, Value};
use gorca_core::{ControlOp, ControlReply};
use gorca_i18n::Lang;
use gorca_output_api::{CueId, VoiceSetup};
use gorca_speech::lang::LangPlan;
use gorca_speech::pipeline::{DictScope, TextRuntime, TextSnapshot, apply_to_text};
use zbus::message::Header;
use zbus::zvariant::{OwnedFd, OwnedValue, Type};

use super::{
    ControlError, ControlState, CtxInput, MAX_CHORD_CMD_BYTES, MAX_KEY_PATH_BYTES, MAX_LANG_BYTES,
    MAX_NAME_SCALARS, MAX_PREVIEW_BYTES, MAX_PREVIEW_VOICE_SCALARS, MAX_RULE_TEXT_BYTES,
    MAX_TARGET_BYTES, MAX_TRIGGERS, MethodSpec, VERSION, check_bytes, check_page, check_scalars,
    decode_trigger, diag_wire, value_from_wire, wire_diags_from_reply,
};

/// `KeyDef = (s path, s ty, v default, a{sv} bounds, s label, s help, s section, u flags, u since)`.
#[derive(Clone, Debug, PartialEq, Type, serde::Serialize, serde::Deserialize)]
pub struct KeyDefWire {
    pub path: String,
    pub ty: String,
    pub default: OwnedValue,
    pub bounds: HashMap<String, OwnedValue>,
    pub label: String,
    pub help: String,
    pub section: String,
    pub flags: u32,
    pub since: u32,
}

/// `Diag = (s code, s severity, s path, s message)`.
#[derive(Clone, Debug, PartialEq, Eq, Type, serde::Serialize, serde::Deserialize)]
pub struct DiagWire {
    pub code: String,
    pub severity: String,
    pub path: String,
    pub message: String,
}

/// `Resolved = (s layer, s source, v value, b dirty)`.
#[derive(Clone, Debug, PartialEq, Type, serde::Serialize, serde::Deserialize)]
pub struct ResolvedWire {
    pub layer: String,
    pub source: String,
    pub value: OwnedValue,
    pub dirty: bool,
}

/// One trigger encoded as the `a{sv}` structure of ADR-0011.
#[derive(Clone, Debug, PartialEq, Type, serde::Serialize, serde::Deserialize)]
pub struct TriggerWire {
    pub fields: HashMap<String, OwnedValue>,
}

/// `ProfileInfo = (s id, s name, s kind, b enabled, b dirty, b created, b pending_delete, a(a{sv}) triggers)`.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug, PartialEq, Type, serde::Serialize, serde::Deserialize)]
pub struct ProfileInfoWire {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub enabled: bool,
    pub dirty: bool,
    pub created: bool,
    pub pending_delete: bool,
    pub triggers: Vec<TriggerWire>,
}

/// `DictInfo = (s id, s kind, s path, u rules, b writable, b active, a(Diag) diags)`.
#[derive(Clone, Debug, PartialEq, Type, serde::Serialize, serde::Deserialize)]
pub struct DictInfoWire {
    pub id: String,
    pub kind: String,
    pub path: String,
    pub rules: u32,
    pub writable: bool,
    pub active: bool,
    pub diags: Vec<DiagWire>,
}

/// `Rule = (u id, s match, s pattern, s replace, b case_sensitive, s lang)`.
#[derive(Clone, Debug, PartialEq, Eq, Type, serde::Serialize, serde::Deserialize)]
pub struct RuleWire {
    pub id: u32,
    pub match_kind: String,
    pub pattern: String,
    pub replace: String,
    pub case_sensitive: bool,
    pub lang: String,
}

/// `SymInfo = (s tag, s path, u rules, b writable, b shipped)`.
#[derive(Clone, Debug, PartialEq, Eq, Type, serde::Serialize, serde::Deserialize)]
pub struct SymInfoWire {
    pub tag: String,
    pub path: String,
    pub rules: u32,
    pub writable: bool,
    pub shipped: bool,
}

/// `SymRule = (u id, s key, s name, s level, s preserve)`.
#[derive(Clone, Debug, PartialEq, Eq, Type, serde::Serialize, serde::Deserialize)]
pub struct SymRuleWire {
    pub id: u32,
    pub key: String,
    pub name: String,
    pub level: String,
    pub preserve: String,
}

/// `VoiceInfo = (s name, s language, s variant, s source)`.
#[derive(Clone, Debug, PartialEq, Eq, Type, serde::Serialize, serde::Deserialize)]
pub struct VoiceInfoWire {
    pub name: String,
    pub language: String,
    pub variant: String,
    pub source: String,
}

/// `CueInfo = (s id, s name, s label, b audible)`.
#[derive(Clone, Debug, PartialEq, Eq, Type, serde::Serialize, serde::Deserialize)]
pub struct CueInfoWire {
    pub id: String,
    pub name: String,
    pub label: String,
    pub audible: bool,
}

/// `CmdInfo = (s name, s chord, s help, b available, b overridden)`.
#[derive(Clone, Debug, PartialEq, Eq, Type, serde::Serialize, serde::Deserialize)]
pub struct CmdInfoWire {
    pub name: String,
    pub chord: String,
    pub help: String,
    pub available: bool,
    pub overridden: bool,
}

/// `ExtInfo = (s id, s name, s version, s kind, b enabled, b running, a(Diag) diags)`.
#[derive(Clone, Debug, PartialEq, Eq, Type, serde::Serialize, serde::Deserialize)]
pub struct ExtInfoWire {
    pub id: String,
    pub name: String,
    pub version: String,
    pub kind: String,
    pub enabled: bool,
    pub running: bool,
    pub diags: Vec<DiagWire>,
}

fn err_diags(lang: Lang, r: &ControlRefusal, path: &str) -> Vec<DiagWire> {
    vec![diag_wire(r.diag(lang, path))]
}

fn check_id(id: &str) -> Result<(), ControlError> {
    check_bytes(id, MAX_TARGET_BYTES, "id")
}

fn check_key_path(key: &str) -> Result<(), ControlError> {
    check_bytes(key, MAX_KEY_PATH_BYTES, "key path")
}

fn check_lang(lang: &str) -> Result<(), ControlError> {
    check_bytes(lang, MAX_LANG_BYTES, "lang")
}

/// The root interface `org.gorca.Control1`.
#[derive(Debug)]
pub struct Root {
    pub(super) state: Arc<ControlState>,
}

#[zbus::interface(name = "org.gorca.Control1")]
impl Root {
    #[zbus(property)]
    #[allow(clippy::unused_self)]
    fn version(&self) -> u32 {
        VERSION
    }

    #[zbus(property)]
    fn ui_language(&self) -> String {
        self.state.ui_language()
    }

    #[zbus(property)]
    fn safe_mode(&self) -> bool {
        self.state.safe_mode
    }

    #[zbus(property)]
    fn dirty(&self) -> bool {
        !self.state.snapshot().deltas.is_empty()
    }

    #[zbus(out_args("version"))]
    async fn ping(&self, #[zbus(header)] header: Header<'_>) -> Result<u32, ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::READ, |_st| async move { Ok(VERSION) })
            .await
    }

    #[zbus(out_args("diags"))]
    async fn save(
        &self,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<Vec<DiagWire>, ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::MUTATE_FILE, |st| async move {
                st.forward_diags(ControlOp::Save).await
            })
            .await
    }

    #[zbus(out_args("diags"))]
    async fn revert(
        &self,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<Vec<DiagWire>, ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::MUTATE, |st| async move {
                st.forward_diags(ControlOp::Revert).await
            })
            .await
    }

    #[zbus(out_args("diags"))]
    async fn reload(
        &self,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<Vec<DiagWire>, ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::MUTATE_FILE, |st| async move {
                st.forward_diags(ControlOp::Reload).await
            })
            .await
    }

    #[zbus(out_args("diags"))]
    async fn set_safe_mode(
        &self,
        #[zbus(header)] header: Header<'_>,
        on: bool,
    ) -> Result<Vec<DiagWire>, ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::MUTATE_FILE, |st| async move {
                st.set_safe_mode(on).await
            })
            .await
    }

    #[zbus(out_args("diags"))]
    async fn restart(
        &self,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<Vec<DiagWire>, ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::MUTATE, |st| async move {
                st.request_restart();
                Ok(Vec::new())
            })
            .await
    }

    #[zbus(out_args("path", "diags"))]
    async fn diagnostics(
        &self,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(String, Vec<DiagWire>), ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::MUTATE_DIAG, |st| async move {
                st.diagnostics().await
            })
            .await
    }

    #[zbus(signal)]
    async fn changed(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        kinds: Vec<String>,
    ) -> zbus::Result<()>;
}

/// `org.gorca.Control1.Settings`.
#[derive(Debug)]
pub struct SettingsIface {
    pub(super) state: Arc<ControlState>,
}

#[zbus::interface(name = "org.gorca.Control1.Settings")]
impl SettingsIface {
    #[zbus(out_args("keys", "sections"))]
    async fn get_schema(
        &self,
        #[zbus(header)] header: Header<'_>,
        lang: String,
    ) -> Result<(Vec<KeyDefWire>, Vec<(String, String)>), ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::SCHEMA, |st| async move {
                check_lang(&lang)?;
                let l = st.lang(&lang);
                Ok(st.get_schema(l))
            })
            .await
    }

    #[zbus(out_args("resolved"))]
    async fn get_effective(
        &self,
        #[zbus(header)] header: Header<'_>,
        ctx: HashMap<String, OwnedValue>,
        keys: Vec<String>,
    ) -> Result<HashMap<String, ResolvedWire>, ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::READ, |st| async move {
                let parsed = CtxInput::parse(ctx)?;
                st.get_effective(&parsed, keys)
            })
            .await
    }

    #[zbus(out_args("values"))]
    async fn get_layer(
        &self,
        #[zbus(header)] header: Header<'_>,
        target: String,
    ) -> Result<HashMap<String, OwnedValue>, ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::READ, |st| async move {
                st.get_layer(&target)
            })
            .await
    }

    #[zbus(out_args("dirty"))]
    async fn dirty(
        &self,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<HashMap<String, Vec<String>>, ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(
                &header,
                MethodSpec::READ,
                |st| async move { Ok(st.dirty_map()) },
            )
            .await
    }

    #[zbus(out_args("diags"))]
    async fn set(
        &self,
        #[zbus(header)] header: Header<'_>,
        target: String,
        key: String,
        value: OwnedValue,
    ) -> Result<Vec<DiagWire>, ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::MUTATE, |st| async move {
                check_bytes(&target, MAX_TARGET_BYTES, "target")?;
                check_key_path(&key)?;
                let lang = st.lang("");
                let Some(t) = ControlTarget::parse(&target) else {
                    return Ok(vec![diag_wire(ctl::error_diag(lang, "parse", target))]);
                };
                if matches!(t, ControlTarget::Profile(_)) {
                    st.require_not_safe_mode()?;
                }
                let v = match value_from_wire(value) {
                    Ok(v) => v,
                    Err(r) => return Ok(err_diags(lang, &r, &key)),
                };
                let snapshot = st.snapshot();
                let kref = match ctl::key_ref(&snapshot, &key) {
                    Ok(k) => k,
                    Err(r) => return Ok(err_diags(lang, &r, &key)),
                };
                if let Err(r) = ctl::plan_control_set(&snapshot, &t, &kref, v.clone()) {
                    return Ok(err_diags(lang, &r, &key));
                }
                let rendered = t.render();
                st.forward_diags(ControlOp::Set {
                    target: rendered,
                    key,
                    value: v,
                })
                .await
            })
            .await
    }

    #[zbus(out_args("diags"))]
    async fn reset(
        &self,
        #[zbus(header)] header: Header<'_>,
        target: String,
        key: String,
    ) -> Result<Vec<DiagWire>, ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::MUTATE, |st| async move {
                check_bytes(&target, MAX_TARGET_BYTES, "target")?;
                check_key_path(&key)?;
                let lang = st.lang("");
                let Some(t) = ControlTarget::parse(&target) else {
                    return Ok(vec![diag_wire(ctl::error_diag(lang, "parse", target))]);
                };
                if matches!(t, ControlTarget::Profile(_)) {
                    st.require_not_safe_mode()?;
                }
                let snapshot = st.snapshot();
                let kref = match ctl::key_ref(&snapshot, &key) {
                    Ok(k) => k,
                    Err(r) => return Ok(err_diags(lang, &r, &key)),
                };
                if let Err(r) = ctl::plan_control_reset(&snapshot, &t, &kref) {
                    return Ok(err_diags(lang, &r, &key));
                }
                let rendered = t.render();
                st.forward_diags(ControlOp::Reset {
                    target: rendered,
                    key,
                })
                .await
            })
            .await
    }
}

/// `org.gorca.Control1.Profiles`.
#[derive(Debug)]
pub struct ProfilesIface {
    pub(super) state: Arc<ControlState>,
}

#[zbus::interface(name = "org.gorca.Control1.Profiles")]
impl ProfilesIface {
    #[zbus(out_args("profiles"))]
    async fn list(
        &self,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<Vec<ProfileInfoWire>, ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::READ, |st| async move {
                Ok(st.profiles_list())
            })
            .await
    }

    #[zbus(out_args("id", "diags"))]
    async fn create(
        &self,
        #[zbus(header)] header: Header<'_>,
        name: String,
        triggers: Vec<TriggerWire>,
    ) -> Result<(String, Vec<DiagWire>), ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::MUTATE, |st| async move {
                st.require_not_safe_mode()?;
                check_scalars(&name, MAX_NAME_SCALARS, "profile name")?;
                let lang = st.lang("");
                if triggers.len() > MAX_TRIGGERS {
                    return Ok((
                        String::new(),
                        err_diags(lang, &ControlRefusal::BadTrigger, "profile"),
                    ));
                }
                let mut specs: Vec<TriggerSpec> = Vec::with_capacity(triggers.len());
                for t in triggers {
                    match decode_trigger(t.fields) {
                        Ok(s) => specs.push(s),
                        Err(r) => {
                            return Ok((String::new(), err_diags(lang, &r, "profile")));
                        }
                    }
                }
                let snapshot = st.snapshot();
                let preview_id = match ctl::plan_profile_create(&snapshot, &name, &specs) {
                    Ok((_s, id)) => id,
                    Err(r) => return Ok((String::new(), err_diags(lang, &r, "profile"))),
                };
                let reply = st
                    .forward(ControlOp::CreateProfile {
                        name,
                        triggers: specs,
                    })
                    .await?;
                match reply {
                    ControlReply::ProfileCreated { id, diags } => {
                        Ok((id, wire_diags_from_reply(diags)))
                    }
                    ControlReply::Diags(diags) => {
                        let diags = wire_diags_from_reply(diags);
                        let has_error = diags.iter().any(|d| d.severity == "error");
                        Ok((if has_error { String::new() } else { preview_id }, diags))
                    }
                    ControlReply::Unavailable => Err(ControlError::Unavailable(
                        "the reader control path is not available".to_owned(),
                    )),
                    ControlReply::Busy => Err(ControlError::busy("a save is in flight")),
                }
            })
            .await
    }

    #[zbus(out_args("diags"))]
    async fn rename(
        &self,
        #[zbus(header)] header: Header<'_>,
        id: String,
        name: String,
    ) -> Result<Vec<DiagWire>, ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::MUTATE, |st| async move {
                st.require_not_safe_mode()?;
                check_id(&id)?;
                check_scalars(&name, MAX_NAME_SCALARS, "profile name")?;
                let lang = st.lang("");
                let snapshot = st.snapshot();
                if let Err(r) = ctl::plan_profile_rename(&snapshot, &id, &name) {
                    return Ok(err_diags(lang, &r, &id));
                }
                st.forward_diags(ControlOp::RenameProfile { id, name })
                    .await
            })
            .await
    }

    #[zbus(out_args("diags"))]
    async fn delete(
        &self,
        #[zbus(header)] header: Header<'_>,
        id: String,
    ) -> Result<Vec<DiagWire>, ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::MUTATE, |st| async move {
                st.require_not_safe_mode()?;
                check_id(&id)?;
                let lang = st.lang("");
                let snapshot = st.snapshot();
                if let Err(r) = ctl::plan_profile_delete(&snapshot, &id) {
                    return Ok(err_diags(lang, &r, &id));
                }
                st.forward_diags(ControlOp::DeleteProfile { id }).await
            })
            .await
    }

    #[zbus(out_args("diags"))]
    async fn set_enabled(
        &self,
        #[zbus(header)] header: Header<'_>,
        id: String,
        on: bool,
    ) -> Result<Vec<DiagWire>, ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::MUTATE, |st| async move {
                st.require_not_safe_mode()?;
                check_id(&id)?;
                let lang = st.lang("");
                let snapshot = st.snapshot();
                if let Err(r) = ctl::plan_profile_enabled(&snapshot, &id, on) {
                    return Ok(err_diags(lang, &r, &id));
                }
                st.forward_diags(ControlOp::SetEnabled { id, on }).await
            })
            .await
    }

    #[zbus(out_args("pins"))]
    async fn pins(
        &self,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<HashMap<String, String>, ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::READ, |st| async move {
                Ok(st.profiles_pins())
            })
            .await
    }

    #[zbus(out_args("diags"))]
    async fn set_pin(
        &self,
        #[zbus(header)] header: Header<'_>,
        app: String,
        pin: String,
    ) -> Result<Vec<DiagWire>, ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::MUTATE, |st| async move {
                st.require_not_safe_mode()?;
                check_scalars(&app, MAX_NAME_SCALARS, "app name")?;
                check_bytes(&pin, MAX_TARGET_BYTES, "pin")?;
                let lang = st.lang("");
                let snapshot = st.snapshot();
                if let Err(r) = ctl::plan_profile_pin(&snapshot, &app, &pin) {
                    return Ok(err_diags(lang, &r, &app));
                }
                st.forward_diags(ControlOp::SetPin { app, pin }).await
            })
            .await
    }

    #[zbus(out_args("active"))]
    async fn active(
        &self,
        #[zbus(header)] header: Header<'_>,
        ctx: HashMap<String, OwnedValue>,
    ) -> Result<Vec<(String, String)>, ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::READ, |st| async move {
                let parsed = CtxInput::parse(ctx)?;
                Ok(st.profiles_active(&parsed))
            })
            .await
    }
}

fn validate_rule_map(
    rule: HashMap<String, OwnedValue>,
) -> Result<HashMap<String, OwnedValue>, ControlRefusal> {
    for key in rule.keys() {
        if !matches!(
            key.as_str(),
            "match" | "pattern" | "replace" | "case" | "lang"
        ) {
            return Err(ControlRefusal::Parse);
        }
    }
    Ok(rule)
}

fn check_rule_types(rule: &HashMap<String, OwnedValue>) -> Result<(), ControlRefusal> {
    for (key, value) in rule {
        match key.as_str() {
            "match" | "pattern" | "replace" | "lang" => {
                let s = String::try_from(value.try_clone().map_err(|_| ControlRefusal::WrongType)?)
                    .map_err(|_| ControlRefusal::WrongType)?;
                if matches!(key.as_str(), "pattern" | "replace") && s.len() > MAX_RULE_TEXT_BYTES {
                    return Err(ControlRefusal::WrongType);
                }
                if key == "lang" && s.len() > MAX_LANG_BYTES {
                    return Err(ControlRefusal::WrongType);
                }
            }
            "case" => {
                bool::try_from(value).map_err(|_| ControlRefusal::WrongType)?;
            }
            _ => return Err(ControlRefusal::Parse),
        }
    }
    Ok(())
}

fn validate_sym_rule(rule: &HashMap<String, OwnedValue>) -> Result<(), ControlRefusal> {
    for (key, value) in rule {
        if !matches!(key.as_str(), "key" | "name" | "level" | "preserve") {
            return Err(ControlRefusal::Parse);
        }
        let s = String::try_from(value.try_clone().map_err(|_| ControlRefusal::WrongType)?)
            .map_err(|_| ControlRefusal::WrongType)?;
        if s.len() > MAX_RULE_TEXT_BYTES {
            return Err(ControlRefusal::WrongType);
        }
    }
    Ok(())
}

fn content_result_pair(
    lang: Lang,
    res: crate::content::ContentResult,
    fallback: &str,
) -> (u32, Vec<DiagWire>) {
    match res {
        crate::content::ContentResult::Done(done) => {
            let id = done.rule_id.unwrap_or(0);
            (
                id,
                content_diags(lang, crate::content::ContentResult::Done(done), fallback),
            )
        }
        refused @ crate::content::ContentResult::Refused(_) => {
            (0, content_diags(lang, refused, fallback))
        }
    }
}

fn target_save_pending(st: &ControlState, id: &str) -> bool {
    // `dirty_map` keys are `global` and `profile:<id>`, the same target ids dictionaries use.
    id.starts_with("profile:") && st.dirty_map().contains_key(id)
}

fn config_dir(st: &ControlState) -> std::path::PathBuf {
    st.layout
        .config_dir
        .clone()
        .unwrap_or_else(|| std::path::PathBuf::from("."))
}

async fn read_file_rules(
    st: &ControlState,
    id: &str,
    offset: u32,
    limit: u32,
) -> Result<(Vec<RuleWire>, u32), ControlError> {
    let info = st
        .dictionaries_list()
        .into_iter()
        .find(|d| d.id == id)
        .ok_or_else(|| ControlError::NotFound("unknown dictionary".to_owned()))?;
    if id == "temporary" {
        let rules: Vec<RuleWire> = st
            .temp_rules_snapshot()
            .iter()
            .map(crate::dict_files::rule_to_wire)
            .collect();
        let total = u32::try_from(rules.len()).unwrap_or(u32::MAX);
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(rules.len());
        let take = usize::try_from(limit).unwrap_or(0);
        return Ok((rules.into_iter().skip(start).take(take).collect(), total));
    }
    let profile = id.starts_with("profile:");
    let label = info.path.clone();
    let path = std::path::PathBuf::from(&info.path);
    // Bound the blocking pool users so a hung read cannot spawn threads without limit; the
    // permit stays with the blocking task until it returns (SF-3).
    let permit = file_read_pool()
        .clone()
        .try_acquire_owned()
        .map_err(|_| ControlError::busy("dictionary read pool is busy"))?;
    let job = tokio::task::spawn_blocking(move || -> Result<Vec<RuleWire>, String> {
        let _permit = permit;
        let text =
            match crate::dict_cli::read_checked(&path, crate::dict_files::MAX_DATA_BYTES, true) {
                Ok(Some(t)) => t,
                Ok(None) => String::new(),
                Err(e) => return Err(e.to_string()),
            };
        let kind = if profile {
            crate::dict_cli::TargetKind::Profile
        } else {
            crate::dict_cli::TargetKind::Dict
        };
        Ok(crate::dict_cli::parse_rules_text(kind, &text, &label)
            .rules
            .iter()
            .map(crate::dict_files::rule_to_wire)
            .collect::<Vec<_>>())
    });
    let rules = match tokio::time::timeout(std::time::Duration::from_millis(250), job).await {
        Ok(Ok(Ok(rules))) => rules,
        Ok(Ok(Err(e))) => {
            return Err(ControlError::Failed(format!(
                "the dictionary file could not be read: {e}"
            )));
        }
        Ok(Err(_)) => {
            return Err(ControlError::Failed(
                "the dictionary file read task failed".to_owned(),
            ));
        }
        Err(_) => {
            return Err(ControlError::Timeout(
                "reading the dictionary file took too long".to_owned(),
            ));
        }
    };
    let total = u32::try_from(rules.len()).unwrap_or(u32::MAX);
    let start = usize::try_from(offset)
        .unwrap_or(usize::MAX)
        .min(rules.len());
    let take = usize::try_from(limit).unwrap_or(0);
    Ok((rules.into_iter().skip(start).take(take).collect(), total))
}

/// Blocking-pool permits for reading dictionary files off the event loop.
fn file_read_pool() -> &'static Arc<tokio::sync::Semaphore> {
    static POOL: std::sync::OnceLock<Arc<tokio::sync::Semaphore>> = std::sync::OnceLock::new();
    POOL.get_or_init(|| Arc::new(tokio::sync::Semaphore::const_new(4)))
}

/// Read an import payload with a deadline (SF-3). Pipes and sockets are read non-blocking through
/// the reactor so a timeout cancels the read and closes the descriptor instead of leaking a
/// blocking task; a regular file is read off the loop with an explicit timeout error.
async fn read_fd_bytes(fd: OwnedFd) -> Result<Vec<u8>, ControlError> {
    read_fd_bounded(
        fd.into(),
        crate::dict_files::MAX_IMPORT_BYTES,
        std::time::Duration::from_secs(2),
    )
    .await
}

async fn read_fd_bounded(
    fd: std::os::fd::OwnedFd,
    max: usize,
    wait: std::time::Duration,
) -> Result<Vec<u8>, ControlError> {
    let bad = || ControlError::Invalid("import payload could not be read".to_owned());
    let st = rustix::fs::fstat(&fd).map_err(|_| bad())?;
    if matches!(
        rustix::fs::FileType::from_raw_mode(st.st_mode),
        rustix::fs::FileType::RegularFile
    ) {
        use std::io::Read as _;
        let job = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, ()> {
            let file = std::fs::File::from(fd);
            let _ = rustix::fs::seek(&file, rustix::fs::SeekFrom::Start(0));
            let mut buf = Vec::new();
            let limit = u64::try_from(max).unwrap_or(u64::MAX);
            file.take(limit + 1).read_to_end(&mut buf).map_err(|_| ())?;
            if buf.len() > max {
                return Err(());
            }
            Ok(buf)
        });
        return match tokio::time::timeout(wait, job).await {
            Ok(Ok(Ok(b))) => Ok(b),
            Ok(Ok(Err(()))) => Err(bad()),
            Ok(Err(_)) => Err(ControlError::Failed(
                "the import payload read task failed".to_owned(),
            )),
            Err(_) => Err(ControlError::Timeout(
                "reading the import payload took too long".to_owned(),
            )),
        };
    }
    let flags = rustix::fs::fcntl_getfl(&fd).map_err(|_| bad())?;
    if !flags.contains(rustix::fs::OFlags::NONBLOCK) {
        rustix::fs::fcntl_setfl(&fd, flags | rustix::fs::OFlags::NONBLOCK).map_err(|_| bad())?;
    }
    let async_fd = tokio::io::unix::AsyncFd::new(fd).map_err(|_| bad())?;
    let read = async move {
        let mut buf = Vec::new();
        let mut chunk = vec![0u8; 16 * 1024];
        loop {
            let mut guard = async_fd.readable().await.map_err(|_| bad())?;
            let step = guard.try_io(|inner| {
                rustix::io::read(inner.get_ref(), &mut chunk)
                    .map_err(|e| std::io::Error::from_raw_os_error(e.raw_os_error()))
            });
            match step {
                Ok(Ok(0)) => return Ok(buf),
                Ok(Ok(n)) => {
                    buf.extend_from_slice(&chunk[..n]);
                    if buf.len() > max {
                        return Err(ControlError::Invalid(
                            "the import payload is too large".to_owned(),
                        ));
                    }
                }
                Ok(Err(e)) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Ok(Err(_)) => return Err(bad()),
                Err(_would_block) => {}
            }
        }
    };
    match tokio::time::timeout(wait, read).await {
        Ok(r) => r,
        Err(_) => Err(ControlError::Timeout(
            "reading the import payload took too long".to_owned(),
        )),
    }
}

pub(super) fn preview_transform(st: &ControlState, text: &str, lang: &str, app: &str) -> String {
    let snapshot = st
        .read_view
        .load()
        .text
        .clone()
        .unwrap_or_else(|| Arc::new(TextSnapshot::default()));
    let tag = if lang.trim().is_empty() {
        let l = st.snapshot();
        let s = ctl::effective_without_focus(&l);
        if s.settings.speech.language.trim().is_empty() {
            "en".to_owned()
        } else {
            s.settings.speech.language.trim().to_owned()
        }
    } else {
        lang.trim().to_owned()
    };
    let safe = st.safe_mode;
    let mut scope = if safe {
        DictScope::off()
    } else {
        DictScope::new()
    };
    let app = app.trim();
    if !safe && !app.is_empty() {
        // The app scope picks the matching active profiles and extensions of the live snapshot
        // (ADR-0011 `Dictionaries.Preview`: empty app = global).
        let snap = st.snapshot();
        if snap.mode == gorca_config::profiles::ProfileMode::Active {
            let facts = gorca_config::profiles::FocusFacts {
                app: Some(gorca_config::profiles::AppFacts {
                    name: app,
                    exe: None,
                    desktop_id: None,
                }),
                ..gorca_config::profiles::FocusFacts::default()
            };
            let key = snap.focus_key_for(&facts);
            let ids = snap.interner().set(key.user);
            scope.profiles = ids
                .iter()
                .rev()
                .filter_map(|id| snap.set.get(*id))
                .filter(|p| {
                    p.source == gorca_config::profiles::ProfileSource::User && snap.is_enabled(p)
                })
                .map(|p| Arc::<str>::from(p.id.as_str()))
                .collect();
        }
        scope.extensions = snap
            .base
            .ext_matchers
            .iter()
            .filter(|(id, _)| {
                snap.base
                    .ext_states
                    .get(id.as_str())
                    .is_none_or(|s| s.is_active())
            })
            .filter(|(_, globs)| globs.iter().any(|g| g.matches(app)))
            .map(|(id, _)| Arc::<str>::from(id.as_str()))
            .collect();
    }
    scope.enabled = !safe;
    let setup = VoiceSetup {
        language: Arc::from(tag.as_str()),
        ..VoiceSetup::default()
    };
    let plan = LangPlan::from_setup(&setup);
    let runtime = TextRuntime::new(snapshot, Arc::new(scope), plan);
    let said = apply_to_text(
        &runtime,
        text,
        &tag,
        gorca_speech::How::Text,
        gorca_speech::Punct::Some,
    );
    let mut out = String::new();
    let mut used = 0usize;
    for c in said.chars() {
        let n = c.len_utf8();
        if used + n > 8 * 1024 {
            break;
        }
        used += n;
        out.push(c);
    }
    out
}

/// `org.gorca.Control1.Dictionaries`.
#[derive(Debug)]
pub struct DictionariesIface {
    pub(super) state: Arc<ControlState>,
}

#[zbus::interface(name = "org.gorca.Control1.Dictionaries")]
impl DictionariesIface {
    #[zbus(out_args("dictionaries"))]
    async fn list(
        &self,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<Vec<DictInfoWire>, ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::READ, |st| async move {
                Ok(st.dictionaries_list())
            })
            .await
    }

    #[zbus(out_args("rules", "total"))]
    async fn rules(
        &self,
        #[zbus(header)] header: Header<'_>,
        id: String,
        offset: u32,
        limit: u32,
    ) -> Result<(Vec<RuleWire>, u32), ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::READ, |st| async move {
                check_id(&id)?;
                check_page(offset, limit)?;
                read_file_rules(&st, &id, offset, limit).await
            })
            .await
    }

    #[zbus(out_args("rule_id", "diags"))]
    async fn put_rule(
        &self,
        #[zbus(header)] header: Header<'_>,
        id: String,
        rule: HashMap<String, OwnedValue>,
    ) -> Result<(u32, Vec<DiagWire>), ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::MUTATE, |st| async move {
                st.require_not_safe_mode()?;
                check_id(&id)?;
                let lang = st.lang("");
                let rule = match validate_rule_map(rule) {
                    Ok(r) => r,
                    Err(r) => return Ok((0, err_diags(lang, &r, &id))),
                };
                if let Err(r) = check_rule_types(&rule) {
                    return Ok((0, err_diags(lang, &r, &id)));
                }
                if !st.dictionaries_list().iter().any(|d| d.id == id) {
                    return Err(ControlError::NotFound("unknown dictionary".to_owned()));
                }
                if target_save_pending(&st, &id) {
                    return Ok((
                        0,
                        vec![diag_wire(ctl::error_diag(lang, "save-pending", &id))],
                    ));
                }
                let parsed = match crate::dict_files::rule_from_map(&rule) {
                    Ok(r) => r,
                    Err(e) => {
                        let r = match e.code {
                            "wrong-type" => ControlRefusal::WrongType,
                            _ => ControlRefusal::Parse,
                        };
                        return Ok((0, err_diags(lang, &r, &id)));
                    }
                };
                if id == "temporary" {
                    let mut rules = st.temp_rules_snapshot();
                    let mut rule = parsed;
                    rule.id = rules
                        .iter()
                        .map(|r| r.id)
                        .max()
                        .unwrap_or(0)
                        .saturating_add(1)
                        .max(1);
                    rules.push(rule.clone());
                    if let Err(e) = crate::dict_files::validate_temp_rules(&rules) {
                        return Ok((0, vec![diag_wire(ctl::error_diag(lang, e.code, &id))]));
                    }
                    let diags = st
                        .forward_diags(ControlOp::TempRules(rules.clone()))
                        .await?;
                    if diags.iter().any(|d| d.severity == "error") {
                        return Ok((0, diags));
                    }
                    st.set_temp_rules(rules);
                    return Ok((rule.id, diags));
                }
                let res = st
                    .content(|reply| crate::content::ContentEdit::DictPutRule {
                        id: id.clone(),
                        rule: parsed,
                        reply,
                    })
                    .await?;
                Ok(content_result_pair(lang, res, &id))
            })
            .await
    }

    #[zbus(out_args("diags"))]
    async fn delete_rule(
        &self,
        #[zbus(header)] header: Header<'_>,
        id: String,
        rule_id: u32,
    ) -> Result<Vec<DiagWire>, ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::MUTATE, |st| async move {
                st.require_not_safe_mode()?;
                check_id(&id)?;
                let lang = st.lang("");
                if !st.dictionaries_list().iter().any(|d| d.id == id) {
                    return Err(ControlError::NotFound("unknown dictionary".to_owned()));
                }
                if target_save_pending(&st, &id) {
                    return Ok(vec![diag_wire(ctl::error_diag(lang, "save-pending", &id))]);
                }
                if id == "temporary" {
                    let mut rules = st.temp_rules_snapshot();
                    let before = rules.len();
                    rules.retain(|r| r.id != rule_id);
                    if rules.len() == before {
                        return Ok(vec![diag_wire(ctl::error_diag(lang, "not-found", &id))]);
                    }
                    if let Err(e) = crate::dict_files::validate_temp_rules(&rules) {
                        return Ok(vec![diag_wire(ctl::error_diag(lang, e.code, &id))]);
                    }
                    let diags = st
                        .forward_diags(ControlOp::TempRules(rules.clone()))
                        .await?;
                    if diags.iter().any(|d| d.severity == "error") {
                        return Ok(diags);
                    }
                    st.set_temp_rules(rules);
                    return Ok(diags);
                }
                let res = st
                    .content(|reply| crate::content::ContentEdit::DictDeleteRule {
                        id: id.clone(),
                        rule_id,
                        reply,
                    })
                    .await?;
                Ok(content_diags(lang, res, &id))
            })
            .await
    }

    #[zbus(out_args("applied", "imported", "skipped", "diags"))]
    async fn import(
        &self,
        #[zbus(header)] header: Header<'_>,
        id: String,
        format: String,
        fd: OwnedFd,
    ) -> Result<(bool, u32, u32, Vec<DiagWire>), ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::MUTATE_FILE, |st| async move {
                st.require_not_safe_mode()?;
                check_id(&id)?;
                check_bytes(&format, 16, "format")?;
                if format != "nvda" && format != "orca" {
                    return Err(ControlError::Invalid(
                        "unknown dictionary format".to_owned(),
                    ));
                }
                if !st.dictionaries_list().iter().any(|d| d.id == id) {
                    return Err(ControlError::NotFound("unknown dictionary".to_owned()));
                }
                let lang = st.lang("");
                if target_save_pending(&st, &id) {
                    return Ok((
                        false,
                        0,
                        0,
                        vec![diag_wire(ctl::error_diag(lang, "save-pending", &id))],
                    ));
                }
                if id == "temporary" {
                    return Ok((
                        false,
                        0,
                        0,
                        vec![diag_wire(ctl::error_diag(lang, "unavailable", &id))],
                    ));
                }
                let bytes = read_fd_bytes(fd).await?;
                let res = st
                    .content(|reply| crate::content::ContentEdit::DictImport {
                        id: id.clone(),
                        format: format.clone(),
                        bytes,
                        lang: None,
                        reply,
                    })
                    .await?;
                match res {
                    crate::content::ContentResult::Done(done) => {
                        let imported = done.imported;
                        let skipped = done.skipped;
                        let diags =
                            content_diags(lang, crate::content::ContentResult::Done(done), &id);
                        Ok((true, imported, skipped, diags))
                    }
                    refused @ crate::content::ContentResult::Refused(_) => {
                        Ok((false, 0, 0, content_diags(lang, refused, &id)))
                    }
                }
            })
            .await
    }

    #[zbus(out_args("fd", "diags"))]
    async fn export(
        &self,
        #[zbus(header)] header: Header<'_>,
        id: String,
        format: String,
    ) -> Result<(OwnedFd, Vec<DiagWire>), ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::MUTATE_FILE, |st| async move {
                st.require_not_safe_mode()?;
                check_id(&id)?;
                check_bytes(&format, 16, "format")?;
                if format != "nvda" && format != "orca" {
                    return Err(ControlError::Invalid(
                        "unknown dictionary format".to_owned(),
                    ));
                }
                let info = st
                    .dictionaries_list()
                    .into_iter()
                    .find(|d| d.id == id)
                    .ok_or_else(|| ControlError::NotFound("unknown dictionary".to_owned()))?;
                if id == "temporary" {
                    return Err(ControlError::Unavailable(
                        "temporary dictionaries cannot be exported".to_owned(),
                    ));
                }
                let dir = config_dir(&st);
                let id_c = id.clone();
                let format_c = format.clone();
                let path = std::path::PathBuf::from(&info.path);
                let job = tokio::task::spawn_blocking(move || {
                    let target = crate::dict_files::DictTarget {
                        id: id_c.clone(),
                        kind: if id_c.starts_with("profile:") {
                            crate::dict_cli::TargetKind::Profile
                        } else {
                            crate::dict_cli::TargetKind::Dict
                        },
                        path,
                        label: info.path,
                        writable: info.writable,
                        profile: id_c.starts_with("profile:"),
                        voice: id_c.strip_prefix("voice:").map(str::to_owned),
                    };
                    let _ = dir;
                    crate::dict_files::export_dict(&target, &format_c)
                });
                let (data, warnings) = tokio::time::timeout(std::time::Duration::from_secs(2), job)
                    .await
                    .map_err(|_| {
                        ControlError::Unavailable("dictionary export timed out".to_owned())
                    })?
                    .map_err(|_| ControlError::Unavailable("dictionary export failed".to_owned()))?
                    .map_err(|e| match e.code {
                        "parse" => ControlError::Unavailable("dictionary has errors".to_owned()),
                        _ => ControlError::Unavailable("dictionary export failed".to_owned()),
                    })?;
                let fd = rustix::fs::memfd_create(
                    "gorca-dict-export",
                    rustix::fs::MemfdFlags::CLOEXEC | rustix::fs::MemfdFlags::ALLOW_SEALING,
                )
                .map_err(|_| ControlError::Unavailable("memfd creation failed".to_owned()))?;
                let file = {
                    use std::io::{Seek as _, Write as _};
                    let mut file = std::fs::File::from(fd);
                    file.write_all(&data)
                        .map_err(|_| ControlError::Unavailable("export write failed".to_owned()))?;
                    file.seek(std::io::SeekFrom::Start(0))
                        .map_err(|_| ControlError::Unavailable("export seek failed".to_owned()))?;
                    let _ = rustix::fs::fcntl_add_seals(
                        &file,
                        rustix::fs::SealFlags::SEAL
                            | rustix::fs::SealFlags::SHRINK
                            | rustix::fs::SealFlags::GROW
                            | rustix::fs::SealFlags::WRITE,
                    );
                    file
                };
                let out_fd: std::os::fd::OwnedFd = file.into();
                let lang = st.lang("");
                let diags = warnings
                    .into_iter()
                    .map(|w| diag_wire(ctl::warning_diag(lang, w.code, w.path)))
                    .collect();
                Ok((OwnedFd::from(out_fd), diags))
            })
            .await
    }

    #[zbus(out_args("result"))]
    async fn preview(
        &self,
        #[zbus(header)] header: Header<'_>,
        text: String,
        lang: String,
        app: String,
    ) -> Result<String, ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::READ, |st| async move {
                check_bytes(&text, MAX_PREVIEW_BYTES, "preview text")?;
                check_lang(&lang)?;
                check_scalars(&app, MAX_NAME_SCALARS, "app name")?;
                Ok(preview_transform(&st, &text, &lang, &app))
            })
            .await
    }
}

/// `org.gorca.Control1.Symbols`.
#[derive(Debug)]
pub struct SymbolsIface {
    pub(super) state: Arc<ControlState>,
}

#[zbus::interface(name = "org.gorca.Control1.Symbols")]
impl SymbolsIface {
    #[zbus(out_args("symbols"))]
    async fn list(
        &self,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<Vec<SymInfoWire>, ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::READ, |st| async move {
                Ok(st.symbols_list())
            })
            .await
    }

    #[zbus(out_args("rules", "total"))]
    async fn rules(
        &self,
        #[zbus(header)] header: Header<'_>,
        tag: String,
        offset: u32,
        limit: u32,
    ) -> Result<(Vec<SymRuleWire>, u32), ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::READ, |st| async move {
                check_bytes(&tag, 128, "symbol tag")?;
                check_page(offset, limit)?;
                let info = st
                    .symbols_list()
                    .into_iter()
                    .find(|s| s.tag == tag)
                    .ok_or_else(|| ControlError::NotFound("unknown symbol tag".to_owned()))?;
                let dir = config_dir(&st);
                let tag_c = tag.clone();
                let job = tokio::task::spawn_blocking(move || {
                    if info.shipped {
                        crate::dict_files::symbol_rules(&tag_c, &dir).unwrap_or_default()
                    } else {
                        let path = std::path::PathBuf::from(&info.path);
                        let text = match crate::dict_cli::read_checked(
                            &path,
                            crate::dict_files::MAX_DATA_BYTES,
                            true,
                        ) {
                            Ok(Some(t)) => t,
                            _ => String::new(),
                        };
                        // Parse from the file's own text (covers extension tables too).
                        let mut out = Vec::new();
                        for line in text.lines() {
                            let trimmed = line.trim();
                            if trimmed.is_empty()
                                || trimmed.starts_with('#')
                                || trimmed == "symbols:"
                                || trimmed == "complexSymbols:"
                            {
                                continue;
                            }
                            let mut f = line.split('\t');
                            let Some(k) = f.next() else { continue };
                            let Some(n) = f.next() else { continue };
                            out.push(SymRuleWire {
                                id: u32::try_from(out.len() + 1).unwrap_or(u32::MAX),
                                key: k.to_owned(),
                                name: n.to_owned(),
                                level: f.next().unwrap_or("all").to_owned(),
                                preserve: f.next().unwrap_or("never").to_owned(),
                            });
                        }
                        out
                    }
                });
                let rules = tokio::time::timeout(std::time::Duration::from_millis(250), job)
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .unwrap_or_default();
                let total = u32::try_from(rules.len()).unwrap_or(u32::MAX);
                let start = usize::try_from(offset)
                    .unwrap_or(usize::MAX)
                    .min(rules.len());
                let take = usize::try_from(limit).unwrap_or(0);
                Ok((rules.into_iter().skip(start).take(take).collect(), total))
            })
            .await
    }

    #[zbus(out_args("rule_id", "diags"))]
    async fn put_rule(
        &self,
        #[zbus(header)] header: Header<'_>,
        tag: String,
        rule: HashMap<String, OwnedValue>,
    ) -> Result<(u32, Vec<DiagWire>), ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::MUTATE, |st| async move {
                st.require_not_safe_mode()?;
                check_bytes(&tag, 128, "symbol tag")?;
                let lang = st.lang("");
                if let Err(r) = validate_sym_rule(&rule) {
                    return Ok((0, err_diags(lang, &r, &tag)));
                }
                if !st.symbols_list().iter().any(|s| s.tag == tag) {
                    return Err(ControlError::NotFound("unknown symbol tag".to_owned()));
                }
                let parsed = match crate::dict_files::sym_rule_from_map(&rule) {
                    Ok(r) => r,
                    Err(e) => {
                        let r = match e.code {
                            "wrong-type" => ControlRefusal::WrongType,
                            _ => ControlRefusal::Parse,
                        };
                        return Ok((0, err_diags(lang, &r, &tag)));
                    }
                };
                let res = st
                    .content(|reply| crate::content::ContentEdit::SymPutRule {
                        tag: tag.clone(),
                        rule: parsed,
                        reply,
                    })
                    .await?;
                Ok(content_result_pair(lang, res, &tag))
            })
            .await
    }

    #[zbus(out_args("diags"))]
    async fn delete_rule(
        &self,
        #[zbus(header)] header: Header<'_>,
        tag: String,
        rule_id: u32,
    ) -> Result<Vec<DiagWire>, ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::MUTATE, |st| async move {
                st.require_not_safe_mode()?;
                check_bytes(&tag, 128, "symbol tag")?;
                let lang = st.lang("");
                if !st.symbols_list().iter().any(|s| s.tag == tag) {
                    return Err(ControlError::NotFound("unknown symbol tag".to_owned()));
                }
                let res = st
                    .content(|reply| crate::content::ContentEdit::SymDeleteRule {
                        tag: tag.clone(),
                        rule_id,
                        reply,
                    })
                    .await?;
                Ok(content_diags(lang, res, &tag))
            })
            .await
    }

    #[zbus(out_args("applied", "imported", "skipped", "diags"))]
    async fn import(
        &self,
        #[zbus(header)] header: Header<'_>,
        tag: String,
        format: String,
        fd: OwnedFd,
    ) -> Result<(bool, u32, u32, Vec<DiagWire>), ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::MUTATE_FILE, |st| async move {
                st.require_not_safe_mode()?;
                check_bytes(&tag, 128, "symbol tag")?;
                check_bytes(&format, 16, "format")?;
                if format != "nvda" && format != "orca" {
                    return Err(ControlError::Invalid("unknown symbol format".to_owned()));
                }
                if !st.symbols_list().iter().any(|s| s.tag == tag) {
                    return Err(ControlError::NotFound("unknown symbol tag".to_owned()));
                }
                let lang = st.lang("");
                if format == "orca" {
                    return Ok((
                        false,
                        0,
                        0,
                        vec![diag_wire(ctl::error_diag(lang, "parse", &tag))],
                    ));
                }
                let bytes = read_fd_bytes(fd).await?;
                let res = st
                    .content(|reply| crate::content::ContentEdit::SymImport {
                        tag: tag.clone(),
                        bytes,
                        reply,
                    })
                    .await?;
                match res {
                    crate::content::ContentResult::Done(done) => {
                        let imported = done.imported;
                        let skipped = done.skipped;
                        let diags =
                            content_diags(lang, crate::content::ContentResult::Done(done), &tag);
                        Ok((true, imported, skipped, diags))
                    }
                    refused @ crate::content::ContentResult::Refused(_) => {
                        Ok((false, 0, 0, content_diags(lang, refused, &tag)))
                    }
                }
            })
            .await
    }
}

/// `org.gorca.Control1.Speech`.
#[derive(Debug)]
pub struct SpeechIface {
    pub(super) state: Arc<ControlState>,
}

#[zbus::interface(name = "org.gorca.Control1.Speech")]
impl SpeechIface {
    #[zbus(out_args("voices", "total", "complete"))]
    async fn voices(
        &self,
        #[zbus(header)] header: Header<'_>,
        lang: String,
        offset: u32,
        limit: u32,
    ) -> Result<(Vec<VoiceInfoWire>, u32, bool), ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::READ, |st| async move {
                check_bytes(&lang, MAX_LANG_BYTES, "lang")?;
                st.speech_voices(&lang, offset, limit)
            })
            .await
    }

    #[zbus(out_args("diags"))]
    async fn preview_voice(
        &self,
        #[zbus(header)] header: Header<'_>,
        voice: String,
        text: String,
    ) -> Result<Vec<DiagWire>, ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::MUTATE, |st| async move {
                check_bytes(&voice, MAX_CHORD_CMD_BYTES, "voice")?;
                check_scalars(&text, MAX_PREVIEW_VOICE_SCALARS, "preview text")?;
                st.forward_diags(ControlOp::PreviewVoice { voice, text })
                    .await
            })
            .await
    }

    #[zbus(out_args("cues"))]
    async fn cues(
        &self,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<Vec<CueInfoWire>, ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::READ, |st| async move {
                Ok(st.speech_cues())
            })
            .await
    }

    #[zbus(out_args("diags"))]
    async fn play_cue(
        &self,
        #[zbus(header)] header: Header<'_>,
        id: String,
    ) -> Result<Vec<DiagWire>, ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::MUTATE, |st| async move {
                check_bytes(&id, MAX_CHORD_CMD_BYTES, "cue id")?;
                let lang = st.lang("");
                let Some(cue) = CueId::kinds().find(|c| c.name() == id) else {
                    return Ok(vec![diag_wire(ctl::error_diag(lang, "not-found", id))]);
                };
                let audible = !st.no_cues
                    && st
                        .speech
                        .as_ref()
                        .is_some_and(|s| s.cue_support().caps().audible);
                if !audible {
                    return Ok(vec![diag_wire(ctl::error_diag(lang, "not-audible", id))]);
                }
                st.forward_diags(ControlOp::PlayCue { cue }).await
            })
            .await
    }

    #[zbus(out_args("fd"))]
    async fn open_speech_viewer(
        &self,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<OwnedFd, ControlError> {
        let state = Arc::clone(&self.state);
        let owner = header.sender().map(std::string::ToString::to_string);
        state
            .dispatch(&header, MethodSpec::VIEWER, |st| async move {
                st.viewers.open(owner.as_deref())
            })
            .await
    }
}

/// `org.gorca.Control1.Commands`.
#[derive(Debug)]
pub struct CommandsIface {
    pub(super) state: Arc<ControlState>,
}

fn content_diags(
    lang: Lang,
    res: crate::content::ContentResult,
    fallback_path: &str,
) -> Vec<DiagWire> {
    use crate::content::ContentResult;
    match res {
        ContentResult::Done(done) => done
            .warnings
            .into_iter()
            .map(|w| {
                let path = if w.path.is_empty() {
                    fallback_path.to_owned()
                } else {
                    w.path
                };
                diag_wire(ctl::warning_diag(lang, w.code, path))
            })
            .collect(),
        ContentResult::Refused(e) => {
            let path = if e.path.is_empty() {
                fallback_path.to_owned()
            } else {
                e.path
            };
            let mut d = ctl::error_diag(lang, e.code, path);
            if let Some(detail) = e.detail {
                d.message.push(':');
                d.message.push(' ');
                d.message.push_str(&detail);
            }
            vec![diag_wire(d)]
        }
    }
}

fn keymap_save_pending(st: &ControlState, lang: Lang, chord: &str) -> Option<Vec<DiagWire>> {
    if st.snapshot().deltas.base.is_empty() {
        None
    } else {
        Some(vec![diag_wire(ctl::error_diag(
            lang,
            "save-pending",
            chord,
        ))])
    }
}

pub(super) fn validate_bind(ctx: &str, chord: &str, cmd: &str) -> Result<(), ControlRefusal> {
    let Some(c) = ContextName::parse(ctx) else {
        return Err(ControlRefusal::BadChord);
    };
    ChordSpec::parse(chord).map_err(|_| ControlRefusal::BadChord)?;
    ctl::plan_keymap_bind("", c.name(), chord, cmd).map_err(|r| match r {
        ControlRefusal::Parse => ControlRefusal::Parse,
        ControlRefusal::BadChord => ControlRefusal::BadChord,
        other => other,
    })?;
    gorca_core::validate_bind_target(cmd, c).map_err(|e| match e {
        gorca_core::BindTargetError::UnknownCommand(_) => ControlRefusal::UnknownCommand,
        gorca_core::BindTargetError::ContextNotAllowed => ControlRefusal::WrongContext,
    })
}

/// Validate and submit one `Commands.Bind`. Refusals are returned before any content edit is
/// queued, so `gorca.toml` is never touched for an unknown command or a disallowed context.
pub(super) async fn bind_command(
    st: &ControlState,
    ctx: &str,
    chord: &str,
    cmd: &str,
) -> Result<Vec<DiagWire>, ControlError> {
    let lang = st.lang("");
    if let Err(r) = validate_bind(ctx, chord, cmd) {
        return Ok(err_diags(lang, &r, chord));
    }
    if let Some(diags) = keymap_save_pending(st, lang, chord) {
        return Ok(diags);
    }
    let res = st
        .content(|reply| crate::content::ContentEdit::Keymap {
            ctx: ctx.to_owned(),
            chord: chord.to_owned(),
            cmd: Some(cmd.to_owned()),
            reply,
        })
        .await?;
    Ok(content_diags(lang, res, chord))
}

#[zbus::interface(name = "org.gorca.Control1.Commands")]
impl CommandsIface {
    #[zbus(out_args("commands"))]
    async fn list(
        &self,
        #[zbus(header)] header: Header<'_>,
        lang: String,
        app: String,
    ) -> Result<Vec<CmdInfoWire>, ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::READ, |st| async move {
                check_lang(&lang)?;
                let l = st.lang(&lang);
                st.commands_list(l, &app)
            })
            .await
    }

    #[zbus(out_args("diags"))]
    async fn bind(
        &self,
        #[zbus(header)] header: Header<'_>,
        ctx: String,
        chord: String,
        cmd: String,
    ) -> Result<Vec<DiagWire>, ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::MUTATE, |st| async move {
                st.require_not_safe_mode()?;
                check_bytes(&ctx, 32, "context")?;
                check_bytes(&chord, MAX_CHORD_CMD_BYTES, "chord")?;
                check_bytes(&cmd, MAX_CHORD_CMD_BYTES, "command")?;
                bind_command(&st, &ctx, &chord, &cmd).await
            })
            .await
    }

    #[zbus(out_args("diags"))]
    async fn unbind(
        &self,
        #[zbus(header)] header: Header<'_>,
        ctx: String,
        chord: String,
    ) -> Result<Vec<DiagWire>, ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::MUTATE, |st| async move {
                st.require_not_safe_mode()?;
                check_bytes(&ctx, 32, "context")?;
                check_bytes(&chord, MAX_CHORD_CMD_BYTES, "chord")?;
                let lang = st.lang("");
                let Some(c) = ContextName::parse(&ctx) else {
                    return Ok(err_diags(lang, &ControlRefusal::BadChord, &chord));
                };
                if let Err(r) = ctl::plan_keymap_unbind("", c.name(), &chord) {
                    return Ok(err_diags(lang, &r, &chord));
                }
                if let Some(diags) = keymap_save_pending(&st, lang, &chord) {
                    return Ok(diags);
                }
                let res = st
                    .content(|reply| crate::content::ContentEdit::Keymap {
                        ctx: ctx.clone(),
                        chord: chord.clone(),
                        cmd: None,
                        reply,
                    })
                    .await?;
                Ok(content_diags(lang, res, &chord))
            })
            .await
    }
}

/// `org.gorca.Control1.Extensions`.
#[derive(Debug)]
pub struct ExtensionsIface {
    pub(super) state: Arc<ControlState>,
}

#[zbus::interface(name = "org.gorca.Control1.Extensions")]
impl ExtensionsIface {
    #[zbus(out_args("extensions"))]
    async fn list(
        &self,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<Vec<ExtInfoWire>, ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::READ, |st| async move {
                st.extensions_list().await
            })
            .await
    }

    #[zbus(out_args("diags"))]
    async fn set_enabled(
        &self,
        #[zbus(header)] header: Header<'_>,
        id: String,
        on: bool,
    ) -> Result<Vec<DiagWire>, ControlError> {
        let state = Arc::clone(&self.state);
        state
            .dispatch(&header, MethodSpec::MUTATE, |st| async move {
                st.require_not_safe_mode()?;
                check_bytes(&id, 128, "extension id")?;
                let lang = st.lang("");
                let snapshot = st.snapshot();
                if !snapshot.base.ext_schema.installed(&id) {
                    // Package ids contain dots (ADR-0031): plugins are managed by `gorca plugin`.
                    if id.contains('.') {
                        let mut d = ctl::error_diag(lang, "forbidden-layer", &id);
                        if let Some(msg) = ctl::message(lang, "settings-err-forbidden-plugin") {
                            d.message = msg;
                        }
                        return Ok(vec![diag_wire(d)]);
                    }
                    return Ok(err_diags(lang, &ControlRefusal::NotFound, &id));
                }
                let effective = ctl::effective_without_focus(&snapshot);
                let mut disabled = effective.settings.extensions.disabled.clone();
                if on {
                    disabled.retain(|d| d != &id);
                } else if !disabled.iter().any(|d| d == &id) {
                    disabled.push(id.clone());
                }
                let key = "extensions.disabled".to_owned();
                let value = Value::StrList(disabled);
                let Some(k) = gorca_config::KeyId::of("extensions", "disabled") else {
                    return Ok(err_diags(lang, &ControlRefusal::UnknownKey, &key));
                };
                let kref = KeyRef::Core(k);
                let target = ControlTarget::Global;
                if let Err(r) = ctl::plan_control_set(&snapshot, &target, &kref, value.clone()) {
                    return Ok(err_diags(lang, &r, &key));
                }
                let mut diags = st
                    .forward_diags(ControlOp::Set {
                        target: target.render(),
                        key: key.clone(),
                        value,
                    })
                    .await?;
                if !diags.iter().any(|d| d.severity == "error") {
                    diags.push(diag_wire(ctl::warning_diag(lang, "restart-required", key)));
                }
                Ok(diags)
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::{ControlError, read_fd_bounded};
    use std::io::Write as _;
    use std::time::{Duration, Instant};

    #[tokio::test]
    async fn a_never_ready_pipe_times_out_and_closes_its_fd() {
        let (read, write) =
            rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC).expect("pipe");
        let started = Instant::now();
        let err = read_fd_bounded(read, 1024, Duration::from_millis(40))
            .await
            .expect_err("the reader must time out");
        assert!(matches!(err, ControlError::Timeout(_)), "{err:?}");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "the deadline must fire promptly"
        );
        // The read end was closed with the future: writing one byte gets EPIPE, not a buffer.
        let mut writer = std::fs::File::from(write);
        let werr = writer.write_all(b"x").expect_err("the read end was closed");
        assert_eq!(werr.kind(), std::io::ErrorKind::BrokenPipe, "{werr}");
    }

    #[tokio::test]
    async fn pipe_bytes_are_read_up_to_the_limit() {
        let (read, write) =
            rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC).expect("pipe");
        let mut writer = std::fs::File::from(write);
        writer.write_all(b"hello").expect("write");
        drop(writer);
        let got = read_fd_bounded(read, 16, Duration::from_secs(1))
            .await
            .expect("read");
        assert_eq!(got, b"hello");

        let (read, write) =
            rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC).expect("pipe");
        let mut writer = std::fs::File::from(write);
        writer.write_all(b"too big").expect("write");
        drop(writer);
        let err = read_fd_bounded(read, 3, Duration::from_secs(1))
            .await
            .expect_err("over the bound");
        assert!(matches!(err, ControlError::Invalid(_)), "{err:?}");
    }
}
