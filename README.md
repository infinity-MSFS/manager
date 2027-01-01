<p align="center">
  <img src="apps/desktop/icons/logo.png" alt="Infinity Simulations logo" width="96">
</p>

# Infinity Manager: Community Edition

Infinity Manager is the desktop companion for
[Infinity Simulations](https://infinity-simulations.com) aircraft in Microsoft
Flight Simulator 2020 and 2024. It installs and updates aircraft, configures
them, and connects their gauges to the outside world while you fly.

This repository holds the app's source: a Rust backend on
[Tauri 2](https://tauri.app) and a [Leptos](https://leptos.dev) UI compiled to
WebAssembly. We publish as much of it as we can. The parts that have to stay
private, such as store access and DRM, live in a separate repository that builds
on this one.

> [!IMPORTANT]
> **If you bought one of our aircraft, use the official manager.** The community
> edition has no account sign-in, so it cannot download or license paid
> products, and every aircraft in our catalog is currently a paid product. This
> repository is for reading, building, learning from and contributing to the
> code.

## Community and official editions

|                                                          |                   Community (this repo)                    | Official |
| -------------------------------------------------------- | :--------------------------------------------------------: | :------: |
| Install engine, configurators, gauge bridges, EFB server |                             ✅                             |    ✅    |
| SimBrief import                                          |                             ✅                             |    ✅    |
| Terrain radar, HUD FLIR and Perf tools                   |                             ✅                             |    ✅    |
| Navigraph linking                                        |               With your own API credentials                |    ✅    |
| Tablet EFB pages                                         | Server only; the pages are built in private aircraft repos |    ✅    |
| Infinity account, purchases and paid downloads           |                             ❌                             |    ✅    |

## What's inside

- **Installer**: resumable, verified downloads. The chunked "depot" format
  fetches only what changed in an update and repairs only what is damaged.
- **Configurators**: settings pages generated from a schema in the product
  catalog, with a map, flight plans, approaches and airspace.
- **Gauge bridges**: loopback WebSockets between the manager and the aircraft's
  WASM gauges.
- **EFB server**: mirrors the in-sim tablet to a real one on your network, with
  charts, weather and documents. Sharing is off by default, and tablets have to
  be paired.
- **Sim tools**: a GPU terrain radar renderer, and a nose-camera FLIR for the
  MD-10 HUD.
- **Launch supervisor**: starts the manager when an aircraft needs it, through a
  Windows service or systemd user units.

Windows is the main platform. The code also supports Linux with the simulator
running under Proton. The FLIR camera is Windows only: a Linux build does not
compile it in, and its page says so.

## Building

### Prerequisites

- [Rust](https://rustup.rs). `rust-toolchain.toml` selects the version and adds
  the WebAssembly target.
- The [Tauri 2 system dependencies](https://tauri.app/start/prerequisites/) for
  your OS.
- The Tauri CLI and [Trunk](https://trunkrs.dev):

  ```sh
  cargo install tauri-cli --version "^2" --locked
  cargo install trunk --locked
  ```

### Get the source

```sh
git clone https://github.com/infinity-MSFS/manager.git
cd manager
```

Cargo fetches our other public repositories
([infinity-terrain-radar](https://github.com/infinity-MSFS/infinity-terrain-radar),
[infinity-viewports](https://github.com/infinity-MSFS/infinity-viewports) and
[infinity-flir](https://github.com/infinity-MSFS/infinity-flir)) at the commits
pinned in `Cargo.toml`.

### Run it

```sh
cargo xtask dev
```

| Command                      | What it does                                      |
| ---------------------------- | ------------------------------------------------- |
| `cargo xtask dev`            | Runs the app with a live-reloading UI             |
| `cargo xtask dist`           | Builds release installers                         |
| `cargo xtask check`          | Checks formatting, then runs Clippy and the tests |
| `cargo xtask frontend build` | Builds only the UI                                |

Warnings about missing EFB builds are expected, because those come from private
repositories. The app still builds and runs without them. To include FLIR in a
Windows bundle, clone `infinity-viewports` beside this repository (or point
`INFINITY_VIEWPORTS_DIR` at a checkout) and build it with `--release` before
running `dist`.

## Configuration

The app reads these environment variables when it starts. All are optional.

| Variable                                                             | Purpose                                                                            |
| -------------------------------------------------------------------- | ---------------------------------------------------------------------------------- |
| `INFINITY_CATALOG_URL`                                               | Product catalog URL. Must contain `{channel}`                                      |
| `INFINITY_ARTIFACT_BASE_URL`                                         | Base URL for downloading free products. Unset by default, which disables downloads |
| `INFINITY_CHANGELOG_URL`                                             | Release notes URL. Must contain `{product}`                                        |
| `INFINITY_EFB_DOCS_URL`                                              | Base URL for EFB documents                                                         |
| `INFINITY_WORKER_BASE_URL`                                           | Server for the terrain radar database                                              |
| `INFINITY_NAVIGRAPH_CLIENT_ID`<br>`INFINITY_NAVIGRAPH_CLIENT_SECRET` | Your own Navigraph credentials. Set both to enable linking                         |
| `INFINITY_EFB_BROWSER`                                               | Path to the Chromium browser used by the EFB                                       |
| `INFINITY_MSFS_PREFIX`                                               | Wine or Proton prefix to search first (Linux)                                      |

With your own catalog and artifact server, you can use the community edition to
distribute products marked `free`. The catalog format is defined in
[`crates/ipc/src/catalog.rs`](crates/ipc/src/catalog.rs).

## Code layout

| Path                                                 | Contents                                                                          |
| ---------------------------------------------------- | --------------------------------------------------------------------------------- |
| `apps/desktop`                                       | The community app: a small `main.rs` that picks providers and starts the shell    |
| `frontend`                                           | The Leptos UI                                                                     |
| `crates/app`                                         | The desktop shell: Tauri commands, state and lifecycle                            |
| `crates/providers`                                   | Traits for identity, content and sim services, with the community implementations |
| `crates/ipc`, `crates/sim-tools-ipc`                 | Types shared by the backend and the UI                                            |
| `crates/installer`, `crates/depot`                   | Package installs and the chunked package format                                   |
| `crates/configurator`, `crates/nav-db`               | Configurator engine and navigation database queries                               |
| `crates/bridge`, `crates/link-server`                | Local connections to gauges and in-sim panels                                     |
| `crates/efb-server`                                  | Tablet EFB server                                                                 |
| `crates/sim-tools`, `crates/terrain`, `crates/flir`  | Terrain radar, FLIR and Perf tools                                                |
| `crates/navigraph`, `crates/simbrief`, `crates/auth` | Navigraph, SimBrief and OAuth clients                                             |
| `crates/supervisor`, `crates/launch-svc`             | Starting the manager on demand                                                    |
| `crates/sim-paths`, `crates/sim-watch`               | Finding the simulator and detecting when it runs                                  |
| `crates/persistence`, `crates/netdiag`               | Saved state and network diagnostics                                               |
| `xtask`                                              | Build and development commands                                                    |

### How editions plug in

The shell does not know about our store or DRM. An edition passes a `Providers`
value to `infinity_app::Builder`, and can add Tauri plugins there too. On the UI
side, `Extensions` ([`frontend/src/ext.rs`](frontend/src/ext.rs)) adds pages,
settings sections and configurator panels. The official manager uses these same
hooks, so it shares this code instead of forking it.

## Contributing

Bug reports and pull requests are welcome. Before opening a pull request:

1. Run `cargo xtask check`.
2. Avoid `unwrap`, `expect` and `panic!` outside tests, and `unsafe` in general.
   The workspace lints deny them.
3. Keep credentials and store- or DRM-specific code out of this repository. Add
   a provider or extension hook instead.

For help with a purchase, your account or an aircraft, please contact Infinity
Simulations support instead of opening an issue here.

## License

Released under the [MIT License](LICENSE-MIT). Bundled third-party components
keep their own licenses.

Infinity Manager is not affiliated with or endorsed by Microsoft, Navigraph or
SimBrief.
