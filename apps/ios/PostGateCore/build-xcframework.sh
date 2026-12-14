#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")"

# Swift calls the exported C ABI in src/ffi.rs.
export IPHONEOS_DEPLOYMENT_TARGET=17.0
export PATH="$(dirname "$(rustup which cargo)"):$PATH"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"
targets=(aarch64-apple-ios aarch64-apple-ios-sim x86_64-apple-ios)
for target in "${targets[@]}"; do
    if ! rustup target list --installed | grep -qx "$target"; then
        rustup target add "$target"
    fi
    cargo build --locked --release --target "$target"
done
target_dir="$CARGO_TARGET_DIR"
stage="$(mktemp -d "$target_dir/framework.XXXXXX")"
trap 'rm -rf "$stage"' EXIT
mkdir "$stage/Headers"
cp postgate_core.h "$stage/Headers/PostGateCore.h"
lipo -create "$target_dir"/{aarch64-apple-ios-sim,x86_64-apple-ios}/release/libpostgate_core.a \
    -output "$stage/libpostgate_core.a"
xcodebuild -create-xcframework \
    -library "$target_dir/aarch64-apple-ios/release/libpostgate_core.a" -headers "$stage/Headers" \
    -library "$stage/libpostgate_core.a" -headers "$stage/Headers" \
    -output "$stage/PostGateCore.xcframework"
mkdir -p build
rm -rf build/PostGateCore.xcframework
mv "$stage/PostGateCore.xcframework" build/
