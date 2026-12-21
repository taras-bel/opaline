#!/usr/bin/env bash
# Opaline bootstrap installer — one command on a clean machine:
#
#   curl -fsSL https://raw.githubusercontent.com/taras-bel/opaline/main/install.sh | bash
#
# Downloads the newest release (prereleases included — the project is
# honest about its era) into ~/.local/share/opaline/bin — the resolution
# contract every opaline tool reads on unix — then chains the managed
# tooling installs so a clean machine ends up with the full battery.
#
# Flags:  --no-tools   skip the tooling chain
#         --tag vX     pin a release tag instead of the newest
set -euo pipefail

NO_TOOLS=0
TAG=""
while [ $# -gt 0 ]; do
    case "$1" in
        --no-tools) NO_TOOLS=1 ;;
        --tag) TAG="$2"; shift ;;
        *) echo "[opaline-install] unknown flag: $1" >&2; exit 2 ;;
    esac
    shift
done

step() { echo "[opaline-install] $*"; }

# JSON parsing is python3 — present wherever rust development happens
# (Xcode CLT on macOS, base install on every linux distro). grep-parsing
# the releases array is the fragile alternative; honesty beats cleverness.
command -v python3 >/dev/null 2>&1 || {
    echo "[opaline-install] python3 required for release metadata parsing — install it and re-run" >&2
    exit 1
}

# --- Platform asset name ----------------------------------------------------
OS="$(uname -s)"
ARCH="$(uname -m)"
case "$OS-$ARCH" in
    Linux-x86_64)   ASSET="opaline-x86_64-linux.tar.gz" ;;
    Darwin-arm64)   ASSET="opaline-aarch64-macos.tar.gz" ;;
    Darwin-x86_64)  echo "[opaline-install] no x86_64 macos asset — build from source" >&2; exit 1 ;;
    *)              echo "[opaline-install] unsupported platform $OS-$ARCH — build from source" >&2; exit 1 ;;
esac

# --- Resolve the release ----------------------------------------------------
# releases/latest NEVER carries prereleases — the list endpoint does,
# newest first. The newest non-draft is the answer in both eras.
if [ -n "$TAG" ]; then
    RELEASE_JSON="$(curl -fsSL -H 'User-Agent: opaline-bootstrap' \
        "https://api.github.com/repos/taras-bel/opaline/releases/tags/$TAG")"
else
    RELEASE_JSON="$(curl -fsSL -H 'User-Agent: opaline-bootstrap' \
        "https://api.github.com/repos/taras-bel/opaline/releases?per_page=10" \
        | python3 -c '
import json, sys
releases = json.load(sys.stdin)
for r in releases:
    if not r.get("draft"):
        print(json.dumps(r)); break
')"
fi
if [ -z "$RELEASE_JSON" ]; then
    echo "[opaline-install] no opaline release found — build from source: https://github.com/taras-bel/opaline" >&2
    exit 1
fi
URL="$(printf '%s' "$RELEASE_JSON" | python3 -c "
import json, sys
r = json.load(sys.stdin)
for a in r.get('assets', []):
    if a.get('name') == '$ASSET':
        print(a['browser_download_url']); break
")"
TAG_NAME="$(printf '%s' "$RELEASE_JSON" | python3 -c 'import json,sys; print(json.load(sys.stdin).get("tag_name","unknown"))')"
if [ -z "$URL" ]; then
    echo "[opaline-install] release $TAG_NAME carries no $ASSET — the asset matrix may have changed" >&2
    exit 1
fi
step "downloading $ASSET ($TAG_NAME)"

# --- Download + extract -----------------------------------------------------
STAGING="$(mktemp -d)"
trap 'rm -rf "$STAGING"' EXIT
curl -fsSL -H 'User-Agent: opaline-bootstrap' -o "$STAGING/opaline.tar.gz" "$URL"
tar -xzf "$STAGING/opaline.tar.gz" -C "$STAGING"

# --- Place into the managed bin dir -----------------------------------------
# ~/.local/share/opaline/bin — the unix resolution contract. studios/ lands
# beside the binaries: the exe-relative content fallback finds design
# systems there (the compile-time repo path baked into the binary is
# meaningless outside the CI checkout).
BIN_DIR="$HOME/.local/share/opaline/bin"
mkdir -p "$BIN_DIR"
cp -R "$STAGING"/opaline "$STAGING"/opaline-desktop "$STAGING"/studios "$BIN_DIR/" 2>/dev/null || {
    echo "[opaline-install] copy failed — if opaline is running, close it and re-run" >&2; exit 1
}
chmod +x "$BIN_DIR/opaline" "$BIN_DIR/opaline-desktop"

# --- Proof, not hope ----------------------------------------------------------
VERSION="$("$BIN_DIR/opaline" --version 2>/dev/null)" || {
    echo "[opaline-install] opaline present but --version probe failed" >&2; exit 1
}
step "installed into $BIN_DIR — verified: $VERSION"
case ":$PATH:" in
    *":$BIN_DIR:"*) ;;
    *) step "NOTE: $BIN_DIR is not on PATH — add it to your shell profile" ;;
esac

# --- The tooling chain --------------------------------------------------------
if [ "$NO_TOOLS" -eq 0 ]; then
    for cmd in browser-install tensorhive-install; do
        step "opaline $cmd ..."
        if ! "$BIN_DIR/opaline" "$cmd"; then
            echo "[opaline-install] $cmd failed — non-fatal, re-run later: opaline $cmd" >&2
        fi
    done
    # ffmpeg-install knows the windows gyan.dev build only — on unix the
    # distro package manager is the honest path.
    if ! command -v ffmpeg >/dev/null 2>&1; then
        step "ffmpeg: install via your package manager (apt/brew) — the windows-only installer does not apply"
    fi
fi

step "done. Launch the GUI: $BIN_DIR/opaline-desktop"
