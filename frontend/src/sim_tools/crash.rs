// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! The sim crash notice: a nav bar pill that appears when the sim crashed
//! while the MD-10 HUD's FLIR was in it, opening the report the manager
//! wrote (`infinity_flir_engine::crash`), ready to copy or save and send to
//! us.

use crate::ipc;
use infinity_sim_tools_ipc::flir::{CrashVerdict, FlirCrash, FlirCrashArgs};
use infinity_sim_tools_ipc::{
    FlirCrashDismiss, FlirCrashOpen, FlirCrashSave, FlirCrashText, FlirCrashesGet,
};
use infinity_ui::prelude::*;
use leptos::portal::Portal;
use leptos::task::spawn_local;

use super::poll;

/// Windows Error Reporting can take a minute to write its record, so new
/// reports arrive late: a slow poll is plenty.
const POLL_MS: u32 = 5_000;

fn verdict_label(v: CrashVerdict) -> &'static str {
    match v {
        CrashVerdict::Ours => "Caused by the FLIR",
        CrashVerdict::Likely => "Very probably the FLIR",
        CrashVerdict::Possible => "Possibly the FLIR",
    }
}

fn args(id: &str) -> FlirCrashArgs {
    FlirCrashArgs { id: id.to_owned() }
}

/// Nav bar: a pill while an undismissed crash report waits.
#[component]
pub fn FlirCrashNotice() -> impl IntoView {
    let crashes = RwSignal::new(Vec::<FlirCrash>::new());
    let open = RwSignal::new(None::<FlirCrash>);
    // A build with no FLIR (Linux) says so once, and is not asked again.
    let no_flir = StoredValue::new(false);
    poll(POLL_MS, move || async move {
        if no_flir.get_value() {
            return;
        }
        match ipc::invoke::<FlirCrashesGet>(&()).await {
            Ok(list) => crashes.set(list),
            Err(e) if e.code == infinity_ipc::IpcErrorCode::Unsupported => no_flir.set_value(true),
            Err(_) => {}
        }
    });
    let newest = move || crashes.with(|c| c.iter().find(|c| !c.dismissed).cloned());
    let pending = move || crashes.with(|c| c.iter().filter(|c| !c.dismissed).count());
    let dismissed = Callback::new(move |id: String| {
        crashes.update(|c| {
            if let Some(c) = c.iter_mut().find(|c| c.id == id) {
                c.dismissed = true;
            }
        });
    });

    view! {
        {move || {
            newest()
                .map(|c| {
                    let label = match pending() {
                        1 => "Sim crash report".to_owned(),
                        n => format!("{n} sim crash reports"),
                    };
                    view! {
                        <button
                            type="button"
                            title="The sim crashed while the HUD's FLIR was running. Click to see the report."
                            class="mr-3 flex items-center gap-2 rounded-full border border-amber-400/40 bg-amber-500/15 px-3 py-1 text-xs font-medium text-amber-200 transition-colors duration-150 hover:bg-amber-500/25"
                            on:click=move |_| open.set(Some(c.clone()))
                        >
                            <Icon icon=icons::TRIANGLE_ALERT class="h-3.5 w-3.5" />
                            {label}
                        </button>
                    }
                })
        }}
        // On <body>: the nav bar's backdrop blur would otherwise be the
        // containing block of the modal's `fixed` overlay and clip it.
        <Portal>
            <CrashDialog open=open on_dismissed=dismissed />
        </Portal>
    }
}

#[component]
fn CrashDialog(open: RwSignal<Option<FlirCrash>>, on_dismissed: Callback<String>) -> impl IntoView {
    let text = RwSignal::new(None::<String>);
    let note = RwSignal::new(None::<String>);
    let is_open = Signal::derive(move || open.with(Option::is_some));

    // Load the full report whenever a different one opens.
    Effect::new(move |prev: Option<Option<String>>| {
        let id = open.with(|c| c.as_ref().map(|c| c.id.clone()));
        if id != prev.flatten() {
            text.set(None);
            note.set(None);
            if let Some(id) = id.clone() {
                spawn_local(async move {
                    match ipc::invoke::<FlirCrashText>(&args(&id)).await {
                        Ok(t) => text.set(Some(t)),
                        Err(e) => note.set(Some(e.message)),
                    }
                });
            }
        }
        id
    });

    let id = move || open.with_untracked(|c| c.as_ref().map(|c| c.id.clone()));
    let close = Callback::new(move |()| open.set(None));
    let dismiss = Callback::new(move |()| {
        if let Some(id) = id() {
            spawn_local(async move {
                if ipc::invoke::<FlirCrashDismiss>(&args(&id)).await.is_ok() {
                    let _ = on_dismissed.try_run(id);
                }
            });
        }
        open.set(None);
    });
    let copy = Callback::new(move |()| {
        let Some(t) = text.get_untracked() else {
            return;
        };
        let promise = window().navigator().clipboard().write_text(&t);
        spawn_local(async move {
            let done = wasm_bindgen_futures::JsFuture::from(promise).await.is_ok();
            note.set(Some(
                if done {
                    "Copied. Paste it into your support ticket or Discord message."
                } else {
                    "Could not copy: use Save instead."
                }
                .into(),
            ));
        });
    });
    let save = Callback::new(move |()| {
        let Some(id) = id() else { return };
        spawn_local(async move {
            match ipc::invoke::<FlirCrashSave>(&args(&id)).await {
                Ok(Some(path)) => note.set(Some(format!("Saved to {path}"))),
                Ok(None) => {}
                Err(e) => note.set(Some(e.message)),
            }
        });
    });
    let reveal = Callback::new(move |()| {
        let Some(id) = id() else { return };
        spawn_local(async move {
            if let Err(e) = ipc::invoke::<FlirCrashOpen>(&args(&id)).await {
                note.set(Some(e.message));
            }
        });
    });

    let footer = ViewFn::from(move || {
        view! {
            <Button variant=Variant::Ghost size=Size::Md on_click=dismiss>
                "Dismiss"
            </Button>
            <Button variant=Variant::Ghost size=Size::Md icon=icons::FILE_TEXT on_click=reveal>
                "Open folder"
            </Button>
            <Button variant=Variant::Soft size=Size::Md icon=icons::DOWNLOAD on_click=save>
                "Save..."
            </Button>
            <Button
                variant=Variant::Solid
                size=Size::Md
                icon=icons::COPY
                disabled=Signal::derive(move || text.with(Option::is_none))
                on_click=copy
            >
                "Copy report"
            </Button>
        }
    });

    let row = |label: &'static str, value: Option<String>| {
        value.map(|v| {
            view! {
                <div class="flex justify-between gap-4 py-0.5 text-xs">
                    <span class="text-white/45">{label}</span>
                    <span data-selectable class="truncate text-right font-mono text-white/90">{v}</span>
                </div>
            }
        })
    };

    view! {
        <Modal
            open=is_open
            on_close=close
            title="The sim crashed"
            icon=icons::TRIANGLE_ALERT
            tone=Tone::Warning
            width="max-w-3xl"
            footer=footer
        >
            {move || {
                open.get()
                    .map(|c| {
                        let tone = if c.verdict == CrashVerdict::Possible { Tone::Info } else { Tone::Warning };
                        view! {
                            <div class="flex flex-col gap-4">
                                <Callout tone=tone title=verdict_label(c.verdict)>
                                    {c.headline.clone()}
                                </Callout>
                                <p class="text-sm font-light text-white/75">
                                    "Sorry about that. The manager saved what the FLIR camera was doing when the sim went down. Sending this report to us is the fastest way to get it fixed: copy it, or save it as a file, and attach it to a support ticket or our Discord."
                                </p>
                                <div class="rounded-sm border border-white/10 bg-white/[0.03] px-4 py-2">
                                    {row("since the HUD moved", c.since_hud_s.map(|s| format!("{s:.0} s")))}
                                    {row("last FLIR action", c.last_action.clone())}
                                    {row("faulting module", c.module.clone())}
                                    {row("exception", c.exception.clone())}
                                    {row("report", Some(c.folder.clone()))}
                                </div>
                                {move || note.get().map(|n| view! { <p class="text-xs text-accent-200">{n}</p> })}
                                <details class="text-xs">
                                    <summary class="cursor-pointer text-white/55 hover:text-white/80">"Show the full report"</summary>
                                    <pre
                                        data-selectable
                                        class="mt-2 max-h-80 overflow-auto rounded-sm border border-white/10 bg-black/40 p-3 font-mono text-[11px] leading-relaxed text-white/75"
                                    >
                                        {move || text.get().unwrap_or_else(|| "Loading...".into())}
                                    </pre>
                                </details>
                            </div>
                        }
                    })
            }}
        </Modal>
    }
}
