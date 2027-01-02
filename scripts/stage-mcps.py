"""Stage public MCP packages without runtime credentials or machine configuration."""

import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
SOURCES = ROOT / "mcps"
ENGINE = "f07e40ba2a45c65609bd8ac50d6af371ffc45ef2"
REPO = "https://github.com/gene-ressler/bridge-designer.git"
BOARD = "1c847e5d2952ed92ed7f3d423126e44388d72047"
BOARD_REPO = "https://github.com/Breadway/breadboard.git"
GO = {"cups-mcp", "bread-mcp", "tailscale-mcp", "mcp-agent"}
NODE = {"bridge-designer-mcp", "desktop-control-mcp"}
PACKAGES = (
    GO | NODE | {"forgejo-mcp", "mcp-3d-modeler", "opencode-agents-mcp", "klipper-mcp", "qbittorrent-mcp", "nextcloud-mcp", "breadboard-mcp"}
)


def run(folder, *args):
    subprocess.run(args, cwd=folder, check=True)


def node_bundle(src, binary, engine):
    run(src, "npm", "ci", "--ignore-scripts", "--no-audit", "--no-fund")
    if src.name == "bridge-designer-mcp":
        dest = src.parent / "bridge-designer"
        run(src, "git", "init", "-q", str(dest))
        run(dest, "git", "fetch", "--depth=1", engine or REPO, ENGINE)
        run(dest, "git", "checkout", "--detach", ENGINE)
        run(src, "node", "build.mjs")
        shutil.copyfile(src / "dist/index.cjs", binary)
    else:
        run(
            src,
            "esbuild",
            "src/index.ts",
            "--bundle",
            "--platform=node",
            "--format=esm",
            '--banner:js=import {createRequire} from "node:module";const require=createRequire(import.meta.url);',
            "--target=node22",
            f"--outfile={binary}",
        )
    with (binary.parent / "LICENSE").open("a") as out:
        for package, meta in json.loads((src / "package-lock.json").read_text())[
            "packages"
        ].items():
            if not package or meta.get("dev"):
                continue
            for notice in sorted((src / package).glob("*")):
                if (
                    notice.name.lower().split(".")[0]
                    in {"license", "notice", "copying"}
                    and notice.is_file()
                ):
                    out.write(f"\n{package}\n{notice.read_text(errors='replace')}\n")
        if src.name == "bridge-designer-mcp":
            out.write(f"\nBridge Designer: {REPO} at {ENGINE}\n")


def append_notices(modules, out):
    for folder in sorted(modules.rglob("package.json")):
        for notice in sorted(folder.parent.iterdir()):
            if notice.name.lower().split(".")[0] in {"license", "notice", "copying"} and notice.is_file():
                out.write(f"\n{folder.parent.relative_to(modules)}\n{notice.read_text(errors='replace')}\n")


def bundle(cwd, entry, binary):
    run(cwd, "esbuild", entry, "--bundle", "--platform=node", "--format=esm",
        '--banner:js=import {createRequire} from "node:module";const require=createRequire(import.meta.url);',
        "--target=node22", f"--outfile={binary}")
    text = binary.read_text()
    if not text.startswith("#!"):
        binary.write_text("#!/usr/bin/env node\n" + text)


def stage(product, out, work, engine):
    name = product["name"]
    src = work / name
    shutil.copytree(
        SOURCES / name,
        src,
        ignore=shutil.ignore_patterns(
            "target", "dist", "node_modules", ".venv", "__pycache__", ".git"
        ),
    )
    dest = out / name
    dest.mkdir(parents=True)
    binary = dest / f"{name}-x86_64"
    shutil.copyfile(
        (ROOT if name == "klipper-mcp" else src) / "LICENSE", dest / "LICENSE"
    )
    metadata = {
        k: product[k]
        for k in (
            "name",
            "description",
            "system_deps",
            "optional_system_deps",
            "bread_deps",
        )
        if k in product
    }
    metadata.update(binaries=[name], license_file="LICENSE")
    if name in GO:
        files = sorted(p.name for p in src.glob("*.go"))
        run(src, "go", "test", *files)
        run(
            src,
            "go",
            "build",
            "-trimpath",
            "-buildvcs=false",
            "-ldflags=-s -w",
            "-o",
            str(binary),
            *(p for p in files if not p.endswith("_test.go")),
        )
        if (src / "go.mod").is_file():
            modules = json.loads(
                "["
                + subprocess.check_output(
                    ["go", "list", "-m", "-json", "all"], cwd=src, text=True
                ).replace("}\n{", "},{")
                + "]"
            )
            with (dest / "LICENSE").open("a") as notices:
                for module in modules:
                    if module.get("Main") or not module.get("Dir"):
                        continue
                    for path in sorted(Path(module["Dir"]).glob("LICENSE*")):
                        if path.is_file():
                            notices.write(
                                f"\n{module['Path']}\n{path.read_text(errors='replace')}"
                            )
    elif name == "qbittorrent-mcp":
        run(src, "npm", "ci", "--ignore-scripts", "--no-audit", "--no-fund")
        bundle(src, "index.js", binary)
        with (dest / "LICENSE").open("a") as out_file:
            append_notices(src / "node_modules", out_file)
    elif name == "breadboard-mcp":
        repo = work / "breadboard"
        run(work, "git", "init", "-q", str(repo))
        run(repo, "git", "fetch", "--depth=1", BOARD_REPO, BOARD)
        run(repo, "git", "checkout", "-q", "--detach", BOARD)
        run(repo, "npm", "ci", "--ignore-scripts", "--no-audit", "--no-fund")
        run(repo, "npm", "run", "build", "-w", "@breadboard/api-client")
        run(repo, "npm", "run", "build", "-w", "breadboard-mcp")
        bundle(repo, "apps/mcp/dist/index.js", binary)
        with (dest / "LICENSE").open("a") as out_file:
            out_file.write(f"\nbreadboard: {BOARD_REPO} at {BOARD}\n")
            append_notices(repo / "node_modules", out_file)
    elif name == "nextcloud-mcp":
        shutil.copyfile(src / "launcher.js", binary)
    elif name in NODE:
        node_bundle(src, binary, engine)
    elif name == "forgejo-mcp":
        run(src, "cargo", "build", "--locked", "--release", "--target-dir", "target")
        shutil.copyfile(src / "target/release/forgejo-mcp", binary)
        deps = json.loads(
            subprocess.check_output(
                ["cargo", "metadata", "--locked", "--format-version", "1"], cwd=src
            )
        )
        with (dest / "LICENSE").open("a") as out_file:
            for dep in deps["packages"]:
                if not dep["source"]:
                    continue
                out_file.write(f"\n{dep['name']} {dep['version']}: {dep['license']}\n")
                for path in sorted(Path(dep["manifest_path"]).parent.glob("LICENSE*")):
                    if path.is_file():
                        out_file.write(path.read_text(errors="replace"))
    elif name == "klipper-mcp":
        shutil.copyfile(src / "launcher.py", binary)
    elif name == "opencode-agents-mcp":
        shutil.copyfile(src / "opencode-agents.mjs", binary)
    elif name == "mcp-3d-modeler":
        shutil.copyfile(src / "launcher", binary)
        metadata["data_archive"] = "modeler.tar.gz"
        with tarfile.open(dest / metadata["data_archive"], "w:gz") as tar:
            for file in [
                "pyproject.toml",
                "uv.lock",
                "server.py",
                *sorted(p.relative_to(src) for p in (src / "mcp3d").rglob("*.py")),
            ]:
                tar.add(src / file, arcname=str(file), recursive=False)
    else:
        raise ValueError(name)
    binary.chmod(0o755)
    binary.with_suffix(".sha256").write_text(
        hashlib.file_digest(binary.open("rb"), "sha256").hexdigest() + "\n"
    )
    (dest / "bakery.toml").write_text(
        "".join(f"{k} = {json.dumps(v)}\n" for k, v in metadata.items())
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("--package", choices=sorted(PACKAGES))
    parser.add_argument(
        "--engine", help="Local git mirror of Bridge Designer for offline builds"
    )
    args = parser.parse_args()
    registry = tomllib.loads((ROOT / "registry/bread-ecosystem.toml").read_text())
    products = {p["name"]: p for p in registry["products"]}
    with tempfile.TemporaryDirectory() as work:
        for name in [args.package] if args.package else sorted(PACKAGES):
            stage(products[name], args.output.resolve(), Path(work), args.engine)
