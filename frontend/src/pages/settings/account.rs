// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

use infinity_ipc::commands as cmd;
use infinity_ipc::dto::{Channel, SessionState};
use infinity_ui::prelude::*;

use super::{ErrorNote, Field, TAG, choices, save_prefs};
use crate::editorial::EYEBROW;
use crate::ipc;
use crate::pages::library::title_case;
use crate::routes;
use crate::state::use_app;

#[component]
pub(super) fn Account() -> impl IntoView {
    let app = use_app();
    let error = RwSignal::new(None);
    let sign_out = Action::new_local(move |(): &()| async move {
        error.set(ipc::invoke::<cmd::AuthLogout>(&()).await.err());
    });
    // A purchase or role granted since sign-in, without signing out and in.
    // The backend also does this on its own when the window regains focus.
    let refresh = Action::new_local(move |(): &()| async move {
        match ipc::invoke::<cmd::AccountRefresh>(&()).await {
            Ok(owned) => {
                app.entitlements.set(owned);
                error.set(None);
            }
            Err(e) => error.set(Some(e)),
        }
    });
    // One tag per product: a comma-joined line wraps raggedly once an
    // account owns more than two or three.
    let owned = move || {
        let plain = |text: &'static str| {
            view! { <span class="text-sm font-light text-white/85">{text}</span> }.into_any()
        };
        app.entitlements.with(|e| match e {
            Some(e) if e.products.is_empty() => plain("None yet"),
            Some(e) => e
                .products
                .iter()
                .map(|id| {
                    view! {
                        <span data-selectable class=TAG>{id.clone()}</span>
                    }
                })
                .collect_view()
                .into_any(),
            None => plain("Unknown"),
        })
    };
    move || {
        match app.session.get() {
        SessionState::SignedIn { profile } => view! {
            <div class="max-w-2xl">
                <dl>
                    <Field label="Name" value=profile.name.clone().unwrap_or_default() />
                    <Field label="Email" value=profile.email.clone().unwrap_or_default() />
                    <div class="flex items-baseline justify-between gap-8 border-t border-white/10 py-3">
                        <dt class=cn!(EYEBROW, "shrink-0 text-white/40")>"Products"</dt>
                        <dd class="flex flex-wrap justify-end gap-1.5">{owned}</dd>
                    </div>
                </dl>
                <div class="mt-4 flex gap-2">
                    <Button
                        variant=Variant::Ghost
                        icon=icons::REFRESH_CW
                        loading=refresh.pending()
                        on_click=Callback::new(move |()| {
                            refresh.dispatch(());
                        })
                    >
                        "Refresh purchases"
                    </Button>
                    <Button
                        variant=Variant::Ghost
                        tone=Tone::Danger
                        icon=icons::LOG_OUT
                        loading=sign_out.pending()
                        on_click=Callback::new(move |()| {
                            sign_out.dispatch(());
                        })
                    >
                        "Sign out"
                    </Button>
                </div>
                {move || error.get().map(|e| view! { <div class="mt-4"><ErrorNote error=e /></div> })}
            </div>
        }
        .into_any(),
        _ => view! {
            <div class="flex max-w-2xl items-center justify-between border-t border-white/10 py-4">
                <span class="font-light text-white/65">"Not signed in."</span>
                <Button variant=Variant::Solid icon=icons::LOG_IN href=routes::LOGIN>
                    "Sign in"
                </Button>
            </div>
        }
        .into_any(),
    }
    }
}

const CHANNELS: [(Channel, &str); 3] = [
    (Channel::Stable, "Released versions."),
    (Channel::Beta, "Release candidates, for testers."),
    (Channel::Nightly, "Daily builds. Expect breakage."),
];

/// Channels the build offers, narrowed to the account's rings when the
/// account's entitlements are known.
#[component]
pub(super) fn ChannelPicker() -> impl IntoView {
    let app = use_app();
    let error = RwSignal::new(None);
    let allowed = move |c: Channel| {
        let offered = app.capabilities.with(|caps| caps.channels.contains(&c));
        let granted = c == Channel::Stable
            || app
                .entitlements
                .with(|e| e.as_ref().is_none_or(|e| e.channels.contains(&c)));
        offered && granted
    };
    let current = app.channel();

    view! {
        <div class="max-w-2xl">
            {choices(
                CHANNELS.map(|(c, hint)| (c, title_case(c).to_string(), hint)),
                Signal::derive(move || current.get()),
                allowed,
                move |c| save_prefs(app, error, |p| p.channel = c),
            )}
            {move || error.get().map(|e| view! { <div class="mt-4"><ErrorNote error=e /></div> })}
        </div>
    }
}
