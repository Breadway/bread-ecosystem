#!/usr/bin/env python3
"""Build a signed stable, beta or dev index from GitHub Release assets.

The published indexes at https://dl.breadway.dev stay unchanged for old
clients. This script builds the next track index for GitHub Pages:

- Start with the currently published dl track index and keep every package
  entry unless the package has a complete GitHub Release for the track.
- A release is complete when it carries bakery.toml, every binary with its
  .sha256 sidecar, and every file declared in bakery.toml (services, config
  example, licence, desktop entry, data archive). Its binary URLs then point
  at the GitHub Release assets.
- Stable releases use vX.Y.Z tags. Beta releases use
  <package>-beta-<version> tags. Dev releases use <package>-dev-<version>
  tags.
- The base index is verified with the pinned bakery Minisign public key
  before anything is merged. The result is signed with MINISIGN_SEC_KEY.

Exit non-zero on network errors, an invalid base signature, or a signing
failure. Incomplete legacy releases are skipped with a warning so their
existing entries stay available.
"""
from __future__ import annotations

import argparse
import copy
import datetime as dt
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any

SCRIPT_DIR = Path(__file__).resolve().parent
REGISTRY_PATH = SCRIPT_DIR.parent / "registry" / "bread-ecosystem.toml"
DEFAULT_BASE_INDEX = "https://dl.breadway.dev/index.json"
BAKERY_PUBKEY = "RWTBR8w/IJ+jaylOv80b52DzekKbSR2CvOVGvzB0ipGBaMhJPAOiEWq8"
USER_AGENT = "breadway-stable-index"
MAX_ASSET_BYTES = 128 * 1024 * 1024
STABLE_TAG_RE = re.compile(r"^v(\d+)\.(\d+)\.(\d+)$")
VERSION_RE = re.compile(r"^(\d+)\.(\d+)\.(\d+)(?:$|[-+])")
RC_VERSION_RE = re.compile(r"^(\d+)\.(\d+)\.(\d+)-rc\.(\d+)$")
DEV_VERSION_RE = re.compile(r"^(\d+)\.(\d+)\.(\d+)-dev\.(\d{14})\+([0-9a-f]{7,40})$")
HEX64_RE = re.compile(r"^[0-9a-f]{64}$")
TRACKS = ("stable", "beta", "dev")


class IncompleteRelease(Exception):
    """The stable GitHub Release does not have all artifacts for the index."""


class FetchError(Exception):
    """HTTP or network failure while reading the base index or GitHub."""

    def __init__(self, message: str, status: int | None = None):
        super().__init__(message)
        self.status = status


class GitHubClient:
    def __init__(self, api_base: str, token: str | None = None):
        self.api_base = api_base.rstrip("/")
        self.token = token
        self._releases: dict[str, list[dict[str, Any]]] = {}

    def release_by_tag(self, repo: str, tag: str) -> dict[str, Any] | None:
        encoded = urllib.parse.quote(tag, safe="")
        url = f"{self.api_base}/repos/{repo}/releases/tags/{encoded}"
        try:
            release = http_get_json(url, token=self.token)
        except FetchError as exc:
            if exc.status == 404:
                return None
            raise
        return release if isinstance(release, dict) else None

    def latest_release(
        self, repo: str, product_name: str, track: str
    ) -> dict[str, Any] | None:
        if track == "stable":
            url = f"{self.api_base}/repos/{repo}/releases/latest"
            try:
                release = http_get_json(url, token=self.token)
            except FetchError as exc:
                if exc.status == 404:
                    return None
                raise
            if not isinstance(release, dict):
                return None
            if release.get("draft") or release.get("prerelease"):
                return None
            if release_version_for(product_name, track, release.get("tag_name") or "") is None:
                return None
            return release
        prefix = urllib.parse.quote(f"tags/{product_name}-{track}-", safe="/-")
        url = f"{self.api_base}/repos/{repo}/git/matching-refs/{prefix}"
        try:
            refs = http_get_json(url, token=self.token)
        except FetchError as exc:
            if exc.status == 404:
                return None
            raise
        if not isinstance(refs, list):
            raise FetchError(f"unexpected matching-refs response from {url}")
        candidates: list[tuple[tuple, str]] = []
        for ref in refs:
            if not isinstance(ref, dict):
                continue
            ref_name = ref.get("ref") or ""
            if not ref_name.startswith("refs/tags/"):
                continue
            tag = ref_name[len("refs/tags/") :]
            version = release_version_for(product_name, track, tag)
            if version is None:
                continue
            key = track_version_key(track, version)
            if key is not None:
                candidates.append((key, tag))
        if not candidates:
            return None
        candidates.sort(reverse=True)
        return self.release_by_tag(repo, candidates[0][1])

    def releases(self, repo: str) -> list[dict[str, Any]]:
        if repo in self._releases:
            return self._releases[repo]
        url = f"{self.api_base}/repos/{repo}/releases?per_page=100"
        try:
            data = http_get_json(url, token=self.token)
        except FetchError as exc:
            if exc.status == 404:
                data = []
            else:
                raise
        if not isinstance(data, list):
            raise FetchError(f"unexpected releases response from {url}")
        self._releases[repo] = data
        return data

    def asset_bytes(self, url: str) -> bytes:
        return http_get(url)


def http_get(url: str, *, token: str | None = None, max_bytes: int = MAX_ASSET_BYTES) -> bytes:
    headers = {"User-Agent": USER_AGENT}
    if token and url.startswith(("https://api.github.com/", "http://127.0.0.1", "http://localhost")):
        headers["Authorization"] = f"Bearer {token}"
        headers["Accept"] = "application/vnd.github+json"
    request = urllib.request.Request(url, headers=headers)
    try:
        with urllib.request.urlopen(request, timeout=60) as response:
            data = response.read(max_bytes + 1)
    except urllib.error.HTTPError as exc:
        raise FetchError(f"HTTP {exc.code} from {url}", status=exc.code) from exc
    except (urllib.error.URLError, TimeoutError, OSError) as exc:
        raise FetchError(f"failed to fetch {url}: {exc}") from exc
    if len(data) > max_bytes:
        raise FetchError(f"response from {url} exceeds {max_bytes} bytes")
    return data


def http_get_json(url: str, *, token: str | None = None) -> Any:
    try:
        return json.loads(http_get(url, token=token).decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise FetchError(f"invalid JSON from {url}: {exc}") from exc


def read_registry(path: Path) -> list[dict[str, Any]]:
    try:
        with path.open("rb") as handle:
            data = tomllib.load(handle)
    except (OSError, tomllib.TOMLDecodeError) as exc:
        raise ValueError(f"cannot read registry {path}: {exc}") from exc
    products = data.get("products")
    if not isinstance(products, list) or not products:
        raise ValueError(f"registry {path} has no products")
    result: list[dict[str, Any]] = []
    seen: set[str] = set()
    for product in products:
        if not isinstance(product, dict):
            raise ValueError("registry product entry is not a table")
        name = product.get("name")
        repo = product.get("repo")
        if not isinstance(name, str) or not name:
            raise ValueError("registry product has no name")
        if not isinstance(repo, str) or repo.count("/") != 1 or not all(repo.split("/")):
            raise ValueError(f"registry product {name} has invalid repo {repo!r}")
        if name in seen:
            raise ValueError(f"duplicate registry product {name}")
        seen.add(name)
        result.append(product)
    return result


def stable_version(tag: str) -> tuple[int, int, int] | None:
    match = STABLE_TAG_RE.match(tag or "")
    if not match:
        return None
    return tuple(int(part) for part in match.groups())  # type: ignore[return-value]


def version_tuple(version: str) -> tuple[int, int, int] | None:
    match = VERSION_RE.match(version or "")
    if not match:
        return None
    return tuple(int(part) for part in match.groups())  # type: ignore[return-value]


def track_version_key(track: str, version: str) -> tuple | None:
    if track == "stable":
        return version_tuple(version)
    if track == "beta":
        match = RC_VERSION_RE.fullmatch(version or "")
        if not match:
            return None
        return tuple(int(part) for part in match.groups())
    if track == "dev":
        match = DEV_VERSION_RE.fullmatch(version or "")
        if not match:
            return None
        major, minor, patch, stamp, sha = match.groups()
        return (int(major), int(minor), int(patch), int(stamp), sha)
    return None


def release_version_for(product_name: str, track: str, tag: str) -> str | None:
    if not isinstance(tag, str) or not tag:
        return None
    if track == "stable":
        return tag[1:] if stable_version(tag) is not None else None
    if track == "beta":
        prefix = f"{product_name}-beta-"
        if not tag.startswith(prefix):
            return None
        version = tag[len(prefix) :]
        return version if RC_VERSION_RE.fullmatch(version) else None
    if track == "dev":
        prefix = f"{product_name}-dev-"
        if not tag.startswith(prefix):
            return None
        version = tag[len(prefix) :]
        return version if DEV_VERSION_RE.fullmatch(version) else None
    return None


def select_latest_release(
    releases: list[dict[str, Any]], product_name: str, track: str
) -> dict[str, Any] | None:
    candidates: list[tuple[tuple, str, dict[str, Any]]] = []
    for release in releases:
        if not isinstance(release, dict):
            continue
        if release.get("draft"):
            continue
        if track == "stable" and release.get("prerelease"):
            continue
        tag = release.get("tag_name") or ""
        version = release_version_for(product_name, track, tag)
        if version is None:
            continue
        key = track_version_key(track, version)
        if key is None:
            continue
        candidates.append((key, tag, release))
    if not candidates:
        return None
    candidates.sort(key=lambda item: (item[0], item[1]), reverse=True)
    return candidates[0][2]


def select_latest_stable(releases: list[dict[str, Any]]) -> dict[str, Any] | None:
    candidates: list[tuple[tuple[int, int, int], str, dict[str, Any]]] = []
    for release in releases:
        if not isinstance(release, dict):
            continue
        if release.get("draft") or release.get("prerelease"):
            continue
        tag = release.get("tag_name") or ""
        parsed = stable_version(tag)
        if parsed is None:
            continue
        candidates.append((parsed, tag, release))
    if not candidates:
        return None
    candidates.sort(key=lambda item: (item[0], item[1]), reverse=True)
    return candidates[0][2]


def github_asset_url(web_base: str, repo: str, tag: str, name: str) -> str:
    quoted_tag = urllib.parse.quote(tag, safe="")
    quoted_name = urllib.parse.quote(name, safe="")
    return f"{web_base.rstrip('/')}/{repo}/releases/download/{quoted_tag}/{quoted_name}"


def parse_sidecar(text: str) -> str:
    parts = text.strip().split()
    if not parts:
        raise IncompleteRelease("empty sha256 sidecar")
    digest = parts[0].lower()
    if not HEX64_RE.match(digest):
        raise IncompleteRelease(f"invalid sha256 sidecar value {digest!r}")
    return digest


def build_package_entry(
    product_name: str,
    repo: str,
    release: dict[str, Any],
    client: GitHubClient | Any,
    web_base: str,
    track: str = "stable",
) -> dict[str, Any]:
    tag = release.get("tag_name") or ""
    version = release_version_for(product_name, track, tag)
    if version is None:
        raise IncompleteRelease(f"release tag {tag!r} is not a valid {track} release tag")

    assets: dict[str, dict[str, Any]] = {}
    for asset in release.get("assets") or []:
        if not isinstance(asset, dict):
            raise IncompleteRelease("release contains a malformed asset")
        name = asset.get("name")
        if not isinstance(name, str) or not name:
            raise IncompleteRelease("release asset has no name")
        if name in assets:
            raise IncompleteRelease(f"duplicate release asset {name}")
        assets[name] = asset

    asset_digests: dict[str, str] = {}
    for name, asset in assets.items():
        digest = asset.get("digest")
        if isinstance(digest, str) and digest.startswith("sha256:"):
            value = digest[len("sha256:") :].lower()
            if HEX64_RE.match(value):
                asset_digests[name] = value

    cache: dict[str, bytes] = {}

    def bytes_for(name: str) -> bytes:
        if name not in assets:
            raise IncompleteRelease(f"missing release asset {name}")
        if name in cache:
            return cache[name]
        url = assets[name].get("browser_download_url")
        if not isinstance(url, str) or not url:
            raise IncompleteRelease(f"asset {name} has no download URL")
        data = client.asset_bytes(url)
        cache[name] = data
        return data

    raw_bakery = bytes_for("bakery.toml")
    try:
        bakery = tomllib.loads(raw_bakery.decode("utf-8"))
    except (UnicodeDecodeError, tomllib.TOMLDecodeError) as exc:
        raise IncompleteRelease(f"invalid bakery.toml: {exc}") from exc
    if bakery.get("name") != product_name:
        raise IncompleteRelease(
            f"bakery.toml names {bakery.get('name')!r}, not {product_name!r}"
        )

    def declared_digest(name: str) -> str:
        if not isinstance(name, str) or not name or Path(name).name != name:
            raise IncompleteRelease(f"invalid declared artifact {name!r}")
        data = bytes_for(name)
        digest = hashlib.sha256(data).hexdigest()
        sidecar_name = f"{name}.sha256"
        if sidecar_name in assets:
            expected = parse_sidecar(bytes_for(sidecar_name).decode("utf-8", "replace"))
            if expected != digest:
                raise IncompleteRelease(f"sha256 sidecar mismatch for {name}")
        return digest

    def binary_entry(binary: str) -> dict[str, Any]:
        if not isinstance(binary, str) or not binary:
            raise IncompleteRelease("bakery.toml has an invalid binary name")
        asset_name = f"{binary}-x86_64"
        if asset_name not in assets:
            raise IncompleteRelease(f"missing binary asset {asset_name}")
        sidecar_name = f"{asset_name}.sha256"
        if sidecar_name not in assets:
            raise IncompleteRelease(f"missing sha256 sidecar for {asset_name}")
        digest = parse_sidecar(bytes_for(sidecar_name).decode("utf-8", "replace"))
        github_digest = asset_digests.get(asset_name)
        if github_digest is not None:
            if digest != github_digest:
                raise IncompleteRelease(f"sha256 sidecar mismatch for {asset_name}")
        else:
            actual = hashlib.sha256(bytes_for(asset_name)).hexdigest()
            if digest != actual:
                raise IncompleteRelease(f"sha256 sidecar mismatch for {asset_name}")
        url = github_asset_url(web_base, repo, tag, asset_name)
        return {"name": asset_name, "dl_url": url, "github_url": url, "sha256": digest}

    binary_names = bakery.get("binaries")
    if not isinstance(binary_names, list) or not binary_names:
        raise IncompleteRelease("bakery.toml has no binaries")
    binaries: list[dict[str, Any]] = []
    seen_binaries: set[str] = set()
    for binary in binary_names:
        entry = binary_entry(binary)
        if entry["name"] in seen_binaries:
            continue
        seen_binaries.add(entry["name"])
        binaries.append(entry)
    binaries.sort(key=lambda item: item["name"])

    description = bakery.get("description", "")
    if not isinstance(description, str):
        raise IncompleteRelease("expected a description string")

    def string_list(key: str) -> list[str]:
        source = bakery.get("install", {}) if key == "post_install" else bakery
        if key == "post_install" and not isinstance(source, dict):
            raise IncompleteRelease("install must be a table")
        values = source.get(key, [])
        if not isinstance(values, list) or not all(isinstance(value, str) for value in values):
            raise IncompleteRelease(f"{key} must be a string array")
        return list(values)

    result: dict[str, Any] = {
        "description": description,
        "services": [],
        "config": None,
        "system_deps": string_list("system_deps"),
        "optional_system_deps": string_list("optional_system_deps"),
        "bread_deps": string_list("bread_deps"),
        "post_install": string_list("post_install"),
    }

    services = bakery.get("service", [])
    if not isinstance(services, list):
        raise IncompleteRelease("expected service array")
    for service in services:
        if not isinstance(service, dict):
            raise IncompleteRelease("service entry must be a table")
        unit = service.get("unit")
        enable = service.get("enable", False)
        if not isinstance(unit, str):
            raise IncompleteRelease("service unit must be a string")
        if not isinstance(enable, bool):
            raise IncompleteRelease("service.enable must be a boolean")
        result["services"].append(
            {"unit": unit, "enable": enable, "sha256": declared_digest(unit)}
        )

    if "config" in bakery:
        config = bakery["config"]
        if not isinstance(config, dict):
            raise IncompleteRelease("config must be a table")
        directory = config.get("dir")
        if not isinstance(directory, str) or not directory:
            raise IncompleteRelease("expected config.dir")
        result["config"] = {"dir": directory}
        if "example" in config:
            example = config["example"]
            if not isinstance(example, str):
                raise IncompleteRelease("config.example must be a string")
            result["config"].update(
                example=example, example_sha256=declared_digest(example)
            )

    for key in ("license_file", "desktop_file", "data_archive"):
        if key in bakery:
            filename = bakery[key]
            if not isinstance(filename, str):
                raise IncompleteRelease(f"{key} must be a string")
            digest = declared_digest(filename)
            result[key] = filename
            result[key + "_sha256"] = digest
        else:
            result[key] = None
            result[key + "_sha256"] = None

    result["name"] = product_name
    result["version"] = version
    result["binaries"] = binaries
    return result


def build_index(
    products: list[dict[str, Any]],
    base_index: dict[str, Any],
    client: GitHubClient | Any,
    web_base: str,
    track: str = "stable",
) -> tuple[dict[str, Any], list[str], list[tuple[str, str]]]:
    base_packages = base_index.get("packages")
    if not isinstance(base_packages, dict):
        raise ValueError("base index has no packages object")
    packages: dict[str, Any] = copy.deepcopy(base_packages)
    migrated: list[str] = []
    skipped: list[tuple[str, str]] = []

    for product in products:
        name = product["name"]
        repo = product["repo"]
        if hasattr(client, "latest_release"):
            release = client.latest_release(repo, name, track)
        else:
            release = select_latest_release(client.releases(repo), name, track)
        if release is None:
            skipped.append((name, f"no {track} GitHub Release"))
            continue
        tag = release.get("tag_name") or ""
        version = release_version_for(name, track, tag)
        tag_version = track_version_key(track, version) if version else None
        base_pkg = packages.get(name)
        base_version = (
            track_version_key(track, base_pkg.get("version", ""))
            if isinstance(base_pkg, dict)
            else None
        )
        if base_version is not None and tag_version is not None and tag_version < base_version:
            skipped.append((name, f"GitHub Release {tag} is older than published {base_pkg['version']}"))
            continue
        asset_names = {
            asset.get("name")
            for asset in release.get("assets") or []
            if isinstance(asset, dict)
        }
        if "bakery.toml" not in asset_names:
            skipped.append((name, f"GitHub Release {tag} has no bakery.toml asset"))
            continue
        try:
            entry = build_package_entry(name, repo, release, client, web_base, track)
        except IncompleteRelease as exc:
            skipped.append((name, f"GitHub Release {tag}: {exc}"))
            continue
        packages[name] = entry
        migrated.append(name)

    ordered = {key: packages[key] for key in sorted(packages)}
    index = {
        "version": "1",
        "generated_at": dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "packages": ordered,
    }
    return index, migrated, skipped


def verify_signature(
    message_path: Path, signature_path: Path, pubkey: str, label: str = "stable"
) -> None:
    if shutil.which("minisign") is None:
        raise RuntimeError("minisign is required to verify the base index")
    result = subprocess.run(
        [
            "minisign",
            "-V",
            "-q",
            "-P",
            pubkey,
            "-m",
            str(message_path),
            "-x",
            str(signature_path),
        ],
        capture_output=True,
        text=True,
    )
    if result.returncode != 0:
        detail = result.stderr.strip() or result.stdout.strip() or "unknown error"
        raise RuntimeError(f"base {label} index signature verification failed: {detail}")


def fetch_base_index(
    url: str, sig_url: str, pubkey: str, label: str = "stable"
) -> dict[str, Any]:
    index_bytes = http_get(url)
    sig_bytes = http_get(sig_url)
    with tempfile.TemporaryDirectory(prefix="bread-base-index-") as tmp:
        message_path = Path(tmp) / "index.json"
        sig_path = Path(tmp) / "index.json.minisig"
        message_path.write_bytes(index_bytes)
        sig_path.write_bytes(sig_bytes)
        verify_signature(message_path, sig_path, pubkey, label)
    try:
        parsed = json.loads(index_bytes.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise ValueError(f"base index is not valid JSON: {exc}") from exc
    if not isinstance(parsed, dict):
        raise ValueError("base index is not a JSON object")
    return parsed


def sign_index(out: Path, key_path: str, password: str | None) -> None:
    key = Path(key_path)
    if not key.is_file():
        raise RuntimeError(f"MINISIGN_SEC_KEY={key_path} does not exist")
    if shutil.which("minisign") is None:
        raise RuntimeError("minisign is required to sign the index")
    signature = out.with_name(out.name + ".minisig")
    temp_signature = out.with_name(f"{out.name}.minisig.tmp.{os.getpid()}")
    args = ["minisign", "-S", "-s", str(key), "-m", str(out), "-x", str(temp_signature)]
    env = os.environ.copy()
    if password:
        env["MINISIGN_PASSWORD"] = password
    else:
        args.insert(1, "-W")
    result = subprocess.run(
        args, env=env, stdin=subprocess.DEVNULL, capture_output=True, text=True
    )
    if result.returncode != 0:
        temp_signature.unlink(missing_ok=True)
        detail = result.stderr.strip() or result.stdout.strip() or "unknown error"
        raise RuntimeError(f"minisign signing failed: {detail}")
    temp_signature.replace(signature)


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--out", type=Path, default=Path("index.json"))
    parser.add_argument("--registry", type=Path, default=REGISTRY_PATH)
    parser.add_argument("--track", choices=TRACKS, default="stable")
    parser.add_argument("--base-index", default=None)
    parser.add_argument("--base-sig", default=os.environ.get("BASE_INDEX_SIG_URL", ""))
    parser.add_argument("--base-pubkey", default=BAKERY_PUBKEY)
    parser.add_argument(
        "--api-url", default=os.environ.get("GITHUB_API_URL", "https://api.github.com")
    )
    parser.add_argument("--web-url", default=os.environ.get("GITHUB_SERVER_URL", "https://github.com"))
    parser.add_argument(
        "--unsigned", action="store_true", help="write an unsigned index (tests only)"
    )
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    try:
        products = read_registry(args.registry)
        track = args.track
        if args.base_index:
            base_index_url = args.base_index
        else:
            env_names = {
                "stable": "STABLE_INDEX_BASE_URL",
                "beta": "BETA_INDEX_BASE_URL",
                "dev": "DEV_INDEX_BASE_URL",
            }
            fallback = (
                DEFAULT_BASE_INDEX
                if track == "stable"
                else f"https://dl.breadway.dev/{track}/index.json"
            )
            if track == "stable":
                base_index_url = os.environ.get("BASE_INDEX_URL") or os.environ.get(
                    env_names[track]
                ) or fallback
            else:
                base_index_url = os.environ.get(env_names[track]) or fallback
        base_sig = args.base_sig or (base_index_url + ".minisig")
        print(f"base {track} index: {base_index_url}", file=sys.stderr)
        base_index = fetch_base_index(base_index_url, base_sig, args.base_pubkey, track)
        client = GitHubClient(args.api_url, token=os.environ.get("GITHUB_TOKEN"))
        index, migrated, skipped = build_index(
            products, base_index, client, args.web_url, track
        )
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text(json.dumps(index, indent=2) + "\n", encoding="utf-8")
        if args.unsigned:
            print("WARNING: wrote an unsigned index (--unsigned)", file=sys.stderr)
        else:
            key = os.environ.get("MINISIGN_SEC_KEY")
            if not key:
                raise RuntimeError("MINISIGN_SEC_KEY is required unless --unsigned is passed")
            sign_index(args.out, key, os.environ.get("MINISIGN_SEC_KEY_PASSWORD"))
        print(
            f"migrated to GitHub Release assets ({len(migrated)}): "
            f"{', '.join(migrated) if migrated else 'none'}",
            file=sys.stderr,
        )
        for name, reason in skipped:
            print(f"kept existing entry for {name}: {reason}", file=sys.stderr)
        print(
            f"wrote {args.out} with {len(index['packages'])} packages",
            file=sys.stderr,
        )
        return 0
    except (FetchError, RuntimeError, ValueError) as exc:
        print(f"gen-github-stable-index: error: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
