// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! Navigraph, SimBrief and the EFB tablet server.

use infinity_ipc::commands as cmd;
use infinity_ipc::dto::{EfbStatus, JobPhase, ProductRef};
use infinity_ipc::events::EfbChanged;
use infinity_ipc::navigraph::{LinkPoll, LinkStart, NavdataItem};
use infinity_ipc::{IpcError, IpcErrorCode};
use infinity_ui::prelude::*;

use super::{ErrorNote, Field, save_prefs};
use crate::editorial::EYEBROW;
use crate::ipc;
use crate::navdata::{NavdataProgress, cycle_text, offers_update, update_action, use_navdata};
use crate::state::use_app;

#[component]
pub(super) fn Navigraph() -> impl IntoView {
    let navdata = use_navdata();
    let error = RwSignal::new(None::<IpcError>);
    let status = LocalResource::new(|| ipc::invoke::<cmd::NavigraphStatus>(&()));
    let linking = RwSignal::new(None::<LinkStart>);
    // Bumped to abandon a sign-in still being polled.
    let attempt = RwSignal::new(0u32);

    let link = Action::new_local(move |(): &()| async move {
        let this = attempt.get_untracked() + 1;
        attempt.set(this);
        let start = match ipc::invoke::<cmd::NavigraphLinkStart>(&()).await {
            Ok(s) => s,
            Err(e) => return error.set(Some(e)),
        };
        error.set(None);
        let mut interval = start.interval.max(1);
        let tries = start.expires_in / interval + 1;
        linking.set(Some(start));
        for _ in 0..tries {
            ipc::sleep(interval * 1000).await;
            // Cancelled, or the page was left.
            if attempt.try_get_untracked() != Some(this) {
                return;
            }
            match ipc::invoke::<cmd::NavigraphLinkPoll>(&()).await {
                Ok(LinkPoll::Pending) => {}
                Ok(LinkPoll::SlowDown) => interval += 5,
                Ok(LinkPoll::Linked) => break,
                Ok(LinkPoll::Denied) => {
                    error.set(Some(IpcError::new(
                        IpcErrorCode::AuthForbidden,
                        "Navigraph sign-in was declined.",
                    )));
                    break;
                }
                Ok(LinkPoll::Expired) => {
                    error.set(Some(IpcError::new(
                        IpcErrorCode::AuthForbidden,
                        "The sign-in code expired. Link again to get a new one.",
                    )));
                    break;
                }
                Err(e) => {
                    error.set(Some(e));
                    break;
                }
            }
        }
        linking.set(None);
        status.refetch();
        navdata.refresh();
    });
    let cancel_link = move |()| {
        attempt.update(|a| *a += 1);
        linking.set(None);
    };
    let unlink = Action::new_local(move |(): &()| async move {
        error.set(ipc::invoke::<cmd::NavigraphUnlink>(&()).await.err());
        status.refetch();
        navdata.refresh();
    });

    let account = move || {
        let Some(Ok(s)) = status.get() else {
            return view! { <Skeleton class="h-[74px] w-full rounded-sm" /> }.into_any();
        };
        let linked = s.linked && !s.relink_required;
        let (tone, title, detail) = if let Some(e) = s.vault_error.clone() {
            (Tone::Danger, "Account unavailable", e)
        } else if s.relink_required {
            (
                Tone::Warning,
                "Sign in again",
                "Navigraph ended the session. Link again to keep charts and navdata current.".to_owned(),
            )
        } else if s.linked {
            (
                Tone::Accent,
                "Connected",
                "EFB charts and AIRAC navdata come from your Navigraph subscription.".to_owned(),
            )
        } else {
            (
                Tone::Neutral,
                "Not connected",
                "Link a Navigraph subscription for EFB charts and current AIRAC navdata.".to_owned(),
            )
        };
        view! {
            <div class="flex items-center justify-between gap-4 rounded-sm border border-white/10 bg-white/[0.03] px-5 py-4">
                <div class="flex min-w-0 items-center gap-4">
                    <StatusDot tone=tone pulse=linked />
                    <div class="min-w-0">
                        <p class="text-sm text-white/85">{title}</p>
                        <p class="text-xs font-light text-white/50">{detail}</p>
                    </div>
                </div>
                {move || {
                    if linking.get().is_some() {
                        return ().into_any();
                    }
                    if linked {
                        view! {
                            <Button variant=Variant::Ghost tone=Tone::Danger size=Size::Sm icon=icons::LOG_OUT loading=unlink.pending() on_click=Callback::new(move |()| {
                                unlink.dispatch(());
                            })>
                                "Unlink"
                            </Button>
                        }
                            .into_any()
                    } else {
                        view! {
                            <Button variant=Variant::Solid size=Size::Sm icon=icons::LINK_2 loading=link.pending() on_click=Callback::new(move |()| {
                                link.dispatch(());
                            })>
                                {if s.relink_required { "Link again" } else { "Link Navigraph" }}
                            </Button>
                        }
                            .into_any()
                    }
                }}
            </div>
        }
        .into_any()
    };

    view! {
        <div class="flex max-w-2xl flex-col gap-6">
            {account}
            {move || {
                linking
                    .get()
                    .map(|l| {
                        view! {
                            <div class="flex flex-col gap-4 rounded-sm border border-accent-400/25 bg-accent-500/[0.05] px-5 py-5">
                                <div class="flex items-center justify-between gap-4">
                                    <p class=EYEBROW>"Finish in your browser"</p>
                                    <Button variant=Variant::Ghost size=Size::Sm icon=icons::X on_click=Callback::new(cancel_link)>
                                        "Cancel"
                                    </Button>
                                </div>
                                <p class="text-sm font-light text-white/70">
                                    "A Navigraph page opened in your browser. Sign in and approve Infinity Manager. If it asks for a code, enter:"
                                </p>
                                <p data-selectable class="font-mono text-3xl tracking-[0.3em] text-accent-300">{l.user_code}</p>
                                <div class="flex items-center gap-3 text-xs font-light text-white/50">
                                    <Spinner size=Size::Xs />
                                    "Waiting for approval…"
                                </div>
                                <p data-selectable class="truncate font-mono text-[11px] text-white/35">{l.verification_uri_complete}</p>
                            </div>
                        }
                    })
            }}
            {move || error.get().map(|e| view! { <ErrorNote error=e /> })}
            <Show when=move || matches!(status.get(), Some(Ok(s)) if s.linked && !s.relink_required)>
                <Navdata />
            </Show>
        </div>
    }
}

/// Installed and latest AIRAC cycles per aircraft, with updates.
#[component]
fn Navdata() -> impl IntoView {
    let app = use_app();
    let navdata = use_navdata();
    let error = RwSignal::new(None::<IpcError>);
    // Starts every pending update; each runs as its own job.
    let update_all = Action::new_local(move |ids: &Vec<String>| {
        let ids = ids.clone();
        let channel = app.channel().get_untracked();
        async move {
            for product_id in ids {
                let at = ProductRef { product_id, channel };
                if let Err(e) = ipc::invoke::<cmd::NavdataUpdate>(&at).await {
                    error.set(Some(e));
                }
            }
        }
    });

    move || match navdata.report() {
        None => view! { <Skeleton class="h-24 w-full rounded-sm" /> }.into_any(),
        Some(Err(e)) => view! { <ErrorNote error=e /> }.into_any(),
        Some(Ok(r)) => {
            // An aircraft Navigraph publishes no package for has nothing to
            // update: leave it out, and the section with it when none is
            // left. A failed lookup still shows, with its error.
            let failed = r.fetch_error.is_some();
            let rows: Vec<_> = r
                .items
                .into_iter()
                .filter(|i| i.installed && (failed || i.latest.is_some()))
                .collect();
            if rows.is_empty() && !failed {
                return view! {
                    <p class="text-sm font-light text-white/50">
                        "Install an aircraft and start it once in the sim to manage its navdata here."
                    </p>
                }
                .into_any();
            }
            let pending: Vec<String> = rows
                .iter()
                .filter(|i| offers_update(i))
                .map(|i| i.product_id.clone())
                .collect();
            let summary = match pending.len() {
                0 => "Every aircraft is on the latest cycle.".to_owned(),
                1 => "1 aircraft has a newer cycle available.".to_owned(),
                n => format!("{n} aircraft have a newer cycle available."),
            };
            view! {
                <div class="flex flex-col gap-3">
                    <div class="flex items-end justify-between gap-4">
                        <div>
                            <p class=cn!("mb-1", EYEBROW)>"Navdata"</p>
                            <p class="text-sm font-light text-white/55">{summary}</p>
                        </div>
                        <div class="flex items-center gap-2">
                            <Button variant=Variant::Ghost size=Size::Sm icon=icons::REFRESH_CW on_click=Callback::new(move |()| navdata.refresh())>
                                "Check again"
                            </Button>
                            {(pending.len() > 1)
                                .then(|| {
                                    let ids = pending.clone();
                                    view! {
                                        <Button variant=Variant::Solid size=Size::Sm icon=icons::DOWNLOAD loading=update_all.pending() on_click=Callback::new(move |()| {
                                            update_all.dispatch(ids.clone());
                                        })>
                                            "Update all"
                                        </Button>
                                    }
                                })}
                        </div>
                    </div>
                    {r.fetch_error.map(|e| view! { <p class="text-sm text-red-300/80">{e}</p> })}
                    {move || error.get().map(|e| view! { <ErrorNote error=e /> })}
                    <div class="flex flex-col gap-2">
                        {rows
                            .into_iter()
                            .map(|item| view! { <NavdataRow item=item /> })
                            .collect_view()}
                    </div>
                </div>
            }
            .into_any()
        }
    }
}

#[component]
fn NavdataRow(item: NavdataItem) -> impl IntoView {
    let app = use_app();
    let job = app.job(item.job_id.clone());
    let error = RwSignal::new(None::<IpcError>);
    let update = update_action(app, StoredValue::new(item.product_id.clone()), error);
    let can_update = offers_update(&item);
    let (tone, badge) = match (&item.current, can_update) {
        (None, _) => (Tone::Warning, "Not installed"),
        (Some(_), true) => (Tone::Warning, "Update available"),
        (Some(_), false) if item.latest.is_some() => (Tone::Accent, "Up to date"),
        (Some(_), false) => (Tone::Neutral, "Installed"),
    };
    let installed = item.current.as_ref().map_or_else(
        || "No navdata installed".to_owned(),
        |c| format!("Installed {}", cycle_text(&c.cycle, Some(&c.validity_period))),
    );
    let latest = item
        .latest
        .as_ref()
        .filter(|_| can_update)
        .map(|l| format!("Latest {}", cycle_text(&l.cycle, l.validity_period.as_deref())));

    view! {
        <div class="flex flex-col gap-3 rounded-sm border border-white/10 bg-white/[0.02] px-5 py-4">
            <div class="flex items-center justify-between gap-4">
                <div class="min-w-0">
                    <div class="flex items-center gap-3">
                        <p class="text-sm text-white/85">{item.product_name.clone()}</p>
                        <Badge tone=tone size=Size::Xs>{badge}</Badge>
                    </div>
                    <p class="mt-1 font-mono text-[11px] text-white/45">{installed}</p>
                    {latest.map(|l| view! { <p class="font-mono text-[11px] text-amber-300/80">{l}</p> })}
                    {item.note.clone().map(|n| view! { <p class="mt-1 text-xs font-light text-white/45">{n}</p> })}
                </div>
                {move || match job.get() {
                    Some(j) if j.is_active() => view! { <div class="w-48"><NavdataProgress job=j /></div> }.into_any(),
                    _ => view! {
                        <Button
                            variant=if can_update { Variant::Solid } else { Variant::Ghost }
                            size=Size::Sm
                            icon=if can_update { icons::DOWNLOAD } else { icons::REFRESH_CW }
                            loading=update.pending()
                            on_click=Callback::new(move |()| {
                                update.dispatch(());
                            })
                        >
                            {if can_update { "Update" } else { "Reinstall" }}
                        </Button>
                    }
                    .into_any(),
                }}
            </div>
            {move || match job.get().map(|j| j.phase) {
                Some(JobPhase::Failed { error }) => Some(view! { <ErrorNote error=error /> }),
                _ => None,
            }}
            {move || error.get().map(|e| view! { <ErrorNote error=e /> })}
        </div>
    }
}

#[component]
pub(super) fn SimBrief() -> impl IntoView {
    let app = use_app();
    let draft = RwSignal::new(String::new());
    Effect::new(move |_| {
        draft.set(
            app.prefs
                .with(|p| p.simbrief_pilot_id.clone().unwrap_or_default()),
        )
    });
    let error = RwSignal::new(None::<IpcError>);
    let result = RwSignal::new(None::<String>);
    let save = Action::new_local(move |(): &()| async move {
        let id = Some(draft.get_untracked().trim().to_owned()).filter(|s| !s.is_empty());
        error.set(ipc::invoke::<cmd::SimBriefSetPilotId>(&id).await.err());
    });
    let fetch = Action::new_local(move |(): &()| async move {
        match ipc::invoke::<cmd::SimBriefFetchPlan>(&()).await {
            Ok(plan) => {
                error.set(None);
                result.set(Some(format!(
                    "{} → {} · {} waypoints",
                    plan.origin,
                    plan.destination,
                    plan.waypoints.len()
                )));
            }
            Err(e) => error.set(Some(e)),
        }
    });

    view! {
        <div class="flex max-w-2xl flex-col gap-3">
            <span class="text-sm font-light text-white/55">
                "Your SimBrief pilot ID (Account → Settings on simbrief.com). Aircraft and the EFB import your latest flight plan with it."
            </span>
            <div class="flex gap-2">
                <div class="min-w-0 flex-1">
                    <TextInput value=draft on_input=Callback::new(move |v| draft.set(v)) placeholder="123456" icon=icons::PLANE />
                </div>
                <Button variant=Variant::Soft loading=save.pending() on_click=Callback::new(move |()| {
                    save.dispatch(());
                })>
                    "Save"
                </Button>
                <Button variant=Variant::Glass loading=fetch.pending() on_click=Callback::new(move |()| {
                    fetch.dispatch(());
                })>
                    "Fetch latest"
                </Button>
            </div>
            {move || result.get().map(|r| view! { <p class="text-sm text-accent-300">{r}</p> })}
            {move || error.get().map(|e| view! { <ErrorNote error=e /> })}
        </div>
    }
}

#[component]
pub(super) fn Efb() -> impl IntoView {
    let app = use_app();
    let status = RwSignal::new(None::<EfbStatus>);
    let refresh = move || {
        leptos::task::spawn_local(async move {
            if let Ok(s) = ipc::invoke::<cmd::EfbStatusGet>(&()).await {
                status.set(Some(s));
            }
        });
    };
    refresh();
    ipc::listen::<EfbChanged>(move |s| status.set(Some(s)));
    let urls = LocalResource::new(move || {
        status.track();
        ipc::invoke::<cmd::EfbLanUrls>(&())
    });
    let error = RwSignal::new(None::<IpcError>);
    let device = RwSignal::new(String::new());
    let code = RwSignal::new(None::<String>);
    let pair = Action::new_local(move |(): &()| async move {
        match ipc::invoke::<cmd::EfbPairingCode>(&device.get_untracked()).await {
            Ok(c) => {
                error.set(None);
                code.set(Some(c));
            }
            Err(e) => error.set(Some(e)),
        }
    });
    let confirm_forget = RwSignal::new(false);
    let sharing = Signal::derive(move || app.prefs.with(|p| p.efb_lan_share));

    view! {
        <div class="flex max-w-2xl flex-col gap-6">
            <div class="flex items-center justify-between gap-4">
                <div>
                    <p class="text-lg font-light">"Share with tablets"</p>
                    <p class="text-sm font-light text-white/55">
                        "Serve the EFB on your network so a tablet or phone can mirror it. Off keeps it to the sim."
                    </p>
                </div>
                <Switch
                    checked=sharing
                    on_change=Callback::new(move |on: bool| save_prefs(app, error, |p| p.efb_lan_share = on))
                />
            </div>
            {move || {
                let s = status.get()?;
                let state = match (&s.bind_addr, s.running) {
                    (Some(addr), true) => format!("Running on {addr}"),
                    _ => "Stopped".to_owned(),
                };
                Some(view! { <dl><Field label="Server" value=state /></dl> })
            }}
            <Show when=move || sharing.get()>
                <div class="flex flex-col gap-2">
                    <p class=EYEBROW>"Open on the tablet"</p>
                    {move || {
                        urls.get()
                            .and_then(Result::ok)
                            .map(|u| {
                                u.into_iter()
                                    .map(|u| view! { <p data-selectable class="font-mono text-sm text-accent-300">{u}</p> })
                                    .collect_view()
                            })
                    }}
                </div>
                <div class="flex flex-col gap-2">
                    <p class=EYEBROW>"Pair a tablet"</p>
                    <div class="flex gap-2">
                        <div class="min-w-0 flex-1">
                            <TextInput value=device on_input=Callback::new(move |v| device.set(v)) placeholder="Tablet name" icon=icons::MONITOR />
                        </div>
                        <Button variant=Variant::Soft loading=pair.pending() on_click=Callback::new(move |()| {
                            pair.dispatch(());
                        })>
                            "Get code"
                        </Button>
                    </div>
                    {move || {
                        code.get()
                            .map(|c| {
                                view! {
                                    <p class="text-sm font-light text-white/70">
                                        "Enter "
                                        <span data-selectable class="font-mono text-lg text-accent-300">{c}</span>
                                        " on the tablet within 10 minutes."
                                    </p>
                                }
                            })
                    }}
                </div>
            </Show>
            {move || {
                let clients = status.get()?.clients;
                (!clients.is_empty())
                    .then(|| {
                        view! {
                            <div>
                                <p class=cn!("mb-2", EYEBROW)>"Connected"</p>
                                {clients
                                    .into_iter()
                                    .map(|c| {
                                        let id = c.client_id;
                                        view! {
                                            <div class="flex items-center justify-between border-t border-white/10 py-2">
                                                <span class="text-sm text-white/80">
                                                    {format!("{} · {}", c.device, if c.loopback { "in sim" } else { c.addr.as_str() })}
                                                </span>
                                                <Button variant=Variant::Ghost size=Size::Sm icon=icons::X on_click=Callback::new(move |()| {
                                                    leptos::task::spawn_local(async move {
                                                        let _ = ipc::invoke::<cmd::EfbDisconnect>(&id).await;
                                                    });
                                                })>
                                                    "Disconnect"
                                                </Button>
                                            </div>
                                        }
                                    })
                                    .collect_view()}
                            </div>
                        }
                    })
            }}
            <div class="flex gap-2">
                <Button variant=Variant::Glass icon=icons::FILE_TEXT on_click=Callback::new(move |()| {
                    leptos::task::spawn_local(async move {
                        error.set(ipc::invoke::<cmd::EfbOpenDocsFolder>(&()).await.err());
                    });
                })>
                    "My documents folder"
                </Button>
                <Button variant=Variant::Ghost tone=Tone::Danger icon=icons::TRASH_2 on_click=Callback::new(move |()| confirm_forget.set(true))>
                    "Unpair all tablets"
                </Button>
            </div>
            {move || error.get().map(|e| view! { <ErrorNote error=e /> })}
            <ConfirmDialog
                open=confirm_forget
                on_close=Callback::new(move |()| confirm_forget.set(false))
                on_confirm=Callback::new(move |()| {
                    confirm_forget.set(false);
                    leptos::task::spawn_local(async move {
                        error.set(ipc::invoke::<cmd::EfbForgetDevices>(&()).await.err());
                        refresh();
                    });
                })
                title="Unpair all tablets?"
                message="Every paired tablet must pair again with a new code."
                confirm_label="Unpair all"
            />
        </div>
    }
}
