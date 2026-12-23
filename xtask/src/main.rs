// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

#![allow(clippy::print_stdout, clippy::print_stderr)]

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

type Result<T = ()> = std::result::Result<T, String>;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        ["dev", rest @ ..] => dev(rest),
        ["dist", rest @ ..] => dist(rest),
        ["efb"] => stage_efb(true),
        ["check"] => check(),
        ["frontend", command, rest @ ..] => frontend(command, rest),
        _ => {
            print_usage();
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("xtask: {e}");
            ExitCode::FAILURE
        }
    }
}

fn print_usage() {
    eprintln!(
        "usage: cargo xtask <dev | dist [--app DIR] [tauri args] | efb | check | frontend <prep|serve|build> [--dir PATH]>"
    );
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn desktop_dir() -> PathBuf {
    root().join("apps").join("desktop")
}

fn run(cmd: &mut Command) -> Result {
    let shown = format!("{cmd:?}");
    let status = cmd
        .status()
        .map_err(|e| format!("could not start {shown}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{shown} failed with {status}"))
    }
}

fn cargo() -> Command {
    Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
}

fn dev(extra: &[&str]) -> Result {
    let mut cmd = cargo();
    cmd.current_dir(desktop_dir())
        .args(["tauri", "dev"])
        .args(extra);
    embed_launch_svc(&mut cmd, false)?;
    stage_efb(false)?;
    run(&mut cmd)
}

/// `--app DIR` bundles another desktop crate built on this workspace (the
/// official app); the launch service and FLIR DLLs are staged the same way.
fn dist(extra: &[&str]) -> Result {
    let (app, extra) = match extra {
        ["--app", dir, rest @ ..] => {
            let dir = PathBuf::from(dir);
            let dir = if dir.is_absolute() {
                dir
            } else {
                root().join(dir)
            };
            (dir, rest)
        }
        rest => (desktop_dir(), rest),
    };
    if !app.join("tauri.conf.json").is_file() {
        return Err(format!("{} has no tauri.conf.json", app.display()));
    }
    let mut cmd = cargo();
    cmd.current_dir(&app).args(["tauri", "build"]).args(extra);
    embed_launch_svc(&mut cmd, true)?;
    stage_viewports()?;
    stage_efb(true)?;
    run(&mut cmd)
}

/// The FLIR nose camera's DLLs, injected into the simulator, are built in
/// the `infinity-viewports` repository (`INFINITY_VIEWPORTS_DIR`, else the
/// sibling checkout). Copies them into `resources/viewports/`, which the
/// bundle installs beside the manager. Missing DLLs only warn: the build
/// still works, and FLIR reports where it looked.
fn stage_viewports() -> Result {
    const DLLS: [&str; 2] = [
        "infinity_viewports_bridge.dll",
        "infinity_viewports_core.dll",
    ];
    if !cfg!(windows) {
        return Ok(());
    }
    let repo = std::env::var_os("INFINITY_VIEWPORTS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root().join("..").join("infinity-viewports"));
    let built = repo.join("target").join("release");
    let staged = desktop_dir().join("resources").join("viewports");
    for dll in DLLS {
        let from = built.join(dll);
        if from.is_file() {
            copy_file(&from, &staged.join(dll))?;
        } else {
            eprintln!(
                "xtask: {} not found; FLIR will be unavailable in this bundle (build infinity-viewports with --release first)",
                from.display()
            );
        }
    }
    Ok(())
}

/// The tablet EFBs, each built in its aircraft's repository: the folder the
/// manager serves it from (`FAMILIES` in `crates/app/src/efb.rs`), the
/// variable that names the checkout, and the sibling used without it. What
/// is staged here is the backup: an installed package that carries its own
/// EFB is served that one (`crates/installer/src/efb.rs`).
const EFBS: [(&str, &str, &str); 2] = [
    ("dc10", "INFINITY_EFB_DC10_DIR", "10-systems"),
    ("t38", "INFINITY_EFB_T38_DIR", "T-38C-WASM"),
];

/// Copies each EFB's `dist-mirror` into `resources/efb-static/<id>`. `build`
/// runs its `pnpm build:mirror` first: a `dist-mirror` left over from an old
/// build looks no different from a fresh one. A missing checkout only warns,
/// and that aircraft's tablets get no EFB from the bundle.
fn stage_efb(build: bool) -> Result {
    for (id, var, sibling) in EFBS {
        let repo = std::env::var_os(var)
            .map(PathBuf::from)
            .unwrap_or_else(|| root().join("..").join(sibling));
        let staged = desktop_dir().join("resources").join("efb-static").join(id);
        if build && repo.join("package.json").is_file() {
            run(pnpm().current_dir(&repo).args(["run", "build:mirror"]))?;
        }
        let dist = repo.join("dist-mirror");
        if dist.join("index.html").is_file() {
            copy_dir(&dist, &staged)?;
            prune(&staged, &dist)?;
        } else {
            eprintln!(
                "xtask: {} not found; the {id} EFB will be {} (clone {sibling} beside this repository, or set {var})",
                dist.display(),
                if staged.join("index.html").is_file() {
                    "the one staged earlier"
                } else {
                    "missing from this build"
                }
            );
        }
    }
    Ok(())
}

/// Through `cmd` on Windows, where pnpm is an `.exe` or a `.cmd` depending on
/// how it was installed.
fn pnpm() -> Command {
    if cfg!(windows) {
        let mut cmd = Command::new("cmd");
        cmd.args(["/C", "pnpm"]);
        cmd
    } else {
        Command::new("pnpm")
    }
}

/// Deletes what `from` no longer has from its copy `to`: a build's old hashed
/// assets would otherwise pile up in the bundle.
fn prune(to: &Path, from: &Path) -> Result {
    let entries = std::fs::read_dir(to).map_err(|e| format!("read {}: {e}", to.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("read {}: {e}", to.display()))?;
        let (path, source) = (entry.path(), from.join(entry.file_name()));
        let gone = if path.is_dir() {
            if source.is_dir() {
                prune(&path, &source)?;
                continue;
            }
            std::fs::remove_dir_all(&path)
        } else if source.is_file() {
            continue;
        } else {
            std::fs::remove_file(&path)
        };
        gone.map_err(|e| format!("remove {}: {e}", path.display()))?;
    }
    Ok(())
}

/// Windows: builds the launch supervisor service (`infinity-launch-svc`)
/// and points `INFINITY_LAUNCH_SVC_PREBUILT` at it, so
/// `crates/supervisor/build.rs` embeds it in the manager. Without this the
/// manager only finds the service beside its own executable. Elsewhere the
/// supervisor is systemd user units and there is nothing to build.
fn embed_launch_svc(cmd: &mut Command, release: bool) -> Result {
    if !cfg!(windows) {
        return Ok(());
    }
    let mut build = cargo();
    build
        .current_dir(root())
        .args(["build", "-p", "infinity-launch-svc"]);
    if release {
        build.arg("--release");
    }
    run(&mut build)?;
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .map(|t| if t.is_absolute() { t } else { root().join(t) })
        .unwrap_or_else(|| root().join("target"));
    let exe = target
        .join(if release { "release" } else { "debug" })
        .join("infinity-launch-svc.exe");
    if !exe.is_file() {
        return Err(format!(
            "built the launch supervisor but {} is missing",
            exe.display()
        ));
    }
    cmd.env("INFINITY_LAUNCH_SVC_PREBUILT", exe);
    Ok(())
}

fn check() -> Result {
    run(cargo()
        .current_dir(root())
        .args(["fmt", "--all", "--check"]))?;
    frontend_prep(&Frontend::locate(None)?)?;
    run(cargo().current_dir(root()).args([
        "clippy",
        "--workspace",
        "--exclude",
        "infinity-manager-ui",
        "--all-targets",
        "--",
        "-D",
        "warnings",
    ]))?;
    run(cargo().current_dir(root()).args([
        "clippy",
        "-p",
        "infinity-manager-ui",
        "-p",
        "infinity-ipc",
        "--target",
        "wasm32-unknown-unknown",
        "--",
        "-D",
        "warnings",
    ]))?;
    run(cargo().current_dir(root()).args([
        "test",
        "--workspace",
        "--exclude",
        "infinity-manager-ui",
    ]))
}

#[derive(Debug)]
struct Frontend {
    dir: PathBuf,
    workspace_root: PathBuf,
    ui_root: PathBuf,
    core_root: PathBuf,
}

impl Frontend {
    fn locate(dir: Option<&str>) -> Result<Self> {
        let dir = match dir {
            Some(d) => std::path::absolute(d).map_err(|e| format!("--dir {d}: {e}"))?,
            None => root().join("frontend"),
        };
        let manifest = dir.join("Cargo.toml");
        let output = cargo()
            .args(["metadata", "--format-version", "1", "--manifest-path"])
            .arg(&manifest)
            .output()
            .map_err(|e| format!("cargo metadata: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "cargo metadata failed: {}",
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        let meta: serde_json::Value = serde_json::from_slice(&output.stdout)
            .map_err(|e| format!("cargo metadata output: {e}"))?;
        let package_dir = |name: &str, up: usize| -> Result<PathBuf> {
            let manifest = meta["packages"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|p| p["name"] == name)
                .and_then(|p| p["manifest_path"].as_str())
                .ok_or_else(|| {
                    format!("{name} is not in the dependency graph of {}", dir.display())
                })?;
            Path::new(manifest)
                .ancestors()
                .nth(up)
                .map(Path::to_path_buf)
                .ok_or_else(|| format!("unexpected layout at {manifest}"))
        };
        Ok(Self {
            ui_root: package_dir("infinity-ui", 3)?,
            core_root: package_dir("infinity-manager-ui", 1)?,
            workspace_root: meta["workspace_root"]
                .as_str()
                .map(PathBuf::from)
                .ok_or("cargo metadata has no workspace_root")?,
            dir,
        })
    }

    fn trunk(&self) -> Command {
        let mut cmd = Command::new("trunk");
        cmd.current_dir(&self.dir).env(
            "CARGO_TARGET_DIR",
            self.workspace_root.join("target").join("frontend"),
        );
        cmd
    }
}

fn frontend(command: &str, rest: &[&str]) -> Result {
    let dir = match rest {
        [] => None,
        ["--dir", dir] => Some(*dir),
        _ => return Err(format!("unexpected arguments: {rest:?}")),
    };
    let frontend = Frontend::locate(dir)?;
    match command {
        "prep" => frontend_prep(&frontend),
        "serve" => {
            frontend_prep(&frontend)?;
            run(frontend.trunk().arg("serve"))
        }
        "build" => {
            frontend_prep(&frontend)?;
            run(frontend
                .trunk()
                .args(["build", "--release", "--cargo-profile", "wasm-release"]))
        }
        other => Err(format!("unknown frontend command {other:?}")),
    }
}

fn frontend_prep(frontend: &Frontend) -> Result {
    let out = frontend.dir.join(".generated");
    std::fs::create_dir_all(&out).map_err(|e| format!("create {}: {e}", out.display()))?;

    let js_path = |p: &Path| serde_json::Value::String(p.to_string_lossy().replace('\\', "/"));
    let js = format!(
        "// Generated by `cargo xtask frontend prep`. Do not edit.\nmodule.exports = {{ uiRoot: {}, coreRoot: {} }};\n",
        js_path(&frontend.ui_root),
        js_path(&frontend.core_root),
    );
    write_if_changed(&out.join("paths.js"), js.as_bytes())?;

    copy_file(
        &frontend.ui_root.join("style").join("infinity-ui.css"),
        &out.join("infinity-ui.css"),
    )?;
    copy_file(
        &frontend.core_root.join("style").join("app.css"),
        &out.join("app.css"),
    )?;
    if frontend.dir != frontend.core_root {
        copy_dir(&frontend.core_root.join("public"), &out.join("public"))?;
    }
    Ok(())
}

fn copy_file(from: &Path, to: &Path) -> Result {
    let bytes = std::fs::read(from).map_err(|e| format!("read {}: {e}", from.display()))?;
    write_if_changed(to, &bytes)
}

fn copy_dir(from: &Path, to: &Path) -> Result {
    std::fs::create_dir_all(to).map_err(|e| format!("create {}: {e}", to.display()))?;
    let entries = std::fs::read_dir(from).map_err(|e| format!("read {}: {e}", from.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("read {}: {e}", from.display()))?;
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            copy_file(&entry.path(), &target)?;
        }
    }
    Ok(())
}

fn write_if_changed(path: &Path, contents: &[u8]) -> Result {
    if std::fs::read(path).is_ok_and(|current| current == contents) {
        return Ok(());
    }
    std::fs::write(path, contents).map_err(|e| format!("write {}: {e}", path.display()))
}
