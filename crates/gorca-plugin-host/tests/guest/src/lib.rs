// SPDX-License-Identifier: MIT OR Apache-2.0
//! Test guest for `gorca-plugin-host`: the behaviour of each `derive` call is chosen by the
//! `cause` code of the first dirty node, so one component serves every test.
//!
//! 0 ok: assert one number fact. 1 spin forever. 2 trap (`unreachable`). 3 read a forged handle.
//! 4 read the node name (needs `read-names`). 5 grow memory past any cap. 6 bump an in-guest
//! counter and assert it (instance state). 7 read the role through the real handle. 8 forge 16
//! handles. 9 log 1 MiB (over the hostcall cap). 10 log 1 KiB (over the log cap, under hostcall).
//! 11 speak (needs `speak`). 20 loop `text(64K)`. 21 loop `children(256)`. 22 forge 15 handles.
//! 23 forge 200 anchors. 24 assert the number of children.
wit_bindgen::generate!({ path: "../../../../wit/gorca-ext-0.12", world: "app-module" });

use exports::gorca::ext::{commands, reactor, rules, warmup};
use gorca::ext::{diag, facts, input, model, output, structure, types, vactions, vtypes};
use std::cell::Cell;

thread_local! { static COUNTER: Cell<u32> = const { Cell::new(0) }; }

struct G;

fn assert_num(n: u64, group: u16, v: u32) {
    facts::assert(
        facts::FactTarget::Node(n),
        group,
        &types::PropValue::Number(v),
        facts::Layer::Inferred,
        900,
        None,
    );
}

impl rules::Guest for G {
    fn attach(_ctx: rules::RuleCtx) {}

    fn derive(_ctx: rules::RuleCtx, batch: Vec<rules::Dirty>) {
        let Some(d) = batch.first() else { return };
        let n = d.node;
        match d.cause {
            0 => assert_num(n, 1, 1),
            1 => {
                let mut x = 0u64;
                loop {
                    x = x.wrapping_add(1);
                    std::hint::black_box(x);
                }
            }
            2 => core::arch::wasm32::unreachable(),
            3 => {
                let r = model::role(n ^ 1);
                assert_num(n, 3, u32::from(r.is_some()));
            }
            4 => {
                let r = model::name(n);
                assert_num(n, 4, u32::from(r.is_some()));
            }
            5 => {
                let mut v: Vec<u8> = Vec::new();
                v.resize(64 << 20, 1);
                std::hint::black_box(&v);
            }
            6 => {
                let c = COUNTER.with(|c| {
                    c.set(c.get() + 1);
                    c.get()
                });
                assert_num(n, 6, c);
            }
            7 => {
                let r = model::role(n);
                assert_num(n, 7, u32::from(r.unwrap_or(0)));
            }
            8 => {
                for i in 0..16u64 {
                    let _ = model::role(n ^ (i + 1));
                }
            }
            9 => diag::log(1, &"x".repeat(1 << 20)),
            10 => diag::log(1, &"x".repeat(1024)),
            11 => output::say(
                &[output::Part::Text(types::Text::Literal("hi".to_string()))],
                output::Urgency::Message,
            ),
            20 => {
                let mut k = 0u64;
                loop {
                    let t = model::text(n, 0, 65535);
                    k = k.wrapping_add(t.map_or(0, |s| s.len() as u64));
                    std::hint::black_box(k);
                }
            }
            21 => loop {
                let c = model::children(n, 256);
                std::hint::black_box(&c);
            },
            22 => {
                for i in 0..15u64 {
                    let _ = model::role(n ^ ((i + 1) << 3));
                }
            }
            23 => {
                for i in 0..200u64 {
                    facts::retract(facts::FactTarget::Anchor(i), 1, facts::Layer::Inferred);
                }
            }
            24 => {
                let c = model::children(n, 8);
                assert_num(n, 24, c.len() as u32);
            }
            // ADR-0030 LP-c: a plugin position is kept by the host and refused by the core.
            30 => facts::assert(
                facts::FactTarget::Node(n),
                13,
                &types::PropValue::Position(types::SetPos { index: 2, count: 5 }),
                facts::Layer::Patch,
                900,
                None,
            ),
            // ADR-0030 RL-2: the list is open-ended.
            31 => structure::set_extent(facts::FactTarget::Node(n), structure::Extent::OpenEnded),
            // 0.11 vactions / structure containers / input: linked, dropped and counted.
            32 => structure::ungroup(facts::FactTarget::Node(n), 1),
            33 => vactions::withdraw(facts::FactTarget::Node(n), 1),
            34 => input::items(facts::FactTarget::Node(n), input::ItemFocus::Browse),
            // ADR-0028: a first-party virtual action offered on the node, with a cursor step.
            35 => vactions::offer(
                facts::FactTarget::Node(n),
                &vtypes::Vaction {
                    id: 7,
                    label: types::MsgRef {
                        id: "act".to_string(),
                        args: Vec::new(),
                    },
                    kind: 2,
                    primary: true,
                    show: vtypes::ShowAs::Button,
                    steps: vec![vtypes::Step::Cursor(vtypes::StepTarget::Host)],
                },
            ),
            // MF-4: an unknown kind 69 is in the destructive range; primary is refused.
            36 => vactions::offer(
                facts::FactTarget::Node(n),
                &vtypes::Vaction {
                    id: 8,
                    label: types::MsgRef {
                        id: "act".to_string(),
                        args: Vec::new(),
                    },
                    kind: 69,
                    primary: true,
                    show: vtypes::ShowAs::Attached,
                    steps: vec![vtypes::Step::Cursor(vtypes::StepTarget::Host)],
                },
            ),
            37 => vactions::offer(
                facts::FactTarget::Node(n),
                &vtypes::Vaction {
                    id: 9,
                    label: types::MsgRef {
                        id: "act".to_string(),
                        args: Vec::new(),
                    },
                    kind: 69,
                    primary: false,
                    show: vtypes::ShowAs::Attached,
                    steps: vec![vtypes::Step::Cursor(vtypes::StepTarget::Host)],
                },
            ),
            // SF-5: a keys step with a chord the manifest did not declare.
            38 => vactions::offer(
                facts::FactTarget::Node(n),
                &vtypes::Vaction {
                    id: 10,
                    label: types::MsgRef {
                        id: "act".to_string(),
                        args: Vec::new(),
                    },
                    kind: 2,
                    primary: false,
                    show: vtypes::ShowAs::Attached,
                    steps: vec![vtypes::Step::Keys(vec![vtypes::KeyChord {
                        keysym: 0x63,
                        mods: 2,
                    }])],
                },
            ),
            // T3 await-node before any invoke/focus/hover is refused.
            39 => vactions::offer(
                facts::FactTarget::Node(n),
                &vtypes::Vaction {
                    id: 11,
                    label: types::MsgRef {
                        id: "act".to_string(),
                        args: Vec::new(),
                    },
                    kind: 2,
                    primary: false,
                    show: vtypes::ShowAs::Attached,
                    steps: vec![vtypes::Step::AwaitNode(vtypes::AwaitStep {
                        selector: 3,
                        within_ms: 100,
                    })],
                },
            ),
            // MF-1: a focus step without the `act` grant.
            40 => vactions::offer(
                facts::FactTarget::Node(n),
                &vtypes::Vaction {
                    id: 12,
                    label: types::MsgRef {
                        id: "act".to_string(),
                        args: Vec::new(),
                    },
                    kind: 2,
                    primary: false,
                    show: vtypes::ShowAs::Attached,
                    steps: vec![vtypes::Step::Focus(vtypes::StepTarget::Host)],
                },
            ),
            // WIT 0.12: a virtual checkable with an `activate` step and state verification.
            41 => vactions::offer(
                facts::FactTarget::Node(n),
                &vtypes::Vaction {
                    id: 13,
                    label: types::MsgRef {
                        id: "act".to_string(),
                        args: Vec::new(),
                    },
                    kind: 6,
                    primary: true,
                    show: vtypes::ShowAs::Checkbox,
                    steps: vec![vtypes::Step::Activate(vtypes::ActivationStep {
                        target: vtypes::StepTarget::Host,
                        intent: vtypes::ActivateIntent::Toggle,
                        verify: Some(vtypes::VerifySpec {
                            kind: vtypes::VerifyKind::State,
                            within_ms: 300,
                        }),
                    })],
                },
            ),
            // show = checkbox with a non-Toggle/Select kind is malformed for first party.
            42 => vactions::offer(
                facts::FactTarget::Node(n),
                &vtypes::Vaction {
                    id: 14,
                    label: types::MsgRef {
                        id: "act".to_string(),
                        args: Vec::new(),
                    },
                    kind: 2,
                    primary: false,
                    show: vtypes::ShowAs::Checkbox,
                    steps: vec![vtypes::Step::Cursor(vtypes::StepTarget::Host)],
                },
            ),
            // T3 show = checkbox degrades to attached.
            43 => vactions::offer(
                facts::FactTarget::Node(n),
                &vtypes::Vaction {
                    id: 15,
                    label: types::MsgRef {
                        id: "act".to_string(),
                        args: Vec::new(),
                    },
                    kind: 6,
                    primary: false,
                    show: vtypes::ShowAs::Checkbox,
                    steps: vec![vtypes::Step::Cursor(vtypes::StepTarget::Host)],
                },
            ),
            _ => {}
        }
    }

    fn removed(_nodes: Vec<u64>) {}
}

impl commands::Guest for G {
    fn run(_id: u32, _ctx: commands::CmdCtx) {}
}

impl reactor::Guest for G {
    fn deliver(_id: u32, _r: reactor::Reply) {}
    fn tick(_token: u32) {}
    fn settings_changed(_keys: Vec<String>) {}
}

impl warmup::Guest for G {
    fn warm(_kind: u8) {}
}

export!(G);
