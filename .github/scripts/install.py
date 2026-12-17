"""Install one executable from a digest-verified GitHub release archive."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile
import zipfile


def install(repo, tag, asset, binary, destination, digest=None):
    endpoint = "latest" if tag == "latest" else f"tags/{tag}"
    release = json.loads(subprocess.check_output(
        ["gh", "api", f"repos/{repo}/releases/{endpoint}"]))
    item, = [a for a in release["assets"] if a["name"] == asset]
    with tempfile.TemporaryDirectory() as tmp:
        archive = Path(tmp) / asset
        subprocess.run(["gh", "release", "download", release["tag_name"],
                        "-R", repo, "-p", asset, "-D", tmp], check=True)
        if (digest or item.get("digest")) != "sha256:" + hashlib.sha256(archive.read_bytes()).hexdigest():
            sys.exit(f"Missing or incorrect digest for {asset}")
        dest = Path(destination) / binary
        dest.parent.mkdir(parents=True, exist_ok=True)
        with (zipfile.ZipFile(archive) if asset.endswith(".zip") else tarfile.open(archive)) as data:
            zipped = isinstance(data, zipfile.ZipFile)
            names = data.namelist() if zipped else data.getnames()
            member, = [n for n in names if Path(n).name == binary]
            with (data.open(member) if zipped else data.extractfile(member)) as src, dest.open("wb") as out:
                shutil.copyfileobj(src, out)
        dest.chmod(0o755)
        print(f"Installed {repo} {release['tag_name']}")
        if os.getenv("GITHUB_PATH"):
            with open(os.environ["GITHUB_PATH"], "a", encoding="utf-8") as path:
                print(dest.parent.resolve(), file=path)


if __name__ == "__main__":
    install(*sys.argv[1:])
