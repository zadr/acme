#!/usr/bin/env bash
# Runs every check. Usage: scripts/check.sh [step...]
# Steps: fmt clippy test nostd miri asan tsan rtsan msan lsan cfi kani fuzz live
# With no steps, runs all except `live`.
# FUZZ_SECONDS (default 30) sets the time per fuzz target.
# ACME_LIVE=1 also runs the tests that call the real model (and the Swift
# bridge) in the `test` and sanitizer steps. Miri cannot run Swift code.
set -euo pipefail
cd "$(dirname "$0")/.."

HOST="$(rustc -vV | sed -n 's/^host: //p')"
FUZZ_SECONDS="${FUZZ_SECONDS:-30}"
steps=("$@")
if [ ${#steps[@]} -eq 0 ]; then
  steps=(fmt clippy test nostd miri asan tsan rtsan msan lsan cfi kani fuzz)
fi

say() { printf '\n==> %s\n' "$*"; }

# Runs the tests under a sanitizer. Both crates on macOS; core only elsewhere.
sanitize() {
  local name="$1"; shift
  local pkgs=(-p acme-core)
  if [ "$(uname)" = Darwin ]; then pkgs+=(-p acme); fi
  say "sanitizer: $name"
  CARGO_TARGET_DIR="target/san-$name" RUSTFLAGS="-Zsanitizer=$name $*" RUSTDOCFLAGS="-Zsanitizer=$name $*" \
    cargo +nightly test -Zbuild-std --target "$HOST" "${pkgs[@]}" --lib --bins -- ${ACME_LIVE:+--include-ignored}
}

for step in "${steps[@]}"; do
  case "$step" in
    fmt) say "rustfmt"; cargo fmt --all --check ;;
    clippy) say "clippy"; cargo clippy --workspace --all-targets -- -D warnings ;;
    test) say "tests"; cargo test --workspace -- ${ACME_LIVE:+--include-ignored} ;;
    nostd)
      say "no_std build (aarch64-unknown-none has no std and no allocator)"
      cargo build -p acme-core --target aarch64-unknown-none
      cargo build -p acme-core --target aarch64-unknown-none --release ;;
    miri)
      say "miri"
      cargo +nightly miri test -p acme-core
      if [ "$(uname)" = Darwin ]; then
        MIRIFLAGS="-Zmiri-disable-isolation" cargo +nightly miri test -p acme
      fi ;;
    asan) sanitize address ;;
    tsan) sanitize thread ;;
    rtsan) sanitize realtime ;;
    msan|lsan)
      if [ "$(uname)" = Darwin ]; then
        say "sanitizer: $step -- SKIPPED on macOS (not supported there); run this step on Linux"
      elif [ "$step" = msan ]; then
        sanitize memory -Zsanitizer-memory-track-origins
      else
        sanitize leak
      fi ;;
    cfi)
      if [ "$(uname)" = Darwin ]; then
        say "sanitizer: cfi -- SKIPPED on macOS"
        echo "Rust CFI needs linker-plugin LTO. Apple's ld and ld64.lld reject the -plugin-opt flags rustc passes."
        echo "Run this step on Linux."
      else
        sanitize cfi -Clinker-plugin-lto -Clinker=clang -Clink-arg=-fuse-ld=lld
      fi ;;
    kani) say "kani"; (cd crates/acme-core && cargo kani -Z function-contracts -Z stubbing) ;;
    fuzz)
      say "fuzz (${FUZZ_SECONDS}s per target)"
      for t in $(cd fuzz && cargo +nightly fuzz list); do
        echo "--- $t"
        (cd fuzz && cargo +nightly fuzz run "$t" -- -max_total_time="$FUZZ_SECONDS" -max_len=4096 2>&1 | tail -1)
      done ;;
    live)
      say "live model tests"
      ACME_LIVE=1 cargo test -p acme -- --ignored
      cargo build -p acme
      python3 scripts/acp_smoke.py target/debug/acme ;;
    *) echo "unknown step: $step"; exit 2 ;;
  esac
done
say "all requested checks passed"
