import { spawnSync } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, readFileSync, readdirSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { parseArgs } from "node:util";

const root = resolve(import.meta.dirname, "..");
const source = resolve(root, "tools/tsnet-funnel");
const { values } = parseArgs({ options: { dev: { type: "boolean" } } });
const output = resolve(root, "src-tauri/target/tsnet-bundle");
const devOutput = resolve(root, "runtime/tailscale-funnel");
const env = { ...process.env, CGO_ENABLED: "0", GOOS: "windows", GOARCH: "amd64", GOAMD64: "v1" };
const localToolchain = resolve(root, "src-tauri/target/tsnet-toolchain");
const localGo = resolve(localToolchain, "go/bin/go.exe");
if (!env.GEMINIBRIDGE_GO_EXE && existsSync(localGo)) {
  env.GEMINIBRIDGE_GO_EXE = localGo;
  env.GOCACHE ||= resolve(localToolchain, "cache");
  env.GOMODCACHE ||= resolve(localToolchain, "modules");
}
const go = env.GEMINIBRIDGE_GO_EXE || "go";
const staging = resolve(root, "src-tauri/target/tsnet-package");
mkdirSync(output, { recursive: true });
mkdirSync(staging, { recursive: true });

function run(args, capture = false) {
  const result = spawnSync(go, args, {
    cwd: source, env, windowsHide: true, encoding: "utf8",
    stdio: capture ? ["ignore", "pipe", "inherit"] : "inherit",
    maxBuffer: 16 * 1024 * 1024,
  });
  if (result.error) {
    throw new Error(`无法启动 Go（${go}）：${result.error.message}`, { cause: result.error });
  }
  if (result.status !== 0) {
    throw new Error(`构建内置 Tailscale 失败：go ${args.join(" ")}（${result.status ?? result.signal}）`);
  }
  return result.stdout;
}

function readNotices(dir) {
  return readdirSync(dir, { withFileTypes: true })
    .filter((entry) => entry.isFile() && /^(license|licence|copying|notice|patents)([-_.].*)?$/i.test(entry.name))
    .map(({ name }) => "--- " + name + " ---\n" + readFileSync(resolve(dir, name), "utf8").trimEnd() + "\n");
}

function publish(staged, destination) {
  if (existsSync(destination) && readFileSync(staged).equals(readFileSync(destination))) return;
  renameSync(staged, destination);
}

function publishDevCopy(source, staged, filename) {
  copyFileSync(source, staged);
  publish(staged, resolve(devOutput, filename));
}

function canLaunchGo() {
  const probe = spawnSync(go, ["version"], {
    cwd: source, env, windowsHide: true, stdio: "ignore",
  });
  return probe.error?.code !== "ENOENT";
}

function tryReusePrebuiltSidecar(binaryStage, noticesStage) {
  if (canLaunchGo()) return false;
  const prebuiltBinary = resolve(devOutput, "tsnet-funnel.exe");
  const prebuiltNotices = resolve(devOutput, "THIRD-PARTY-LICENSES.txt");
  if (!existsSync(prebuiltBinary) || !existsSync(prebuiltNotices)) return false;
  if (statSync(prebuiltBinary).size === 0 || statSync(prebuiltNotices).size === 0) return false;

  const binary = resolve(output, "tsnet-funnel.exe");
  const notices = resolve(output, "THIRD-PARTY-LICENSES.txt");
  copyFileSync(prebuiltBinary, binaryStage);
  copyFileSync(prebuiltNotices, noticesStage);
  publish(binaryStage, binary);
  publish(noticesStage, notices);
  process.stderr.write("[tsnet-funnel] 未检测到 Go，已复用预构建的 runtime/tailscale-funnel/tsnet-funnel.exe\n");
  console.log(binary);
  return true;
}

const binaryStage = resolve(staging, "tsnet-funnel." + process.pid + ".tmp");
const noticesStage = resolve(staging, "licenses." + process.pid + ".tmp");
try {
  if (!tryReusePrebuiltSidecar(binaryStage, noticesStage)) {
    run(["build", "-buildvcs=false", "-mod=readonly", "-trimpath", "-ldflags=-s -w", "-o", binaryStage, "."]);
    const goRoot = run(["env", "GOROOT"], true).trim();
    const entries = run([
      "list", "-buildvcs=false", "-mod=readonly", "-deps", "-f",
      "{{with .Module}}{{if not .Main}}{{.Path}}\t{{.Version}}\t{{.Dir}}{{end}}{{end}}", ".",
    ], true);
    const modules = [...new Set(entries.split(/\r?\n/).filter(Boolean))].sort();
    const licenseText = ["GeminiBridge embedded Tailscale Funnel dependencies\n",
      "=== Go standard library ===\n", ...readNotices(goRoot)];
    for (const row of modules) {
      const [name, version, directory] = row.split("\t");
      const texts = readNotices(directory);
      if (!texts.length) throw new Error("未找到 Go 模块许可证：" + name + " " + version);
      licenseText.push("=== " + name + " " + version + " ===\n", ...texts);
    }
    writeFileSync(noticesStage, licenseText.join("\n"), "utf8");
    const binary = resolve(output, "tsnet-funnel.exe");
    const notices = resolve(output, "THIRD-PARTY-LICENSES.txt");
    publish(binaryStage, binary);
    publish(noticesStage, notices);
    if (values.dev) {
      mkdirSync(devOutput, { recursive: true });
      publishDevCopy(binary, binaryStage, "tsnet-funnel.exe");
      publishDevCopy(notices, noticesStage, "THIRD-PARTY-LICENSES.txt");
    }
    console.log(binary);
  }
} finally {
  rmSync(binaryStage, { force: true });
  rmSync(noticesStage, { force: true });
}
