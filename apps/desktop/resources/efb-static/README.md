# Tablet EFBs

`cargo xtask efb` builds each aircraft's tablet EFB (`pnpm build:mirror`) and
copies it here; `cargo xtask dist` does the same before bundling, and
`cargo xtask dev` copies the last build without rebuilding it.

| Folder | Built in | Override |
| --- | --- | --- |
| `dc10/` | `../10-systems` | `INFINITY_EFB_DC10_DIR` |
| `t38/` | `../T-38C-WASM` | `INFINITY_EFB_T38_DIR` |

The manager serves the one for the aircraft in the simulator
(`crates/app/src/efb.rs`). The folders are build outputs and are not committed.
