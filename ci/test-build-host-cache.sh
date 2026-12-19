#!/usr/bin/env bash
# End-to-end checks for the CI host cache wiring (ECO-102) with a fake Docker
# that really executes the container payload build.sh constructs, and a fake
# findmnt that emulates real mount resolution.
#
# The fake docker run translates the -v mounts build.sh passes (/cargo-target,
# /workspace, /bread-ci/copy-artifacts.sh) to their host paths and runs the
# payload script against them, with a stub cargo that writes release
# artifacts into CARGO_TARGET_DIR. That exercises the real copyback path
# (build.sh -> docker run -> cargo -> copy-artifacts.sh -> checkout target/)
# instead of only logging argv, which is what bakery/theme release workflows
# read (target/release/<binary>).
set -euo pipefail

CI_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TMP="$(mktemp -d)"
trap 'rm -rf "${TMP}"' EXIT

mkdir -p "${TMP}/bin" "${TMP}/home" "${TMP}/active" \
    "${TMP}/media" "${TMP}/repo" \
    "${TMP}/bakery-workspace/src" "${TMP}/theme-workspace/src" \
    "${TMP}/lock-a/src" "${TMP}/lock-b/src"
: >"${TMP}/docker.log"

# Operator values must not leak into the scenarios below.
unset BREAD_CI_CACHE_ROOT BREAD_CI_HOST_CACHE BREAD_CI_HOST_CACHE_UUID \
    BREAD_CI_COPY_TARGET BREAD_CI_LOCK_WAIT FAKE_ARTIFACT_NAME \
    FAKE_DOCKER_SLEEP FAKE_WAIT_FOR_PEER || true

cat >"${TMP}/bin/findmnt" <<'EOF'
#!/usr/bin/env bash
# Emulate real findmnt mount resolution: --mountpoint succeeds only when the
# path is itself the mountpoint; --target walks up to the owning filesystem
# and fails when the path does not exist (ECO-146).
set -euo pipefail
mode=""
path=""
for arg in "$@"; do
    case "${arg}" in
        --mountpoint|--target) mode="${arg}" ;;
        -*) ;;
        UUID) ;;
        *) path="${arg}" ;;
    esac
done
mount_root="${FAKE_MOUNT_DIR:?}"
case "${path}" in
    "${mount_root}")
        echo "test-uuid"
        ;;
    "${mount_root}"/*)
        if [[ "${mode}" == "--target" && -e "${path}" ]]; then
            echo "test-uuid"
        else
            exit 1
        fi
        ;;
    *)
        if [[ "${mode}" == "--target" && -e "${path}" ]]; then
            echo "rootfs-uuid"
        else
            exit 1
        fi
        ;;
esac
EOF
chmod +x "${TMP}/bin/findmnt"

cat >"${TMP}/bin/cargo" <<'EOF'
#!/usr/bin/env bash
# Stub cargo: simulate `cargo build --release` by writing a release binary
# and build-script out/ directories (both cargo layouts) into the target dir.
set -euo pipefail
: "${CARGO_TARGET_DIR:?}"
bin_name="${FAKE_ARTIFACT_NAME:-demo}"
mkdir -p "${CARGO_TARGET_DIR}/release/deps" \
    "${CARGO_TARGET_DIR}/release/build/${bin_name}-abc123/out" \
    "${CARGO_TARGET_DIR}/release/build/${bin_name}/def456/out"
printf '#!/bin/sh\necho fake %s\n' "${bin_name}" >"${CARGO_TARGET_DIR}/release/${bin_name}"
chmod +x "${CARGO_TARGET_DIR}/release/${bin_name}"
printf 'obj\n' >"${CARGO_TARGET_DIR}/release/deps/libdemo.rlib"
printf 'license\n' >"${CARGO_TARGET_DIR}/release/build/${bin_name}-abc123/out/LICENSE"
printf 'license\n' >"${CARGO_TARGET_DIR}/release/build/${bin_name}/def456/out/LICENSE"
EOF
chmod +x "${TMP}/bin/cargo"

cat >"${TMP}/bin/docker" <<'EOF'
#!/usr/bin/env bash
# Executing fake docker. `build` is a no-op. `run` parses the -v/-e mounts
# build.sh passes, optionally records overlap with a peer build (the
# test-build-lock.sh pattern), then runs the payload script build.sh handed
# to `bash -c`, translated from container paths to the host bind-mount paths.
set -euo pipefail
echo "docker $*" >>"${FAKE_DOCKER_LOG}"
[[ "${1:-}" == "run" ]] || exit 0
shift

target_host=""
workspace_host=""
copy_script_host=""
copy_target="artifacts"
image=""
declare -a cmd=()
while [[ $# -gt 0 ]]; do
    case "$1" in
        -v)
            spec="$2"
            host="${spec%%:*}"
            rest="${spec#*:}"
            cont="${rest%%:*}"
            case "${cont}" in
                /cargo-target) target_host="${host}" ;;
                /workspace) workspace_host="${host}" ;;
                /bread-ci/copy-artifacts.sh) copy_script_host="${host}" ;;
            esac
            shift 2
            ;;
        -e)
            case "$2" in
                BREAD_CI_COPY_TARGET=*) copy_target="${2#*=}" ;;
            esac
            shift 2
            ;;
        --user|-w) shift 2 ;;
        --rm) shift ;;
        bread-ci:*) image="$1"; shift; cmd=("$@"); break ;;
        *) shift ;;
    esac
done
[[ -n "${image}" && -n "${target_host}" && -n "${workspace_host}" && -n "${copy_script_host}" ]]

active_dir="${FAKE_ACTIVE_DIR:-}"
active=""
if [[ -n "${active_dir}" ]]; then
    product="${image#bread-ci:}"
    active="${active_dir}/${product}.active"
    if ! mkdir "${active}" 2>/dev/null; then
        touch "${FAKE_TEST_COLLISION:?}"
        exit 1
    fi
    trap 'rmdir "${active}" 2>/dev/null || true' EXIT
    if [[ "${FAKE_WAIT_FOR_PEER:-0}" == "1" ]]; then
        for _ in $(seq 1 100); do
            active_count="$(find "${active_dir}" -mindepth 1 -maxdepth 1 -type d -name '*.active' | wc -l)"
            if (( active_count >= 2 )); then
                touch "${FAKE_TEST_PARALLEL:?}"
                break
            fi
            sleep 0.02
        done
    fi
fi
sleep "${FAKE_DOCKER_SLEEP:-0}"

# cmd is: bash -c <script> bash <cargo args...>. Translate the container
# paths in the script to the host bind-mount paths and run it for real, so
# the stub cargo above writes artifacts and the real copy-artifacts.sh
# copies them back into the checkout.
script="${cmd[2]}"
script="${script//\/bread-ci\/copy-artifacts.sh/${copy_script_host}}"
script="${script//\/cargo-target/${target_host}}"
script="${script//\/workspace/${workspace_host}}"
export CARGO_TARGET_DIR="${target_host}"
export BREAD_CI_COPY_TARGET="${copy_target}"
rc=0
bash -c "${script}" bash "${cmd[@]:4}" || rc=$?
exit "${rc}"
EOF
chmod +x "${TMP}/bin/docker"

export PATH="${TMP}/bin:${PATH}"
export HOME="${TMP}/home"
export FAKE_DOCKER_LOG="${TMP}/docker.log"
export FAKE_MOUNT_DIR="${TMP}/media"
export FAKE_ACTIVE_DIR="${TMP}/active"
export FAKE_TEST_COLLISION="${TMP}/collision"
export FAKE_TEST_PARALLEL="${TMP}/parallel"
export HOST_CACHE="${TMP}/media/build-cache/CI/breadway"

fail() {
    echo "FAIL: $*" >&2
    exit 1
}

docker_run_count() {
    grep -c '^docker run ' "${FAKE_DOCKER_LOG}" || true
}

run_host_build() {
    local product="$1" repo="$2"
    shift 2
    PATH="${TMP}/bin:${PATH}" \
        HOME="${TMP}/home" \
        BREAD_CI_CACHE_ROOT="${TMP}/cache" \
        BREAD_CI_HOST_CACHE="${HOST_CACHE}" \
        BREAD_CI_HOST_CACHE_UUID="test-uuid" \
        bash "${CI_DIR}/build.sh" "${product}" "${repo}" "$@"
}

# Legacy mode still uses the per-product directory under BREAD_CI_CACHE_ROOT.
BREAD_CI_CACHE_ROOT="${TMP}/cache" "${CI_DIR}/build.sh" demo "${TMP}/repo" cargo build --release
[[ -d "${TMP}/cache/target-demo" ]] || fail "legacy target directory missing"

# Host mode writes targets and a lease record under the selected root. The
# root sits below the fake mount, so this also covers the ECO-146 lookup:
# --mountpoint cannot resolve it, --target can.
run_host_build demo "${TMP}/repo" cargo build --release
KEY="$(cd "${CI_DIR}" && python3 host_cache.py key demo)"
[[ -d "${TMP}/media/build-cache/CI/breadway/targets/${KEY}" ]] || fail "host target directory missing"
[[ -f "${TMP}/media/build-cache/CI/breadway/state/${KEY}.json" ]] || fail "lease record missing"
grep -q '"target":' "${TMP}/media/build-cache/CI/breadway/state/${KEY}.json" || fail "lease record shape"

# A wrong filesystem UUID must refuse before docker runs.
runs_before="$(docker_run_count)"
if BREAD_CI_CACHE_ROOT="${TMP}/cache3" \
   BREAD_CI_HOST_CACHE="${HOST_CACHE}" \
   BREAD_CI_HOST_CACHE_UUID="wrong-uuid" \
   "${CI_DIR}/build.sh" demo "${TMP}/repo" true >/dev/null 2>&1; then
    fail "wrong UUID was accepted"
fi
[[ "$(docker_run_count)" == "${runs_before}" ]] || fail "wrong UUID reached docker run"

# An unset UUID must refuse too.
if BREAD_CI_CACHE_ROOT="${TMP}/cache4" \
   BREAD_CI_HOST_CACHE="${HOST_CACHE}" \
   "${CI_DIR}/build.sh" demo "${TMP}/repo" true >/dev/null 2>&1; then
    fail "unset UUID was accepted"
fi

# Bakery copyback in host mode: the release workflow reads
# target/release/bakery out of the checkout, so the payload build.sh runs in
# the container must produce it there from the host-cache target dir.
FAKE_ARTIFACT_NAME=bakery run_host_build bakery "${TMP}/bakery-workspace/src" cargo build --release --locked
BAKERY_KEY="$(cd "${CI_DIR}" && python3 host_cache.py key bakery)"
[[ -x "${TMP}/bakery-workspace/src/target/release/bakery" ]] || fail "bakery binary missing from checkout target/release after copyback"
[[ -f "${TMP}/bakery-workspace/src/target/release/build/bakery-abc123/out/LICENSE" ]] || fail "bakery build-script out/ (old layout) not copied back"
[[ -f "${TMP}/bakery-workspace/src/target/release/build/bakery/def456/out/LICENSE" ]] || fail "bakery build-script out/ (nested layout) not copied back"
[[ ! -e "${TMP}/bakery-workspace/src/target/release/deps" ]] || fail "deps/ copied back; copyback must stay artifact-only"
[[ -x "${HOST_CACHE}/targets/${BAKERY_KEY}/release/bakery" ]] || fail "bakery binary missing from host-cache target dir"
grep -q "\"target\": \"${HOST_CACHE}/targets/${BAKERY_KEY}\"" "${HOST_CACHE}/state/${BAKERY_KEY}.json" || fail "bakery lease record does not point at its host target"

# Theme copyback in host mode, same contract for bread-theme.
FAKE_ARTIFACT_NAME=bread-theme run_host_build bread-theme "${TMP}/theme-workspace/src" cargo build --release --locked
[[ -x "${TMP}/theme-workspace/src/target/release/bread-theme" ]] || fail "bread-theme binary missing from checkout target/release after copyback"

# Two builds of the same product contend for one host lease: the second
# waits for the flock build.sh holds on fd 9 (default wait 3600s) and then
# runs. Overlap is detected with the active-marker pattern from
# test-build-lock.sh, here against the host-cache lock file.
export FAKE_DOCKER_SLEEP=0.4
run_host_build bakery "${TMP}/lock-a/src" cargo build --release &
first_pid=$!
run_host_build bakery "${TMP}/lock-b/src" cargo build --release &
second_pid=$!
wait "${first_pid}"
wait "${second_pid}"
unset FAKE_DOCKER_SLEEP
[[ ! -e "${TMP}/collision" ]] || fail "same-product host-cache builds overlapped"

# Different products hold different leases and run at the same time.
export FAKE_DOCKER_SLEEP=0.4
export FAKE_WAIT_FOR_PEER=1
run_host_build bakery "${TMP}/lock-a/src" cargo build --release &
first_pid=$!
run_host_build bread-theme "${TMP}/theme-workspace/src" cargo build --release &
second_pid=$!
wait "${first_pid}"
wait "${second_pid}"
unset FAKE_DOCKER_SLEEP FAKE_WAIT_FOR_PEER
[[ -e "${TMP}/parallel" ]] || fail "different-product host-cache builds did not overlap"

# A second same-product build that cannot wait fails closed: with
# BREAD_CI_LOCK_WAIT=0 it must time out before docker runs, while the first
# build completes normally. This is the real build.sh semantics (wait, then
# fail) rather than fail-fast.
export FAKE_DOCKER_SLEEP=2
run_host_build bakery "${TMP}/lock-a/src" cargo build --release &
first_pid=$!
for _ in $(seq 1 100); do
    [[ -d "${TMP}/active/bakery.active" ]] && break
    sleep 0.05
done
[[ -d "${TMP}/active/bakery.active" ]] || fail "first build never reached docker run; timeout scenario not exercised"
runs_before="$(docker_run_count)"
if BREAD_CI_LOCK_WAIT=0 run_host_build bakery "${TMP}/lock-b/src" cargo build --release >"${TMP}/timeout.out" 2>&1; then
    fail "second build with BREAD_CI_LOCK_WAIT=0 was accepted while the lease was held"
fi
grep -q "timed out waiting for the bakery build lock" "${TMP}/timeout.out" || fail "second build did not report the lock timeout"
[[ "$(docker_run_count)" == "${runs_before}" ]] || fail "timed-out build reached docker run"
wait "${first_pid}"
unset FAKE_DOCKER_SLEEP

echo "PASS: legacy and host cache wiring, lease record, fail-closed UUID checks, bakery/theme copyback, same-product wait, cross-product concurrency and lock timeout"
