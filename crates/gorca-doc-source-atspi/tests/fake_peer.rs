// SPDX-License-Identifier: GPL-3.0-or-later
//! End-to-end tests of the source against an in-process fake AT-SPI peer (a zbus peer-to-peer
//! server that answers `Accessible` and `Collection.GetTree` over a socketpair), so the block
//! fetch, the event-driven updates and the identity ladder run in `make check` without a browser.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::used_underscore_binding,
    clippy::unused_async,
    clippy::needless_range_loop,
    clippy::implicit_clone,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap
)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gorca_doc_source_api::{DocSource, DocSourceCtx, delta_channel, join_channel, web_attrs};
use gorca_doc_source_atspi::roles::raw;
use gorca_doc_source_atspi::source::SourceConfig;
use gorca_doc_source_atspi::{
    AppConn, AtspiDocSource, AtspiEvent, AttrInterner, EventKind, FetchOpts, PathKey, PathTable,
    Split, StatePolicy, TextPolicy, fetch_document,
    privacy::{Detection, detect_private_window},
};
use gorca_model::{DocDelta, DocId, Role, SrcNodeId};
use gorca_rt::{CancellationToken, Clock, mpsc};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

// ---------------------------------------------------------------------------------------------
// The fake application

#[derive(Clone, Debug)]
struct FNode {
    role: u32,
    state: u64,
    name: String,
    attrs: Vec<(String, String)>,
    children: Vec<u64>,
    /// The hypertext (`Text.GetText`).
    text: String,
    /// Answer `GetRole` only after this long (a hung page).
    role_delay: Duration,
    /// Refuse the `Name` property and `Collection.GetTree` with a fast D-Bus error (X-10 probe).
    refuse: bool,
    /// The target of an `EMBEDS` relation (`GetRelationSet`).
    embeds: Option<u64>,
    /// The default action name (`Action.GetName(0)`); empty: the call is refused.
    action: String,
    /// Further action names (`Action.GetName(1..)`); absent indices are refused.
    extra_actions: Vec<String>,
    /// Answer `Action.GetName` only after this long (a hung page).
    action_delay: Duration,
    /// Answer `Text.GetText` only after this long (review r3 probe).
    text_delay: Duration,
}

#[derive(Debug, Default)]
struct Tree {
    nodes: HashMap<u64, FNode>,
    next: u64,
    /// Objects `Action.DoAction` ran on, in order.
    acted: Vec<u64>,
    /// Objects and action indices `Action.DoAction` ran on, in order.
    acted_index: Vec<(u64, i32)>,
    /// Objects `Action.GetName` was asked of, in order.
    named: Vec<u64>,
    /// Objects `Accessible.GetState` was asked of, in order.
    stated: Vec<u64>,
    /// The document URL `Document.GetAttributes` answers (and after how long).
    doc_url: Option<String>,
    doc_url_delay: Duration,
    /// How often `Document.GetAttributes` was called.
    doc_url_calls: u32,
}

type Shared = Arc<Mutex<Tree>>;

fn path_of(id: u64) -> String {
    format!("/org/a11y/atspi/accessible/{id}")
}

fn opath(id: u64) -> OwnedObjectPath {
    OwnedObjectPath::try_from(path_of(id)).unwrap()
}

struct Acc {
    tree: Shared,
    id: u64,
}

struct Doc {
    tree: Shared,
}

#[zbus::interface(name = "org.a11y.atspi.Document")]
impl Doc {
    async fn get_attributes(&self) -> HashMap<String, String> {
        let (url, delay) = {
            let mut t = self.tree.lock().unwrap();
            t.doc_url_calls += 1;
            (t.doc_url.clone(), t.doc_url_delay)
        };
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        url.map(|u| HashMap::from([("DocURL".to_owned(), u)]))
            .unwrap_or_default()
    }
}

#[zbus::interface(name = "org.a11y.atspi.Accessible")]
impl Acc {
    async fn get_role(&self) -> u32 {
        let (role, delay) = {
            let t = self.tree.lock().unwrap();
            let n = &t.nodes[&self.id];
            (n.role, n.role_delay)
        };
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        role
    }

    fn get_state(&self) -> Vec<u32> {
        let mut t = self.tree.lock().unwrap();
        t.stated.push(self.id);
        let s = t.nodes[&self.id].state;
        vec![(s & 0xffff_ffff) as u32, (s >> 32) as u32]
    }

    fn get_children(&self) -> Vec<(String, OwnedObjectPath)> {
        let t = self.tree.lock().unwrap();
        t.nodes[&self.id]
            .children
            .iter()
            .map(|c| (":1.1".to_owned(), opath(*c)))
            .collect()
    }

    fn get_relation_set(&self) -> Vec<(u32, Vec<(String, OwnedObjectPath)>)> {
        match self.tree.lock().unwrap().nodes[&self.id].embeds {
            Some(t) => vec![(13, vec![(":1.1".to_owned(), opath(t))])],
            None => Vec::new(),
        }
    }

    fn get_attributes(&self) -> HashMap<String, String> {
        self.tree.lock().unwrap().nodes[&self.id]
            .attrs
            .iter()
            .cloned()
            .collect()
    }

    #[zbus(property)]
    fn name(&self) -> zbus::fdo::Result<String> {
        let t = self.tree.lock().unwrap();
        let n = &t.nodes[&self.id];
        if n.refuse {
            return Err(zbus::fdo::Error::Failed("name refused".into()));
        }
        Ok(n.name.clone())
    }

    #[zbus(property)]
    fn parent(&self) -> (String, OwnedObjectPath) {
        let t = self.tree.lock().unwrap();
        for (pid, n) in &t.nodes {
            if n.children.contains(&self.id) {
                return (":1.1".to_owned(), opath(*pid));
            }
        }
        (
            ":1.1".to_owned(),
            OwnedObjectPath::try_from("/org/a11y/atspi/null").unwrap(),
        )
    }

    #[zbus(property)]
    fn child_count(&self) -> i32 {
        i32::try_from(self.tree.lock().unwrap().nodes[&self.id].children.len()).unwrap()
    }
}

struct Act {
    tree: Shared,
    id: u64,
}

#[zbus::interface(name = "org.a11y.atspi.Action")]
impl Act {
    fn do_action(&self, index: i32) -> bool {
        let mut t = self.tree.lock().unwrap();
        t.acted.push(self.id);
        t.acted_index.push((self.id, index));
        true
    }

    async fn get_name(&self, index: i32) -> zbus::fdo::Result<String> {
        let (action, delay) = {
            let mut t = self.tree.lock().unwrap();
            t.named.push(self.id);
            let n = &t.nodes[&self.id];
            let name = if index == 0 {
                n.action.clone()
            } else {
                usize::try_from(index - 1)
                    .ok()
                    .and_then(|i| n.extra_actions.get(i).cloned())
                    .unwrap_or_default()
            };
            (name, n.action_delay)
        };
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        if action.is_empty() {
            Err(zbus::fdo::Error::InvalidArgs("no action".into()))
        } else {
            Ok(action)
        }
    }
}

struct Txt {
    tree: Shared,
    id: u64,
}

#[zbus::interface(name = "org.a11y.atspi.Text")]
impl Txt {
    async fn get_text(&self, start: i32, end: i32) -> String {
        let delay = self.tree.lock().unwrap().nodes[&self.id].text_delay;
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        let t = self.tree.lock().unwrap();
        let chars: Vec<char> = t.nodes[&self.id].text.chars().collect();
        let s = usize::try_from(start).unwrap_or(0).min(chars.len());
        let e = usize::try_from(end).unwrap_or(chars.len()).min(chars.len());
        chars[s..e.max(s)].iter().collect()
    }
}

struct Coll {
    tree: Shared,
    id: u64,
}

type Rule = (
    Vec<i32>,
    i32,
    HashMap<String, String>,
    i32,
    Vec<i32>,
    i32,
    Vec<String>,
    i32,
    bool,
);
type TreeRow = ((String, OwnedObjectPath), HashMap<String, OwnedValue>);

#[zbus::interface(name = "org.a11y.atspi.Collection")]
impl Coll {
    fn get_tree(&self, _rule: Rule, _props: Vec<String>) -> zbus::fdo::Result<Vec<TreeRow>> {
        let t = self.tree.lock().unwrap();
        if t.nodes[&self.id].refuse {
            return Err(zbus::fdo::Error::Failed("tree refused".into()));
        }
        let mut out = Vec::new();
        let mut stack = vec![self.id];
        while let Some(id) = stack.pop() {
            let n = &t.nodes[&id];
            let mut m: HashMap<String, OwnedValue> = HashMap::new();
            m.insert(
                "Name".into(),
                Value::from(n.name.clone()).try_into().unwrap(),
            );
            m.insert(
                "ChildCount".into(),
                Value::from(i32::try_from(n.children.len()).unwrap())
                    .try_into()
                    .unwrap(),
            );
            let attrs: HashMap<String, String> = n.attrs.iter().cloned().collect();
            m.insert("Attributes".into(), Value::from(attrs).try_into().unwrap());
            out.push(((":1.1".to_owned(), opath(id)), m));
            for c in n.children.iter().rev() {
                stack.push(*c);
            }
        }
        Ok(out)
    }
}

struct Fake {
    tree: Shared,
    servers: Vec<zbus::Connection>,
}

impl Fake {
    /// `lanes` client connections, each to its own server over a socketpair, sharing one tree.
    async fn start(lanes: usize) -> (Self, AppConn) {
        let tree: Shared = Arc::new(Mutex::new(Tree {
            nodes: HashMap::new(),
            next: 1,
            acted: Vec::new(),
            acted_index: Vec::new(),
            named: Vec::new(),
            stated: Vec::new(),
            doc_url: None,
            doc_url_delay: Duration::ZERO,
            doc_url_calls: 0,
        }));
        let mut servers = Vec::new();
        let mut clients = Vec::new();
        for _ in 0..lanes {
            let (a, b) = tokio::net::UnixStream::pair().unwrap();
            let guid = zbus::Guid::generate();
            let s = zbus::connection::Builder::unix_stream(a)
                .server(guid)
                .unwrap()
                .p2p()
                .build();
            let c = zbus::connection::Builder::unix_stream(b).p2p().build();
            let (s, c) = tokio::try_join!(s, c).unwrap();
            servers.push(s);
            clients.push(c);
        }
        (Self { tree, servers }, AppConn::from_p2p(clients))
    }

    async fn register(&self, id: u64) {
        let p = path_of(id);
        for s in &self.servers {
            s.object_server()
                .at(
                    p.as_str(),
                    Acc {
                        tree: Arc::clone(&self.tree),
                        id,
                    },
                )
                .await
                .unwrap();
            s.object_server()
                .at(
                    p.as_str(),
                    Coll {
                        tree: Arc::clone(&self.tree),
                        id,
                    },
                )
                .await
                .unwrap();
            s.object_server()
                .at(
                    p.as_str(),
                    Txt {
                        tree: Arc::clone(&self.tree),
                        id,
                    },
                )
                .await
                .unwrap();
            s.object_server()
                .at(
                    p.as_str(),
                    Act {
                        tree: Arc::clone(&self.tree),
                        id,
                    },
                )
                .await
                .unwrap();
            s.object_server()
                .at(
                    p.as_str(),
                    Doc {
                        tree: Arc::clone(&self.tree),
                    },
                )
                .await
                .unwrap();
        }
    }

    async fn unregister(&self, id: u64) {
        let p = path_of(id);
        for s in &self.servers {
            let _ = s.object_server().remove::<Acc, _>(p.as_str()).await;
            let _ = s.object_server().remove::<Coll, _>(p.as_str()).await;
            let _ = s.object_server().remove::<Act, _>(p.as_str()).await;
            let _ = s.object_server().remove::<Txt, _>(p.as_str()).await;
            let _ = s.object_server().remove::<Doc, _>(p.as_str()).await;
        }
    }

    /// Add a node; returns its id. The caller links it into a parent with [`Fake::link`].
    async fn node(&self, role: u32, name: &str, tag: &str, dom_id: Option<&str>) -> u64 {
        let id = {
            let mut t = self.tree.lock().unwrap();
            let id = t.next;
            t.next += 1;
            let mut attrs = vec![("tag".to_owned(), tag.to_owned())];
            if let Some(d) = dom_id {
                attrs.push(("id".to_owned(), d.to_owned()));
            }
            t.nodes.insert(
                id,
                FNode {
                    role,
                    state: (1 << 25) | (1 << 30) | (1 << 8),
                    name: name.to_owned(),
                    attrs,
                    children: Vec::new(),
                    text: String::new(),
                    role_delay: Duration::ZERO,
                    refuse: false,
                    embeds: None,
                    // Every object has some action unless a test says otherwise: a click is
                    // only made on an object the engine gives one.
                    action: "press".to_owned(),
                    extra_actions: Vec::new(),
                    action_delay: Duration::ZERO,
                    text_delay: Duration::ZERO,
                },
            );
            id
        };
        self.register(id).await;
        id
    }

    fn link(&self, parent: u64, child: u64) {
        self.tree
            .lock()
            .unwrap()
            .nodes
            .get_mut(&parent)
            .unwrap()
            .children
            .push(child);
    }

    fn set_children(&self, parent: u64, children: Vec<u64>) {
        self.tree
            .lock()
            .unwrap()
            .nodes
            .get_mut(&parent)
            .unwrap()
            .children = children;
    }

    fn set_action(&self, id: u64, action: &str) {
        let mut t = self.tree.lock().unwrap();
        let n = t.nodes.get_mut(&id).unwrap();
        action.clone_into(&mut n.action);
        n.extra_actions.clear();
    }

    fn set_actions(&self, id: u64, actions: &[&str]) {
        let mut t = self.tree.lock().unwrap();
        let n = t.nodes.get_mut(&id).unwrap();
        actions
            .first()
            .copied()
            .unwrap_or_default()
            .clone_into(&mut n.action);
        n.extra_actions = actions.iter().skip(1).map(|s| (*s).to_owned()).collect();
    }

    fn set_state(&self, id: u64, bits: &[u8]) {
        self.tree.lock().unwrap().nodes.get_mut(&id).unwrap().state = bits
            .iter()
            .fold((1 << 25) | (1 << 30) | (1 << 8), |s, b| s | (1u64 << b));
    }

    fn hang_action(&self, id: u64, delay: Duration) {
        self.tree
            .lock()
            .unwrap()
            .nodes
            .get_mut(&id)
            .unwrap()
            .action_delay = delay;
    }

    fn set_text(&self, id: u64, text: &str) {
        let mut t = self.tree.lock().unwrap();
        text.clone_into(&mut t.nodes.get_mut(&id).unwrap().text);
    }

    fn rename(&self, id: u64, name: &str) {
        self.tree
            .lock()
            .unwrap()
            .nodes
            .get_mut(&id)
            .unwrap()
            .name
            .clear();
        self.tree
            .lock()
            .unwrap()
            .nodes
            .get_mut(&id)
            .unwrap()
            .name
            .push_str(name);
    }

    fn set_attr(&self, id: u64, key: &str, value: &str) {
        let mut t = self.tree.lock().unwrap();
        let attrs = &mut t.nodes.get_mut(&id).unwrap().attrs;
        if let Some(slot) = attrs.iter_mut().find(|(k, _)| k == key) {
            slot.1.clear();
            slot.1.push_str(value);
        } else {
            attrs.push((key.to_owned(), value.to_owned()));
        }
    }

    fn hang_role(&self, id: u64, delay: Duration) {
        self.tree
            .lock()
            .unwrap()
            .nodes
            .get_mut(&id)
            .unwrap()
            .role_delay = delay;
    }

    fn set_refuse(&self, id: u64, refuse: bool) {
        self.tree.lock().unwrap().nodes.get_mut(&id).unwrap().refuse = refuse;
    }

    /// doc(1) -> ul -> n x li(name "item i", id "item-i")
    async fn list(&self, n: usize) -> (u64, u64, Vec<u64>) {
        let doc = self.node(raw::DOCUMENT_WEB, "doc", "body", None).await;
        let ul = self.node(raw::LIST, "", "ul", None).await;
        self.link(doc, ul);
        let mut lis = Vec::new();
        for i in 0..n {
            let li = self
                .node(
                    raw::LIST_ITEM,
                    &format!("item {i}"),
                    "li",
                    Some(&format!("item-{i}")),
                )
                .await;
            self.link(ul, li);
            lis.push(li);
        }
        (doc, ul, lis)
    }
}

fn key(id: u64) -> PathKey {
    PathKey::parse(&path_of(id)).unwrap()
}

fn fast_opts(split: Split) -> FetchOpts {
    FetchOpts {
        split,
        window: 8,
        call_timeout: Duration::from_millis(500),
        budget: Duration::from_secs(5),
        warm: false,
        ..FetchOpts::default()
    }
}

// ---------------------------------------------------------------------------------------------
// Block fetch

#[tokio::test]
async fn block_fetch_builds_the_tree_with_roles_states_and_attributes() {
    let (fake, conn) = Fake::start(2).await;
    let (doc, _ul, lis) = fake.list(40).await;
    let conn = Arc::new(conn);
    let interner = Arc::new(AttrInterner::default());
    let mut paths = PathTable::default();
    let d = fetch_document(
        &conn,
        &interner,
        &mut paths,
        &path_of(doc),
        &fast_opts(Split::Whole),
    )
    .await
    .unwrap();
    assert_eq!(d.block.node_count(), 42);
    assert_eq!(d.block.nodes[0].role, Role::DocumentWeb);
    assert_eq!(d.block.nodes[1].role, Role::List);
    assert_eq!(d.block.nodes[2].role, Role::ListItem);
    assert_eq!(d.block.nodes[2].name.as_deref(), Some("item 0"));
    let tag = d.block.nodes[2]
        .attrs
        .iter()
        .find(|(k, _)| *k == web_attrs::TAG)
        .map(|(_, v)| v.to_string());
    assert_eq!(tag.as_deref(), Some("li"));
    let id = d.block.nodes[2]
        .attrs
        .iter()
        .find(|(k, _)| *k == web_attrs::DOM_ID)
        .map(|(_, v)| v.to_string());
    assert_eq!(id.as_deref(), Some("item-0"));
    // List items are "stateful": their state was fetched; the list's was defaulted.
    assert!(
        d.block.nodes[2]
            .states
            .contains(gorca_model::StateSet::SHOWING)
    );
    // Children lists are complete and ordered.
    let ul_children = &d
        .block
        .children
        .iter()
        .find(|(p, _)| p.0 == key(1 + 1).0)
        .unwrap()
        .1;
    assert_eq!(ul_children.len(), 40);
    assert_eq!(ul_children[0].0, key(lis[0]).0);
    assert!(d.timings.get_tree > Duration::ZERO);
    assert_eq!(d.timings.failed_calls, 0);
}

/// The default action names of the click-handler candidates ride in the block as an attribute the
/// normaliser turns into `CLICKABLE`: the owner says `click`, its descendant `clickAncestor`; only
/// the roles that can own a handler without saying so are asked.
#[tokio::test]
async fn the_default_action_of_the_candidate_roles_is_read_and_only_theirs() {
    let (fake, conn) = Fake::start(2).await;
    let doc = fake.node(95, "Page", "body", None).await;
    let owner = fake.node(85, "", "div", None).await; // section
    let span = fake.node(85, "", "span", None).await;
    let para = fake.node(raw::LIST_ITEM, "row", "li", None).await;
    let link = fake.node(88, "A link", "a", None).await;
    let prose = fake.node(raw::PARAGRAPH, "", "p", None).await;
    fake.set_action(prose, "click");
    let text = fake.node(116, "words", "", None).await;
    fake.set_action(owner, "click");
    fake.set_action(para, "");
    fake.set_action(span, "clickAncestor");
    fake.set_action(link, "jump");
    fake.set_action(text, "click");
    fake.set_children(doc, vec![owner, para, link, text, prose]);
    fake.set_children(owner, vec![span]);
    let conn = Arc::new(conn);
    let interner = Arc::new(AttrInterner::default());
    let mut paths = PathTable::default();
    let d = fetch_document(
        &conn,
        &interner,
        &mut paths,
        &path_of(doc),
        &fast_opts(Split::Whole),
    )
    .await
    .unwrap();
    let action_of = |id: u64| {
        let k = key(id).0;
        d.block.nodes.iter().find(|n| n.id.0 == k).and_then(|n| {
            n.attrs
                .iter()
                .find(|(k, _)| *k == web_attrs::DEFAULT_ACTION)
                .map(|(_, v)| v.to_string())
        })
    };
    assert_eq!(action_of(owner).as_deref(), Some("click"));
    assert_eq!(action_of(span).as_deref(), Some("clickAncestor"));
    assert_eq!(
        action_of(para),
        None,
        "no action: the refused call is no attribute"
    );
    assert_eq!(
        action_of(link),
        None,
        "a link says what it does by its role"
    );
    assert_eq!(action_of(text), None, "text leaves are not asked");
    assert_eq!(
        action_of(prose).as_deref(),
        Some(web_attrs::ACTION_LAZY),
        "a paragraph is not asked in the build: its action is read on demand"
    );
    let rec_flags = |id: u64| {
        let k = key(id).0;
        d.block
            .nodes
            .iter()
            .find(|n| n.id.0 == k)
            .and_then(|n| n.rec.as_ref())
            .map(|r| r.sem.flags)
            .unwrap()
    };
    assert!(rec_flags(owner).contains(gorca_model::sem::SemFlags::CLICKABLE));
    assert!(!rec_flags(span).contains(gorca_model::sem::SemFlags::CLICKABLE));
    let mut named = fake.tree.lock().unwrap().named.clone();
    named.sort_unstable();
    assert_eq!(named, [owner, span, para], "only the candidates, once each");
    assert_eq!(d.timings.action_calls, 3);
    // The policy is off: no call at all.
    fake.tree.lock().unwrap().named.clear();
    let mut paths = PathTable::default();
    let mut off = fast_opts(Split::Whole);
    off.optional_reads = false;
    let d = fetch_document(&conn, &interner, &mut paths, &path_of(doc), &off)
        .await
        .unwrap();
    assert!(fake.tree.lock().unwrap().named.is_empty());
    assert_eq!(d.timings.action_calls, 0);
}

/// The optional pass reads a block's state only when the action name leaves it a possible editing
/// host, keeps it only for an editable block, marks a focusable editable block inside a host as
/// such (the host is the ROOT editable), and says "unknown" for an action read that did not
/// finish (not "none"): the node is listed for a re-read.
#[tokio::test]
async fn the_optional_pass_is_conditional_and_an_unfinished_read_is_unknown_not_none() {
    use gorca_sem_atspi::states::bit;
    let (fake, conn) = Fake::start(2).await;
    let doc = fake.node(95, "Page", "body", None).await;
    let host = fake.node(85, "Composer", "div", None).await; // Gecko: no action
    let inner = fake.node(85, "", "div", None).await; // a tabindex line inside the host
    let plain_blink = fake.node(85, "", "div", None).await; // Blink: doDefault
    let form_like = fake.node(85, "", "div", None).await; // invalid-entry, not editable
    let hung = fake.node(85, "", "div", None).await; // the action call never answers in time
    for id in [host, inner, form_like] {
        fake.set_action(id, "");
    }
    fake.set_state(host, &[bit::EDITABLE, bit::FOCUSABLE]);
    fake.set_state(inner, &[bit::EDITABLE, bit::FOCUSABLE]);
    fake.set_state(plain_blink, &[bit::EDITABLE, bit::FOCUSABLE]);
    fake.set_state(form_like, &[bit::INVALID_ENTRY]);
    fake.set_action(plain_blink, "doDefault");
    fake.set_action(hung, "click");
    fake.hang_action(hung, Duration::from_millis(900));
    fake.set_children(doc, vec![host, plain_blink, form_like, hung]);
    fake.set_children(host, vec![inner]);
    let conn = Arc::new(conn);
    let interner = Arc::new(AttrInterner::default());
    let mut paths = PathTable::default();
    let mut o = fast_opts(Split::Whole);
    o.call_timeout = Duration::from_millis(150);
    let d = fetch_document(&conn, &interner, &mut paths, &path_of(doc), &o)
        .await
        .unwrap();
    let node = |id: u64| {
        let k = key(id).0;
        d.block.nodes.iter().find(|n| n.id.0 == k).unwrap()
    };
    let attr = |id: u64, a: gorca_model::AttrKey| {
        node(id)
            .attrs
            .iter()
            .find(|(k, _)| *k == a)
            .map(|(_, v)| v.to_string())
    };
    let sem = |id: u64| node(id).rec.as_ref().unwrap().sem.clone();
    // The host: root editable, a text box.
    assert_eq!(sem(host).role, gorca_model::SemRole::TextBox);
    // The line inside it is editable and focusable too, but not the root.
    assert_eq!(
        attr(inner, web_attrs::EDITABLE_INSIDE).as_deref(),
        Some("true")
    );
    assert_eq!(sem(inner).role, gorca_model::SemRole::Generic);
    // `doDefault` says it is no host: its state is never asked.
    assert_eq!(sem(plain_blink).role, gorca_model::SemRole::Generic);
    let stated = fake.tree.lock().unwrap().stated.clone();
    assert!(!stated.contains(&plain_blink), "{stated:?}");
    // A non-editable block's state is read and dropped: `invalid-entry` is no marking of it.
    assert!(stated.contains(&form_like));
    assert_eq!(sem(form_like).invalid, gorca_model::sem::Invalid::No);
    // The unfinished read: unknown, listed for a re-read, not CLICKABLE and not "none".
    assert_eq!(
        attr(hung, web_attrs::DEFAULT_ACTION).as_deref(),
        Some(web_attrs::ACTION_UNREAD)
    );
    assert!(d.unread.contains(&key(hung)), "{:?}", d.unread);
    let rec = node(hung).rec.as_ref().unwrap();
    assert!(rec.notes.contains(gorca_model::sem::Notes::ACTION_UNREAD));
    assert!(
        !rec.sem
            .flags
            .contains(gorca_model::sem::SemFlags::CLICKABLE)
    );
    // A block the engine answered "no action" for is known, not unread.
    assert!(!d.unread.contains(&key(host)));
    assert_eq!(d.timings.unread, 1);
}

#[tokio::test]
async fn frontier_split_equals_whole_fetch() {
    let (fake, conn) = Fake::start(4).await;
    // doc -> 6 sections -> 5 paragraphs each
    let doc = fake.node(raw::DOCUMENT_WEB, "doc", "body", None).await;
    for s in 0..6 {
        let sec = fake
            .node(raw::SECTION, &format!("s{s}"), "section", None)
            .await;
        fake.link(doc, sec);
        for p in 0..5 {
            let para = fake
                .node(raw::PARAGRAPH, &format!("p{s}.{p}"), "p", None)
                .await;
            fake.link(sec, para);
        }
    }
    let conn = Arc::new(conn);
    let interner = Arc::new(AttrInterner::default());
    let mut paths = PathTable::default();
    let whole = fetch_document(
        &conn,
        &interner,
        &mut paths,
        &path_of(doc),
        &fast_opts(Split::Whole),
    )
    .await
    .unwrap();
    let front = fetch_document(
        &conn,
        &interner,
        &mut paths,
        &path_of(doc),
        &fast_opts(Split::Frontier {
            min_subtrees: 4,
            max_depth: 3,
        }),
    )
    .await
    .unwrap();
    let sig = |d: &gorca_doc_source_atspi::FetchedDoc| -> Vec<(u64, Role, Option<String>, usize)> {
        d.block
            .nodes
            .iter()
            .map(|n| {
                (
                    n.id.0,
                    n.role,
                    n.name.as_deref().map(str::to_owned),
                    n.attrs.len(),
                )
            })
            .collect()
    };
    assert_eq!(sig(&whole), sig(&front));
    assert_eq!(whole.block.children.len(), front.block.children.len());
}

#[tokio::test]
async fn a_hung_node_cannot_stall_the_fetch_past_its_deadline() {
    let (fake, conn) = Fake::start(2).await;
    let (doc, _ul, lis) = fake.list(20).await;
    // One list item never answers GetRole in time.
    fake.tree
        .lock()
        .unwrap()
        .nodes
        .get_mut(&lis[7])
        .unwrap()
        .role_delay = Duration::from_secs(30);
    let conn = Arc::new(conn);
    let interner = Arc::new(AttrInterner::default());
    let mut paths = PathTable::default();
    let mut o = fast_opts(Split::Whole);
    // Long enough that a healthy call is never timed out by a loaded host (the test counts
    // failed calls exactly); the hung one takes the full timeout either way.
    o.call_timeout = Duration::from_millis(1500);
    let t = Instant::now();
    let d = fetch_document(&conn, &interner, &mut paths, &path_of(doc), &o)
        .await
        .unwrap();
    // The hung call ends at its 1.5 s timeout instead of its 30 s delay: the fetch is not
    // stalled past the deadline.
    assert!(
        t.elapsed() < Duration::from_secs(20),
        "took {:?}",
        t.elapsed()
    );
    assert_eq!(d.timings.failed_calls, 1, "exactly the hung call failed");
    // The node is still in the tree, with an unknown role.
    assert_eq!(d.block.node_count(), 22);
    assert_eq!(d.block.nodes[2 + 7].role, Role::Unknown);
}

#[tokio::test]
async fn text_tier_is_optional_and_states_can_be_skipped() {
    let (fake, conn) = Fake::start(1).await;
    let (doc, _ul, _) = fake.list(5).await;
    let conn = Arc::new(conn);
    let interner = Arc::new(AttrInterner::default());
    let mut paths = PathTable::default();
    let mut o = fast_opts(Split::Whole);
    o.states = StatePolicy::None;
    o.text = TextPolicy::None;
    let d = fetch_document(&conn, &interner, &mut paths, &path_of(doc), &o)
        .await
        .unwrap();
    assert_eq!(
        d.block.completeness,
        gorca_doc_source_api::Completeness::Roles
    );
    assert_eq!(d.timings.state_calls, 0);
}

// ---------------------------------------------------------------------------------------------
// Live source: events -> deltas

struct Harness {
    fake: Fake,
    ev_tx: mpsc::Sender<AtspiEvent>,
    rx: gorca_doc_source_api::DeltaReceiver,
    shutdown: CancellationToken,
    task: tokio::task::JoinHandle<Result<(), gorca_doc_source_api::SourceError>>,
    metrics: gorca_doc_source_atspi::SourceMetrics,
    /// Kept alive: a closed request channel means "detach" to the source.
    _req_tx: mpsc::Sender<gorca_doc_source_api::DocRequest>,
}

async fn start_source_with(
    fake: Fake,
    conn: AppConn,
    doc: u64,
    use_dom_id: bool,
    first_nodes: usize,
) -> Harness {
    start_source_full(fake, conn, doc, use_dom_id, first_nodes, false).await
}

async fn start_source_full(
    fake: Fake,
    conn: AppConn,
    doc: u64,
    use_dom_id: bool,
    first_nodes: usize,
    report_url: bool,
) -> Harness {
    let (ev_tx, ev_rx) = mpsc::channel(1024);
    let cfg = SourceConfig {
        fetch: fast_opts(Split::Whole),
        settle: gorca_doc_source_atspi::SettlePolicy {
            quiet: Duration::from_millis(15),
            max_wait: Duration::from_millis(60),
            ..gorca_doc_source_atspi::SettlePolicy::default()
        },
        use_dom_id,
        first_nodes,
        report_url,
        ..SourceConfig::default()
    };
    let (source, metrics) = AtspiDocSource::new(Arc::new(conn), path_of(doc), cfg, ev_rx);
    let (sink, rx) = delta_channel(1 << 14);
    let (req_tx, req_rx) = mpsc::channel(8);
    let (join, _j) = join_channel(8);
    let shutdown = CancellationToken::new();
    let (_core_tx, core_events) = mpsc::channel(8);
    let ctx = DocSourceCtx {
        doc: DocId(1),
        app: gorca_model::AppId {
            connector: gorca_model::ConnectorId(0),
            serial: 0,
        },
        sink,
        requests: req_rx,
        events: core_events,
        join,
        shutdown: shutdown.clone(),
        clock: Clock::System,
    };
    let task = tokio::spawn(Box::new(source).attach(ctx));
    Harness {
        fake,
        ev_tx,
        rx,
        shutdown,
        task,
        metrics,
        _req_tx: req_tx,
    }
}

async fn start_source(fake: Fake, conn: AppConn, doc: u64, use_dom_id: bool) -> Harness {
    // The default block size is larger than these toy pages: they arrive as one block.
    start_source_with(fake, conn, doc, use_dom_id, 400).await
}

/// A tiny mirror: id -> (role, name, children), applying the documented delta semantics.
#[derive(Default)]
struct Mini {
    nodes: HashMap<SrcNodeId, (Role, Option<String>, Vec<SrcNodeId>)>,
    root: Option<SrcNodeId>,
    removed: Vec<SrcNodeId>,
}

impl Mini {
    fn apply(&mut self, d: DocDelta) {
        match d {
            DocDelta::Reset { root, .. } => {
                self.nodes.clear();
                self.root = Some(root);
            }
            DocDelta::Upsert(ns) => {
                for n in ns {
                    let e = self
                        .nodes
                        .entry(n.id)
                        .or_insert((Role::Unknown, None, Vec::new()));
                    e.0 = n.role;
                    e.1 = n.name.as_deref().map(str::to_owned);
                }
            }
            DocDelta::Children { parent, children } => {
                let old = self
                    .nodes
                    .get(&parent)
                    .map(|n| n.2.clone())
                    .unwrap_or_default();
                for gone in old.iter().filter(|o| !children.contains(o)) {
                    self.drop(*gone);
                }
                if let Some(p) = self.nodes.get_mut(&parent) {
                    p.2 = children.to_vec();
                }
            }
            DocDelta::Removed(ids) => {
                for i in ids {
                    self.removed.push(i);
                    self.drop(i);
                }
            }
            DocDelta::Text { .. } | DocDelta::Settled { .. } | DocDelta::Hint(_) => {}
        }
    }

    fn drop(&mut self, id: SrcNodeId) {
        let mut st = vec![id];
        while let Some(n) = st.pop() {
            if let Some(x) = self.nodes.remove(&n) {
                st.extend(x.2);
            }
        }
    }

    fn names(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut st: Vec<SrcNodeId> = self.root.into_iter().collect();
        while let Some(id) = st.pop() {
            let Some(n) = self.nodes.get(&id) else {
                continue;
            };
            out.push(n.1.clone().unwrap_or_default());
            st.extend(n.2.iter().rev());
        }
        out
    }

    fn id_of_name(&self, name: &str) -> Option<SrcNodeId> {
        self.nodes
            .iter()
            .find(|(_, n)| n.1.as_deref() == Some(name))
            .map(|(i, _)| *i)
    }
}

async fn pump(h: &mut Harness, mini: &mut Mini, until: impl Fn(&Mini) -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        while let Ok(d) = h.rx.deltas.try_recv() {
            mini.apply(d);
        }
        if until(mini) {
            return;
        }
        assert!(
            Instant::now() < end,
            "timed out waiting for the mirror; names = {:?}",
            mini.names()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn ev(path: u64, kind: EventKind) -> AtspiEvent {
    AtspiEvent {
        path: key(path),
        kind,
        at: Instant::now(),
    }
}

#[tokio::test]
async fn initial_build_then_children_changed_adds_and_removes() {
    let (fake, conn) = Fake::start(2).await;
    let (doc, ul, lis) = fake.list(10).await;
    let mut h = start_source(fake, conn, doc, true).await;
    let mut mini = Mini::default();
    pump(&mut h, &mut mini, |m| m.names().len() == 12).await;
    let id3 = mini.id_of_name("item 3").unwrap();

    // The page appends two items and removes item 0.
    let a = h
        .fake
        .node(raw::LIST_ITEM, "item 10", "li", Some("item-10"))
        .await;
    let b = h
        .fake
        .node(raw::LIST_ITEM, "item 11", "li", Some("item-11"))
        .await;
    let mut kids = lis[1..].to_vec();
    kids.push(a);
    kids.push(b);
    h.fake.set_children(ul, kids);
    h.ev_tx
        .send(ev(
            ul,
            EventKind::ChildAdded {
                index: 10,
                child: Some(key(a)),
            },
        ))
        .await
        .unwrap();
    h.ev_tx
        .send(ev(
            ul,
            EventKind::ChildAdded {
                index: 11,
                child: Some(key(b)),
            },
        ))
        .await
        .unwrap();
    h.ev_tx
        .send(ev(
            ul,
            EventKind::ChildRemoved {
                index: 0,
                child: Some(key(lis[0])),
            },
        ))
        .await
        .unwrap();
    pump(&mut h, &mut mini, |m| {
        m.names().contains(&"item 11".to_owned()) && !m.names().contains(&"item 0".to_owned())
    })
    .await;
    assert_eq!(mini.names().len(), 13);
    assert_eq!(
        mini.id_of_name("item 3"),
        Some(id3),
        "untouched siblings keep their id"
    );
    let ups = h.metrics.updates();
    assert_eq!(ups.len(), 1, "one burst, one update");
    assert_eq!(ups[0].parents_refreshed, 1);
    assert_eq!(
        ups[0].nodes_fetched, 2,
        "only the two new subtrees were fetched"
    );
    h.shutdown.cancel();
    h.task.await.unwrap().unwrap();
}

#[tokio::test]
async fn recreated_items_keep_their_logical_id_in_any_order() {
    // Firefox moves a DOM node by destroying its accessible and creating a new one.
    let (fake, conn) = Fake::start(2).await;
    let (doc, ul, lis) = fake.list(6).await;
    let mut h = start_source(fake, conn, doc, true).await;
    let mut mini = Mini::default();
    pump(&mut h, &mut mini, |m| m.names().len() == 8).await;
    let before: Vec<SrcNodeId> = (0..6)
        .map(|i| mini.id_of_name(&format!("item {i}")).unwrap())
        .collect();

    // Reverse: every item gets a new object at a new path, in reverse order.
    let mut fresh = Vec::new();
    for i in (0..6).rev() {
        fresh.push(
            h.fake
                .node(
                    raw::LIST_ITEM,
                    &format!("item {i}"),
                    "li",
                    Some(&format!("item-{i}")),
                )
                .await,
        );
    }
    for old in &lis {
        h.fake.unregister(*old).await;
    }
    h.fake.set_children(ul, fresh.clone());
    h.ev_tx
        .send(ev(
            ul,
            EventKind::ChildRemoved {
                index: 0,
                child: None,
            },
        ))
        .await
        .unwrap();
    h.ev_tx
        .send(ev(
            ul,
            EventKind::ChildAdded {
                index: -1,
                child: None,
            },
        ))
        .await
        .unwrap();
    pump(&mut h, &mut mini, |m| {
        m.names().last().is_some_and(|n| n == "item 0")
    })
    .await;
    for i in 0..6 {
        assert_eq!(
            mini.id_of_name(&format!("item {i}")),
            Some(before[i]),
            "item {i} must keep its logical id"
        );
    }
    assert!(
        mini.removed.is_empty(),
        "nothing was removed, only re-bound: {:?}",
        mini.removed
    );
    let rec = &h.metrics.updates()[0];
    assert_eq!(rec.stats.by_dom_id, 6, "DOM ids carry the match");
    h.shutdown.cancel();
    h.task.await.unwrap().unwrap();
}

#[tokio::test]
async fn without_dom_ids_the_name_tag_rung_still_matches_moves() {
    let (fake, conn) = Fake::start(2).await;
    let (doc, ul, lis) = fake.list(6).await;
    let mut h = start_source(fake, conn, doc, false).await;
    let mut mini = Mini::default();
    pump(&mut h, &mut mini, |m| m.names().len() == 8).await;
    let before: Vec<SrcNodeId> = (0..6)
        .map(|i| mini.id_of_name(&format!("item {i}")).unwrap())
        .collect();
    let mut fresh = Vec::new();
    for i in [3usize, 1, 5, 0, 4, 2] {
        fresh.push(
            h.fake
                .node(
                    raw::LIST_ITEM,
                    &format!("item {i}"),
                    "li",
                    Some(&format!("item-{i}")),
                )
                .await,
        );
    }
    for old in &lis {
        h.fake.unregister(*old).await;
    }
    h.fake.set_children(ul, fresh);
    h.ev_tx
        .send(ev(
            ul,
            EventKind::ChildAdded {
                index: -1,
                child: None,
            },
        ))
        .await
        .unwrap();
    pump(&mut h, &mut mini, |m| {
        m.names().get(2).is_some_and(|n| n == "item 3")
    })
    .await;
    for i in 0..6 {
        assert_eq!(mini.id_of_name(&format!("item {i}")), Some(before[i]));
    }
    let rec = &h.metrics.updates()[0];
    assert_eq!(rec.stats.by_dom_id, 0);
    assert_eq!(rec.stats.by_full_key, 6);
    h.shutdown.cancel();
    h.task.await.unwrap().unwrap();
}

#[tokio::test]
async fn name_edits_keep_ids_but_a_permutation_in_place_moves_them() {
    // Chromium reuses the object at a path for other content. Edits keep the id; a swap of two
    // siblings' content (React with index keys) makes the ids follow the content.
    let (fake, conn) = Fake::start(2).await;
    let (doc, _ul, lis) = fake.list(4).await;
    let mut h = start_source(fake, conn, doc, false).await;
    let mut mini = Mini::default();
    pump(&mut h, &mut mini, |m| m.names().len() == 6).await;
    let id0 = mini.id_of_name("item 0").unwrap();
    let id1 = mini.id_of_name("item 1").unwrap();

    // Edit: item 2 becomes "item 2 (edited)".
    h.fake.rename(lis[2], "item 2 (edited)");
    h.ev_tx
        .send(ev(lis[2], EventKind::NameChanged))
        .await
        .unwrap();
    pump(&mut h, &mut mini, |m| {
        m.names().contains(&"item 2 (edited)".to_owned())
    })
    .await;
    assert!(mini.id_of_name("item 2 (edited)").is_some());
    assert!(!h.metrics.updates()[0].rewrite);

    // Swap content of item 0 and item 1 in place.
    h.fake.rename(lis[0], "item 1");
    h.fake.rename(lis[1], "item 0");
    h.ev_tx
        .send(ev(lis[0], EventKind::NameChanged))
        .await
        .unwrap();
    h.ev_tx
        .send(ev(lis[1], EventKind::NameChanged))
        .await
        .unwrap();
    pump(&mut h, &mut mini, |m| {
        m.names().get(2).is_some_and(|n| n == "item 1")
    })
    .await;
    assert_eq!(
        mini.id_of_name("item 0"),
        Some(id0),
        "id follows the content"
    );
    assert_eq!(mini.id_of_name("item 1"), Some(id1));
    assert!(h.metrics.updates().iter().any(|u| u.rewrite));
    h.shutdown.cancel();
    h.task.await.unwrap().unwrap();
}

#[tokio::test]
async fn event_storm_beyond_the_threshold_resyncs_the_document() {
    let (fake, conn) = Fake::start(2).await;
    let (doc, _ul, _lis) = fake.list(30).await;
    let mut h = start_source(fake, conn, doc, true).await;
    let mut mini = Mini::default();
    pump(&mut h, &mut mini, |m| m.names().len() == 32).await;
    let before: Vec<SrcNodeId> = (0..30)
        .map(|i| mini.id_of_name(&format!("item {i}")).unwrap())
        .collect();
    // 500 distinct dirty nodes > resync_threshold (400): the source refetches everything.
    for i in 0..500u64 {
        h.ev_tx
            .send(ev(10_000 + i, EventKind::NameChanged))
            .await
            .unwrap();
    }
    // Unknown paths are skipped, but the count alone triggers the overload path.
    let end = Instant::now() + Duration::from_secs(5);
    while h.metrics.updates().is_empty() && Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let ups = h.metrics.updates();
    assert!(
        ups[0].resync,
        "overload must degrade to a document resync: {:?}",
        ups[0]
    );
    pump(&mut h, &mut mini, |m| m.names().len() == 32).await;
    for i in 0..30 {
        assert_eq!(
            mini.id_of_name(&format!("item {i}")),
            Some(before[i]),
            "a resync keeps logical ids"
        );
    }
    h.shutdown.cancel();
    h.task.await.unwrap().unwrap();
}

#[tokio::test]
async fn revalidate_on_read_finds_a_silent_reorder() {
    // Chromium reorders a keyed list without any structure event (paths stay, order changes).
    let (fake, conn) = Fake::start(2).await;
    let (doc, ul, lis) = fake.list(5).await;
    let mut h = start_source(fake, conn, doc, true).await;
    let mut mini = Mini::default();
    pump(&mut h, &mut mini, |m| m.names().len() == 7).await;
    let ids: Vec<SrcNodeId> = lis.iter().map(|l| SrcNodeId(key(*l).0)).collect();

    let mut rev = lis.clone();
    rev.reverse();
    h.fake.set_children(ul, rev);
    let (tx, rx) = gorca_rt::oneshot::channel();
    h._req_tx
        .send(gorca_doc_source_api::DocRequest::Revalidate {
            parent: SrcNodeId(key(ul).0),
            deadline: gorca_rt::Deadline(Instant::now() + Duration::from_secs(2)),
            reply: tx,
        })
        .await
        .unwrap();
    let got = rx.await.unwrap().unwrap();
    let want: Vec<SrcNodeId> = ids.iter().rev().copied().collect();
    assert_eq!(got.to_vec(), want, "the reply carries the new order");
    pump(&mut h, &mut mini, |m| {
        m.names().get(2).is_some_and(|n| n == "item 4")
    })
    .await;
    assert!(mini.removed.is_empty());
    h.shutdown.cancel();
    h.task.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_defunct_document_root_detaches_the_source() {
    // Navigation replaces the document accessible; the old root reports defunct.
    let (fake, conn) = Fake::start(1).await;
    let (doc, _ul, _lis) = fake.list(3).await;
    let mut h = start_source(fake, conn, doc, true).await;
    let mut mini = Mini::default();
    pump(&mut h, &mut mini, |m| m.names().len() == 5).await;
    h.ev_tx.send(ev(doc, EventKind::Defunct)).await.unwrap();
    let r = tokio::time::timeout(Duration::from_secs(2), h.task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r, Err(gorca_doc_source_api::SourceError::Detached));
}

#[tokio::test]
async fn progressive_build_delivers_the_top_of_the_page_first() {
    let (fake, conn) = Fake::start(2).await;
    // doc -> 6 sections -> 5 paragraphs each (37 nodes)
    let doc = fake.node(raw::DOCUMENT_WEB, "doc", "body", None).await;
    for s in 0..6 {
        let sec = fake
            .node(raw::SECTION, &format!("s{s}"), "section", None)
            .await;
        fake.link(doc, sec);
        for p in 0..5 {
            let para = fake
                .node(raw::PARAGRAPH, &format!("p{s}.{p}"), "p", None)
                .await;
            fake.link(sec, para);
        }
    }
    let mut h = start_source_with(fake, conn, doc, true, 8).await;
    let mut mini = Mini::default();
    pump(&mut h, &mut mini, |m| m.names().len() == 37).await;
    let (first_at, first_nodes) = h.metrics.first_block().expect("first block recorded");
    assert!(
        first_nodes < 37,
        "the first block must not be the whole page: {first_nodes}"
    );
    assert!(
        first_nodes >= 7,
        "root plus at least one section: {first_nodes}"
    );
    assert!(first_at < Duration::from_secs(2));
    let (build, total) = h.metrics.build().expect("build recorded");
    assert_eq!(total, 37);
    assert!(build.total >= first_at);
    assert_eq!(mini.names()[0], "doc");
    assert_eq!(mini.names()[1], "s0");
    h.shutdown.cancel();
    h.task.await.unwrap().unwrap();
}

// ---------------------------------------------------------------------------------------------
// Browse configuration: text tier, run leaves, Settled markers, routed events, activity

use gorca_doc_source_api::{Activity, DocEvent, DocRequest};
use gorca_model::{NodeEvent, NodeKey};

struct Browse {
    fake: Fake,
    rx: gorca_doc_source_api::DeltaReceiver,
    events: mpsc::Sender<DocEvent>,
    requests: mpsc::Sender<DocRequest>,
    shutdown: CancellationToken,
    task: tokio::task::JoinHandle<Result<(), gorca_doc_source_api::SourceError>>,
}

fn app_id() -> gorca_model::AppId {
    gorca_model::AppId {
        connector: gorca_model::ConnectorId(0),
        serial: 7,
    }
}

fn node_key(id: u64) -> NodeKey {
    NodeKey {
        app: app_id(),
        local: gorca_dbus::drain::local_id(&path_of(id)),
    }
}

async fn start_browse(fake: Fake, conn: AppConn, doc: u64) -> Browse {
    let (_unused_tx, ev_rx) = mpsc::channel(8);
    let mut cfg = SourceConfig::browse(gorca_model::TextUnit::Utf16Bom, false);
    cfg.fetch = FetchOpts {
        text: TextPolicy::All,
        ..fast_opts(Split::Whole)
    };
    cfg.settle = gorca_doc_source_atspi::SettlePolicy {
        quiet: Duration::from_millis(15),
        max_wait: Duration::from_millis(60),
        ..gorca_doc_source_atspi::SettlePolicy::default()
    };
    let (source, _metrics) = AtspiDocSource::new(Arc::new(conn), path_of(doc), cfg, ev_rx);
    let (sink, rx) = delta_channel(1 << 14);
    let (req_tx, req_rx) = mpsc::channel(8);
    let (join, _j) = join_channel(8);
    let (events, core_events) = mpsc::channel(64);
    let shutdown = CancellationToken::new();
    let ctx = DocSourceCtx {
        doc: DocId(1),
        app: app_id(),
        sink,
        requests: req_rx,
        events: core_events,
        join,
        shutdown: shutdown.clone(),
        clock: Clock::System,
    };
    let task = tokio::spawn(Box::new(source).attach(ctx));
    Browse {
        fake,
        rx,
        events,
        requests: req_tx,
        shutdown,
        task,
    }
}

/// Drain deltas until a `Settled` arrives; returns everything before it.
async fn until_settled(b: &mut Browse) -> Vec<DocDelta> {
    let end = Instant::now() + Duration::from_secs(5);
    let mut out = Vec::new();
    loop {
        match tokio::time::timeout(Duration::from_millis(50), b.rx.deltas.recv()).await {
            Ok(Some(DocDelta::Settled { .. })) => return out,
            Ok(Some(d)) => out.push(d),
            Ok(None) => panic!("sink closed"),
            Err(_) => assert!(Instant::now() < end, "no Settled; got {} deltas", out.len()),
        }
    }
}

fn upserts_of(ds: &[DocDelta]) -> Vec<gorca_model::SrcNode> {
    ds.iter()
        .filter_map(|d| match d {
            DocDelta::Upsert(v) => Some(v.clone()),
            _ => None,
        })
        .flatten()
        .collect()
}

fn text_changed(id: u64, seq: u64) -> DocEvent {
    DocEvent {
        ev: NodeEvent::TextChanged {
            node: node_key(id),
            delta: gorca_model::TextDelta::Replaced { text: None },
        },
        seq,
        at: Instant::now(),
    }
}

#[tokio::test]
async fn browse_build_splits_hypertext_into_runs_and_ends_with_settled() {
    let (fake, conn) = Fake::start(2).await;
    let doc = fake.node(raw::DOCUMENT_WEB, "page", "body", None).await;
    let p = fake.node(raw::PARAGRAPH, "", "p", None).await;
    let link = fake.node(raw::LINK, "Home", "a", None).await;
    fake.link(doc, p);
    fake.link(p, link);
    fake.set_text(p, "Hello \u{FFFC} world");
    fake.set_text(link, "Home");
    let mut b = start_browse(fake, conn, doc).await;
    let batch = until_settled(&mut b).await;
    let ups = upserts_of(&batch);
    let runs: Vec<_> = ups
        .iter()
        .filter(|n| gorca_doc_source_atspi::runs::is_run(n.id))
        .collect();
    let texts: Vec<_> = runs.iter().filter_map(|n| n.text.as_deref()).collect();
    assert!(texts.contains(&"Hello "), "{texts:?}");
    assert!(texts.contains(&" world"), "{texts:?}");
    assert!(texts.contains(&"Home"), "{texts:?}");
    assert!(runs.iter().all(|n| n.local.is_none()));
    let real = ups.iter().find(|n| n.role == Role::Paragraph).unwrap();
    assert_eq!(real.local, Some(node_key(p).local));
    assert!(real.text.is_none(), "container text is out of the node");
    let list = batch
        .iter()
        .find_map(|d| match d {
            DocDelta::Children { parent, children } if parent.0 == key(p).0 => {
                Some(children.to_vec())
            }
            _ => None,
        })
        .unwrap();
    assert_eq!(list.len(), 3);
    assert!(gorca_doc_source_atspi::runs::is_run(list[0]));
    assert_eq!(list[1].0, key(link).0);
    assert!(gorca_doc_source_atspi::runs::is_run(list[2]));
    assert!(matches!(batch.first(), Some(DocDelta::Reset { .. })));
    b.shutdown.cancel();
    let _ = b.task.await;
}

#[tokio::test]
async fn routed_core_events_refresh_the_document_and_settle() {
    let (fake, conn) = Fake::start(2).await;
    let doc = fake.node(raw::DOCUMENT_WEB, "page", "body", None).await;
    let p = fake.node(raw::PARAGRAPH, "", "p", None).await;
    fake.link(doc, p);
    fake.set_text(p, "one");
    let mut b = start_browse(fake, conn, doc).await;
    let _ = until_settled(&mut b).await;

    // The page edits the paragraph's text.
    b.fake.set_text(p, "two");
    b.events.send(text_changed(p, 1)).await.unwrap();
    let batch = until_settled(&mut b).await;
    let ups = upserts_of(&batch);
    assert!(
        ups.iter().any(|n| n.text.as_deref() == Some("two")),
        "the edited run is re-sent in place"
    );

    // An event for a node the document never saw is ignored: nothing arrives.
    b.events
        .send(DocEvent {
            ev: NodeEvent::ChildrenChanged {
                node: node_key(9999),
            },
            seq: 2,
            at: Instant::now(),
        })
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(200), b.rx.deltas.recv())
            .await
            .is_err()
    );
    b.shutdown.cancel();
    let _ = b.task.await;
}

/// An action read that did not finish is unknown and is read again (like any failed read): once
/// the page answers, the node arrives with its action and `CLICKABLE`, with no event of its own.
#[tokio::test]
async fn an_unfinished_action_read_is_retried_until_the_page_answers() {
    let (fake, conn) = Fake::start(2).await;
    let doc = fake.node(raw::DOCUMENT_WEB, "page", "body", None).await;
    let slow = fake.node(85, "", "div", None).await;
    fake.link(doc, slow);
    fake.set_action(slow, "click");
    // Slower than the 500 ms call deadline of `fast_opts`.
    fake.hang_action(slow, Duration::from_millis(900));
    let mut b = start_browse(fake, conn, doc).await;
    let first = until_settled(&mut b).await;
    let node = upserts_of(&first)
        .into_iter()
        .find(|n| n.role == Role::Panel)
        .expect("the block is in the build");
    let action = |n: &gorca_model::SrcNode| {
        n.attrs
            .iter()
            .find(|(k, _)| *k == web_attrs::DEFAULT_ACTION)
            .map(|(_, v)| v.to_string())
    };
    assert_eq!(action(&node).as_deref(), Some(web_attrs::ACTION_UNREAD));
    // The page answers now.
    b.fake.hang_action(slow, Duration::ZERO);
    let end = Instant::now() + Duration::from_secs(8);
    let mut got = None;
    while got.is_none() && Instant::now() < end {
        let batch = until_settled(&mut b).await;
        got = upserts_of(&batch)
            .into_iter()
            .find(|n| action(n).as_deref() == Some("click"));
    }
    let n = got.expect("the node was read again and is a click owner");
    assert!(
        n.rec
            .as_ref()
            .is_some_and(|r| r.sem.flags.contains(gorca_model::sem::SemFlags::CLICKABLE))
    );
    b.shutdown.cancel();
    let _ = b.task.await;
}

/// A paragraph's action is not read in the build (`lazy`: unknown); a probe reads it and pushes
/// the node again, as `click` or as `none`, before it answers.
#[tokio::test]
async fn a_probe_reads_the_action_of_a_lazy_paragraph_and_pushes_it_before_it_answers() {
    let (fake, conn) = Fake::start(2).await;
    let doc = fake.node(raw::DOCUMENT_WEB, "page", "body", None).await;
    let owner = fake.node(raw::PARAGRAPH, "", "p", None).await;
    let plain = fake.node(raw::PARAGRAPH, "", "p", None).await;
    fake.link(doc, owner);
    fake.link(doc, plain);
    fake.set_action(owner, "click");
    fake.set_action(plain, "");
    let mut b = start_browse(fake, conn, doc).await;
    let first = until_settled(&mut b).await;
    let action = |n: &gorca_model::SrcNode| {
        n.attrs
            .iter()
            .find(|(k, _)| *k == web_attrs::DEFAULT_ACTION)
            .map(|(_, v)| v.to_string())
    };
    let paragraphs: Vec<_> = upserts_of(&first)
        .into_iter()
        .filter(|n| n.role == Role::Paragraph)
        .collect();
    assert_eq!(paragraphs.len(), 2);
    for n in &paragraphs {
        assert_eq!(action(n).as_deref(), Some(web_attrs::ACTION_LAZY));
        assert!(
            b.fake.tree.lock().unwrap().named.is_empty(),
            "no call in the build"
        );
    }
    let ids: Vec<SrcNodeId> = paragraphs.iter().map(|n| n.id).collect();
    let (reply, rx) = tokio::sync::oneshot::channel();
    b.requests
        .send(gorca_doc_source_api::DocRequest::ProbeActions {
            nodes: ids.clone(),
            deadline: gorca_rt::Deadline(Instant::now() + Duration::from_secs(2)),
            reply,
        })
        .await
        .unwrap();
    let none = rx.await.unwrap().unwrap();
    // The owner is pushed (re-read, with its action) before the answer; the other is named.
    let batch = until_settled(&mut b).await;
    let pushed: Vec<_> = upserts_of(&batch)
        .into_iter()
        .filter(|n| n.role == Role::Paragraph)
        .collect();
    assert_eq!(pushed.len(), 1, "only the owner is rewritten");
    assert_eq!(action(&pushed[0]).as_deref(), Some("click"));
    assert_eq!(none.len(), 1);
    assert_ne!(none[0], pushed[0].id);
    b.shutdown.cancel();
    let _ = b.task.await;
}

/// A retry of a still-hung node runs on a task of its own: a real update that arrives meanwhile
/// is applied and pushed without waiting for it.
#[tokio::test]
async fn a_hung_retry_never_delays_a_real_update() {
    let (fake, conn) = Fake::start(2).await;
    let doc = fake.node(raw::DOCUMENT_WEB, "page", "body", None).await;
    let hung = fake.node(85, "", "div", None).await;
    let p = fake.node(raw::PARAGRAPH, "", "p", None).await;
    fake.link(doc, hung);
    fake.link(doc, p);
    fake.set_action(hung, "click");
    fake.hang_action(hung, Duration::from_secs(3600));
    fake.set_text(p, "one");
    let mut b = start_browse(fake, conn, doc).await;
    let _ = until_settled(&mut b).await;
    // The first retry is due 0.5 s after the build and then reads for up to 500 ms.
    tokio::time::sleep(Duration::from_millis(550)).await;
    b.fake.set_text(p, "two");
    let t0 = Instant::now();
    b.events.send(text_changed(p, 1)).await.unwrap();
    let batch = until_settled(&mut b).await;
    let took = t0.elapsed();
    assert!(
        upserts_of(&batch)
            .iter()
            .any(|n| n.text.as_deref() == Some("two")),
        "the edit is pushed"
    );
    assert!(
        took < Duration::from_millis(300),
        "a real update waited {took:?} behind a retry"
    );
    b.shutdown.cancel();
    let _ = b.task.await;
}

#[tokio::test]
async fn a_dormant_source_marks_only_and_a_wake_rebuilds_with_ids_kept() {
    let (fake, conn) = Fake::start(2).await;
    let doc = fake.node(raw::DOCUMENT_WEB, "page", "body", None).await;
    let p = fake.node(raw::PARAGRAPH, "", "p", None).await;
    fake.link(doc, p);
    fake.set_text(p, "one");
    let mut b = start_browse(fake, conn, doc).await;
    let first = until_settled(&mut b).await;
    let run_before = upserts_of(&first)
        .into_iter()
        .find(|n| gorca_doc_source_atspi::runs::is_run(n.id))
        .map(|n| n.id)
        .unwrap();

    b.requests
        .send(DocRequest::SetActivity(Activity::Dormant))
        .await
        .unwrap();
    b.fake.set_text(p, "two");
    b.events.send(text_changed(p, 1)).await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(250), b.rx.deltas.recv())
            .await
            .is_err(),
        "a dormant document does no IPC and pushes nothing"
    );
    b.requests
        .send(DocRequest::SetActivity(Activity::Awake))
        .await
        .unwrap();
    let batch = until_settled(&mut b).await;
    let ups = upserts_of(&batch);
    let run_after = ups
        .iter()
        .find(|n| n.text.as_deref() == Some("two"))
        .map(|n| n.id);
    assert_eq!(run_after, Some(run_before), "the run keeps its id");

    // An explicit rebuild settles even when nothing changed.
    b.requests.send(DocRequest::Rebuild).await.unwrap();
    let _ = until_settled(&mut b).await;
    b.shutdown.cancel();
    let _ = b.task.await;
}

#[tokio::test]
async fn the_parent_walk_finds_the_topmost_document_and_a_search_finds_any() {
    use gorca_doc_source_atspi::factory::{any_document, top_document};
    let (fake, conn) = Fake::start(1).await;
    // page(doc) -> section -> iframe(doc) -> p ; and a chrome-like sibling without a document
    let app = fake.node(raw::APPLICATION, "app", "app", None).await;
    let page = fake.node(raw::DOCUMENT_WEB, "page", "body", None).await;
    let sec = fake.node(raw::SECTION, "", "section", None).await;
    let inner = fake.node(raw::DOCUMENT_WEB, "inner", "body", None).await;
    let p = fake.node(raw::PARAGRAPH, "", "p", None).await;
    let chrome = fake.node(raw::PUSH_BUTTON, "tab", "button", None).await;
    fake.link(app, page);
    fake.link(app, chrome);
    fake.link(page, sec);
    fake.link(sec, inner);
    fake.link(inner, p);
    assert_eq!(
        top_document(&conn, &path_of(p)).await,
        Some(path_of(page)),
        "a nested document belongs to the top-level one"
    );
    assert_eq!(top_document(&conn, &path_of(chrome)).await, None);
    // The search starts at the well-known root path, which the fake does not serve: build a
    // fake whose node 0 is not special, so only check that a miss is a clean `None`.
    assert_eq!(any_document(&conn).await, None);
}

// ---------------------------------------------------------------------------------------------
// The off-screen frame wake (`EngineQuirks::wake_offscreen_frames`), M9 review fixes M-1, M-2.

mod frame_wake {
    use super::*;
    use gorca_doc_source_atspi::source::EngineQuirks;

    /// A page whose scroll offset the fake Component interface moves and measures: a node at
    /// page position `top` has its screen y at `top - offset`.
    #[derive(Default)]
    struct Page {
        offset: i32,
        /// (path id, member, time) of every scroll call.
        log: Vec<(u64, &'static str, Instant)>,
    }
    type Shared = Arc<Mutex<Page>>;

    struct Comp {
        page: Shared,
        id: u64,
        top: i32,
    }

    #[zbus::interface(name = "org.a11y.atspi.Component")]
    impl Comp {
        fn scroll_to(&self, _kind: u32) -> bool {
            let mut p = self.page.lock().unwrap();
            p.log.push((self.id, "ScrollTo", Instant::now()));
            p.offset = self.top;
            true
        }

        fn scroll_to_point(&self, _coord: u32, _x: i32, y: i32) -> bool {
            let mut p = self.page.lock().unwrap();
            p.log.push((self.id, "ScrollToPoint", Instant::now()));
            p.offset = self.top - y;
            true
        }

        fn get_extents(&self, _coord: u32) -> (i32, i32, i32, i32) {
            let p = self.page.lock().unwrap();
            (10, self.top - p.offset, 200, 20)
        }
    }

    async fn comp(fake: &Fake, page: &Shared, id: u64, top: i32) {
        for s in &fake.servers {
            s.object_server()
                .at(
                    path_of(id).as_str(),
                    Comp {
                        page: Arc::clone(page),
                        id,
                        top,
                    },
                )
                .await
                .unwrap();
        }
    }

    fn not_showing(fake: &Fake, id: u64) {
        fake.tree.lock().unwrap().nodes.get_mut(&id).unwrap().state &= !(1 << 25);
    }

    async fn start_blink(fake: Fake, conn: AppConn, doc: u64) -> Browse {
        let (_unused_tx, ev_rx) = mpsc::channel(8);
        let mut cfg = SourceConfig::browse(gorca_model::TextUnit::Scalar, true);
        cfg.quirks = EngineQuirks::blink(true);
        cfg.fetch = FetchOpts {
            text: TextPolicy::All,
            ..fast_opts(Split::Whole)
        };
        let (source, _metrics) = AtspiDocSource::new(Arc::new(conn), path_of(doc), cfg, ev_rx);
        let (sink, rx) = delta_channel(1 << 14);
        let (req_tx, req_rx) = mpsc::channel(8);
        let (join, _j) = join_channel(8);
        let (events, core_events) = mpsc::channel(64);
        let shutdown = CancellationToken::new();
        let ctx = DocSourceCtx {
            doc: DocId(1),
            app: app_id(),
            sink,
            requests: req_rx,
            events: core_events,
            join,
            shutdown: shutdown.clone(),
            clock: Clock::System,
        };
        let task = tokio::spawn(Box::new(source).attach(ctx));
        Browse {
            fake,
            rx,
            events,
            requests: req_tx,
            shutdown,
            task,
        }
    }

    fn members(page: &Shared) -> Vec<(u64, &'static str)> {
        page.lock()
            .unwrap()
            .log
            .iter()
            .map(|(i, m, _)| (*i, *m))
            .collect()
    }

    /// An article whose first screen has no link, button or list item (only a heading and a
    /// paragraph) and an embedded cross-site frame further down: the frame is scrolled into
    /// view, and the page is back at exactly the original offset (here a page that was
    /// scrolled 130 px when the document was built).
    #[tokio::test]
    async fn frame_wake_restores_the_exact_scroll_offset_on_a_text_only_page() {
        let (fake, conn) = Fake::start(2).await;
        let page: Shared = Arc::default();
        page.lock().unwrap().offset = 130;
        let doc = fake.node(raw::DOCUMENT_WEB, "page", "body", None).await;
        let h = fake.node(raw::HEADING, "Title", "h1", None).await;
        let p = fake.node(raw::PARAGRAPH, "", "p", None).await;
        let fr = fake.node(28, "Video", "iframe", None).await;
        fake.link(doc, h);
        fake.link(doc, p);
        fake.link(doc, fr);
        fake.set_text(h, "Title");
        fake.set_text(p, "Some text.");
        not_showing(&fake, fr);
        comp(&fake, &page, h, 150).await;
        comp(&fake, &page, p, 400).await;
        comp(&fake, &page, fr, 5000).await;
        let mut b = start_blink(fake, conn, doc).await;
        let _ = until_settled(&mut b).await;
        tokio::time::sleep(Duration::from_millis(2500)).await;
        let calls = members(&page);
        let offset = page.lock().unwrap().offset;
        b.shutdown.cancel();
        let _ = b.task.await;
        assert!(
            calls.contains(&(fr, "ScrollTo")),
            "the frame was scrolled into view: {calls:?}"
        );
        assert!(
            calls.iter().any(|(_, m)| *m == "ScrollToPoint"),
            "the page was scrolled back: {calls:?}"
        );
        assert_eq!(
            offset, 130,
            "the original scroll offset is restored exactly: {calls:?}"
        );
    }

    /// The user scrolls while the frame wakes: the viewport is theirs, nothing is restored.
    #[tokio::test]
    async fn frame_wake_never_overrides_a_scroll_the_user_made_meanwhile() {
        let (fake, conn) = Fake::start(2).await;
        let page: Shared = Arc::default();
        let doc = fake.node(raw::DOCUMENT_WEB, "page", "body", None).await;
        let h = fake.node(raw::HEADING, "Title", "h1", None).await;
        let fr = fake.node(28, "Video", "iframe", None).await;
        fake.link(doc, h);
        fake.link(doc, fr);
        fake.set_text(h, "Title");
        not_showing(&fake, fr);
        comp(&fake, &page, h, 50).await;
        comp(&fake, &page, fr, 5000).await;
        let mut b = start_blink(fake, conn, doc).await;
        let _ = until_settled(&mut b).await;
        // Wait for the wake's scroll, then scroll like a user would.
        let t0 = Instant::now();
        while !members(&page).contains(&(fr, "ScrollTo")) {
            assert!(
                t0.elapsed() < Duration::from_secs(5),
                "the frame was never scrolled"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
        page.lock().unwrap().offset = 777;
        tokio::time::sleep(Duration::from_millis(2000)).await;
        let calls = members(&page);
        let offset = page.lock().unwrap().offset;
        b.shutdown.cancel();
        let _ = b.task.await;
        assert_eq!(offset, 777, "the user's scroll position stays: {calls:?}");
        assert!(
            !calls.iter().any(|(_, m)| *m == "ScrollToPoint"),
            "no restore after a user scroll: {calls:?}"
        );
    }

    /// A page with nothing in view to measure the position against is left alone.
    #[tokio::test]
    async fn frame_wake_does_nothing_when_no_node_is_in_view() {
        let (fake, conn) = Fake::start(2).await;
        let page: Shared = Arc::default();
        let doc = fake.node(raw::DOCUMENT_WEB, "page", "body", None).await;
        let h = fake.node(raw::HEADING, "Title", "h1", None).await;
        let fr = fake.node(28, "Video", "iframe", None).await;
        fake.link(doc, h);
        fake.link(doc, fr);
        not_showing(&fake, h);
        not_showing(&fake, fr);
        comp(&fake, &page, h, 50).await;
        comp(&fake, &page, fr, 5000).await;
        let mut b = start_blink(fake, conn, doc).await;
        let _ = until_settled(&mut b).await;
        tokio::time::sleep(Duration::from_millis(800)).await;
        let calls = members(&page);
        b.shutdown.cancel();
        let _ = b.task.await;
        assert!(
            calls.is_empty(),
            "no scrolling without a way back: {calls:?}"
        );
    }

    /// The document closes (navigation) right after its build: the frame wake stops with it.
    #[tokio::test]
    async fn frame_wake_stops_with_the_source() {
        let (fake, conn) = Fake::start(2).await;
        let page: Shared = Arc::default();
        let doc = fake.node(raw::DOCUMENT_WEB, "page", "body", None).await;
        let h = fake.node(raw::HEADING, "Title", "h1", None).await;
        fake.link(doc, h);
        comp(&fake, &page, h, 50).await;
        for i in 0..4 {
            let fr = fake.node(28, &format!("Ad {i}"), "iframe", None).await;
            fake.link(doc, fr);
            not_showing(&fake, fr);
            comp(&fake, &page, fr, 3000 + 100 * i).await;
        }
        let mut b = start_blink(fake, conn, doc).await;
        let _ = until_settled(&mut b).await;
        b.shutdown.cancel();
        let _ = b.task.await;
        let closed = Instant::now();
        tokio::time::sleep(Duration::from_millis(3500)).await;
        let after: Vec<u64> = page
            .lock()
            .unwrap()
            .log
            .iter()
            .filter(|(_, _, t)| *t > closed)
            .map(|(i, _, _)| *i)
            .collect();
        assert!(
            after.is_empty(),
            "frames of a closed document were still scrolled into view: {after:?}"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Actions on nodes the page replaced

/// Ask the source for a click on `node` and return its answer.
async fn click(b: &Browse, node: SrcNodeId) -> Result<(), gorca_doc_source_api::SourceError> {
    let (reply, rx) = gorca_rt::oneshot::channel();
    b.requests
        .send(DocRequest::Action {
            node,
            act: gorca_model::DocAction::Click,
            deadline: gorca_rt::Deadline(Instant::now() + Duration::from_secs(2)),
            reply,
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), rx)
        .await
        .expect("the source answers")
        .expect("reply sent")
        .map(|_| ())
}

async fn invoke(
    b: &Browse,
    node: SrcNodeId,
    class: gorca_model::ActionClass,
) -> Result<(), gorca_doc_source_api::SourceError> {
    let (reply, rx) = gorca_rt::oneshot::channel();
    b.requests
        .send(DocRequest::Action {
            node,
            act: gorca_model::DocAction::Invoke(class),
            deadline: gorca_rt::Deadline(Instant::now() + Duration::from_secs(2)),
            reply,
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), rx)
        .await
        .expect("the source answers")
        .expect("reply sent")
        .map(|_| ())
}

async fn browse_list() -> (Browse, u64, Vec<u64>, Vec<SrcNodeId>) {
    let (fake, conn) = Fake::start(2).await;
    let (doc, ul, lis) = fake.list(3).await;
    let mut b = start_browse(fake, conn, doc).await;
    let first = until_settled(&mut b).await;
    let ups = upserts_of(&first);
    let ids = (0..3)
        .map(|i| {
            ups.iter()
                .find(|n| n.name.as_deref() == Some(format!("item {i}").as_str()))
                .map(|n| n.id)
                .expect("list item mirrored")
        })
        .collect();
    (b, ul, lis, ids)
}

#[tokio::test]
async fn a_click_on_a_live_node_does_one_action_on_that_object() {
    let (b, _ul, lis, ids) = browse_list().await;
    click(&b, ids[1]).await.unwrap();
    assert_eq!(b.fake.tree.lock().unwrap().acted, vec![lis[1]]);
    b.shutdown.cancel();
    let _ = b.task.await;
}

/// Enter acts on the innermost object at the cursor; an object the engine gives no action
/// (empty name, Blink's `doDefault`) is not clicked, one that has an action (`clickAncestor` on a
/// descendant of an owner) is.
#[tokio::test]
async fn a_click_is_made_only_on_an_object_with_a_usable_action() {
    let (b, _ul, lis, ids) = browse_list().await;
    b.fake.set_action(lis[0], "");
    b.fake.set_action(lis[1], "doDefault");
    b.fake.set_action(lis[2], "clickAncestor");
    for (i, want_ok) in [(0, false), (1, false), (2, true)] {
        let r = click(&b, ids[i]).await;
        assert_eq!(r.is_ok(), want_ok, "item {i}: {r:?}");
    }
    assert_eq!(b.fake.tree.lock().unwrap().acted, vec![lis[2]]);
    b.shutdown.cancel();
    let _ = b.task.await;
}

/// G-4: an `Invoke` class picks the object's action by `Action.GetName(i)` and runs its real
/// index (not always action 0), and an object without a matching action is refused.
#[tokio::test]
async fn invoke_action_class_runs_the_index_named_for_that_class() {
    use gorca_model::ActionClass;
    let (b, _ul, lis, ids) = browse_list().await;
    // Action 0 is the context menu, action 1 is click: each class must reach its own index.
    b.fake.set_actions(lis[2], &["show-context-menu", "click"]);
    invoke(&b, ids[2], ActionClass::ShowContextMenu)
        .await
        .unwrap();
    invoke(&b, ids[2], ActionClass::Click).await.unwrap();
    invoke(&b, ids[2], ActionClass::Press).await.unwrap();
    assert_eq!(
        b.fake.tree.lock().unwrap().acted_index,
        vec![(lis[2], 0), (lis[2], 1), (lis[2], 1)],
        "each class ran the matching action index"
    );
    // No action of this class: refused, nothing run.
    b.fake.set_actions(lis[0], &["press"]);
    let r = invoke(&b, ids[0], ActionClass::ShowContextMenu).await;
    assert!(
        matches!(r, Err(gorca_doc_source_api::SourceError::Refused)),
        "{r:?}"
    );
    assert_eq!(b.fake.tree.lock().unwrap().acted_index.len(), 3);
    b.shutdown.cancel();
    let _ = b.task.await;
}

/// Action names have priority order within a class: two names of the same class run the
/// higher-priority name's index, whatever its position in the object's action list.
#[tokio::test]
async fn invoke_action_class_honours_name_priority_over_action_index() {
    use gorca_model::ActionClass;
    let (b, _ul, lis, ids) = browse_list().await;
    // `open` is action 0, `click` is action 1: Click prefers `click`, Open prefers `open`.
    b.fake.set_actions(lis[0], &["open", "click"]);
    invoke(&b, ids[0], ActionClass::Click).await.unwrap();
    invoke(&b, ids[0], ActionClass::Open).await.unwrap();
    // `show-menu` is action 0, `expand` is action 1: Expand prefers `expand`.
    b.fake.set_actions(lis[1], &["show-menu", "expand"]);
    invoke(&b, ids[1], ActionClass::Expand).await.unwrap();
    assert_eq!(
        b.fake.tree.lock().unwrap().acted_index,
        vec![(lis[0], 1), (lis[0], 0), (lis[1], 1)],
        "each class ran its highest-priority matching action"
    );
    b.shutdown.cancel();
    let _ = b.task.await;
}

/// Enter (Click) keeps the old fallback for objects whose sole action is a real name outside
/// the Click list (Qt checkables expose `toggle`/`check`/`select`/`expand`): action 0 runs
/// when no listed name matched, and an explicit default/empty name is still refused.
#[tokio::test]
async fn click_falls_back_to_action_zero_for_unlisted_real_names() {
    use gorca_model::ActionClass;
    let (b, _ul, lis, ids) = browse_list().await;
    for (i, name, class) in [
        (0, "toggle", ActionClass::Toggle),
        (1, "check", ActionClass::Toggle),
        (2, "select", ActionClass::Select),
    ] {
        b.fake.set_action(lis[i], name);
        click(&b, ids[i]).await.unwrap();
        invoke(&b, ids[i], ActionClass::Click).await.unwrap();
        invoke(&b, ids[i], class).await.unwrap();
    }
    b.fake.set_action(lis[2], "expand");
    click(&b, ids[2]).await.unwrap();
    invoke(&b, ids[2], ActionClass::Click).await.unwrap();
    invoke(&b, ids[2], ActionClass::Expand).await.unwrap();
    // No name from the Click list, but action 1 is `press`: the listed name beats the fallback.
    b.fake.set_actions(lis[0], &["toggle", "press"]);
    invoke(&b, ids[0], ActionClass::Click).await.unwrap();
    // A default action at index 0 is not a usable Click fallback.
    b.fake.set_action(lis[1], "none");
    let r = click(&b, ids[1]).await;
    assert!(
        matches!(r, Err(gorca_doc_source_api::SourceError::Refused)),
        "{r:?}"
    );
    assert_eq!(
        b.fake.tree.lock().unwrap().acted_index,
        vec![
            (lis[0], 0),
            (lis[0], 0),
            (lis[0], 0),
            (lis[1], 0),
            (lis[1], 0),
            (lis[1], 0),
            (lis[2], 0),
            (lis[2], 0),
            (lis[2], 0),
            (lis[2], 0),
            (lis[2], 0),
            (lis[2], 0),
            (lis[0], 1),
        ],
        "unlisted names ran action 0; `press` won at index 1; `none` was refused"
    );
    b.shutdown.cancel();
    let _ = b.task.await;
}

#[tokio::test]
async fn a_click_on_a_replaced_node_follows_its_identity_to_the_live_object() {
    let (b, ul, lis, ids) = browse_list().await;
    // The page re-rendered the row: a brand-new object, same role, name and DOM id; no event has
    // reached the source yet.
    let fresh = b
        .fake
        .node(raw::LIST_ITEM, "item 1", "li", Some("item-1"))
        .await;
    b.fake.set_children(ul, vec![lis[0], fresh, lis[2]]);
    b.fake.unregister(lis[1]).await;
    click(&b, ids[1]).await.unwrap();
    assert_eq!(
        b.fake.tree.lock().unwrap().acted,
        vec![fresh],
        "the action reaches the new object, once"
    );
    b.shutdown.cancel();
    let _ = b.task.await;
}

#[tokio::test]
async fn a_click_never_lands_on_another_element_when_the_node_is_gone() {
    // Replaced by an item with other content in the same slot: not the same item.
    let (b, ul, lis, ids) = browse_list().await;
    let other = b
        .fake
        .node(raw::LIST_ITEM, "item 1 (3 new messages)", "li", None)
        .await;
    b.fake.set_children(ul, vec![lis[0], other, lis[2]]);
    b.fake.unregister(lis[1]).await;
    let r = click(&b, ids[1]).await;
    assert!(
        matches!(r, Err(gorca_doc_source_api::SourceError::Gone)),
        "{r:?}"
    );
    assert!(b.fake.tree.lock().unwrap().acted.is_empty());
    b.shutdown.cancel();
    let _ = b.task.await;

    // Removed outright.
    let (b, ul, lis, ids) = browse_list().await;
    b.fake.set_children(ul, vec![lis[0], lis[2]]);
    b.fake.unregister(lis[1]).await;
    let r = click(&b, ids[1]).await;
    assert!(
        matches!(r, Err(gorca_doc_source_api::SourceError::Gone)),
        "{r:?}"
    );
    assert!(b.fake.tree.lock().unwrap().acted.is_empty());
    b.shutdown.cancel();
    let _ = b.task.await;
}

#[tokio::test]
async fn duplicate_names_are_ambiguous_so_the_click_is_refused_not_shifted() {
    let (fake, conn) = Fake::start(2).await;
    let (doc, ul, lis) = fake.list(3).await;
    for li in &lis {
        fake.rename(*li, "Reply");
    }
    let mut b = start_browse(fake, conn, doc).await;
    let first = until_settled(&mut b).await;
    let ids: Vec<SrcNodeId> = upserts_of(&first)
        .iter()
        .filter(|n| n.name.as_deref() == Some("Reply"))
        .map(|n| n.id)
        .collect();
    assert_eq!(ids.len(), 3);
    // The page drops the first reply and re-renders the other two as new objects without DOM
    // ids. The user is on the second reply, which is now the first of the two new ones; the
    // identity ladder pairs duplicates in sibling order, so it cannot be told from the third.
    let f1 = b.fake.node(raw::LIST_ITEM, "Reply", "li", None).await;
    let f2 = b.fake.node(raw::LIST_ITEM, "Reply", "li", None).await;
    b.fake.set_children(ul, vec![f1, f2]);
    for li in &lis {
        b.fake.unregister(*li).await;
    }
    let r = click(&b, ids[1]).await;
    assert!(
        matches!(r, Err(gorca_doc_source_api::SourceError::Gone)),
        "{r:?}"
    );
    assert!(b.fake.tree.lock().unwrap().acted.is_empty());
    b.shutdown.cancel();
    let _ = b.task.await;
}

// ---------------------------------------------------------------------------------------------
// CHR-0: act only on what was spoken, and repairs that do not block the request loop

#[tokio::test]
async fn a_click_on_an_object_that_no_longer_says_what_was_spoken_is_refused() {
    let (b, _ul, lis, ids) = browse_list().await;
    // The page re-used the object for another row: same object, new name, no event yet.
    b.fake.rename(lis[1], "item 1 (draft)");
    let r = click(&b, ids[1]).await;
    assert!(
        matches!(&r, Err(gorca_doc_source_api::SourceError::Displaced(Some(n))) if &**n == "item 1 (draft)"),
        "{r:?}"
    );
    assert!(b.fake.tree.lock().unwrap().acted.is_empty());
    // An untouched sibling still clicks.
    click(&b, ids[2]).await.unwrap();
    assert_eq!(b.fake.tree.lock().unwrap().acted, vec![lis[2]]);
    b.shutdown.cancel();
    let _ = b.task.await;
}

#[tokio::test]
async fn text_requests_are_served_while_a_repair_fetches() {
    let (fake, conn) = Fake::start(2).await;
    let doc = fake.node(raw::DOCUMENT_WEB, "page", "body", None).await;
    let p = fake.node(raw::PARAGRAPH, "", "p", None).await;
    fake.link(doc, p);
    fake.set_text(p, "one");
    let mut b = start_browse(fake, conn, doc).await;
    let first = until_settled(&mut b).await;
    let para = upserts_of(&first)
        .into_iter()
        .find(|n| n.role == Role::Paragraph)
        .map(|n| n.id)
        .expect("paragraph mirrored");
    // The repair role pass now takes 400 ms.
    b.fake
        .tree
        .lock()
        .unwrap()
        .nodes
        .get_mut(&p)
        .unwrap()
        .role_delay = Duration::from_millis(400);
    let (reply, repaired) = gorca_rt::oneshot::channel();
    b.requests
        .send(DocRequest::Repair {
            cheap_check: false,
            reply,
        })
        .await
        .unwrap();
    let t = Instant::now();
    let (reply, text) = gorca_rt::oneshot::channel();
    b.requests
        .send(DocRequest::Text {
            node: para,
            range: 0..3,
            deadline: gorca_rt::Deadline(Instant::now() + Duration::from_secs(2)),
            reply,
        })
        .await
        .unwrap();
    let got = tokio::time::timeout(Duration::from_secs(3), text)
        .await
        .expect("the text answers")
        .expect("reply sent");
    assert_eq!(got.as_deref(), Ok("one"));
    assert!(
        t.elapsed() < Duration::from_millis(300),
        "the text request waited for the repair: {:?}",
        t.elapsed()
    );
    // The repair itself still ends, with a report and a Settled marker.
    let report = tokio::time::timeout(Duration::from_secs(5), repaired)
        .await
        .expect("the repair answers")
        .expect("reply sent")
        .expect("repair ok");
    assert!(report.took >= Duration::from_millis(350), "{report:?}");
    assert!(!report.failed);
    let _ = until_settled(&mut b).await;
    b.shutdown.cancel();
    let _ = b.task.await;
}

#[tokio::test]
async fn growth_without_events_stays_invisible_until_a_repair_finds_it() {
    // Chromium sends no children-changed:add while a page loads and nothing when the load ends:
    // the tree grows under a known node and the source is told nothing (step 0, CHR-0).
    let (fake, conn) = Fake::start(2).await;
    let doc = fake.node(raw::DOCUMENT_WEB, "page", "body", None).await;
    let main = fake.node(raw::SECTION, "App", "main", None).await;
    fake.link(doc, main);
    let mut b = start_browse(fake, conn, doc).await;
    let _ = until_settled(&mut b).await;
    for i in 0..40 {
        let p = b
            .fake
            .node(raw::PARAGRAPH, "", "p", Some(&format!("p{i}")))
            .await;
        b.fake.set_text(p, &format!("paragraph {i}"));
        b.fake.link(main, p);
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(400), b.rx.deltas.recv())
            .await
            .is_err(),
        "no event, so nothing is pushed"
    );
    let (reply, report) = gorca_rt::oneshot::channel();
    b.requests
        .send(DocRequest::Repair {
            cheap_check: false,
            reply,
        })
        .await
        .unwrap();
    let pushed = until_settled(&mut b).await;
    let report = report.await.unwrap().unwrap();
    assert!(report.nodes >= 42, "{report:?}");
    assert!(!report.failed);
    let paragraphs = upserts_of(&pushed)
        .iter()
        .filter(|n| n.role == Role::Paragraph)
        .count();
    assert_eq!(paragraphs, 40, "every grown paragraph reaches the mirror");
    b.shutdown.cancel();
    let _ = b.task.await;
}

#[tokio::test]
async fn a_heavy_subtree_is_expanded_by_the_next_fetch_so_no_get_tree_covers_it_whole() {
    // CHR-0 B-3: a GetTree on a big subtree blocks the browser's main thread for its whole
    // length. The first fetch finds the heavy root; the next one splits it with GetChildren.
    let (fake, conn) = Fake::start(3).await;
    let doc = fake.node(raw::DOCUMENT_WEB, "doc", "body", None).await;
    let big = fake.node(raw::SECTION, "big", "section", None).await;
    let small = fake.node(raw::SECTION, "small", "section", None).await;
    fake.link(doc, big);
    fake.link(doc, small);
    for i in 0..60 {
        let p = fake.node(raw::PARAGRAPH, &format!("p{i}"), "p", None).await;
        fake.link(big, p);
    }
    let sp = fake.node(raw::PARAGRAPH, "only", "p", None).await;
    fake.link(small, sp);
    let conn = Arc::new(conn);
    let interner = Arc::new(AttrInterner::default());
    let mut paths = PathTable::default();
    let mut opts = fast_opts(Split::Frontier {
        min_subtrees: 2,
        max_depth: 1,
    });
    opts.heavy_nodes = 30;
    let first = fetch_document(&conn, &interner, &mut paths, &path_of(doc), &opts)
        .await
        .unwrap();
    assert_eq!(first.timings.heavy_roots, vec![path_of(big)]);
    assert!(first.timings.heaviest_get_tree_nodes >= 61);

    opts.heavy = Arc::new(first.timings.heavy_roots.iter().cloned().collect());
    let second = fetch_document(&conn, &interner, &mut paths, &path_of(doc), &opts)
        .await
        .unwrap();
    assert!(
        second.timings.heaviest_get_tree_nodes <= 2,
        "the heavy section was fetched in pieces: {} nodes in the biggest call",
        second.timings.heaviest_get_tree_nodes
    );
    assert!(second.timings.heavy_roots.is_empty());
    // The same document either way.
    assert_eq!(first.block.nodes.len(), second.block.nodes.len());
}

#[tokio::test]
async fn incremental_updates_are_applied_while_a_repair_runs_and_survive_it() {
    // Review F-1: a repair used to freeze every event-driven update for its whole length.
    let (fake, conn) = Fake::start(2).await;
    let doc = fake.node(raw::DOCUMENT_WEB, "page", "body", None).await;
    let p = fake.node(raw::PARAGRAPH, "", "p", None).await;
    fake.link(doc, p);
    fake.set_text(p, "one");
    let mut b = start_browse(fake, conn, doc).await;
    let first = until_settled(&mut b).await;
    let doc_id = upserts_of(&first)
        .into_iter()
        .find(|n| n.role == Role::DocumentWeb)
        .map(|n| n.id)
        .expect("document mirrored");
    // The repair's role pass takes about 450 ms.
    b.fake
        .tree
        .lock()
        .unwrap()
        .nodes
        .get_mut(&p)
        .unwrap()
        .role_delay = Duration::from_millis(450);
    let (reply, repaired) = gorca_rt::oneshot::channel();
    b.requests
        .send(DocRequest::Repair {
            cheap_check: false,
            reply,
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    // The page adds a paragraph and says so (an ordinary incremental update).
    let q = b.fake.node(raw::PARAGRAPH, "", "p", Some("q")).await;
    b.fake.set_text(q, "fresh");
    b.fake.link(doc, q);
    let t = Instant::now();
    b.events
        .send(DocEvent {
            ev: NodeEvent::ChildrenChanged {
                node: node_key(doc),
            },
            seq: 1,
            at: Instant::now(),
        })
        .await
        .unwrap();
    let mut all: Vec<DocDelta> = Vec::new();
    let mut fresh_id = None;
    let mut seen_after = None;
    let end = Instant::now() + Duration::from_secs(3);
    while Instant::now() < end && fresh_id.is_none() {
        if let Ok(Some(d)) =
            tokio::time::timeout(Duration::from_millis(20), b.rx.deltas.recv()).await
        {
            if let DocDelta::Upsert(v) = &d
                && v.iter().any(|n| n.text.as_deref() == Some("fresh"))
                && let Some(n) = v.iter().find(|n| n.role == Role::Paragraph)
            {
                fresh_id = Some(n.id);
                seen_after = Some(t.elapsed());
            }
            all.push(d);
        }
    }
    let seen_after = seen_after.expect("the incremental add reached the sink");
    assert!(
        seen_after < Duration::from_millis(250),
        "the update waited behind the repair: {seen_after:?}"
    );
    // The repair ends (its snapshot may predate the add) and the add is still there afterwards.
    let report = tokio::time::timeout(Duration::from_secs(5), repaired)
        .await
        .expect("the repair answers")
        .expect("reply sent")
        .expect("repair ok");
    assert!(!report.failed);
    let end = Instant::now() + Duration::from_millis(1200);
    while Instant::now() < end {
        if let Ok(Some(d)) =
            tokio::time::timeout(Duration::from_millis(50), b.rx.deltas.recv()).await
        {
            all.push(d);
        }
    }
    let id = fresh_id.unwrap();
    // From the moment the update added the node, nothing may take it away again, not even for
    // one publish: no removal of it and no child list of the document without it (D-1).
    for d in &all {
        match d {
            DocDelta::Removed(v) => assert!(!v.contains(&id), "the node was removed: {all:?}"),
            DocDelta::Children { parent, children } if *parent == doc_id => {
                assert!(children.contains(&id), "a list dropped the node: {all:?}");
            }
            DocDelta::Children { .. }
            | DocDelta::Reset { .. }
            | DocDelta::Upsert(_)
            | DocDelta::Text { .. }
            | DocDelta::Hint(_)
            | DocDelta::Settled { .. } => {}
        }
    }
    b.shutdown.cancel();
    let _ = b.task.await;
}

#[tokio::test]
async fn a_guessed_repair_is_answered_by_the_cheap_look_when_nothing_changed() {
    let (fake, conn) = Fake::start(2).await;
    let doc = fake.node(raw::DOCUMENT_WEB, "page", "body", None).await;
    let main = fake.node(raw::SECTION, "App", "main", None).await;
    fake.link(doc, main);
    let mut b = start_browse(fake, conn, doc).await;
    let _ = until_settled(&mut b).await;
    let ask = |b: &Browse, cheap: bool| {
        let (reply, rx) = gorca_rt::oneshot::channel();
        let tx = b.requests.clone();
        async move {
            tx.send(DocRequest::Repair {
                cheap_check: cheap,
                reply,
            })
            .await
            .unwrap();
            tokio::time::timeout(Duration::from_secs(5), rx)
                .await
                .expect("answer")
                .expect("sent")
                .expect("ok")
        }
    };
    // Nothing changed: answered without a refetch (no nodes fetched, no deltas pushed).
    let r = ask(&b, true).await;
    assert_eq!((r.nodes, r.deltas), (0, 0), "{r:?}");
    assert!(
        tokio::time::timeout(Duration::from_millis(150), b.rx.deltas.recv())
            .await
            .is_err()
    );
    // The empty main grows without an event: the look sees the child count and refetches.
    for i in 0..5 {
        let p = b
            .fake
            .node(raw::PARAGRAPH, "", "p", Some(&format!("g{i}")))
            .await;
        b.fake.set_text(p, "grown");
        b.fake.link(main, p);
    }
    let r = ask(&b, true).await;
    assert!(r.nodes >= 7, "the look missed the growth: {r:?}");
    let pushed = until_settled(&mut b).await;
    assert_eq!(
        upserts_of(&pushed)
            .iter()
            .filter(|n| n.role == Role::Paragraph)
            .count(),
        5
    );
    b.shutdown.cancel();
    let _ = b.task.await;
}

// ---------------------------------------------------------------------------------------------
// window_document: the page behind the toolkit window's focus panel (Firefox window activation)

struct Win {
    gtk_panel: u64,
    /// The selected tab's document and a background tab's.
    selected: u64,
    background: u64,
    gecko: u64,
    root: u64,
}

/// root -> [gtk frame "T" -> panel], [gecko frame "T" -> chrome panel -> internal frame ->
/// (background doc, selected doc)]. The background document comes first in tree order.
async fn win(fake: &Fake) -> Win {
    let root = fake.node(raw::APPLICATION, "Firefox", "", None).await;
    let gtk = fake.node(raw::FRAME, "T", "", None).await;
    let gtk_panel = fake.node(raw::PANEL, "", "", None).await;
    let gecko = fake.node(raw::FRAME, "T", "", None).await;
    let tabs = fake.node(raw::PANEL, "", "", None).await;
    let inner = fake.node(raw::PANEL, "", "", None).await;
    let background = fake.node(raw::DOCUMENT_WEB, "old tab", "", None).await;
    let selected = fake.node(raw::DOCUMENT_WEB, "page", "", None).await;
    fake.tree
        .lock()
        .unwrap()
        .nodes
        .get_mut(&background)
        .unwrap()
        .state &= !(1 << 25);
    for (p, c) in [
        (root, gtk),
        (gtk, gtk_panel),
        (root, gecko),
        (gecko, tabs),
        (tabs, inner),
        (inner, background),
        (inner, selected),
    ] {
        fake.link(p, c);
    }
    Win {
        gtk_panel,
        selected,
        background,
        gecko,
        root,
    }
}

async fn locate_window(conn: &AppConn, w: &Win, from: u64) -> Option<String> {
    tokio::time::timeout(
        Duration::from_secs(5),
        gorca_doc_source_atspi::factory::window_document_from(
            conn,
            &path_of(w.root),
            &path_of(from),
        ),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn window_document_follows_embeds_to_the_selected_tab() {
    let (fake, conn) = Fake::start(1).await;
    let w = win(&fake).await;
    // Both tabs showing, as a half-built tree can be: only EMBEDS says which one is selected.
    fake.tree
        .lock()
        .unwrap()
        .nodes
        .get_mut(&w.background)
        .unwrap()
        .state |= 1 << 25;
    fake.tree
        .lock()
        .unwrap()
        .nodes
        .get_mut(&w.gecko)
        .unwrap()
        .embeds = Some(w.selected);
    assert_eq!(
        locate_window(&conn, &w, w.gtk_panel).await,
        Some(path_of(w.selected))
    );
}

#[tokio::test]
async fn window_document_without_embeds_takes_the_single_showing_document() {
    let (fake, conn) = Fake::start(1).await;
    let w = win(&fake).await;
    assert_eq!(
        locate_window(&conn, &w, w.gtk_panel).await,
        Some(path_of(w.selected)),
        "the background tab is not showing"
    );
}

#[tokio::test]
async fn window_document_refuses_two_showing_documents_without_embeds() {
    let (fake, conn) = Fake::start(1).await;
    let w = win(&fake).await;
    fake.tree
        .lock()
        .unwrap()
        .nodes
        .get_mut(&w.background)
        .unwrap()
        .state |= 1 << 25;
    assert_eq!(locate_window(&conn, &w, w.gtk_panel).await, None);
}

#[tokio::test]
async fn window_document_refuses_a_second_window_of_the_same_title() {
    let (fake, conn) = Fake::start(1).await;
    let w = win(&fake).await;
    // A private window with the same page title and its own document.
    let other = fake.node(raw::FRAME, "T", "", None).await;
    let doc = fake.node(raw::DOCUMENT_WEB, "page", "", None).await;
    fake.link(w.root, other);
    fake.link(other, doc);
    assert_eq!(locate_window(&conn, &w, w.gtk_panel).await, None);
}

#[tokio::test]
async fn window_document_leaves_the_browsers_own_interface_alone() {
    let (fake, conn) = Fake::start(1).await;
    let w = win(&fake).await;
    // A childless panel inside a toolbar (not directly under a window), a button, an entry, a
    // panel that has children, and a window without a title.
    let bar = fake.node(raw::TOOL_BAR, "Navigation", "", None).await;
    let bar_panel = fake.node(raw::PANEL, "", "", None).await;
    let button = fake.node(raw::PUSH_BUTTON, "Back", "", None).await;
    let entry = fake
        .node(raw::ENTRY, "Search or enter address", "", None)
        .await;
    fake.link(w.gecko, bar);
    fake.link(bar, bar_panel);
    fake.link(bar, button);
    fake.link(bar, entry);
    for n in [bar_panel, button, entry, w.gecko] {
        assert_eq!(locate_window(&conn, &w, n).await, None, "node {n}");
    }
    let nameless = fake.node(raw::FRAME, "", "", None).await;
    let np = fake.node(raw::PANEL, "", "", None).await;
    fake.link(w.root, nameless);
    fake.link(nameless, np);
    assert_eq!(locate_window(&conn, &w, np).await, None);
}

// ---------------------------------------------------------------------------------------------
// The document URL (plugin activation): never a cost when nothing asks for it

/// Time from the start of the source to its `Reset`, and the deltas up to and including the
/// next one (a possible `Hint`).
async fn first_reset(h: &mut Harness) -> (Duration, Vec<DocDelta>) {
    let t0 = Instant::now();
    let mut out = Vec::new();
    let mut at = None;
    while let Ok(Some(d)) = tokio::time::timeout(Duration::from_secs(5), h.rx.deltas.recv()).await {
        let is_reset = matches!(d, DocDelta::Reset { .. });
        out.push(d);
        if is_reset {
            at = Some(t0.elapsed());
        }
        if at.is_some() && out.len() >= 2 {
            break;
        }
    }
    (at.expect("a Reset"), out)
}

#[tokio::test]
async fn without_a_url_consumer_the_url_is_never_asked_for_and_the_first_block_is_not_delayed() {
    let (fake, conn) = Fake::start(1).await;
    let (doc, _ul, _lis) = fake.list(3).await;
    {
        let mut t = fake.tree.lock().unwrap();
        t.doc_url = Some("https://example.org/".into());
        // A hung engine: the answer would take a second.
        t.doc_url_delay = Duration::from_secs(1);
    }
    let mut h = start_source_full(fake, conn, doc, true, 400, false).await;
    let (took, deltas) = first_reset(&mut h).await;
    assert!(
        took < Duration::from_millis(500),
        "first block after {took:?}"
    );
    assert!(
        !deltas.iter().any(|d| matches!(d, DocDelta::Hint(_))),
        "no URL hint without a consumer"
    );
    assert_eq!(
        h.fake.tree.lock().unwrap().doc_url_calls,
        0,
        "Document.GetAttributes must not be called"
    );
    h.shutdown.cancel();
}

/// Waits for the `RouteChanged` hint; `None` if none comes within `within`.
async fn next_url_hint(h: &mut Harness, within: Duration) -> Option<(Duration, String)> {
    let t0 = Instant::now();
    while let Some(left) = within.checked_sub(t0.elapsed()) {
        match tokio::time::timeout(left, h.rx.deltas.recv()).await {
            Ok(Some(DocDelta::Hint(gorca_model::DocHint::RouteChanged { url, .. }))) => {
                return Some((t0.elapsed(), url.to_string()));
            }
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => return None,
        }
    }
    None
}

#[tokio::test]
async fn a_wanted_url_is_read_beside_the_block_and_follows_as_a_hint() {
    let (fake, conn) = Fake::start(1).await;
    let (doc, _ul, _lis) = fake.list(3).await;
    fake.tree.lock().unwrap().doc_url = Some("https://web.telegram.org/a/".into());
    let mut h = start_source_full(fake, conn, doc, true, 400, true).await;
    let hint = next_url_hint(&mut h, Duration::from_secs(3)).await;
    assert_eq!(
        hint.map(|(_, u)| u).as_deref(),
        Some("https://web.telegram.org/a/")
    );
    h.shutdown.cancel();
}

#[tokio::test]
async fn a_slow_url_never_delays_the_first_block_and_arrives_as_a_later_hint() {
    let (fake, conn) = Fake::start(1).await;
    let (doc, _ul, _lis) = fake.list(3).await;
    {
        let mut t = fake.tree.lock().unwrap();
        t.doc_url = Some("https://web.telegram.org/a/".into());
        t.doc_url_delay = Duration::from_millis(600);
    }
    let mut h = start_source_full(fake, conn, doc, true, 400, true).await;
    let t0 = Instant::now();
    let mut seen_reset_at = None;
    while seen_reset_at.is_none() {
        match tokio::time::timeout(Duration::from_secs(5), h.rx.deltas.recv()).await {
            Ok(Some(DocDelta::Reset { .. })) => seen_reset_at = Some(t0.elapsed()),
            Ok(Some(DocDelta::Hint(_))) => panic!("the URL came before the first block"),
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => break,
        }
    }
    let took = seen_reset_at.expect("a Reset");
    assert!(
        took < Duration::from_millis(400),
        "first block after {took:?}: the URL read must not delay it"
    );
    let hint = next_url_hint(&mut h, Duration::from_secs(3)).await;
    assert_eq!(
        hint.map(|(_, u)| u).as_deref(),
        Some("https://web.telegram.org/a/"),
        "the URL is delivered later as a hint"
    );
    h.shutdown.cancel();
}

/// Drain everything the source pushes for `d` (no Settled required).
async fn drain_for(b: &mut Browse, d: Duration) {
    let end = Instant::now() + d;
    while Instant::now() < end {
        let _ = tokio::time::timeout(Duration::from_millis(50), b.rx.deltas.recv()).await;
    }
}

/// Review r2 probe: a node whose `Action.GetName` never answers in time (hung or hostile page)
/// must be retried a bounded number of times, then left alone until an event on it.
#[tokio::test]
async fn probe_r2_a_never_answering_action_read_is_retried_a_bounded_number_of_times() {
    let (fake, conn) = Fake::start(2).await;
    let doc = fake.node(raw::DOCUMENT_WEB, "page", "body", None).await;
    let slow = fake.node(85, "", "div", None).await;
    fake.link(doc, slow);
    fake.set_action(slow, "click");
    fake.hang_action(slow, Duration::from_secs(3600));
    let mut b = start_browse(fake, conn, doc).await;
    let _ = until_settled(&mut b).await;
    drain_for(&mut b, Duration::from_secs(6)).await;
    let asked = b
        .fake
        .tree
        .lock()
        .unwrap()
        .named
        .iter()
        .filter(|n| **n == slow)
        .count();
    b.shutdown.cancel();
    let _ = b.task.await;
    assert!(
        asked <= 4,
        "GetName asked {asked} times in ~6 s with no event on the node"
    );
}

/// Review r2 probe: more unread nodes than `resync_threshold` (400) must not turn every refresh
/// into a full resync. A quick control node is asked again only by a resync or rebuild.
#[tokio::test]
async fn probe_r2_unread_re_marks_never_trigger_a_full_resync() {
    let (fake, conn) = Fake::start(2).await;
    let doc = fake.node(raw::DOCUMENT_WEB, "page", "body", None).await;
    let control = fake.node(85, "", "div", None).await;
    fake.link(doc, control);
    fake.set_action(control, "click");
    for _ in 0..450 {
        let s = fake.node(85, "", "div", None).await;
        fake.link(doc, s);
        fake.set_action(s, "click");
        fake.hang_action(s, Duration::from_secs(3600));
    }
    let mut b = start_browse(fake, conn, doc).await;
    let _ = until_settled(&mut b).await;
    let before = b
        .fake
        .tree
        .lock()
        .unwrap()
        .named
        .iter()
        .filter(|n| **n == control)
        .count();
    drain_for(&mut b, Duration::from_secs(6)).await;
    let after = b
        .fake
        .tree
        .lock()
        .unwrap()
        .named
        .iter()
        .filter(|n| **n == control)
        .count();
    b.shutdown.cancel();
    let _ = b.task.await;
    assert_eq!(
        after, before,
        "the answered control node was re-read: a full resync ran"
    );
}

/// Review r2 probe: an editing host with an author role (`role=textbox contenteditable`, the
/// CodeMirror 6 / Quill / chat-composer pattern, raw role ENTRY) is not a host candidate, so its
/// own `editable` is never fed to the top-down `editable-inside` pass: a `tabindex` block inside
/// it is promoted to a nested text box.
#[tokio::test]
async fn probe_r2_a_tabindex_block_inside_an_author_textbox_host_keeps_its_role() {
    use gorca_sem_atspi::states::bit;
    let (fake, conn) = Fake::start(2).await;
    let doc = fake.node(95, "Page", "body", None).await;
    let host = fake.node(79, "Composer", "div", None).await;
    let inner = fake.node(85, "", "div", None).await;
    fake.set_state(host, &[bit::EDITABLE, bit::FOCUSABLE]);
    fake.set_state(inner, &[bit::EDITABLE, bit::FOCUSABLE]);
    fake.set_action(host, "");
    fake.set_action(inner, "");
    fake.set_children(doc, vec![host]);
    fake.set_children(host, vec![inner]);
    let conn = Arc::new(conn);
    let interner = Arc::new(AttrInterner::default());
    let mut paths = PathTable::default();
    let d = fetch_document(
        &conn,
        &interner,
        &mut paths,
        &path_of(doc),
        &fast_opts(Split::Whole),
    )
    .await
    .unwrap();
    let k = key(inner).0;
    let n = d.block.nodes.iter().find(|n| n.id.0 == k).unwrap();
    assert_ne!(
        n.rec.as_ref().unwrap().sem.role,
        gorca_model::SemRole::TextBox,
        "a block inside an author textbox host is not a host"
    );
}

/// Review r3 probe: the owners a quick-navigation probe finds are re-read under the request's
/// deadline, but their text is then read serially outside it. Eight owners whose text hangs make
/// one probe with a 500 ms deadline take about 8 x the per-call deadline, and the source loop
/// (refreshes, Enter) waits behind it.
#[tokio::test]
async fn probe_r3_a_probe_answers_within_its_deadline_even_when_owner_text_hangs() {
    let (fake, conn) = Fake::start(2).await;
    let doc = fake.node(raw::DOCUMENT_WEB, "page", "body", None).await;
    let mut owners = Vec::new();
    for _ in 0..8 {
        let o = fake.node(raw::PARAGRAPH, "", "p", None).await;
        fake.link(doc, o);
        fake.set_action(o, "click");
        fake.set_text(o, "owner");
        owners.push(o);
    }
    let mut b = start_browse(fake, conn, doc).await;
    let first = until_settled(&mut b).await;
    let ids: Vec<SrcNodeId> = upserts_of(&first)
        .into_iter()
        .filter(|n| n.role == Role::Paragraph)
        .map(|n| n.id)
        .collect();
    assert_eq!(ids.len(), 8);
    for o in &owners {
        b.fake
            .tree
            .lock()
            .unwrap()
            .nodes
            .get_mut(o)
            .unwrap()
            .text_delay = Duration::from_secs(5);
    }
    let (reply, rx) = tokio::sync::oneshot::channel();
    let t0 = Instant::now();
    b.requests
        .send(gorca_doc_source_api::DocRequest::ProbeActions {
            nodes: ids,
            deadline: gorca_rt::Deadline(t0 + Duration::from_millis(500)),
            reply,
        })
        .await
        .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(30), rx).await;
    let took = t0.elapsed();
    b.shutdown.cancel();
    let _ = b.task.await;
    assert!(
        took < Duration::from_millis(1000),
        "a probe with a 500 ms deadline answered after {took:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// X-10 private/incognito window detection

async fn start_privacy(
    fake: Fake,
    conn: AppConn,
    doc: u64,
    engine: gorca_model::WebEngine,
) -> Browse {
    let (_unused_tx, ev_rx) = mpsc::channel(8);
    let mut cfg = SourceConfig::browse(
        gorca_model::TextUnit::Utf16Bom,
        engine == gorca_model::WebEngine::Blink,
    );
    cfg.privacy = engine;
    // One block, so the privacy hint and the Reset are easy to order.
    cfg.first_nodes = 0;
    cfg.fetch = FetchOpts {
        text: TextPolicy::All,
        ..fast_opts(Split::Whole)
    };
    cfg.settle = gorca_doc_source_atspi::SettlePolicy {
        quiet: Duration::from_millis(15),
        max_wait: Duration::from_millis(60),
        ..gorca_doc_source_atspi::SettlePolicy::default()
    };
    let (source, _metrics) = AtspiDocSource::new(Arc::new(conn), path_of(doc), cfg, ev_rx);
    let (sink, rx) = delta_channel(1 << 14);
    let (req_tx, req_rx) = mpsc::channel(8);
    let (join, _j) = join_channel(8);
    let (events, core_events) = mpsc::channel(64);
    let shutdown = CancellationToken::new();
    let ctx = DocSourceCtx {
        doc: DocId(1),
        app: app_id(),
        sink,
        requests: req_rx,
        events: core_events,
        join,
        shutdown: shutdown.clone(),
        clock: Clock::System,
    };
    let task = tokio::spawn(Box::new(source).attach(ctx));
    Browse {
        fake,
        rx,
        events,
        requests: req_tx,
        shutdown,
        task,
    }
}

/// Deltas up to and including the first `Reset`, within a bounded wait.
async fn until_reset(b: &mut Browse) -> Vec<DocDelta> {
    let end = Instant::now() + Duration::from_secs(4);
    let mut out = Vec::new();
    loop {
        let left = end.saturating_duration_since(Instant::now());
        let d = tokio::time::timeout(left, b.rx.deltas.recv())
            .await
            .unwrap_or_else(|_| panic!("no Reset; deltas {out:?}"))
            .expect("sink closed");
        let reset = matches!(d, DocDelta::Reset { .. });
        out.push(d);
        if reset {
            return out;
        }
    }
}

fn private_hints(ds: &[DocDelta]) -> Vec<NodeKey> {
    ds.iter()
        .filter_map(|d| match d {
            DocDelta::Hint(gorca_model::DocHint::PrivateWindow { window }) => Some(*window),
            _ => None,
        })
        .collect()
}

async fn browser_rig(fake: &Fake, frame_name: &str) -> (u64, u64) {
    let app = fake.node(raw::APPLICATION, "Browser", "", None).await;
    let frame = fake.node(raw::FRAME, frame_name, "body", None).await;
    fake.link(app, frame);
    let internal = fake.node(28, "", "browser", None).await;
    fake.link(frame, internal);
    let doc = fake.node(raw::DOCUMENT_WEB, "Page", "body", None).await;
    fake.link(internal, doc);
    let heading = fake.node(raw::HEADING, "Heading", "h1", None).await;
    fake.link(doc, heading);
    fake.set_text(heading, "Heading");
    (frame, doc)
}

#[tokio::test]
async fn firefox_private_window_markers_emit_a_private_window_hint_before_content() {
    let (fake, conn) = Fake::start(2).await;
    let (frame, doc) = browser_rig(&fake, "Page — Mozilla Firefox Private Browsing").await;
    let indicator = fake
        .node(raw::IMAGE, "Private browsing", "image", None)
        .await;
    fake.set_attr(indicator, "class", "private-browsing-indicator-icon");
    fake.link(frame, indicator);
    let mut b = start_privacy(fake, conn, doc, gorca_model::WebEngine::Gecko).await;
    let ds = until_reset(&mut b).await;
    assert_eq!(private_hints(&ds), vec![node_key(frame)]);
    assert!(
        ds.iter().any(|d| matches!(d, DocDelta::Reset { .. })),
        "content reset follows the hint"
    );
    // The hint is in its own settled batch before the Reset.
    let first_settled = ds
        .iter()
        .position(|d| matches!(d, DocDelta::Settled { .. }))
        .unwrap();
    let reset_at = ds
        .iter()
        .position(|d| matches!(d, DocDelta::Reset { .. }))
        .unwrap();
    assert!(first_settled < reset_at, "{ds:?}");
    b.shutdown.cancel();
    let _ = b.task.await;
}

#[tokio::test]
async fn firefox_normal_window_emits_no_private_hint() {
    let (fake, conn) = Fake::start(2).await;
    let (frame, doc) = browser_rig(&fake, "Page — Mozilla Firefox").await;
    let back = fake.node(raw::PUSH_BUTTON, "Back", "button", None).await;
    fake.set_attr(back, "id", "back-button");
    fake.link(frame, back);
    let mut b = start_privacy(fake, conn, doc, gorca_model::WebEngine::Gecko).await;
    let ds = until_reset(&mut b).await;
    assert!(private_hints(&ds).is_empty(), "{ds:?}");
    b.shutdown.cancel();
    let _ = b.task.await;
}

#[tokio::test]
async fn chromium_localized_private_title_emits_a_private_hint() {
    let (fake, conn) = Fake::start(2).await;
    let (_frame, doc) = browser_rig(&fake, "Page - Chromium (Navigation privée)").await;
    let mut b = start_privacy(fake, conn, doc, gorca_model::WebEngine::Blink).await;
    let ds = until_reset(&mut b).await;
    assert_eq!(private_hints(&ds).len(), 1, "{ds:?}");
    b.shutdown.cancel();
    let _ = b.task.await;
}

#[tokio::test]
async fn chromium_chrome_incognito_label_emits_a_private_hint() {
    let (fake, conn) = Fake::start(2).await;
    let (frame, doc) = browser_rig(&fake, "Page - Chromium").await;
    let avatar = fake
        .node(raw::PUSH_BUTTON, "Incognito", "button", None)
        .await;
    fake.set_attr(avatar, "class", "AvatarToolbarButton");
    fake.link(frame, avatar);
    let mut b = start_privacy(fake, conn, doc, gorca_model::WebEngine::Blink).await;
    let ds = until_reset(&mut b).await;
    assert_eq!(private_hints(&ds).len(), 1, "{ds:?}");
    b.shutdown.cancel();
    let _ = b.task.await;
}

#[tokio::test]
async fn chromium_normal_window_with_page_parentheses_emits_no_private_hint() {
    let (fake, conn) = Fake::start(2).await;
    let (frame, doc) = browser_rig(&fake, "News (2026) - Chromium").await;
    let avatar = fake.node(raw::PUSH_BUTTON, "You", "button", None).await;
    fake.set_attr(avatar, "class", "AvatarToolbarButton");
    fake.link(frame, avatar);
    let mut b = start_privacy(fake, conn, doc, gorca_model::WebEngine::Blink).await;
    let ds = until_reset(&mut b).await;
    assert!(private_hints(&ds).is_empty(), "{ds:?}");
    b.shutdown.cancel();
    let _ = b.task.await;
}

#[tokio::test]
async fn chromium_normal_window_with_incognito_page_content_and_tab_emits_no_private_hint() {
    // B20-M1: a normal Chromium window whose page and tab title mention incognito must not be
    // classified private.
    let (fake, conn) = Fake::start(2).await;
    let app = fake.node(raw::APPLICATION, "Browser", "", None).await;
    let frame = fake
        .node(
            raw::FRAME,
            "Incognito mode - Wikipedia - Chromium",
            "body",
            None,
        )
        .await;
    fake.link(app, frame);
    let avatar = fake.node(raw::PUSH_BUTTON, "You", "button", None).await;
    fake.set_attr(avatar, "class", "AvatarToolbarButton");
    fake.link(frame, avatar);
    let doc = fake
        .node(
            raw::DOCUMENT_WEB,
            "Incognito mode - Wikipedia",
            "#document",
            None,
        )
        .await;
    fake.link(frame, doc);
    let heading = fake
        .node(raw::HEADING, "Incognito mode - Wikipedia", "h1", None)
        .await;
    fake.link(doc, heading);
    let tab = fake
        .node(
            raw::PAGE_TAB,
            "Incognito mode - Wikipedia - Memory usage - 22.8 MB",
            "",
            None,
        )
        .await;
    fake.set_attr(tab, "class", "Tab");
    fake.link(frame, tab);
    let mut b = start_privacy(fake, conn, doc, gorca_model::WebEngine::Blink).await;
    let ds = until_reset(&mut b).await;
    assert!(
        private_hints(&ds).is_empty(),
        "page content/tab titles mentioning incognito must not mark the window private: {ds:?}"
    );
    b.shutdown.cancel();
    let _ = b.task.await;
}

#[tokio::test]
async fn a_fast_privacy_probe_error_is_unknown_and_schedules_a_retry() {
    // B20-S1: a D-Bus error on both the frame name and the chrome tree is Unknown, not Normal, so
    // the retry still detects the private window once the browser answers.
    let (fake, conn) = Fake::start(2).await;
    let (frame, doc) = browser_rig(&fake, "Page - Chromium (Incognito)").await;
    fake.set_refuse(frame, true);
    let conn = Arc::new(conn);
    let d = detect_private_window(
        &conn,
        &path_of(doc),
        gorca_model::WebEngine::Blink,
        Duration::from_millis(400),
    )
    .await;
    assert_eq!(
        d,
        Detection::Unknown,
        "fast errors on both name and chrome tree must leave the verdict Unknown"
    );
    drop(conn);

    let (fake, conn) = Fake::start(2).await;
    let (frame, doc) = browser_rig(&fake, "Page - Chromium (Incognito)").await;
    fake.set_refuse(frame, true);
    let mut b = start_privacy(fake, conn, doc, gorca_model::WebEngine::Blink).await;
    let ds = until_reset(&mut b).await;
    assert!(private_hints(&ds).is_empty(), "{ds:?}");
    b.fake.set_refuse(frame, false);
    let hint = tokio::time::timeout(Duration::from_millis(2000), async {
        loop {
            let d = b.rx.deltas.recv().await.expect("sink closed");
            if let DocDelta::Hint(gorca_model::DocHint::PrivateWindow { window }) = d {
                return window;
            }
        }
    })
    .await
    .expect("an Unknown result from a failed probe must schedule a retry");
    assert_eq!(hint, node_key(frame));
    b.shutdown.cancel();
    let _ = b.task.await;
}

#[tokio::test]
async fn a_hung_window_frame_does_not_hold_the_first_content() {
    let (fake, conn) = Fake::start(2).await;
    let (frame, doc) = browser_rig(&fake, "Page - Chromium (Incognito)").await;
    fake.hang_role(frame, Duration::from_secs(2));
    let t0 = Instant::now();
    let mut b = start_privacy(fake, conn, doc, gorca_model::WebEngine::Blink).await;
    let ds = until_reset(&mut b).await;
    let took = t0.elapsed();
    assert!(private_hints(&ds).is_empty(), "{ds:?}");
    assert!(
        took < Duration::from_millis(600),
        "first content waited {took:?} for a hung window frame"
    );
    b.shutdown.cancel();
    let _ = b.task.await;
}

// ---------------------------------------------------------------------------------------------
// W-2: source-owned activation ladder and Web Bridge handoff

use gorca_doc_source_api::{
    ActivateIntent, Activation, ActivationBridge, ActivationFailure, ActivationOutcome,
    BridgeActivate, BridgeError, BridgeErrorCode, BridgePhase, BridgeReply, BridgeState,
};
use gorca_model::ActivationMechanism;

type BridgeCase = (
    Option<Arc<dyn ActivationBridge>>,
    Option<Arc<Mutex<Vec<BridgeActivate>>>>,
);

#[derive(Clone)]
struct TestBridge {
    state: BridgeState,
    calls: Arc<Mutex<Vec<BridgeActivate>>>,
    result: Arc<Mutex<Result<BridgeReply, BridgeError>>>,
    delay_ms: u64,
}

impl TestBridge {
    fn ready() -> Self {
        Self {
            state: BridgeState::Ready { proto: 1 },
            calls: Arc::new(Mutex::new(Vec::new())),
            result: Arc::new(Mutex::new(Ok(BridgeReply {
                delivered: true,
                cancelled: false,
                focused: false,
            }))),
            delay_ms: 0,
        }
    }

    fn with_state(state: BridgeState) -> Self {
        Self {
            state,
            ..Self::ready()
        }
    }

    fn returns(&self, r: Result<BridgeReply, BridgeError>) -> Self {
        *self.result.lock().unwrap() = r;
        self.clone()
    }

    fn with_delay(ms: u64) -> Self {
        Self {
            delay_ms: ms,
            ..Self::ready()
        }
    }

    fn calls(&self) -> Vec<BridgeActivate> {
        self.calls.lock().unwrap().clone()
    }
}

impl ActivationBridge for TestBridge {
    fn state(&self) -> BridgeState {
        self.state
    }

    fn name_hash(&self, name: &str) -> Option<Arc<str>> {
        matches!(self.state, BridgeState::Ready { .. }).then(|| Arc::from(format!("hash-{name}")))
    }

    fn activate(
        &self,
        req: BridgeActivate,
    ) -> gorca_rt::BoxFuture<'static, Result<BridgeReply, BridgeError>> {
        let calls = Arc::clone(&self.calls);
        let result = Arc::clone(&self.result);
        let delay = self.delay_ms;
        Box::pin(async move {
            calls.lock().unwrap().push(req);
            if delay > 0 {
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
            result.lock().unwrap().clone()
        })
    }
}

async fn start_activation_browse(
    fake: Fake,
    conn: AppConn,
    doc: u64,
    bridge: Option<Arc<dyn ActivationBridge>>,
) -> Browse {
    start_activation_browse_privacy(fake, conn, doc, bridge, gorca_model::WebEngine::Gecko).await
}

async fn start_activation_browse_privacy(
    fake: Fake,
    conn: AppConn,
    doc: u64,
    bridge: Option<Arc<dyn ActivationBridge>>,
    privacy: gorca_model::WebEngine,
) -> Browse {
    let (_unused_tx, ev_rx) = mpsc::channel(8);
    let mut cfg = SourceConfig::browse(gorca_model::TextUnit::Utf16Bom, false);
    cfg.privacy = privacy;
    cfg.report_url = true;
    cfg.first_nodes = 0;
    cfg.fetch = FetchOpts {
        text: TextPolicy::All,
        ..fast_opts(Split::Whole)
    };
    cfg.settle = gorca_doc_source_atspi::SettlePolicy {
        quiet: Duration::from_millis(15),
        max_wait: Duration::from_millis(60),
        ..gorca_doc_source_atspi::SettlePolicy::default()
    };
    let (mut source, _metrics) = AtspiDocSource::new(Arc::new(conn), path_of(doc), cfg, ev_rx);
    if let Some(b) = bridge {
        source = source.with_activation_bridge(b);
    }
    let (sink, rx) = delta_channel(1 << 14);
    let (req_tx, req_rx) = mpsc::channel(8);
    let (join, _j) = join_channel(8);
    let (events, core_events) = mpsc::channel(64);
    let shutdown = CancellationToken::new();
    let ctx = DocSourceCtx {
        doc: DocId(1),
        app: app_id(),
        sink,
        requests: req_rx,
        events: core_events,
        join,
        shutdown: shutdown.clone(),
        clock: Clock::System,
    };
    let task = tokio::spawn(Box::new(source).attach(ctx));
    Browse {
        fake,
        rx,
        events,
        requests: req_tx,
        shutdown,
        task,
    }
}

/// A browser document with a normal Firefox window frame, a compose container and an
/// href-less `a#mention.mention.user[role=link]` named Alice. Returns `(browse, target)`.
async fn activation_rig(
    bridge: Option<Arc<dyn ActivationBridge>>,
    frame_name: &str,
) -> (Browse, SrcNodeId) {
    activation_rig_opts(bridge, frame_name, None).await
}

/// As [`activation_rig`], optionally marking the target or its ancestor with a password
/// autocomplete token before the source reads the tree.
async fn activation_rig_opts(
    bridge: Option<Arc<dyn ActivationBridge>>,
    frame_name: &str,
    secret: Option<bool>,
) -> (Browse, SrcNodeId) {
    let (fake, conn) = Fake::start(2).await;
    fake.tree.lock().unwrap().doc_url = Some("https://web.telegram.org/a/chat".into());
    let app = fake.node(raw::APPLICATION, "Browser", "", None).await;
    let frame = fake.node(raw::FRAME, frame_name, "body", None).await;
    fake.link(app, frame);
    let internal = fake.node(28, "", "browser", None).await;
    fake.link(frame, internal);
    let doc = fake.node(raw::DOCUMENT_WEB, "Page", "body", None).await;
    fake.link(internal, doc);
    let compose = fake.node(raw::SECTION, "", "div", Some("compose")).await;
    fake.set_attr(compose, "class", "input-area");
    fake.link(doc, compose);
    let target = fake.node(raw::LINK, "Alice", "a", Some("mention")).await;
    fake.set_attr(target, "class", "mention user");
    fake.set_attr(target, "xml-roles", "link");
    fake.set_attr(target, "explicit-name", "true");
    if secret == Some(true) {
        fake.set_attr(target, "autocomplete", "current-password");
    } else if secret == Some(false) {
        fake.set_attr(compose, "autocomplete", "new-password");
    }
    fake.link(compose, target);
    let mut b = start_activation_browse(fake, conn, doc, bridge).await;
    let end = Instant::now() + Duration::from_secs(5);
    let mut target_src = None;
    let mut routed = false;
    while !(routed && target_src.is_some()) {
        let left = end.saturating_duration_since(Instant::now());
        let d = tokio::time::timeout(left, b.rx.deltas.recv())
            .await
            .unwrap_or_else(|_| panic!("no route/target; routed={routed} target={target_src:?}"))
            .expect("sink closed");
        match d {
            DocDelta::Upsert(v) => {
                if let Some(n) = v.iter().find(|n| n.name.as_deref() == Some("Alice")) {
                    target_src = Some(n.id);
                }
            }
            DocDelta::Hint(gorca_model::DocHint::RouteChanged { .. }) => routed = true,
            _ => {}
        }
    }
    (b, target_src.unwrap())
}

async fn activate(
    b: &Browse,
    node: SrcNodeId,
    intent: ActivateIntent,
    deadline_ms: u64,
) -> Result<ActivationOutcome, gorca_doc_source_api::SourceError> {
    activate_action(
        b,
        node,
        gorca_model::DocAction::Activate(Activation::new(intent)),
        deadline_ms,
    )
    .await
}

async fn activate_action(
    b: &Browse,
    node: SrcNodeId,
    act: gorca_model::DocAction,
    deadline_ms: u64,
) -> Result<ActivationOutcome, gorca_doc_source_api::SourceError> {
    let (reply, rx) = gorca_rt::oneshot::channel();
    b.requests
        .send(DocRequest::Action {
            node,
            act,
            deadline: gorca_rt::Deadline(Instant::now() + Duration::from_millis(deadline_ms)),
            reply,
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), rx)
        .await
        .expect("the source answers")
        .expect("reply sent")
}

async fn stop(b: Browse) {
    b.shutdown.cancel();
    let _ = b.task.await;
}

#[tokio::test]
async fn activation_prefers_the_engine_action_and_never_calls_the_bridge() {
    let bridge = TestBridge::ready();
    let (b, target) =
        activation_rig(Some(Arc::new(bridge.clone())), "Page — Mozilla Firefox").await;
    let target_obj = {
        let t = b.fake.tree.lock().unwrap();
        t.nodes
            .iter()
            .find(|(_, n)| n.name == "Alice")
            .map(|(id, _)| *id)
            .unwrap()
    };
    b.fake.set_action(target_obj, "click");
    let out = activate(&b, target, ActivateIntent::Primary, 2_000)
        .await
        .unwrap();
    assert_eq!(
        out,
        ActivationOutcome::engine(0, gorca_model::ActionClass::Click)
    );
    assert_eq!(b.fake.tree.lock().unwrap().acted, vec![target_obj]);
    assert!(
        bridge.calls().is_empty(),
        "the engine rung won; bridge not called"
    );
    stop(b).await;
}

#[tokio::test]
async fn activation_falls_to_the_bridge_only_after_an_engine_refusal() {
    let bridge = TestBridge::ready();
    let (b, target) =
        activation_rig(Some(Arc::new(bridge.clone())), "Page — Mozilla Firefox").await;
    let target_obj = b
        .fake
        .tree
        .lock()
        .unwrap()
        .nodes
        .iter()
        .find(|(_, n)| n.name == "Alice")
        .map(|(id, _)| *id)
        .unwrap();
    b.fake.set_action(target_obj, "");
    let out = activate(&b, target, ActivateIntent::Primary, 2_000)
        .await
        .unwrap();
    assert_eq!(
        out,
        ActivationOutcome::dispatched(gorca_model::RecipeId::Click, true)
    );
    assert!(matches!(
        out.mechanism,
        ActivationMechanism::EventDispatch {
            recipe: gorca_model::RecipeId::Click,
            learned: false
        }
    ));
    let calls = bridge.calls();
    assert_eq!(calls.len(), 1);
    let req = &calls[0];
    assert_eq!(&*req.origin, "https://web.telegram.org");
    assert_eq!(req.browser.as_deref(), Some("firefox"));
    assert_eq!(req.intent, ActivateIntent::Primary);
    assert!(
        (1..=150).contains(&req.deadline_ms),
        "deadline {}",
        req.deadline_ms
    );
    assert_eq!(&*req.descriptor.tag, "a");
    assert_eq!(&*req.descriptor.id, "mention");
    assert_eq!(
        req.descriptor
            .classes
            .iter()
            .map(AsRef::<str>::as_ref)
            .collect::<Vec<_>>(),
        vec!["mention", "user"]
    );
    assert_eq!(&*req.descriptor.role, "link");
    assert_eq!(req.descriptor.sibling_index, 0);
    assert_eq!(&*req.descriptor.name_hash, "hash-Alice");
    let anc = &req.descriptor.ancestors;
    assert_eq!(anc.len(), 2, "compose then body");
    assert_eq!(&*anc[0].tag, "div");
    assert_eq!(&*anc[0].id, "compose");
    assert_eq!(&*anc[1].tag, "body");
    assert_eq!(b.fake.tree.lock().unwrap().acted, Vec::<u64>::new());
    stop(b).await;
}

#[tokio::test]
async fn activation_without_a_usable_bridge_returns_no_mechanism_for_pointer_fallback() {
    for case in ["absent", "no-bridge", "stale", "denied"] {
        let (bridge, calls): BridgeCase = match case {
            "absent" => {
                let b = TestBridge::with_state(BridgeState::Absent);
                (Some(Arc::new(b.clone())), Some(Arc::clone(&b.calls)))
            }
            "no-bridge" => (None, None),
            "stale" => {
                let b = TestBridge::with_state(BridgeState::Stale);
                (Some(Arc::new(b.clone())), Some(Arc::clone(&b.calls)))
            }
            _ => {
                let b = TestBridge::with_state(BridgeState::Denied);
                (Some(Arc::new(b.clone())), Some(Arc::clone(&b.calls)))
            }
        };
        let (b, target) = activation_rig(bridge, "Page — Mozilla Firefox").await;
        let target_obj = b
            .fake
            .tree
            .lock()
            .unwrap()
            .nodes
            .iter()
            .find(|(_, n)| n.name == "Alice")
            .map(|(id, _)| *id)
            .unwrap();
        b.fake.set_action(target_obj, "");
        let r = activate(&b, target, ActivateIntent::Primary, 2_000).await;
        assert!(
            matches!(
                r,
                Err(gorca_doc_source_api::SourceError::Activation(
                    ActivationFailure::NoMechanism
                ))
            ),
            "{case}: {r:?}"
        );
        if let Some(c) = calls {
            assert!(c.lock().unwrap().is_empty(), "{case}: bridge called");
        }
        stop(b).await;
    }
}

#[tokio::test]
async fn activation_refuses_secret_targets_and_secret_ancestors_before_the_bridge() {
    for (case, on_target) in [("password-input", true), ("secret-ancestor", false)] {
        let bridge = TestBridge::ready();
        let (b, target) = activation_rig_opts(
            Some(Arc::new(bridge.clone())),
            "Page — Mozilla Firefox",
            Some(on_target),
        )
        .await;
        let r = activate(&b, target, ActivateIntent::Primary, 2_000).await;
        assert!(
            matches!(
                r,
                Err(gorca_doc_source_api::SourceError::Activation(
                    ActivationFailure::Secret
                ))
            ),
            "{case}: {r:?}"
        );
        assert!(
            bridge.calls().is_empty(),
            "{case}: bridge must not be called"
        );
        assert!(
            b.fake.tree.lock().unwrap().acted.is_empty(),
            "{case}: no engine action may run"
        );
        stop(b).await;
    }
}

#[tokio::test]
async fn activation_refuses_private_windows_and_unknown_privacy_before_the_bridge() {
    // Private Firefox window: X-10 probe marks the document private.
    let bridge = TestBridge::ready();
    let (b, target) = activation_rig(
        Some(Arc::new(bridge.clone())),
        "Page — Mozilla Firefox Private Browsing",
    )
    .await;
    let r = activate(&b, target, ActivateIntent::Primary, 2_000).await;
    assert!(
        matches!(
            r,
            Err(gorca_doc_source_api::SourceError::Activation(
                ActivationFailure::Secret
            ))
        ),
        "{r:?}"
    );
    assert!(bridge.calls().is_empty());
    stop(b).await;

    // A source whose privacy probe never ran is unknown, so activation fails closed too.
    let bridge = TestBridge::ready();
    let (fake, conn) = Fake::start(2).await;
    fake.tree.lock().unwrap().doc_url = Some("https://web.telegram.org/a/".into());
    let doc = fake.node(raw::DOCUMENT_WEB, "Page", "body", None).await;
    let target_obj = fake.node(raw::LINK, "Alice", "a", Some("mention")).await;
    fake.set_attr(target_obj, "xml-roles", "link");
    fake.set_attr(target_obj, "class", "mention");
    fake.set_attr(target_obj, "explicit-name", "true");
    fake.link(doc, target_obj);
    fake.set_action(target_obj, "");
    let (mut b, _metrics) = {
        let (_tx, ev_rx) = mpsc::channel(8);
        let mut cfg = SourceConfig::browse(gorca_model::TextUnit::Utf16Bom, false);
        cfg.first_nodes = 0;
        cfg.fetch = FetchOpts {
            text: TextPolicy::All,
            ..fast_opts(Split::Whole)
        };
        let (source, metrics) = AtspiDocSource::new(Arc::new(conn), path_of(doc), cfg, ev_rx);
        let source = source.with_activation_bridge(Arc::new(bridge.clone()));
        let (sink, rx) = delta_channel(1 << 14);
        let (req_tx, req_rx) = mpsc::channel(8);
        let (join, _j) = join_channel(8);
        let (events, core_events) = mpsc::channel(64);
        let shutdown = CancellationToken::new();
        let ctx = DocSourceCtx {
            doc: DocId(1),
            app: app_id(),
            sink,
            requests: req_rx,
            events: core_events,
            join,
            shutdown: shutdown.clone(),
            clock: Clock::System,
        };
        let task = tokio::spawn(Box::new(source).attach(ctx));
        (
            Browse {
                fake,
                rx,
                events,
                requests: req_tx,
                shutdown,
                task,
            },
            metrics,
        )
    };
    let first = until_settled(&mut b).await;
    let target = upserts_of(&first)
        .iter()
        .find(|n| n.name.as_deref() == Some("Alice"))
        .map(|n| n.id)
        .unwrap();
    let r = activate(&b, target, ActivateIntent::Primary, 2_000).await;
    assert!(
        matches!(
            r,
            Err(gorca_doc_source_api::SourceError::Activation(
                ActivationFailure::Secret
            ))
        ),
        "{r:?}"
    );
    assert!(bridge.calls().is_empty());
    stop(b).await;
}

#[tokio::test]
async fn activation_without_the_web_events_grant_never_calls_the_bridge() {
    let bridge = TestBridge::ready();
    let (b, target) =
        activation_rig(Some(Arc::new(bridge.clone())), "Page — Mozilla Firefox").await;
    let target_obj = b
        .fake
        .tree
        .lock()
        .unwrap()
        .nodes
        .iter()
        .find(|(_, n)| n.name == "Alice")
        .map(|(id, _)| *id)
        .unwrap();
    b.fake.set_action(target_obj, "");
    let act = gorca_model::DocAction::Activate(
        Activation::new(ActivateIntent::Primary).with_web_events(false),
    );
    let r = activate_action(&b, target, act, 2_000).await;
    assert!(
        matches!(
            r,
            Err(gorca_doc_source_api::SourceError::Activation(
                ActivationFailure::NoMechanism
            ))
        ),
        "{r:?}"
    );
    assert!(bridge.calls().is_empty());
    stop(b).await;
}

#[tokio::test]
async fn activation_on_a_native_app_runs_engine_and_pointer_fallback_without_privacy_probe() {
    let bridge = TestBridge::ready();
    let (fake, conn) = Fake::start(2).await;
    let app = fake.node(raw::APPLICATION, "Native", "", None).await;
    let frame = fake.node(raw::FRAME, "Native", "", None).await;
    fake.link(app, frame);
    let button = fake.node(raw::PUSH_BUTTON, "Save", "", Some("save")).await;
    fake.set_action(button, "click");
    fake.link(frame, button);
    let secret = fake
        .node(raw::PASSWORD_TEXT, "Password", "", Some("pw"))
        .await;
    fake.link(frame, secret);
    // Real native toolkit trees expose no web `tag` attribute.
    {
        let mut t = fake.tree.lock().unwrap();
        for n in t.nodes.values_mut() {
            n.attrs.retain(|(k, _)| k != "tag");
        }
    }
    let mut b = start_activation_browse_privacy(
        fake,
        conn,
        frame,
        Some(Arc::new(bridge.clone())),
        gorca_model::WebEngine::None,
    )
    .await;
    let first = until_settled(&mut b).await;
    let target = upserts_of(&first)
        .iter()
        .find(|n| n.name.as_deref() == Some("Save"))
        .map(|n| n.id)
        .unwrap();
    let out = activate(&b, target, ActivateIntent::Primary, 2_000)
        .await
        .unwrap();
    assert_eq!(
        out,
        ActivationOutcome::engine(0, gorca_model::ActionClass::Click)
    );
    assert_eq!(b.fake.tree.lock().unwrap().acted, vec![button]);
    assert!(bridge.calls().is_empty());
    // Engine refusal with no web origin: NoMechanism lets the core pointer rung run, not Secret.
    b.fake.set_action(button, "");
    let r = activate(&b, target, ActivateIntent::Primary, 2_000).await;
    assert!(
        matches!(
            r,
            Err(gorca_doc_source_api::SourceError::Activation(
                ActivationFailure::NoMechanism
            ))
        ),
        "{r:?}"
    );
    assert!(bridge.calls().is_empty());
    // Secret native fields still fail closed before any bridge call.
    let secret_node = upserts_of(&first)
        .iter()
        .find(|n| n.name.as_deref() == Some("Password"))
        .map(|n| n.id)
        .unwrap();
    let r = activate(&b, secret_node, ActivateIntent::Primary, 2_000).await;
    assert!(
        matches!(
            r,
            Err(gorca_doc_source_api::SourceError::Activation(
                ActivationFailure::Secret
            ))
        ),
        "{r:?}"
    );
    assert!(bridge.calls().is_empty());
    stop(b).await;
}

#[tokio::test]
async fn activation_bridge_errors_map_to_pre_and_post_dispatch_outcomes() {
    let cases = [
        (
            Err(BridgeError::new(
                BridgeErrorCode::NotFound,
                BridgePhase::PreDispatch,
            )),
            ActivationFailure::NoMechanism,
        ),
        (
            Err(BridgeError::new(
                BridgeErrorCode::Covered,
                BridgePhase::Dispatched,
            )),
            ActivationFailure::Covered,
        ),
        (
            Err(BridgeError::new(
                BridgeErrorCode::Secret,
                BridgePhase::PreDispatch,
            )),
            ActivationFailure::Secret,
        ),
        (
            Err(BridgeError::new(
                BridgeErrorCode::Timeout,
                BridgePhase::Dispatched,
            )),
            ActivationFailure::Timeout,
        ),
        (
            Ok(BridgeReply {
                delivered: false,
                cancelled: false,
                focused: false,
            }),
            ActivationFailure::Unverified,
        ),
    ];
    for (reply, want) in cases {
        let bridge = TestBridge::ready().returns(reply);
        let (b, target) =
            activation_rig(Some(Arc::new(bridge.clone())), "Page — Mozilla Firefox").await;
        let target_obj = b
            .fake
            .tree
            .lock()
            .unwrap()
            .nodes
            .iter()
            .find(|(_, n)| n.name == "Alice")
            .map(|(id, _)| *id)
            .unwrap();
        b.fake.set_action(target_obj, "");
        let r = activate(&b, target, ActivateIntent::Primary, 2_000).await;
        assert!(
            matches!(r, Err(gorca_doc_source_api::SourceError::Activation(f)) if f == want),
            "want {want:?}, got {r:?}"
        );
        assert_eq!(bridge.calls().len(), 1);
        stop(b).await;
    }
}

#[tokio::test]
async fn activation_bridge_call_is_bounded_by_the_step_deadline() {
    let bridge = TestBridge::with_delay(300);
    let (b, target) =
        activation_rig(Some(Arc::new(bridge.clone())), "Page — Mozilla Firefox").await;
    let target_obj = b
        .fake
        .tree
        .lock()
        .unwrap()
        .nodes
        .iter()
        .find(|(_, n)| n.name == "Alice")
        .map(|(id, _)| *id)
        .unwrap();
    b.fake.set_action(target_obj, "");
    let started = Instant::now();
    let r = activate(&b, target, ActivateIntent::Primary, 60).await;
    let elapsed = started.elapsed();
    assert!(
        matches!(
            r,
            Err(gorca_doc_source_api::SourceError::Activation(
                ActivationFailure::Timeout
            ))
        ),
        "{r:?}"
    );
    assert!(elapsed < Duration::from_millis(250), "elapsed {elapsed:?}");
    assert_eq!(bridge.calls().len(), 1);
    stop(b).await;
}

#[tokio::test]
async fn activation_without_an_http_origin_never_calls_the_bridge() {
    let bridge = TestBridge::ready();
    let (fake, conn) = Fake::start(2).await;
    fake.tree.lock().unwrap().doc_url = Some("about:blank".into());
    let app = fake.node(raw::APPLICATION, "Browser", "", None).await;
    let frame = fake
        .node(raw::FRAME, "Page — Mozilla Firefox", "body", None)
        .await;
    fake.link(app, frame);
    let internal = fake.node(28, "", "browser", None).await;
    fake.link(frame, internal);
    let doc = fake.node(raw::DOCUMENT_WEB, "Page", "body", None).await;
    fake.link(internal, doc);
    let obj = fake.node(raw::LINK, "Alice", "a", Some("mention")).await;
    fake.set_attr(obj, "xml-roles", "link");
    fake.set_attr(obj, "class", "mention");
    fake.set_attr(obj, "explicit-name", "true");
    fake.link(doc, obj);
    fake.set_action(obj, "");
    let mut b = start_activation_browse(fake, conn, doc, Some(Arc::new(bridge.clone()))).await;
    let mut target = None;
    let mut routed = false;
    let end = Instant::now() + Duration::from_secs(5);
    while target.is_none() || !routed {
        let left = end.saturating_duration_since(Instant::now());
        let d = tokio::time::timeout(left, b.rx.deltas.recv())
            .await
            .expect("delta")
            .expect("sink");
        match d {
            DocDelta::Upsert(v) => {
                if let Some(n) = v.iter().find(|n| n.name.as_deref() == Some("Alice")) {
                    target = Some(n.id);
                }
            }
            DocDelta::Hint(gorca_model::DocHint::RouteChanged { .. }) => routed = true,
            _ => {}
        }
    }
    let r = activate(&b, target.unwrap(), ActivateIntent::Primary, 2_000).await;
    assert!(
        matches!(
            r,
            Err(gorca_doc_source_api::SourceError::Activation(
                ActivationFailure::NoMechanism
            ))
        ),
        "{r:?}"
    );
    assert!(bridge.calls().is_empty());
    stop(b).await;
}
