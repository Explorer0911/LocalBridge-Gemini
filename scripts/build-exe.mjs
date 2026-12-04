import { spawnSync } from "node:child_process";
import { copyFileSync, existsSync, readFileSync, statSync } from "node:fs";
import { resolve } from "node:path";
import { parseArgs } from "node:util";

const root = resolve(import.meta.dirname, "..");
const output = resolve(root, "../Portable/GeminiWebBridge.exe");
const target = resolve(root, "src-tauri/target");
const portablePackager = resolve(root, "scripts/portable/build.py");
const prepareResources = resolve(root, "scripts/prepare-lb018-resources.mjs");
const tsc = resolve(root, "node_modules/typescript/bin/tsc");
const vite = resolve(root, "node_modules/vite/bin/vite.js");

function run(stage, program, args) {
  const started = Date.now();
  console.log("\n[build:exe] START " + stage);
  const result = spawnSync(program, args, { cwd: root, stdio: "inherit", windowsHide: true });
  if (result.error) throw new Error(stage + ": " + result.error.message);
  if (result.status !== 0) {
    throw new Error(stage + " failed (" + (result.status ?? result.signal) + ")");
  }
  console.log("[build:exe] PASS " + stage + " (" + ((Date.now() - started) / 1000).toFixed(1) + " s)");
}

function requireFile(path) {
  if (!existsSync(path) || !statSync(path).isFile() || statSync(path).size === 0)
    throw new Error("Missing or empty build artifact: " + path);
}

try {
  const { values } = parseArgs({ options: { help: { type: "boolean" } } });
  if (values.help) {
    console.log("npm run build:exe\nBuilds and verifies the Windows x64 portable application at:\n" + output);
  } else {
    if (process.platform !== "win32" || process.arch !== "x64") {
      throw new Error("Run this script with x64 Node.js on Windows.");
    }
    if (!existsSync(tsc) || !existsSync(vite)) throw new Error("Install the project's dependencies with npm ci.");
    run("Python check", "python", ["--version"]);
    run("Prepare resources", process.execPath, [prepareResources, "--portable-resources-only"]);
    run("TypeScript", process.execPath, [tsc, "-b"]);
    run("Vite", process.execPath, [vite, "build", "--config", "vite.config.ts"]);
    // Compile both binaries with the SAME feature set and profile, once.
    // This avoids compiling the large shared Rust library first for the
    // broker, then again with Tauri's custom-protocol feature.
    run("Unified Rust Release", "cargo", [
      "build", "--manifest-path", "src-tauri/Cargo.toml", "--target-dir", target,
      "--locked", "--release", "--features", "tauri/custom-protocol",
      "--bin", "localbridge", "--bin", "localbridge-privileged-broker",
    ]);
    const broker = resolve(target, "release/localbridge-privileged-broker.exe");
    const stagedBroker = resolve(target, "release-stage/localbridge-privileged-broker.exe");
    requireFile(resolve(target, "release/localbridge.exe"));
    requireFile(broker);
    if (!existsSync(stagedBroker) || !readFileSync(broker).equals(readFileSync(stagedBroker)))
      copyFileSync(broker, stagedBroker);
    requireFile(stagedBroker);
    run("Portable packaging", "python", [portablePackager, "--output", output]);
    requireFile(output);
    console.log("[build:exe] COMPLETE " + output + " (" + statSync(output).size + " bytes)");
  }
} catch (error) {
  console.error("[build:exe] ERROR " + error.message);
  process.exitCode = 1;
}
