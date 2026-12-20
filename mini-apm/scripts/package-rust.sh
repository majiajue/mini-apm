#!/usr/bin/env bash
# Build a relocatable, offline Collector with the matching DuckDB runtime.
set -euo pipefail
umask 077
if [[ $# -ne 1 || -z "${DUCKDB_LIB_DIR:-}" ]]; then
    echo "Usage: DUCKDB_LIB_DIR=/path/to/duckdb bash scripts/package-rust.sh NEW_DIRECTORY" >&2
    exit 2
fi
case "$(uname -s)" in
    Darwin) lib=libduckdb.dylib; origin=@loader_path ;;
    Linux) lib=libduckdb.so; origin='$ORIGIN' ;;
    *) echo "Expected macOS or Linux" >&2; exit 2 ;;
esac
root=$(cd "$(dirname "$0")/.." && pwd)
export DUCKDB_LIB_DIR
DUCKDB_LIB_DIR=$(cd "$DUCKDB_LIB_DIR" && pwd)
[[ -f "$DUCKDB_LIB_DIR/$lib" ]] || { echo "Missing $lib" >&2; exit 1; }
[[ ! -e "$1" && ! -L "$1" ]] || { echo "Output must be a new directory" >&2; exit 1; }
bin=mini-apm-collector
# Set the search path on this binary only. No temporary build path is needed at runtime.
cargo rustc --release --offline --locked --manifest-path "$root/collector-rust/Cargo.toml" \
    --bin "$bin" -- -C "link-arg=-Wl,-rpath,$origin"
mkdir -m 700 "$1"
cp -L "$DUCKDB_LIB_DIR/$lib" "$1/$lib"
cp "${CARGO_TARGET_DIR:-$root/collector-rust/target}/release/$bin" "$1/$bin"
chmod 700 "$1/$lib" "$1/$bin"
cp "$root/scripts/collector-snapshot.py" "$1/"
cp "$root/../LICENSE" "$1/"
chmod 600 "$1/collector-snapshot.py" "$1/LICENSE"
(
    cd "$1"
    files=("$bin" "$lib" collector-snapshot.py LICENSE)
    if command -v sha256sum >/dev/null; then
        sha256sum "${files[@]}" > SHA256SUMS
    else
        shasum -a 256 "${files[@]}" > SHA256SUMS
    fi
)
echo "Collector ready in $1"
