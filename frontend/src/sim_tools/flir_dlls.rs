// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! Where the FLIR takes the two infinity-viewports DLLs from: what ships
//! with the manager, a build folder, or each file picked by hand. Every
//! path comes from a native picker, so nothing is typed.

use infinity_sim_tools_ipc::flir::{
    DllPick, DllProbe, DllSource, FlirDiag, FlirDllPickArgs, FlirDlls, FlirSettings,
};
use infinity_sim_tools_ipc::{FlirDllPick, FlirDllsCheck};
use infinity_ui::prelude::*;
use leptos::task::spawn_local;

use super::flir::Editor;
use crate::ipc;

/// Re-checks the files this often, so a rebuild shows up without a click.
const CHECK_POLL_MS: u32 = 4000;

fn source_key(s: DllSource) -> &'static str {
    match s {
        DllSource::Bundled => "bundled",
        DllSource::BuildDir => "build_dir",
        DllSource::Manual => "manual",
    }
}

fn source_from_key(k: &str) -> DllSource {
    match k {
        "build_dir" => DllSource::BuildDir,
        "manual" => DllSource::Manual,
        _ => DllSource::Bundled,
    }
}

#[component]
pub(super) fn DllSourcePicker(editor: Editor, diag: RwSignal<Option<FlirDiag>>) -> impl IntoView {
    let dlls = RwSignal::new(None::<FlirDlls>);
    let source = Signal::derive(move || editor.read(|s| s.dll_source));

    // The settings that decide the files, so slider drags do not re-check.
    let choice = Memo::new(move |_| {
        editor.read(|s| {
            (
                s.dll_source,
                s.dll_dir.clone(),
                s.bridge_dll.clone(),
                s.core_dll.clone(),
            )
        })
    });
    let refresh = move || async move {
        let Some(settings) = editor.settings.try_get_untracked().flatten() else {
            return;
        };
        match ipc::invoke::<FlirDllsCheck>(&settings).await {
            Ok(d) => dlls.set(Some(d)),
            Err(e) => editor.error.set(Some(e)),
        }
    };
    // The poll checks at once; this re-checks on every later change.
    Effect::new(move |prev: Option<()>| {
        choice.track();
        if prev.is_some() {
            spawn_local(refresh());
        }
    });
    super::poll(CHECK_POLL_MS, refresh);

    let pick = move |what: DllPick, start: Option<String>, apply: fn(&mut FlirSettings, String)| {
        spawn_local(async move {
            let args = FlirDllPickArgs { pick: what, start };
            match ipc::invoke::<FlirDllPick>(&args).await {
                Ok(Some(path)) => editor.edit(|s| apply(s, path)),
                Ok(None) => {}
                Err(e) => editor.error.set(Some(e)),
            }
        });
    };

    let tabs = Signal::stored(vec![
        TabItem::new(source_key(DllSource::Bundled), "Bundled").with_icon(icons::PACKAGE),
        TabItem::new(source_key(DllSource::BuildDir), "Build folder").with_icon(icons::CODE),
        TabItem::new(source_key(DllSource::Manual), "Pick each DLL").with_icon(icons::FILE_TEXT),
    ]);

    let hint = move || match source.get() {
        DllSource::Bundled => {
            "The DLLs installed with the manager. A dev build looks in a sibling infinity-viewports checkout's target/release first."
        }
        DllSource::BuildDir => {
            "A folder holding both DLLs. An infinity-viewports checkout or its target folder works too: its release build is used."
        }
        DllSource::Manual => "Each DLL from its own file.",
    };

    let probe = move |get: fn(&FlirDlls) -> DllProbe| {
        Signal::derive(move || dlls.with(|d| d.as_ref().map(get)))
    };
    let loaded = move |get: fn(&FlirDiag) -> Option<String>| {
        Signal::derive(move || diag.with(|d| d.as_ref().filter(|d| d.injected).and_then(get)))
    };

    view! {
        <div class="flex flex-col gap-2">
            <span class="text-xs text-white/70">"Viewports DLLs"</span>
            <Tabs
                value=Signal::derive(move || source_key(source.get()).to_owned())
                on_change=Callback::new(move |k: String| {
                    let next = source_from_key(&k);
                    if next != source.get_untracked() {
                        editor.edit(|s| s.dll_source = next);
                    }
                })
                items=tabs
                full_width=true
            />
            <p class="text-[11px] leading-relaxed text-white/40">{hint}</p>
            {move || match source.get() {
                DllSource::Bundled => ().into_any(),
                DllSource::BuildDir => {
                    view! {
                        <PickRow
                            label="Folder"
                            value=Signal::derive(move || editor.read(|s| s.dll_dir.clone()))
                            empty="No folder picked"
                            on_pick=Callback::new(move |start| {
                                pick(DllPick::BuildDir, start, |s, p| s.dll_dir = Some(p))
                            })
                        />
                    }
                        .into_any()
                }
                DllSource::Manual => {
                    view! {
                        <PickRow
                            label="Bridge"
                            value=Signal::derive(move || editor.read(|s| s.bridge_dll.clone()))
                            empty="infinity_viewports_bridge.dll"
                            on_pick=Callback::new(move |start| {
                                pick(DllPick::Bridge, start, |s, p| s.bridge_dll = Some(p))
                            })
                        />
                        <PickRow
                            label="Core"
                            value=Signal::derive(move || editor.read(|s| s.core_dll.clone()))
                            empty="infinity_viewports_core.dll"
                            on_pick=Callback::new(move |start| {
                                pick(DllPick::Core, start, |s, p| s.core_dll = Some(p))
                            })
                        />
                    }
                        .into_any()
                }
            }}
            <div class="mt-1 flex flex-col gap-1.5 rounded-sm bg-black/20 p-2.5">
                <ProbeRow label="Bridge" probe=probe(|d| d.bridge.clone()) loaded=loaded(|d| d.bridge_dll.clone()) />
                <ProbeRow label="Core" probe=probe(|d| d.core.clone()) loaded=loaded(|d| d.core_dll.clone()) />
            </div>
            <p class="text-[11px] leading-relaxed text-white/35">
                "Build the DLLs with the sim closed: a loaded DLL is locked until it is unloaded. A change applies the next time the FLIR loads into the sim."
            </p>
        </div>
    }
}

/// A picked path (read only) and the button that picks it.
#[component]
fn PickRow(
    label: &'static str,
    value: Signal<Option<String>>,
    empty: &'static str,
    on_pick: Callback<Option<String>>,
) -> impl IntoView {
    let shown = move || value.get().unwrap_or_else(|| empty.to_owned());
    view! {
        <div class="flex items-center gap-2">
            <span class="w-12 shrink-0 text-xs text-white/55">{label}</span>
            <button
                type="button"
                class=move || {
                    format!(
                        "min-w-0 flex-1 truncate rounded-sm border border-white/10 bg-black/30 px-2.5 py-1.5 text-left font-mono text-[11px] hover:border-white/25 {}",
                        if value.with(Option::is_some) { "text-white/80" } else { "text-white/35 italic" },
                    )
                }
                title=move || value.get().unwrap_or_default()
                on:click=move |_| on_pick.run(value.get_untracked())
            >
                {shown}
            </button>
            <Button
                variant=Variant::Ghost
                size=Size::Sm
                icon=icons::SEARCH
                on_click=Callback::new(move |()| on_pick.run(value.get_untracked()))
            >
                "Browse"
            </Button>
        </div>
    }
}

/// One DLL as the current choice resolves it, and whether the sim has a
/// different one loaded.
#[component]
fn ProbeRow(
    label: &'static str,
    probe: Signal<Option<DllProbe>>,
    loaded: Signal<Option<String>>,
) -> impl IntoView {
    let status = move || {
        let Some(p) = probe.get() else {
            return view! { <span class="text-white/35">"checking..."</span> }.into_any();
        };
        match (p.path, p.error) {
            (Some(path), _) => {
                let meta = [p.modified_unix.map(ago), p.bytes.map(size)]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" · ");
                let stale = loaded.get().filter(|l| !same_path(l, &path));
                view! {
                    <span class="flex min-w-0 flex-col">
                        <span class="flex min-w-0 items-center gap-1.5">
                            <Icon icon=icons::CIRCLE_CHECK class="h-3.5 w-3.5 shrink-0 text-emerald-400" />
                            <span class="truncate font-mono text-white/70" title=path.clone()>{path.clone()}</span>
                        </span>
                        <span class="pl-5 text-white/35">{meta}</span>
                        {stale.map(|l| view! {
                            <span class="pl-5 text-amber-300/80" title=l.clone()>
                                "The sim has a different copy loaded: unload from sim to switch."
                            </span>
                        })}
                    </span>
                }
                    .into_any()
            }
            (None, error) => view! {
                <span class="flex min-w-0 items-center gap-1.5">
                    <Icon icon=icons::CIRCLE_X class="h-3.5 w-3.5 shrink-0 text-red-400" />
                    <span class="text-red-300/90">{error.unwrap_or_else(|| "not found".to_owned())}</span>
                </span>
            }
                .into_any(),
        }
    };
    view! {
        <div class="flex items-start gap-2 text-[11px]">
            <span class="w-12 shrink-0 text-white/55">{label}</span>
            {status}
        </div>
    }
}

fn same_path(a: &str, b: &str) -> bool {
    a.replace('/', "\\")
        .eq_ignore_ascii_case(&b.replace('/', "\\"))
}

/// "built 3 min ago", from unix seconds.
fn ago(unix: f64) -> String {
    let secs = (js_sys::Date::now() / 1000.0 - unix).max(0.0) as u64;
    let span = match secs {
        0..60 => "just now".to_owned(),
        60..3600 => format!("{} min ago", secs / 60),
        3600..86_400 => format!("{} h ago", secs / 3600),
        _ => format!("{} days ago", secs / 86_400),
    };
    format!("built {span}")
}

fn size(bytes: u64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let mb = bytes as f64 / (1024.0 * 1024.0);
    if mb >= 1.0 {
        format!("{mb:.1} MB")
    } else {
        format!("{} KB", bytes / 1024)
    }
}
