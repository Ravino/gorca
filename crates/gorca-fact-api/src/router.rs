// SPDX-License-Identifier: GPL-3.0-or-later
//! Scope router (ADR-0024 section 2.6): a fact's scope is pinned by its transport (FS-11) and
//! the router maps that pinned scope to the writer that owns it.
//!
//! Documents have their own writer (`doc actor` for a `DocRef`); native application scopes are
//! owned by the application writer. A browser-bus connection resolves `(tab, frame)` to a pinned
//! `Scope` before it reaches the runtime; the source itself never names a scope.

use gorca_model::ids::AppId;

use crate::admit::Scope;

/// The writer that owns one pinned scope.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum WriterKey {
    /// An application-wide (non-document) scope.
    App(AppId),
    /// One document of an application.
    Doc { app: AppId, doc: u64 },
}

impl WriterKey {
    /// The default route: a document scope goes to its doc writer, anything else to the app.
    #[must_use]
    pub const fn of(scope: Scope) -> WriterKey {
        match scope.doc {
            Some(doc) => WriterKey::Doc {
                app: scope.app,
                doc,
            },
            None => WriterKey::App(scope.app),
        }
    }
}

/// Decides which writer owns a pinned scope. The default routes by `scope.doc`; a host that
/// merges writers or pins a browser connection to a synthetic scope supplies its own.
pub trait ScopeRouter: Send + Sync {
    fn route(&self, scope: Scope) -> WriterKey;
}

/// The default router: [`WriterKey::of`].
#[derive(Copy, Clone, Debug, Default)]
pub struct DefaultRouter;

impl ScopeRouter for DefaultRouter {
    fn route(&self, scope: Scope) -> WriterKey {
        WriterKey::of(scope)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gorca_model::ids::ConnectorId;

    #[test]
    fn routes_documents_and_apps() {
        let app = AppId {
            connector: ConnectorId(7),
            serial: 3,
        };
        let doc = Scope {
            app,
            doc: Some(9),
            site: Some(1),
            tab: Some(2),
        };
        let bare = Scope {
            app,
            doc: None,
            site: None,
            tab: None,
        };
        assert_eq!(WriterKey::of(doc), WriterKey::Doc { app, doc: 9 });
        assert_eq!(WriterKey::of(bare), WriterKey::App(app));
        assert_eq!(DefaultRouter.route(doc), WriterKey::Doc { app, doc: 9 });
    }
}
