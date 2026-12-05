#!/bin/sh
# Run inside a materialized probe on a native x86_64 glibc 2.28 system.
# Usage: sh run-linux.sh cold|warm OUTPUT_DIRECTORY
set -eu
case "$1" in
    cold) package=s12-lake-probe ;;
    warm) package=s12-vortex-probe ;;
    *) exit 64 ;;
esac
output=$2
uname -m
getconf GNU_LIBC_VERSION
rustc -vV
cargo --version
cargo deny --version
test "$(uname -m)" = x86_64
test "$(getconf GNU_LIBC_VERSION)" = "glibc 2.28"
test "$(rustc -vV | sed -n 's/^release: //p')" = 1.90.0
sha256sum Cargo.lock deny.toml
if [ "$1" = warm ]; then
    export CC=/no-native-compile/cc CXX=/no-native-compile/c++
    export CLANG_PATH=/no-native-compile/clang LIBCLANG_PATH=/no-native-compile
    printf 'Native source compilation disabled (Rust ELF linker available).\n'
fi
cargo build --offline --locked -p "$package"
printf 'MSRV_BUILD_EXIT=0\n'
cargo run --offline --locked -p "$package" -- "$output"
printf 'FIXTURE_IO_EXIT=0\n'
if [ "$1" = cold ]; then
    cargo run --offline --locked -p "$package" -- --verify "$output"
    printf 'COLD_REOPEN_EXIT=0\n'
    if [ -n "${S12_CANONICAL_HASHES:-}" ]; then
        canonical_dir="$output-canonical"
        cargo run --offline --locked -p "$package" -- "$canonical_dir" file:///ontobase-fixture/objects
        (cd "$canonical_dir" && sha256sum -c "$S12_CANONICAL_HASHES")
        printf 'CROSS_PLATFORM_FILE_BYTES_EXIT=0\n'
    fi
fi
binary="${CARGO_TARGET_DIR:-target}/debug/$package"
readelf -dW "$binary" | grep NEEDED
readelf -VW "$binary" | grep -o 'Name: GLIBC_[0-9.]*' | sort -Vu | tail -1
ldd "$binary"
rc=0
cargo deny --offline --locked check --deny warnings || rc=$?
printf 'STRICT_DENY_EXIT=%s\n' "$rc"
exit "$rc"
