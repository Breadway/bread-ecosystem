#!/usr/bin/env bash
# Verify the copyback decision of ci/copy-artifacts.sh: by default only the
# files later workflow steps consume are copied out of the persistent cargo
# target cache, and BREAD_CI_COPY_TARGET=all restores the full copy.
#
# build.sh used to `cp -a` the whole cache back after every command, which
# copied 10-22 GiB (every profile's deps/, incremental/ and .fingerprint/)
# after each check/test step and dominated CI wall time (ECO-110).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TEST_ROOT="$(mktemp -d)"
trap 'rm -rf "${TEST_ROOT}"' EXIT

SRC="${TEST_ROOT}/cache"
DEST="${TEST_ROOT}/dest"
mkdir -p \
    "${SRC}/debug/deps" \
    "${SRC}/debug/incremental" \
    "${SRC}/debug/.fingerprint" \
    "${SRC}/release/deps" \
    "${SRC}/release/build/foo-123/out"
touch \
    "${SRC}/debug/breadpad" \
    "${SRC}/debug/breadpad.d" \
    "${SRC}/debug/deps/dep1.rlib" \
    "${SRC}/debug/incremental/inc1" \
    "${SRC}/release/libbar.rlib" \
    "${SRC}/release/build/foo-123/out/generated.h"

fail() { echo "FAIL: $*" >&2; exit 1; }

bash "${SCRIPT_DIR}/copy-artifacts.sh" "${SRC}" "${DEST}"

[ -f "${DEST}/debug/breadpad" ] || fail "debug artifact not copied"
[ -f "${DEST}/debug/breadpad.d" ] || fail "debug artifact metadata not copied"
[ -f "${DEST}/release/libbar.rlib" ] || fail "release artifact not copied"
[ -f "${DEST}/release/build/foo-123/out/generated.h" ] || fail "build-script output not copied"
[ ! -e "${DEST}/debug/deps" ] || fail "deps/ was copied on the default path"
[ ! -e "${DEST}/debug/incremental" ] || fail "incremental/ was copied on the default path"
[ ! -e "${DEST}/debug/.fingerprint" ] || fail ".fingerprint/ was copied on the default path"
[ ! -e "${DEST}/release/deps" ] || fail "release deps/ was copied on the default path"

DEST_ALL="${TEST_ROOT}/dest-all"
BREAD_CI_COPY_TARGET=all bash "${SCRIPT_DIR}/copy-artifacts.sh" "${SRC}" "${DEST_ALL}"

[ -f "${DEST_ALL}/debug/deps/dep1.rlib" ] || fail "full copy did not copy deps/"
[ -f "${DEST_ALL}/debug/incremental/inc1" ] || fail "full copy did not copy incremental/"

echo "copy-artifacts.sh copies only consumed artifacts by default, the whole cache with BREAD_CI_COPY_TARGET=all"
