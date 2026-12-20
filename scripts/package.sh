#!/usr/bin/env bash
#
# Local packaging helper.
#
# Usage:
#   scripts/package.sh mac              # current arch .dmg (arm64 on Apple Silicon)
#   scripts/package.sh mac-universal    # universal .dmg (arm64 + x86_64)
#   scripts/package.sh mac-intel        # x86_64-only .dmg (rarely needed)
#   scripts/package.sh win              # .exe / .msi via cargo-xwin
#   scripts/package.sh all              # mac (current) + mac-universal + win
#
# Output:
#   apps/desktop/src-tauri/target/<triple>/release/bundle/{dmg,nsis,msi}/...
# At the end the final artifacts are copied to dist-bundles/ at repo root.

set -euo pipefail

CMD="${1:-}"
if [[ -z "$CMD" ]]; then
  echo "usage: $0 {mac|mac-universal|mac-intel|win|all}" >&2
  exit 1
fi

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DESKTOP="$ROOT/apps/desktop"
BUNDLE_OUT="$ROOT/dist-bundles"

BLUE="\033[0;34m"; GREEN="\033[0;32m"; YELLOW="\033[0;33m"; RED="\033[0;31m"; RESET="\033[0m"
log()  { printf "${BLUE}[pkg]${RESET} %s\n" "$*"; }
ok()   { printf "${GREEN}[ok]${RESET}  %s\n" "$*"; }
warn() { printf "${YELLOW}[warn]${RESET} %s\n" "$*"; }
fail() { printf "${RED}[fail]${RESET} %s\n" "$*" >&2; exit 1; }

cd "$ROOT"

mkdir -p "$BUNDLE_OUT"

FRONTEND_BUILT=0
# Shared frontend build once per invocation.
build_frontend() {
  if [[ "$FRONTEND_BUILT" -eq 1 ]]; then
    return 0
  fi
  log "pnpm install (frozen lockfile disabled — allow cache reuse)"
  pnpm install --prefer-offline
  log "building workspace packages (@postgate/shared, plugin-sdk, inject-client)"
  pnpm run build:packages
  FRONTEND_BUILT=1
}

# Build extra Tauri CLI args (disable signed updater artifacts when no signing key is set).
tauri_build_with_args() {
  local extra_args=()
  if [[ -z "${TAURI_SIGNING_PRIVATE_KEY:-}" ]]; then
    warn "TAURI_SIGNING_PRIVATE_KEY is unset — disabling signed updater artifacts for local bundle"
    extra_args+=(--config '{"bundle":{"createUpdaterArtifacts":false}}')
  fi
  pnpm --filter @postgate/desktop exec tauri build "${extra_args[@]}" "$@"
}

# Copy tauri's bundle output for the given triple into dist-bundles/.
collect_bundle() {
  local triple="$1"
  local src="$DESKTOP/src-tauri/target/${triple}/release/bundle"
  [[ -d "$src" ]] || { warn "no bundle dir for $triple at $src"; return 0; }

  local prev_nullglob
  prev_nullglob="$(shopt -p nullglob || true)"
  shopt -s nullglob

  # dmg / app for mac
  if [[ -d "$src/dmg" ]]; then
    local dmgs=("$src/dmg/"*.dmg)
    if (( ${#dmgs[@]} > 0 )); then
      cp -f "${dmgs[@]}" "$BUNDLE_OUT/"
      ok "copied ${#dmgs[@]} dmg(s) → dist-bundles/"
    fi
  fi
  # windows installers
  if [[ -d "$src/nsis" ]]; then
    local exes=("$src/nsis/"*.exe)
    if (( ${#exes[@]} > 0 )); then
      cp -f "${exes[@]}" "$BUNDLE_OUT/"
      ok "copied ${#exes[@]} nsis .exe → dist-bundles/"
    fi
  fi
  if [[ -d "$src/msi" ]]; then
    local msis=("$src/msi/"*.msi)
    if (( ${#msis[@]} > 0 )); then
      cp -f "${msis[@]}" "$BUNDLE_OUT/"
      ok "copied ${#msis[@]} msi → dist-bundles/"
    fi
  fi

  eval "$prev_nullglob"
}

pkg_mac() {
  build_frontend
  log "building tauri for aarch64-apple-darwin"
  tauri_build_with_args --target aarch64-apple-darwin
  collect_bundle aarch64-apple-darwin
}

pkg_mac_intel() {
  build_frontend
  log "building tauri for x86_64-apple-darwin"
  tauri_build_with_args --target x86_64-apple-darwin
  collect_bundle x86_64-apple-darwin
}

pkg_mac_universal() {
  build_frontend
  log "building tauri universal (arm64 + x86_64) .dmg"
  # Tauri understands `universal-apple-darwin` and will bundle both slices.
  tauri_build_with_args --target universal-apple-darwin
  collect_bundle universal-apple-darwin
}

pkg_win() {
  build_frontend
  command -v cargo-xwin >/dev/null 2>&1 || \
    fail "cargo-xwin not installed. Run: pnpm package:setup"
  command -v makensis >/dev/null 2>&1 || \
    warn "makensis not found — NSIS .exe won't be produced. Install via 'brew install makensis'."

  # Tell tauri to use cargo-xwin as the cargo runner so linker/sdk/crt are
  # resolved correctly without a native Windows toolchain. `--runner
  # cargo-xwin` pipes the cargo invocation through `cargo xwin`, which on
  # first run downloads MSVC headers + libs and caches them under
  # ~/.cache/cargo-xwin.
  log "building tauri for x86_64-pc-windows-msvc via cargo-xwin"
  tauri_build_with_args \
    --runner cargo-xwin \
    --target x86_64-pc-windows-msvc

  collect_bundle x86_64-pc-windows-msvc
}

case "$CMD" in
  mac)            pkg_mac ;;
  mac-intel)      pkg_mac_intel ;;
  mac-universal)  pkg_mac_universal ;;
  win)            pkg_win ;;
  all)
    pkg_mac
    pkg_mac_universal
    pkg_win
    ;;
  *) fail "unknown target: $CMD" ;;
esac

ok "done. artifacts in: $BUNDLE_OUT"
ls -lh "$BUNDLE_OUT" 2>/dev/null || true
