#!/usr/bin/env bash
# Local gate — runs the same checks as .github/workflows/lint.yml (fmt,
# zizmor, clippy, doc) then ci.yml (check, nextest, build, audit). Not a
# complete CI proxy: CI's MSRV job uses the pinned toolchain from
# Cargo.toml's rust-version (this script uses your local toolchain), CI's
# test job runs a multi-OS matrix, and zizmor runs its online audits only
# where GH_TOKEN is set, as CI sets it. Of the matrix, the Windows build is
# type-checked here, because an import only a `#[cfg(unix)]` test uses is an
# error nowhere else. The divergence this prevents:
# `cargo test` runs every test in one process, but CI uses `cargo nextest`,
# which runs each in its own process and so surfaces test-isolation bugs
# (shared CWD / `/tmp` roots / global state) that `cargo test` hides. Run
# before every push.
set -euo pipefail
cd "$(dirname "$0")/.."

step() { printf '\n\033[1;36m▶ %s\033[0m\n' "$1"; }

# Steps that ran in a weaker form (or not at all) because a tool is
# missing locally. A degraded run never earns the green banner — CI
# runs the full set, so a weaker local pass is not the same signal.
degraded=0

step "fmt   (cargo fmt --all -- --check)"
cargo fmt --all -- --check

step "zizmor (zizmor .)"
if command -v zizmor >/dev/null 2>&1; then
  zizmor .
else
  degraded=$((degraded + 1))
  echo "  zizmor not found — CI runs it. Install: cargo install zizmor"
fi

step "clippy (--all-targets --all-features -- -D warnings)"
cargo clippy --all-targets --all-features -- -D warnings

step "doc    (cargo doc --no-deps --workspace, RUSTDOCFLAGS=-D warnings)"
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --workspace --all-features

step "check  (--workspace --all-features --locked)"
cargo check --workspace --all-features --locked

step "windows (cargo check --tests --target x86_64-pc-windows-msvc)"
if rustup target list --installed 2>/dev/null | grep -qx x86_64-pc-windows-msvc; then
  RUSTFLAGS="-D warnings" cargo check --workspace --tests --all-features --locked \
    --target x86_64-pc-windows-msvc
else
  degraded=$((degraded + 1))
  echo "  the target is not installed. Install: rustup target add x86_64-pc-windows-msvc"
fi

step "test   (cargo nextest run --all-features --workspace)"
if command -v cargo-nextest >/dev/null 2>&1; then
  cargo nextest run --all-features --workspace
else
  degraded=$((degraded + 1))
  echo "  cargo-nextest not found — CI runs it (per-process isolation catches"
  echo "  bugs cargo test hides). Install: cargo install cargo-nextest"
  echo "  Falling back to cargo test (weaker):"
  cargo test --all-features --workspace
fi

step "build  (cargo build --release --locked)"
cargo build --release --locked

step "audit  (cargo audit)"
if command -v cargo-audit >/dev/null 2>&1; then
  cargo audit
else
  degraded=$((degraded + 1))
  echo "  cargo-audit not found — CI runs it. Install: cargo install cargo-audit"
fi

if [ "$degraded" -gt 0 ]; then
  printf '\n\033[1;33m⚠ not a pass: %d step(s) above ran weaker than CI or not at all; install what each names and run this again\033[0m\n' "$degraded"
else
  printf '\n\033[1;32m✓ all CI checks passed locally\033[0m\n'
fi
