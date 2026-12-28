#!/usr/bin/env bash
# The checks a change must pass. CI and the Claude Code Stop hook both run this.
# Runs every step even after a failure and lists the failures at the end.
#
# Only in CI, because they need a browser: Playwright tests (npm run test:e2e).

cd "$(dirname "$0")/.." || exit 1

failed=()

step() {
  local name=$1
  shift
  printf '\n==> %s\n' "$name"
  "$@" || {
    failed+=("$name")
    return 1
  }
}

need() {
  command -v "$1" > /dev/null || failed+=("missing tool: $1 ($2)")
}

build_web() (
  cd web || exit 1
  # npm writes this file on install, so it is older after the lockfile changes.
  if [ ! node_modules/.package-lock.json -nt package-lock.json ]; then
    npm ci || exit 1
  fi
  npm run build
)

need cargo "https://rustup.rs"
need wasm-pack "cargo install wasm-pack --version 0.15.2 --locked"
need npm "Node 22.12+ or 24+"

if [ ${#failed[@]} -eq 0 ]; then
  step "format" cargo fmt --check
  step "clippy" cargo clippy --workspace --all-targets -- -D warnings
  # Without --all-targets this skips test code, where unwrap() is fine.
  step "no unwrap() in production code" \
    cargo clippy --workspace --lib --bins -- -D warnings -D clippy::unwrap_used
  step "tests" cargo test --workspace --no-fail-fast

  if step "wasm build" wasm-pack build crates/wasm --target web --release; then
    step "web type check and build" build_web
  else
    failed+=("web type check and build (not run: it needs the wasm build)")
  fi
fi

if [ ${#failed[@]} -gt 0 ]; then
  printf '\nFailed:\n'
  printf '  - %s\n' "${failed[@]}"
  exit 1
fi

printf '\nAll checks passed.\n'
