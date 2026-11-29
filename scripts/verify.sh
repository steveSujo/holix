#!/usr/bin/env bash
set -euo pipefail

AENEAS_ROOT="${AENEAS_ROOT:-$HOME/aeneas}"
export PATH="$HOME/.elan/bin:$HOME/.cargo/bin:$AENEAS_ROOT/bin:$AENEAS_ROOT/charon/bin:$PATH"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/.cache/holix-target}"
export LEAN_NUM_THREADS="${LEAN_NUM_THREADS:-2}"

MODE="${1:-dev}"
TARGET_CRATE="${TARGET_CRATE:-}"
TARGET_HARNESS="${TARGET_HARNESS:-}"
REPO_ROOT="$(pwd)"
STAGE_DIR=""

cleanup() {
  if [[ -n "$STAGE_DIR" && -d "$STAGE_DIR" ]]; then
    rm -rf "$STAGE_DIR"
  fi
}
trap cleanup EXIT

check_toolchain_parity() {
  echo "[Pre-flight] Checking Lean toolchain parity..."
  ln -sfn "$AENEAS_ROOT/backends/lean" "$REPO_ROOT/.aeneas-lean"
  diff -q "$REPO_ROOT/formal/lean-toolchain" "$AENEAS_ROOT/backends/lean/lean-toolchain"
}

run_rust() {
  echo "[Rust] Clippy and unit tests..."
  if [[ -n "$TARGET_CRATE" ]]; then
    cargo clippy -p "$TARGET_CRATE" --all-targets -- -D warnings
    cargo test -p "$TARGET_CRATE"
  else
    cargo clippy --workspace --all-targets -- -D warnings
    cargo test --workspace
  fi
}

run_lean_specs() {
  local target="${1:-HolixSpec}"
  echo "[Lean] Building $target (--wfail) and checking zero sorry/admit..."
  (cd "$REPO_ROOT/formal" && lake build "$target" --wfail)
  if grep -rnE '\b(sorry|admit)\b' "$REPO_ROOT/formal/HolixSpec" "$REPO_ROOT/formal/HolixProofs"; then
    echo "ERROR: Found sorry or admit in formal specs or proofs." >&2
    exit 1
  fi
}

sync_if_changed() {
  local src="$1"
  local dst="$2"
  if [[ ! -f "$dst" ]] || ! cmp -s "$src" "$dst"; then
    cp -f "$src" "$dst"
    echo "[Aeneas] Updated $(basename "$dst")"
  else
    echo "[Aeneas] Unchanged $(basename "$dst") (preserving mtime)"
  fi
}

run_aeneas() {
  ln -sfn "$AENEAS_ROOT/backends/lean" "$REPO_ROOT/.aeneas-lean"
  echo "[Charon] Extracting LLBC for holix-core-verified..."
  (cd "$REPO_ROOT/crates/holix-core-verified" && charon cargo --preset=aeneas)

  STAGE_DIR="$(mktemp -d)"
  echo "[Aeneas] Translating LLBC to staging dir..."
  aeneas -backend lean -split-files -dest "$STAGE_DIR" "$REPO_ROOT/crates/holix-core-verified/holix_core_verified.llbc"

  local gen_dir="$REPO_ROOT/formal/HolixGenerated/HolixCoreVerified"
  mkdir -p "$gen_dir"
  sync_if_changed "$STAGE_DIR/Types.lean" "$gen_dir/Types.lean"
  sync_if_changed "$STAGE_DIR/Funs.lean" "$gen_dir/Funs.lean"
  sync_if_changed "$STAGE_DIR/FunsExternal_Template.lean" "$gen_dir/FunsExternal_Template.lean"
  if [[ ! -f "$gen_dir/FunsExternal.lean" ]]; then
    cp -f "$gen_dir/FunsExternal_Template.lean" "$gen_dir/FunsExternal.lean"
  fi
  if [[ ! -f "$REPO_ROOT/formal/HolixGenerated/HolixCoreVerified.lean" ]]; then
    printf 'import HolixCoreVerified.Types\nimport HolixCoreVerified.Funs\n' > "$REPO_ROOT/formal/HolixGenerated/HolixCoreVerified.lean"
  fi

  echo "[Lean] Building HolixCoreVerified (--wfail)..."
  (cd "$REPO_ROOT/formal" && lake build HolixCoreVerified --wfail)
}

run_kani() {
  echo "[Kani] Bounded verification (8 GB virtual RAM cap)..."
  local kani_args=(--default-unwind 1)
  if [[ -n "$TARGET_CRATE" ]]; then
    kani_args=(-p "$TARGET_CRATE" "${kani_args[@]}")
  else
    kani_args=(-p holix-rs -p holix-pdf-rs "${kani_args[@]}")
  fi
  if [[ -n "$TARGET_HARNESS" ]]; then
    kani_args+=(--harness "$TARGET_HARNESS")
  fi
  (
    ulimit -v 8388608
    cargo kani "${kani_args[@]}"
  )
}

case "$MODE" in
  rust)
    run_rust
    ;;
  lean)
    check_toolchain_parity
    run_lean_specs HolixSpec
    run_lean_specs HolixProofs
    ;;
  aeneas)
    TARGET_CRATE="holix-core-verified" run_rust
    run_aeneas
    ;;
  kani)
    run_kani
    ;;
  dev)
    check_toolchain_parity
    run_rust
    run_lean_specs HolixSpec
    ;;
  release)
    check_toolchain_parity
    run_rust
    run_aeneas
    run_lean_specs HolixSpec
    (cd "$REPO_ROOT/formal" && lake build --wfail)
    run_kani
    echo "ALL RELEASE GATES PASSED."
    ;;
  *)
    echo "Usage: verify.sh [dev|rust|lean|aeneas|kani|release]" >&2
    exit 2
    ;;
esac
