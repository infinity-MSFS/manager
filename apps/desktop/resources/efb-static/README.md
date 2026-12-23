# Tablet EFBs

`cargo xtask efb` builds each aircraft's tablet EFB (`pnpm build:mirror`) and
copies it here; `cargo xtask dist` does the same before bundling, and
`cargo xtask dev` copies the last build without rebuilding it.

| Folder | Built in | Override |
| --- | --- | --- |
| `dc10/` | `../10-systems` | `INFINITY_EFB_DC10_DIR` |
| `t38/` | `../T-38C-WASM` | `INFINITY_EFB_T38_DIR` |

These are the BACKUP. An aircraft package that carries its own tablet EFB
(`Data/EFB/<folder>`, with an `efb-mirror.json` naming the mirror protocol it
speaks) is served that one once it is installed: it is the build of the EFB in
that aircraft's cockpit, and it changes with the aircraft, not with the
manager (`crates/installer/src/efb.rs`). The copy here is served for a package
that carries none, or one made for another protocol.

The manager serves the one for the aircraft in the simulator
(`crates/app/src/efb.rs`). The folders are build outputs and are not committed.
