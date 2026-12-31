// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! What the crew or a developer can tune, persisted as
//! `<appdata>/flir/settings.json` (the same file and field names as v3).

use std::path::{Path, PathBuf};

use flir_types::SensorParams;
use infinity_sim_tools_ipc::flir::{DllSource, FlirSettings, NoseCamera, SensorLook};
use serde_json::Value;

use crate::error::{FlirError, Result};

pub fn path(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join("flir").join("settings.json")
}

/// The nose camera on the MD-10 HUD's boresight.
pub fn default_camera() -> NoseCamera {
    // The values tuned on the manager's FLIR page: the station, the field of
    // view and a near clip that drops the aircraft's own nose out of the
    // picture. Pitch and field of view are the HUD field's (panel.cfg
    // `hud = 2, 0.0, 3.9, 27.8, 27.8`), the field a tenth wider.
    //
    // The station was retuned on 23 Dec 2026, on the pose the geoid put on
    // the ellipsoid (`geoid`), so `up_m` is the camera's height above the
    // datum itself. The tune before it (20 Dec) read -26.24: the pose was
    // then built from the altitude above sea level alone, which at Austin
    // (KAUS), where it was tuned, stands 27.01 m above the aircraft in the
    // sim's world, and the same -26.24 put the camera 42 m under Honolulu
    // and 73 m under Heathrow. That number less Austin's geoid is 0.77; the
    // retune landed 8 cm from it.
    //
    // The near clip was retuned on 28 Dec 2026, from 8.45.
    // TODO_DATA(nose-datum): the turret's station on the MD-10 is not
    // measured, and neither is where the model's datum lies.
    NoseCamera {
        forward_m: 28.15,
        up_m: 0.851,
        right_m: -0.54,
        pitch_deg: -3.9,
        yaw_deg: 0.0,
        fov_deg: 27.9,
        near_m: 12.4,
    }
}

/// The HUD's look. It is not the pipeline's HUD preset: a gentler tone
/// curve, and a gain control that settles faster. No sensor noise.
///
/// Chosen 30 Dec 2026 on frames from nine weather presets (day and night,
/// runway 36 at Austin) once the picture had the sim's own cloud layer. The
/// look before it (gamma 8, clip 0.18, plateau 0.69, detail 4, tuned
/// 20 Dec 2026 when the sky held nothing to see) put the whole sky at
/// black, clouds with it: a cloud is only some degrees colder than the
/// ground, and that curve gave everything below the ground's level away.
/// With this one an overcast, a scattered layer and a clear sky are three
/// different pictures, and the ground stays at mid level.
pub fn default_look() -> SensorLook {
    SensorLook {
        gamma: 2.2,
        brightness: 0.52,
        detail_gain: 2.0,
        agc_clip: 0.02,
        agc_plateau: 0.5,
        agc_speed: 0.67,
        noise_sigma: 0.0,
    }
}

/// The fastest the picture is developed and sent: a frame per sim frame at
/// 60 frames a second. The nose stream publishes no faster than the sim
/// draws.
pub const MAX_FPS: f32 = 60.0;

/// What a user without the developer FLIR page runs on: they have no
/// settings file and no way to make one, so these are the shipped values,
/// not a starting point.
pub fn defaults() -> FlirSettings {
    FlirSettings {
        dll_source: DllSource::Bundled,
        dll_dir: None,
        bridge_dll: None,
        core_dll: None,
        max_fps: MAX_FPS,
        quant: 1,
        camera: default_camera(),
        sensor: default_look(),
        clouds: true,
        cloud_alt_m: 5100.0,
        // MSFS reports pitch positive nose down and bank positive left; the
        // pose builder wants nose up and right wing down. Bank was flown in
        // the MD-10: uninverted, the picture banked with the aircraft
        // instead of holding the horizon. Both inverted is the setting in
        // use (20 Dec 2026).
        invert_pitch: true,
        invert_bank: true,
    }
}

/// Clamps everything to what the engine accepts.
pub fn sanitized(mut s: FlirSettings) -> FlirSettings {
    let f = |v: f32, lo: f32, hi: f32, d: f32| if v.is_finite() { v.clamp(lo, hi) } else { d };
    let d = defaults();
    s.max_fps = f(s.max_fps, 1.0, MAX_FPS, d.max_fps);
    s.quant = s.quant.clamp(1, 16);
    let (c, dc) = (&mut s.camera, d.camera);
    c.forward_m = f(c.forward_m, -500.0, 500.0, dc.forward_m);
    c.up_m = f(c.up_m, -500.0, 500.0, dc.up_m);
    c.right_m = f(c.right_m, -500.0, 500.0, dc.right_m);
    c.pitch_deg = f(c.pitch_deg, -89.0, 89.0, dc.pitch_deg);
    c.yaw_deg = f(c.yaw_deg, -180.0, 180.0, dc.yaw_deg);
    c.fov_deg = f(c.fov_deg, 1.0, 140.0, dc.fov_deg);
    c.near_m = f(c.near_m, 0.0, 20.0, dc.near_m);
    s.cloud_alt_m = f(s.cloud_alt_m, 0.0, 15_000.0, d.cloud_alt_m);
    let blank = |p: &mut Option<String>| {
        if p.as_deref().is_some_and(|v| v.trim().is_empty()) {
            *p = None;
        }
    };
    blank(&mut s.dll_dir);
    blank(&mut s.bridge_dll);
    blank(&mut s.core_dll);
    s
}

/// The sensor parameters for a frame: the look over the pipeline's HUD
/// preset, clamped.
pub fn sensor_params(look: &SensorLook, polarity: u8) -> SensorParams {
    let finite = |v: f32, d: f32| if v.is_finite() { v } else { d };
    let base = flir_pipeline::hud_params();
    SensorParams {
        polarity_u8: polarity.min(1),
        gamma: finite(look.gamma, base.gamma).clamp(0.3, 8.0),
        brightness: finite(look.brightness, base.brightness).clamp(0.05, 1.5),
        detail_gain: finite(look.detail_gain, base.detail_gain).clamp(0.0, 4.0),
        agc_clip: finite(look.agc_clip, base.agc_clip).clamp(0.0, 0.2),
        agc_plateau: finite(look.agc_plateau, base.agc_plateau).clamp(0.0, 1.0),
        agc_speed: finite(look.agc_speed, base.agc_speed).clamp(0.02, 1.0),
        noise_sigma: finite(look.noise_sigma, base.noise_sigma).clamp(0.0, 0.03),
        ..base
    }
}

/// Settings from disk over the defaults: a field the file lacks keeps its
/// default, and a missing or unreadable file is the defaults (the FLIR must
/// still come up). Blocking.
pub fn load(app_data_dir: &Path) -> FlirSettings {
    let file = path(app_data_dir);
    let parsed = std::fs::read(&file)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    let Some(on_disk) = parsed else {
        return defaults();
    };
    // Before `dll_source` existed a path meant "use this file".
    let legacy_manual = on_disk.get("dll_source").is_none()
        && ["bridge_dll", "core_dll"].iter().any(|k| {
            on_disk
                .get(k)
                .and_then(Value::as_str)
                .is_some_and(|v| !v.trim().is_empty())
        });
    match overlay(&defaults(), on_disk) {
        Ok(mut s) => {
            if legacy_manual {
                s.dll_source = DllSource::Manual;
            }
            sanitized(s)
        }
        Err(e) => {
            tracing::warn!(path = %file.display(), error = %e, "flir: settings unreadable; using defaults");
            defaults()
        }
    }
}

fn overlay(base: &FlirSettings, on_top: Value) -> serde_json::Result<FlirSettings> {
    let mut merged = serde_json::to_value(base)?;
    merge(&mut merged, on_top);
    serde_json::from_value(merged)
}

fn merge(into: &mut Value, from: Value) {
    match (into, from) {
        (Value::Object(a), Value::Object(b)) => {
            for (k, v) in b {
                match a.get_mut(&k) {
                    Some(slot) => merge(slot, v),
                    None => {
                        a.insert(k, v);
                    }
                }
            }
        }
        (slot, v) => *slot = v,
    }
}

/// Writes the settings. Blocking.
pub fn save(settings: &FlirSettings, app_data_dir: &Path) -> Result<()> {
    let file = path(app_data_dir);
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|e| FlirError::io(dir, e))?;
    }
    let json = serde_json::to_vec_pretty(settings)?;
    let tmp = file.with_extension("json.tmp");
    std::fs::write(&tmp, json).map_err(|e| FlirError::io(&tmp, e))?;
    std::fs::rename(&tmp, &file).map_err(|e| FlirError::io(&file, e))
}

#[cfg(test)]
mod tests {
    /// The defaults are what most users fly: nothing may clamp them into
    /// something else on the way to the engine.
    #[test]
    fn the_defaults_are_inside_what_the_engine_accepts() {
        let d = defaults();
        assert_eq!(sanitized(d.clone()), d);
        let p = sensor_params(&d.sensor, 0);
        let developed = SensorLook {
            gamma: p.gamma,
            brightness: p.brightness,
            detail_gain: p.detail_gain,
            agc_clip: p.agc_clip,
            agc_plateau: p.agc_plateau,
            agc_speed: p.agc_speed,
            noise_sigma: p.noise_sigma,
        };
        assert_eq!(developed, d.sensor);
    }

    use super::*;

    /// The station was first tuned at Austin as `up_m = -26.24` on a pose
    /// that left the geoid out, and retuned on the corrected pose. The two
    /// tunes are of one camera: the retune has to sit where the old number
    /// less Austin's undulation does, to within a hand's adjustment. A
    /// default that drifts from it is carrying an altitude error again.
    #[test]
    fn the_default_station_agrees_with_the_old_tune_less_austins_geoid() {
        const OLD_TUNE_UP_M: f64 = -26.24;
        const KAUS: (f64, f64) = (30.1945, -97.6699);
        const RETUNE_TOLERANCE_M: f64 = 0.5;
        let want = OLD_TUNE_UP_M - crate::geoid::undulation_m(KAUS.0, KAUS.1);
        let got = f64::from(default_camera().up_m);
        assert!(
            (got - want).abs() < RETUNE_TOLERANCE_M,
            "up_m {got}, the old tune puts it at {want:.2}"
        );
        // A camera on the aircraft, not one carrying an altitude error.
        assert!(got.abs() < 10.0, "up_m {got} is not a place on a DC-10");
    }

    #[test]
    fn a_partial_v3_file_keeps_the_other_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let file = path(dir.path());
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(
            &file,
            br#"{ "max_fps": 99, "camera": { "pitch_deg": -2.5 }, "bridge_dll": "C:\\x.dll" }"#,
        )
        .unwrap();
        let s = load(dir.path());
        assert_eq!(s.max_fps, 60.0, "clamped");
        assert_eq!(s.camera.pitch_deg, -2.5);
        assert_eq!(s.camera.fov_deg, default_camera().fov_deg);
        assert_eq!(s.bridge_dll.as_deref(), Some("C:\\x.dll"));
        assert_eq!(s.dll_source, DllSource::Manual, "a v3 path means that file");
        assert_eq!(s.sensor, default_look());
    }

    #[test]
    fn saves_and_loads() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = defaults();
        s.clouds = false;
        s.sensor.gamma = 2.0;
        save(&s, dir.path()).unwrap();
        assert_eq!(load(dir.path()), s);
    }

    #[test]
    fn garbage_is_the_defaults() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load(dir.path()), defaults());
        let file = path(dir.path());
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"{ not json").unwrap();
        assert_eq!(load(dir.path()), defaults());
        std::fs::write(&file, br#"{ "quant": "many" }"#).unwrap();
        assert_eq!(load(dir.path()), defaults());
    }

    #[test]
    fn sanitizing_clamps_and_repairs() {
        let mut s = defaults();
        s.max_fps = f32::NAN;
        s.quant = 0;
        s.camera.fov_deg = 500.0;
        s.core_dll = Some("  ".into());
        let s = sanitized(s);
        assert_eq!(s.max_fps, defaults().max_fps);
        assert_eq!(s.quant, 1);
        assert_eq!(s.camera.fov_deg, 140.0);
        assert_eq!(s.core_dll, None);
    }
}
