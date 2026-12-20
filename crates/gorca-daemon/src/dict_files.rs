// SPDX-License-Identifier: GPL-3.0-or-later
//! Dictionary and symbol content operations for Control1 (ADR-0011 §2.3, ADR-0017): index
//! building for the read view, rule listing, and the file edits the config task serializes.
//! Every write reuses the M13 helpers (`dict_cli`): exclusive lock, hash guard, atomic
//! replace (0600, symlink refused), compile and silence guard on the whole candidate layer.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use gorca_config::profiles::ExtContribution;
use gorca_speech::dict::{Rule, RuleKind};
use gorca_speech::normalize_tag;
use gorca_speech::symbols::SymbolLayers;

use crate::content::{ContentDiag, ContentDone, ContentError};
use crate::control::wire::{DictInfoWire, RuleWire, SymInfoWire, SymRuleWire};
use crate::dict_cli::{
    self, DictError, TargetKind, build_candidate, edit_locked_with, export_nvda, export_orca,
    parse_doc, parse_import_rules, parse_rules_text, remove_rule_table, validate_dict_text,
    validate_single_rule,
};
use crate::dict_load::{TextRaw, declared_voice};

/// Cap for dictionary/symbol data files (ADR-0017 DF-2).
pub(crate) const MAX_DATA_BYTES: usize = dict_cli::MAX_DATA_BYTES;
/// Cap for an import source (ADR-0011 §2.3).
pub(crate) const MAX_IMPORT_BYTES: usize = 4 * 1024 * 1024;
/// Cap for an exported dictionary (ADR-0011 §2.3).
#[allow(dead_code)]
pub(crate) const MAX_EXPORT_BYTES: usize = 4 * 1024 * 1024;

fn content_err(e: &DictError, path: &str) -> ContentError {
    match e {
        DictError::Changed => ContentError::new("disk-changed", path),
        DictError::Symlink(_) | DictError::Io { .. } => ContentError::new("io", path),
        DictError::Msg(m) => {
            let code = if m.contains("silence_guard") || m.contains("silence guard") {
                "silence-guard"
            } else if m.contains("file too large")
                || m.contains("file_too_large")
                || m.contains("not UTF-8")
                || m.contains("not a regular file")
            {
                "io"
            } else if m.contains("rejected") || m.contains("rule rejected") {
                "rejected-rule"
            } else {
                "parse"
            };
            ContentError::new(code, path).with_detail(m.lines().next().unwrap_or("").to_owned())
        }
    }
}

fn rules_of_kind(kind: TargetKind, text: &str, label: &str) -> Vec<Rule> {
    parse_rules_text(kind, text, label).rules
}

fn count_symbol_lines(text: &str) -> u32 {
    u32::try_from(
        text.lines()
            .filter(|l| {
                let t = l.trim();
                !t.is_empty() && !t.starts_with('#') && t != "symbols:" && t != "complexSymbols:"
            })
            .count(),
    )
    .unwrap_or(u32::MAX)
}

/// Build the `Dictionaries.List` and `Symbols.List` rows for the config task's read view.
pub(crate) fn build_index(
    config_dir: Option<&Path>,
    ext_dir: Option<&Path>,
    raw: &TextRaw,
    pfiles: &[(String, String)],
    exts: &[ExtContribution],
) -> (Vec<DictInfoWire>, Vec<SymInfoWire>) {
    let dir = config_dir.unwrap_or_else(|| Path::new(""));
    let dict_dir = dir.join("dictionaries");
    let mut dicts: Vec<DictInfoWire> = Vec::new();
    let default_path = dict_dir.join("default.toml");
    let default_label = default_path.display().to_string();
    let default_rules = raw.default.as_ref().map_or(0, |f| {
        u32::try_from(rules_of_kind(TargetKind::Dict, &f.text, &default_label).len())
            .unwrap_or(u32::MAX)
    });
    dicts.push(DictInfoWire {
        id: "default".to_owned(),
        kind: "default".to_owned(),
        path: default_label,
        rules: default_rules,
        writable: true,
        active: true,
        diags: Vec::new(),
    });
    dicts.push(DictInfoWire {
        id: "temporary".to_owned(),
        kind: "temporary".to_owned(),
        path: String::new(),
        rules: 0,
        writable: true,
        active: true,
        diags: Vec::new(),
    });
    for v in &raw.voices {
        let stem = Path::new(&v.name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let stem = stem.strip_prefix("voice-").unwrap_or(stem);
        if !crate::dict_load::safe_voice_file_id(stem) {
            continue;
        }
        let id = match declared_voice(&v.text) {
            Ok(Some(v)) => v,
            Ok(None) => stem.to_owned(),
            Err(_) => continue,
        };
        let path = dict_dir.join(&v.name);
        let label = path.display().to_string();
        let rules = u32::try_from(rules_of_kind(TargetKind::Dict, &v.text, &label).len())
            .unwrap_or(u32::MAX);
        dicts.push(DictInfoWire {
            id: format!("voice:{id}"),
            kind: "voice".to_owned(),
            path: label,
            rules,
            writable: true,
            active: true,
            diags: Vec::new(),
        });
    }
    for (name, text) in pfiles {
        let Some(stem) = Path::new(name).file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if stem.is_empty() {
            continue;
        }
        let path = dir.join("profiles").join(name);
        let label = path.display().to_string();
        let rules = u32::try_from(rules_of_kind(TargetKind::Profile, text, &label).len())
            .unwrap_or(u32::MAX);
        dicts.push(DictInfoWire {
            id: format!("profile:{stem}"),
            kind: "profile".to_owned(),
            path: label,
            rules,
            writable: true,
            active: true,
            diags: Vec::new(),
        });
    }
    for f in &raw.ext_dicts {
        let label = format!("{}/{}", f.ext_id, f.file);
        let rules = f.text.as_deref().map_or(0, |t| {
            u32::try_from(rules_of_kind(TargetKind::Dict, t, &label).len()).unwrap_or(u32::MAX)
        });
        let path = ext_base(ext_dir, exts, &f.ext_id, &f.file);
        dicts.push(DictInfoWire {
            id: format!("ext:{}:{}", f.ext_id, f.file),
            kind: "extension".to_owned(),
            path,
            rules,
            writable: false,
            active: true,
            diags: f
                .error
                .as_ref()
                .map(|e| {
                    vec![crate::control::wire::DiagWire {
                        code: "parse".to_owned(),
                        severity: "error".to_owned(),
                        path: format!("ext:{}:{}", f.ext_id, f.file),
                        message: e.clone(),
                    }]
                })
                .unwrap_or_default(),
        });
    }

    let mut symbols: Vec<SymInfoWire> = Vec::new();
    let user: HashMap<String, (String, String)> = raw
        .user_symbols
        .iter()
        .filter_map(|f| {
            let tag = crate::dict_cli::symbol_tag_of_name(&f.name)?;
            Some((tag, (f.name.clone(), f.text.clone())))
        })
        .collect();
    for tag in ["en", "ru"] {
        let layer = SymbolLayers::shipped_only()
            .shipped
            .into_iter()
            .find(|l| l.tag == tag);
        if let Some((name, text)) = user.get(tag) {
            let path = dir.join(name).display().to_string();
            symbols.push(SymInfoWire {
                tag: tag.to_owned(),
                path,
                rules: count_symbol_lines(text),
                writable: true,
                shipped: false,
            });
        } else if let Some(layer) = layer {
            symbols.push(SymInfoWire {
                tag: tag.to_owned(),
                path: format!("shipped:{tag}"),
                rules: count_symbol_lines(&layer.text),
                writable: false,
                shipped: true,
            });
        }
    }
    for (tag, (name, text)) in user {
        if tag == "en" || tag == "ru" {
            continue;
        }
        let path = dir.join(&name).display().to_string();
        symbols.push(SymInfoWire {
            tag,
            path,
            rules: count_symbol_lines(&text),
            writable: true,
            shipped: false,
        });
    }
    for f in &raw.ext_symbols {
        let tag = Path::new(&f.file)
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(normalize_tag)
            .map_or_else(|| f.ext_id.clone(), |t| t.to_string());
        if symbols.iter().any(|s| s.tag == tag) {
            continue;
        }
        symbols.push(SymInfoWire {
            tag,
            path: ext_base(ext_dir, exts, &f.ext_id, &f.file),
            rules: f.text.as_deref().map_or(0, count_symbol_lines),
            writable: false,
            shipped: false,
        });
    }
    (dicts, symbols)
}

fn ext_base(ext_dir: Option<&Path>, exts: &[ExtContribution], ext_id: &str, file: &str) -> String {
    let Some(dir) = ext_dir else {
        return format!("{ext_id}/{file}");
    };
    let base = exts
        .iter()
        .find(|c| c.id == ext_id)
        .and_then(|c| Path::new(&c.source).parent().map(Path::to_path_buf))
        .unwrap_or_default();
    dir.join(base).join(file).display().to_string()
}

/// Resolve one dictionary id to its file target. `temporary` has no file.
pub(crate) struct DictTarget {
    pub id: String,
    pub kind: TargetKind,
    pub path: PathBuf,
    pub label: String,
    pub writable: bool,
    pub profile: bool,
    pub voice: Option<String>,
}

pub(crate) fn resolve_dict_target(
    id: &str,
    config_dir: &Path,
    ext_dir: Option<&Path>,
    exts: &[ExtContribution],
) -> Result<DictTarget, ContentError> {
    if id == "temporary" {
        return Err(ContentError::new("unavailable", "temporary")
            .with_detail("temporary layer is not file-backed"));
    }
    if let Some(rest) = id.strip_prefix("ext:") {
        let Some((ext_id, file)) = rest.split_once(':') else {
            return Err(ContentError::new("not-found", id));
        };
        let path = PathBuf::from(ext_base(ext_dir, exts, ext_id, file));
        return Ok(DictTarget {
            id: id.to_owned(),
            kind: TargetKind::Dict,
            label: path.display().to_string(),
            path,
            writable: false,
            profile: false,
            voice: None,
        });
    }
    let target = dict_cli::resolve_target(id, config_dir).map_err(|e| match e {
        DictError::Msg(m) if m.contains("unknown target") => ContentError::new("not-found", id),
        other => content_err(&other, id),
    })?;
    if target.kind == TargetKind::Symbols {
        return Err(ContentError::new("not-found", id));
    }
    let profile = target.kind == TargetKind::Profile;
    let voice = if id.starts_with("voice:") {
        target.id.clone()
    } else {
        None
    };
    Ok(DictTarget {
        id: id.to_owned(),
        kind: target.kind,
        path: target.path,
        label: target.label,
        writable: true,
        profile,
        voice,
    })
}

/// `Dictionaries.Rules`: parse the current file and list its rules.
#[allow(dead_code)]
pub(crate) fn dictionary_rules(
    id: &str,
    config_dir: &Path,
    ext_dir: Option<&Path>,
    exts: &[ExtContribution],
) -> Result<Vec<Rule>, ContentError> {
    if id == "temporary" {
        return Ok(Vec::new());
    }
    let target = resolve_dict_target(id, config_dir, ext_dir, exts)?;
    let text = read_target(&target)?;
    Ok(rules_of_kind(target.kind, &text, &target.label))
}

fn read_target(target: &DictTarget) -> Result<String, ContentError> {
    match dict_cli::read_checked(&target.path, MAX_DATA_BYTES, true) {
        Ok(Some(t)) if t.len() > MAX_DATA_BYTES => {
            Err(ContentError::new("io", target.label.clone()))
        }
        Ok(Some(t)) => Ok(t),
        Ok(None) => {
            if target.profile {
                Err(ContentError::new("not-found", target.id.clone()))
            } else {
                Ok(String::new())
            }
        }
        Err(e) => Err(content_err(&e, &target.id)),
    }
}

pub(crate) fn rule_to_wire(r: &Rule) -> RuleWire {
    RuleWire {
        id: r.id,
        match_kind: r.kind.as_str().to_owned(),
        pattern: r.pattern.clone(),
        replace: r.replace.clone(),
        case_sensitive: r.case,
        lang: r.lang_label().to_owned(),
    }
}

/// Parse one Control1 `a{sv}` rule map into a dictionary rule (ADR-0011 §2.3).
pub(crate) fn rule_from_map(
    map: &HashMap<String, zbus::zvariant::OwnedValue>,
) -> Result<Rule, ContentError> {
    let get_str = |key: &str| -> Result<Option<String>, ContentError> {
        match map.get(key) {
            None => Ok(None),
            Some(v) => String::try_from(
                v.try_clone()
                    .map_err(|_| ContentError::new("wrong-type", "-"))?,
            )
            .map(Some)
            .map_err(|_| ContentError::new("wrong-type", "-")),
        }
    };
    let kind_s = get_str("match")?.unwrap_or_else(|| "anywhere".to_owned());
    let kind = RuleKind::parse(&kind_s)
        .ok_or_else(|| ContentError::new("parse", kind_s.clone()).with_detail("bad match type"))?;
    let pattern = get_str("pattern")?
        .ok_or_else(|| ContentError::new("parse", "-").with_detail("missing pattern"))?;
    let replace = get_str("replace")?
        .ok_or_else(|| ContentError::new("parse", "-").with_detail("missing replace"))?;
    let case = match map.get("case") {
        None => false,
        Some(v) => bool::try_from(v).map_err(|_| ContentError::new("wrong-type", "-"))?,
    };
    let lang = match get_str("lang")?.as_deref() {
        None | Some("" | "*") => None,
        Some(t) => match normalize_tag(t) {
            Some(n) => Some(n.to_string()),
            None => return Err(ContentError::new("parse", t).with_detail("bad lang")),
        },
    };
    Ok(Rule {
        id: 1,
        kind,
        pattern,
        replace,
        case,
        lang,
    })
}

fn next_rule_id(rules: &[Rule]) -> u32 {
    rules
        .iter()
        .map(|r| r.id)
        .max()
        .unwrap_or(0)
        .saturating_add(1)
        .max(1)
}

/// `Dictionaries.PutRule`: append a validated rule to the target file.
pub(crate) fn put_dict_rule(
    target: &DictTarget,
    rule: &Rule,
    settings_path: Option<&Path>,
) -> Result<(u32, ContentDone), ContentError> {
    validate_single_rule(rule)
        .map_err(|why| ContentError::new("rejected-rule", target.id.clone()).with_detail(why))?;
    let kind = target.kind;
    let label = target.label.clone();
    let voice = target.voice.clone();
    let lock_on = if target.profile { settings_path } else { None };
    let id_for_err = target.id.clone();
    let out = edit_locked_with(&target.path, lock_on, target.profile, false, &|current| {
        let existing = rules_of_kind(kind, current, &label);
        let next = next_rule_id(&existing);
        let mut rule = rule.clone();
        rule.id = next;
        let candidate = build_candidate(
            kind,
            current,
            &label,
            voice.as_deref(),
            std::slice::from_ref(&rule),
            None,
        )?;
        let warnings = validate_dict_text(kind, &candidate, &label)?;
        let warnings = warnings
            .into_iter()
            .map(|w| ContentDiag {
                code: if w.contains("silence") {
                    "silence-guard"
                } else {
                    "parse"
                },
                path: target.id.clone(),
            })
            .collect::<Vec<_>>();
        // The response carries the new id through ContentDone; warnings ride along.
        Ok((candidate, (next, warnings)))
    });
    match out {
        Ok((rule_id, warnings)) => Ok((
            rule_id,
            ContentDone {
                rule_id: Some(rule_id),
                warnings,
                ..ContentDone::default()
            },
        )),
        Err(e) => Err(content_err(&e, &id_for_err)),
    }
}

/// `Dictionaries.DeleteRule`: remove the rule with `rule_id` from the target file.
pub(crate) fn delete_dict_rule(
    target: &DictTarget,
    rule_id: u32,
    settings_path: Option<&Path>,
) -> Result<ContentDone, ContentError> {
    let kind = target.kind;
    let label = target.label.clone();
    let profile = target.profile;
    let lock_on = if profile { settings_path } else { None };
    let id_for_err = target.id.clone();
    let out = edit_locked_with(&target.path, lock_on, profile, false, &|current| {
        let rules = rules_of_kind(kind, current, &label);
        let Some(rule) = rules.iter().find(|r| r.id == rule_id) else {
            return Err(DictError::Msg(format!(
                "{}: no rule with id {rule_id}",
                target.id
            )));
        };
        let mut doc = parse_doc(current, &label)?;
        if !remove_rule_table(&mut doc, profile, rule) {
            return Err(DictError::Msg(format!(
                "{}: the matching rule table could not be located",
                target.id
            )));
        }
        let candidate = doc.to_string();
        validate_dict_text(kind, &candidate, &label)?;
        Ok((candidate, ()))
    });
    match out {
        Ok(()) => Ok(ContentDone::default()),
        Err(e) => Err(content_err(&e, &id_for_err)),
    }
}

/// `Dictionaries.Export`: serialize the current target in NVDA or Orca format.
pub(crate) fn export_dict(
    target: &DictTarget,
    format: &str,
) -> Result<(Vec<u8>, Vec<ContentDiag>), ContentError> {
    let text = read_target(target)?;
    let parsed = parse_rules_text(target.kind, &text, &target.label);
    if parsed.has_errors() {
        return Err(ContentError::new("parse", target.id.clone()));
    }
    let (data, _omitted, diags) = match format {
        "nvda" => export_nvda(&parsed.rules),
        "orca" => export_orca(&parsed.rules),
        _ => return Err(ContentError::new("parse", target.id.clone())),
    };
    if data.len() > MAX_EXPORT_BYTES {
        return Err(ContentError::new("io", target.id.clone()));
    }
    let warnings = diags
        .into_iter()
        .map(|_| ContentDiag {
            code: "parse",
            path: target.id.clone(),
        })
        .collect();
    Ok((data.into_bytes(), warnings))
}

/// `Dictionaries.Import`: parse the whole source (NVDA or Orca), validate the whole candidate
/// layer and write it; any error leaves the target untouched (IM-5).
pub(crate) fn import_dict(
    target: &DictTarget,
    format: &str,
    bytes: &[u8],
    lang: Option<&str>,
    settings_path: Option<&Path>,
) -> Result<ContentDone, ContentError> {
    if bytes.len() > MAX_IMPORT_BYTES {
        return Err(ContentError::new("io", target.id.clone()).with_detail("import exceeds 4 MiB"));
    }
    let source = std::str::from_utf8(bytes)
        .map_err(|_| ContentError::new("parse", target.id.clone()).with_detail("not UTF-8"))?;
    let format = match format {
        "nvda" => crate::cli::DictFormat::Nvda,
        "orca" => crate::cli::DictFormat::Orca,
        _ => {
            return Err(ContentError::new("parse", target.id.clone()).with_detail("unknown format"));
        }
    };
    let parsed = parse_import_rules(format, source, lang, &target.id).map_err(|why| {
        ContentError::new("parse", target.id.clone())
            .with_detail(why.lines().next().unwrap_or("").to_owned())
    })?;
    if parsed.skipped > 0 || parsed.rejected > 0 || parsed.rules.is_empty() {
        return Err(
            ContentError::new("rejected-rule", target.id.clone()).with_detail(format!(
                "{} skipped, {} rejected",
                parsed.skipped, parsed.rejected
            )),
        );
    }
    let rules = parsed.rules.clone();
    let imported = u32::try_from(rules.len()).unwrap_or(u32::MAX);
    let skipped = u32::try_from(parsed.skipped).unwrap_or(u32::MAX);
    let kind = target.kind;
    let label = target.label.clone();
    let voice = target.voice.clone();
    let lock_on = if target.profile { settings_path } else { None };
    let id_for_err = target.id.clone();
    let comment = match format {
        crate::cli::DictFormat::Nvda => Some("# imported from nvda"),
        crate::cli::DictFormat::Orca => Some("# imported from orca"),
    };
    let out = edit_locked_with(&target.path, lock_on, target.profile, false, &|current| {
        let candidate = build_candidate(kind, current, &label, voice.as_deref(), &rules, comment)?;
        validate_dict_text(kind, &candidate, &label)?;
        Ok((candidate, ()))
    });
    match out {
        Ok(()) => Ok(ContentDone {
            imported,
            skipped,
            ..ContentDone::default()
        }),
        Err(e) => Err(content_err(&e, &id_for_err)),
    }
}

fn dict_err_from_content(e: ContentError) -> DictError {
    match e.code {
        "io" => DictError::Msg("file operation failed".to_owned()),
        _ => DictError::Msg(format!(
            "rejected: {}",
            e.detail.unwrap_or_else(|| "invalid symbol rule".to_owned())
        )),
    }
}

// ---- symbols -------------------------------------------------------------------------------

fn parse_sym_rules_from_text(text: &str) -> Vec<SymRuleWire> {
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
        let mut fields = line.split('\t');
        let Some(key) = fields.next() else { continue };
        let Some(name) = fields.next() else { continue };
        let level = fields.next().unwrap_or("all");
        let preserve = fields.next().unwrap_or("never");
        out.push(SymRuleWire {
            id: u32::try_from(out.len() + 1).unwrap_or(u32::MAX),
            key: key.to_owned(),
            name: name.to_owned(),
            level: level.to_owned(),
            preserve: preserve.to_owned(),
        });
    }
    out
}

fn shipped_symbol_text(tag: &str) -> Option<String> {
    SymbolLayers::shipped_only()
        .shipped
        .into_iter()
        .find(|l| l.tag == tag)
        .map(|l| l.text)
}

fn user_symbol_path(config_dir: &Path, tag: &str) -> PathBuf {
    config_dir.join(format!("symbols-{tag}.dic"))
}

/// Whether `tag` is a shipped table without a user override (read-only).
pub(crate) fn symbol_writable(config_dir: &Path, tag: &str) -> (PathBuf, bool, Option<String>) {
    let path = user_symbol_path(config_dir, tag);
    if path.exists() {
        return (path, true, None);
    }
    if let Some(text) = shipped_symbol_text(tag) {
        return (path, false, Some(text));
    }
    (path, true, None)
}

/// `Symbols.Rules`: tab-format rows of the shipped or user table.
pub(crate) fn symbol_rules(tag: &str, config_dir: &Path) -> Result<Vec<SymRuleWire>, ContentError> {
    let (path, writable, shipped) = symbol_writable(config_dir, tag);
    if writable || shipped.is_none() {
        let text = match dict_cli::read_checked(&path, MAX_DATA_BYTES, true) {
            Ok(Some(t)) => t,
            Ok(None) => {
                if shipped.is_none() {
                    return Err(ContentError::new("not-found", tag));
                }
                String::new()
            }
            Err(e) => return Err(content_err(&e, tag)),
        };
        return Ok(parse_sym_rules_from_text(&text));
    }
    Ok(parse_sym_rules_from_text(shipped.as_deref().unwrap_or("")))
}

/// Validate a session-only temporary dictionary rule list (TOML candidate, compile and
/// silence guard) without touching any file.
pub(crate) fn validate_temp_rules(rules: &[Rule]) -> Result<(), ContentError> {
    let text = build_candidate(TargetKind::Dict, "", "temporary", None, rules, None)
        .map_err(|e| content_err(&e, "temporary"))?;
    validate_dict_text(TargetKind::Dict, &text, "temporary")
        .map(|_| ())
        .map_err(|e| content_err(&e, "temporary"))
}

/// One Control1 `a{sv}` symbol rule map.
pub(crate) fn sym_rule_from_map(
    map: &HashMap<String, zbus::zvariant::OwnedValue>,
) -> Result<SymRuleWire, ContentError> {
    let get = |key: &str| -> Result<Option<String>, ContentError> {
        match map.get(key) {
            None => Ok(None),
            Some(v) => String::try_from(
                v.try_clone()
                    .map_err(|_| ContentError::new("wrong-type", "-"))?,
            )
            .map(Some)
            .map_err(|_| ContentError::new("wrong-type", "-")),
        }
    };
    let key =
        get("key")?.ok_or_else(|| ContentError::new("parse", "-").with_detail("missing key"))?;
    let name =
        get("name")?.ok_or_else(|| ContentError::new("parse", "-").with_detail("missing name"))?;
    let level = get("level")?.unwrap_or_else(|| "all".to_owned());
    let preserve = get("preserve")?.unwrap_or_else(|| "never".to_owned());
    if key.is_empty() || key.contains(['\t', '\n', '\r']) || name.contains(['\t', '\n', '\r']) {
        return Err(ContentError::new("rejected-rule", "-").with_detail("bad symbol key or name"));
    }
    if !matches!(level.as_str(), "none" | "some" | "most" | "all" | "char") {
        return Err(ContentError::new("rejected-rule", "-").with_detail("bad level"));
    }
    if !matches!(preserve.as_str(), "never" | "always" | "norep") {
        return Err(ContentError::new("rejected-rule", "-").with_detail("bad preserve"));
    }
    Ok(SymRuleWire {
        id: 1,
        key,
        name,
        level,
        preserve,
    })
}

fn symbol_candidate_validate(tag: &str, candidate: &str, id: &str) -> Result<(), ContentError> {
    let (diags, errors, unknown) = dict_cli::symbol_layer_diags(tag, candidate, id);
    if errors > 0 || unknown > 0 {
        let why = diags
            .iter()
            .find(|d| {
                matches!(
                    d.kind,
                    gorca_speech::symbols::SymDiagKind::Syntax
                        | gorca_speech::symbols::SymDiagKind::BadTag
                        | gorca_speech::symbols::SymDiagKind::UnknownRule
                )
            })
            .map_or_else(|| "invalid symbol table".to_owned(), |d| d.message.clone());
        return Err(ContentError::new("rejected-rule", id).with_detail(why));
    }
    if candidate.len() > MAX_DATA_BYTES {
        return Err(ContentError::new("io", id));
    }
    Ok(())
}

/// `Symbols.PutRule`: replace a line with the same key or append a new one.
pub(crate) fn put_sym_rule(
    tag: &str,
    rule: &SymRuleWire,
    config_dir: &Path,
) -> Result<(u32, ContentDone), ContentError> {
    let (path, writable, _) = symbol_writable(config_dir, tag);
    if !writable {
        return Err(ContentError::new("read-only", tag));
    }
    let line = format!(
        "{}\t{}\t{}\t{}",
        rule.key, rule.name, rule.level, rule.preserve
    );
    let tag_owned = tag.to_owned();
    let out = edit_locked_with(&path, None, false, false, &|current| {
        let mut lines: Vec<String> = current.lines().map(str::to_owned).collect();
        let mut replaced = false;
        let mut non_comment = 0u32;
        let mut key_line = None;
        for l in &lines {
            let t = l.trim();
            if t.is_empty() || t.starts_with('#') || t == "symbols:" || t == "complexSymbols:" {
                continue;
            }
            non_comment += 1;
            if l.split('\t').next() == Some(rule.key.as_str()) {
                key_line = Some((non_comment, l.clone()));
                break;
            }
        }
        let _ = key_line;
        let mut id = 0u32;
        if let Some(existing) = lines.iter().position(|l| {
            let t = l.trim();
            !t.starts_with('#') && l.split('\t').next() == Some(rule.key.as_str())
        }) {
            let mut idx_of = 0u32;
            for (i, l) in lines.iter().enumerate() {
                let t = l.trim();
                if !t.is_empty() && !t.starts_with('#') && t != "symbols:" && t != "complexSymbols:"
                {
                    idx_of += 1;
                    if i == existing {
                        break;
                    }
                }
            }
            id = idx_of.max(1);
            lines[existing].clone_from(&line);
            replaced = true;
        }
        if !replaced {
            id = non_comment + 1;
            // Add a table header when starting a new file so the layer parses as a table.
            if current.trim().is_empty() {
                lines.push("symbols:".to_owned());
            }
            lines.push(line.clone());
        }
        let mut candidate = lines.join("\n");
        candidate.push('\n');
        symbol_candidate_validate(&tag_owned, &candidate, &tag_owned)
            .map_err(dict_err_from_content)?;
        Ok((candidate, id))
    });
    match out {
        Ok(id) => Ok((
            id,
            ContentDone {
                rule_id: Some(id),
                ..ContentDone::default()
            },
        )),
        Err(e) => Err(content_err(&e, tag)),
    }
}

/// `Symbols.DeleteRule`: remove the line with the given 1-based id.
pub(crate) fn delete_sym_rule(
    tag: &str,
    rule_id: u32,
    config_dir: &Path,
) -> Result<ContentDone, ContentError> {
    let (path, writable, _) = symbol_writable(config_dir, tag);
    if !writable {
        return Err(ContentError::new("read-only", tag));
    }
    let tag_owned = tag.to_owned();
    let out = edit_locked_with(&path, None, false, false, &|current| {
        let mut lines: Vec<String> = current.lines().map(str::to_owned).collect();
        let mut idx_of = 0u32;
        let mut remove_idx = None;
        for (i, l) in lines.iter().enumerate() {
            let t = l.trim();
            if t.is_empty() || t.starts_with('#') || t == "symbols:" || t == "complexSymbols:" {
                continue;
            }
            idx_of += 1;
            if idx_of == rule_id {
                remove_idx = Some(i);
                break;
            }
        }
        let Some(i) = remove_idx else {
            return Err(DictError::Msg(format!("{tag}: no rule with id {rule_id}")));
        };
        lines.remove(i);
        let mut candidate = lines.join("\n");
        if !candidate.is_empty() {
            candidate.push('\n');
        }
        symbol_candidate_validate(&tag_owned, &candidate, &tag_owned)
            .map_err(dict_err_from_content)?;
        Ok((candidate, ()))
    });
    match out {
        Ok(()) => Ok(ContentDone::default()),
        Err(e) => Err(content_err(&e, tag)),
    }
}

/// `Symbols.Import`: NVDA symbol source, all-or-nothing, appended with a comment.
pub(crate) fn import_symbols(
    tag: &str,
    bytes: &[u8],
    config_dir: &Path,
) -> Result<ContentDone, ContentError> {
    if bytes.len() > MAX_IMPORT_BYTES {
        return Err(ContentError::new("io", tag).with_detail("import exceeds 4 MiB"));
    }
    let (path, writable, _) = symbol_writable(config_dir, tag);
    if !writable {
        return Err(ContentError::new("read-only", tag));
    }
    let source = std::str::from_utf8(bytes)
        .map_err(|_| ContentError::new("parse", tag).with_detail("not UTF-8"))?;
    let body = dict_cli::strip_bom(source);
    let mut kept: Vec<&str> = Vec::new();
    let mut skipped = 0u32;
    for raw in body.split('\n') {
        let l = raw.strip_suffix('\r').unwrap_or(raw);
        let t = l.trim();
        if t.is_empty() || t.starts_with('#') || t == "symbols:" || t == "complexSymbols:" {
            skipped += 1;
            continue;
        }
        kept.push(l);
    }
    if kept.is_empty() {
        return Err(ContentError::new("rejected-rule", tag).with_detail("no symbol entries found"));
    }
    let src = format!("{body}\n");
    let (_diags, errors, unknown) = dict_cli::symbol_layer_diags(tag, &src, tag);
    if errors > 0 || unknown > 0 {
        return Err(
            ContentError::new("rejected-rule", tag).with_detail("source has invalid symbol rules")
        );
    }
    let imported = u32::try_from(kept.len()).unwrap_or(u32::MAX);
    let lines: Vec<String> = kept.iter().map(|s| (*s).to_owned()).collect();
    let tag_owned = tag.to_owned();
    let out = edit_locked_with(&path, None, false, false, &|current| {
        let mut candidate = String::new();
        if !current.trim().is_empty() {
            candidate.push_str(current);
            if !candidate.ends_with('\n') {
                candidate.push('\n');
            }
        }
        candidate.push_str("# imported from nvda\n");
        for l in &lines {
            candidate.push_str(l);
            candidate.push('\n');
        }
        symbol_candidate_validate(&tag_owned, &candidate, &tag_owned)
            .map_err(dict_err_from_content)?;
        Ok((candidate, ()))
    });
    match out {
        Ok(()) => Ok(ContentDone {
            imported,
            skipped,
            ..ContentDone::default()
        }),
        Err(e) => Err(content_err(&e, tag)),
    }
}
