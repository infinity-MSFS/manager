// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

use infinity_ipc::commands as cmd;
use infinity_ipc::dto::{CloseBehavior, SessionState};
use infinity_ui::prelude::*;
use infinity_ui::{AccountItem, AccountMenu, TopNav, TopNavItem};
use leptos::html::Div;
use leptos_router::hooks::{use_location, use_navigate};
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;

use crate::brand::InfinityMark;
use crate::editorial::EYEBROW;
use crate::ext::{Nav, use_extensions};
use crate::ipc;
use crate::routes;
use crate::state::{AppState, use_app};
use crate::window::{WindowAction, perform};

#[component]
pub(crate) fn TitleBar() -> impl IntoView {
    let app = use_app();
    // `Some(in_use)` while the close prompt is open.
    let prompt = RwSignal::new(None::<bool>);
    let press = |action: WindowAction| Callback::new(move |()| perform(action));

    view! {
        <header
            data-tauri-drag-region
            class="relative z-50 grid h-9 shrink-0 grid-cols-[1fr_auto_1fr] items-center border-b border-white/10 bg-white/[0.04] px-1 backdrop-blur-xl"
        >
            <div data-tauri-drag-region></div>
            <div data-tauri-drag-region class="flex items-center gap-2.5">
                <InfinityMark class="pointer-events-none h-3.5 w-3.5" />
                <span class=cn!("pointer-events-none", EYEBROW)>"Infinity Manager"</span>
            </div>
            <div class="flex h-full justify-self-end">
                <ChromeButton label="Minimize" on_press=press(WindowAction::Minimize)>
                    <Icon icon=icons::MINUS class="h-4 w-4" />
                </ChromeButton>
                <ChromeButton label="Maximize" on_press=press(WindowAction::ToggleMaximize)>
                    <svg viewBox="0 0 24 24" class="h-3.5 w-3.5" fill="none" stroke="currentColor" stroke-width="2">
                        <rect x="4" y="4" width="16" height="16" rx="1" />
                    </svg>
                </ChromeButton>
                <ChromeButton
                    label="Close"
                    on_press=Callback::new(move |()| request_close(app, prompt))
                    danger=true
                >
                    <Icon icon=icons::X class="h-4 w-4" />
                </ChromeButton>
            </div>
        </header>
        // A sibling, never a child: the header's `backdrop-filter` makes it
        // the containing block for `position: fixed`, which would pin the
        // modal's overlay to the 36px titlebar instead of the window.
        <CloseDialog prompt=prompt />
    }
}

/// The close button, as in v3: a remembered choice is applied straight away
/// only while no aircraft is using the manager. With one connected (or when
/// that cannot be told) the prompt always shows, so exiting is never silent.
fn request_close(app: AppState, prompt: RwSignal<Option<bool>>) {
    let behavior = app.prefs.with_untracked(|p| p.close_behavior);
    leptos::task::spawn_local(async move {
        let in_use = ipc::invoke::<cmd::AppInUse>(&()).await;
        match (behavior, &in_use) {
            (CloseBehavior::Tray | CloseBehavior::Exit, Ok(false)) => apply_close(behavior),
            _ => prompt.set(Some(matches!(in_use, Ok(true)))),
        }
    });
}

fn apply_close(behavior: CloseBehavior) {
    match behavior {
        // The window's close is intercepted by the backend and hides it to
        // the tray; quitting needs its own command.
        CloseBehavior::Exit => leptos::task::spawn_local(async {
            if let Err(e) = ipc::invoke::<cmd::AppExit>(&()).await {
                ipc::warn(&format!("exit: {}", e.message));
            }
        }),
        CloseBehavior::Tray | CloseBehavior::Ask => perform(WindowAction::Close),
    }
}

#[component]
fn CloseDialog(prompt: RwSignal<Option<bool>>) -> impl IntoView {
    let app = use_app();
    let remember = RwSignal::new(false);
    let open = Signal::derive(move || prompt.with(Option::is_some));
    let in_use = Signal::derive(move || prompt.get().unwrap_or(false));

    let dismiss = Callback::new(move |()| {
        prompt.set(None);
        remember.set(false);
    });
    let choose = move |behavior: CloseBehavior| {
        Callback::new(move |()| {
            // Never remember a choice made while an aircraft is connected:
            // the warning exists so that one is not applied unseen next time.
            let keep = remember.get_untracked() && !in_use.get_untracked();
            prompt.set(None);
            remember.set(false);
            leptos::task::spawn_local(async move {
                if keep {
                    let mut prefs = app.prefs.get_untracked();
                    prefs.close_behavior = behavior;
                    if let Err(e) = ipc::invoke::<cmd::PrefsSave>(&prefs).await {
                        ipc::warn(&format!("remember close choice: {}", e.message));
                    }
                }
                apply_close(behavior);
            });
        })
    };
    let exit = choose(CloseBehavior::Exit);
    let tray = choose(CloseBehavior::Tray);

    let footer = ViewFn::from(move || {
        view! {
            <Button variant=Variant::Ghost size=Size::Md on_click=dismiss>
                "Cancel"
            </Button>
            <Button variant=Variant::Soft tone=Tone::Danger size=Size::Md on_click=exit>
                "Exit app"
            </Button>
            <Button variant=Variant::Solid size=Size::Md on_click=tray>
                "Close to tray"
            </Button>
        }
    });

    view! {
        <Modal
            open=open
            on_close=dismiss
            title="Close Infinity Manager?"
            width="max-w-md"
            footer=footer
        >
            <div class="flex flex-col gap-4">
                <Show when=move || in_use.get()>
                    <Callout tone=Tone::Warning title="An aircraft is using Infinity Manager">
                        "Exiting the app deactivates the aircraft until you open the manager again. Close to tray keeps it running."
                    </Callout>
                </Show>
                <p class="font-light text-white/75">"Do you want to exit the app or close it to the tray?"</p>
                <Show when=move || !in_use.get()>
                    <Checkbox
                        checked=remember
                        on_change=Callback::new(move |on: bool| remember.set(on))
                        label="Remember my choice"
                    />
                </Show>
            </div>
        </Modal>
    }
}

#[component]
fn ChromeButton(
    label: &'static str,
    on_press: Callback<()>,
    #[prop(optional)] danger: bool,
    children: Children,
) -> impl IntoView {
    view! {
        <button
            type="button"
            aria-label=label
            title=label
            class=cn!(
                "flex h-full w-11 items-center justify-center text-white/60 transition-colors duration-150",
                if danger { "hover:bg-red-500/80 hover:text-white" } else { "hover:bg-white/10 hover:text-white" },
            )
            on:click=move |_| on_press.run(())
        >
            {children()}
        </button>
    }
}

#[component]
pub(crate) fn NavBar() -> impl IntoView {
    let location = use_location();
    let navigate = use_navigate();
    // The tabs move when the actions beside them change width (`nav.app-nav`
    // in app.css), and `TopNav` places its underline only when `active`, the
    // tabs or the window change: reading `reflow` here has it measure again.
    let reflow = RwSignal::new(0_u32);
    let active = Signal::derive(move || {
        reflow.track();
        location.pathname.get()
    });
    let app = use_app();
    let extensions = use_extensions();
    let items = Signal::derive(move || {
        let mut items = vec![TopNavItem::new("My Products", routes::LIBRARY)];
        items.extend(
            extensions
                .pages
                .iter()
                .filter(|p| p.nav == Nav::Tab && app.allows(p.gate))
                .map(|p| TopNavItem::new(p.label, p.path())),
        );
        items.push(TopNavItem::new("Settings", routes::SETTINGS));
        items
    });

    view! {
        <TopNav
            class="app-nav relative z-40 shrink-0"
            items=items
            active=active
            on_select=Callback::new(move |href: String| navigate(&href, Default::default()))
            brand=ViewFn::from(|| ())
            actions=ViewFn::from(move || view! { <NavActionRow reflow=reflow /> })
            breakpoint=0.0
        />
    }
}

/// Everything right of the tabs, never narrower than its content: the bar's
/// grid (app.css) gives it that width and the tabs what is left. `reflow` is
/// bumped whenever the width changes.
#[component]
fn NavActionRow(reflow: RwSignal<u32>) -> impl IntoView {
    let row: NodeRef<Div> = NodeRef::new();
    let observer =
        StoredValue::new_local(None::<(web_sys::ResizeObserver, Closure<dyn FnMut(js_sys::Array)>)>);
    Effect::new(move |installed: Option<bool>| {
        if installed == Some(true) {
            return true;
        }
        let Some(row) = row.get() else {
            return false;
        };
        let callback = Closure::<dyn FnMut(js_sys::Array)>::new(move |_: js_sys::Array| {
            reflow.try_update(|n| *n = n.wrapping_add(1));
        });
        let Ok(ro) = web_sys::ResizeObserver::new(callback.as_ref().unchecked_ref()) else {
            return true;
        };
        ro.observe(&row);
        observer.set_value(Some((ro, callback)));
        true
    });
    on_cleanup(move || {
        observer.update_value(|slot| {
            if let Some((ro, _)) = slot.take() {
                ro.disconnect();
            }
        });
    });

    view! {
        // The padding keeps the tabs off it once they stand side by side.
        <div node_ref=row class="flex w-max shrink-0 items-center gap-3 pl-6">
            <NavActions />
            <NavMenus />
            <AccountControls />
        </div>
    }
}

/// The editions' own nav bar indicators (`Extensions::nav_actions`).
#[component]
fn NavActions() -> impl IntoView {
    use_extensions()
        .nav_actions
        .iter()
        .map(|view| view())
        .collect_view()
}

/// The pages filed under a dropdown ([`Nav::Menu`]), one dropdown per
/// label, each listing the pages this account may open.
#[component]
fn NavMenus() -> impl IntoView {
    let app = use_app();
    let location = use_location();
    let navigate = use_navigate();
    let extensions = use_extensions();
    move || {
        // Built again on every navigation: a popover has no way to be
        // closed from inside, and a new one starts closed.
        let path = location.pathname.get();
        let mut menus: Vec<(&'static str, Vec<(&'static str, String)>)> = Vec::new();
        for page in &extensions.pages {
            let Nav::Menu(label) = page.nav else { continue };
            if !app.allows(page.gate) {
                continue;
            }
            let row = (page.label, page.path());
            match menus.iter_mut().find(|(l, _)| *l == label) {
                Some((_, rows)) => rows.push(row),
                None => menus.push((label, vec![row])),
            }
        }
        menus
            .into_iter()
            .map(|(label, rows)| {
                let here = rows.iter().any(|(_, href)| *href == path);
                let rows = StoredValue::new(rows);
                let navigate = navigate.clone();
                view! {
                    <Popover
                        align_end=true
                        width="w-56"
                        trigger=ViewFn::from(move || {
                            view! {
                                <button
                                    type="button"
                                    class=cn!(
                                        "mr-3 flex items-center gap-1.5 rounded-lg px-2.5 py-1.5 text-sm transition-colors duration-150 hover:bg-white/10 hover:text-white",
                                        if here { "text-white" } else { "text-white/60" },
                                    )
                                >
                                    {label}
                                    <Icon icon=icons::CHEVRON_DOWN class="h-3.5 w-3.5" />
                                </button>
                            }
                        })
                    >
                        {
                            let navigate = navigate.clone();
                            rows.get_value()
                                .into_iter()
                                .map(|(name, href)| {
                                    let go = navigate.clone();
                                    view! {
                                        <MenuItem on_click=Callback::new(move |()| {
                                            go(&href, Default::default())
                                        })>{name}</MenuItem>
                                    }
                                })
                                .collect_view()
                        }
                    </Popover>
                }
            })
            .collect_view()
    }
}

#[component]
fn AccountControls() -> impl IntoView {
    let app = use_app();
    let navigate = use_navigate();

    let items = Signal::derive(|| {
        vec![
            AccountItem::new("settings", "Account Settings").icon(icons::SETTINGS),
            AccountItem::new("logout", "Sign Out")
                .icon(icons::LOG_OUT)
                .tone(Tone::Danger),
        ]
    });
    let go = navigate.clone();
    let on_select = Callback::new(move |id: String| match id.as_str() {
        "settings" => go(routes::SETTINGS, Default::default()),
        "logout" => leptos::task::spawn_local(async {
            if let Err(e) = ipc::invoke::<cmd::AuthLogout>(&()).await {
                ipc::warn(&format!("sign out: {}", e.message));
            }
        }),
        _ => {}
    });

    move || {
        if !app.capabilities.get().accounts {
            return ().into_any();
        }
        match app.session.get() {
            SessionState::SignedIn { profile } => view! {
                <AccountMenu
                    name=profile
                        .name
                        .clone()
                        .or_else(|| profile.email.clone())
                        .unwrap_or_else(|| "Signed in".to_owned())
                    email=profile.email.clone()
                    picture=profile.picture.clone()
                    items=items
                    on_select=on_select
                />
            }
            .into_any(),
            _ => {
                view! {
                    <Button
                        variant=Variant::Solid
                        icon=icons::LOG_IN
                        on_click=Callback::new(move |()| app.login_open.set(true))
                    >
                        "Sign In"
                    </Button>
                }
                .into_any()
            }
        }
    }
}
