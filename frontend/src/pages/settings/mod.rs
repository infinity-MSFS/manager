// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

mod account;
mod appearance;
mod folders;
mod integrations;
pub(super) mod supervisor;

use infinity_ipc::IpcError;
use infinity_ipc::commands as cmd;
use infinity_ipc::dto::{CloseBehavior, MotionPreference, Preferences};
use infinity_ui::prelude::*;

use super::{ErrorNote, Page};
use crate::editorial::{EYEBROW, PageHead};
use crate::ext::use_extensions;
use crate::ipc;
use crate::state::{AppState, use_app};

/// The Settings page's categories, in sidebar order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Account,
    Simulator,
    Integrations,
    Interface,
    About,
}

impl Tab {
    const ALL: [Self; 5] = [
        Self::Account,
        Self::Simulator,
        Self::Integrations,
        Self::Interface,
        Self::About,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Account => "Account & updates",
            Self::Simulator => "Simulator",
            Self::Integrations => "Integrations",
            Self::Interface => "Interface",
            Self::About => "About",
        }
    }
}

#[component]
pub(crate) fn Settings() -> impl IntoView {
    let app = use_app();
    let yes_no = |b: bool| if b { "Yes" } else { "No" }.to_owned();
    // An edition without accounts or a choice of channel has nothing to
    // show under the first category.
    let shown = move |tab: Tab| {
        tab != Tab::Account
            || app
                .capabilities
                .with(|c| c.accounts || c.channels.len() > 1)
    };
    let chosen = RwSignal::new(None::<Tab>);
    let active = Memo::new(move |_| {
        chosen
            .get()
            .filter(|t| shown(*t))
            .or_else(|| Tab::ALL.into_iter().find(|t| shown(*t)))
            .unwrap_or(Tab::Simulator)
    });
    let nav = move || {
        Tab::ALL
            .into_iter()
            .filter(|t| shown(*t))
            .enumerate()
            .map(|(i, tab)| {
                let selected = move || active.get() == tab;
                view! {
                    <button
                        type="button"
                        aria-current=move || selected().then_some("page")
                        class=move || {
                            cn!(
                                "flex items-baseline gap-3 border-b py-3 text-left transition-colors",
                                if selected() { "border-accent-400 text-white" } else { "border-white/10 text-white/55 hover:border-white/30 hover:text-white" },
                            )
                        }
                        on:click=move |_| chosen.set(Some(tab))
                    >
                        <span class="font-mono text-[11px] text-accent-400/80">{format!("{:02}", i + 1)}</span>
                        <span class="text-sm">{tab.label()}</span>
                    </button>
                }
            })
            .collect_view()
    };
    let extension_sections = use_extensions()
        .settings
        .iter()
        .cloned()
        .map(|section| {
            move || {
                app.allows(section.gate)
                    .then(|| view! { <Group title=section.label>{(section.view)()}</Group> })
            }
        })
        .collect_view();

    view! {
        <Page>
            <PageHead eyebrow="Infinity / Settings" title="Settings." />
            {(!ipc::in_shell())
                .then(|| {
                    view! {
                        <p class="mb-12 max-w-xl border-l border-accent-400/40 pl-5 font-light text-white/65">
                            "Browser preview: there is no backend outside the desktop shell. Run `cargo xtask dev` for the full app."
                        </p>
                    }
                })}
            <div class="grid gap-12 md:grid-cols-[220px_minmax(0,1fr)]">
                <aside class="self-start md:sticky md:top-8">
                    <nav class="flex flex-col border-t border-white/10">{nav}</nav>
                </aside>
                // Every panel stays mounted, so a draft or a sign-in under
                // way in one survives a look at another.
                <div class="min-w-0">
                    <Panel tab=Tab::Account active=active>
                        {move || {
                            app.capabilities
                                .get()
                                .accounts
                                .then(|| {
                                    view! {
                                        <Group title="Account" hint="The Infinity account this manager is signed in to, and what it owns.">
                                            <account::Account />
                                        </Group>
                                    }
                                })
                        }}
                        {move || {
                            (app.capabilities.get().channels.len() > 1)
                                .then(|| {
                                    view! {
                                        <Group title="Update channel" hint="Which builds you receive, of your aircraft and of the manager itself.">
                                            <account::ChannelPicker />
                                        </Group>
                                    }
                                })
                        }}
                    </Panel>
                    <Panel tab=Tab::Simulator active=active>
                        <Group title="Install folders" hint="Where aircraft and liveries are installed.">
                            <folders::InstallFolders />
                        </Group>
                        <Group title="Launch supervisor">
                            <supervisor::Supervisor />
                        </Group>
                        <Group title="Simulator paths" hint="Do not change unless you know what you are doing.">
                            <folders::SimOverrides />
                        </Group>
                    </Panel>
                    <Panel tab=Tab::Integrations active=active>
                        {move || {
                            app.capabilities
                                .get()
                                .navigraph
                                .then(|| {
                                    view! {
                                        <Group title="Navigraph" hint="Charts in the EFB and current navdata for your aircraft.">
                                            <integrations::Navigraph />
                                        </Group>
                                    }
                                })
                        }}
                        <Group title="SimBrief">
                            <integrations::SimBrief />
                        </Group>
                        <Group title="EFB tablets">
                            <integrations::Efb />
                        </Group>
                        {extension_sections}
                    </Panel>
                    <Panel tab=Tab::Interface active=active>
                        <Group title="Appearance">
                            <div class="flex flex-col gap-10">
                                <appearance::Appearance />
                                <Motion />
                            </div>
                        </Group>
                        <Group title="Window">
                            <CloseOption />
                        </Group>
                    </Panel>
                    <Panel tab=Tab::About active=active>
                        <Group title="About this build">
                            {move || {
                                let info = app.info.get();
                                let caps = app.capabilities.get();
                                let channels = caps.channels.iter().map(|c| c.as_str()).collect::<Vec<_>>().join(", ");
                                view! {
                                    <dl class="max-w-2xl">
                                        <Field label="Version" value=info.as_ref().map(|i| i.version.clone()).unwrap_or_default() />
                                        <Field label="Edition" value=info.as_ref().map(|i| format!("{:?}", i.edition)).unwrap_or_default() />
                                        <Field label="Platform" value=info.as_ref().map(|i| format!("{} / {}", i.os, i.arch)).unwrap_or_default() />
                                        <Field label="Accounts" value=yes_no(caps.accounts) />
                                        <Field label="Store" value=yes_no(caps.store) />
                                        <Field label="Channels" value=channels />
                                    </dl>
                                }
                            }}
                        </Group>
                    </Panel>
                </div>
            </div>
        </Page>
    }
}

/// One category's sections, hidden unless its tab is the active one.
#[component]
fn Panel(tab: Tab, active: Memo<Tab>, children: Children) -> impl IntoView {
    view! {
        <div class=move || cn!("flex flex-col gap-12", (active.get() != tab).then_some("hidden"))>{children()}</div>
    }
}

/// A titled section of a panel, with a line on what it is for.
#[component]
fn Group(
    title: &'static str,
    #[prop(optional)] hint: Option<&'static str>,
    children: Children,
) -> impl IntoView {
    view! {
        <section class="border-t border-white/10 pt-10 first:border-t-0 first:pt-0">
            <h2 class="text-2xl font-extralight tracking-tight">{title}</h2>
            {hint.map(|h| view! { <p class="mt-2 max-w-xl text-sm leading-relaxed font-light text-white/55">{h}</p> })}
            <div class="mt-6">{children()}</div>
        </section>
    }
}

/// A row of options to pick one from, each with a line on what it does.
fn choices<T: Copy + PartialEq + Send + Sync + 'static>(
    options: impl IntoIterator<Item = (T, String, &'static str)>,
    current: Signal<T>,
    enabled: impl Fn(T) -> bool + Copy + Send + Sync + 'static,
    pick: impl Fn(T) + Copy + 'static,
) -> impl IntoView {
    view! {
        <div class="grid grid-cols-3 border-t border-white/10">
            {options
                .into_iter()
                .map(|(value, label, hint)| {
                    let selected = move || current.get() == value;
                    view! {
                        <button
                            type="button"
                            disabled=move || !enabled(value)
                            aria-pressed=move || selected().to_string()
                            class=move || {
                                cn!(
                                    "flex flex-col gap-1 border-b py-4 pr-4 text-left transition-colors disabled:opacity-35",
                                    if selected() { "border-accent-400" } else { "border-white/10 hover:border-white/30" },
                                )
                            }
                            on:click=move |_| pick(value)
                        >
                            <span class=move || {
                                cn!(EYEBROW, if selected() { "text-white" } else { "text-white/50" })
                            }>{label}</span>
                            <span class="text-sm font-light text-white/55">{hint}</span>
                        </button>
                    }
                })
                .collect_view()}
        </div>
    }
}

/// Saves preferences after `edit` changes the latest copy. Errors land in
/// `error`; success arrives back through `PreferencesChanged`.
fn save_prefs(
    app: AppState,
    error: RwSignal<Option<IpcError>>,
    edit: impl FnOnce(&mut Preferences),
) {
    let mut prefs = app.prefs.get_untracked();
    edit(&mut prefs);
    leptos::task::spawn_local(async move {
        error.set(ipc::invoke::<cmd::PrefsSave>(&prefs).await.err());
    });
}

/// One id in a wrapping row of them (owned products, found aircraft).
const TAG: &str = "border border-white/10 px-2 py-0.5 font-mono text-xs text-white/75";

#[component]
fn Field(label: &'static str, value: String) -> impl IntoView {
    view! {
        <div class="flex items-baseline justify-between border-t border-white/10 py-3">
            <dt class=cn!(EYEBROW, "text-white/40")>{label}</dt>
            <dd data-selectable class="text-sm font-light text-white/85">{value}</dd>
        </div>
    }
}

const MOTION_OPTIONS: [(MotionPreference, &str, &str); 3] = [
    (
        MotionPreference::Auto,
        "Auto",
        "Full motion, reduced while a simulator is running.",
    ),
    (MotionPreference::Full, "Full", "Always animate."),
    (
        MotionPreference::Reduced,
        "Reduced",
        "No animated backdrop or transitions.",
    ),
];

#[component]
fn Motion() -> impl IntoView {
    let app = use_app();
    let error = RwSignal::new(None::<IpcError>);
    let current = move || app.prefs.with(|p| p.motion);
    let note = move || {
        let sim = app.sim.get().running?;
        (current() == MotionPreference::Auto)
            .then(|| format!("Reduced now: {} is running.", sim.label()))
    };

    view! {
        <div class="max-w-2xl">
            <div class="mb-4 flex items-baseline justify-between">
                <span class="text-lg font-light">"Motion"</span>
                <span class="font-mono text-[11px] text-accent-300">{note}</span>
            </div>
            {choices(
                MOTION_OPTIONS.map(|(v, l, h)| (v, l.to_owned(), h)),
                Signal::derive(current),
                |_| true,
                move |v| save_prefs(app, error, |p| p.motion = v),
            )}
            {move || error.get().map(|e| view! { <div class="mt-4"><ErrorNote error=e /></div> })}
        </div>
    }
}

const CLOSE_OPTIONS: [(CloseBehavior, &str, &str); 3] = [
    (
        CloseBehavior::Ask,
        "Ask",
        "Choose between exiting and the tray each time.",
    ),
    (
        CloseBehavior::Tray,
        "Close to tray",
        "Keep running in the tray, serving aircraft.",
    ),
    (CloseBehavior::Exit, "Exit", "Quit the manager."),
];

/// What the titlebar's close button does; also where "Remember my choice"
/// in the close prompt is undone. While an aircraft is using the manager
/// the prompt shows regardless.
#[component]
fn CloseOption() -> impl IntoView {
    let app = use_app();
    let error = RwSignal::new(None::<IpcError>);
    let current = move || app.prefs.with(|p| p.close_behavior);

    view! {
        <div class="max-w-2xl">
            <div class="mb-4 flex items-baseline justify-between">
                <span class="text-lg font-light">"Closing the window"</span>
                <span class="font-mono text-[11px] text-white/40">"Always asks while an aircraft is connected"</span>
            </div>
            {choices(
                CLOSE_OPTIONS.map(|(v, l, h)| (v, l.to_owned(), h)),
                Signal::derive(current),
                |_| true,
                move |v| save_prefs(app, error, |p| p.close_behavior = v),
            )}
            {move || error.get().map(|e| view! { <div class="mt-4"><ErrorNote error=e /></div> })}
        </div>
    }
}
