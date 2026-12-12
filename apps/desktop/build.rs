// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

use tauri_build::{Attributes, DefaultPermissionRule, InlinedPlugin};

fn main() {
    // The sim-tools plugin has no build script of its own: its commands come
    // from the shared contract, so its permissions are declared here.
    let sim_tools = InlinedPlugin::new()
        .commands(infinity_sim_tools_ipc::ALL)
        .default_permission(DefaultPermissionRule::AllowAllCommands);
    // The Mod Manager's plugin, likewise.
    let mods = InlinedPlugin::new()
        .commands(infinity_mods_ipc::ALL)
        .default_permission(DefaultPermissionRule::AllowAllCommands);
    let attributes = Attributes::new()
        .plugin(infinity_sim_tools_ipc::PLUGIN, sim_tools)
        .plugin(infinity_mods_ipc::PLUGIN, mods);
    if let Err(e) = tauri_build::try_build(attributes) {
        #[allow(clippy::panic)]
        {
            panic!("tauri build failed: {e:#}");
        }
    }
}
