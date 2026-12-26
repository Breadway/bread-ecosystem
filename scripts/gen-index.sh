#!/usr/bin/env bash
# Generate dl.breadway.dev/index.json (or a track-prefixed sibling; see
# TRACK below) from:
#   - registry/bread-ecosystem.toml         (product list)
#   - <PKG_ROOT>/<name>/bakery.toml         (per-product metadata, uploaded by release.yml)
#   - <PKG_ROOT>/                           (built binaries + sha256 files)
#
# Fallback for local dev: looks for ../name/bakery.toml (sibling repo checkout).
# Run on the build host after each product build, before the dl server is refreshed.
#
# TRACK selects which build track to generate an index for: "stable"
# (default; reads/writes DL_DIR directly, byte-for-byte the same behavior
# as before tracks existed), "beta", or "dev" (both read/write a
# DL_DIR/<track>/ subtree, so they never collide with stable's paths). A
# product with no release dir under the selected track's tree is skipped
# with a warning, same as an unreleased product is today; most products
# won't have a beta/dev build for a while after this lands.
# Requires: jq, python3 (tomllib, stdlib since 3.11), sha256sum, flock
set -euo pipefail

SCRIPT_DIR="${SCRIPT_DIR:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}"
DL_DIR="${DL_DIR:-/srv/breadway-dl}"
DL_BASE="${DL_BASE:-https://dl.breadway.dev}"
TRACK="${TRACK:-stable}"
GH_BASE="https://github.com"

if [[ "${TRACK}" == "stable" ]]; then
    PKG_ROOT="${DL_DIR}"
    URL_ROOT="${DL_BASE}"
    OUT="${DL_DIR}/index.json"
else
    PKG_ROOT="${DL_DIR}/${TRACK}"
    URL_ROOT="${DL_BASE}/${TRACK}"
    OUT="${DL_DIR}/${TRACK}/index.json"
fi

# Every repo's dev-release / beta-release workflow runs this after its own
# build, so two merges landing close together (e.g. breadbar + breadbox from
# one PR round) run it concurrently on the same self-hosted runner. Serialize
# on a per-track lock: without it both write into the same output dir and the
# second `mv` can fail with "No such file or directory" (the first already
# consumed the tmp), which `set -e` turns into a red publish job even though
# the index was written fine. Held for the whole run so the later invocation
# also sees the earlier one's freshly-published `latest` symlink.
_index_lock="${INDEX_LOCK:-$(dirname "${OUT}")/.gen-index.lock}"
if ! { exec {_lock_fd}>"${_index_lock}"; } 2>/dev/null; then
    _index_lock="${TMPDIR:-/tmp}/bread-gen-index-${TRACK}.lock"
    exec {_lock_fd}>"${_index_lock}"
fi
flock "${_lock_fd}"

# Read the product list from the registry TOML instead of a hardcoded array.
product_list="$(python3 - "${SCRIPT_DIR}/registry/bread-ecosystem.toml" <<'PY'
import tomllib, sys
with open(sys.argv[1], 'rb') as f:
    d = tomllib.load(f)
if not d['products']:
    raise ValueError('empty product registry')
for p in d['products']:
    print(p['name'], p['repo'])
PY
)"
mapfile -t products <<<"$product_list"

# Build a JSON package entry for one product.
# $1 = product name, $2 = github repo slug
build_package_json() {
    local name="$1"
    local repo="$2"

    # Find the latest version dir under PKG_ROOT/<name>/
    local pkg_dir="${PKG_ROOT}/${name}"
    if [[ ! -d "${pkg_dir}" ]]; then
        echo "  warning: no release dir for ${name} at ${pkg_dir}" >&2
        return 1
    fi

    # The latest symlink must point to the current version dir.
    local latest_link="${pkg_dir}/latest"
    if [[ ! -L "${latest_link}" ]]; then
        echo "  warning: no 'latest' symlink for ${name}" >&2
        return 1
    fi
    local version_dir
    version_dir="$(readlink -f "${latest_link}")"
    local version
    version="$(basename "${version_dir}")"

    # Locate bakery.toml. The release workflow copies it into the version dir
    # alongside the binaries (${version_dir}/bakery.toml). Fall back to a
    # sibling repo checkout for local dev use. Done before the binaries loop
    # below so license_file/desktop_file (if declared) can be excluded from
    # it by name; otherwise they'd get swept up as "binaries" with no
    # checksum, the same gotcha this loop's other exclusions guard against.
    local bakery_toml="${version_dir}/bakery.toml"
    if [[ ! -f "${bakery_toml}" ]]; then
        bakery_toml="${SCRIPT_DIR}/../${name}/bakery.toml"
    fi
    if [[ ! -f "${bakery_toml}" ]]; then
        echo "ERROR: bakery.toml not found for ${name}: the release workflow must copy it to \${PKG_ROOT}/${name}/\${VERSION}/bakery.toml" >&2
        return 2
    fi

    local metadata license_file_name desktop_file_name data_archive_name
    metadata="$(python3 - "${bakery_toml}" "${version_dir}" <<'PY'
import hashlib, json, sys, tomllib
from pathlib import Path

root = Path(sys.argv[2])
with open(sys.argv[1], 'rb') as f:
    data = tomllib.load(f)

def checksum(name):
    if not name or Path(name).name != name:
        raise ValueError(f'invalid artifact: {name!r}')
    # Older releases omit declared files. Publishing one product regenerates
    # every entry, so this must not block the whole index.
    if not (root / name).is_file():
        print(f'  warning: declared artifact {name!r} not found in {root}', file=sys.stderr)
        return ''
    with (root / name).open('rb') as f:
        return hashlib.file_digest(f, 'sha256').hexdigest()

result = {'description': data.get('description', ''), 'services': [], 'config': None}
if not isinstance(result['description'], str):
    raise ValueError('expected a description string')
for key in ['system_deps', 'optional_system_deps', 'bread_deps', 'post_install']:
    section = data.get('install', {}) if key == 'post_install' else data
    values = section.get(key, [])
    if not isinstance(values, list) or not all(isinstance(x, str) for x in values):
        raise ValueError(f'{key} must be a string array')
    result[key] = values
if not isinstance(data.get('service', []), list):
    raise ValueError('expected service array')
for svc in data.get('service', []):
    enable = svc.get('enable', False)
    if not isinstance(enable, bool):
        raise ValueError('service.enable must be a boolean')
    result['services'].append(dict(unit=svc['unit'], enable=enable, sha256=checksum(svc['unit'])))
if 'config' in data:
    cfg = data['config']
    if not isinstance(cfg['dir'], str) or not cfg['dir']:
        raise ValueError('expected config.dir')
    result['config'] = {'dir': cfg['dir']}
    if 'example' in cfg:
        result['config'].update(example=cfg['example'], example_sha256=checksum(cfg['example']))
for key in ['license_file', 'desktop_file', 'data_archive']:
    digest = checksum(data[key]) if key in data else ''
    result[key] = data.get(key) if digest else None
    result[key + '_sha256'] = digest or None
print(json.dumps(result))
PY
    )" || return 2
    license_file_name="$(jq -r '.license_file // empty' <<<"$metadata")"
    desktop_file_name="$(jq -r '.desktop_file // empty' <<<"$metadata")"
    data_archive_name="$(jq -r '.data_archive // empty' <<<"$metadata")"

    # Collect all binaries in the version dir (executables only; skip metadata files).
    local binaries_json="[]"
    for bin_path in "${version_dir}"/*; do
        [[ "${bin_path}" == *.sha256 ]]  && continue
        [[ "${bin_path}" == *.toml ]]    && continue
        # Systemd units ship next to the binaries but are not binaries. Skip
        # every unit type, not just .service: breadbug-status.timer was being
        # collected as an executable artifact with no .sha256 beside it, so
        # the index published it with an empty checksum and bakery refused to
        # install the whole package (ECO-87). The whole set stays together so
        # the next unit type cannot repeat it: service, socket, device, mount,
        # automount, swap, target, path, timer, slice and scope.
        [[ "${bin_path}" =~ \.(service|socket|device|mount|automount|swap|target|path|timer|slice|scope)$ ]] && continue
        [[ "${bin_path}" == *.css ]]     && continue
        [[ "${bin_path}" == *.txt ]]     && continue
        [[ "${bin_path}" == *.minisig ]] && continue
        [[ -n "${license_file_name}" && "${bin_path}" == "${version_dir}/${license_file_name}" ]] && continue
        [[ -n "${desktop_file_name}" && "${bin_path}" == "${version_dir}/${desktop_file_name}" ]] && continue
        [[ -n "${data_archive_name}" && "${bin_path}" == "${version_dir}/${data_archive_name}" ]] && continue
        [[ -f "${bin_path}" ]] || continue
        local bin_name
        bin_name="$(basename "${bin_path}")"

        # A file without a .sha256 sidecar is not a shipped binary: it is a
        # sidecar (config .toml.example, LICENSE, dev-deps.lock.txt, ...) that
        # no exclusion rule above knows by name. Treat it as one rather than
        # letting it leak into the binaries list with an empty sha256 -
        # install.rs refuses unverified downloads, so such an entry breaks
        # every client at install time (breadram's dev index shipped both its
        # config example and its LICENSE as "binaries" this way, and
        # `bakery install breadram` failed with "index entry has no sha256").
        local sha256_path="${bin_path}.sha256"
        if [[ ! -f "${sha256_path}" ]]; then
            echo "  warning: skipped '${bin_name}' in ${version_dir}: no .sha256 sidecar (treated as sidecar, not binary)" >&2
            continue
        fi
        local sha256
        sha256="$(awk '{print $1}' "${sha256_path}")"
        if [[ ! $sha256 =~ ^[0-9a-f]{64}$ ]]; then
            echo "ERROR: invalid checksum in ${sha256_path}" >&2
            return 2
        fi
        local dl_url="${URL_ROOT}/${name}/${version}/${bin_name}"
        # dev/beta builds never get a real GitHub Release (see the dev/beta
        # CI workflows, that step is intentionally skipped for those
        # tracks), so github_url just mirrors dl_url rather than pointing at
        # a release asset that doesn't exist.
        local gh_url
        if [[ "${TRACK}" == "stable" ]]; then
            gh_url="${GH_BASE}/${repo}/releases/download/v${version}/${bin_name}"
        else
            gh_url="${dl_url}"
        fi

        local entry
        entry="$(jq -n \
            --arg name "${bin_name}" \
            --arg dl_url "${dl_url}" \
            --arg github_url "${gh_url}" \
            --arg sha256 "${sha256}" \
            '{name: $name, dl_url: $dl_url, github_url: $github_url, sha256: $sha256}')"
        binaries_json="$(jq -n --argjson arr "${binaries_json}" --argjson e "${entry}" '$arr + [$e]')"
    done

    jq --arg name "$name" --arg version "$version" --argjson binaries "$binaries_json" \
        '. + {name: $name, version: $version, binaries: $binaries}' <<<"$metadata"
}

# Assemble the full index.
# INDEX_MERGE_BASE lets a runner that only has this one product's version
# directory (a GitHub-hosted runner, or a local targeted rebuild) update that
# product entry while carrying every other package forward from the current
# published index instead of dropping them.
packages_json="{}"
if [[ -n "${INDEX_MERGE_BASE:-}" ]]; then
    if [[ ! -f "${INDEX_MERGE_BASE}" ]]; then
        echo "ERROR: INDEX_MERGE_BASE=${INDEX_MERGE_BASE} does not exist" >&2
        exit 1
    fi
    packages_json="$(jq -c '.packages // {}' "${INDEX_MERGE_BASE}")"
fi
for entry in "${products[@]}"; do
    name="$(echo "${entry}" | awk '{print $1}')"
    repo="$(echo "${entry}" | awk '{print $2}')"
    echo "processing ${name}…"
    pkg="$(build_package_json "${name}" "${repo}")" || {
        rc=$?
        if [[ $rc == 1 && ! -L "${PKG_ROOT}/${name}/latest" ]]; then continue; fi
        echo "ERROR: refusing to publish invalid package ${name}" >&2
        exit 1
    }
    [[ -z "${pkg}" ]] && { echo "  skipping ${name}: no output"; continue; }
    packages_json="$(jq -n --argjson m "${packages_json}" --arg k "${name}" --argjson v "${pkg}" '$m + {($k): $v}')"
done

_out_tmp="$(mktemp -u "${OUT}.XXXXXX")"
jq -n \
    --arg version "1" \
    --arg generated_at "$(date -u +"%Y-%m-%dT%H:%M:%SZ")" \
    --argjson packages "${packages_json}" \
    '{version: $version, generated_at: $generated_at, packages: $packages}' \
    > "${_out_tmp}"
mv -f "${_out_tmp}" "${OUT}"

echo "wrote ${OUT}"

# Sign the index so `bakery` can verify it before trusting a single byte.
# Every artifact sha256 and post_install hook string lives inside index.json,
# so a valid signature over these raw bytes transitively covers all of it;
# no separate per-artifact signing is needed.
#
# MINISIGN_SEC_KEY must point at the *secret* key file generated with
# `minisign -G`. It is intentionally never read from inside either git repo;
# point it at wherever the key actually lives on the machine that runs this
# script (e.g. a root-only path on the build host), and set MINISIGN_SEC_KEY_PASSWORD
# too if the key was generated with a password.
#
# This step is a no-op (with a loud warning) if the key isn't configured, so
# existing unsigned publishing flows don't break until the key is actually
# wired up; see the handoff note in the fix commit for this repo.
if [[ -n "${MINISIGN_SEC_KEY:-}" ]]; then
    if [[ ! -f "${MINISIGN_SEC_KEY}" ]]; then
        echo "ERROR: MINISIGN_SEC_KEY=${MINISIGN_SEC_KEY} does not exist" >&2
        exit 1
    fi
    if ! command -v minisign >/dev/null 2>&1; then
        echo "ERROR: MINISIGN_SEC_KEY is set but the 'minisign' binary is not installed" >&2
        exit 1
    fi
    _sig_tmp="$(mktemp -u "${OUT}.minisig.XXXXXX")"
    sign_args=(-S -s "${MINISIGN_SEC_KEY}" -m "${OUT}" -x "${_sig_tmp}")
    if [[ -n "${MINISIGN_SEC_KEY_PASSWORD:-}" ]]; then
        MINISIGN_PASSWORD="${MINISIGN_SEC_KEY_PASSWORD}" minisign "${sign_args[@]}" </dev/null
    else
        # -W: the key has no password (matches how CI-facing signing keys are
        # normally generated, since there's no human to type a passphrase).
        minisign -W "${sign_args[@]}" </dev/null
    fi
    mv -f "${_sig_tmp}" "${OUT}.minisig"
    echo "signed ${OUT} -> ${OUT}.minisig"
else
    echo "WARNING: MINISIGN_SEC_KEY not set: index.json was NOT signed." >&2
    echo "         bakery clients built with signature verification will reject" >&2
    echo "         this index. Set MINISIGN_SEC_KEY before running this in" >&2
    echo "         production once the signing key has been provisioned." >&2
fi
