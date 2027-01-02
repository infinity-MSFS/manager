// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

use infinity_ui::prelude::*;
use leptos_router::components::{Route, Router, Routes};
use leptos_router::path;

use crate::backdrop::Backdrop;
use crate::ext::{self, Extensions, use_extensions};
use crate::notices::{self, NoticeLayer};
use crate::pages;
use crate::shell::{NavBar, TitleBar};
use crate::state::{provide_app_state, use_app};
use crate::theme;
use infinity_ipc::dto::Theme;

#[component]
pub(crate) fn App(extensions: Extensions) -> impl IntoView {
    provide_app_state();
    theme::provide(use_app().prefs);
    ext::provide(extensions);
    crate::navdata::provide();
    let notices = notices::provide();
    notices::listen(notices);

    view! {
        <Router>
            <div class="relative h-screen w-screen overflow-hidden bg-black">
                <Backdrop />
                <Chrome />
            </div>
            <NoticeLayer notices=notices />
            <Background />
        </Router>

    }
}

/// Extension views that live as long as the window.
#[component]
fn Background() -> impl IntoView {
    use_extensions()
        .background
        .iter()
        .map(|view| view())
        .collect_view()
}

#[component]
fn Chrome() -> impl IntoView {
    let app = use_app();
    let surface = move || {
        if app.prefs.with(|p| p.theme) == Theme::Amoled {
            "relative flex h-full w-full flex-col overflow-hidden bg-black text-white"
        } else {
            "relative flex h-full w-full flex-col overflow-hidden bg-black/80 text-white"
        }
    };
    view! {
        <div class=surface>
            <TitleBar />
            <NavBar />
            <pages::FirstRunGate />
            <pages::LoginModal />
            <main class="min-h-0 flex-1 overflow-y-auto">
                <Routes fallback=|| view! { <pages::NotFound /> }>
                    <Route path=path!("/") view=pages::Library />
                    <Route path=path!("/settings") view=pages::Settings />
                    <Route path=path!("/liveries/:product") view=pages::Liveries />
                    <Route path=path!("/configure/:product") view=crate::configurator::ConfigurePage />
                    <Route path=path!("/login") view=pages::Login />
                    <Route path=path!("/welcome") view=pages::FirstRun />
                    <Route path=path!("/x/:slug") view=pages::Extension />
                </Routes>
            </main>
        </div>
    }
}
