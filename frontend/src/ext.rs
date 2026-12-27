// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! What an edition can add to the community UI without forking it.
//!
//! Every slot takes plain `fn` pointers so an [`Extensions`] value is built
//! once at start-up, before any reactive owner exists, and each view is
//! created where the slot renders: inside the router, the app state and the
//! notice layer, so extension views can use all three.

use std::sync::Arc;

use infinity_ipc::catalog::{Product, ProductId};
use infinity_ipc::dto::SessionState;
use infinity_ui::prelude::*;

use crate::state::AppState;

#[derive(Debug, Clone, Default)]
pub struct Extensions {
    /// Pages of their own at `/x/<slug>`, linked from the nav bar as
    /// each one's [`Nav`] says.
    pub pages: Vec<Page>,
    /// Buttons on a product's row in the library, beside Configure and
    /// Liveries, each opening one of [`Self::pages`].
    pub product_actions: Vec<ProductAction>,
    /// Sections on the Settings page, after the built-in integrations.
    pub settings: Vec<SettingsSection>,
    /// Panels at the top of every configurator, above the product's own
    /// schema. Each decides for itself whether it applies to the product.
    pub configurator: Vec<ConfiguratorPanel>,
    /// Views mounted once for the life of the window, for work that is
    /// not tied to a page: listening for events, raising notices.
    pub background: Vec<fn() -> AnyView>,
    /// Views on the nav bar's right, before the dropdowns and account
    /// controls: status indicators such as an update being ready. Each
    /// renders nothing while it has nothing to say.
    pub nav_actions: Vec<fn() -> AnyView>,
    /// Whether the library may list a product, on top of its own rules
    /// (`AppState::shows`); `None` adds none. Called inside a view's
    /// closure, so it may read signals. Display only, like [`Gate::Owns`].
    pub lists_product: Option<fn(AppState, &Product) -> bool>,
}

#[derive(Debug, Clone)]
pub struct Page {
    pub slug: &'static str,
    pub label: &'static str,
    pub gate: Gate,
    pub nav: Nav,
    pub view: fn() -> AnyView,
}

/// Where the nav bar links a page from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Nav {
    /// A tab of its own.
    #[default]
    Tab,
    /// A row of the dropdown with this label: pages that share a label
    /// share a dropdown (an edition's developer tools).
    Menu(&'static str),
    /// Not linked from the nav bar: reached from somewhere else, such as a
    /// [`ProductAction`].
    Hidden,
}

/// A button on a product's library row, shown once the product is
/// installed, that opens the extension page `slug`.
#[derive(Debug, Clone)]
pub struct ProductAction {
    pub label: &'static str,
    pub icon: IconData,
    pub gate: Gate,
    /// Whether the button belongs on this product's row.
    pub applies: fn(&Product) -> bool,
    pub slug: &'static str,
}

impl Page {
    pub fn path(&self) -> String {
        path(self.slug)
    }
}

#[derive(Debug, Clone)]
pub struct SettingsSection {
    pub label: &'static str,
    pub gate: Gate,
    pub view: fn() -> AnyView,
}

#[derive(Debug, Clone)]
pub struct ConfiguratorPanel {
    /// Called with the product being configured; render nothing (an empty
    /// view) when the panel does not apply to it.
    pub view: fn(&Product) -> AnyView,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    Everyone,
    SignedIn,
    Permission(&'static str),
    /// Signed in to an account that owns ANY of these products. Display
    /// only, as the library's own listing is: it hides a page, it guards
    /// nothing a backend serves.
    Owns(&'static [&'static str]),
}

impl Gate {
    /// `owned` is the account's products (`AppState::entitlements`), empty
    /// when signed out or not yet fetched. `AppState::allows` reads both.
    pub fn allows(self, session: &SessionState, owned: &[ProductId]) -> bool {
        match (self, session) {
            (Self::Everyone, _) => true,
            (Self::SignedIn, SessionState::SignedIn { .. }) => true,
            (Self::Permission(p), SessionState::SignedIn { profile }) => profile.has_permission(p),
            (Self::Owns(ids), SessionState::SignedIn { .. }) => {
                ids.iter().any(|id| owned.iter().any(|o| o == id))
            }
            _ => false,
        }
    }
}

pub(crate) fn path(slug: &str) -> String {
    format!("/x/{slug}")
}

pub(crate) fn provide(extensions: Extensions) {
    provide_context(Arc::new(extensions));
}

pub(crate) fn use_extensions() -> Arc<Extensions> {
    use_context::<Arc<Extensions>>().unwrap_or_default()
}
