// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! Navdata (AIRAC) status, shared by the library cards and Settings.
//!
//! One report for the whole window: it is fetched when the channel, the
//! Navigraph capability or the installed packages change, and again when a
//! navdata install finishes.

use infinity_ipc::IpcError;
use infinity_ipc::commands as cmd;
use infinity_ipc::dto::{Job, JobPhase, ProductRef, Progress};
use infinity_ipc::navigraph::{NavdataItem, NavdataReport};
use infinity_ui::prelude::*;

use crate::editorial::{EYEBROW, ErrorNote};
use crate::ipc;
use crate::state::{AppState, use_app};

/// `None` while loading or when this build has no Navigraph.
type Report = Option<Result<NavdataReport, IpcError>>;

#[derive(Clone, Copy)]
pub(crate) struct Navdata {
    report: LocalResource<Report>,
}

pub(crate) fn provide() {
    let app = use_app();
    let channel = app.channel();
    let report = LocalResource::new(move || {
        let channel = channel.get();
        let supported = app.capabilities.with(|c| c.navigraph);
        // A new install can bring a work folder with it.
        app.installed.track();
        async move {
            if supported {
                Some(ipc::invoke::<cmd::NavdataStatus>(&channel).await)
            } else {
                None
            }
        }
    });
    // A finished install drops out of the job list: look again.
    let running = Memo::new(move |_| {
        app.jobs.with(|j| {
            j.values()
                .filter(|job| job.product_id.starts_with("navdata-") && job.is_active())
                .count()
        })
    });
    Effect::new(move |previous: Option<usize>| {
        let now = running.get();
        if previous.is_some_and(|p| p > now) {
            report.refetch();
        }
        now
    });
    provide_context(Navdata { report });
}

pub(crate) fn use_navdata() -> Navdata {
    expect_context()
}

impl Navdata {
    pub(crate) fn report(self) -> Option<Result<NavdataReport, IpcError>> {
        self.report.get().flatten()
    }

    pub(crate) fn refresh(self) {
        self.report.refetch();
    }

    /// The product's row, if it takes navdata and its work folder exists.
    pub(crate) fn item(self, product_id: StoredValue<String>) -> Signal<Option<NavdataItem>> {
        Signal::derive(move || {
            let Some(Ok(r)) = self.report() else {
                return None;
            };
            product_id.with_value(|id| {
                r.items
                    .into_iter()
                    .find(|i| i.installed && i.product_id == *id)
            })
        })
    }

    /// A Navigraph account is linked.
    pub(crate) fn linked(self) -> Signal<bool> {
        Signal::derive(move || matches!(self.report(), Some(Ok(r)) if r.linked))
    }
}

/// An update is worth offering: Navigraph has a package newer than the
/// installed cycle, or the aircraft has none yet.
pub(crate) fn offers_update(item: &NavdataItem) -> bool {
    item.update_available && item.latest.is_some()
}

/// Starts the install; progress arrives through the job list.
pub(crate) fn update_action(
    app: AppState,
    product_id: StoredValue<String>,
    error: RwSignal<Option<IpcError>>,
) -> Action<(), ()> {
    Action::new_local(move |(): &()| {
        let at = ProductRef {
            product_id: product_id.get_value(),
            channel: app.channel().get_untracked(),
        };
        async move { error.set(ipc::invoke::<cmd::NavdataUpdate>(&at).await.err()) }
    })
}

fn phase_label(phase: &JobPhase) -> &'static str {
    match phase {
        JobPhase::Queued => "Waiting",
        JobPhase::Downloading => "Downloading",
        JobPhase::Verifying => "Verifying",
        JobPhase::Extracting => "Unpacking",
        _ => "Installing",
    }
}

/// A running navdata install: what it is doing and how far along.
#[component]
pub(crate) fn NavdataProgress(job: Job) -> impl IntoView {
    let fraction = job.progress.and_then(Progress::fraction);
    view! {
        <div class="flex min-w-0 flex-1 flex-col gap-1.5">
            <div class="flex items-baseline justify-between gap-3 font-mono text-[11px]">
                <span class=cn!(EYEBROW, "text-white/70")>
                    {format!("{} · AIRAC {}", phase_label(&job.phase), job.version)}
                </span>
                {fraction.map(|f| view! { <span class="text-accent-300">{format!("{:.0}%", f * 100.0)}</span> })}
            </div>
            <Progress value=Signal::from(fraction.unwrap_or(0.0)) />
        </div>
    }
}

/// "AIRAC 2612" with its validity, for a line of small print.
pub(crate) fn cycle_text(cycle: &str, validity: Option<&str>) -> String {
    match validity.filter(|v| !v.is_empty()) {
        Some(v) => format!("AIRAC {cycle} ({v})"),
        None => format!("AIRAC {cycle}"),
    }
}

/// The library card's prompt: shown while the aircraft's navdata is out of
/// date, installing, or failed to install. Nothing otherwise.
#[component]
pub(crate) fn NavdataNotice(#[prop(into)] product_id: String) -> impl IntoView {
    let app = use_app();
    let navdata = use_navdata();
    let job = app.job(format!("navdata-{product_id}"));
    let id = StoredValue::new(product_id);
    let item = navdata.item(id);
    let linked = navdata.linked();
    let error = RwSignal::new(None::<IpcError>);
    let update = update_action(app, id, error);

    let shell = |tone: &'static str, body: AnyView| {
        view! {
            <div class=cn!(
                "mt-5 flex max-w-xl items-center gap-4 rounded-sm border px-4 py-3",
                tone,
            )>{body}</div>
        }
    };
    let glyph = |class: &'static str| {
        view! {
            <span class=cn!("flex h-9 w-9 shrink-0 items-center justify-center rounded-full border", class)>
                <Icon icon=icons::MAP class="h-4 w-4" />
            </span>
        }
    };
    let button = move |label: &'static str| {
        view! {
            <Button
                variant=Variant::Solid
                size=Size::Sm
                icon=icons::DOWNLOAD
                loading=update.pending()
                on_click=Callback::new(move |()| {
                    update.dispatch(());
                })
            >
                {label}
            </Button>
        }
    };

    let body = move || {
        if let Some(j) = job.get() {
            if j.is_active() {
                return Some(shell(
                    "border-accent-400/25 bg-accent-500/[0.06]",
                    view! {
                        {glyph("border-accent-400/30 text-accent-300")}
                        <NavdataProgress job=j />
                    }
                    .into_any(),
                ));
            }
            if let JobPhase::Failed { error } = j.phase {
                return Some(shell(
                    "flex-wrap border-red-400/30 bg-red-500/[0.06]",
                    view! {
                        {glyph("border-red-400/30 text-red-300")}
                        <div class="min-w-0 flex-1">
                            <p class="text-sm text-white/85">"Navdata update failed"</p>
                            <p data-selectable class="text-xs font-light text-white/55">{error.message}</p>
                        </div>
                        {button("Try again")}
                    }
                    .into_any(),
                ));
            }
        }
        let item = item.get().filter(|i| linked.get() && offers_update(i))?;
        let latest = item.latest.as_ref()?;
        let (title, detail) = match &item.current {
            Some(cur) => (
                "Navdata update available",
                format!("AIRAC {} installed · {} available", cur.cycle, latest.cycle),
            ),
            None => (
                "No navdata installed",
                format!(
                    "{} is ready to install",
                    cycle_text(&latest.cycle, latest.validity_period.as_deref())
                ),
            ),
        };
        let label = if item.current.is_some() {
            "Update navdata"
        } else {
            "Install navdata"
        };
        Some(shell(
            "border-amber-400/25 bg-amber-500/[0.06]",
            view! {
                {glyph("border-amber-400/30 text-amber-300")}
                <div class="min-w-0 flex-1">
                    <p class="text-sm text-white/85">{title}</p>
                    <p class="truncate font-mono text-[11px] text-white/50">{detail}</p>
                </div>
                {button(label)}
            }
            .into_any(),
        ))
    };

    view! {
        {body}
        {move || error.get().map(|e| view! { <div class="mt-3 max-w-xl"><ErrorNote error=e /></div> })}
    }
}

/// " · AIRAC 2612" for the card's small print, once navdata is current.
pub(crate) fn installed_cycle(
    navdata: Navdata,
    product_id: StoredValue<String>,
) -> Signal<Option<String>> {
    let item = navdata.item(product_id);
    Signal::derive(move || {
        let item = item.get()?;
        if offers_update(&item) {
            return None;
        }
        item.current.map(|c| format!(" · AIRAC {}", c.cycle))
    })
}
