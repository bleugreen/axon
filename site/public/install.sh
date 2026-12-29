#!/bin/sh

# Axon installer for macOS and Linux.
set -eu
# pipefail is not specified by POSIX (notably, dash does not implement it). Enable it when the
# system shell provides it; this script does not otherwise depend on pipelines for correctness.
# shellcheck disable=SC3040
if (set -o pipefail) 2>/dev/null; then
  set -o pipefail
fi

REPOSITORY="bleugreen/axon"
API_URL="https://api.github.com/repos/$REPOSITORY/releases/latest"
RELEASES_URL="https://github.com/$REPOSITORY/releases/download"

fail() {
  printf 'Axon install failed: %s\n' "$*" >&2
  exit 1
}

need() {
  command -v "$1" >/dev/null 2>&1 || fail "required command '$1' was not found; install it and run this installer again"
}

need curl

OS_NAME="$(uname -s 2>/dev/null || printf unknown)"
ARCH_NAME="$(uname -m 2>/dev/null || printf unknown)"
case "$OS_NAME/$ARCH_NAME" in
  Darwin/arm64 | Darwin/aarch64)
    PLATFORM="macos/aarch64"
    OS="macos"
    ;;
  Linux/x86_64 | Linux/amd64)
    PLATFORM="linux/x86_64"
    OS="linux"
    ;;
  *)
    fail "unsupported platform $OS_NAME/$ARCH_NAME; release binaries exist only for macos/aarch64, linux/x86_64, and windows/x86_64"
    ;;
esac
if [ "$OS" = linux ] && ! command -v tesseract >/dev/null 2>&1; then
  printf '%s\n' "warning: Tesseract OCR was not found; screenText and screenshot text locations will be unavailable." >&2
  printf '%s\n' "         Install tesseract plus an English language pack (for example: tesseract-ocr tesseract-ocr-eng)." >&2
fi

if [ "$OS" = macos ] && command -v brew >/dev/null 2>&1 && brew list --cask bleugreen/tap/axon >/dev/null 2>&1; then
  printf '%s\n' 'Axon is managed by Homebrew on this machine; no second copy will be installed.'
  printf '%s\n' 'Upgrade it with: brew upgrade --cask bleugreen/tap/axon'
  exit 0
fi

if [ -n "${AXON_VERSION:-}" ]; then
  VERSION="${AXON_VERSION#v}"
else
  RELEASE_JSON="$(curl -fsSL -H 'Accept: application/vnd.github+json' -H 'X-GitHub-Api-Version: 2022-11-28' "$API_URL")" ||
    fail "could not resolve the latest release from $API_URL; check your network or set AXON_VERSION to a published version"
  VERSION="$(printf '%s\n' "$RELEASE_JSON" | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"v\{0,1\}\([^"]*\)".*/\1/p' | head -n 1)"
  [ -n "$VERSION" ] || fail "GitHub's latest-release response did not contain a version; set AXON_VERSION to a published version"
fi

# MAJOR.MINOR.PATCH with an optional pre-release, as scripts/check-version requires of a release.
# Leading zeros are refused because the editor rule below compares the version as text.
release_version() {
  case "$1" in
    *[!0-9A-Za-z.-]*) return 1 ;;
  esac
  [ -n "${1#*-}" ] || return 1 # a hyphen with no pre-release after it
  case ".${1%%-*}" in
    *[!0-9.]* | *..* | *. | *.0[0-9]* | .*.*.*.*) return 1 ;;
    .*.*.*) return 0 ;;
    *) return 1 ;;
  esac
}
release_version "$VERSION" || fail "invalid version '$VERSION'; use a release version such as 0.3.1"

case "$OS" in
  macos)
    ARCHIVE="Axon-$VERSION-macos-aarch64.zip"
    ARCHIVE_KIND="zip"
    # Resolved after extraction: the archive root is Axon.app itself from the release that nested
    # the editor onward, and a version-named directory holding two apps before it. AXON_VERSION
    # pins an older release, so both layouts stay installable.
    CONTENT_DIR=""
    RELATIVE_CLI="Axon.app/Contents/Resources/bin/axon"
    RELATIVE_EDITOR_NESTED="Axon.app/Contents/Library/Applications/Axon Editor.app/Contents/MacOS/AxonEditor"
    RELATIVE_EDITOR_SIBLING="Axon Editor.app/Contents/MacOS/AxonEditor"
    ;;
  linux)
    ARCHIVE="axon-linux-$VERSION-linux-x86_64.tar.gz"
    ARCHIVE_KIND="tar"
    CONTENT_DIR="axon-linux-$VERSION-linux-x86_64"
    RELATIVE_CLI="axon-linux"
    ;;
esac

# -x alone also accepts a searchable directory.
executable_file() {
  [ -f "$1" ] && [ -x "$1" ]
}

# Every release before 0.5.0, its own pre-releases included, ships an editor in one of two places, so
# an archive or install of one without it is damaged. Later releases may have none. An editor that is
# there must be executable.
macos_editor_usable() {
  EDITOR_FOUND=0
  for RELATIVE_EDITOR in "$RELATIVE_EDITOR_NESTED" "$RELATIVE_EDITOR_SIBLING"; do
    EDITOR_APP="$1/${RELATIVE_EDITOR%/Contents/MacOS/AxonEditor}"
    if [ -e "$EDITOR_APP" ] || [ -L "$EDITOR_APP" ]; then
      executable_file "$1/$RELATIVE_EDITOR" || return 1
      EDITOR_FOUND=1
    fi
  done
  case "$VERSION" in
    0.[0-4].* | 0.5.0-*) [ "$EDITOR_FOUND" -eq 1 ] ;;
  esac
}

INSTALL_DIR="$HOME/.local/lib/axon/$VERSION"
INSTALL_ROOT="$HOME/.local/lib/axon"
BIN_DIR="$HOME/.local/bin"
LINK_PATH="$BIN_DIR/axon"
MARKER="$INSTALL_DIR/.axon-install-complete"
CLI="$INSTALL_DIR/$RELATIVE_CLI"

ALREADY_INSTALLED=0
if [ -f "$MARKER" ] && executable_file "$CLI"; then
  ALREADY_INSTALLED=1
  if [ "$OS" = macos ] && ! macos_editor_usable "$INSTALL_DIR"; then
    ALREADY_INSTALLED=0
  fi
fi

case "$ARCHIVE_KIND" in
  zip) need unzip ;;
  tar) need tar ;;
esac
if command -v shasum >/dev/null 2>&1; then
  SHA_COMMAND=shasum
elif command -v sha256sum >/dev/null 2>&1; then
  SHA_COMMAND=sha256sum
else
  fail "neither shasum nor sha256sum was found; install one and run this installer again"
fi

if [ "$ALREADY_INSTALLED" -eq 0 ]; then
  TMP_DIR="$(mktemp -d 2>/dev/null)" || fail "could not create a temporary directory"
  cleanup() {
    rm -rf "$TMP_DIR"
  }
  trap cleanup EXIT HUP INT TERM

  ARCHIVE_PATH="$TMP_DIR/$ARCHIVE"
  CHECKSUM_PATH="$ARCHIVE_PATH.sha256"
  BASE_URL="$RELEASES_URL/v$VERSION"
  printf 'Downloading Axon %s for %s...\n' "$VERSION" "$PLATFORM"
  curl -fL --retry 3 --output "$ARCHIVE_PATH" "$BASE_URL/$ARCHIVE" ||
    fail "could not download $ARCHIVE; confirm that version $VERSION has a $PLATFORM release at $BASE_URL"
  curl -fL --retry 3 --output "$CHECKSUM_PATH" "$BASE_URL/$ARCHIVE.sha256" ||
    fail "could not download $ARCHIVE.sha256; the archive was not installed"

  EXPECTED_SHA="$(awk 'NR == 1 { print $1 }' "$CHECKSUM_PATH")"
  case "$EXPECTED_SHA" in
    '' | *[!0-9A-Fa-f]*) fail "the published checksum for $ARCHIVE is malformed; the archive was not installed" ;;
  esac
  [ "${#EXPECTED_SHA}" -eq 64 ] || fail "the published checksum for $ARCHIVE is malformed; the archive was not installed"
  if [ "$SHA_COMMAND" = shasum ]; then
    ACTUAL_SHA="$(shasum -a 256 "$ARCHIVE_PATH" | awk '{ print $1 }')"
  else
    ACTUAL_SHA="$(sha256sum "$ARCHIVE_PATH" | awk '{ print $1 }')"
  fi
  [ "$ACTUAL_SHA" = "$EXPECTED_SHA" ] || fail "checksum verification failed for $ARCHIVE; expected $EXPECTED_SHA but downloaded $ACTUAL_SHA"
  printf 'Verified SHA-256: %s\n' "$ACTUAL_SHA"

  EXTRACT_DIR="$TMP_DIR/extracted"
  mkdir -p "$EXTRACT_DIR"
  if [ "$ARCHIVE_KIND" = zip ]; then
    unzip -q "$ARCHIVE_PATH" -d "$EXTRACT_DIR" || fail "could not unpack $ARCHIVE with unzip"
  else
    tar -xzf "$ARCHIVE_PATH" -C "$EXTRACT_DIR" || fail "could not unpack $ARCHIVE with tar"
  fi
  if [ "$OS" = macos ]; then
    if [ -d "$EXTRACT_DIR/Axon.app" ]; then
      SOURCE_DIR="$EXTRACT_DIR"
    else
      SOURCE_DIR="$EXTRACT_DIR/Axon-$VERSION"
    fi
    [ -d "$SOURCE_DIR" ] || fail "$ARCHIVE did not contain Axon.app at its root or in Axon-$VERSION"
  else
    SOURCE_DIR="$EXTRACT_DIR/$CONTENT_DIR"
    [ -d "$SOURCE_DIR" ] || fail "$ARCHIVE did not contain the expected directory $CONTENT_DIR"
  fi
  executable_file "$SOURCE_DIR/$RELATIVE_CLI" || fail "$ARCHIVE did not contain the expected executable $RELATIVE_CLI"
  if [ "$OS" = macos ]; then
    macos_editor_usable "$SOURCE_DIR" || fail "$ARCHIVE did not contain a usable Axon Editor.app"
  fi

  STAGED_INSTALL="$INSTALL_DIR.installing"
  rm -rf "$STAGED_INSTALL" || fail "could not clear incomplete staging directory $STAGED_INSTALL"
  mkdir -p "$STAGED_INSTALL" || fail "could not create staging directory $STAGED_INSTALL"
  cp -R "$SOURCE_DIR"/. "$STAGED_INSTALL"/ || fail "could not stage Axon beside permanent install directory $INSTALL_DIR"
  executable_file "$STAGED_INSTALL/$RELATIVE_CLI" || fail "the staged CLI is not executable"
  if [ "$OS" = macos ]; then
    macos_editor_usable "$STAGED_INSTALL" || fail "the staged editor is not executable"
  fi
  if [ -e "$INSTALL_DIR" ]; then
    rm -rf "$INSTALL_DIR" || fail "could not replace incomplete install directory $INSTALL_DIR"
  fi
  mv "$STAGED_INSTALL" "$INSTALL_DIR" || fail "could not move the verified install into permanent path $INSTALL_DIR"
  printf '%s\n' "$VERSION" > "$MARKER" || fail "could not write installation marker at $MARKER"
else
  printf 'Axon %s is already installed at %s; reconciling daemon and PATH state.\n' "$VERSION" "$INSTALL_DIR"
fi

mkdir -p "$BIN_DIR" || fail "could not create PATH directory $BIN_DIR"
if [ "$OS" = linux ]; then
  CURRENT_LINK="$INSTALL_ROOT/current"
  STAGED_CURRENT="$INSTALL_ROOT/.current.$$.installing"
  rm -f "$STAGED_CURRENT"
  if [ -e "$CURRENT_LINK" ] && [ ! -L "$CURRENT_LINK" ]; then
    fail "stable install path $CURRENT_LINK exists and is not a symlink; move it aside and rerun the installer"
  fi
  ln -s "$INSTALL_DIR" "$STAGED_CURRENT" || fail "could not stage stable install link $STAGED_CURRENT"
  STABLE_CLI="$CURRENT_LINK/$RELATIVE_CLI"
else
  # Axon.app is already a stable external identity on macOS.
  STABLE_CLI="$CLI"
fi

printf 'Registering the daemon from permanent path %s...\n' "$CLI"
if ! "$CLI" daemon install; then
  [ "$OS" != linux ] || rm -f "$STAGED_CURRENT"
  fail "daemon registration failed; the stable client path was not changed"
fi
if [ "$OS" = linux ]; then
  mv -fT "$STAGED_CURRENT" "$CURRENT_LINK" || fail "could not update stable install link $CURRENT_LINK"
fi
ln -sfn "$STABLE_CLI" "$LINK_PATH" || fail "could not link $LINK_PATH to $STABLE_CLI"

printf '\nAxon %s installed successfully.\n' "$VERSION"
printf 'CLI: %s -> %s\n' "$LINK_PATH" "$STABLE_CLI"
case ":${PATH:-}:" in
  *":$BIN_DIR:"*) ;;
  *) printf 'Add %s to PATH, then open a new shell.\n' "$BIN_DIR" ;;
esac
printf '\nRegister Axon with an MCP client:\n'
printf "  claude mcp add axon -- '%s' mcp\n" "$STABLE_CLI"
printf "  codex mcp add axon -- '%s' mcp\n" "$STABLE_CLI"
if [ "$OS" = macos ]; then
  printf '\nApprove Axon.app in System Settings -> Privacy & Security -> Accessibility.\n'
fi