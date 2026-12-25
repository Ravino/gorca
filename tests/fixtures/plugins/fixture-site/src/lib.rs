// SPDX-License-Identifier: MIT OR Apache-2.0
//! A third-party site plugin used by the gates of ADR-0031.
//!
//! For every watched row (`class = "ticket-row"`) `derive` asserts the name fact
//! `<row name>#<n>`, where `n` counts the calls this *instance* has served (a counter in linear
//! memory). On a host that gives a third party a fresh instance per call (LT-2) `n` is always 1.
//! A row named `TRAP` makes the call trap, and every call logs a line with a marker so the gates
//! can prove no guest text reaches a host log (LG-2).
wit_bindgen::generate!({ path: "../../../../wit/gorca-ext-0.12", world: "app-module" });

use exports::gorca::ext::{commands, reactor, rules, warmup};
use gorca::ext::{diag, facts, model, types};
use std::cell::Cell;

/// Registry code of the `name` group.
const GROUP_NAME: u16 = 1;

thread_local! { static COUNTER: Cell<u32> = const { Cell::new(0) }; }

struct Plugin;

impl rules::Guest for Plugin {
    fn attach(_ctx: rules::RuleCtx) {}

    fn derive(_ctx: rules::RuleCtx, batch: Vec<rules::Dirty>) {
        for d in batch {
            let base = model::name(d.node).unwrap_or_default();
            if base == "TRAP" {
                core::arch::wasm32::unreachable();
            }
            // A row named `MSG:<text>` makes the plugin return a message id its catalog does not
            // have, carrying that text: the host must never log it (LG-2).
            if let Some(text) = base.strip_prefix("MSG:") {
                facts::assert(
                    facts::FactTarget::Node(d.node),
                    GROUP_NAME,
                    &types::PropValue::Message(types::MsgRef {
                        id: text.to_owned(),
                        args: Vec::new(),
                    }),
                    facts::Layer::Patch,
                    900,
                    None,
                );
                continue;
            }
            let n = COUNTER.with(|c| {
                c.set(c.get() + 1);
                c.get()
            });
            diag::log(2, &format!("fixture-marker-log-line {base}"));
            facts::assert(
                facts::FactTarget::Node(d.node),
                GROUP_NAME,
                &types::PropValue::Text(format!("{base}#{n}")),
                facts::Layer::Patch,
                900,
                None,
            );
        }
    }

    fn removed(_nodes: Vec<types::NodeRef>) {}
}

impl commands::Guest for Plugin {
    fn run(_id: u32, _ctx: commands::CmdCtx) {}
}

impl reactor::Guest for Plugin {
    fn deliver(_id: u32, _r: reactor::Reply) {}
    fn tick(_token: u32) {}
    fn settings_changed(_keys: Vec<String>) {}
}

impl warmup::Guest for Plugin {
    fn warm(_kind: u8) {}
}

export!(Plugin);
