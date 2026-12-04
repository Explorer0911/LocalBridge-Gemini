"""Package the release executable and declared Tauri resources into a single Windows EXE."""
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
ensure_icons(root / "assets" / "icons", force=False)
tauri = root / "src-tauri"
config = json.loads((tauri / "tauri.conf.json").read_text(encoding="utf-8"))
release = tauri / "target/release"
dest = root.parent / "Portable"
dest.mkdir(exist_ok=True)
with tempfile.TemporaryDirectory(dir=dest) as tmp:
    archive = Path(tmp) / "payload.zip"
    with ZipFile(archive, "w", ZIP_DEFLATED, compresslevel=6) as zipfile:
        zipfile.write(release / "localbridge.exe", "GeminiWebBridgeHost.exe")
        for src, target in config["bundle"]["resources"].items():
            path = tauri / src
            if path.is_dir():
                for child in sorted(path.rglob("*")):
                    if child.is_file() and "__pycache__" not in child.parts and child.suffix != ".pyc":
                        zipfile.write(child, Path(target) / child.relative_to(path))
            else:
                zipfile.write(path, target)
    exe = Path(tmp) / "GeminiWebBridge-Portable.exe"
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
        staged.replace(dest / exe.name)
    finally:
        staged.unlink(missing_ok=True)
    print(dest / exe.name)
