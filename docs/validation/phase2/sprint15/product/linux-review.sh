#!/usr/bin/env bash
# Run inside the pinned x86_64 manylinux image with Rust 1.90.0, the locked
# Cargo cache, and release/tool-requirements.txt installed in the active venv.
set -euo pipefail
repo=$(git rev-parse --show-toplevel)
cd "$repo"
revision=$(git rev-parse HEAD)
work=${1:?supply a fresh writable build directory}
old_assets=${2:?supply the v0.2 distribution directory}
logs="$work/logs"
mkdir -p "$logs" "$work/upgrades"
export CARGO_INCREMENTAL=0 CARGO_NET_OFFLINE=true RUSTUP_TOOLCHAIN=1.90.0
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_TERM_COLOR=never
test "$(uname -m)" = x86_64
test "$(getconf GNU_LIBC_VERSION)" = "glibc 2.28"
test -z "$(git status --porcelain --untracked-files=no)"
{
    printf 'revision=%s\n' "$revision"
    uname -a
    getconf GNU_LIBC_VERSION
    rustc -vV
    cargo --version
    python --version
} > "$logs/environment.txt"
notices="$repo/release/v0.3"
export CARGO_TARGET_DIR="$work/build"
python release/build_platform.py --output "$work/assets" --host-dir "$work/host" \
    --notices "$notices" 2>&1 | tee "$logs/release-build.log"
python release/platform_checks.py --artifacts "$work/assets" --host-dir "$work/host" \
    --notices "$notices" --output "$logs/platform" --revision "$revision"
python release/package_check.py --offline --output "$logs/packages" --target-dir "$work/dev"
panel="$repo/docs/validation/phase2/sprint14/product/upgrade"
frozen="$work/upgrades/v02"
mkdir -p "$frozen"
git archive 'v0.2.0^{commit}' crates quickstart Cargo.toml Cargo.lock LICENSE README.md | tar -x -C "$frozen"
for version in old candidate; do
    python "$panel/build_host.py" --version "$version" --work "$work/upgrades/hosts" \
        --target-dir "$work/dev" --frozen "$frozen" --logs "$logs/upgrade"
done
params=(--work "$work/upgrades/db" --frozen "$frozen" --logs "$logs/upgrade" --dist "$old_assets")
python "$panel/run.py" prepare "${params[@]}" --host "$work/upgrades/hosts/old/upgrade-fixture-host"
python "$panel/run.py" candidate "${params[@]}" --host "$work/upgrades/hosts/candidate/upgrade-fixture-host" \
    --cli "$work/assets/ontobase-x86_64-unknown-linux-gnu" --wheel "$work"/assets/*.whl
frozen_consumer=docs/validation/phase2/sprint15/preflight/contracts/frozen.py
python "$frozen_consumer" --released --target-dir "$work/dev" --log "$logs/upgrade/u7-old-old.log"
python "$frozen_consumer" --target-dir "$work/dev" --log "$logs/upgrade/u7-old-candidate.log"
printf 'revision=%s exit=0\n' "$revision" | tee "$logs/finished.txt"
