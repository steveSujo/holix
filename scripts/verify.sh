#!/usr/bin/env bash
set -euo pipefail

export PATH="$HOME/.elan/bin:$HOME/.cargo/bin:/home/stevesp/aeneas/bin:/home/stevesp/aeneas/charon/bin:$PATH"

echo "[Pre-flight] Checking Lean toolchain parity..."
diff -q formal/lean-toolchain /home/stevesp/aeneas/backends/lean/lean-toolchain

echo "[Gate 1/5] Clippy and unit tests..."
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

echo "[Gate 2/5] Charon LLBC extraction..."
(cd crates/singular-core-verified && charon cargo --preset=aeneas)

echo "[Gate 3/5] Aeneas Lean 4 translation..."
mkdir -p formal/SingularGenerated/SingularCoreVerified
aeneas -backend lean -split-files -dest formal/SingularGenerated/SingularCoreVerified crates/singular-core-verified/singular_core_verified.llbc
cp -f formal/SingularGenerated/SingularCoreVerified/FunsExternal_Template.lean formal/SingularGenerated/SingularCoreVerified/FunsExternal.lean
printf 'import SingularCoreVerified.Types\nimport SingularCoreVerified.Funs\n' > formal/SingularGenerated/SingularCoreVerified.lean

echo "[Gate 4/5] Lean 4 build and zero-sorry/admit audit..."
(cd formal && lake build --wfail)
if grep -rnE '\b(sorry|admit)\b' formal/SingularSpec formal/SingularProofs; then
  echo "ERROR: Found sorry or admit in formal specs or proofs." >&2
  exit 1
fi

echo "[Gate 5/5] Kani bounded verification..."
(
  ulimit -v 8388608
  cargo kani -p singular-rs -p singular-pdf-rs --default-unwind 1
)

echo "ALL 5 GATES PASSED."
