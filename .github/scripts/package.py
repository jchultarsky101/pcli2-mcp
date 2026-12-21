"""Build cargo-dist packages and validate the complete release before upload."""
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import zipfile

from install import install

LINUX = "x86_64-unknown-linux-gnu"
TARGETS = {LINUX, "x86_64-pc-windows-msvc", "aarch64-apple-darwin", "x86_64-apple-darwin"}
DIST = Path("target/distrib")


def archive(target):
    return "pcli2-mcp-" + target + (".zip" if "windows" in target else ".tar.xz")


def build(tag, target):
    host = target or LINUX
    suffix, exe = ("zip", "dist.exe") if "windows" in host else ("tar.xz", "dist")
    version = "v0.30.3"
    install("axodotdev/cargo-dist", version, f"cargo-dist-{host}.{suffix}", exe, "target/tools")
    command = [str(Path("target/tools") / exe), "build", f"--tag={tag}", "--output-format=json"]
    if target:
        command += ["--artifacts=local", f"--target={target}"]
    else:
        command += ["--artifacts=global"]
    manifest = json.loads(subprocess.check_output(command))
    if manifest["announcement_tag"] != tag:
        sys.exit("Unexpected version in release manifest")
    if manifest["dist_version"] != version.lstrip("v"):
        sys.exit("Unexpected cargo-dist version")
    output = Path("bundle")
    output.mkdir()
    if target:
        name = archive(target)
        for file in [name, name + ".sha256"]:
            shutil.copy(DIST / file, output)
        (output / f"{target}-dist-manifest.json").write_text(json.dumps(manifest))
    else:
        for artifact in manifest["artifacts"].values():
            artifact.pop("path", None)
        manifest.pop("upload_files", None)
        (output / "dist-manifest.json").write_text(json.dumps(manifest, indent=2))
        Path("notes.md").write_text(manifest["announcement_github_body"])
        for file in DIST.iterdir():
            if file.is_file() and not file.name.endswith("-dist-manifest.json"):
                shutil.copy(file, output)


def verify(path, tag):
    files = {archive(t) for t in TARGETS} | {"source.tar.gz"}
    expected = files | {f + ".sha256" for f in files} | {"sha256.sum", "dist-manifest.json", "sbom.spdx.json"}
    actual = {p.name for p in path.iterdir()}
    if actual != expected:
        sys.exit(f"Missing or unexpected release files: {expected ^ actual}")
    manifest = json.loads((path / "dist-manifest.json").read_text())
    if manifest["announcement_tag"] != tag or not files <= manifest["artifacts"].keys():
        sys.exit("Release manifest does not match tag or platform set")
    if not json.loads((path / "sbom.spdx.json").read_text()).get("packages"):
        sys.exit("Empty SBOM")
    sums = (path / "sha256.sum").read_text().strip().splitlines()
    if len(sums) != len(files):
        sys.exit("Unexpected number of checksums")
    for name in sorted(files):
        file = path / name
        digest = hashlib.sha256(file.read_bytes()).hexdigest()
        line = f"{digest} *{name}"
        if line not in sums or (path / (name + ".sha256")).read_text().strip() != line:
            sys.exit(f"Checksum mismatch: {name}")
        if name.endswith(".zip"):
            with zipfile.ZipFile(file) as data:
                names = data.namelist()
                if data.testzip():
                    sys.exit(f"Invalid ZIP: {name}")
            member = "pcli2-mcp.exe"
        else:
            with tarfile.open(file) as data:
                names = data.getnames()
            member = "Cargo.toml" if name == "source.tar.gz" else "pcli2-mcp"
        if not any(Path(n).name == member for n in names):
            sys.exit(f"Missing {member} in {name}")
        print(f"Verified {name}")


if __name__ == "__main__":
    if sys.argv[1] == "verify":
        verify(Path("bundle"), sys.argv[2])
    else:
        build(sys.argv[2], sys.argv[3] if len(sys.argv) > 3 else None)
