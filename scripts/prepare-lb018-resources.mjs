import { spawnSync } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { parseArgs } from "node:util";

const root = resolve(import.meta.dirname, "..");
const { values } = parseArgs({ options: { "portable-resources-only": { type: "boolean" } } });
const run = (program, args) => {
  const result = spawnSync(program, args, { cwd: root, stdio: "inherit", windowsHide: true });
  if (result.status !== 0) throw new Error(`${program} ${args.join(" ")} failed (${result.status ?? "start failure"})`);
};

for (const forbidden of ["runtime/tunnel-client/cloudflared.exe", "runtime/tunnel-client/cloudflared-manifest.json"]) {
  if (existsSync(resolve(root, forbidden))) throw new Error(`forbidden final runtime payload exists: ${forbidden}`);
}
for (const required of [
  "runtime/python/python.exe",
  "runtime/coding-tools-mcp/coding_tools_mcp/__init__.py",
  "runtime/tunnel-client/tunnel-client.exe",
  "runtime-manifest.toml",
  "runtime-policy.toml",
  "LICENSE",
  "THIRD_PARTY_NOTICES.md",
]) if (!existsSync(resolve(root, required))) throw new Error(`required release payload missing: ${required}`);

const manifest = readFileSync(resolve(root, "runtime-manifest.toml"), "utf8");
if (/cloudflared|cloudflare managed/i.test(manifest)) throw new Error("runtime-manifest still advertises Cloudflare runtime");

run(process.execPath, [resolve(root, "scripts/prepare-toolbox.mjs")]);
run(process.execPath, [resolve(root, "scripts/build-tsnet-funnel.mjs")]);
const stage = resolve(root, "src-tauri/target/release-stage");
const stagedBroker = resolve(stage, "geminibridge-privileged-broker.exe");
mkdirSync(stage, { recursive: true });
// Tauri's build script requires the declared resource to exist even before
// the broker is linked. Never overwrite a valid staged broker with an empty file.
if (!existsSync(stagedBroker)) writeFileSync(stagedBroker, Buffer.alloc(0));
if (values["portable-resources-only"]) {
  console.log("LB018_PORTABLE_RESOURCES=READY broker=deferred-to-unified-build");
} else {
  run("cargo", ["build", "--manifest-path", "src-tauri/Cargo.toml", "--locked", "--release", "--bin", "geminibridge-privileged-broker"]);
  const broker = resolve(root, "src-tauri/target/release/geminibridge-privileged-broker.exe");
  if (!existsSync(broker) || statSync(broker).size === 0) throw new Error("release privileged broker was not built");
  if (!readFileSync(broker).equals(readFileSync(stagedBroker))) copyFileSync(broker, stagedBroker);
  console.log("LB018_RELEASE_RESOURCES=PASS broker=release runtime=install-root toolbox=pinned cloudflared=false");
}
