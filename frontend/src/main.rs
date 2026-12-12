// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

fn main() {
    let mut extensions = infinity_manager_ui::Extensions::default();
    // Built from this repository, so the developer tools are everyone's.
    infinity_manager_ui::sim_tools::register(
        &mut extensions,
        infinity_manager_ui::Gate::Everyone,
        infinity_manager_ui::Nav::Tab,
    );
    // The Mod Manager: everyone's, signed in or not.
    infinity_manager_ui::mods::register(&mut extensions);
    infinity_manager_ui::mount(extensions);
}
