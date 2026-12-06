#!/usr/bin/env bash
# Run inside the official x86_64 manylinux_2_28 build image.
set -euo pipefail
cd /io
git config --global --add safe.directory /io
export PATH="$HOME/.cargo/bin:$PATH"
if ! command -v rustup >/dev/null; then
    url=https://static.rust-lang.org/rustup/archive/1.28.2/x86_64-unknown-linux-gnu/rustup-init
    curl --fail --silent --show-error --location "$url" -o /tmp/rustup-init
    curl --fail --silent --show-error --location "$url.sha256" -o /tmp/rustup-init.sha256
    (cd /tmp && sha256sum -c rustup-init.sha256)
    chmod +x /tmp/rustup-init
    /tmp/rustup-init -y --profile minimal --default-toolchain none
fi
rustup toolchain install 1.90.0 --profile minimal
export RUSTUP_TOOLCHAIN=1.90.0 CARGO_INCREMENTAL=0
test "$(getconf GNU_LIBC_VERSION)" = "glibc 2.28"
getconf GNU_LIBC_VERSION
rustc -vV
/opt/python/cp313-cp313/bin/python -m venv /tmp/ontobase-release-tools
source /tmp/ontobase-release-tools/bin/activate
python -m pip install --disable-pip-version-check -r release/tool-requirements.txt
python release/test_wheel_bytecode.py prepare
python release/build_platform.py --output target/ship/assets --host-dir target/ship/host --notices target/ship/meta
python release/test_wheel_bytecode.py verify target/ship/assets
python release/platform_checks.py --artifacts target/ship/assets --host-dir target/ship/host --notices target/ship/meta --output target/ship/checks
