// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! The MD-10 HUD's FLIR picture for the manager.
//!
//! ```text
//! MSFS <-inject- infinity-viewports (bridge + core DLLs): an extra NOSE camera
//!   |            on the airframe, streamed back as depth + colour
//!   v
//! engine thread: pose feed -> camera; frame -> flir-pipeline (scene + sensor)
//!   -> centre square (the HUD's field) -> gray `size x size` -> latest frame
//!   v
//! the sim-tools plugin: flir-stream frames -> bridge -> Coherent relay -> HUD
//! ```
//!
//! The picture leaves here CLEAN ([`Developed`]): the sensor's temporal
//! noise is named, not baked in, because noise is most of what a frame costs
//! to send. Whoever shows the picture adds it (`flir_stream::Grain`): the
//! gauge, the preview here, and the sender for a gauge on the older stream.
//!
//! The picture comes from a dedicated camera fixed to the airframe, looking
//! down the HUD's boresight with the HUD's field of view. The HUD is
//! collimated, so that is the picture behind the combiner wherever the crew
//! look: no camera tracking, no projection model.
//!
//! The engine is demand-driven ([`demand`]): it attaches, injects and
//! develops only while a HUD gauge asks, and takes the DLLs back out of the
//! sim a while after the last gauge says goodbye (the flight ending), when
//! the gauges go quiet, or when the FLIR has gone unused for a while. A
//! restarted flight is not unloaded: the core recreates the nose view the
//! reload took, and the HUD picks the stream back up.
//!
//! Injection is by the sim's actual state, never by whether a channel opens
//! (a named mapping outlives the DLL that made it): a module already loaded
//! is reused only if it is the exact build this manager would inject, and
//! is otherwise swapped. What is injected is a private copy ([`shadow`]), so
//! neither the installed DLLs nor a developer's build output is ever locked
//! by the sim; a rebuild on disk is picked up by swapping the copies.
//!
//! Unloading is ordered and confirmed: stream stopped, core asked to erase
//! its view and unload, its module seen gone, then the bridge, likewise.
//!
//! Every sim the DLLs went into is watched until it exits. An exit that
//! was a crash (Windows' record, or an abrupt exit just after the HUD moved)
//! leaves a report under `<app data>/flir/crashes/` ([`crash`]) that the UI
//! offers to the user.
//!
//! The engine thread ends when the last [`FlirEngine`] handle is dropped.

pub mod crash;
pub mod demand;
pub mod dlls;
pub mod env;
mod error;
pub mod geoid;
pub mod settings;
pub mod shadow;

use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use demand::{Demand, Release, nose_patience};
use flir_stream::{Frame, StateReport};
use infinity_sim_tools_ipc::flir::{
    FlirCrash, FlirDiag, FlirDlls, FlirPreview, FlirSettings, FlirState,
};
use tokio::sync::watch;
use tracing::info;

pub use error::{FlirError, Result};

pub use demand::REQUEST_TTL;
/// Smallest frame the engine makes.
pub const MIN_SIZE: u32 = 64;
/// The gauge's ink, for tinting the preview like the HUD draws it.
pub const INK: [u8; 3] = [70, 255, 110];

#[derive(Default)]
struct Control {
    demand: Demand,
    unload: bool,
    shutdown: bool,
    /// Completed unloads, for [`FlirEngine::unload_and_wait`].
    unloads: u64,
}

struct Shared {
    control: Mutex<Control>,
    wake: Condvar,
    /// Signalled after every unload.
    unloaded: Condvar,
    settings: Mutex<FlirSettings>,
    diag: Mutex<FlirDiag>,
    preview: Mutex<Option<Arc<Developed>>>,
    /// Recent history, for a crash report.
    timeline: Mutex<crash::Timeline>,
    app_data_dir: PathBuf,
}

impl Shared {
    fn stopping(&self) -> bool {
        lock(&self.control).shutdown
    }

    fn note(&self, kind: crash::Kind, detail: impl Into<String>) {
        lock(&self.timeline).note(kind, detail);
    }

    fn crashes_dir(&self) -> PathBuf {
        crash::crashes_dir(&self.app_data_dir)
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Stops the engine thread when the last handle goes.
struct Owner(Arc<Shared>);

impl Drop for Owner {
    fn drop(&mut self) {
        lock(&self.0.control).shutdown = true;
        self.0.wake.notify_all();
    }
}

/// One developed picture.
#[derive(Debug, Clone, PartialEq)]
pub struct Developed {
    /// The picture, without the sensor's temporal noise.
    pub frame: Frame,
    /// That noise, for whoever shows the picture to add
    /// (`flir_stream::Grain::strength`); 0 for none.
    pub grain: u16,
    /// The newest frame stream EVERY gauge asking takes
    /// (`StateReport::proto`): the sender uses the event stream only when
    /// all of them do.
    pub proto: u32,
}

impl Developed {
    /// The picture as it is shown: with its noise.
    pub fn baked(&self) -> Frame {
        let mut frame = self.frame.clone();
        flir_stream::Grain::new(self.grain).bake(frame.seq, frame.width as usize, &mut frame.data);
        frame
    }
}

/// Cheap to clone.
#[derive(Clone)]
pub struct FlirEngine {
    shared: Arc<Shared>,
    _owner: Arc<Owner>,
    frames: watch::Receiver<Option<Arc<Developed>>>,
}

impl std::fmt::Debug for FlirEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FlirEngine")
            .field("app_data_dir", &self.shared.app_data_dir)
            .finish_non_exhaustive()
    }
}

impl FlirEngine {
    /// Starts the engine thread. Settings come from `<app_data_dir>/flir/`
    /// (read here, so call it off the async runtime or accept a small read).
    pub fn spawn(app_data_dir: PathBuf) -> FlirEngine {
        let settings = settings::load(&app_data_dir);
        let shared = Arc::new(Shared {
            control: Mutex::new(Control::default()),
            wake: Condvar::new(),
            unloaded: Condvar::new(),
            settings: Mutex::new(settings),
            diag: Mutex::new(FlirDiag {
                camera: "-".into(),
                ..FlirDiag::default()
            }),
            preview: Mutex::new(None),
            timeline: Mutex::new(crash::Timeline::default()),
            app_data_dir,
        });
        let (tx, rx) = watch::channel(None);
        let s = Arc::clone(&shared);
        let spawned = std::thread::Builder::new()
            .name("flir-engine".into())
            .spawn(move || worker::run(&s, &tx));
        if let Err(e) = spawned {
            let mut d = lock(&shared.diag);
            d.state = FlirState::Error;
            d.error = Some(format!("engine thread failed to start: {e}"));
        }
        let owner = Arc::new(Owner(Arc::clone(&shared)));
        FlirEngine {
            shared,
            _owner: owner,
            frames: rx,
        }
    }

    /// A gauge's state report (about 15 Hz while it is alive), wanting a
    /// picture or not.
    pub fn report(&self, report: StateReport) {
        lock(&self.shared.control)
            .demand
            .report(report, Instant::now());
        self.shared.wake.notify_all();
    }

    /// A gauge is being killed. The last one leaving unloads the DLLs.
    pub fn goodbye(&self, source: &str) {
        self.shared.note(crash::Kind::Goodbye, source);
        lock(&self.shared.control)
            .demand
            .goodbye(source, Instant::now());
        self.shared.wake.notify_all();
    }

    /// Stops, then takes the nose view and the bridge out of the sim.
    pub fn unload(&self) {
        lock(&self.shared.control).unload = true;
        self.shared.wake.notify_all();
    }

    /// [`unload`](Self::unload), waiting up to `timeout` for it to finish.
    /// For the manager exiting: true if the DLLs are out (or never were).
    pub fn unload_and_wait(&self, timeout: Duration) -> bool {
        let mut c = lock(&self.shared.control);
        let before = c.unloads;
        c.unload = true;
        self.shared.wake.notify_all();
        let deadline = Instant::now() + timeout;
        while c.unloads == before {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || c.shutdown {
                return false;
            }
            c = self
                .shared
                .unloaded
                .wait_timeout(c, left)
                .map_or_else(|e| e.into_inner().0, |(g, _)| g);
        }
        true
    }

    /// The latest developed frame (latest wins).
    pub fn frames(&self) -> watch::Receiver<Option<Arc<Developed>>> {
        self.frames.clone()
    }

    pub fn preview(&self) -> Option<Arc<Developed>> {
        lock(&self.shared.preview).clone()
    }

    /// The latest frame as a PNG data URL, unless it is `after_seq`.
    /// Blocking (PNG encoding).
    pub fn preview_png(&self, tinted: bool, after_seq: Option<u64>) -> Result<Option<FlirPreview>> {
        let Some(developed) = self.preview().filter(|f| Some(f.frame.seq) != after_seq) else {
            return Ok(None);
        };
        let frame = developed.baked();
        let png = encode_png(&frame, tinted)?;
        Ok(Some(FlirPreview {
            seq: frame.seq,
            width: frame.width,
            height: frame.height,
            data_url: format!(
                "data:image/png;base64,{}",
                base64::engine::general_purpose::STANDARD.encode(png)
            ),
        }))
    }

    pub fn diag(&self) -> FlirDiag {
        lock(&self.shared.diag).clone()
    }

    /// Where `settings` would take the DLLs from. Blocking (file checks).
    pub fn dlls(&self, settings: &FlirSettings) -> FlirDlls {
        dlls::probe(settings, &self.shared.app_data_dir)
    }

    pub fn settings(&self) -> FlirSettings {
        lock(&self.shared.settings).clone()
    }

    /// Applies new settings from the next frame; `persist` also saves them
    /// (blocking).
    pub fn set_settings(&self, settings: FlirSettings, persist: bool) -> Result<()> {
        let settings = settings::sanitized(settings);
        if persist {
            settings::save(&settings, &self.shared.app_data_dir)?;
        }
        *lock(&self.shared.settings) = settings;
        Ok(())
    }

    /// Sim crashes seen while the FLIR was in the sim, newest first.
    /// Blocking (reads a few small files).
    pub fn crashes(&self) -> Vec<FlirCrash> {
        crash::list(&self.shared.crashes_dir())
    }

    /// A crash report as text. Blocking.
    pub fn crash_text(&self, id: &str) -> Option<String> {
        crash::text(&self.shared.crashes_dir(), id)
    }

    /// A crash report's folder, if `id` names one.
    pub fn crash_folder(&self, id: &str) -> Option<PathBuf> {
        crash::folder(&self.shared.crashes_dir(), id)
    }

    /// Hides a crash notice; the report stays. Blocking.
    pub fn dismiss_crash(&self, id: &str) -> Result<()> {
        let dir = self.shared.crashes_dir();
        crash::dismiss(&dir, id).map_err(|e| FlirError::io(&dir, e))
    }

    /// The sender's delivery report for one frame.
    pub fn note_sent(&self, ok: bool, wire_bytes: u64) {
        let mut d = lock(&self.shared.diag);
        if ok {
            d.frames_sent += 1;
        } else {
            d.frames_failed += 1;
        }
        d.wire_bytes = wire_bytes;
    }
}

/// 8-bit gray, or tinted RGB, PNG of a frame.
fn encode_png(frame: &Frame, tinted: bool) -> Result<Vec<u8>> {
    let bad = |e: &dyn std::fmt::Display| FlirError::Encode(e.to_string());
    let pixels = (frame.width as usize) * (frame.height as usize);
    if frame.data.len() < pixels {
        return Err(FlirError::Encode(format!(
            "frame {} is {} bytes, short of {}x{}",
            frame.seq,
            frame.data.len(),
            frame.width,
            frame.height
        )));
    }
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, frame.width, frame.height);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let data: Vec<u8> = if tinted {
            encoder.set_color(png::ColorType::Rgb);
            frame.data[..pixels]
                .iter()
                .flat_map(|&v| INK.map(|ink| ((u16::from(v) * u16::from(ink)) / 255) as u8))
                .collect()
        } else {
            encoder.set_color(png::ColorType::Grayscale);
            frame.data[..pixels].to_vec()
        };
        let mut writer = encoder.write_header().map_err(|e| bad(&e))?;
        writer.write_image_data(&data).map_err(|e| bad(&e))?;
        writer.finish().map_err(|e| bad(&e))?;
    }
    Ok(out)
}

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Frame sequence numbers count from the wall clock (ms), so a restarted
/// manager never sends a `seq` below what the gauge last completed.
fn first_seq() -> u64 {
    (unix_now() * 1000.0) as u64
}

#[cfg(not(windows))]
mod worker {
    use super::*;

    pub(super) fn run(shared: &Shared, _tx: &watch::Sender<Option<Arc<Developed>>>) {
        lock(&shared.diag).state = FlirState::Unsupported;
        info!("flir: the nose camera needs Windows; engine idle");
    }
}

#[cfg(windows)]
mod worker {
    use std::path::Path;

    use super::*;

    use flir_pipeline::decode::{
        self, DXGI_R16_FLOAT, ROLE_CLOUD, ROLE_CLOUD_RANGE, ROLE_COLOR, ROLE_DEPTH,
    };
    use flir_pipeline::{CloudBytes, CloudParams, Layers, Pipeline, View};
    use flir_stream::grain::strength_for_sigma;
    use infinity_viewports_host::camera::CameraLink;
    use infinity_viewports_host::geo::aircraft_pose;
    use infinity_viewports_host::simvars::AircraftFeed;
    use infinity_viewports_host::video::VideoReader;
    use infinity_viewports_host::{Host, HostConfig, Sim, SimTarget, locate};
    use infinity_viewports_protocol::{
        APPLIED_FOLLOW, APPLIED_MISSING, APPLIED_PARENTED, APPLIED_PLACED, AircraftPose,
        CameraControl, MOUNT_AIRCRAFT, NOSE_CREATING, NOSE_LIVE, NOSE_REACQUIRING, NOSE_STOPPED,
    };
    use tracing::warn;

    /// Copies the viewports bridge's log ring (written inside the sim by the
    /// injected DLL) into the manager's log under target `flir::viewports`,
    /// so a tester's one log file carries both sides. The ring holds the
    /// lines since the last drain; one call per tick keeps up with it.
    fn forward_bridge_logs(shared: &Shared, sim: &Sim) {
        let lines = sim.drain_logs();
        if lines.is_empty() {
            return;
        }
        let mut timeline = lock(&shared.timeline);
        for line in lines {
            let (seq, tag, msg) = (line.seq, line.tag.as_str(), line.msg.as_str());
            timeline.sim_log(format!("{} [{seq}] {tag}: {msg}", line.level));
            match line.level {
                0 => tracing::trace!(target: "flir::viewports", seq, tag, "{msg}"),
                1 => tracing::debug!(target: "flir::viewports", seq, tag, "{msg}"),
                2 => tracing::info!(target: "flir::viewports", seq, tag, "{msg}"),
                3 => tracing::warn!(target: "flir::viewports", seq, tag, "{msg}"),
                _ => tracing::error!(target: "flir::viewports", seq, tag, "{msg}"),
            }
        }
    }

    /// The nose colour target's format and occurrence (R11G11B10, first).
    const COLOR_FORMAT: u32 = decode::DXGI_R11G11B10_FLOAT;
    const ATTACH_RETRY: Duration = Duration::from_secs(3);
    /// A bridge heartbeat that stops this long means the sim went away.
    const HEARTBEAT_LOST: Duration = Duration::from_secs(4);
    /// The longest the engine goes between looks at the sim: the camera's
    /// pose is written at least this often.
    const TICK: Duration = Duration::from_millis(8);
    /// How often the stream is looked at once its next frame is due. A look
    /// costs a copy of the stream's layers (about a millisecond), new frame
    /// or not, which is why it is not simply looked at all the time.
    const FAST_POLL: Duration = Duration::from_millis(1);
    /// How long before a frame is due the fast looks start.
    const POLL_EARLY: Duration = Duration::from_micros(2500);
    /// A gap between frames this long is not the stream's cadence (it
    /// stopped, or the sim hitched).
    const CADENCE_BREAK: Duration = Duration::from_millis(250);
    /// The cadence assumed before two frames have been seen.
    const CADENCE_GUESS: Duration = Duration::from_millis(33);
    const IDLE_POLL: Duration = Duration::from_millis(500);
    const FEET_TO_M: f64 = 0.3048;

    /// What the core's status note starts with once an engine call faulted
    /// (`ENGINE_FAULT_NOTE` in infinity-viewports' driver; keep in sync).
    const ENGINE_FAULT_NOTE: &str = "engine fault:";
    /// What the core's status note starts with once it has turned itself
    /// off for a reason a fresh injection would only repeat (`DISABLED_NOTE`
    /// in infinity-viewports' driver; keep in sync). The rest of the note
    /// says why.
    const DISABLED_NOTE: &str = "disabled:";
    /// How long a fresh session ignores a "stopped" nose view. The status
    /// block can outlive the core that wrote it, and the core just injected
    /// needs a moment to write its own: acting on the old one would take
    /// the new core straight out again.
    const STOPPED_GRACE: Duration = Duration::from_secs(2);

    /// How long to wait for a torn-down DLL to leave the sim.
    const UNLOAD_WAIT: Duration = Duration::from_secs(4);
    /// How often a running session checks the DLLs on disk for a rebuild.
    const REBUILD_CHECK: Duration = Duration::from_secs(2);
    /// How often a watched sim is checked for having exited.
    const WATCH_POLL: Duration = Duration::from_secs(1);
    /// A gauge report this recent when the sim vanished: the HUD was
    /// running (a clean exit kills the gauges first).
    const GAUGES_ALIVE: Duration = Duration::from_secs(5);

    /// A sim the DLLs went into, watched until it exits.
    struct Watch {
        pid: u32,
        /// The folders of the injected copies (their own logs are there).
        dll_dirs: Vec<PathBuf>,
        next_check: Instant,
    }

    struct Session {
        sim: Sim,
        camera: Option<CameraLink>,
        reader: Option<VideoReader>,
        streaming: bool,
        heartbeat: u64,
        heartbeat_at: Instant,
        /// When the DLLs went in (the demand clock starts here).
        since: Instant,
        /// The DLLs the copies were made from, as they were then.
        sources: Vec<(PathBuf, Option<shadow::Stamp>)>,
        next_rebuild_check: Instant,
        /// Since when the core has reported its nose view not live.
        nose_down_since: Option<Instant>,
    }

    struct Worker<'a> {
        shared: &'a Shared,
        tx: &'a watch::Sender<Option<Arc<Developed>>>,
        session: Option<Session>,
        feed: AircraftFeed,
        pipeline: Pipeline,
        next_attach: Instant,
        /// The frame-rate cap: the earliest the next frame is developed.
        next_frame: Instant,
        /// When the stream's last frame was seen, and the smoothed gap
        /// between its frames: when to look for the next one.
        cadence: Option<(Instant, Duration)>,
        seq: u64,
        fps_window: (Instant, u32),
        /// Re-injections for a lost nose view that did not bring it back.
        nose_resets: u32,
        /// A sim whose bridge stopped responding. Nothing is injected into it
        /// again: the one time the manager re-injected into such a sim
        /// (beta, 20 Nov 2026) the sim crashed to desktop seconds later.
        /// Cleared by the sim exiting (a new pid).
        quarantined: Option<(u32, Release)>,
        /// Why the core turned itself off, in its own words, for a sim
        /// quarantined as [`Release::Disabled`].
        disabled_why: String,
        watch: Option<Watch>,
        /// A gauge wanted a picture last step (for the timeline).
        was_requested: bool,
        /// The core's last nose state (for the timeline).
        last_nose: Option<u16>,
        /// Why there is no aircraft pose, as last logged (`None` while the
        /// pose is live), so the log says it once per change.
        pose_logged: Option<String>,
    }

    pub(super) fn run(shared: &Shared, tx: &watch::Sender<Option<Arc<Developed>>>) {
        let mut w = Worker {
            shared,
            tx,
            session: None,
            feed: AircraftFeed::new(),
            pipeline: Pipeline::default(),
            next_attach: Instant::now(),
            next_frame: Instant::now(),
            cadence: None,
            seq: first_seq(),
            fps_window: (Instant::now(), 0),
            nose_resets: 0,
            quarantined: None,
            disabled_why: String::new(),
            watch: None,
            was_requested: false,
            last_nose: None,
            pose_logged: None,
        };
        while !shared.stopping() {
            w.step();
        }
        // Dropped without an unload (the manager going down without its
        // exit hook): at least stop the stream.
        w.stop_stream();
        info!("flir: engine stopped");
    }

    /// Waits up to [`UNLOAD_WAIT`] for `name` to leave `pid`. True once it
    /// has (or the sim is gone).
    fn wait_gone(pid: u32, name: &str) -> bool {
        let deadline = Instant::now() + UNLOAD_WAIT;
        loop {
            match locate::loaded_module(pid, name) {
                Ok(None) | Err(_) => return true,
                Ok(Some(_)) if Instant::now() >= deadline => return false,
                Ok(Some(_)) => std::thread::sleep(Duration::from_millis(50)),
            }
        }
    }

    /// Whether two paths name the same file (the loader reports its own
    /// spelling of a path).
    fn same_file(a: &Path, b: &Path) -> bool {
        match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        }
    }

    impl Worker<'_> {
        fn set_state(&self, state: FlirState, error: Option<String>) {
            let mut d = lock(&self.shared.diag);
            d.state = state;
            d.error = error;
        }

        /// Notices a watched sim exiting and has the exit investigated
        /// (off this thread: Windows' record can take a minute to appear).
        fn check_watch(&mut self) {
            let Some(w) = self.watch.as_mut() else {
                return;
            };
            if Instant::now() < w.next_check {
                return;
            }
            w.next_check = Instant::now() + WATCH_POLL;
            let pid = w.pid;
            match locate::find_all() {
                Ok(all) if all.iter().any(|p| p.pid == pid) => return,
                Ok(_) => {}
                // Cannot tell: look again later.
                Err(_) => return,
            }
            let Some(w) = self.watch.take() else { return };
            let gauges_alive = {
                let c = lock(&self.shared.control);
                !c.demand.farewell_pending()
                    && c.demand
                        .last_report()
                        .is_some_and(|t| t.elapsed() <= GAUGES_ALIVE)
            };
            self.shared
                .note(crash::Kind::Warn, format!("sim pid {pid} exited"));
            let (timeline, sim_log) = lock(&self.shared.timeline).snapshot();
            let ctx = crash::Context {
                pid,
                vanished_at: SystemTime::now(),
                gauges_alive,
                timeline,
                sim_log,
                diag: format!("{:#?}", lock(&self.shared.diag)),
                settings: format!("{:#?}", lock(&self.shared.settings)),
                dll_dirs: w.dll_dirs,
            };
            warn!(
                pid,
                gauges_alive, "flir: the sim exited; checking whether it crashed"
            );
            let dir = self.shared.crashes_dir();
            let spawned = std::thread::Builder::new()
                .name("flir-crash".into())
                .spawn(move || {
                    crash::investigate(ctx, &dir);
                });
            if let Err(e) = spawned {
                warn!(error = %e, "flir: crash check not started");
            }
        }

        fn step(&mut self) {
            self.check_watch();
            let now = Instant::now();
            let (request, release, sources, proto) = {
                let mut c = lock(&self.shared.control);
                let asked = std::mem::take(&mut c.unload);
                let since = self.session.as_ref().map_or(now, |s| s.since);
                // Evaluated even with nothing injected, so a farewell is
                // consumed rather than left to fire after the next inject.
                let due = c.demand.release_due(since, now);
                let release = if asked {
                    Some(Release::Asked)
                } else {
                    due.filter(|_| self.session.is_some())
                };
                (
                    c.demand.request(now),
                    release,
                    c.demand.sources(now),
                    c.demand.proto(now),
                )
            };
            {
                let mut d = lock(&self.shared.diag);
                d.requested = request.is_some();
                d.sources = sources;
            }
            if request.is_some() != self.was_requested {
                self.was_requested = request.is_some();
                match &request {
                    Some(r) => self.shared.note(
                        crash::Kind::HudLowered,
                        format!("{} wants {}px", r.source, r.size),
                    ),
                    None => self.shared.note(crash::Kind::HudStowed, ""),
                }
            }
            if let Some(reason) = release {
                self.release(reason);
                lock(&self.shared.control).unloads += 1;
                self.shared.unloaded.notify_all();
                return;
            }
            let Some(report) = request else {
                self.stop_stream();
                // Nothing to develop: sleep until a report, an unload or the
                // next look at the release clock.
                let c = lock(&self.shared.control);
                let _ = self
                    .shared
                    .wake
                    .wait_timeout_while(c, IDLE_POLL, |c| !c.unload && !c.shutdown);
                return;
            };
            if self.session.is_none() && !self.attach() {
                std::thread::sleep(Duration::from_millis(200));
                return;
            }
            if self.rebuilt() {
                self.release(Release::Rebuilt);
                return;
            }
            self.tick(&report, proto);
            std::thread::sleep(self.poll_wait(Instant::now()));
        }

        /// How long to sleep before looking at the stream again: until just
        /// before its next frame is due, then briefly, so a frame is picked
        /// up within a millisecond or two of the sim publishing it.
        fn poll_wait(&self, now: Instant) -> Duration {
            poll_wait_with(self.cadence, now, (TICK, FAST_POLL, POLL_EARLY))
        }

        /// A frame arrived from the stream at `now`.
        fn note_arrival(&mut self, now: Instant) {
            self.cadence = Some(next_cadence_with(
                self.cadence,
                now,
                (CADENCE_GUESS, CADENCE_BREAK),
            ));
        }

        /// The DLLs the running copies came from changed on disk.
        fn rebuilt(&mut self) -> bool {
            let Some(s) = self.session.as_mut() else {
                return false;
            };
            if Instant::now() < s.next_rebuild_check {
                return false;
            }
            s.next_rebuild_check = Instant::now() + REBUILD_CHECK;
            s.sources
                .iter()
                .any(|(path, was)| shadow::stamp(path) != *was)
        }

        /// The sim's pid, if it is running.
        fn sim_pid(&self) -> Option<u32> {
            self.session
                .as_ref()
                .map(|s| s.sim.pid())
                .or_else(|| locate::select(None).ok().map(|p| p.pid))
        }

        /// Takes the nose view and the bridge out of the sim, in order, and
        /// confirms each is gone. Also clears out DLLs an earlier manager
        /// left behind.
        fn release(&mut self, reason: Release) {
            let pid = self.sim_pid();
            let session = self.session.take();
            // The bridge's last words (teardown, or what it saw before the
            // sim died) are still in the mapping: log them before it goes.
            if let Some(s) = &session {
                forward_bridge_logs(self.shared, &s.sim);
            }
            {
                let mut d = lock(&self.shared.diag);
                d.state = FlirState::Releasing;
                d.requested = false;
            }
            let Some(pid) = pid else {
                self.released(reason, "the sim is not running");
                return;
            };
            let core_in = matches!(locate::loaded_module(pid, dlls::CORE_DLL), Ok(Some(_)));
            let bridge_in = matches!(locate::loaded_module(pid, dlls::BRIDGE_DLL), Ok(Some(_)));
            if !core_in && !bridge_in {
                self.released(reason, "nothing was loaded");
                return;
            }
            // The session's link, or a fresh one to DLLs it does not own.
            let sim = match session {
                Some(s) => {
                    let Session {
                        sim,
                        camera,
                        reader,
                        streaming,
                        ..
                    } = s;
                    drop((camera, reader));
                    if streaming {
                        let _ = sim.stop_stream();
                    }
                    Some(sim)
                }
                None if bridge_in => Host::new(HostConfig {
                    bridge_path: PathBuf::new(),
                    bridge_sha256: None,
                    sim_path: None,
                })
                .and_then(|h| h.connect(SimTarget::Pid(pid)))
                .ok(),
                None => None,
            };

            // The core first: it erases its view on the sim's update, then
            // unloads. The bridge goes after, so nothing is left capturing a
            // view that is still being drawn.
            let core_gone = !core_in || {
                let _ = infinity_viewports_host::signal_nose_teardown(pid);
                wait_gone(pid, dlls::CORE_DLL)
            };
            // The bridge stays for the sim's lifetime: its hooks idle at the
            // cost of an atomic load, and the next attach reconnects to it. A
            // SECOND install of its hooks into a live sim hung the bridge and
            // the sim crashed (beta, 20 Nov 2026); the first install is the
            // only one that has ever been proven. Only a different build
            // takes it out — and a stalled one is never told anything, since
            // a queued teardown it acted on later would unhook mid-frame.
            let unload_bridge = bridge_in && reason == Release::Rebuilt;
            let bridge_gone = !unload_bridge || {
                match &sim {
                    Some(sim) => {
                        let _ = sim.teardown_bridge();
                    }
                    None => warn!(
                        "flir: the bridge is loaded but not answering; it stays until the sim exits"
                    ),
                }
                // Our handles to its mappings go before the wait.
                drop(sim);
                wait_gone(pid, dlls::BRIDGE_DLL)
            };
            if reason == Release::EngineFault {
                self.quarantined = Some((pid, reason));
                warn!(
                    pid,
                    "flir: an engine call faulted in this sim; FLIR disabled until the sim restarts"
                );
            } else if reason == Release::Disabled {
                self.quarantined = Some((pid, reason));
                warn!(
                    pid,
                    why = %self.disabled_why,
                    "flir: the nose camera turned itself off in this sim; FLIR disabled until the sim restarts"
                );
            } else if reason == Release::Stalled || !bridge_gone {
                self.quarantined = Some((pid, Release::Stalled));
                warn!(
                    pid,
                    "flir: the viewports bridge is stuck in this sim; FLIR disabled until the sim restarts"
                );
            }
            let outcome = match (core_gone, bridge_in && !unload_bridge, bridge_gone) {
                (false, _, true) => "the core did not unload",
                (false, _, false) => "neither DLL unloaded",
                (true, _, false) => "the bridge did not unload",
                (true, true, true) => "core unloaded; bridge left resident",
                (true, false, true) => "unloaded",
            };
            if !(core_gone && bridge_gone) {
                warn!(pid, outcome, "flir: unload incomplete");
            }
            self.released(reason, outcome);
        }

        fn released(&mut self, reason: Release, outcome: &str) {
            info!(reason = reason.describe(), outcome, "flir: released");
            self.shared.note(
                crash::Kind::Release,
                format!("{}: {outcome}", reason.describe()),
            );
            self.last_nose = None;
            self.pipeline.reset();
            self.next_attach = Instant::now();
            *lock(&self.shared.preview) = None;
            let mut d = lock(&self.shared.diag);
            d.state = FlirState::Idle;
            d.pid = None;
            d.injected = false;
            d.camera = "-".into();
            // The next session's core writes its own.
            d.camera_note.clear();
            d.stream_fps = 0.0;
            d.nose.clear();
            d.nose_losses = 0;
            d.last_release = Some(format!("{}: {outcome}", reason.describe()));
        }

        /// Attaches to the sim and injects whatever of the two DLLs it lacks,
        /// then starts the stream. False while it cannot (retried every few
        /// seconds).
        fn attach(&mut self) -> bool {
            if Instant::now() < self.next_attach {
                return false;
            }
            self.next_attach = Instant::now() + ATTACH_RETRY;
            self.set_state(FlirState::Attaching, None);
            let settings = lock(&self.shared.settings).clone();
            let paths = match dlls::resolve_both(&settings, &self.shared.app_data_dir) {
                (Ok(b), Ok(c)) => Ok((b, c)),
                (Err(e), _) | (_, Err(e)) => Err(e),
            };
            let (bridge_src, core_src) = match paths {
                Ok(p) => p,
                Err(e) => {
                    self.set_state(FlirState::Error, Some(e));
                    return false;
                }
            };
            {
                let mut d = lock(&self.shared.diag);
                d.bridge_dll = Some(bridge_src.display().to_string());
                d.core_dll = Some(core_src.display().to_string());
            }
            let Ok(proc) = locate::select(None) else {
                self.set_state(FlirState::Attaching, Some("waiting for the sim".into()));
                return false;
            };
            let pid = proc.pid;
            match self.quarantined {
                Some((q, why)) if q == pid => {
                    let what = match why {
                        Release::EngineFault => {
                            "the sim faulted while the FLIR camera was calling it"
                        }
                        Release::Disabled => "the nose camera turned itself off",
                        _ => "its bridge stopped responding",
                    };
                    // A restart does not help where the core says the sim
                    // build itself is the reason, so its words go first.
                    let message = if why == Release::Disabled {
                        format!(
                            "FLIR unavailable: {what} ({}). It stays off until the sim is restarted.",
                            self.disabled_why
                        )
                    } else {
                        format!(
                            "FLIR unavailable: {what} in this sim session. Restart the sim to use it again."
                        )
                    };
                    self.set_state(FlirState::Error, Some(message));
                    return false;
                }
                Some(_) => self.quarantined = None,
                None => {}
            }

            let root = shadow::root(&self.shared.app_data_dir);
            let staged = shadow::stage(&bridge_src, &root)
                .and_then(|b| shadow::stage(&core_src, &root).map(|c| (b, c)));
            let (bridge, core) = match staged {
                Ok(p) => p,
                Err(e) => {
                    self.set_state(FlirState::Error, Some(format!("copy the DLLs: {e}")));
                    return false;
                }
            };

            // Whatever is in the sim must be this build, or come out first.
            let loaded = |name: &str| locate::loaded_module(pid, name).ok().flatten();
            let (bridge_in, core_in) = (loaded(dlls::BRIDGE_DLL), loaded(dlls::CORE_DLL));
            let foreign = bridge_in.as_deref().is_some_and(|p| !same_file(p, &bridge))
                || core_in.as_deref().is_some_and(|p| !same_file(p, &core));
            if foreign {
                info!(pid, "flir: a different build is in the sim; swapping it");
                self.release(Release::Rebuilt);
                // Straight back here on the next step.
                self.next_attach = Instant::now();
                return false;
            }

            // From here on the sim holds (or is about to hold) our DLLs:
            // watch it until it exits.
            if self.watch.as_ref().is_none_or(|w| w.pid != pid) {
                self.watch = Some(Watch {
                    pid,
                    dll_dirs: Vec::new(),
                    next_check: Instant::now() + WATCH_POLL,
                });
            }
            if let Some(w) = self.watch.as_mut() {
                for dir in [bridge.parent(), core.parent()].into_iter().flatten() {
                    if !w.dll_dirs.iter().any(|d| d == dir) {
                        w.dll_dirs.push(dir.to_path_buf());
                    }
                }
            }
            self.shared.note(
                crash::Kind::Attach,
                format!(
                    "pid {pid}, bridge {}, core {}",
                    if bridge_in.is_some() {
                        "resident"
                    } else {
                        "injecting"
                    },
                    if core_in.is_some() {
                        "resident"
                    } else {
                        "injecting"
                    },
                ),
            );

            let host = match Host::new(HostConfig {
                bridge_path: bridge.clone(),
                bridge_sha256: None,
                sim_path: None,
            }) {
                Ok(h) => h,
                Err(e) => {
                    self.set_state(FlirState::Error, Some(e.to_string()));
                    return false;
                }
            };
            let sim = if bridge_in.is_some() {
                host.connect(SimTarget::Pid(pid))
            } else {
                host.attach(SimTarget::Pid(pid))
            };
            let sim = match sim {
                Ok(s) => s,
                Err(e) => {
                    self.set_state(FlirState::Error, Some(format!("attach: {e}")));
                    return false;
                }
            };
            // Only when absent: a second LoadLibrary of a loaded module is a
            // refcount bump, and the teardown's one FreeLibrary would then
            // leave it loaded and unhooked.
            if core_in.is_none() {
                if let Err(e) = infinity_viewports_host::inject::inject(pid, &core) {
                    self.shared
                        .note(crash::Kind::Warn, format!("inject core failed: {e}"));
                    self.set_state(FlirState::Error, Some(format!("inject core: {e}")));
                    return false;
                }
                self.shared
                    .note(crash::Kind::InjectCore, core.display().to_string());
            }
            let _ = sim.enable(true);
            if let Err(e) = sim.set_stream_source(COLOR_FORMAT, 0) {
                warn!(error = %e, "flir: set_stream_source failed");
            }
            info!(
                pid,
                reused = bridge_in.is_some(),
                bridge = %bridge.display(),
                core = %core.display(),
                "flir: attached to the sim, nose view injected"
            );
            shadow::sweep(&root, &[&bridge, &core]);
            {
                let mut d = lock(&self.shared.diag);
                d.pid = Some(pid);
                d.injected = true;
            }
            self.pipeline.reset();
            let now = Instant::now();
            self.session = Some(Session {
                sim,
                camera: None,
                reader: None,
                streaming: false,
                heartbeat: 0,
                heartbeat_at: now,
                since: now,
                sources: [bridge_src, core_src]
                    .into_iter()
                    .map(|p| {
                        let st = shadow::stamp(&p);
                        (p, st)
                    })
                    .collect(),
                next_rebuild_check: now + REBUILD_CHECK,
                nose_down_since: None,
            });
            self.set_state(FlirState::Running, None);
            true
        }

        pub(super) fn stop_stream(&mut self) {
            if let Some(s) = self.session.as_mut()
                && s.streaming
            {
                let _ = s.sim.stop_stream();
                s.streaming = false;
                info!("flir: stream stopped (no gauge asking)");
                self.shared.note(crash::Kind::StreamStop, "");
            }
            let mut d = lock(&self.shared.diag);
            if d.state == FlirState::Running {
                d.state = FlirState::Idle;
            }
        }

        /// The SimConnect pose with the configured sign corrections, on the
        /// ellipsoid: the sim's world is measured from it, `PLANE ALTITUDE`
        /// from mean sea level ([`geoid`]).
        fn pose(&self, s: &FlirSettings) -> AircraftPose {
            match self.feed.sample() {
                Some(x) => aircraft_pose(
                    x.lat_deg,
                    x.lon_deg,
                    geoid::ellipsoid_height_m(x.lat_deg, x.lon_deg, x.alt_ft * FEET_TO_M),
                    x.heading_deg,
                    if s.invert_pitch {
                        -x.pitch_deg
                    } else {
                        x.pitch_deg
                    },
                    if s.invert_bank {
                        -x.bank_deg
                    } else {
                        x.bank_deg
                    },
                ),
                None => AircraftPose::absent(),
            }
        }

        fn control(s: &FlirSettings) -> CameraControl {
            let c = &s.camera;
            CameraControl {
                mount: MOUNT_AIRCRAFT,
                right_m: c.right_m,
                up_m: c.up_m,
                forward_m: c.forward_m,
                yaw_deg: c.yaw_deg,
                pitch_deg: c.pitch_deg,
                roll_deg: 0.0,
                fov_deg: c.fov_deg,
                near_m: c.near_m,
                ..CameraControl::stock()
            }
            .sanitized()
        }

        fn tick(&mut self, report: &StateReport, proto: u32) {
            let settings = lock(&self.shared.settings).clone();
            self.feed.poll();
            let pose = self.pose(&settings);
            let sample = self.feed.sample();
            let feed_error = self.feed.error().map(str::to_string);
            let Some(s) = self.session.as_mut() else {
                return;
            };
            // Without a pose the core never places the camera ("no aircraft
            // pose; camera held" in its own log) and the HUD gets a picture
            // that is not the view ahead. The core cannot say why: the reason
            // is on this side (SimConnect.dll not found, the sim refusing
            // the session, no reading). Said once per change.
            let pose_problem = (pose.valid == 0).then(|| {
                feed_error
                    .clone()
                    .unwrap_or_else(|| "no usable SimConnect reading".to_owned())
            });
            if pose_problem != self.pose_logged {
                match &pose_problem {
                    Some(why) => {
                        warn!(%why, "flir: no aircraft pose; the camera cannot be placed");
                        self.shared
                            .note(crash::Kind::Warn, format!("no aircraft pose: {why}"));
                    }
                    None => info!("flir: aircraft pose live"),
                }
                self.pose_logged = pose_problem;
            }
            forward_bridge_logs(self.shared, &s.sim);

            // A dead bridge (sim closed or crashed) drops the session.
            if let Ok(st) = s.sim.status() {
                if st.heartbeat != s.heartbeat {
                    s.heartbeat = st.heartbeat;
                    s.heartbeat_at = Instant::now();
                }
                lock(&self.shared.diag).stream_fps = st.fps;
            }
            if s.heartbeat_at.elapsed() > HEARTBEAT_LOST {
                // The sim exited (nothing to unload), or the bridge hung:
                // take it out so the next attach injects a working one.
                warn!("flir: bridge heartbeat lost; releasing");
                self.shared.note(crash::Kind::Warn, "bridge heartbeat lost");
                self.release(Release::Stalled);
                return;
            }

            if !s.streaming {
                match s.sim.start_stream() {
                    Ok(()) => {
                        s.streaming = true;
                        info!("flir: stream started");
                        self.shared.note(crash::Kind::StreamStart, "");
                    }
                    Err(e) => {
                        lock(&self.shared.diag).error = Some(format!("start_stream: {e}"));
                        return;
                    }
                }
            }

            // Drive the camera every tick: core does not follow the aircraft
            // by itself, and a pose it stops receiving freezes it in place.
            if s.camera.is_none() {
                s.camera = s.sim.camera().ok();
            }
            let mut camera_label = None;
            let mut nose = None;
            if let Some(cam) = &s.camera {
                let _ = cam.write_control(Self::control(&settings));
                if pose.valid != 0 {
                    let _ = cam.write_pose(pose);
                }
                if let Ok(st) = cam.read_status() {
                    nose = Some((st.nose, st.nose_losses));
                    let applied = match st.applied {
                        APPLIED_FOLLOW => "follow",
                        APPLIED_PLACED => "placed",
                        APPLIED_PARENTED => "parented",
                        APPLIED_MISSING => "missing",
                        _ => "?",
                    };
                    let end = st
                        .note
                        .iter()
                        .position(|&b| b == 0)
                        .unwrap_or(st.note.len());
                    camera_label = Some((
                        applied.to_string(),
                        String::from_utf8_lossy(st.note.get(..end).unwrap_or_default())
                            .into_owned(),
                    ));
                }
            }
            // What the core says in this tick. Not the panel's copy of it
            // (below): that one is the last note read, which is an earlier
            // moment's while the block cannot be read.
            let note = camera_label
                .as_ref()
                .map(|(_, note)| note.clone())
                .unwrap_or_default();
            {
                let mut d = lock(&self.shared.diag);
                d.pose = pose.valid != 0;
                d.pose_error = if pose.valid != 0 { None } else { feed_error };
                if let Some((a, n)) = camera_label {
                    d.camera = a;
                    d.camera_note = n;
                }
                if let Some((state, losses)) = nose {
                    d.nose = match state {
                        NOSE_CREATING => "creating",
                        NOSE_LIVE => "live",
                        NOSE_REACQUIRING => "reacquiring",
                        NOSE_STOPPED => "stopped",
                        _ => "",
                    }
                    .into();
                    d.nose_losses = u32::from(losses);
                }
            }

            // The core stopped itself after an engine call faulted: the
            // engine's state is unknown, so nothing more goes into this sim
            // (`ENGINE_FAULT_NOTE` in infinity-viewports' driver).
            if note.starts_with(ENGINE_FAULT_NOTE) {
                warn!(%note, "flir: the core reports a faulted engine call; releasing");
                self.shared.note(crash::Kind::Warn, note);
                self.release(Release::EngineFault);
                return;
            }
            // The core turned itself off for a reason that holds for the
            // whole sim session (`DISABLED_NOTE` in the driver): a fresh
            // one would stop the same way, so none goes in.
            if let Some(why) = note.strip_prefix(DISABLED_NOTE) {
                self.disabled_why = why.trim().to_string();
                warn!(%note, "flir: the core turned itself off; releasing");
                self.shared.note(crash::Kind::Warn, note.clone());
                self.release(Release::Disabled);
                return;
            }

            // The core gets a lost view back by itself; if it cannot, a
            // fresh injection is the last resort. A core that stopped (torn
            // down by someone else) will not make one at all.
            if let Some((state, losses)) = nose
                && self.last_nose != Some(state)
            {
                self.last_nose = Some(state);
                self.shared.note(
                    crash::Kind::Nose,
                    format!(
                        "state {state} ({}), losses {losses}",
                        lock(&self.shared.diag).nose
                    ),
                );
            }
            if let Some((state, _)) = nose {
                let now = Instant::now();
                match state {
                    NOSE_LIVE => {
                        s.nose_down_since = None;
                        self.nose_resets = 0;
                    }
                    // Not this core's word yet ([`STOPPED_GRACE`]).
                    NOSE_STOPPED if now.duration_since(s.since) < STOPPED_GRACE => {}
                    NOSE_CREATING | NOSE_REACQUIRING | NOSE_STOPPED => {
                        let down = *s.nose_down_since.get_or_insert(now);
                        let patience = if state == NOSE_STOPPED {
                            Duration::ZERO
                        } else {
                            nose_patience(self.nose_resets)
                        };
                        if now.duration_since(down) > patience {
                            warn!(
                                state,
                                down_s = now.duration_since(down).as_secs(),
                                "flir: the nose view is not coming back; re-injecting"
                            );
                            self.shared.note(
                                crash::Kind::Warn,
                                format!("nose view not coming back (state {state}); re-injecting"),
                            );
                            self.nose_resets = self.nose_resets.saturating_add(1);
                            self.release(Release::NoseLost);
                            return;
                        }
                    }
                    // A core from before the nose report.
                    _ => {}
                }
            }

            if s.reader.is_none() {
                s.reader = s.sim.open_video().ok();
            }
            let Some(reader) = s.reader.as_mut() else {
                return;
            };
            let Some(frame) = reader.read_new() else {
                return;
            };
            let now = Instant::now();
            self.note_arrival(now);
            // The frame-rate cap. A frame a little early still goes (the
            // stream's own cadence jitters by milliseconds, and a cap equal
            // to it must not drop every other frame), and the clock is not
            // restarted by each frame, so the average holds.
            let interval = Duration::from_secs_f32(1.0 / settings.max_fps.max(1.0));
            if now + interval / 4 < self.next_frame {
                return;
            }
            self.next_frame = (self.next_frame + interval).max(now);

            let Some(depth_layer) = frame.layers.iter().find(|l| l.role == ROLE_DEPTH) else {
                return;
            };
            let (w, h) = (depth_layer.width as usize, depth_layer.height as usize);
            let colour = frame
                .layers
                .iter()
                .find(|l| l.role == ROLE_COLOR)
                .filter(|c| c.width as usize == w && c.height as usize == h)
                .map(|c| (c.format, &c.bytes[..]));
            // The sim's own cloud layer, from a capture that streams it
            // (an older one sends depth and colour only, and the clouds
            // are then looked for in the colour).
            let cloud_layer = |role: u32| {
                frame
                    .layers
                    .iter()
                    .find(|l| l.role == role && l.format == DXGI_R16_FLOAT)
                    .filter(|l| l.width as usize == w && l.height as usize == h)
                    .map(|l| &l.bytes[..])
            };
            let cloud = cloud_layer(ROLE_CLOUD)
                .zip(cloud_layer(ROLE_CLOUD_RANGE))
                .map(|(opacity, range)| CloudBytes { opacity, range });

            let started = Instant::now();
            let pose_pos = sample.map(|x| (x.lat_deg, x.lon_deg, x.alt_ft * FEET_TO_M));
            let env = env::to_wire(&report.env, pose_pos, unix_now());
            // The picture is developed without its temporal noise, which
            // goes with it as a number for whoever shows it to add.
            let mut params = settings::sensor_params(&settings.sensor, report.polarity);
            let grain = if params.noise != 0 {
                strength_for_sigma(params.noise_sigma)
            } else {
                0
            };
            params.noise_sigma = 0.0;
            self.pipeline.params = params;
            self.pipeline.clouds = CloudParams {
                enabled: settings.clouds,
                alt_m: settings.cloud_alt_m,
                ..CloudParams::default()
            };
            // Where the picture looks, as the camera was posed: a cloud is
            // then as cold as the air at its own height.
            self.pipeline.view = sample.map(|x| {
                let sign = |invert: bool| if invert { -1.0 } else { 1.0 };
                View {
                    vfov_deg: settings.camera.fov_deg,
                    pitch_deg: settings.camera.pitch_deg
                        + (sign(settings.invert_pitch) * x.pitch_deg) as f32,
                    bank_deg: (sign(settings.invert_bank) * x.bank_deg) as f32,
                }
            });
            let size = report.size.clamp(MIN_SIZE, flir_stream::MAX_SIZE) as usize;
            // Straight from the layers' bytes: only the centre square the
            // display shows is decoded at all.
            let layers = Layers {
                depth: &depth_layer.bytes,
                colour,
                cloud,
            };
            let gray = self.pipeline.develop_frame(&layers, w, h, &env, size);
            let develop_ms = started.elapsed().as_secs_f32() * 1000.0;

            self.seq = self.seq.max(first_seq()).wrapping_add(1);
            let out = Arc::new(Developed {
                frame: Frame {
                    seq: self.seq,
                    width: gray.w as u32,
                    height: gray.h as u32,
                    data: gray.data,
                },
                grain,
                proto,
            });
            *lock(&self.shared.preview) = Some(Arc::clone(&out));
            let _ = self.tx.send(Some(out));

            let (since, n) = &mut self.fps_window;
            *n += 1;
            let mut d = lock(&self.shared.diag);
            if since.elapsed() >= Duration::from_secs(1) {
                d.develop_fps = *n as f32 / since.elapsed().as_secs_f32();
                *since = Instant::now();
                *n = 0;
            }
            d.develop_ms = develop_ms;
            d.frames_developed += 1;
            d.size = size as u32;
            d.last_seq = self.seq;
            d.state = FlirState::Running;
        }
    }
}

/// How long the engine sleeps before looking at the stream again, given
/// when its last frame was seen and the gap between its frames. `longest`
/// while nothing is known or a frame is long overdue; `early` ahead of a
/// due frame the looks come every `fast`.
fn poll_wait_with(
    cadence: Option<(Instant, Duration)>,
    now: Instant,
    (longest, fast, early): (Duration, Duration, Duration),
) -> Duration {
    let Some((at, period)) = cadence else {
        return longest;
    };
    let due = at + period;
    if now + early < due {
        (due - early).saturating_duration_since(now).min(longest)
    } else if now < due + period {
        fast
    } else {
        longest
    }
}

/// The stream's cadence after a frame seen at `now`: the gaps smoothed, so
/// one late frame does not move the estimate far. `guess` before two frames
/// have been seen, and a gap of `break_after` or more is not a cadence.
fn next_cadence_with(
    cadence: Option<(Instant, Duration)>,
    now: Instant,
    (guess, break_after): (Duration, Duration),
) -> (Instant, Duration) {
    let period = match cadence {
        Some((at, period)) => {
            let gap = now.saturating_duration_since(at);
            if gap < break_after {
                (period * 3 + gap) / 4
            } else {
                period
            }
        }
        None => guess,
    };
    (now, period)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);
    const WAITS: (Duration, Duration, Duration) = (
        Duration::from_millis(8),
        Duration::from_millis(1),
        Duration::from_micros(2500),
    );

    /// The stream is left alone until just before its next frame is due,
    /// looked at every millisecond while one is due, and at the slow rate
    /// again once it is a whole frame late.
    #[test]
    fn the_stream_is_polled_fast_only_around_a_due_frame() {
        let t0 = Instant::now();
        let cadence = Some((t0, 16 * MS));
        assert_eq!(poll_wait_with(None, t0, WAITS), 8 * MS);
        // Just after a frame: the longest sleep, the camera still driven.
        assert_eq!(poll_wait_with(cadence, t0 + MS, WAITS), 8 * MS);
        // 10 ms in: sleep to 2.5 ms before the frame is due.
        assert_eq!(
            poll_wait_with(cadence, t0 + 10 * MS, WAITS),
            Duration::from_micros(3500)
        );
        for late in [14, 16, 25, 31] {
            assert_eq!(
                poll_wait_with(cadence, t0 + late * MS, WAITS),
                MS,
                "{late} ms"
            );
        }
        assert_eq!(poll_wait_with(cadence, t0 + 33 * MS, WAITS), 8 * MS);
    }

    #[test]
    fn the_cadence_follows_the_stream_and_ignores_a_stall() {
        let knobs = (33 * MS, 250 * MS);
        let t0 = Instant::now();
        let mut c = next_cadence_with(None, t0, knobs);
        assert_eq!(c, (t0, 33 * MS));
        let mut t = t0;
        for _ in 0..40 {
            t += 16 * MS;
            c = next_cadence_with(Some(c), t, knobs);
        }
        assert!(c.1 >= 16 * MS && c.1 < 17 * MS, "{:?}", c.1);
        // The sim hitching for a second does not become the cadence.
        let after = next_cadence_with(Some(c), t + Duration::from_secs(1), knobs);
        assert_eq!(after.1, c.1);
    }

    #[test]
    fn a_developed_picture_bakes_its_noise_for_those_who_show_it_whole() {
        let clean = Developed {
            frame: Frame {
                seq: 9,
                width: 64,
                height: 64,
                data: vec![128; 64 * 64],
            },
            grain: 71,
            proto: 0,
        };
        let baked = clean.baked();
        assert_eq!((baked.seq, baked.width, baked.height), (9, 64, 64));
        assert_ne!(baked.data, clean.frame.data, "noise added");
        assert!(baked.data.iter().all(|v| (120..=136).contains(v)));
        let none = Developed { grain: 0, ..clean };
        assert_eq!(none.baked(), none.frame);
    }

    #[test]
    fn previews_encode_as_png() {
        let frame = Frame {
            seq: 7,
            width: 4,
            height: 2,
            data: vec![0, 64, 128, 255, 10, 20, 30, 40],
        };
        for tinted in [false, true] {
            let png = encode_png(&frame, tinted).unwrap();
            assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        }
        let short = Frame {
            data: vec![0; 3],
            ..frame
        };
        assert!(encode_png(&short, false).is_err());
    }

    #[test]
    fn engine_starts_idle_and_stops_with_its_last_handle() {
        let dir = tempfile::tempdir().unwrap();
        let engine = FlirEngine::spawn(dir.path().to_path_buf());
        assert!(engine.preview_png(true, None).unwrap().is_none());
        let mut s = engine.settings();
        s.max_fps = 100.0;
        engine.set_settings(s, true).unwrap();
        assert_eq!(engine.settings().max_fps, 60.0);
        assert_eq!(settings::load(dir.path()).max_fps, 60.0);
        let weak = Arc::downgrade(&engine.shared);
        drop(engine);
        // The worker holds its own reference until it notices the shutdown.
        for _ in 0..200 {
            if weak.strong_count() == 0 {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the engine thread did not stop");
    }
}
