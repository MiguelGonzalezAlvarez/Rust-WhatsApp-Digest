#!/usr/bin/env bash
set -euo pipefail

echo "==> [Factory Gate 1/3] Formatting check (cargo fmt)"
cargo fmt --all -- --check

echo "==> [Factory Gate 2/3] Static analysis (cargo clippy -D warnings)"
cargo clippy --workspace --all-targets -- -D warnings

echo "==> [Factory Gate 3/3] Automated test suite (cargo test)"
cargo test --workspace

echo "==> All AI Software Factory quality gates passed!"
