# Embedded Tailscale Funnel runtime

Run `node scripts/build-tsnet-funnel.mjs` to stage the Windows x64 sidecar and its dependency notices in `src-tauri/target/tsnet-bundle/`. Installers and portable packages place both files in `runtime/tailscale-funnel/` beside the application.

`tauri dev` passes `--dev` to build the sidecar in this source directory. The release build uses its own staging directory so it can run while a development sidecar is active.
