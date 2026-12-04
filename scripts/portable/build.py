"""Package the release executable and declared Tauri resources into a single Windows EXE."""
import argparse
import json
import os
import shutil
from pathlib import Path
import subprocess
import sys
import tempfile
from zipfile import ZipFile, ZIP_DEFLATED

sys.path.insert(0, str(Path(__file__).resolve().parent))
from generate_gemini_icons import ensure_icons

root = Path(__file__).resolve().parents[2]
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--output", type=Path, default=root.parent / "Portable/GeminiWebBridge.exe")
output = parser.parse_args().output.resolve()
ensure_icons(root / "assets" / "icons", force=False)
tauri = root / "src-tauri"
config = json.loads((tauri / "tauri.conf.json").read_text(encoding="utf-8"))
release = tauri / "target/release"
resources = config["bundle"]["resources"]
sidecar_stage = next(tauri / src for src, target in resources.items()
                     if target == "runtime/tailscale-funnel/")
if not all((sidecar_stage / filename).is_file() for filename in ("tsnet-funnel.exe", "THIRD-PARTY-LICENSES.txt")):
    subprocess.run(["node", str(root / "scripts/build-tsnet-funnel.mjs")], cwd=root, check=True)
dest = output.parent
dest.mkdir(parents=True, exist_ok=True)
with tempfile.TemporaryDirectory(dir=dest) as tmp:
    archive = Path(tmp) / "payload.zip"
    with ZipFile(archive, "w", ZIP_DEFLATED, compresslevel=6) as zipfile:
        zipfile.write(release / "localbridge.exe", "GeminiWebBridge.exe")
        for src, target in resources.items():
            path = tauri / src
            if path.is_dir():
                for child in sorted(path.rglob("*")):
                    if child.is_file() and "__pycache__" not in child.parts and child.suffix != ".pyc":
                        zipfile.write(child, Path(target) / child.relative_to(path))
            else:
                zipfile.write(path, target)
    # Reject corrupted, duplicate or empty core resources before compiling
    # the launcher. A failed build must leave the previous portable EXE intact.
    with ZipFile(archive, "r") as payload:
        names = payload.namelist()
        if len(names) != len(set(names)):
            raise RuntimeError("Duplicate paths in portable payload")
        for required in ("GeminiWebBridge.exe", "localbridge-privileged-broker.exe",
                         "runtime/tailscale-funnel/tsnet-funnel.exe",
                         "runtime/tailscale-funnel/THIRD-PARTY-LICENSES.txt"):
            if payload.getinfo(required).file_size <= 0:
                raise RuntimeError(f"Empty portable payload resource: {required}")
        invalid = payload.testzip()
        if invalid is not None:
            raise RuntimeError(f"Portable ZIP CRC verification failed: {invalid}")
    print("PORTABLE_PAYLOAD_VERIFY=PASS", flush=True)
    exe = Path(tmp) / "GeminiWebBridge.exe"
    compiler = Path(os.environ["WINDIR"]) / "Microsoft.NET/Framework64/v4.0.30319/csc.exe"
    subprocess.run([str(compiler), "/nologo", "/target:winexe", "/platform:x64", "/optimize+",
                    "/reference:System.IO.Compression.dll", "/reference:System.IO.Compression.FileSystem.dll",
                    "/reference:System.Windows.Forms.dll", f"/win32icon:{root / 'assets/icons/gemini-web-bridge.ico'}",
                    f"/resource:{archive},payload.zip", f"/out:{exe}", str(Path(__file__).with_name("Launcher.cs"))],
                   check=True)
    # Copy into the delivery directory so Windows inherits its ACL instead of
    # retaining the private ACL of TemporaryDirectory across a same-volume move.
    with tempfile.NamedTemporaryFile(dir=dest, suffix=".part", delete=False) as handle:
        staged = Path(handle.name)
        with exe.open("rb") as source:
            shutil.copyfileobj(source, handle)
    try:
        staged.replace(output)
    finally:
        staged.unlink(missing_ok=True)
    print(output)
