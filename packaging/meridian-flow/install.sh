#!/bin/sh
set -eu

REPO="${MERIDIAN_FLOW_REPO:-haowjy/meridian-cli}"
VERSION="${MERIDIAN_FLOW_VERSION:-latest}"
INSTALL_DIR="${MERIDIAN_FLOW_INSTALL_DIR:-$HOME/.local/bin}"

detect_target() {
  os="$(uname -s)"
  arch="$(uname -m)"

  case "$os" in
    Darwin)
      case "$arch" in
        arm64 | aarch64) printf '%s' "aarch64-apple-darwin" ;;
        x86_64 | amd64) printf '%s' "x86_64-apple-darwin" ;;
        *)
          printf 'Unsupported macOS architecture: %s\n' "$arch" >&2
          exit 1
          ;;
      esac
      ;;
    Linux)
      case "$arch" in
        x86_64 | amd64) printf '%s' "x86_64-unknown-linux-gnu" ;;
        *)
          printf 'Unsupported Linux architecture: %s\n' "$arch" >&2
          exit 1
          ;;
      esac
      ;;
    *)
      printf 'Unsupported operating system: %s\n' "$os" >&2
      exit 1
      ;;
  esac
}

download() {
  url="$1"
  dest="$2"
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL "$url" -o "$dest"
  elif command -v wget >/dev/null 2>&1; then
    wget -qO "$dest" "$url"
  else
    printf 'Error: curl or wget is required to download meridian-flow.\n' >&2
    exit 1
  fi
}

compute_sha256() {
  file="$1"
  if command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$file" | awk '{print $1}'
  elif command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$file" | awk '{print $1}'
  else
    printf 'Error: shasum or sha256sum is required to verify download integrity.\n' >&2
    exit 1
  fi
}

fetch_stdout() {
  url="$1"
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL -H "Accept: application/vnd.github+json" "$url"
  elif command -v wget >/dev/null 2>&1; then
    wget -qO- --header="Accept: application/vnd.github+json" "$url"
  else
    printf 'Error: curl or wget is required to download meridian-flow.\n' >&2
    exit 1
  fi
}

resolve_latest_tag() {
  releases_url="https://api.github.com/repos/${REPO}/releases?per_page=100"
  json="$(fetch_stdout "$releases_url")"
  if command -v jq >/dev/null 2>&1; then
    tag="$(printf '%s' "$json" \
      | jq -r 'map(select(.draft == false and .prerelease == false and (.tag_name | startswith("meridian-flow-v")))) | .[0].tag_name // empty')"
  elif command -v python3 >/dev/null 2>&1; then
    tag="$(printf '%s' "$json" \
      | python3 -c 'import json, sys; print(next((r["tag_name"] for r in json.load(sys.stdin) if not r.get("draft") and not r.get("prerelease") and r.get("tag_name", "").startswith("meridian-flow-v")), ""))')"
  else
    tag="$(printf '%s' "$json" \
      | awk '
        /"tag_name"[[:space:]]*:/ {
          val = $0
          sub(/.*"tag_name"[[:space:]]*:[[:space:]]*"/, "", val)
          sub(/".*/, "", val)
          tag = val; draft = ""; pre = ""
        }
        /"draft"[[:space:]]*:/ { draft = ($0 ~ /true/) ? "1" : "0" }
        /"prerelease"[[:space:]]*:/ { pre = ($0 ~ /true/) ? "1" : "0" }
        draft == "0" && pre == "0" && tag ~ /^meridian-flow-v/ { print tag; exit }
      ' || true)"
  fi
  if [ -z "$tag" ]; then
    printf 'Error: could not find any non-prerelease meridian-flow-v* release in %s\n' "$REPO" >&2
    exit 1
  fi
  printf '%s' "$tag"
}

TARGET="$(detect_target)"
ARCHIVE="meridian-flow-${TARGET}.tar.gz"

if [ "$VERSION" = "latest" ]; then
  TAG="$(resolve_latest_tag)"
else
  case "$VERSION" in
    meridian-flow-v*) TAG="$VERSION" ;;
    v*) TAG="meridian-flow-${VERSION}" ;;
    *) TAG="meridian-flow-v${VERSION}" ;;
  esac
fi
BASE_URL="https://github.com/${REPO}/releases/download/${TAG}"

TMP_DIR="$(mktemp -d)"
cleanup() {
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT

printf 'Downloading %s from %s...\n' "$ARCHIVE" "$BASE_URL"
download "${BASE_URL}/${ARCHIVE}" "${TMP_DIR}/${ARCHIVE}"
download "${BASE_URL}/SHA256SUMS" "${TMP_DIR}/SHA256SUMS"

EXPECTED_SHA="$(awk -v file="$ARCHIVE" '$2 == file || $2 == "*" file { print $1; exit }' "${TMP_DIR}/SHA256SUMS")"
if [ -z "$EXPECTED_SHA" ]; then
  printf 'Error: SHA256SUMS does not contain an entry for %s\n' "$ARCHIVE" >&2
  exit 1
fi

ACTUAL_SHA="$(compute_sha256 "${TMP_DIR}/${ARCHIVE}")"
if [ "$ACTUAL_SHA" != "$EXPECTED_SHA" ]; then
  printf 'Error: SHA256 mismatch for %s\n  expected: %s\n  actual:   %s\n' \
    "$ARCHIVE" "$EXPECTED_SHA" "$ACTUAL_SHA" >&2
  exit 1
fi

tar -xzf "${TMP_DIR}/${ARCHIVE}" -C "$TMP_DIR"
mkdir -p "$INSTALL_DIR"

for bin in meridian-flow meridian-hold; do
  if [ ! -f "${TMP_DIR}/${bin}" ]; then
    printf 'Error: archive is missing expected binary %s\n' "$bin" >&2
    exit 1
  fi
  staged="${INSTALL_DIR}/.${bin}.tmp.$$"
  cp "${TMP_DIR}/${bin}" "$staged"
  chmod 755 "$staged"
  mv -f "$staged" "${INSTALL_DIR}/${bin}"
done

printf 'Installed meridian-flow and meridian-hold to %s\n' "$INSTALL_DIR"

case ":${PATH}:" in
  *":${INSTALL_DIR}:"*) ;;
  *)
    printf '\nNote: %s is not currently in your PATH. Add it with:\n' "$INSTALL_DIR"
    printf '  export PATH="%s:$PATH"\n' "$INSTALL_DIR"
    ;;
esac

printf '\nNext steps:\n'
printf '  1. Sign in:             meridian-flow login\n'
printf '  2. Start background daemon: meridian-flow service install\n'
