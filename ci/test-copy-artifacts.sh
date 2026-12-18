#!/usr/bin/env bash
# ci/copy-artifacts.sh must copy a profile directory that has binaries but no
# deps/ (the host cache lease can prune deps/), and must still skip a
# directory with neither (INFRA-447).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# The script under test honours BREAD_CI_COPY_TARGET=all; this test covers the
# default artifact-only mode, so do not inherit an operator value.
unset BREAD_CI_COPY_TARGET
TEST_ROOT="$(mktemp -d)"
trap 'rm -rf "${TEST_ROOT}"' EXIT

SRC="${TEST_ROOT}/src"
DEST="${TEST_ROOT}/dest"
mkdir -p "${SRC}/release" "${SRC}/debug/deps" "${SRC}/junk" \
    "${SRC}/release/build/crate-hash/out" \
    "${SRC}/release/build/breadmill/9883fe6c1dbe4fb8/out" \
    "${SRC}/release/build/breadmill/9883fe6c1dbe4fb8/outside" \
    "${SRC}/debug/build/breadmill/9883fe6c1dbe4fb8/out"
printf '#!/bin/sh\n' >"${SRC}/release/breadpad"
chmod +x "${SRC}/release/breadpad"
printf 'obj\n' >"${SRC}/release/breadpad.d"
printf 'lib\n' >"${SRC}/debug/deps/libx.rlib"
printf 'bin\n' >"${SRC}/debug/tool"
chmod +x "${SRC}/debug/tool"
printf 'not a profile\n' >"${SRC}/junk/readme"
printf 'license\n' >"${SRC}/release/build/crate-hash/out/LICENSE"
# Cargo 1.100 layout: build/<crate>/<hash>/out (ECO-134). The sibling
# build_script_build executable and outside/ directory must not be copied:
# only the out/ directory itself is an artifact later steps read.
printf 'license\n' >"${SRC}/release/build/breadmill/9883fe6c1dbe4fb8/out/LICENSE"
printf 'bin\n' >"${SRC}/release/build/breadmill/9883fe6c1dbe4fb8/build_script_build"
printf 'not output\n' >"${SRC}/release/build/breadmill/9883fe6c1dbe4fb8/outside/LICENSE"
printf 'license\n' >"${SRC}/debug/build/breadmill/9883fe6c1dbe4fb8/out/LICENSE"

bash "${SCRIPT_DIR}/copy-artifacts.sh" "${SRC}" "${DEST}"

[ -x "${DEST}/release/breadpad" ] || { echo "FAIL: release binary not copied"; exit 1; }
[ -f "${DEST}/release/breadpad.d" ] || { echo "FAIL: release top-level file not copied"; exit 1; }
[ -x "${DEST}/debug/tool" ] || { echo "FAIL: debug binary not copied"; exit 1; }
[ ! -e "${DEST}/debug/deps" ] || { echo "FAIL: debug/deps copied"; exit 1; }
[ ! -e "${DEST}/junk" ] || { echo "FAIL: junk directory copied"; exit 1; }
[ -f "${DEST}/release/build/breadmill/9883fe6c1dbe4fb8/out/LICENSE" ] || { echo "FAIL: cargo 1.100 nested build-script output not copied"; exit 1; }
[ -f "${DEST}/debug/build/breadmill/9883fe6c1dbe4fb8/out/LICENSE" ] || { echo "FAIL: debug cargo 1.100 nested build-script output not copied"; exit 1; }
[ ! -e "${DEST}/release/build/breadmill/9883fe6c1dbe4fb8/build_script_build" ] || { echo "FAIL: build script executable copied"; exit 1; }
[ ! -e "${DEST}/release/build/breadmill/9883fe6c1dbe4fb8/outside" ] || { echo "FAIL: non-out build subdirectory copied"; exit 1; }
# Pinned heuristic: any directory with an executable top-level file is treated
# as a profile. That is the price of not depending on deps/, which the cache
# lease can prune. A non-executable junk file stays skipped (asserted above).
mkdir -p "${SRC}/tmp"
printf '#!/bin/sh\n' >"${SRC}/tmp/stray-tool"
chmod +x "${SRC}/tmp/stray-tool"
bash "${SCRIPT_DIR}/copy-artifacts.sh" "${SRC}" "${DEST}"
[ -x "${DEST}/tmp/stray-tool" ] || { echo "FAIL: executable-bearing dir no longer copied"; exit 1; }
[ -f "${DEST}/release/build/crate-hash/out/LICENSE" ] || { echo "FAIL: build-script output not copied"; exit 1; }
echo "PASS"
