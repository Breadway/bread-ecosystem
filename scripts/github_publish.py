#!/usr/bin/env python3
"""GitHub-hosted bakery publisher.

Replaces the Hestia bakery publisher poller. It watches the existing
GitHub-hosted build workflows and GitHub Releases, signs and publishes beta
and dev artifacts as per-package GitHub Releases, publishes debug symbols to
a GitHub symbol repository, and mirrors signed track indexes and artifacts to
dl.breadway.dev through scripts/publish-dl.sh and the dl-sync receiver.

State lives in a JSON file supplied by the workflow (kept on a dedicated
git branch in this repository).
"""
from __future__ import annotations

import base64
import hashlib
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
import zipfile
from datetime import datetime, timezone
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
CONFIG_PATH = Path(
    os.environ.get("BAKERY_PUBLISH_CONFIG", SCRIPT_DIR / "publish-config.json")
)
STATE_PATH = Path(os.environ.get("BAKERY_PUBLISH_STATE", SCRIPT_DIR / "publish-state.json"))
GH_API = os.environ.get("GITHUB_API_URL", "https://api.github.com").rstrip("/")
GH_WEB = os.environ.get("GITHUB_SERVER_URL", "https://github.com").rstrip("/")
DL_BASE = os.environ.get("DL_BASE", "https://dl.breadway.dev").rstrip("/")
SYMBOL_REPO = os.environ.get("SYMBOL_REPO", "Breadway/breadbug-symbols")
TOKEN = os.environ.get("BREADWAY_RELEASE_TOKEN") or os.environ.get("GH_TOKEN") or ""
DRY_RUN = os.environ.get("BAKERY_PUBLISH_DRY_RUN") == "1"
USER_AGENT = "breadway-github-publisher/1"
SEMVER = re.compile(r"^v(\d+)\.(\d+)\.(\d+)$")
RC_TAG = re.compile(r"^v\d+\.\d+\.\d+-rc\.\d+$")
VERSION_RE = re.compile(r"^[0-9A-Za-z][0-9A-Za-z.+_-]*$")
BUILD_ID_RE = re.compile(r"^[0-9a-f]{8,128}$")


class PublisherError(RuntimeError):
    pass


def log(message: str) -> None:
    stamp = datetime.now(timezone.utc).isoformat()
    print(f"[{stamp}] {message}", flush=True)


def gh_path(path: str) -> str:
    if path.startswith("/"):
        return GH_API + path
    return path


def gh_request(
    method: str,
    path: str,
    *,
    token: str = TOKEN,
    body: bytes | None = None,
    headers: dict[str, str] | None = None,
    timeout: int = 120,
) -> tuple[int, dict, bytes]:
    url = gh_path(path)
    request_headers = {
        "Authorization": f"Bearer {token}",
        "Accept": "application/vnd.github+json",
        "User-Agent": USER_AGENT,
    }
    if headers:
        request_headers.update(headers)
    request = urllib.request.Request(url, method=method, data=body, headers=request_headers)
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            data = response.read()
            response_headers = dict(response.headers.items())
            return response.status, response_headers, data
    except urllib.error.HTTPError as exc:
        data = exc.read()
        return exc.code, dict(exc.headers.items()), data
    except (urllib.error.URLError, TimeoutError, OSError) as exc:
        raise PublisherError(f"{method} {url} failed: {exc}") from exc


def gh_json(
    method: str,
    path: str,
    *,
    payload: dict | None = None,
    token: str = TOKEN,
    allow_404: bool = False,
    timeout: int = 120,
):
    body = None
    headers = {}
    if payload is not None:
        body = json.dumps(payload).encode("utf-8")
        headers["Content-Type"] = "application/json"
    status, _headers, data = gh_request(
        method, path, token=token, body=body, headers=headers, timeout=timeout
    )
    if status == 404 and allow_404:
        return None
    if status < 200 or status >= 300:
        detail = data.decode("utf-8", "replace")[:500]
        raise PublisherError(f"{method} {path} returned HTTP {status}: {detail}")
    if not data:
        return None
    try:
        return json.loads(data.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise PublisherError(f"{method} {path} returned invalid JSON: {exc}") from exc


def gh_get(path: str, token: str = TOKEN):
    return gh_json("GET", path, token=token)


def gh_get_optional(path: str, token: str = TOKEN):
    return gh_json("GET", path, token=token, allow_404=True)


def stable_tags(repo: str, token: str) -> list[str]:
    refs = gh_get_optional(
        f"/repos/{repo}/git/matching-refs/{urllib.parse.quote('tags/v', safe='/')}",
        token,
    ) or []
    tags = []
    for ref in refs:
        name = ref.get("ref", "") if isinstance(ref, dict) else ""
        if not name.startswith("refs/tags/"):
            continue
        tag = name[len("refs/tags/") :]
        if SEMVER.match(tag):
            tags.append(tag)
    tags.sort(key=lambda tag: tuple(int(part) for part in SEMVER.match(tag).groups()))
    return tags


class _StripAuthRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        new = super().redirect_request(req, fp, code, msg, headers, newurl)
        if new is not None:
            new.remove_header("Authorization")
        return new


def gh_download(url: str, token: str, dest: Path, timeout: int = 300) -> None:
    request = urllib.request.Request(
        url,
        headers={"Authorization": f"Bearer {token}", "User-Agent": USER_AGENT},
    )
    opener = urllib.request.build_opener(_StripAuthRedirect)
    try:
        with opener.open(request, timeout=timeout) as response, dest.open("wb") as out:
            shutil.copyfileobj(response, out, 1024 * 1024)
    except (urllib.error.URLError, TimeoutError, OSError) as exc:
        raise PublisherError(f"download {url} failed: {exc}") from exc


def run(cmd: list[str], **kwargs) -> subprocess.CompletedProcess:
    log("+ " + " ".join(shlex.quote(part) for part in cmd))
    return subprocess.run(cmd, check=True, capture_output=True, text=True, **kwargs)


def load_json(path: Path, default):
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except FileNotFoundError:
        return default


def save_state(state: dict) -> None:
    if DRY_RUN:
        return
    STATE_PATH.parent.mkdir(parents=True, exist_ok=True)
    tmp = STATE_PATH.with_name(STATE_PATH.name + ".tmp")
    tmp.write_text(json.dumps(state, indent=1, sort_keys=True) + "\n", encoding="utf-8")
    tmp.replace(STATE_PATH)


def safe_version(version: str) -> None:
    if (
        not VERSION_RE.fullmatch(version)
        or ".." in version
        or "/" in version
        or version in (".", "..")
    ):
        raise ValueError(f"refusing suspicious version {version!r}")


def release_tag_for(pkg: str, track: str, version: str) -> str:
    if track == "stable":
        return f"v{version}"
    if track not in ("beta", "dev"):
        raise ValueError(f"unknown track {track!r}")
    return f"{pkg}-{track}-{version}"


def release_title(pkg: str, track: str, version: str) -> str:
    label = {"beta": "beta", "dev": "dev", "stable": "stable"}[track]
    return f"{pkg} {version} ({label})"


def ensure_release(
    repo: str,
    tag: str,
    *,
    target_commitish: str | None,
    title: str,
    prerelease: bool,
) -> dict:
    encoded_tag = urllib.parse.quote(tag, safe="")
    existing = gh_json(
        "GET", f"/repos/{repo}/releases/tags/{encoded_tag}", allow_404=True
    )
    if existing is not None:
        return existing
    payload = {
        "tag_name": tag,
        "name": title,
        "body": f"Automated bakery publication for {title}.",
        "draft": False,
        "prerelease": prerelease,
    }
    if target_commitish:
        payload["target_commitish"] = target_commitish
    release = gh_json("POST", f"/repos/{repo}/releases", payload=payload)
    if not isinstance(release, dict) or "id" not in release:
        raise PublisherError(f"could not create release {repo} {tag}")
    log(f"created GitHub release {repo} {tag}")
    return release


def upload_release_asset(repo: str, release: dict, path: Path) -> None:
    name = path.name
    for asset in release.get("assets") or []:
        if asset.get("name") != name:
            continue
        if asset.get("state") == "uploaded" and asset.get("size") == path.stat().st_size:
            log(f"release asset already present: {repo} {release.get('tag_name')} {name}")
            return
        asset_id = asset.get("id")
        if asset_id is not None:
            gh_json("DELETE", f"/repos/{repo}/releases/assets/{asset_id}")
        break
    upload_url = str(release.get("upload_url") or "")
    if not upload_url:
        raise PublisherError(f"release {repo} {release.get('tag_name')} has no upload_url")
    upload_url = upload_url.split("{", 1)[0] + "?name=" + urllib.parse.quote(name, safe="")
    data = path.read_bytes()
    headers = {
        "Authorization": f"Bearer {TOKEN}",
        "Accept": "application/vnd.github+json",
        "Content-Type": "application/octet-stream",
        "Content-Length": str(len(data)),
        "User-Agent": USER_AGENT,
    }
    request = urllib.request.Request(upload_url, method="POST", data=data, headers=headers)
    try:
        with urllib.request.urlopen(request, timeout=600) as response:
            if response.status not in (200, 201):
                raise PublisherError(f"asset upload returned HTTP {response.status}")
    except urllib.error.HTTPError as exc:
        detail = exc.read().decode("utf-8", "replace")[:500]
        raise PublisherError(f"upload {name} to {repo} failed HTTP {exc.code}: {detail}") from exc
    except (urllib.error.URLError, TimeoutError, OSError) as exc:
        raise PublisherError(f"upload {name} to {repo} failed: {exc}") from exc
    log(f"uploaded release asset {repo} {release.get('tag_name')} {name}")


def publish_github_release(
    repo: str,
    tag: str,
    title: str,
    files_dir: Path,
    *,
    commit: str | None,
    prerelease: bool,
) -> dict:
    release = ensure_release(
        repo,
        tag,
        target_commitish=commit,
        title=title,
        prerelease=prerelease,
    )
    if DRY_RUN:
        log(f"DRYRUN would upload assets to {repo} {tag}: {sorted(p.name for p in files_dir.iterdir() if p.is_file())}")
        return release
    files = sorted(path for path in files_dir.iterdir() if path.is_file())
    for path in files:
        upload_release_asset(repo, release, path)
    return gh_json(
        "GET",
        f"/repos/{repo}/releases/tags/{urllib.parse.quote(tag, safe='')}",
    )


def upload_symbol(debug_path: Path) -> None:
    build_id = debug_path.stem
    if not BUILD_ID_RE.fullmatch(build_id) or debug_path.name != f"{build_id}.debug":
        raise ValueError(f"invalid symbol filename {debug_path.name!r}")
    tag = f"symbols-{build_id[:2]}"
    release = ensure_release(
        SYMBOL_REPO,
        tag,
        target_commitish="main",
        title=f"breadbug symbols {build_id[:2]}",
        prerelease=False,
    )
    if DRY_RUN:
        log(f"DRYRUN would upload symbol {build_id} to {SYMBOL_REPO} {tag}")
        return
    upload_release_asset(SYMBOL_REPO, release, debug_path)


def publish_symbols(files_dir: Path) -> int:
    files = sorted(str(path) for path in Path(files_dir).iterdir() if path.is_file())
    if not files:
        raise ValueError("symbols artifact empty")
    if DRY_RUN:
        log(f"DRYRUN would publish symbols: {files}")
        return 0
    with tempfile.TemporaryDirectory(prefix="breadway-symbols-") as tmp:
        store = Path(tmp) / "store"
        env = dict(os.environ, BREADBUG_SYMBOL_DIR=str(store))
        result = run(
            ["bash", str(SCRIPT_DIR / "publish-symbols.sh"), *files],
            env=env,
        )
        if result.stderr.strip():
            for line in result.stderr.strip().splitlines():
                log(line)
        debug_files = sorted(store.rglob("*.debug"))
        if not debug_files:
            raise PublisherError("publish-symbols.sh produced no debug files")
        for debug_path in debug_files:
            upload_symbol(debug_path)
        log(f"published {len(debug_files)} debug symbol(s) to {SYMBOL_REPO}")
        return len(debug_files)


def sign_binaries(entry: dict, files_dir: Path) -> None:
    binaries = entry.get("sign_binaries") or []
    if not binaries:
        return
    key = os.environ.get("MINISIGN_SEC_KEY")
    if not key:
        raise PublisherError("MINISIGN_SEC_KEY is required to sign binaries")
    for binary in binaries:
        path = Path(files_dir) / binary
        if not path.is_file():
            raise ValueError(f"cannot sign missing binary {path}")
        if DRY_RUN:
            log(f"DRYRUN would sign {path}")
            continue
        signature = Path(f"{path}.minisig")
        run(
            [
                "minisign",
                "-W",
                "-S",
                "-s",
                key,
                "-m",
                str(path),
                "-x",
                str(signature),
            ]
        )


def publish_dl(pkg: str, version: str, track: str, files_dir: Path) -> None:
    if not os.environ.get("DL_SYNC_HMAC_KEY"):
        raise PublisherError("DL_SYNC_HMAC_KEY is required")
    if not os.environ.get("MINISIGN_SEC_KEY"):
        raise PublisherError("MINISIGN_SEC_KEY is required")
    with tempfile.TemporaryDirectory(prefix="breadway-dl-stage-") as tmp:
        stage = Path(tmp) / "stage"
        stage.mkdir()
        for path in sorted(Path(files_dir).iterdir()):
            if not path.is_file():
                continue
            # The deployed dl-sync receiver predates signed-binary sidecars in
            # the payload; signatures are published on the GitHub Release and
            # get.sh falls back there when the dl mirror omits them.
            if path.name.endswith(".minisig"):
                continue
            shutil.copy2(path, stage / path.name)
        if DRY_RUN:
            log(f"DRYRUN would publish {pkg} {track} {version} to {DL_BASE}")
            return
        result = run(
            [
                "bash",
                str(SCRIPT_DIR / "publish-dl.sh"),
                "--package",
                pkg,
                "--version",
                version,
                "--track",
                track,
                "--stage-dir",
                str(stage),
            ],
            env=dict(os.environ, DL_BASE=DL_BASE),
        )
        if result.stdout.strip():
            log(result.stdout.strip().splitlines()[-1])


def promotion_gate(entry: dict, pkg: str, version: str, commit: str | None) -> None:
    if not entry.get("promotion", True):
        return
    if not commit:
        raise ValueError("stable publish needs the tag commit for the promotion gate")
    env = dict(os.environ, GITHUB_TOKEN=TOKEN)
    run(
        [
            "bash",
            str(SCRIPT_DIR / "check-promotion.sh"),
            entry["repo"],
            pkg,
            f"v{version}",
            commit,
        ],
        env=env,
    )


def publish_package(
    entry: dict,
    pkg: str,
    version: str,
    files_dir: Path,
    *,
    commit: str | None,
    run_id: int | None = None,
) -> None:
    track = entry["track"]
    safe_version(version)
    files_dir = Path(files_dir)
    names = sorted(path.name for path in files_dir.iterdir() if path.is_file())
    if not names:
        raise ValueError(f"artifact for {pkg} is empty")
    if "bakery.toml" not in names:
        raise ValueError(f"artifact for {pkg} has no bakery.toml: {names}")
    sign_binaries(entry, files_dir)
    if track == "stable":
        if entry.get("promotion", True):
            promotion_gate(entry, pkg, version, commit)
        tag = release_tag_for(pkg, track, version)
        if entry.get("sign_binaries"):
            release = ensure_release(
                entry["repo"],
                tag,
                target_commitish=commit,
                title=release_title(pkg, track, version),
                prerelease=False,
            )
            for binary in entry.get("sign_binaries") or []:
                signature = files_dir / f"{binary}.minisig"
                if signature.is_file() and not DRY_RUN:
                    upload_release_asset(entry["repo"], release, signature)
    else:
        tag = release_tag_for(pkg, track, version)
        publish_github_release(
            entry["repo"],
            tag,
            release_title(pkg, track, version),
            files_dir,
            commit=commit,
            prerelease=True,
        )
    publish_dl(pkg, version, track, files_dir)
    suffix = f" run={run_id}" if run_id else ""
    log(f"published {pkg} {track} {version}{suffix} ({len(names)} files)")


def dev_version(repo: str, head_sha: str, timestamp_iso: str | None = None) -> str:
    tags = gh_get(f"/repos/{repo}/tags?per_page=100")
    stable = []
    for tag in tags or []:
        match = SEMVER.match(tag.get("name", ""))
        if match:
            stable.append(tuple(int(part) for part in match.groups()))
    if stable:
        major, minor, patch = max(stable)
    else:
        raw = gh_get(f"/repos/{repo}/contents/Cargo.toml")
        text = base64.b64decode(raw["content"]).decode("utf-8")
        match = re.search(r'(?m)^version\s*=\s*"(\d+)\.(\d+)\.(\d+)"', text)
        if not match:
            raise ValueError(f"no stable tag or Cargo.toml version for {repo}")
        major, minor, patch = (int(part) for part in match.groups())
    stamp = datetime.now(timezone.utc).strftime("%Y%m%d%H%M%S")
    if timestamp_iso:
        try:
            parsed = datetime.fromisoformat(timestamp_iso.replace("Z", "+00:00"))
            stamp = parsed.astimezone(timezone.utc).strftime("%Y%m%d%H%M%S")
        except ValueError:
            pass
    return f"{major}.{minor}.{patch + 1}-dev.{stamp}+{head_sha[:7]}"


def download_artifact(repo: str, artifact_id: int, token: str, dest: Path) -> None:
    gh_download(
        f"{GH_API}/repos/{repo}/actions/artifacts/{artifact_id}/zip",
        token,
        dest,
    )


def extract_zip(zip_path: Path, dest: Path) -> None:
    dest.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(zip_path) as archive:
        for member in archive.infolist():
            target = dest / member.filename
            resolved = target.resolve()
            if dest.resolve() not in resolved.parents and resolved != dest.resolve():
                raise ValueError(f"unsafe zip member {member.filename!r}")
        archive.extractall(dest)


def process_dev_beta(entry: dict, key: str, state: dict, token: str) -> None:
    repo = entry["repo"]
    branch_query = "&branch=main" if entry["track"] == "dev" else ""
    runs = gh_get(
        f"/repos/{repo}/actions/workflows/{entry['workflow']}/runs"
        f"?per_page=20&status=success{branch_query}",
        token,
    ).get("workflow_runs", [])
    if key not in state:
        state[key] = {"last_run_id": max((run["id"] for run in runs), default=0)}
        save_state(state)
        log(f"{key}: baseline at run {state[key]['last_run_id']}")
        return
    last = state.get(key, {}).get("last_run_id", 0)
    for workflow_run in sorted(runs, key=lambda item: item["id"]):
        if workflow_run["id"] <= last:
            continue
        if entry["track"] == "beta" and not RC_TAG.match(workflow_run.get("head_branch") or ""):
            continue
        artifacts = gh_get(
            f"/repos/{repo}/actions/runs/{workflow_run['id']}/artifacts", token
        ).get("artifacts", [])
        artifact = next(
            (item for item in artifacts if item.get("name") == entry["artifact"]), None
        )
        if not artifact:
            raise ValueError(f"run {workflow_run['id']} has no {entry['artifact']} artifact")
        with tempfile.TemporaryDirectory(prefix="breadway-art-") as tmp:
            tmp_path = Path(tmp)
            zip_path = tmp_path / "artifact.zip"
            download_artifact(repo, artifact["id"], token, zip_path)
            files_dir = tmp_path / "files"
            extract_zip(zip_path, files_dir)
            if entry.get("symbols_artifact"):
                symbol_artifact = next(
                    (item for item in artifacts if item.get("name") == entry["symbols_artifact"]),
                    None,
                )
                if not symbol_artifact:
                    log(f"WARNING {key}: run {workflow_run['id']} has no {entry['symbols_artifact']} artifact")
                else:
                    symbol_zip = tmp_path / "symbols.zip"
                    download_artifact(repo, symbol_artifact["id"], token, symbol_zip)
                    symbols_dir = tmp_path / "symbols"
                    extract_zip(symbol_zip, symbols_dir)
                    publish_symbols(symbols_dir)
            if entry["track"] == "dev":
                version = dev_version(repo, workflow_run["head_sha"], workflow_run.get("created_at"))
            else:
                version = (workflow_run.get("head_branch") or "").removeprefix("v")
            publish_package(
                entry,
                entry["pkg"],
                version,
                files_dir,
                commit=workflow_run.get("head_sha"),
                run_id=workflow_run["id"],
            )
        state.setdefault(key, {})["last_run_id"] = workflow_run["id"]
        save_state(state)
        log(f"{key}: processed run {workflow_run['id']}")


def group_version(entry: dict, staging_root: Path) -> str:
    versions = set()
    for product in entry["products"]:
        product_dir = Path(staging_root) / product
        found = [path.name for path in product_dir.iterdir() if path.is_dir()] if product_dir.is_dir() else []
        if len(found) != 1:
            raise ValueError(
                f"staged {product} must contain exactly one version dir, found {found}"
            )
        versions.add(found[0])
    if len(versions) != 1:
        raise ValueError(f"group products disagree on version: {versions}")
    return versions.pop()


def process_group_dev_beta(entry: dict, key: str, state: dict, token: str) -> None:
    repo = entry["repo"]
    branch_query = "&branch=main" if entry["track"] == "dev" else ""
    runs = gh_get(
        f"/repos/{repo}/actions/workflows/{entry['workflow']}/runs"
        f"?per_page=20&status=success{branch_query}",
        token,
    ).get("workflow_runs", [])
    if key not in state:
        state[key] = {"last_run_id": max((run["id"] for run in runs), default=0)}
        save_state(state)
        log(f"{key}: baseline at run {state[key]['last_run_id']}")
        return
    last = state.get(key, {}).get("last_run_id", 0)
    for workflow_run in sorted(runs, key=lambda item: item["id"]):
        if workflow_run["id"] <= last:
            continue
        if entry["track"] == "beta" and not RC_TAG.match(workflow_run.get("head_branch") or ""):
            continue
        artifacts = gh_get(
            f"/repos/{repo}/actions/runs/{workflow_run['id']}/artifacts", token
        ).get("artifacts", [])
        artifact = next(
            (item for item in artifacts if item.get("name") == entry["artifact"]), None
        )
        if not artifact:
            raise ValueError(f"run {workflow_run['id']} has no {entry['artifact']} artifact")
        with tempfile.TemporaryDirectory(prefix="breadway-group-") as tmp:
            tmp_path = Path(tmp)
            zip_path = tmp_path / "artifact.zip"
            download_artifact(repo, artifact["id"], token, zip_path)
            staging = tmp_path / "staging"
            extract_zip(zip_path, staging)
            version = group_version(entry, staging)
            for product in entry["products"]:
                product_entry = dict(entry)
                product_entry["pkg"] = product
                product_entry.pop("products", None)
                product_entry.pop("group", None)
                publish_package(
                    product_entry,
                    product,
                    version,
                    staging / product / version,
                    commit=workflow_run.get("head_sha"),
                    run_id=workflow_run["id"],
                )
        state.setdefault(key, {})["last_run_id"] = workflow_run["id"]
        save_state(state)
        log(f"{key}: processed run {workflow_run['id']}")


def process_stable(entry: dict, key: str, state: dict, token: str) -> int:
    repo = entry["repo"]
    tags = stable_tags(repo, token)
    if key not in state:
        state[key] = {
            "published": {tag: {"baseline": True} for tag in tags}
        }
        save_state(state)
        log(f"{key}: baseline with {len(tags)} stable tags")
        return 0
    published = state.setdefault(key, {}).setdefault("published", {})
    failures = 0
    for tag in tags:
        if tag in published:
            continue
        release = gh_get_optional(
            f"/repos/{repo}/releases/tags/{urllib.parse.quote(tag, safe='')}", token
        )
        if release is None:
            log(f"{key}: stable tag {tag} has no GitHub Release yet")
            continue
        try:
            publish_stable_release(entry, entry["pkg"], release, token, published)
        except ValueError as exc:
            failures += 1
            log(f"ERROR {key} release {tag} (permanent): {exc}")
            published[tag] = {"error": str(exc)[:200]}
            save_state(state)
    return failures


def fetch_repo_files(
    repo: str, tag: str, stage_dir: Path, repo_files: dict, token: str
) -> None:
    for dest_name, repo_path in repo_files.items():
        raw = gh_get(f"/repos/{repo}/contents/{repo_path}?ref={tag}", token)
        (stage_dir / dest_name).write_bytes(base64.b64decode(raw["content"]))


def publish_stable_release(
    entry: dict,
    pkg: str,
    release: dict,
    token: str,
    published: dict,
) -> None:
    repo = entry["repo"]
    tag = release["tag_name"]
    commit = gh_get(f"/repos/{repo}/commits/{tag}", token)["sha"]
    with tempfile.TemporaryDirectory(prefix="breadway-release-") as tmp:
        tmp_path = Path(tmp)
        stage_dir = tmp_path / "stage"
        stage_dir.mkdir()
        symbols_dir = tmp_path / "symbols"
        prefixes = entry.get("asset_prefixes")
        for asset in release.get("assets") or []:
            name = asset["name"]
            if (
                prefixes
                and not any(name.startswith(prefix) for prefix in prefixes)
                and name not in ("bakery.toml", "LICENSE")
            ):
                continue
            if name.endswith(".unstripped"):
                symbols_dir.mkdir(exist_ok=True)
                gh_download(
                    asset["browser_download_url"],
                    token,
                    symbols_dir / name.removesuffix(".unstripped"),
                )
            else:
                gh_download(asset["browser_download_url"], token, stage_dir / name)
        fetch_repo_files(repo, tag, stage_dir, entry.get("repo_files") or {}, token)
        if entry.get("symbols"):
            if symbols_dir.is_dir() and any(symbols_dir.iterdir()):
                publish_symbols(symbols_dir)
            else:
                log(f"WARNING {repo} {pkg}: release {tag} has no .unstripped assets; publishing without symbols")
        publish_package(entry, pkg, tag.removeprefix("v"), stage_dir, commit=commit)
    published[tag] = {"at": datetime.now(timezone.utc).isoformat()}
    log(f"{repo}|{pkg}|stable: published release {tag}")


def process_group_stable(entry: dict, key: str, state: dict, token: str) -> int:
    repo = entry["repo"]
    tags = stable_tags(repo, token)
    if key not in state:
        state[key] = {
            "published": {tag: {"baseline": True} for tag in tags}
        }
        save_state(state)
        log(f"{key}: baseline with {len(tags)} stable tags")
        return 0
    published = state.setdefault(key, {}).setdefault("published", {})
    failures = 0
    for tag in tags:
        if tag in published:
            continue
        release = gh_get_optional(
            f"/repos/{repo}/releases/tags/{urllib.parse.quote(tag, safe='')}", token
        )
        if release is None:
            log(f"{key}: stable tag {tag} has no GitHub Release yet")
            continue
        try:
            commit = gh_get(f"/repos/{repo}/commits/{tag}", token)["sha"]
            asset = next(
                (item for item in release.get("assets") or [] if item.get("name") == entry["artifact"]),
                None,
            )
            if not asset:
                raise ValueError(f"release {tag} has no {entry['artifact']} asset")
            with tempfile.TemporaryDirectory(prefix="breadway-group-release-") as tmp:
                tmp_path = Path(tmp)
                archive = tmp_path / "artifact.zip"
                gh_download(asset["browser_download_url"], token, archive)
                staging = tmp_path / "staging"
                extract_zip(archive, staging)
                version = group_version(entry, staging)
                if version != tag.removeprefix("v"):
                    raise ValueError(f"staged version {version} != tag {tag}")
                for product in entry["products"]:
                    product_entry = dict(entry)
                    product_entry["pkg"] = product
                    product_entry.pop("products", None)
                    product_entry.pop("group", None)
                    publish_package(
                        product_entry,
                        product,
                        version,
                        staging / product / version,
                        commit=commit,
                    )
        except ValueError as exc:
            failures += 1
            log(f"ERROR {key} release {tag} (permanent): {exc}")
            published[tag] = {"error": str(exc)[:200]}
            save_state(state)
            continue
        published[tag] = {"at": datetime.now(timezone.utc).isoformat()}
        save_state(state)
        log(f"{key}: published release {tag}")
    return failures


def cycle() -> int:
    config = load_json(CONFIG_PATH, {"entries": []})
    if not TOKEN:
        raise PublisherError("BREADWAY_RELEASE_TOKEN is required")
    state = load_json(STATE_PATH, {})
    if not isinstance(state, dict):
        raise PublisherError("publisher state must be a JSON object")
    failures = 0
    for entry in config.get("entries", []):
        if entry.get("products"):
            key = f"{entry['repo']}|group:{entry['track']}"
        else:
            pkg = entry.get("pkg")
            if not pkg:
                failures += 1
                log(f"ERROR config entry missing pkg, skipping: {entry!r}")
                continue
            key = f"{entry['repo']}|{pkg}|{entry['track']}"
            legacy = f"{entry['repo']}|{entry['track']}"
            if key not in state and legacy in state:
                state[key] = json.loads(json.dumps(state[legacy]))
                log(f"{key}: migrated state from legacy key {legacy}")
        try:
            if entry.get("products"):
                if entry["track"] == "stable":
                    failures += process_group_stable(entry, key, state, TOKEN)
                else:
                    process_group_dev_beta(entry, key, state, TOKEN)
            elif entry["track"] == "stable":
                failures += process_stable(entry, key, state, TOKEN)
            else:
                process_dev_beta(entry, key, state, TOKEN)
        except Exception as exc:  # keep other entries moving; retry next cycle
            failures += 1
            detail = ""
            if isinstance(exc, subprocess.CalledProcessError) and exc.stderr:
                detail = f" stderr_tail={exc.stderr.strip().splitlines()[-3:]!r}"
            log(f"ERROR {key}: {type(exc).__name__}: {exc}{detail}")
    save_state(state)
    return failures


def main() -> int:
    try:
        failures = cycle()
    except PublisherError as exc:
        print(f"github_publish.py: error: {exc}", file=sys.stderr)
        return 1
    return 1 if failures else 0


if __name__ == "__main__":
    raise SystemExit(main())
