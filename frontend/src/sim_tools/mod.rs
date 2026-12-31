// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! Views for the `infinity-sim-tools` plugin: the terrain radar database
//! (a Settings section and a configurator panel), the DC-10 cabin
//! projector (a page on the aircraft's library row and a Settings section)
//! and the developer Perf page (with the FLIR panel).

mod charts;
mod crash;
mod flir;
mod flir_dlls;
mod perf;
mod projector;
mod terrain;

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::ipc;
use infinity_ui::prelude::*;

pub use crash::FlirCrashNotice;
pub use flir::Flir;
pub use perf::Perf;
pub use projector::{Projector, ProjectorSettingsSection};
pub use terrain::{TerrainSettings, configurator_panel as terrain_panel};

/// Adds the sim-tools views: the terrain database as a Settings section
/// and a configurator panel, the cabin projector (page, library button and
/// Settings section), and the Perf page (with FLIR) behind `perf`.
/// The desktop app must register the `infinity-sim-tools` plugin.
pub fn register(extensions: &mut crate::Extensions, perf: crate::Gate, nav: crate::Nav) {
    extensions.pages.push(crate::ExtensionPage {
        slug: "perf",
        label: "Perf",
        gate: perf,
        nav,
        view: || view! { <Perf /> }.into_any(),
    });
    extensions.settings.push(crate::SettingsSection {
        label: "Terrain radar",
        gate: crate::Gate::Everyone,
        view: || view! { <TerrainSettings /> }.into_any(),
    });
    // The cabin projector: opened from the DC-10's library row, as the
    // Systems viewer is; its volume and picture in Settings.
    extensions.pages.push(crate::ExtensionPage {
        slug: "projector",
        label: "Projector",
        gate: crate::Gate::Everyone,
        nav: crate::Nav::Hidden,
        view: || view! { <Projector /> }.into_any(),
    });
    extensions.product_actions.push(crate::ProductAction {
        label: "Projector",
        icon: icons::MONITOR,
        gate: crate::Gate::Everyone,
        applies: |p| {
            infinity_sim_tools_ipc::projector::PROJECTOR_PRODUCT_IDS.contains(&p.id.as_str())
        },
        slug: "projector",
    });
    extensions.settings.push(crate::SettingsSection {
        label: "Cabin projector",
        gate: crate::Gate::Everyone,
        view: || view! { <ProjectorSettingsSection /> }.into_any(),
    });
    extensions.configurator.push(crate::ConfiguratorPanel {
        view: terrain_panel,
    });
    // The sim crashed with the FLIR in it: offer the report, to everyone
    // (it renders nothing until there is one).
    extensions
        .nav_actions
        .push(|| view! { <FlirCrashNotice /> }.into_any());
}

/// Adds the FLIR panel as a page of its own behind `gate`, for an account
/// that may see it and not the rest of the Perf page ([`register`] puts the
/// same panel there as a tab). Display only, as every [`crate::Gate`] is:
/// the plugin's FLIR commands answer whoever calls them.
pub fn register_flir(extensions: &mut crate::Extensions, gate: crate::Gate, nav: crate::Nav) {
    extensions.pages.push(crate::ExtensionPage {
        slug: "flir",
        label: "FLIR",
        gate,
        nav,
        view: || view! { <Flir /> }.into_any(),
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
    leptos::task::spawn_local(async move {
        while alive.load(Ordering::Relaxed) {
            tick().await;
            ipc::sleep(every_ms).await;
        }
    });
}

/// A titled panel, as the Perf and FLIR pages lay them out.
#[component]
fn Section(
    title: &'static str,
    #[prop(optional)] icon: Option<IconData>,
    #[prop(optional)] aside: Option<ViewFn>,
    children: Children,
) -> impl IntoView {
    view! {
        <section class="overflow-hidden rounded-sm border border-white/10 bg-white/[0.03]">
            <div class="flex items-center gap-3 border-b border-white/10 px-5 py-3">
                <h2 class="flex flex-1 items-center gap-2 text-sm font-medium tracking-wide text-white/85">
                    {icon.map(|i| view! { <Icon icon=i class="h-4 w-4 text-accent-400" /> })}
                    {title}
                </h2>
                {aside.map(|a| a.run())}
            </div>
            <div class="p-5">{children()}</div>
        </section>
    }
}
