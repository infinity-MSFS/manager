// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! Sim crash detection and the crash reports the manager shows the user.
//!
//! The FLIR's DLLs live inside the sim, so when the sim dies they are the
//! first suspect. Nearly every crash seen so far came around the HUD being
//! lowered or stowed (the nose view made, the stream started or stopped,
//! the core injected or erased), so the engine keeps a [`Timeline`] of
//! those moments and watches the pid it injected into. When that pid
//! vanishes:
//!
//! 1. Windows' own record is looked up (Application log, `Application
//!    Error` 1000 for the pid, or `Application Hang` 1002), retried for a
//!    while because Windows Error Reporting writes it after the dump.
//! 2. With no record, an exit is still treated as a crash when a HUD gauge
//!    was reporting up to the moment the sim vanished (a clean exit kills
//!    the gauges first) AND something risky happened shortly before.
//! 3. A verdict is drawn: [`CrashVerdict::Ours`] when the faulting module
//!    is one of our DLLs, [`CrashVerdict::Likely`] when the crash came
//!    within [`LIKELY_WITHIN`] of a HUD move or a view/stream change,
//!    otherwise [`CrashVerdict::Possible`].
//! 4. Everything is written to `<app data>/flir/crashes/<id>/`:
//!    `report.txt` (one file a user can send us) and `report.json` (what
//!    the UI lists). The report carries what the DLLs themselves left on
//!    disk: their breadcrumb files (what each was doing when the sim died,
//!    and any fault it saw) and the tail of their logs.
//!
//! The log text is parsed from `wevtutil`'s XML by element order, not by
//! its English rendering, so it works on any Windows language.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use infinity_sim_tools_ipc::flir::{CrashVerdict, FlirCrash};

/// How many timeline entries and in-sim log lines are kept.
const TIMELINE_CAP: usize = 400;
const SIM_LOG_CAP: usize = 400;
/// Reports kept on disk; older ones are deleted when a new one is written.
const KEEP_REPORTS: usize = 10;
/// A crash this soon after a risky moment is very probably ours.
pub const LIKELY_WITHIN: Duration = Duration::from_secs(30);
/// With no Windows record, an abrupt exit counts only this close to a
/// risky moment.
const ABRUPT_WITHIN: Duration = Duration::from_secs(90);
/// How long Windows Error Reporting gets to write its record.
const EVENT_WAIT: Duration = Duration::from_secs(90);
const EVENT_POLL: Duration = Duration::from_secs(5);
/// Lines of each DLL's own log copied into a report.
const DLL_LOG_TAIL: usize = 300;

/// What happened, for the timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A HUD started wanting a picture (lowered).
    HudLowered,
    /// No HUD wants a picture any more (stowed).
    HudStowed,
    /// A gauge said goodbye (flight ending or restarting).
    Goodbye,
    Attach,
    InjectCore,
    StreamStart,
    StreamStop,
    /// The core's nose view changed state.
    Nose,
    Release,
    Warn,
}

impl Kind {
    /// The moments that touch the sim's renderer or scene graph.
    pub fn risky(self) -> bool {
        !matches!(self, Self::Warn | Self::Goodbye)
    }

    fn label(self) -> &'static str {
        match self {
            Self::HudLowered => "HUD lowered",
            Self::HudStowed => "HUD stowed",
            Self::Goodbye => "gauge goodbye",
            Self::Attach => "attach",
            Self::InjectCore => "core injected",
            Self::StreamStart => "stream started",
            Self::StreamStop => "stream stopped",
            Self::Nose => "nose view",
            Self::Release => "release",
            Self::Warn => "warning",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub at: SystemTime,
    pub kind: Kind,
    pub detail: String,
}

/// The FLIR's recent history, kept for a crash report.
#[derive(Debug, Default)]
pub struct Timeline {
    entries: VecDeque<Entry>,
    /// In-sim (bridge) log lines as they were drained, newest last.
    sim_log: VecDeque<String>,
}

impl Timeline {
    pub fn note(&mut self, kind: Kind, detail: impl Into<String>) {
        let detail = detail.into();
        tracing::debug!(event = kind.label(), %detail, "flir: timeline");
        if self.entries.len() == TIMELINE_CAP {
            self.entries.pop_front();
        }
        self.entries.push_back(Entry {
            at: SystemTime::now(),
            kind,
            detail,
        });
    }

    pub fn sim_log(&mut self, line: String) {
        if self.sim_log.len() == SIM_LOG_CAP {
            self.sim_log.pop_front();
        }
        self.sim_log.push_back(line);
    }

    pub fn snapshot(&self) -> (Vec<Entry>, Vec<String>) {
        (
            self.entries.iter().cloned().collect(),
            self.sim_log.iter().cloned().collect(),
        )
    }
}

/// What the engine knew when the sim vanished.
#[derive(Debug, Clone)]
pub struct Context {
    pub pid: u32,
    pub vanished_at: SystemTime,
    /// A gauge was reporting right up to the end (no clean shutdown).
    pub gauges_alive: bool,
    pub timeline: Vec<Entry>,
    pub sim_log: Vec<String>,
    /// The engine's diagnostics, as text.
    pub diag: String,
    pub settings: String,
    /// Folders the injected DLLs (and their own logs) were in.
    pub dll_dirs: Vec<PathBuf>,
}

/// Windows' record of the crash.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WinRecord {
    /// 1000 (crash) or 1002 (hang).
    pub event_id: u32,
    pub module: Option<String>,
    pub module_version: Option<String>,
    pub exception: Option<String>,
    pub offset: Option<String>,
    pub app_version: Option<String>,
    /// The record's XML, as Windows gave it.
    pub raw: String,
}

pub fn crashes_dir(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join("flir").join("crashes")
}

fn unix(t: SystemTime) -> f64 {
    t.duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Whether the sim vanished as the HUD moved or the view changed, and the
/// most recent risky entry.
fn last_risky(ctx: &Context) -> Option<(&Entry, Duration)> {
    ctx.timeline.iter().rev().find(|e| e.kind.risky()).map(|e| {
        let ago = ctx.vanished_at.duration_since(e.at).unwrap_or_default();
        (e, ago)
    })
}

fn last_hud_move(ctx: &Context) -> Option<Duration> {
    ctx.timeline
        .iter()
        .rev()
        .find(|e| matches!(e.kind, Kind::HudLowered | Kind::HudStowed))
        .map(|e| ctx.vanished_at.duration_since(e.at).unwrap_or_default())
}

pub fn is_our_module(module: &str) -> bool {
    module.to_ascii_lowercase().contains("infinity_viewports")
}

/// The verdict and a sentence explaining it, or `None` when this looks like
/// an ordinary exit.
pub fn judge(ctx: &Context, record: Option<&WinRecord>) -> Option<(CrashVerdict, String)> {
    let risky = last_risky(ctx);
    let near = |within: Duration| risky.as_ref().is_some_and(|(_, ago)| *ago <= within);
    let moment = risky
        .as_ref()
        .map(|(e, ago)| format!("{:.0} s after \"{}\"", ago.as_secs_f32(), e.kind.label()))
        .unwrap_or_else(|| "with no FLIR activity recorded".into());

    match record {
        Some(r) if r.module.as_deref().is_some_and(is_our_module) => Some((
            CrashVerdict::Ours,
            format!(
                "The sim crashed inside the FLIR camera ({}), {moment}.",
                r.module.as_deref().unwrap_or_default()
            ),
        )),
        Some(r) => {
            let what = if r.event_id == 1002 {
                "stopped responding".to_string()
            } else {
                format!(
                    "crashed in {}",
                    r.module.as_deref().unwrap_or("an unknown module")
                )
            };
            if near(LIKELY_WITHIN) {
                Some((
                    CrashVerdict::Likely,
                    format!("The sim {what} {moment}: very probably the FLIR."),
                ))
            } else {
                Some((
                    CrashVerdict::Possible,
                    format!("The sim {what} while the FLIR was loaded ({moment})."),
                ))
            }
        }
        None if ctx.gauges_alive && near(ABRUPT_WITHIN) => Some((
            if near(LIKELY_WITHIN) {
                CrashVerdict::Likely
            } else {
                CrashVerdict::Possible
            },
            format!("The sim closed abruptly with the HUD running, {moment}."),
        )),
        None => None,
    }
}

/// Text from `wevtutil`; `None` if it could not be run.
#[cfg(windows)]
fn wevtutil(query: &str) -> Option<String> {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = std::process::Command::new("wevtutil")
        .args(["qe", "Application", "/rd:true", "/c:20", "/f:xml"])
        .arg(format!("/q:{query}"))
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(not(windows))]
fn wevtutil(_query: &str) -> Option<String> {
    None
}

/// `<Data ...>value</Data>` values in order, with their `Name` if any.
fn event_data(xml: &str) -> Vec<(Option<String>, String)> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<Data") {
        rest = &rest[start + 5..];
        let Some(close) = rest.find('>') else { break };
        let attrs = &rest[..close];
        if attrs.ends_with('/') {
            out.push((attr(attrs, "Name"), String::new()));
            rest = &rest[close + 1..];
            continue;
        }
        let body = &rest[close + 1..];
        let Some(end) = body.find("</Data>") else {
            break;
        };
        out.push((attr(attrs, "Name"), unescape(&body[..end])));
        rest = &body[end..];
    }
    out
}

fn attr(attrs: &str, name: &str) -> Option<String> {
    let at = attrs.find(&format!("{name}="))? + name.len() + 1;
    let quote = attrs[at..].chars().next()?;
    let tail = &attrs[at + 1..];
    let end = tail.find(quote)?;
    Some(tail[..end].to_string())
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn event_id(xml: &str) -> Option<u32> {
    let at = xml.find("<EventID")?;
    let body = &xml[at..];
    let start = body.find('>')? + 1;
    let end = body.find("</EventID>")?;
    body.get(start..end)?.trim().parse().ok()
}

/// Parses a hex pid as Windows writes it (`0x1a2b` or `1a2b`).
fn hex_pid(s: &str) -> Option<u32> {
    let s = s.trim();
    let s = s
        .strip_prefix("0x")
        .or_else(|| s.strip_prefix("0X"))
        .unwrap_or(s);
    u32::from_str_radix(s, 16).ok()
}

/// One `<Event>` of `wevtutil`'s output, as a record for `pid` if it is one.
pub fn parse_event(xml: &str, pid: u32) -> Option<WinRecord> {
    let id = event_id(xml)?;
    let data = event_data(xml);
    let named = |n: &str| {
        data.iter()
            .find(|(k, _)| k.as_deref() == Some(n))
            .map(|(_, v)| v.clone())
    };
    let nth = |i: usize| data.get(i).map(|(_, v)| v.clone());
    let pick = |n: &str, i: usize| named(n).or_else(|| nth(i)).filter(|v| !v.is_empty());
    match id {
        // Application Error: AppName, AppVersion, AppTimeStamp, ModuleName,
        // ModuleVersion, ModuleTimeStamp, ExceptionCode, FaultingOffset,
        // ProcessId, ...
        1000 => {
            let app = pick("AppName", 0)?;
            if !app.to_ascii_lowercase().starts_with("flightsimulator") {
                return None;
            }
            if hex_pid(&pick("ProcessId", 8)?)? != pid {
                return None;
            }
            Some(WinRecord {
                event_id: id,
                app_version: pick("AppVersion", 1),
                module: pick("ModuleName", 3),
                module_version: pick("ModuleVersion", 4),
                exception: pick("ExceptionCode", 6).map(|c| {
                    let c = c.trim_start_matches("0x");
                    let name = exception_name(c);
                    format!(
                        "0x{c}{}",
                        name.map(|n| format!(" ({n})")).unwrap_or_default()
                    )
                }),
                offset: pick("FaultingOffset", 7),
                raw: xml.to_string(),
            })
        }
        // Application Hang: Program, Version, ProcessID, ...
        1002 => {
            let app = nth(0)?;
            if !app.to_ascii_lowercase().starts_with("flightsimulator") {
                return None;
            }
            if hex_pid(&nth(2)?)? != pid {
                return None;
            }
            Some(WinRecord {
                event_id: id,
                app_version: nth(1),
                raw: xml.to_string(),
                ..WinRecord::default()
            })
        }
        _ => None,
    }
}

fn exception_name(code: &str) -> Option<&'static str> {
    Some(match code.to_ascii_lowercase().as_str() {
        "c0000005" => "access violation",
        "c0000409" => "fail-fast / stack buffer overrun",
        "c00000fd" => "stack overflow",
        "c000001d" => "illegal instruction",
        "c0000374" => "heap corruption",
        "80000003" => "breakpoint",
        "e06d7363" => "C++ exception",
        "887a0005" => "GPU device removed",
        "887a0006" => "GPU hung",
        "887a0007" => "GPU device reset",
        _ => return None,
    })
}

/// Windows' record for `pid`, waiting for Error Reporting to write it.
pub fn find_record(pid: u32, wait: Duration) -> Option<WinRecord> {
    // Crash or hang records of the last 15 minutes.
    let query = "*[System[(EventID=1000 or EventID=1002) and TimeCreated[timediff(@SystemTime) <= 900000]]]";
    let deadline = std::time::Instant::now() + wait;
    loop {
        if let Some(xml) = wevtutil(query) {
            let found = xml
                .split("</Event>")
                .filter_map(|e| parse_event(e, pid))
                .next();
            if found.is_some() {
                return found;
            }
        } else {
            tracing::debug!("flir: the event log could not be read");
            return None;
        }
        if std::time::Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(EVENT_POLL);
    }
}

/// The DLLs whose files a report collects, as they name them
/// (`infinity_viewports_<component>.log` and `.crumbs`).
const COMPONENTS: [&str; 2] = ["core", "bridge"];

/// A DLL's breadcrumb file for sim `pid`, with each section's lines put
/// back in the order they were written. `None` when the file is another
/// sim run's.
///
/// The file is fixed-width text: a line naming the run (`... in pid <pid>
/// started ...`), a line placing the modules, then three rings under `==`
/// titles (faults, events, per-frame calls). A ring overwrites its oldest
/// line, so its lines are out of order on disk; each starts with a sequence
/// number shared by all three.
pub fn read_crumbs(text: &str, pid: u32) -> Option<String> {
    let mut lines = text.lines().map(str::trim_end);
    let header = lines.next()?;
    if !header.contains(&format!(" in pid {pid} ")) {
        return None;
    }
    let seq = |line: &str| {
        line.split(' ')
            .next()
            .and_then(|n| n.parse::<u64>().ok())
            .unwrap_or(u64::MAX)
    };
    let mut out = header.to_string();
    let mut ring: Vec<&str> = Vec::new();
    let flush = |ring: &mut Vec<&str>, out: &mut String| {
        ring.sort_by_key(|line| seq(line));
        for line in ring.drain(..) {
            out.push('\n');
            out.push_str(line);
        }
    };
    for line in lines.filter(|l| !l.is_empty()) {
        if line.starts_with("== ") {
            flush(&mut ring, &mut out);
            out.push('\n');
            out.push_str(line);
        } else {
            ring.push(line);
        }
    }
    flush(&mut ring, &mut out);
    Some(out)
}

/// The breadcrumbs each DLL in `dirs` left for sim `pid`, as report
/// sections. A sim started since may have moved the file aside
/// (`.prev.crumbs`), so both are looked at.
fn crumb_sections(dirs: &[PathBuf], pid: u32) -> String {
    let mut s = String::new();
    for dir in dirs {
        for component in COMPONENTS {
            for ext in ["crumbs", "prev.crumbs"] {
                let path = dir.join(format!("infinity_viewports_{component}.{ext}"));
                let Ok(bytes) = std::fs::read(&path) else {
                    continue;
                };
                if let Some(crumbs) = read_crumbs(&String::from_utf8_lossy(&bytes), pid) {
                    let _ = writeln!(s, "\n-- breadcrumbs: {} --\n{crumbs}", path.display());
                    break;
                }
            }
        }
    }
    s
}

fn tail(path: &Path, lines: usize) -> Option<String> {
    let text = std::fs::read(path).ok()?;
    let text = String::from_utf8_lossy(&text);
    let all: Vec<&str> = text.lines().collect();
    Some(all[all.len().saturating_sub(lines)..].join("\n"))
}

fn stamp_utc(t: SystemTime) -> String {
    let secs = t
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (days, rem) = (secs / 86_400, secs % 86_400);
    let (y, m, d) = civil_from_days(days as i64);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02} UTC",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (era * 400 + yoe + i64::from(m <= 2), m, d)
}

/// The text a user sends us.
pub fn render(ctx: &Context, record: Option<&WinRecord>, crash: &FlirCrash) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "Infinity Manager FLIR crash report");
    let _ = writeln!(s, "==================================");
    let _ = writeln!(s, "manager      {}", env!("CARGO_PKG_VERSION"));
    let _ = writeln!(s, "sim exited   {}", stamp_utc(ctx.vanished_at));
    let _ = writeln!(s, "sim pid      {}", ctx.pid);
    let _ = writeln!(s, "verdict      {:?}: {}", crash.verdict, crash.headline);
    let _ = writeln!(s, "HUD running  {}", ctx.gauges_alive);
    if let Some(r) = record {
        let _ = writeln!(s, "\n-- Windows record (event {}) --", r.event_id);
        let field = |s: &mut String, k: &str, v: &Option<String>| {
            if let Some(v) = v {
                let _ = writeln!(s, "{k:<13}{v}");
            }
        };
        field(&mut s, "sim version", &r.app_version);
        field(&mut s, "module", &r.module);
        field(&mut s, "module ver", &r.module_version);
        field(&mut s, "exception", &r.exception);
        field(&mut s, "offset", &r.offset);
    } else {
        let _ = writeln!(s, "\n-- no Windows crash record was found --");
    }

    let _ = writeln!(s, "\n-- FLIR timeline (seconds before the sim exited) --");
    for e in &ctx.timeline {
        let ago = ctx
            .vanished_at
            .duration_since(e.at)
            .unwrap_or_default()
            .as_secs_f32();
        let _ = writeln!(s, "-{ago:>8.2}  {:<15} {}", e.kind.label(), e.detail);
    }

    // What each DLL was doing inside the sim, up to its last instruction.
    let crumbs = crumb_sections(&ctx.dll_dirs, ctx.pid);
    if crumbs.is_empty() {
        let _ = writeln!(s, "\n-- no breadcrumb file was found for this sim --");
    } else {
        s.push_str(&crumbs);
    }

    let _ = writeln!(s, "\n-- engine state at exit --\n{}", ctx.diag);
    let _ = writeln!(s, "\n-- settings --\n{}", ctx.settings);

    let _ = writeln!(s, "\n-- in-sim log (bridge, as forwarded) --");
    for l in &ctx.sim_log {
        let _ = writeln!(s, "{l}");
    }
    for dir in &ctx.dll_dirs {
        for component in COMPONENTS {
            let path = dir.join(format!("infinity_viewports_{component}.log"));
            if let Some(t) = tail(&path, DLL_LOG_TAIL) {
                let _ = writeln!(
                    s,
                    "\n-- {} (last {DLL_LOG_TAIL} lines) --\n{t}",
                    path.display()
                );
            }
        }
    }
    if let Some(r) = record {
        let _ = writeln!(s, "\n-- Windows record (raw) --\n{}", r.raw.trim());
    }
    s
}

/// Looks for Windows' record, judges, and writes a report if this was a
/// crash. Blocking (waits on Error Reporting): run it on its own thread.
pub fn investigate(ctx: Context, dir: &Path) -> Option<FlirCrash> {
    let record = find_record(ctx.pid, EVENT_WAIT);
    let Some((verdict, headline)) = judge(&ctx, record.as_ref()) else {
        tracing::info!(pid = ctx.pid, "flir: the sim exited cleanly");
        return None;
    };
    let last_action = last_risky(&ctx)
        .map(|(e, ago)| format!("{} ({:.0} s before)", e.kind.label(), ago.as_secs_f32()));
    let id = format!("{}-{}", unix(ctx.vanished_at) as u64, ctx.pid);
    let folder = dir.join(&id);
    let crash = FlirCrash {
        id: id.clone(),
        at_unix: unix(ctx.vanished_at),
        pid: ctx.pid,
        verdict,
        headline,
        since_hud_s: last_hud_move(&ctx).map(|d| d.as_secs_f32()),
        last_action,
        module: record.as_ref().and_then(|r| r.module.clone()),
        exception: record.as_ref().and_then(|r| r.exception.clone()),
        folder: folder.display().to_string(),
        dismissed: false,
    };
    tracing::error!(
        pid = ctx.pid,
        verdict = ?crash.verdict,
        module = ?crash.module,
        exception = ?crash.exception,
        "flir: the sim crashed: {}",
        crash.headline
    );
    let text = render(&ctx, record.as_ref(), &crash);
    let written = std::fs::create_dir_all(&folder)
        .and_then(|()| std::fs::write(folder.join("report.txt"), text))
        .and_then(|()| {
            let json = serde_json::to_vec_pretty(&crash).map_err(std::io::Error::other)?;
            std::fs::write(folder.join("report.json"), json)
        });
    if let Err(e) = written {
        tracing::warn!(error = %e, folder = %folder.display(), "flir: crash report not saved");
    }
    prune(dir);
    Some(crash)
}

/// The saved reports, newest first.
pub fn list(dir: &Path) -> Vec<FlirCrash> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<FlirCrash> = entries
        .flatten()
        .filter_map(|e| std::fs::read(e.path().join("report.json")).ok())
        .filter_map(|b| serde_json::from_slice(&b).ok())
        .collect();
    out.sort_by(|a, b| b.at_unix.total_cmp(&a.at_unix));
    out
}

/// A report's folder, refusing ids that would leave `dir`.
pub fn folder(dir: &Path, id: &str) -> Option<PathBuf> {
    let ok = !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    ok.then(|| dir.join(id)).filter(|p| p.is_dir())
}

pub fn text(dir: &Path, id: &str) -> Option<String> {
    std::fs::read_to_string(folder(dir, id)?.join("report.txt")).ok()
}

pub fn dismiss(dir: &Path, id: &str) -> std::io::Result<()> {
    let Some(f) = folder(dir, id) else {
        return Ok(());
    };
    let path = f.join("report.json");
    let mut crash: FlirCrash =
        serde_json::from_slice(&std::fs::read(&path)?).map_err(std::io::Error::other)?;
    crash.dismissed = true;
    std::fs::write(
        &path,
        serde_json::to_vec_pretty(&crash).map_err(std::io::Error::other)?,
    )
}

fn prune(dir: &Path) {
    for old in list(dir).into_iter().skip(KEEP_REPORTS) {
        if let Some(f) = folder(dir, &old.id) {
            let _ = std::fs::remove_dir_all(f);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CRASH_XML: &str = "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'><System><Provider Name='Application Error'/><EventID Qualifiers='0'>1000</EventID></System><EventData><Data Name='AppName'>FlightSimulator2024.exe</Data><Data Name='AppVersion'>1.4.20.0</Data><Data Name='AppTimeStamp'>00000000</Data><Data Name='ModuleName'>infinity_viewports_core.dll</Data><Data Name='ModuleVersion'>0.0.0.0</Data><Data Name='ModuleTimeStamp'>6750a1b2</Data><Data Name='ExceptionCode'>c0000005</Data><Data Name='FaultingOffset'>0000000000012abc</Data><Data Name='ProcessId'>0x1a2b</Data></EventData></Event>";

    fn ctx(gauges_alive: bool, ago: &[(Kind, u64)]) -> Context {
        let now = SystemTime::now();
        Context {
            pid: 0x1a2b,
            vanished_at: now,
            gauges_alive,
            timeline: ago
                .iter()
                .map(|&(kind, s)| Entry {
                    at: now - Duration::from_secs(s),
                    kind,
                    detail: String::new(),
                })
                .collect(),
            sim_log: Vec::new(),
            diag: String::new(),
            settings: String::new(),
            dll_dirs: Vec::new(),
        }
    }

    #[test]
    fn breadcrumbs_are_read_back_in_order_and_only_for_their_sim() {
        // As the DLL writes it: fixed-width lines, rings out of order once
        // they have wrapped, unused slots blank.
        let pad = |l: &str| format!("{l:<159}\n");
        let file: String = [
            "infinity-viewports core 0.1.0+abc in pid 6699 started 2026-12-09 20:00:00 UTC",
            "modules own=0x7ff800000000+0x6f000 exe=0x7ff600000000+0x9000000",
            "== faults ==",
            "00000012 20:00:05.120 t4242   0xc0000005 access violation at exe+0x1216b40 reading 0x18",
            "",
            "== events ==",
            "00000009 20:00:05.100 t4242   engine erase_entry(0x1f0, 0x2)",
            "00000003 20:00:01.000 t4242   INFO phase ready -> live (1024x576)",
            "== hot ==",
            "00000011 20:00:05.119 t4242   engine update_view(0x2a0)",
            "00000010 20:00:05.119 t4242   engine set_fov(0x2b0)",
        ]
        .iter()
        .map(|l| pad(l))
        .collect();

        let read = read_crumbs(&file, 6699).unwrap();
        let lines: Vec<&str> = read.lines().collect();
        assert_eq!(lines.len(), 10, "blank slots are dropped");
        assert!(lines[0].starts_with("infinity-viewports core"));
        assert!(lines.iter().all(|l| !l.ends_with(' ')));
        let at = |needle: &str| lines.iter().position(|l| l.contains(needle)).unwrap();
        assert!(at("== faults ==") < at("access violation"));
        assert!(at("phase ready -> live") < at("erase_entry"));
        assert!(at("set_fov") < at("update_view"));

        assert_eq!(read_crumbs(&file, 669), None, "another sim's file");
        assert_eq!(read_crumbs("", 6699), None);
    }

    #[test]
    fn parses_a_crash_record_for_the_pid() {
        let r = parse_event(CRASH_XML, 0x1a2b).unwrap();
        assert_eq!(r.event_id, 1000);
        assert_eq!(r.module.as_deref(), Some("infinity_viewports_core.dll"));
        assert_eq!(
            r.exception.as_deref(),
            Some("0xc0000005 (access violation)")
        );
        assert_eq!(r.offset.as_deref(), Some("0000000000012abc"));
        assert!(parse_event(CRASH_XML, 7).is_none(), "another pid");
    }

    #[test]
    fn parses_unnamed_data_by_position() {
        let xml = CRASH_XML.replace(" Name='", " X='");
        let r = parse_event(&xml, 0x1a2b).unwrap();
        assert_eq!(r.module.as_deref(), Some("infinity_viewports_core.dll"));
    }

    #[test]
    fn our_module_is_ours_whenever() {
        let r = parse_event(CRASH_XML, 0x1a2b).unwrap();
        let (v, _) = judge(&ctx(false, &[(Kind::HudLowered, 3600)]), Some(&r)).unwrap();
        assert_eq!(v, CrashVerdict::Ours);
    }

    #[test]
    fn a_crash_right_after_lowering_the_hud_is_likely() {
        let r = WinRecord {
            event_id: 1000,
            module: Some("d3d12core.dll".into()),
            ..WinRecord::default()
        };
        let (v, why) = judge(&ctx(true, &[(Kind::HudLowered, 4)]), Some(&r)).unwrap();
        assert_eq!(v, CrashVerdict::Likely);
        assert!(why.contains("HUD lowered"), "{why}");
        let (v, _) = judge(&ctx(true, &[(Kind::HudLowered, 600)]), Some(&r)).unwrap();
        assert_eq!(v, CrashVerdict::Possible);
    }

    #[test]
    fn a_clean_exit_is_not_a_crash() {
        assert!(judge(&ctx(false, &[(Kind::HudLowered, 5)]), None).is_none());
        assert!(judge(&ctx(true, &[(Kind::HudLowered, 900)]), None).is_none());
        let (v, _) = judge(&ctx(true, &[(Kind::StreamStart, 5)]), None).unwrap();
        assert_eq!(v, CrashVerdict::Likely);
    }

    #[test]
    fn reports_round_trip_and_prune() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = ctx(true, &[(Kind::HudLowered, 2)]);
        for i in 0..(KEEP_REPORTS as u64 + 2) {
            c.vanished_at = UNIX_EPOCH + Duration::from_secs(1_000 + i);
            c.timeline[0].at = c.vanished_at - Duration::from_secs(2);
            // No event log in tests: decided by the abrupt-exit rule.
            let ctx = c.clone();
            let crash = {
                let (verdict, headline) = judge(&ctx, None).unwrap();
                let id = format!("{}-{}", 1_000 + i, ctx.pid);
                let folder = dir.path().join(&id);
                std::fs::create_dir_all(&folder).unwrap();
                let crash = FlirCrash {
                    id,
                    at_unix: unix(ctx.vanished_at),
                    pid: ctx.pid,
                    verdict,
                    headline,
                    since_hud_s: None,
                    last_action: None,
                    module: None,
                    exception: None,
                    folder: folder.display().to_string(),
                    dismissed: false,
                };
                std::fs::write(folder.join("report.txt"), render(&ctx, None, &crash)).unwrap();
                std::fs::write(
                    folder.join("report.json"),
                    serde_json::to_vec(&crash).unwrap(),
                )
                .unwrap();
                crash
            };
            prune(dir.path());
            assert!(text(dir.path(), &crash.id).unwrap().contains("HUD lowered"));
        }
        let all = list(dir.path());
        assert_eq!(all.len(), KEEP_REPORTS);
        dismiss(dir.path(), &all[0].id).unwrap();
        assert!(list(dir.path())[0].dismissed);
        assert!(folder(dir.path(), "../x").is_none());
    }

    #[test]
    fn dates_render() {
        assert_eq!(stamp_utc(UNIX_EPOCH), "1970-01-01 00:00:00 UTC");
        assert_eq!(
            stamp_utc(UNIX_EPOCH + Duration::from_secs(1_796_774_400)),
            "2026-12-09 00:00:00 UTC"
        );
    }
}
