// SPDX-License-Identifier: GPL-3.0-or-later
//! First-party test source and fixtures for the fact runtime (M23-0).
//!
//! `ScriptedSource` is a real [`FactSource`] actor: it offers its scripted facts through the
//! runtime port and exits. It stands in for browser-bus, extension and inference sources in
//! tests and e2e fixtures without any transport.

use std::sync::Arc;

use gorca_rt::BoxFuture;

use crate::descriptor::{AnchorKinds, InputNeeds, PeerProof, SourceDescriptor, StableIdentity};
use crate::port::FactPort;
use crate::source::{FactSource, SourceCtl, SourceExit};
use gorca_model::fact::Fact;
use gorca_model::sem::{SourceClass, TrustTier};

/// A first-party descriptor for tests (`version 1.0`, no inputs wanted).
#[must_use]
pub fn first_party_descriptor(
    name: &str,
    class: SourceClass,
    anchors: AnchorKinds,
) -> SourceDescriptor {
    SourceDescriptor {
        name: Arc::from(name),
        class,
        version: (1, 0),
        anchors,
        wants: InputNeeds::NONE,
    }
}

/// A stable identity for a verified first-party test source.
#[must_use]
pub fn first_party_identity(name: &str, exe: &str) -> StableIdentity {
    StableIdentity {
        name: Arc::from(name),
        peer: PeerProof::Exe(Arc::from(exe)),
        tier: TrustTier::T2FirstParty,
    }
}

/// A scripted source actor: offers every fact in order on its connection's port and exits.
#[derive(Clone, Debug)]
pub struct ScriptedSource {
    descriptor: SourceDescriptor,
    facts: Vec<Fact>,
}

impl ScriptedSource {
    #[must_use]
    pub fn new(descriptor: SourceDescriptor) -> ScriptedSource {
        ScriptedSource {
            descriptor,
            facts: Vec::new(),
        }
    }

    #[must_use]
    pub fn with_fact(mut self, fact: Fact) -> ScriptedSource {
        self.facts.push(fact);
        self
    }

    #[must_use]
    pub fn with_facts(mut self, facts: impl IntoIterator<Item = Fact>) -> ScriptedSource {
        self.facts.extend(facts);
        self
    }
}

impl FactSource for ScriptedSource {
    fn descriptor(&self) -> SourceDescriptor {
        self.descriptor.clone()
    }

    fn run(self: Box<Self>, port: FactPort, ctl: SourceCtl) -> BoxFuture<'static, SourceExit> {
        Box::pin(async move {
            let scope = ctl.scope();
            for fact in self.facts {
                if ctl.is_cancelled() {
                    return SourceExit::Cancelled;
                }
                let _ = port.offer(scope, fact, ctl.now_ms());
            }
            SourceExit::Closed
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::admit::Scope;
    use crate::router::WriterKey;
    use gorca_model::fact::{Basis, Confidence, FactValue, PropValue, SourceId, SrcSeq, Subject};
    use gorca_model::ids::{AppId, ConnectorId, LocalId, NodeKey};
    use gorca_model::sem::Group;

    #[tokio::test]
    async fn scripted_source_offers_through_its_port() {
        let app = AppId {
            connector: ConnectorId(1),
            serial: 1,
        };
        let scope = Scope {
            app,
            doc: None,
            site: None,
            tab: None,
        };
        let descriptor = first_party_descriptor("fixture", SourceClass::Inferred, AnchorKinds::ALL);
        let id = SourceId {
            slot: 1,
            generation: 0,
        };
        let port = FactPort::new(id, WriterKey::of(scope));
        port.configure(scope, crate::grant::TokenBucket::new(10, 10), 16);
        port.open(scope);
        let fact = Fact {
            subject: Subject::Node(NodeKey {
                app,
                local: LocalId(1),
            }),
            group: Group::Name.group_code(),
            value: FactValue::Value(PropValue::Name(Arc::from("Save"))),
            seq: SrcSeq(1),
            conf: Confidence::from_p_milli(990),
            basis: Basis::None,
            ttl_ms: Some(1000),
        };
        let src = ScriptedSource::new(descriptor).with_fact(fact);
        let ctl = SourceCtl::new(scope);
        let exit = Box::new(src).run(port.clone(), ctl).await;
        assert_eq!(exit, SourceExit::Closed);
        assert_eq!(port.drain(scope).len(), 1);
    }
}
