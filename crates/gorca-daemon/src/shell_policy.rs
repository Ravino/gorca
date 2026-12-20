// SPDX-License-Identifier: GPL-3.0-or-later
//! The native adapter between the core's `AppPolicy` and the `ext-gnome-shell` rule table
//! (ADR-0008 section 3.3: first-party extensions run native in-process now and as WASM after M5).
//! It turns core facts into the extension's plain facts and the verdict back, and contains the
//! extension: a panic is caught and counted, and three of them switch the policy off (the core
//! then presents the Shell like any application).

use std::ops::Range as OpsRange;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use ext_gnome_shell::SOURCE_NAME;
use ext_gnome_shell::{Facts, Moment, Range, SharedHistory, Verdict, decide};
use gorca_core::chooser::{
    ActionList, CatId, Category, ChooserAction, ChooserEffect, ChooserItem, ChooserOut,
    ChooserSource, ChooserTitle, FoldedFilter, ItemState, Page, PageResult, TAG_NOTIFICATION,
    key_tag, tagged_key,
};
use gorca_core::{
    AppPolicy, ChooserSourceReg, NoticeFacts, PolicyMoment, PolicyVerdict, PolicyView,
};
use gorca_ext_api::{ListActRequest, ListEffect, ListPageReply, ListPageRequest};
use gorca_i18n::MsgId as M;
use gorca_model::{Segment, SegmentKind};

/// Faults after which the extension is off for the rest of the run.
const DISABLE_AFTER: u32 = 3;

#[derive(Debug, Default)]
pub struct ShellPolicy {
    faults: AtomicU32,
    history: SharedHistory,
}

/// The native in-process `notifications` chooser source over the extension's in-memory ring.
struct NativeNotificationSource {
    history: SharedHistory,
}

impl std::fmt::Debug for NativeNotificationSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeNotificationSource").finish()
    }
}

fn map_effect(e: ListEffect) -> ChooserEffect {
    match e {
        ListEffect::MoveTo { app, window: _ } => ChooserEffect::MoveTo {
            app: app.into(),
            window: None,
        },
        ListEffect::CopyText(text) => ChooserEffect::CopyText(text.into()),
        ListEffect::Speak(text) => ChooserEffect::Speak(text.into()),
    }
}

impl ChooserSource for NativeNotificationSource {
    fn title(&self) -> ChooserTitle {
        ChooserTitle::Catalog(M::ChooserTitleNotifications)
    }

    fn categories(&self) -> Arc<[Category]> {
        Arc::from([Category::new(
            CatId(0),
            ChooserTitle::Catalog(M::ChooserCategoryHistory),
        )])
    }

    fn count(&self, cat: usize, filter: &FoldedFilter) -> Option<usize> {
        (cat == 0).then(|| self.history.count(filter.as_str()))
    }

    fn page(
        &mut self,
        cat: usize,
        range: OpsRange<usize>,
        filter: FoldedFilter,
        generation: u32,
        _out: &ChooserOut,
    ) -> PageResult {
        let req = ListPageRequest {
            source: SOURCE_NAME.to_owned(),
            category: u32::try_from(cat).unwrap_or(u32::MAX),
            start: u32::try_from(range.start).unwrap_or(u32::MAX),
            end: u32::try_from(range.end).unwrap_or(u32::MAX),
            filter: filter.as_str().to_owned(),
            generation,
            deadline_ms: 250,
        };
        match self.history.page(&req) {
            ListPageReply::Unavailable(_) => {
                PageResult::Ready(Page::new(Vec::new(), Some(0), false))
            }
            ListPageReply::Page(page) => {
                let items: Vec<ChooserItem> = page
                    .items
                    .into_iter()
                    .map(|i| {
                        let key = tagged_key(TAG_NOTIFICATION, i.key);
                        let state = ItemState {
                            visited: i.state.visited,
                            checked: i.state.checked,
                            expanded: i.state.expanded,
                            selected: i.state.selected,
                            current: i.state.current,
                            secret_stripped: i.state.secret_stripped,
                        };
                        let mut item = ChooserItem::new(i.label, key).with_state(state);
                        if let Some(detail) = i.detail {
                            item = item.with_detail(detail);
                        }
                        if let Some(lang) = i.lang {
                            item = item.with_lang(lang);
                        }
                        if let Some(level) = i.level {
                            item = item.with_level(level);
                        }
                        item
                    })
                    .collect();
                // Actions are deterministic for this source; validate reads the live ring.
                PageResult::Ready(Page::new(
                    items,
                    page.total.and_then(|t| usize::try_from(t).ok()),
                    page.more,
                ))
            }
        }
    }

    fn actions(&self, item: &ChooserItem) -> ActionList {
        if matches!(key_tag(item.key), Some((TAG_NOTIFICATION, _))) {
            let mut list: ActionList = ActionList::new();
            list.push(ChooserAction::Move);
            list.push(ChooserAction::CopyText);
            list
        } else {
            ActionList::new()
        }
    }

    fn validate(&self, item: &ChooserItem) -> bool {
        key_tag(item.key).is_some_and(|(tag, id)| tag == TAG_NOTIFICATION && self.history.has(id))
    }

    fn act(
        &mut self,
        item: &ChooserItem,
        _action: ChooserAction,
        secondary: bool,
    ) -> Vec<ChooserEffect> {
        let Some((TAG_NOTIFICATION, id)) = key_tag(item.key) else {
            return Vec::new();
        };
        let req = ListActRequest {
            source: SOURCE_NAME.to_owned(),
            key: id,
            secondary,
        };
        self.history.act(&req).into_iter().map(map_effect).collect()
    }
}

fn kind(k: ext_gnome_shell::SegmentKind) -> SegmentKind {
    match k {
        ext_gnome_shell::SegmentKind::Text => SegmentKind::Text,
        ext_gnome_shell::SegmentKind::Role => SegmentKind::Role,
        ext_gnome_shell::SegmentKind::State => SegmentKind::State,
        ext_gnome_shell::SegmentKind::Value => SegmentKind::Value,
    }
}

/// An extension text in the UI language: a message reference of the extension's catalog is
/// resolved, a literal passes through.
fn resolve(text: &str) -> String {
    gorca_i18n::ext::resolve_for(text, gorca_i18n::language(), "ext-gnome-shell").into_owned()
}

impl AppPolicy for ShellPolicy {
    fn notice(&self, n: &NoticeFacts<'_>) {
        let texts: Vec<String> = n.texts.iter().map(ToString::to_string).collect();
        let _ = self
            .history
            .record_notice(n.role.code(), n.app_name, &texts);
    }

    fn chooser_sources(&self) -> Vec<ChooserSourceReg> {
        let history = Arc::clone(&self.history);
        vec![ChooserSourceReg::new(SOURCE_NAME, move || {
            Box::new(NativeNotificationSource {
                history: Arc::clone(&history),
            })
        })]
    }

    fn decide(&self, f: &PolicyView<'_>) -> PolicyVerdict {
        if self.faults.load(Ordering::Relaxed) >= DISABLE_AFTER {
            return PolicyVerdict::Default;
        }
        // Application text never reads as a message reference (ADR-0010).
        let name = f.name.map(gorca_i18n::ext::sanitize);
        let description = f.description.map(gorca_i18n::ext::sanitize);
        let facts = Facts {
            moment: match f.moment {
                PolicyMoment::Focus => Moment::Focus,
                PolicyMoment::Value => Moment::Value,
                PolicyMoment::Activate => Moment::Activate,
                PolicyMoment::Showing => Moment::Showing,
            },
            role: f.role.code(),
            flags: f.flags,
            name: name.as_deref(),
            description: description.as_deref(),
            range: f
                .range
                .map(|(current, min, max)| Range { current, min, max }),
        };
        match catch_unwind(AssertUnwindSafe(|| decide(&facts))) {
            Ok(Verdict::Default) => PolicyVerdict::Default,
            Ok(Verdict::Silence) => PolicyVerdict::Silence,
            Ok(Verdict::Value(v)) => PolicyVerdict::Value(resolve(&v)),
            Ok(Verdict::Notice) => PolicyVerdict::Notice,
            Ok(Verdict::Say(segs)) => PolicyVerdict::Say(
                segs.into_iter()
                    .map(|s| Segment::new(resolve(&s.text).into(), kind(s.kind)))
                    .collect(),
            ),
            Err(_) => {
                self.faults.fetch_add(1, Ordering::Relaxed);
                tracing::error!("ext-gnome-shell panicked; the Shell is presented by the core");
                PolicyVerdict::Default
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gorca_model::sem::SemRole;

    fn facts(role: SemRole, range: Option<(f64, f64, f64)>) -> PolicyView<'static> {
        PolicyView {
            moment: PolicyMoment::Focus,
            role,
            flags: 0,
            name: Some("Volume"),
            description: None,
            range,
        }
    }

    #[test]
    fn the_shell_window_claim_is_silenced_and_a_unit_slider_speaks_percent() {
        ext_gnome_shell::register_catalogs();
        let p = ShellPolicy::default();
        assert_eq!(
            p.decide(&facts(SemRole::Window, None)),
            PolicyVerdict::Silence
        );
        assert_eq!(
            p.decide(&facts(SemRole::Slider, Some((0.25, 0.0, 1.0)))),
            PolicyVerdict::Value("25 percent".to_owned())
        );
        assert_eq!(
            p.decide(&facts(SemRole::Button, None)),
            PolicyVerdict::Default
        );
    }

    #[test]
    fn the_native_notification_source_lists_and_dismisses_banners_but_never_a_secret() {
        use std::sync::Arc;

        use gorca_core::ChooserId;
        use gorca_core::chooser::{ActionList, ChooserItem, ChooserOut, FoldedFilter, PageResult};
        use gorca_model::{AppId, ConnectorId, LocalId, NodeKey};

        ext_gnome_shell::register_catalogs();
        let p = ShellPolicy::default();
        let key = NodeKey {
            app: AppId {
                connector: ConnectorId(1),
                serial: 1,
            },
            local: LocalId(1),
        };
        let banner: Vec<Arc<str>> = ["probe-app", "Just now", "Probe title", "Probe body"]
            .into_iter()
            .map(Arc::from)
            .collect();
        p.notice(&NoticeFacts {
            role: SemRole::Alert,
            app_name: Some("gnome-shell"),
            texts: &banner,
            window: key,
        });
        let secret: Vec<Arc<str>> = ["Terminal", "Just now", "Login", "Password: hunter2"]
            .into_iter()
            .map(Arc::from)
            .collect();
        p.notice(&NoticeFacts {
            role: SemRole::Alert,
            app_name: Some("gnome-shell"),
            texts: &secret,
            window: key,
        });
        let regs = p.chooser_sources();
        assert_eq!(regs.len(), 1);
        assert_eq!(&*regs[0].name, ext_gnome_shell::SOURCE_NAME);
        let mut src = (regs[0].make)();
        let out = ChooserOut::new(ChooserId(1), 1, None);
        let PageResult::Ready(page) = src.page(0, 0..64, FoldedFilter::default(), 1, &out) else {
            panic!("native source answers synchronously");
        };
        assert_eq!(
            page.items.len(),
            1,
            "the secret banner never enters the history"
        );
        let item: &ChooserItem = &page.items[0];
        assert_eq!(&*item.label, "Probe title");
        let actions: ActionList = src.actions(item);
        assert_eq!(
            actions.as_slice(),
            &[ChooserAction::Move, ChooserAction::CopyText]
        );
        assert!(src.validate(item));
        let effects = src.act(item, ChooserAction::Move, false);
        assert_eq!(
            effects,
            vec![ChooserEffect::MoveTo {
                app: Arc::from("probe-app"),
                window: None
            }]
        );
        let PageResult::Ready(page) = src.page(0, 0..64, FoldedFilter::default(), 2, &out) else {
            panic!("second page");
        };
        assert!(page.items.is_empty(), "enter dismissed the record");
    }

    #[test]
    fn the_roles_the_rules_look_at_are_the_registry_codes_of_the_model() {
        assert_eq!(SemRole::Window.code(), ext_gnome_shell::role::WINDOW);
        assert_eq!(SemRole::Dialog.code(), ext_gnome_shell::role::DIALOG);
        assert_eq!(SemRole::Alert.code(), ext_gnome_shell::role::ALERT);
        assert_eq!(SemRole::Slider.code(), ext_gnome_shell::role::SLIDER);
        assert_eq!(
            SemRole::ProgressBar.code(),
            ext_gnome_shell::role::PROGRESS_BAR
        );
        for r in [SemRole::Dialog, SemRole::AlertDialog] {
            assert!(ext_gnome_shell::role::DIALOGS.contains(&r.code()));
        }
        for r in [SemRole::Slider, SemRole::ProgressBar, SemRole::Meter] {
            assert!(ext_gnome_shell::role::LEVELS.contains(&r.code()));
        }
        // A scroll bar is not a level (the legacy mapping had no scroll bar role at all).
        assert!(!ext_gnome_shell::role::LEVELS.contains(&SemRole::Scrollbar.code()));
    }
}
