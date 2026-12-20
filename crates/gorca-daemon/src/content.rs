// SPDX-License-Identifier: GPL-3.0-or-later
//! Content edits sent from Control1 to the config task's serialized writer (ADR-0011 S-4):
//! keymap bindings, dictionaries and symbol tables. The config task owns every file write; the
//! control task waits on the bounded oneshot reply and maps content errors to diagnostics.

use gorca_speech::dict::Rule;

use crate::control::wire::SymRuleWire;
use tokio::sync::oneshot;

/// The reply channel of one content edit.
pub type Reply = oneshot::Sender<Result<ContentDone, ContentError>>;

/// One serialized content edit, handled by the config task in arrival order.
#[derive(Debug)]
pub enum ContentEdit {
    /// `Commands.Bind` (`cmd: Some`) or `Commands.Unbind` (`cmd: None`): patch `gorca.toml`.
    Keymap {
        ctx: String,
        chord: String,
        cmd: Option<String>,
        reply: Reply,
    },
    DictPutRule {
        id: String,
        rule: Rule,
        reply: Reply,
    },
    DictDeleteRule {
        id: String,
        rule_id: u32,
        reply: Reply,
    },
    DictImport {
        id: String,
        format: String,
        bytes: Vec<u8>,
        lang: Option<String>,
        reply: Reply,
    },
    SymPutRule {
        tag: String,
        rule: SymRuleWire,
        reply: Reply,
    },
    SymDeleteRule {
        tag: String,
        rule_id: u32,
        reply: Reply,
    },
    SymImport {
        tag: String,
        bytes: Vec<u8>,
        reply: Reply,
    },
}

impl ContentEdit {
    /// Attach the reply channel created by the control task.
    pub fn with_reply(self, reply: Reply) -> Self {
        match self {
            ContentEdit::Keymap {
                ctx, chord, cmd, ..
            } => ContentEdit::Keymap {
                ctx,
                chord,
                cmd,
                reply,
            },
            ContentEdit::DictPutRule { id, rule, .. } => {
                ContentEdit::DictPutRule { id, rule, reply }
            }
            ContentEdit::DictDeleteRule { id, rule_id, .. } => {
                ContentEdit::DictDeleteRule { id, rule_id, reply }
            }
            ContentEdit::DictImport {
                id,
                format,
                bytes,
                lang,
                ..
            } => ContentEdit::DictImport {
                id,
                format,
                bytes,
                lang,
                reply,
            },
            ContentEdit::SymPutRule { tag, rule, .. } => {
                ContentEdit::SymPutRule { tag, rule, reply }
            }
            ContentEdit::SymDeleteRule { tag, rule_id, .. } => ContentEdit::SymDeleteRule {
                tag,
                rule_id,
                reply,
            },
            ContentEdit::SymImport { tag, bytes, .. } => {
                ContentEdit::SymImport { tag, bytes, reply }
            }
        }
    }
}

/// What a successful content edit produced.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ContentDone {
    /// New rule id (dictionary/symbol edits).
    pub rule_id: Option<u32>,
    /// Rows imported (import).
    pub imported: u32,
    /// Rows skipped (import warnings).
    pub skipped: u32,
    /// Warning diagnostics (severity `warning`).
    pub warnings: Vec<ContentDiag>,
}

/// The outcome of one content edit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ContentResult {
    Done(ContentDone),
    Refused(ContentError),
}

/// A content error mapped to a stable Control1 diagnostic code.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContentError {
    pub code: &'static str,
    pub path: String,
    /// Extra detail for `rejected-rule`/parse: already-rendered lines (bounded). Kept as a
    /// diagnostic path/message suffix, never logged.
    pub detail: Option<String>,
}

impl ContentError {
    pub fn new(code: &'static str, path: impl Into<String>) -> Self {
        Self {
            code,
            path: path.into(),
            detail: None,
        }
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }
}

/// A warning diagnostic produced by a content edit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContentDiag {
    pub code: &'static str,
    pub path: String,
}
