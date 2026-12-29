#!/usr/bin/env bash
# Convenience wrapper for running cargo-fuzz on `crates/rustty`.
#
# Usage:
#   ./scripts/fuzz-rustty.sh                    # run all targets for 60s each
#   ./scripts/fuzz-rustty.sh 600                # split 600s across all targets
#   ./scripts/fuzz-rustty.sh vt_stream 120      # run a single target for 120s
#   ./scripts/fuzz-rustty.sh list               # list available fuzz targets
#
# Extra libFuzzer flags can be passed after `--`, e.g.:
#   ./scripts/fuzz-rustty.sh vt_stream 60 -- -jobs=4 -workers=4

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
ALL_TARGETS=(vt_stream terminal_ops kitty_graphics input_and_urls bidi_and_simd)

if ! command -v cargo-fuzz >/dev/null 2>&1; then
    echo "error: cargo-fuzz is not installed. Install with: cargo install cargo-fuzz" >&2
    exit 1
fi

if ! rustup toolchain list | grep -q '^nightly'; then
    echo "error: Rust nightly toolchain is required. Install with: rustup toolchain install nightly" >&2
    exit 1
fi

run_target() {
    local target="$1"
    local seconds="$2"
    shift 2
    local dict_args=()
    case "${target}" in
        vt_stream|terminal_ops|kitty_graphics|input_and_urls|bidi_and_simd)
            if [[ -f "${REPO_ROOT}/crates/rustty/fuzz/vt.dict" ]]; then
                dict_args=("-dict=fuzz/vt.dict")
            fi
            ;;
    esac
    echo "==> Fuzzing '${target}' for ${seconds}s..."
    (
        cd "${REPO_ROOT}/crates/rustty"
        cargo +nightly fuzz run "${target}" -- "-max_total_time=${seconds}" -timeout=10 ${dict_args[@]+"${dict_args[@]}"} "$@"
    )
}

case "${1:-}" in
    -h|--help)
        sed -n '2,12p' "$0" | sed 's/^# \{0,1\}//'
        exit 0
        ;;
    list)
        (cd "${REPO_ROOT}/crates/rustty" && cargo +nightly fuzz list)
        exit 0
        ;;
    "")
        for t in "${ALL_TARGETS[@]}"; do
            run_target "$t" 60
        done
        ;;
    *)
        if [[ "$1" =~ ^[0-9]+$ ]]; then
            total="$1"
            shift
            extra=()
            if [[ "${1:-}" == "--" ]]; then
                shift
                extra=("$@")
            fi
            per_target=$(( total / ${#ALL_TARGETS[@]} ))
            if (( per_target < 1 )); then
                per_target=1
            fi
            echo "Running ${#ALL_TARGETS[@]} targets for ${per_target}s each (~${total}s total)..."
            for t in "${ALL_TARGETS[@]}"; do
                run_target "$t" "${per_target}" ${extra[@]+"${extra[@]}"}
            done
        else
            target="$1"
            seconds="${2:-60}"
            shift $(( $# >= 2 ? 2 : 1 ))
            extra=()
            if [[ "${1:-}" == "--" ]]; then
                shift
                extra=("$@")
            fi
            run_target "${target}" "${seconds}" ${extra[@]+"${extra[@]}"}
        fi
        ;;
esac
