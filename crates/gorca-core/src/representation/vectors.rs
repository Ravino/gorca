// SPDX-License-Identifier: GPL-3.0-or-later
//! Live eligibility adapter for the Related index (ADR-0036 §3.8, §5.2, §5.4).
//!
//! Reads the current document/mirror fields only inside the representation worker, applies the
//! existing secret marks and the core X-11 line filter, and hands a neutral
//! [`gorca_features::Candidate`] to the pure privacy policy. Redacted nodes are skipped before
//! their raw text is read. Nothing here persists or logs text, vectors or keys.

use gorca_doc::web::{NodeView, WebDoc};
use gorca_features::Candidate;
use gorca_graph::GraphMeta;
use gorca_mirror::MirrorHandle;
use gorca_mirror::MirrorRead as _;
use gorca_model::sem::{SemEntry, SemFlags, SemRole};
use gorca_model::{DocNodeId, Lookup, NodeKey, NodeSnapshot, Value};

use crate::find::SecretLines;
use crate::speakable;

/// Owned text fields of one non-redacted node, already passed through the X-11 line filter.
#[derive(Clone, Default)]
#[allow(clippy::struct_excessive_bools)] // independent X-1..X-11 policy marks for one node
pub(crate) struct RawFields {
    pub name: Option<String>,
    pub desc: Option<String>,
    pub text: Option<String>,
    pub code: Option<String>,
    pub secret: bool,
    pub password_role: bool,
    pub inside_password: bool,
    pub sensitive_app: bool,
    pub system_prompt: bool,
    pub terminal: bool,
    pub editable: bool,
}

impl std::fmt::Debug for RawFields {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let presence = |v: &Option<String>| {
            v.as_ref()
                .map_or("none", |s| if s.is_empty() { "empty" } else { "present" })
        };
        f.debug_struct("RawFields")
            .field("name", &presence(&self.name))
            .field("desc", &presence(&self.desc))
            .field("text", &presence(&self.text))
            .field("code", &presence(&self.code))
            .field("secret", &self.secret)
            .field("password_role", &self.password_role)
            .field("inside_password", &self.inside_password)
            .field("sensitive_app", &self.sensitive_app)
            .field("system_prompt", &self.system_prompt)
            .field("terminal", &self.terminal)
            .field("editable", &self.editable)
            .finish()
    }
}

/// Filter one field line by line with the core X-11 stateful filter (ADR-0002 X-11, ADR-0034
/// S-2). Secret lines are dropped whole; an all-secret field becomes `None`.
pub(crate) fn x11_clean_field(text: &str) -> Option<String> {
    if text.is_empty() {
        return None;
    }
    let mut filter = SecretLines::default();
    let mut out = String::new();
    for line in text.split('\n') {
        if filter.is_secret(line) {
            continue;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(trimmed);
    }
    (!out.is_empty()).then_some(out)
}

fn clean_opt(value: Option<&str>) -> Option<String> {
    value.and_then(x11_clean_field)
}

fn has_editable(entry: Option<&SemEntry>) -> bool {
    entry.is_some_and(|e| e.sem.flags.contains(SemFlags::EDITABLE))
}

fn doc_ancestor_secret(d: &WebDoc, node: DocNodeId) -> bool {
    let mut current = d.parent(node);
    let mut remaining = d.live_len().saturating_add(1);
    while let Some(id) = current {
        if remaining == 0 {
            break;
        }
        remaining -= 1;
        if let Some(view) = d.node(id) {
            let sem = view.sem_ref();
            let secret = speakable::node_is_secret(&view)
                || sem.is_some_and(gorca_model::redact::entry_is_secret);
            if secret {
                return true;
            }
        }
        current = d.parent(id);
    }
    false
}

fn doc_modal_ancestor(d: &WebDoc, node: DocNodeId) -> bool {
    let mut current = Some(node);
    let mut remaining = d.live_len().saturating_add(1);
    while let Some(id) = current {
        if remaining == 0 {
            break;
        }
        remaining -= 1;
        if let Some(view) = d.node(id)
            && view
                .sem_ref()
                .is_some_and(|e| e.sem.flags.contains(SemFlags::MODAL))
        {
            return true;
        }
        current = d.parent(id);
    }
    false
}

/// Extract the text fields of one document node. `leaf` is true when the node has no children
/// (only leaf text enters the text view). `meta` is the real application metadata carried by the
/// scope source; its X-5 latch and toolkit/app identity feed the privacy policy fail-closed.
pub(crate) fn raw_doc_node(
    d: &WebDoc,
    node: DocNodeId,
    leaf: bool,
    meta: GraphMeta,
) -> Option<RawFields> {
    let view: NodeView<'_> = d.node(node)?;
    let sem = view.sem_ref();
    let role = sem.map_or(view.role, |e| e.sem.role);
    let secret = speakable::secret(d, node)
        || speakable::node_is_secret(&view)
        || sem.is_some_and(gorca_model::redact::entry_is_secret);
    let password_role =
        gorca_present::is_secret_role(role) || gorca_present::is_secret_role(view.role);
    let inside_password = !password_role && doc_ancestor_secret(d, node);
    let editable = has_editable(sem);
    let name = sem.and_then(|e| e.name.as_deref()).or(view.name);
    let desc = sem.and_then(|e| e.sem.description());
    let value_text = match view.field_value() {
        Some(Value::Text(t)) => Some(t.as_ref()),
        _ => None,
    };
    let sem_text = sem
        .and_then(|e| e.sem.text.as_deref())
        .and_then(|t| t.value_text.as_deref());
    let text = if leaf {
        view.text.or(value_text).or(sem_text)
    } else {
        None
    };
    let code = if matches!(role, SemRole::Code | SemRole::Math) {
        view.text.or(value_text).or(sem_text)
    } else {
        None
    };
    Some(RawFields {
        name: clean_opt(name),
        desc: clean_opt(desc),
        text: clean_opt(text),
        code: clean_opt(code),
        secret,
        password_role,
        inside_password,
        sensitive_app: meta.app_sensitive,
        system_prompt: secret && doc_modal_ancestor(d, node),
        terminal: role == SemRole::Terminal || view.role == SemRole::Terminal,
        editable,
    })
}

fn mirror_ancestor_secret(handle: &MirrorHandle, snap: &NodeSnapshot) -> bool {
    let mut current = snap.parent();
    let mut remaining = 1024usize;
    while let Some(key) = current {
        if remaining == 0 {
            break;
        }
        remaining -= 1;
        let Lookup::Hit(parent) = handle.get(key) else {
            break;
        };
        if parent.is_sensitive() || parent.forced_secret() {
            return true;
        }
        if let Some(entry) = parent.sem().entry.as_deref()
            && gorca_model::redact::entry_is_secret(entry)
        {
            return true;
        }
        current = parent.parent();
    }
    false
}

fn mirror_modal_ancestor(handle: &MirrorHandle, snap: &NodeSnapshot) -> bool {
    if snap
        .sem()
        .entry
        .as_ref()
        .is_some_and(|e| e.sem.flags.contains(SemFlags::MODAL))
    {
        return true;
    }
    let mut current = snap.parent();
    let mut remaining = 1024usize;
    while let Some(key) = current {
        if remaining == 0 {
            break;
        }
        remaining -= 1;
        let Lookup::Hit(parent) = handle.get(key) else {
            break;
        };
        if parent
            .sem()
            .entry
            .as_ref()
            .is_some_and(|e| e.sem.flags.contains(SemFlags::MODAL))
        {
            return true;
        }
        current = parent.parent();
    }
    false
}

/// Extract the text fields of one mirror node. `leaf` is true when the node has no children.
pub(crate) fn raw_mirror_node(
    handle: &MirrorHandle,
    key: NodeKey,
    leaf: bool,
) -> Option<RawFields> {
    let Lookup::Hit(snap) = handle.get(key) else {
        return None;
    };
    let fallback = SemEntry {
        name: snap.name().clone(),
        ..SemEntry::default()
    };
    let provisional;
    let entry: &SemEntry = if let Some(e) = &snap.sem().entry {
        e
    } else if let Some(r) = &snap.sem().rec {
        provisional = r.provisional_entry();
        &provisional
    } else {
        &fallback
    };
    let role = entry.sem.role;
    let meta = handle.graph_meta();
    let secret =
        snap.is_sensitive() || snap.forced_secret() || gorca_model::redact::entry_is_secret(entry);
    let password_role = gorca_present::is_secret_role(role);
    let inside_password = !password_role && mirror_ancestor_secret(handle, &snap);
    let name = entry.name.as_deref().or_else(|| snap.name().as_deref());
    let desc = entry
        .sem
        .description()
        .or_else(|| snap.description().as_deref());
    let value_text = match snap.value() {
        Some(Value::Text(t)) => Some(t.as_ref()),
        _ => None,
    };
    let sem_text = entry
        .sem
        .text
        .as_deref()
        .and_then(|t| t.value_text.as_deref());
    let text = if leaf { value_text.or(sem_text) } else { None };
    let code = if matches!(role, SemRole::Code | SemRole::Math) {
        value_text.or(sem_text)
    } else {
        None
    };
    Some(RawFields {
        name: clean_opt(name),
        desc: clean_opt(desc),
        text: clean_opt(text),
        code: clean_opt(code),
        secret,
        password_role,
        inside_password,
        sensitive_app: meta.app_sensitive,
        system_prompt: secret && mirror_modal_ancestor(handle, &snap),
        terminal: role == SemRole::Terminal,
        editable: entry.sem.flags.contains(SemFlags::EDITABLE),
    })
}

/// Build the neutral candidate view handed to the pure privacy policy. The graph's
/// `NodeFeatures` supply structural fields and the packed editable bit; `editable_ancestor`
/// comes from the precomputed parent map.
#[allow(clippy::too_many_arguments)]
pub(crate) fn candidate_view<'a>(
    features: &gorca_graph::NodeFeatures,
    raw: Option<&'a RawFields>,
    editable_ancestor: bool,
) -> Candidate<'a> {
    Candidate {
        role: features.role,
        flags: features.flags,
        depth: features.depth,
        children: features.child_count,
        app_class: features.app_class,
        bounds: features.bounds,
        name: raw.and_then(|r| r.name.as_deref()),
        desc: raw.and_then(|r| r.desc.as_deref()),
        text: raw.and_then(|r| r.text.as_deref()),
        code: raw.and_then(|r| r.code.as_deref()),
        secret: raw.is_some_and(|r| r.secret) || features.redacted,
        password_role: raw.is_some_and(|r| r.password_role),
        inside_password: raw.is_some_and(|r| r.inside_password),
        sensitive_app: raw.is_some_and(|r| r.sensitive_app),
        system_prompt: raw.is_some_and(|r| r.system_prompt),
        redacted: features.redacted,
        editable: raw.is_some_and(|r| r.editable) || (features.flags & (1 << 12)) != 0,
        editable_ancestor,
        terminal: raw.is_some_and(|r| r.terminal),
        unknown: raw.is_none(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_fields_debug_reports_presence_not_text() {
        let raw = RawFields {
            name: Some("name-canary".to_owned()),
            desc: Some("desc-canary".to_owned()),
            text: Some("text-canary".to_owned()),
            code: Some("code-canary".to_owned()),
            secret: true,
            password_role: false,
            inside_password: false,
            sensitive_app: false,
            system_prompt: false,
            terminal: false,
            editable: true,
        };
        let debug = format!("{raw:?}");
        assert!(debug.contains("RawFields"));
        assert!(debug.contains("present"));
        for canary in ["name-canary", "desc-canary", "text-canary", "code-canary"] {
            assert!(!debug.contains(canary), "Debug leaked {canary}: {debug}");
        }
    }
}
