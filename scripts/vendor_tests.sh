#!/bin/sh
# Run the test suites of the patched, vendored gpui crates (vendor/gpui-base,
# vendor/gpui-pre). Needs network the first time: it downloads their test-only
# crates and, for gpui-pre, a few files its tests read from the zed monorepo
# (two fonts and the util_macros / perf crates), which the published package
# does not include.
#
#   scripts/vendor_tests.sh [work-dir]
set -eu
cd "$(dirname "$0")/.."
ROOT=$(pwd)
WORK=${1:-${TMPDIR:-/tmp}/notepadpro-vendor-tests}
TARGET="$ROOT/target/vendor-test"
export PATH="$HOME/.cargo/bin:$PATH"
mkdir -p "$WORK"

echo "== gpui-base (editor): full suite"
(cd vendor/gpui-base && CARGO_TARGET_DIR="$TARGET" cargo test --lib --features test-support 2>&1 \
  | grep -E "^test result|FAILED|panicked")

echo "== gpui-pre (core, text layout): full suite"
ZED="$WORK/zed"
if [ ! -d "$ZED/.git" ]; then
  git clone --depth 1 --filter=blob:none --no-checkout https://github.com/zed-industries/zed.git "$ZED"
  (cd "$ZED" && git sparse-checkout init --no-cone &&
    git sparse-checkout set "/assets/fonts/ibm-plex-sans/" "/assets/fonts/lilex/" \
      "/crates/util_macros/" "/tooling/perf/" && git checkout)
fi
T="$WORK/gpui-pre-test"
mkdir -p "$T/crates" "$T/assets"
rm -rf "$T/assets/fonts" "$T/crates/util_macros" "$T/crates/perf"
cp -R "$ZED/assets/fonts" "$T/assets/"
cp -R "$ZED/crates/util_macros" "$ZED/tooling/perf" "$T/crates/"
# The crate's tests read ../../../assets/fonts from src/, as in the monorepo.
rsync -a --delete "$ROOT/vendor/gpui-pre/" "$T/crates/gpui-pre/"
printf '\n[dev-dependencies.util_macros]\npath = "../util_macros"\n' >>"$T/crates/gpui-pre/Cargo.toml"
cat >"$T/crates/util_macros/Cargo.toml" <<'EOF'
[package]
name = "util_macros"
version = "0.1.0"
edition = "2024"
publish = false
license = "Apache-2.0"

[lib]
path = "src/util_macros.rs"
proc-macro = true
test = false

[dependencies]
quote = "1"
syn = { version = "2", features = ["full", "extra-traits", "clone-impls", "parsing", "printing"] }
perf = { path = "../perf", default-features = false }
EOF
cat >"$T/crates/perf/Cargo.toml" <<'EOF'
[package]
name = "perf"
version = "0.1.0"
edition = "2024"
publish = false
license = "Apache-2.0"

[features]
default = []
cli = ["dep:serde_json"]

[dependencies]
collections = { package = "gpui-pre-collections", version = "=0.3.15" }
serde = { version = "1", features = ["derive"] }
serde_json = { version = "1", optional = true }

[lib]
test = false
doctest = false
EOF
cat >"$T/Cargo.toml" <<'EOF'
[workspace]
resolver = "2"
members = ["crates/gpui-pre"]
exclude = ["crates/util_macros", "crates/perf"]
EOF
(cd "$T" && CARGO_TARGET_DIR="$TARGET" cargo test -p gpui-pre --lib --features test-support 2>&1 \
  | grep -E "^test result|FAILED|panicked")
