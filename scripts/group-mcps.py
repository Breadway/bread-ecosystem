"""Validate and assemble the publisher's product/version/file layout."""

import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import tomllib

root = Path(__file__).resolve().parents[1]
stage = Path(sys.argv[1]).resolve()
output = Path(sys.argv[2]).resolve()
products = json.loads((root / "mcps/bakery-publish.json").read_text())["products"]
if set(products) != {p.name for p in stage.iterdir()}:
    sys.exit("staged products disagree with publisher configuration")
sha = subprocess.check_output(
    ["git", "rev-parse", "--short=12", "HEAD"], text=True
).strip()
stamp = subprocess.check_output(
    ["git", "show", "-s", "--date=format-local:%Y%m%d%H%M%S", "--format=%cd", "HEAD"],
    env=dict(os.environ, TZ="UTC"),
    text=True,
).strip()
version = f"1.0.1-dev.{stamp}+{sha}"
with tempfile.TemporaryDirectory() as temp:
    tree = Path(temp) / "dev"
    for name in products:
        source = stage / name
        meta = tomllib.loads((source / "bakery.toml").read_text())
        binary = f"{name}-x86_64"
        expected = {binary, binary + ".sha256", "bakery.toml", "LICENSE"}
        if name == "mcp-3d-modeler":
            expected.add("modeler.tar.gz")
        if meta["name"] != name or expected != {p.name for p in source.iterdir()}:
            sys.exit(f"unexpected artifacts for {name}")
        dest = tree / name / version
        shutil.copytree(source, dest)
        (dest.parent / "latest").symlink_to(version)
    subprocess.run(
        ["bash", str(root / "scripts/gen-index.sh")],
        check=True,
        env=dict(PATH=os.environ["PATH"], DL_DIR=temp, TRACK="dev"),
    )
    index = json.loads((tree / "index.json").read_text())["packages"]
    if set(index) != set(products):
        sys.exit("incomplete index")
    for name, entry in index.items():
        (binary,) = entry["binaries"]
        with (stage / name / binary["name"]).open("rb") as f:
            if binary["sha256"] != hashlib.file_digest(f, "sha256").hexdigest():
                sys.exit(f"bad checksum: {name}")
        shutil.copytree(tree / name / version, output / name / version)
