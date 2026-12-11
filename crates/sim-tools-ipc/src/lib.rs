// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! IPC contract of the `infinity-sim-tools` plugin: the terrain radar
//! database, the MD-10 HUD's FLIR (nose camera), the DC-10 cabin projector
//! and the developer Perf page.
//!
//! Shared by the plugin (native) and the UI (wasm32), so it holds
//! plain data only.

pub mod flir;
pub mod perf;
pub mod projector;
pub mod terrain;

use infinity_ipc::define_commands;

define_commands! {
    plugin = "infinity-sim-tools";

    /// The terrain database on disk and in the renderer.
    terrain_status => TerrainStatusGet(()) -> terrain::TerrainStatus;
    /// Starts downloading the terrain database. Progress arrives as
    /// `jobs:changed` for [`terrain::TERRAIN_JOB_ID`]; returns at once.
    terrain_download => TerrainDownload(terrain::TerrainDownloadArgs) -> ();
    /// Stops the download and deletes what it fetched.
    terrain_cancel => TerrainCancel(()) -> ();

    flir_diag => FlirDiagGet(()) -> flir::FlirDiag;
    flir_settings_get => FlirSettingsGet(()) -> flir::FlirSettings;
    /// The engine's defaults, for a reset in the UI.
    flir_settings_default => FlirSettingsDefault(()) -> flir::FlirSettings;
    /// Applies from the next frame; `persist` also writes them to disk.
    flir_settings_set => FlirSettingsSet(flir::FlirSettingsSetArgs) -> ();
    /// Tears the nose view and the bridge DLL out of the sim.
    flir_unload => FlirUnload(()) -> ();
    /// The latest frame as the gauge receives it, as a PNG.
    flir_preview => FlirPreviewGet(flir::FlirPreviewArgs) -> Option<flir::FlirPreview>;
    /// Sim crashes seen while the FLIR was loaded, newest first.
    flir_crashes => FlirCrashesGet(()) -> Vec<flir::FlirCrash>;
    /// One crash report as text, ready to send to us.
    flir_crash_text => FlirCrashText(flir::FlirCrashArgs) -> String;
    /// Hides a crash notice (the report stays on disk).
    flir_crash_dismiss => FlirCrashDismiss(flir::FlirCrashArgs) -> ();
    /// Opens a crash report's folder in Explorer.
    flir_crash_open => FlirCrashOpen(flir::FlirCrashArgs) -> ();
    /// Saves a copy of a crash report where the user picks. The path, or
    /// `None` if the picker was cancelled.
    flir_crash_save => FlirCrashSave(flir::FlirCrashArgs) -> Option<String>;
    /// Where the given settings would take the two DLLs from, without
    /// touching the sim.
    flir_dlls_check => FlirDllsCheck(flir::FlirSettings) -> flir::FlirDlls;
    /// A native picker for a DLL or the build folder. The path, or `None`
    /// if cancelled.
    flir_dll_pick => FlirDllPick(flir::FlirDllPickArgs) -> Option<String>;

    /// Every module that has sent samples.
    perf_overview => PerfOverviewGet(()) -> perf::PerfOverview;
    /// One module, analysed and ready to draw. `None` for an unknown module.
    perf_view => PerfViewGet(perf::PerfViewArgs) -> Option<perf::PerfView>;
    /// One module's current state as a plain-text table.
    perf_snapshot => PerfSnapshot(String) -> Option<String>;
    perf_set_paused => PerfSetPaused(bool) -> ();
    perf_reset => PerfReset(()) -> ();

    /// The DC-10 cabin projector: what it plays and how it is doing.
    projector_status => ProjectorStatusGet(()) -> projector::ProjectorStatus;
    projector_settings_get => ProjectorSettingsGet(()) -> projector::ProjectorSettings;
    /// The defaults, for a reset in the UI.
    projector_settings_default => ProjectorSettingsDefault(()) -> projector::ProjectorSettings;
    /// Applies at once; `persist` also writes them to disk. Returns them
    /// as clamped.
    projector_settings_set => ProjectorSettingsSet(projector::ProjectorSettingsSetArgs) -> projector::ProjectorSettings;
    projector_playlist_get => ProjectorPlaylistGet(()) -> projector::Playlist;
    /// Replaces the playlist (reorder, remove, repeat) and saves it.
    /// Returns it as kept (out-of-range `current` clamped).
    projector_playlist_set => ProjectorPlaylistSet(projector::Playlist) -> projector::Playlist;
    /// Opens a file picker and appends the chosen videos. Returns the
    /// playlist, unchanged if the picker was cancelled.
    projector_playlist_add => ProjectorPlaylistAdd(()) -> projector::Playlist;
    /// Plays playlist item `n` from its start (it starts once the sim has
    /// the projector on and playing).
    projector_select => ProjectorSelect(usize) -> ();
    /// Moves the current item to this many seconds in.
    projector_seek => ProjectorSeek(f64) -> ();
    /// The latest frame as sent to the screen.
    projector_preview => ProjectorPreviewGet(projector::ProjectorPreviewArgs) -> Option<projector::ProjectorPreview>;
}

#[cfg(test)]
mod tests {
    use infinity_ipc::Command;

    #[test]
    fn commands_are_namespaced_to_the_plugin() {
        assert_eq!(super::PLUGIN, "infinity-sim-tools");
        assert_eq!(
            super::TerrainStatusGet::NAME,
            "plugin:infinity-sim-tools|terrain_status"
        );
        assert_eq!(super::ALL.len(), 31);
    }
}
