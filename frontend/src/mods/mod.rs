// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! The Mod Manager page, for the `infinity-mods` plugin: the `mod.toml`
//! mods found on this PC, which are enabled and in what order, what the
//! manager found wrong with each against the loaded aircraft, and what the
//! aircraft answered.
//!
//! Open to everyone, signed in or not: freeware users mod too, and what a
//! user may change is the aircraft's to say. The page only shows the
//! plugin's state; the plugin holds the mods on the aircraft whether or not
//! the page is open.

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::editorial::{EYEBROW, ErrorNote, HeaderStat, HoverRule, PageHead, SectionLabel};
use crate::ipc;
use infinity_ipc::IpcError;
use infinity_mods_ipc::protocol::{HostState, ProblemCode, StatusReason};
use infinity_mods_ipc::{
    AircraftStatus, Answer, Issue, Link, ModCard, ModsOpenFolder, ModsRescan, ModsSetEnabled,
    ModsSetOrder, ModsView, ModsViewGet, SetEnabledArgs, Source,
};
use infinity_ui::prelude::*;
use leptos::task::spawn_local;

const POLL_MS: u32 = 1_000;

/// The library rows that carry the Mods button: the aircraft whose systems
/// modules host the modding API.
pub const MOD_PRODUCT_IDS: &[&str] = &["aerodynamics-dc10"];

/// Adds the Mods page, for everyone, reached from a "Mods" button on each
/// moddable aircraft's library card (not a nav tab: mods belong to an
/// aircraft). The desktop app must register the `infinity-mods` plugin.
pub fn register(extensions: &mut crate::Extensions) {
    extensions.pages.push(crate::ExtensionPage {
        slug: "mods",
        label: "Mods",
        gate: crate::Gate::Everyone,
        nav: crate::Nav::Hidden,
        view: || view! { <Mods /> }.into_any(),
    });
    extensions.product_actions.push(crate::ProductAction {
        label: "Mods",
        icon: icons::PACKAGE,
        gate: crate::Gate::Everyone,
        applies: |p| MOD_PRODUCT_IDS.contains(&p.id.as_str()),
        slug: "mods",
    });
}

/// Runs `tick` every `every_ms` while the calling component is mounted.
fn poll<F>(every_ms: u32, mut tick: impl FnMut() -> F + 'static)
where
    F: Future<Output = ()> + 'static,
{
    let alive = Arc::new(AtomicBool::new(true));
    let flag = alive.clone();
    on_cleanup(move || flag.store(false, Ordering::Relaxed));
    spawn_local(async move {
        while alive.load(Ordering::Relaxed) {
            tick().await;
            ipc::sleep(every_ms).await;
        }
    });
}

/// What the page edits through: the shown state and the last refusal.
#[derive(Debug, Clone, Copy)]
struct Ctx {
    state: RwSignal<Option<ModsView>>,
    error: RwSignal<Option<IpcError>>,
}

impl Ctx {
    fn take(self, result: Result<ModsView, IpcError>) {
        match result {
            Ok(v) => {
                self.state.set(Some(v));
                self.error.set(None);
            }
            Err(e) => self.error.set(Some(e)),
        }
    }

    fn set_enabled(self, key: String, enabled: bool) {
        spawn_local(async move {
            self.take(ipc::invoke::<ModsSetEnabled>(&SetEnabledArgs { key, enabled }).await);
        });
    }

    fn set_order(self, ids: Vec<String>) {
        spawn_local(async move {
            self.take(ipc::invoke::<ModsSetOrder>(&ids).await);
        });
    }

    fn open(self, key: Option<String>) {
        spawn_local(async move {
            if let Err(e) = ipc::invoke::<ModsOpenFolder>(&key).await {
                self.error.set(Some(e));
            }
        });
    }
}

/// The page, at `/x/mods`.
#[component]
pub fn Mods() -> impl IntoView {
    let ctx = Ctx {
        state: RwSignal::new(None),
        error: RwSignal::new(None),
    };
    let load_error = RwSignal::new(None::<IpcError>);
    // Opening the page looks for new mods.
    let rescan = Action::new_local(move |(): &()| async move {
        ctx.take(ipc::invoke::<ModsRescan>(&()).await);
    });
    rescan.dispatch(());
    poll(POLL_MS, move || async move {
        match ipc::invoke::<ModsViewGet>(&()).await {
            Ok(v) => {
                ctx.state.set(Some(v));
                load_error.set(None);
            }
            Err(e) => load_error.set(Some(e)),
        }
    });

    // Memos, so the once-a-second poll redraws only what changed.
    let cards = Memo::new(move |_| ctx.state.with(|s| s.as_ref().map(|s| s.mods.clone())));
    let aircraft = Memo::new(move |_| {
        ctx.state
            .with(|s| s.as_ref().and_then(|s| s.aircraft.clone()))
    });
    let link = Memo::new(move |_| {
        ctx.state
            .with(|s| s.as_ref().map(|s| (s.link, s.link_error.clone())))
    });
    let others = Memo::new(move |_| {
        ctx.state
            .with(|s| s.as_ref().map(|s| s.others.clone()).unwrap_or_default())
    });
    let roots = Memo::new(move |_| {
        ctx.state.with(|s| {
            s.as_ref()
                .map(|s| (s.roots.clone(), s.manager_dir.clone()))
                .unwrap_or_default()
        })
    });

    let found = Signal::derive(move || {
        cards.with(|c| {
            c.as_ref()
                .map_or_else(|| "—".to_owned(), |c| format!("{:02}", c.len()))
        })
    });
    let enabled = Signal::derive(move || {
        cards.with(|c| {
            c.as_ref().map_or_else(
                || "—".to_owned(),
                |c| format!("{:02}", c.iter().filter(|m| m.enabled).count()),
            )
        })
    });
    let shown_aircraft = Signal::derive(move || {
        aircraft.with(|a| a.as_ref().map_or_else(|| "—".to_owned(), aircraft_name))
    });

    view! {
        <crate::editorial::Page>
            <PageHead
                eyebrow="Infinity / Mods"
                title="Aircraft"
                accent="Mods."
                lead="Change how the DC-10, MD-10 and KC-10 behave, within the limits the aircraft sets. Put a mod's folder in your Community folder or in the manager's mods folder, enable it here, and it is applied whenever the aircraft is loaded. No account is needed."
                aside=ViewFn::from(move || {
                    view! {
                        <dl class="flex gap-10 font-mono text-[11px] md:flex-col md:gap-4 md:text-right">
                            <HeaderStat label="Aircraft" value=shown_aircraft />
                            <HeaderStat label="Found" value=found />
                            <HeaderStat label="Enabled" value=enabled />
                        </dl>
                    }
                })
            />
            {move || {
                ctx.error
                    .get()
                    .or_else(|| load_error.get())
                    .map(|e| view! { <div class="mb-10"><ErrorNote error=e /></div> })
            }}

            <div class="mb-8 flex items-center gap-4">
                <div class=cn!("flex flex-1 items-center gap-4", EYEBROW)>
                    <span class="text-accent-400/80">"01"</span>
                    <span>"Aircraft"</span>
                    <span class="h-px flex-1 bg-white/10"></span>
                </div>
                <Button
                    variant=Variant::Ghost
                    size=Size::Sm
                    icon=icons::REFRESH_CW
                    loading=rescan.pending()
                    on_click=Callback::new(move |()| {
                        rescan.dispatch(());
                    })
                >
                    "Rescan"
                </Button>
                <Button
                    variant=Variant::Ghost
                    size=Size::Sm
                    icon=icons::HARD_DRIVE
                    on_click=Callback::new(move |()| ctx.open(None))
                >
                    "Open mods folder"
                </Button>
            </div>
            <AircraftPanel aircraft=aircraft link=link />

            <div class="mt-16">
                <SectionLabel num="02" label="Mods, in the order they are applied" />
                {move || match cards.get() {
                    None => view! { <Skeleton class="h-32 w-full" /> }.into_any(),
                    Some(cards) if cards.is_empty() => view! { <NoMods /> }.into_any(),
                    Some(cards) => {
                        let order = id_order(&cards);
                        let names: BTreeMap<String, String> = cards
                            .iter()
                            .filter_map(|c| c.info.as_ref().map(|i| (i.id.clone(), i.name.clone())))
                            .collect();
                        let live = aircraft.with(|a| a.as_ref().is_some_and(|a| a.host == HostState::Ready));
                        view! {
                            <div class="flex flex-col gap-10">
                                {cards
                                    .into_iter()
                                    .enumerate()
                                    .map(|(i, card)| {
                                        view! {
                                            <ModRow
                                                index=i + 1
                                                card=card
                                                order=order.clone()
                                                names=names.clone()
                                                live=live
                                                ctx=ctx
                                            />
                                        }
                                    })
                                    .collect_view()}
                            </div>
                        }
                            .into_any()
                    }
                }}
            </div>

            {move || {
                let others = others.get();
                (!others.is_empty())
                    .then(|| {
                        view! {
                            <div class="mt-16">
                                <SectionLabel num="03" label="Other active mods" />
                                <p class="mb-4 max-w-3xl text-sm font-light text-white/55">
                                    "Mods the aircraft holds that this manager did not load: programs using the modding API, or another manager. Shown so a modded aircraft is never a surprise; manage them where they came from."
                                </p>
                                <ul class="flex flex-col gap-2">
                                    {others
                                        .into_iter()
                                        .map(|m| {
                                            let counts = format!(
                                                "{} params · {} inputs · {} faults{}",
                                                m.params,
                                                m.inputs,
                                                m.faults,
                                                if m.subscribed > 0 { format!(" · reading {}", m.subscribed) } else { String::new() },
                                            );
                                            view! {
                                                <li class="flex flex-wrap items-baseline gap-x-4 border-l border-white/10 pl-4">
                                                    <span class="font-mono text-sm text-white/85">{m.mod_id}</span>
                                                    <span class="text-xs text-white/45">{m.version}</span>
                                                    <span class="text-xs tabular-nums text-white/45">{counts}</span>
                                                </li>
                                            }
                                        })
                                        .collect_view()}
                                </ul>
                            </div>
                        }
                    })
            }}

            <div class="mt-16 border-t border-white/10 pt-6">
                <p class=cn!("mb-3", EYEBROW)>"Folders searched"</p>
                <ul class="flex flex-col gap-1 font-mono text-xs text-white/45" data-selectable>
                    {move || {
                        let (roots, manager) = roots.get();
                        roots
                            .into_iter()
                            .map(|r| {
                                let own = r == manager;
                                view! {
                                    <li>
                                        {r}
                                        {own.then(|| view! { <span class="ml-2 text-accent-300/70">"(the manager's mods folder)"</span> })}
                                    </li>
                                }
                            })
                            .collect_view()
                    }}
                </ul>
                <p class="mt-3 max-w-3xl text-xs font-light text-white/40">
                    "A mod is a folder with a mod.toml at its root, directly inside one of these."
                </p>
            </div>
        </crate::editorial::Page>
    }
}

/// The distinct usable mod ids, in the order shown.
fn id_order(cards: &[ModCard]) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for id in cards.iter().filter_map(|c| c.info.as_ref().map(|i| &i.id)) {
        if !ids.contains(id) {
            ids.push(id.clone());
        }
    }
    ids
}

/// `ids` with `id` moved one place up or down.
fn moved(mut ids: Vec<String>, id: &str, up: bool) -> Vec<String> {
    if let Some(i) = ids.iter().position(|x| x == id) {
        let j = if up {
            i.checked_sub(1)
        } else {
            Some(i + 1).filter(|j| *j < ids.len())
        };
        if let Some(j) = j {
            ids.swap(i, j);
        }
    }
    ids
}

fn module_name(module: &str) -> String {
    match module {
        "dc10" => "DC-10".to_owned(),
        "kc10" => "KC-10".to_owned(),
        "md10" => "MD-10".to_owned(),
        other => other.to_owned(),
    }
}

fn aircraft_name(a: &AircraftStatus) -> String {
    a.variant.clone().unwrap_or_else(|| module_name(&a.module))
}

fn host_text(host: HostState) -> &'static str {
    match host {
        HostState::Ready => "Taking mods.",
        HostState::NotReady => "The module is up but no aircraft is loaded yet.",
        HostState::Locked => {
            "The aircraft's product is not verified for this user yet: nothing is applied until it is. Mods are sent as soon as it is verified."
        }
        HostState::Guest => {
            "You are a guest in a Shared Cockpit session: the host seat's mods apply to the whole session, so yours are not sent. They apply again when you fly on your own."
        }
    }
}

fn reason_text(r: StatusReason) -> &'static str {
    match r {
        StatusReason::Adopted => "a new aircraft was loaded",
        StatusReason::Rebuilt => "the aircraft was rebuilt for waiting changes",
        StatusReason::Verdict => "the aircraft's permissions changed",
        StatusReason::LeaseExpired => "a mod's input lease ran out",
        StatusReason::Share => "a Shared Cockpit session changed",
    }
}

#[component]
fn AircraftPanel(
    aircraft: Memo<Option<AircraftStatus>>,
    link: Memo<Option<(Link, Option<String>)>>,
) -> impl IntoView {
    let headline = move || match link.get().map(|(l, _)| l) {
        None => "Loading".to_owned(),
        Some(Link::Down) => "The mods bridge could not start".to_owned(),
        Some(Link::Waiting) => "Waiting for the aircraft".to_owned(),
        Some(Link::Connecting) => {
            "The sim is connected; waiting for the aircraft to answer".to_owned()
        }
        Some(Link::Answered) => aircraft.with(|a| {
            a.as_ref().map_or_else(
                || "Connected".to_owned(),
                |a| format!("Connected to the {}", aircraft_name(a)),
            )
        }),
    };
    let detail = move || match link.get().map(|(l, _)| l) {
        Some(Link::Waiting) => Some(
            "Load the DC-10, MD-10 or KC-10 in the sim. Enabled mods are applied as soon as it answers.",
        ),
        Some(Link::Answered) => aircraft.with(|a| a.as_ref().map(|a| host_text(a.host))),
        _ => None,
    };
    let link_error = move || link.get().and_then(|(_, e)| e);
    let answered = move || link.get().is_some_and(|(l, _)| l == Link::Answered);
    let field = move |f: fn(&AircraftStatus) -> bool| {
        Signal::derive(move || aircraft.with(|a| a.as_ref().is_some_and(f)))
    };
    view! {
        <section class="relative max-w-4xl border-l border-accent-400/40 pl-5">
            <h2 class="text-xl font-medium tracking-tight">{headline}</h2>
            {move || detail().map(|d| view! { <p class="mt-2 text-sm font-light text-white/65">{d}</p> })}
            {move || {
                link_error()
                    .map(|e| {
                        view! {
                            <p class="mt-2 font-mono text-xs text-amber-200/80" data-selectable>
                                {e}
                            </p>
                        }
                    })
            }}
            <Show when=answered>
                <div class="mt-4 flex flex-wrap items-center gap-2">
                    <Pill on=field(|a| a.host == HostState::Ready) warn=field(|a| a.host != HostState::Ready)>
                        {move || aircraft.with(|a| a.as_ref().map(|a| format!("Host {}", host_label(a.host))))}
                    </Pill>
                    <Pill on=field(|a| a.paid)>
                        {move || if field(|a| a.paid).get() { "Paid features verified" } else { "Free features only" }}
                    </Pill>
                    <Pill on=field(|a| a.modded)>
                        {move || if field(|a| a.modded).get() { "Modded" } else { "Not modded" }}
                    </Pill>
                    <Show when=move || field(|a| a.pending_rebuild).get()>
                        <Pill on=Signal::from(false) warn=Signal::from(true)>
                            "Changes wait for the next build"
                        </Pill>
                    </Show>
                    <span class="ml-2 text-xs text-white/40">
                        {move || {
                            aircraft
                                .with(|a| {
                                    a.as_ref()
                                        .and_then(|a| a.last_reason)
                                        .map(|r| format!("Last news from the aircraft: {}.", reason_text(r)))
                                })
                        }}
                    </span>
                </div>
            </Show>
        </section>
    }
}

fn host_label(host: HostState) -> &'static str {
    match host {
        HostState::Ready => "ready",
        HostState::NotReady => "not ready",
        HostState::Locked => "locked",
        HostState::Guest => "guest",
    }
}

#[component]
fn Pill(
    on: Signal<bool>,
    #[prop(optional)] warn: Option<Signal<bool>>,
    children: Children,
) -> impl IntoView {
    let warn = move || warn.is_some_and(|w| w.get());
    view! {
        <span class=move || {
            cn!(
                "inline-flex items-center gap-1.5 rounded-full border px-2.5 py-1 text-xs",
                if warn() {
                    "border-amber-400/40 bg-amber-500/10 text-amber-200"
                } else if on.get() {
                    "border-accent-400/40 bg-accent-500/10 text-accent-200"
                } else {
                    "border-white/10 bg-white/5 text-white/45"
                }
            )
        }>
            <span class=move || {
                cn!(
                    "h-1.5 w-1.5 rounded-full",
                    if warn() { "bg-amber-400" } else if on.get() { "bg-accent-400" } else { "bg-white/25" }
                )
            }></span>
            {children()}
        </span>
    }
}

#[component]
fn NoMods() -> impl IntoView {
    view! {
        <div class="max-w-3xl border-l border-white/10 py-2 pl-5">
            <p class="text-base font-light text-white/70">"No mods found."</p>
            <p class="mt-2 text-sm font-light text-white/50">
                "A mod is a folder with a mod.toml at its root. Put it in your Community folder, or in the manager's mods folder (Open mods folder, above), then Rescan."
            </p>
        </div>
    }
}

#[component]
fn ModRow(
    index: usize,
    card: ModCard,
    order: Vec<String>,
    names: BTreeMap<String, String>,
    /// The aircraft is up and taking mods.
    live: bool,
    ctx: Ctx,
) -> impl IntoView {
    let folder_name = std::path::Path::new(&card.folder)
        .file_name()
        .map_or_else(|| card.folder.clone(), |n| n.to_string_lossy().into_owned());
    let title = card.info.as_ref().map_or(folder_name, |i| i.name.clone());
    let id = card.info.as_ref().map(|i| i.id.clone());
    let place = id
        .as_ref()
        .and_then(|id| order.iter().position(|o| o == id));
    let first = place == Some(0);
    let last = place.is_none_or(|p| p + 1 >= order.len());
    let usable = card.info.is_some();
    let status = if !usable {
        "Cannot be used"
    } else if card.enabled {
        "Enabled"
    } else if card.shadowed {
        "Another copy enabled"
    } else {
        "Disabled"
    };
    let source = match card.source {
        Source::Community => "Community folder",
        Source::Manager => "Manager's mods folder",
    };

    let key = card.key.clone();
    let toggle = Callback::new(move |on: bool| ctx.set_enabled(key.clone(), on));
    let mover = move |up: bool| {
        let (order, id) = (order.clone(), id.clone());
        Callback::new(move |()| {
            if let Some(id) = &id {
                ctx.set_order(moved(order.clone(), id, up));
            }
        })
    };
    let open_key = card.key.clone();

    let meta = card.info.as_ref().map(|i| {
        let mut parts = vec![format!("v{}", i.version)];
        if !i.authors.is_empty() {
            parts.push(format!("by {}", i.authors.join(", ")));
        }
        parts.push(if i.modules.is_empty() {
            "for every aircraft".to_owned()
        } else {
            format!(
                "for the {}",
                i.modules
                    .iter()
                    .map(|m| module_name(m))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        });
        parts.push(format!("{} params", i.params));
        if i.faults > 0 {
            parts.push(format!("{} faults (Paid)", i.faults));
        }
        (
            i.id.clone(),
            parts.join(" · "),
            i.description.clone(),
            i.homepage.clone(),
        )
    });

    view! {
        <article class="group relative border-t border-white/10 pt-6">
            <HoverRule />
            <div class="mb-3 flex items-center justify-between font-mono text-[11px]">
                <span class="text-accent-400/80">{format!("{index:02}")}</span>
                <span class=cn!(EYEBROW, if card.enabled { "text-accent-300" } else { "text-white/60" })>{status}</span>
            </div>
            <div class="flex flex-wrap items-start gap-6">
                <div class="min-w-0 flex-1">
                    <h2 class="text-2xl font-medium tracking-tight">{title}</h2>
                    {meta
                        .map(|(id, line, description, homepage)| {
                            view! {
                                <p class="mt-1 text-sm font-light text-white/45">
                                    <span class="font-mono text-white/55" data-selectable>{id}</span>
                                    " · "
                                    {line}
                                </p>
                                {(!description.is_empty())
                                    .then(|| {
                                        view! {
                                            <p class="mt-3 max-w-3xl text-sm leading-relaxed font-light text-white/65">
                                                {description}
                                            </p>
                                        }
                                    })}
                                {homepage
                                    .map(|h| {
                                        view! {
                                            <p class="mt-2 font-mono text-xs text-white/40" data-selectable>{h}</p>
                                        }
                                    })}
                            }
                        })}
                </div>
                <div class="flex shrink-0 items-center gap-1">
                    <IconButton
                        variant=Variant::Ghost
                        size=Size::Sm
                        label="Apply earlier"
                        icon=icons::CHEVRON_UP
                        disabled=Signal::derive(move || !usable || first)
                        on_click=mover(true)
                    />
                    <IconButton
                        variant=Variant::Ghost
                        size=Size::Sm
                        label="Apply later"
                        icon=icons::CHEVRON_DOWN
                        disabled=Signal::derive(move || !usable || last)
                        on_click=mover(false)
                    />
                    <Switch
                        class="ml-3"
                        checked=Signal::derive(move || card.enabled)
                        disabled=Signal::derive(move || !usable)
                        on_change=toggle
                        label="Enabled"
                    />
                </div>
            </div>
            <div class="mt-3 flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-white/40">
                <span>{source}</span>
                <span class="min-w-0 truncate font-mono" title=card.folder.clone() data-selectable>{card.folder.clone()}</span>
                <button
                    class="text-accent-300/80 hover:text-accent-200"
                    on:click=move |_| ctx.open(Some(open_key.clone()))
                >
                    "Open folder"
                </button>
            </div>
            {card
                .error
                .clone()
                .map(|e| {
                    view! {
                        <p class="mt-4 max-w-3xl border-l border-red-400/50 pl-4 text-sm font-light text-red-200/90" data-selectable>
                            {e}
                        </p>
                    }
                })}
            {(card.duplicate && card.enabled)
                .then(|| {
                    view! {
                        <Note tone="info">
                            "Another folder carries a mod with the same id. This copy is the one applied."
                        </Note>
                    }
                })}
            {card.shadowed
                .then(|| {
                    view! {
                        <Note tone="info">
                            "Another copy of this mod is enabled. Enabling this one switches to it."
                        </Note>
                    }
                })}
            {(card.targets_loaded == Some(false))
                .then(|| {
                    view! {
                        <Note tone="info">"Not for the aircraft that is loaded: nothing of it is sent."</Note>
                    }
                })}
            {card.issues.clone().filter(|i| !i.is_empty()).map(|issues| view! { <Issues issues=issues /> })}
            {card.enabled.then(|| view! { <AnswerView answer=card.answer.clone() names=names live=live /> })}
        </article>
    }
}

#[component]
fn Note(tone: &'static str, children: Children) -> impl IntoView {
    let border = match tone {
        "warn" => "border-amber-400/50 text-amber-100/85",
        "bad" => "border-red-400/50 text-red-100/85",
        "good" => "border-accent-400/50 text-white/75",
        _ => "border-white/15 text-white/60",
    };
    view! { <div class=cn!("mt-4 max-w-3xl border-l pl-4 text-sm font-light", border)>{children()}</div> }
}

#[component]
fn Issues(issues: Vec<Issue>) -> impl IntoView {
    let refusing = issues.iter().any(|i| i.kind.refuses());
    let (tone, lead) = if refusing {
        (
            "warn",
            "Checked against the loaded aircraft: it will likely refuse this mod as written. It is sent anyway; the aircraft has the last word.",
        )
    } else {
        ("info", "Checked against the loaded aircraft:")
    };
    view! {
        <Note tone=tone>
            <p class="mb-2">{lead}</p>
            <ul class="flex flex-col gap-1 text-xs" data-selectable>
                {issues
                    .into_iter()
                    .map(|i| {
                        view! {
                            <li>
                                <span class="font-mono text-white/80">{i.path}</span>
                                " "
                                {i.detail}
                            </li>
                        }
                    })
                    .collect_view()}
            </ul>
        </Note>
    }
}

fn problem_label(code: ProblemCode) -> &'static str {
    match code {
        ProblemCode::UnknownPath => "UNKNOWN_PATH",
        ProblemCode::OutOfRange => "OUT_OF_RANGE",
        ProblemCode::NotFinite => "NOT_FINITE",
        ProblemCode::WrongKind => "WRONG_KIND",
        ProblemCode::BadTable => "BAD_TABLE",
        ProblemCode::ReadOnly => "READ_ONLY",
        ProblemCode::Conflict => "CONFLICT",
        ProblemCode::Unentitled => "UNENTITLED",
        ProblemCode::ClassUnavailable => "CLASS_UNAVAILABLE",
        ProblemCode::Invalid => "INVALID",
    }
}

#[component]
fn AnswerView(
    answer: Option<Answer>,
    names: BTreeMap<String, String>,
    live: bool,
) -> impl IntoView {
    let Some(answer) = answer else {
        let text = if live {
            "Waiting to be sent to the aircraft."
        } else {
            "Applied when the aircraft is loaded and taking mods."
        };
        return view! { <Note tone="info">{text}</Note> }.into_any();
    };
    match answer {
        Answer::NotTargeted { module } => view! {
            <Note tone="info">{format!("Not for the {}: nothing was sent.", module_name(&module))}</Note>
        }
        .into_any(),
        Answer::Refused { code, detail } => view! {
            <Note tone="bad">
                <span class="font-mono">{code}</span>
                " The aircraft refused the command: "
                {detail}
            </Note>
        }
        .into_any(),
        Answer::Replied { reply } if !reply.accepted => {
            let problems = reply
                .rejected
                .into_iter()
                .map(|p| {
                    let holder = p.holder.map(|h| {
                        let name = names.get(&h).cloned().unwrap_or_else(|| h.clone());
                        format!(" (held by {name})")
                    });
                    view! {
                        <li>
                            <span class="font-mono text-red-200/90">{problem_label(p.code)}</span>
                            " "
                            <span class="font-mono text-white/80">{p.path}</span>
                            {(!p.detail.is_empty()).then(|| format!(": {}", p.detail))}
                            {holder}
                        </li>
                    }
                })
                .collect_view();
            view! {
                <Note tone="bad">
                    <p class="mb-2">
                        "Refused by the aircraft: nothing of this mod is applied (its previous state, if any, stands)."
                    </p>
                    <ul class="flex flex-col gap-1 text-xs" data-selectable>{problems}</ul>
                </Note>
            }
            .into_any()
        }
        Answer::Replied { reply } => {
            let withheld = (!reply.withheld.is_empty()).then(|| {
                view! {
                    <p class="mt-2 text-xs">
                        "Needs Paid, held until it is verified: "
                        <span class="font-mono" data-selectable>{reply.withheld.join(", ")}</span>
                    </p>
                }
            });
            let pending = (!reply.pending_rebuild.is_empty()).then(|| {
                view! {
                    <p class="mt-2 text-xs">
                        "Applies when the aircraft is next built — on the ground and stopped, or at the next flight: "
                        <span class="font-mono" data-selectable>{reply.pending_rebuild.join(", ")}</span>
                    </p>
                }
            });
            view! {
                <Note tone="good">
                    <p>
                        <Icon icon=icons::CIRCLE_CHECK class="mr-1.5 inline h-3.5 w-3.5 text-accent-400" />
                        {format!("Accepted by the aircraft (change {}).", reply.seq)}
                    </p>
                    {withheld}
                    {pending}
                </Note>
            }
            .into_any()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::moved;

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn moving_stays_inside_the_list() {
        assert_eq!(
            moved(ids(&["a", "b", "c"]), "b", true),
            ids(&["b", "a", "c"])
        );
        assert_eq!(
            moved(ids(&["a", "b", "c"]), "b", false),
            ids(&["a", "c", "b"])
        );
        assert_eq!(moved(ids(&["a", "b"]), "a", true), ids(&["a", "b"]));
        assert_eq!(moved(ids(&["a", "b"]), "b", false), ids(&["a", "b"]));
        assert_eq!(moved(ids(&["a"]), "x", false), ids(&["a"]));
    }
}
