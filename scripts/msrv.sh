#!/usr/bin/env bash
# Test the framework on every supported Rust toolchain without filling the disk.
#
#   scripts/msrv.sh          cargo test on the first and last toolchain, cargo check on the rest
#   scripts/msrv.sh --full   cargo test on every toolchain
#
# All toolchains share one target directory. `cargo sweep` stamps it before the run and, on exit, removes
# everything the run did not use, so repeated runs keep the dependency cache but never grow it.
set -euo pipefail

FIRST=91 LAST=99 # Rust 1.$FIRST through 1.$LAST; keep FIRST equal to `rust-version` in Cargo.toml
MIN_FREE_GB=${MSRV_MIN_FREE_GB:-10}

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

full=false
case "${1:-}" in
    --full) full=true ;;
    '') ;;
    *) echo "usage: scripts/msrv.sh [--full]" >&2; exit 2 ;;
esac

# Debug info is most of a target directory, and nothing here needs it.
export CARGO_TARGET_DIR=${MSRV_TARGET_DIR:-$root/target/msrv}
export CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
export CARGO_TERM_COLOR=always

command -v cargo-sweep >/dev/null || { echo "Install cargo-sweep first: cargo install cargo-sweep --locked" >&2; exit 2; }

free_gb=$(df -Pk "$root" | awk 'NR == 2 { print int($4 / 1048576) }')
if (( free_gb < MIN_FREE_GB )); then
    echo "Only ${free_gb}G free; need ${MIN_FREE_GB}G (MSRV_MIN_FREE_GB)." >&2
    exit 2
fi

mkdir -p "$CARGO_TARGET_DIR"
cargo sweep --stamp >/dev/null
# `cargo sweep` judges use by access time, but filesystems only refresh it when it is older than the modification
# time. Age it first, or a second unchanged run looks unused and the whole cache is swept.
find "$CARGO_TARGET_DIR" -path '*/.fingerprint/*' -type f -exec touch -a -t 197001020000 {} +
trap 'cargo sweep --file >/dev/null' EXIT

failed=()
for minor in $(seq "$FIRST" "$LAST"); do
    toolchain=1.$minor
    if $full || (( minor == FIRST || minor == LAST )); then
        command=(test --quiet)
    else
        command=(check --quiet --all-targets)
    fi

    echo "==> $toolchain: cargo ${command[0]}"
    # The macros crate is not a workspace member, so it needs its own invocation.
    cargo "+$toolchain" "${command[@]}" && cargo "+$toolchain" "${command[@]}" --manifest-path macros/Cargo.toml \
        || failed+=("$toolchain")
done

if (( ${#failed[@]} )); then
    echo "FAILED: ${failed[*]}" >&2
    exit 1
fi
echo "All toolchains passed."
