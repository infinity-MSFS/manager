// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! The DC-10 cabin projector: a page opened from the aircraft's library
//! row (what plays, how it is doing) and a Settings section (volume and
//! how the picture is sent).
//!
//! The sim turns the projector on, plays and pauses it and sets its volume
//! through three local variables; the manager plays the sound on this PC
//! and streams the picture to the cabin screen.

use crate::editorial::{EYEBROW, ErrorNote};
use crate::ipc;
use infinity_ipc::IpcError;
use infinity_sim_tools_ipc::projector::{
    PlayState, Playlist, ProjectorPreview, ProjectorPreviewArgs, ProjectorSettings,
    ProjectorSettingsSetArgs, ProjectorStatus,
};
use infinity_sim_tools_ipc::{
    ProjectorPlaylistAdd, ProjectorPlaylistGet, ProjectorPlaylistSet, ProjectorPreviewGet,
    ProjectorSeek, ProjectorSelect, ProjectorSettingsDefault, ProjectorSettingsGet,
    ProjectorSettingsSet, ProjectorStatusGet,
};
use infinity_ui::prelude::*;
use leptos::task::spawn_local;

use super::flir::{Pill, Readout, SliderRow};
use super::{Section, poll};

const STATUS_POLL_MS: u32 = 250;
const PREVIEW_POLL_MS: u32 = 200;
const APPLY_DEBOUNCE_MS: u32 = 250;

/// The sim's variables, as the gauge reads them (`projector_stream`).
const LVARS: [(&str, &str); 3] = [
    ("L:AD_PROJECTOR_POWER", "0 off, 1 on"),
    ("L:AD_PROJECTOR_PLAY", "0 pause, 1 play"),
    ("L:AD_PROJECTOR_VOLUME", "0–100"),
];

/// The page, at `/x/projector`.
#[component]
pub fn Projector() -> impl IntoView {
    let status = RwSignal::new(None::<ProjectorStatus>);
    let playlist = RwSignal::new(None::<Playlist>);
    let error = RwSignal::new(None::<IpcError>);

    poll(STATUS_POLL_MS, move || async move {
        match ipc::invoke::<ProjectorStatusGet>(&()).await {
            Ok(s) => {
                // Gone once the page was left during the poll.
                let Some(shown) = playlist.try_with_untracked(|p| p.as_ref().map(|p| p.current))
                else {
                    return;
                };
                // The player moves to the next item on its own.
                let current = s.now.as_ref().map(|n| n.index);
                if current.is_some()
                    && shown != current
                    && let Ok(p) = ipc::invoke::<ProjectorPlaylistGet>(&()).await
                {
                    playlist.set(Some(p));
                }
                status.set(Some(s));
            }
            Err(e) => error.set(Some(e)),
        }
    });
    spawn_local(async move {
        match ipc::invoke::<ProjectorPlaylistGet>(&()).await {
            Ok(p) => playlist.set(Some(p)),
            Err(e) => error.set(Some(e)),
        }
    });

    view! {
        <div class="mx-auto flex max-w-6xl flex-col gap-6 px-8 py-10">
            <header>
                <p class=cn!("mb-2", EYEBROW)>"DC-10 cabin"</p>
                <h1 class="text-3xl font-medium tracking-tight">"Projector"</h1>
                <p class="mt-2 max-w-3xl font-light text-white/60">
                    "Plays your own video files on the cabin screen. The sound plays on this PC, louder the closer you are to the screen. Switch the projector on and press play in the aircraft."
                </p>
            </header>
            <StatusStrip status=status />
            {move || error.get().map(|e| view! { <ErrorNote error=e /> })}
            <div class="grid grid-cols-1 gap-6 xl:grid-cols-[3fr_2fr]">
                <ScreenCard status=status />
                <PlaylistCard playlist=playlist status=status error=error />
            </div>
            <div class="grid grid-cols-1 gap-6 xl:grid-cols-2">
                <GaugeCard status=status />
                <ControlsCard />
            </div>
        </div>
    }
}

fn state_label(s: Option<&ProjectorStatus>) -> &'static str {
    match s.map(|s| s.state) {
        None => "Loading",
        Some(PlayState::Empty) => "No videos: add some below",
        Some(PlayState::Off) => "Projector off",
        Some(PlayState::Paused) => "Paused",
        Some(PlayState::Playing) => "Playing",
        Some(PlayState::Ended) => "Playlist ended",
        Some(PlayState::Error) => "Cannot play",
        Some(PlayState::Unsupported) => "Needs Windows",
    }
}

#[component]
fn StatusStrip(status: RwSignal<Option<ProjectorStatus>>) -> impl IntoView {
    let field = move |f: fn(&ProjectorStatus) -> bool| {
        Signal::derive(move || status.with(|s| s.as_ref().is_some_and(f)))
    };
    let text = move |f: fn(&ProjectorStatus) -> String| {
        move || status.with(|s| s.as_ref().map(f).unwrap_or_default())
    };
    view! {
        <div class="flex flex-wrap items-center gap-3">
            <Pill
                on=field(|s| s.state == PlayState::Playing)
                warn=field(|s| matches!(s.state, PlayState::Error | PlayState::Unsupported))
            >
                {move || status.with(|s| state_label(s.as_ref()))}
            </Pill>
            <Pill on=field(|s| s.gauge.is_some())>
                {move || if field(|s| s.gauge.is_some()).get() { "Screen connected" } else { "Screen not connected" }}
            </Pill>
            <Pill on=field(|s| s.audio_device.is_some()) warn=field(|s| s.audio_error.is_some())>
                {text(|s| match (&s.audio_device, &s.audio_error) {
                    (Some(d), _) => d.clone(),
                    (None, Some(_)) => "No sound device".to_owned(),
                    (None, None) => "Sound idle".to_owned(),
                })}
            </Pill>
            <Pill on=field(|s| s.fps > 1.0)>{text(|s| format!("{:.0} fps", s.fps))}</Pill>
            <span class="ml-auto text-xs tabular-nums text-white/35">
                {text(|s| {
                    format!(
                        "{:.0} KB/s · {} sent · {} dropped",
                        s.wire_kbps, s.frames_sent, s.frames_failed
                    )
                })}
            </span>
        </div>
    }
}

fn on_off(b: bool) -> String {
    if b { "on" } else { "off" }.to_owned()
}

fn clock(s: f64) -> String {
    let s = s.max(0.0) as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

#[component]
fn ScreenCard(status: RwSignal<Option<ProjectorStatus>>) -> impl IntoView {
    let frame = RwSignal::new(None::<ProjectorPreview>);
    poll(PREVIEW_POLL_MS, move || async move {
        let args = ProjectorPreviewArgs {
            after_seq: frame.with_untracked(|f| f.as_ref().map(|f| f.seq)),
        };
        if let Ok(Some(p)) = ipc::invoke::<ProjectorPreviewGet>(&args).await {
            frame.set(Some(p));
        }
    });
    let now = move || status.with(|s| s.as_ref().and_then(|s| s.now.clone()));
    let position = Signal::derive(move || now().map_or(0.0, |n| n.position_s));
    let duration = Signal::derive(move || now().and_then(|n| n.duration_s).unwrap_or(0.0));
    let seek = Callback::new(move |v: f64| {
        spawn_local(async move {
            let _ = ipc::invoke::<ProjectorSeek>(&v).await;
        });
    });
    let error = move || status.with(|s| s.as_ref().and_then(|s| s.error.clone()));
    view! {
        <Section title="On the screen" icon=icons::MONITOR>
            <div class="relative aspect-video w-full overflow-hidden rounded-sm border border-white/10 bg-black">
                {move || {
                    frame
                        .get()
                        .map(|f| {
                            view! {
                                <img src=f.data_url alt="Projector frame" class="h-full w-full object-contain" />
                            }
                        })
                }}
                <Show when=move || frame.with(Option::is_none)>
                    <div class="absolute inset-0 flex items-center justify-center text-sm text-white/40">
                        "Nothing sent yet: switch the projector on in the aircraft."
                    </div>
                </Show>
            </div>
            {move || {
                now()
                    .map(|n| {
                        let title = n.title.clone();
                        let detail = format!(
                            "{}×{}{}",
                            n.width,
                            n.height,
                            if n.has_audio { "" } else { " · no sound" },
                        );
                        view! {
                            <div class="mt-4 flex items-baseline justify-between gap-3">
                                <span class="truncate text-sm text-white/90">{title}</span>
                                <span class="shrink-0 text-xs tabular-nums text-white/45">{detail}</span>
                            </div>
                        }
                    })
            }}
            <Show when=move || { duration.get() > 0.0 }>
                <div class="mt-2 flex items-center gap-3">
                    <span class="w-14 text-xs tabular-nums text-white/60">{move || clock(position.get())}</span>
                    {move || {
                        // Re-made only when the duration changes (a new item).
                        let max = duration.get().max(1.0);
                        view! {
                            <Slider class="flex-1" value=position on_input=seek min=0.0 max=max step=1.0 />
                        }
                    }}
                    <span class="w-14 text-right text-xs tabular-nums text-white/60">
                        {move || clock(duration.get())}
                    </span>
                </div>
            </Show>
            {move || error().map(|e| view! { <p class="mt-3 text-sm text-amber-200">{e}</p> })}
        </Section>
    }
}

#[component]
fn PlaylistCard(
    playlist: RwSignal<Option<Playlist>>,
    status: RwSignal<Option<ProjectorStatus>>,
    error: RwSignal<Option<IpcError>>,
) -> impl IntoView {
    let save = move |p: Playlist| {
        spawn_local(async move {
            match ipc::invoke::<ProjectorPlaylistSet>(&p).await {
                Ok(p) => playlist.set(Some(p)),
                Err(e) => error.set(Some(e)),
            }
        });
    };
    let add = Action::new_local(move |(): &()| async move {
        match ipc::invoke::<ProjectorPlaylistAdd>(&()).await {
            Ok(p) => playlist.set(Some(p)),
            Err(e) => error.set(Some(e)),
        }
    });
    let select = move |n: usize| {
        spawn_local(async move {
            match ipc::invoke::<ProjectorSelect>(&n).await {
                Ok(()) => playlist.update(|p| {
                    if let Some(p) = p {
                        p.current = n;
                    }
                }),
                Err(e) => error.set(Some(e)),
            }
        });
    };
    let edit = move |f: Box<dyn FnOnce(&mut Playlist)>| {
        if let Some(mut p) = playlist.get_untracked() {
            f(&mut p);
            save(p);
        }
    };
    let aside = ViewFn::from(move || {
        view! {
            <Button
                variant=Variant::Ghost
                size=Size::Sm
                icon=icons::PLUS
                loading=add.pending()
                on_click=Callback::new(move |()| {
                    add.dispatch(());
                })
            >
                "Add videos"
            </Button>
        }
    });
    let playing_index = move || {
        status.with(|s| {
            s.as_ref()
                .filter(|s| s.state == PlayState::Playing)
                .and_then(|s| s.now.as_ref().map(|n| n.index))
        })
    };
    let rows = move || {
        let Some(p) = playlist.get() else {
            return view! { <Skeleton class="h-24 w-full" /> }.into_any();
        };
        if p.items.is_empty() {
            return view! {
                <p class="py-6 text-center text-sm font-light text-white/45">
                    "No videos yet. MP4 (H.264) plays everywhere; MKV, MOV, WMV and AVI play if Windows can."
                </p>
            }
            .into_any();
        }
        let last = p.items.len() - 1;
        p.items
            .iter()
            .enumerate()
            .map(|(i, path)| {
                let name = std::path::Path::new(path)
                    .file_name()
                    .map_or_else(|| path.clone(), |n| n.to_string_lossy().into_owned());
                let current = i == p.current;
                let path = path.clone();
                view! {
                    <li class=cn!(
                        "group flex items-center gap-2 rounded-sm px-2 py-1.5",
                        if current { "bg-accent-500/10" } else { "hover:bg-white/5" }
                    )>
                        <button
                            class="flex min-w-0 flex-1 items-center gap-2 text-left"
                            title=path
                            on:click=move |_| select(i)
                        >
                            <span class="w-5 text-right font-mono text-[11px] text-white/35">{i + 1}</span>
                            {move || {
                                (playing_index() == Some(i))
                                    .then(|| view! { <Icon icon=icons::PLAY class="h-3 w-3 text-accent-400" /> })
                            }}
                            <span class=cn!("truncate text-sm", if current { "text-white" } else { "text-white/75" })>
                                {name}
                            </span>
                        </button>
                        <span class="flex opacity-0 transition-opacity group-hover:opacity-100">
                            <IconButton
                                variant=Variant::Ghost
                                size=Size::Sm
                                label="Move up"
                                icon=icons::CHEVRON_UP
                                disabled=Signal::derive(move || i == 0)
                                on_click=Callback::new(move |()| edit(Box::new(move |p| move_item(p, i, i - 1))))
                            />
                            <IconButton
                                variant=Variant::Ghost
                                size=Size::Sm
                                label="Move down"
                                icon=icons::CHEVRON_DOWN
                                disabled=Signal::derive(move || i == last)
                                on_click=Callback::new(move |()| edit(Box::new(move |p| move_item(p, i, i + 1))))
                            />
                            <IconButton
                                variant=Variant::Ghost
                                size=Size::Sm
                                label="Remove"
                                icon=icons::TRASH_2
                                on_click=Callback::new(move |()| edit(Box::new(move |p| remove_item(p, i))))
                            />
                        </span>
                    </li>
                }
            })
            .collect_view()
            .into_any()
    };
    let repeat = Signal::derive(move || playlist.with(|p| p.as_ref().is_some_and(|p| p.repeat)));
    view! {
        <Section title="Playlist" icon=icons::LAYERS aside=aside>
            <ul class="flex max-h-[420px] flex-col gap-0.5 overflow-y-auto">{rows}</ul>
            <div class="mt-4 border-t border-white/10 pt-3">
                <Switch
                    checked=repeat
                    on_change=Callback::new(move |v| edit(Box::new(move |p| p.repeat = v)))
                    label="Repeat the playlist"
                />
            </div>
        </Section>
    }
}

/// Moves item `from` to `to`, keeping `current` on the same video.
fn move_item(p: &mut Playlist, from: usize, to: usize) {
    if from >= p.items.len() || to >= p.items.len() {
        return;
    }
    let item = p.items.remove(from);
    p.items.insert(to, item);
    if p.current == from {
        p.current = to;
    } else if p.current == to {
        p.current = from;
    }
}

/// Removes item `i`, keeping `current` on the same video where it can.
fn remove_item(p: &mut Playlist, i: usize) {
    if i >= p.items.len() {
        return;
    }
    p.items.remove(i);
    if p.current > i {
        p.current -= 1;
    }
    if p.current >= p.items.len() {
        p.current = 0;
    }
}

#[component]
fn GaugeCard(status: RwSignal<Option<ProjectorStatus>>) -> impl IntoView {
    let gauge = move |f: fn(&infinity_sim_tools_ipc::projector::GaugeStatus) -> String| {
        Signal::derive(move || {
            status.with(|s| {
                s.as_ref()
                    .and_then(|s| s.gauge.as_ref())
                    .map_or_else(|| "-".to_owned(), f)
            })
        })
    };
    let level = Signal::derive(move || {
        status.with(|s| s.as_ref().map_or_else(|| "-".to_owned(), |s| format!("{:.0} %", s.gain * 100.0)))
    });
    let latency = Signal::derive(move || {
        status.with(|s| s.as_ref().map_or_else(|| "-".to_owned(), |s| format!("{:.0} ms", s.latency_ms)))
    });
    view! {
        <Section title="In the aircraft" icon=icons::PLANE>
            <Readout label="Power" value=gauge(|g| on_off(g.power)) />
            <Readout label="Play" value=gauge(|g| on_off(g.play)) />
            <Readout label="Projector volume" value=gauge(|g| format!("{:.0}", g.volume)) />
            <Readout label="Sim paused" value=gauge(|g| if g.sim_paused { "yes" } else { "no" }.to_owned()) />
            <Readout
                label="Listener"
                value=gauge(|g| match g.distance_m {
                    Some(d) => format!("{} · {d:.1} m from the screen", g.zone),
                    None => g.zone.clone(),
                })
            />
            <Readout label="Sound level now" value=level />
            <Readout label="Picture delay" value=latency />
        </Section>
    }
}

#[component]
fn ControlsCard() -> impl IntoView {
    view! {
        <Section title="Sim variables" icon=icons::CODE>
            <p class="mb-3 text-xs font-light text-white/55">
                "The aircraft drives the projector through these local variables. Set them from a switch, a script or the developer console."
            </p>
            {LVARS
                .iter()
                .map(|(name, what)| {
                    view! {
                        <div class="flex items-baseline justify-between gap-2 py-0.5 text-xs">
                            <span data-selectable class="font-mono text-white/90">{*name}</span>
                            <span class="text-white/45">{*what}</span>
                        </div>
                    }
                })
                .collect_view()}
        </Section>
    }
}

/// The Settings section: volume and how the picture is sent. Every change
/// applies at once and is saved.
#[component]
pub fn ProjectorSettingsSection() -> impl IntoView {
    let settings = RwSignal::new(None::<ProjectorSettings>);
    let error = RwSignal::new(None::<IpcError>);
    let generation = RwSignal::new(0u64);
    // A change is waiting out the debounce.
    let unapplied = StoredValue::new(false);
    spawn_local(async move {
        match ipc::invoke::<ProjectorSettingsGet>(&()).await {
            Ok(s) => settings.set(Some(s)),
            Err(e) => error.set(Some(e)),
        }
    });
    // The settings to apply, if a change still waits for it.
    let take_unapplied = move || {
        if !unapplied.try_update_value(std::mem::take)? {
            return None;
        }
        Some(ProjectorSettingsSetArgs {
            settings: settings.try_get_untracked()??,
            persist: true,
        })
    };
    let apply = move || {
        // Gone if the page was left while the defaults were fetched.
        let Some(n) = generation.try_get_untracked().map(|g| g + 1) else {
            return;
        };
        generation.set(n);
        unapplied.set_value(true);
        spawn_local(async move {
            ipc::sleep(APPLY_DEBOUNCE_MS).await;
            // Superseded, or the page was left: the cleanup below applies it.
            if generation.try_get_untracked() != Some(n) {
                return;
            }
            let Some(args) = take_unapplied() else { return };
            match ipc::invoke::<ProjectorSettingsSet>(&args).await {
                Ok(_) => error.set(None),
                Err(e) => error.set(Some(e)),
            }
        });
    };
    // Leaving within the debounce keeps the change.
    on_cleanup(move || {
        let Some(args) = take_unapplied() else { return };
        spawn_local(async move {
            if let Err(e) = ipc::invoke::<ProjectorSettingsSet>(&args).await {
                ipc::warn(&format!("projector: final change not saved: {}", e.message));
            }
        });
    });
    let edit = move |f: Box<dyn FnOnce(&mut ProjectorSettings)>| {
        settings.update(|s| {
            if let Some(s) = s {
                f(s);
            }
        });
        apply();
    };
    let read = move |f: fn(&ProjectorSettings) -> f64| {
        Signal::derive(move || settings.with(|s| s.as_ref().map_or(0.0, f)))
    };
    let reset = Action::new_local(move |(): &()| async move {
        match ipc::invoke::<ProjectorSettingsDefault>(&()).await {
            Ok(d) => {
                settings.set(Some(d));
                apply();
            }
            Err(e) => error.set(Some(e)),
        }
    });
    view! {
        <div class="max-w-2xl">
            <p class="mb-6 font-light text-white/60">
                "The DC-10's cabin projector plays its sound on this PC and sends a small picture to the cabin screen. The aircraft's own projector volume and how far you are from the screen scale the level further."
            </p>
            {move || error.get().map(|e| view! { <ErrorNote error=e /> })}
            <Show when=move || settings.with(Option::is_some) fallback=|| view! { <Skeleton class="h-48 w-full" /> }>
                <SliderRow
                    label="Volume"
                    value=Signal::derive(move || read(|s| f64::from(s.volume)).get() * 100.0)
                    range=(0.0, 100.0, 1.0)
                    unit="%"
                    on_input=Callback::new(move |v: f64| edit(Box::new(move |s| s.volume = (v / 100.0) as f32)))
                />
                <SliderRow
                    label="Picture width"
                    value=read(|s| f64::from(s.max_width))
                    range=(160.0, 960.0, 16.0)
                    unit="px"
                    on_input=Callback::new(move |v: f64| edit(Box::new(move |s| s.max_width = v as u32)))
                />
                <SliderRow
                    label="Frame rate"
                    value=read(|s| f64::from(s.max_fps))
                    range=(5.0, 24.0, 1.0)
                    unit="fps"
                    on_input=Callback::new(move |v: f64| edit(Box::new(move |s| s.max_fps = v as f32)))
                />
                <SliderRow
                    label="Picture quality"
                    value=read(|s| f64::from(s.jpeg_quality))
                    range=(20.0, 95.0, 1.0)
                    unit=""
                    on_input=Callback::new(move |v: f64| edit(Box::new(move |s| s.jpeg_quality = v as u8)))
                />
                <div class="py-1.5">
                    <Switch
                        checked=Signal::derive(move || settings.with(|s| s.as_ref().is_some_and(|s| s.auto_sync)))
                        on_change=Callback::new(move |v| edit(Box::new(move |s| s.auto_sync = v)))
                        label="Line the picture up with the sound automatically"
                    />
                </div>
                <SliderRow
                    label="Sync trim (picture earlier)"
                    value=read(|s| f64::from(s.sync_offset_ms))
                    range=(-500.0, 500.0, 10.0)
                    unit="ms"
                    on_input=Callback::new(move |v: f64| edit(Box::new(move |s| s.sync_offset_ms = v as i32)))
                />
                <p class="mt-2 text-xs font-light text-white/45">
                    "A wider picture, more frames or higher quality cost the simulator more. 480 px at 24 fps is a good start."
                </p>
                <div class="mt-4">
                    <Button
                        variant=Variant::Ghost
                        size=Size::Sm
                        icon=icons::REFRESH_CW
                        loading=reset.pending()
                        on_click=Callback::new(move |()| {
                            reset.dispatch(());
                        })
                    >
                        "Defaults"
                    </Button>
                </div>
            </Show>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(n: usize, current: usize) -> Playlist {
        Playlist {
            items: (0..n).map(|i| i.to_string()).collect(),
            current,
            repeat: false,
        }
    }

    #[test]
    fn moving_keeps_the_current_video() {
        let mut p = list(3, 0);
        move_item(&mut p, 0, 1);
        assert_eq!(p.items, ["1", "0", "2"]);
        assert_eq!(p.current, 1);
        let mut p = list(3, 1);
        move_item(&mut p, 0, 1);
        assert_eq!(p.current, 0);
        assert_eq!(p.items[p.current], "1");
    }

    #[test]
    fn removing_keeps_the_current_video() {
        let mut p = list(3, 2);
        remove_item(&mut p, 0);
        assert_eq!(p.items[p.current], "2");
        let mut p = list(2, 1);
        remove_item(&mut p, 1);
        assert_eq!(p.current, 0);
    }

    #[test]
    fn clock_reads_minutes_and_hours() {
        assert_eq!(clock(65.4), "1:05");
        assert_eq!(clock(3725.0), "1:02:05");
    }
}
