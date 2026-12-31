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
# Leading zeros are refused, as SemVer refuses them.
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
    # Resolved after extraction: the archive root is Axon.app itself, or in older releases a
    # version-named directory holding it beside a separate editor app. AXON_VERSION pins an older
    # release, so both layouts stay installable.
    CONTENT_DIR=""
    RELATIVE_CLI="Axon.app/Contents/Resources/bin/axon"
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

BIN_DIR="$HOME/.local/bin"
LINK_PATH="$BIN_DIR/axon"

bundle_value() {
  plutil -extract "$2" raw -o - "$1/Contents/Info.plist" 2>/dev/null
}

# Whether version $1 is newer than $2, as `axon update` orders them.
newer() {
  awk -v a="$1" -v b="$2" '
    function release(v, i) { i = index(v, "-"); return i ? substr(v, 1, i - 1) : v }
    function pre(v, i) { i = index(v, "-"); return i ? substr(v, i + 1) : "" }
    BEGIN {
      n = split(release(a), x, "."); m = split(release(b), y, ".")
      for (i = 1; i <= n || i <= m; i++)
        if (x[i] + 0 != y[i] + 0) exit !(x[i] + 0 > y[i] + 0)
      p = pre(a); q = pre(b)
      if (p == "" || q == "") exit !(p == "" && q != "")
      n = split(p, x, "."); m = split(q, y, ".")
      for (i = 1; i <= n && i <= m; i++) {
        if (x[i] "" == y[i] "") continue
        u = (x[i] ~ /^[0-9]+$/); w = (y[i] ~ /^[0-9]+$/)
        if (u && w) exit !(x[i] + 0 > y[i] + 0)
        if (u != w) exit !w
        exit !(x[i] "" > y[i] "")
      }
      exit !(n > m)
    }'
}

# Stops unless $1, which is at $APP or was a moment ago, may be replaced by $VERSION. Sets INSTALLED.
check_replaceable() {
  INSTALLED=""
  [ ! -L "$1" ] || fail "$APP is a link, not Axon itself; move it away and run this installer again. Nothing was changed"
  [ -e "$1" ] || return 0
  IDENTIFIER="$(bundle_value "$1" CFBundleIdentifier)" || IDENTIFIER=""
  [ "$IDENTIFIER" = com.bleugreen.axon ] || fail "$APP is not Axon; move it away and run this installer again. Nothing was changed"
  INSTALLED="$(bundle_value "$1" CFBundleShortVersionString)" || INSTALLED=""
  if [ -z "${AXON_VERSION:-}" ] && [ -n "$INSTALLED" ] && newer "$INSTALLED" "$VERSION"; then
    fail "Axon $INSTALLED at $APP is newer than the latest release, $VERSION. Nothing was changed; to go back to it, set AXON_VERSION=$VERSION"
  fi
}

# Whether $APP has every program its registration needs. The menu has been one of them since 0.4.0.
complete_app() {
  executable_file "$CLI" && executable_file "$APP/Contents/MacOS/Axon" || return 1
  newer 0.4.0 "$VERSION" ||
    executable_file "$APP/Contents/Library/Applications/Axon Menu.app/Contents/MacOS/AxonMenu"
}

# Whether launchd runs the daemon out of $APP. It can be registered from another copy.
runs_from_app() {
  REGISTERED="$(plutil -extract ProgramArguments.0 raw -o - "$HOME/Library/LaunchAgents/dev.axon.daemon.plist" 2>/dev/null)" || return 1
  # shellcheck disable=SC3013 # every macOS sh has -ef
  [ "${REGISTERED%%/Contents/*}" -ef "$APP" ] &&
    launchctl print "gui/$(id -u)/dev.axon.daemon" >/dev/null 2>&1
}

ALREADY_INSTALLED=0
if [ "$OS" = macos ]; then
  # One place for every version, replaced in place: macOS asks again about screen capture for an app at
  # a new path.
  INSTALL_DIR="$HOME/Applications"
  APP="$INSTALL_DIR/Axon.app"
  CLI="$INSTALL_DIR/$RELATIVE_CLI"
  check_replaceable "$APP"
  if [ "$INSTALLED" = "$VERSION" ]; then
    ! complete_app || ALREADY_INSTALLED=1
  elif [ -n "$INSTALLED" ] && newer "$INSTALLED" "$VERSION"; then
    printf 'Going back from Axon %s to %s, which AXON_VERSION asks for.\n' "$INSTALLED" "$VERSION"
  fi
  if [ "$ALREADY_INSTALLED" -eq 0 ]; then
    WRITTEN_DIR="$INSTALL_DIR"
    [ -e "$INSTALL_DIR" ] || WRITTEN_DIR="$HOME"
    if [ ! -d "$WRITTEN_DIR" ] || [ ! -w "$WRITTEN_DIR" ]; then
      fail "$WRITTEN_DIR is not a folder this user can write, so Axon cannot be installed at $APP. Nothing was changed"
    fi
  fi
else
  INSTALL_DIR="$HOME/.local/lib/axon/$VERSION"
  INSTALL_ROOT="$HOME/.local/lib/axon"
  MARKER="$INSTALL_DIR/.axon-install-complete"
  CLI="$INSTALL_DIR/$RELATIVE_CLI"
  if [ -f "$MARKER" ] && executable_file "$CLI"; then
    ALREADY_INSTALLED=1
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

TMP_DIR=""
STAGING=""
PREVIOUS=""
MADE_INSTALL_DIR=0
PLACED=0
RESTART=0

# macOS only: the replaced app takes its place again, unless the new one was registered. A failed
# `daemon install` puts the registration back itself, whichever copy that names. If it names this one,
# the daemon has to be restarted out of the bundle that is back.
put_back() {
  if [ -e "$APP" ] || [ -L "$APP" ]; then
    # Only this installer's own copy is moved out of the way.
    [ "$PLACED" -eq 1 ] || return 1
    mv "$APP" "$STAGING/refused" || return 1
  fi
  mv "$PREVIOUS" "$APP" || return 1
  PREVIOUS=""
  printf 'What was at %s was put back.\n' "$APP" >&2
  if [ "$PLACED" -eq 1 ] && [ "$RESTART" -eq 1 ]; then
    "$CLI" daemon restart || printf 'It could not be restarted; run: %s daemon install\n' "$CLI" >&2
  fi
}

cleanup() {
  [ -z "$TMP_DIR" ] || rm -rf "$TMP_DIR"
  if [ -n "$PREVIOUS" ] && ! put_back; then
    printf 'What was at %s could not be put back. It is safe at %s; move it there.\n' "$APP" "$PREVIOUS" >&2
    return
  fi
  if [ -n "$STAGING" ] && ! rm -rf "$STAGING"; then
    printf 'warning: could not remove the replaced copy in %s\n' "$STAGING" >&2
  fi
  if [ "$MADE_INSTALL_DIR" -eq 1 ]; then
    rmdir "$INSTALL_DIR" 2>/dev/null || :
  fi
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

if [ "$ALREADY_INSTALLED" -eq 0 ]; then
  TMP_DIR="$(mktemp -d 2>/dev/null)" || fail "could not create a temporary directory"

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
    if [ ! -e "$INSTALL_DIR" ]; then
      # -m sets the mode whatever the umask.
      mkdir -m 755 "$INSTALL_DIR" || fail "could not create $INSTALL_DIR"
      MADE_INSTALL_DIR=1
    fi
    # Beside the target, so that what follows are renames on one volume.
    STAGING="$(mktemp -d "$INSTALL_DIR/.axon-install.XXXXXX")" || fail "could not create a staging directory in $INSTALL_DIR"
    cp -R "$SOURCE_DIR/Axon.app" "$STAGING/Axon.app" || fail "could not stage Axon beside $APP"
    executable_file "$STAGING/$RELATIVE_CLI" || fail "the staged CLI is not executable"
    # Again, because something else can take the place while the release is downloaded.
    check_replaceable "$APP"
    if [ -e "$APP" ]; then
      ! runs_from_app || RESTART=1
      mv "$APP" "$STAGING/previous" ||
        fail "could not move the old Axon at $APP aside, so nothing was changed. If macOS says your terminal was prevented from modifying apps, allow it in System Settings -> Privacy & Security -> App Management and run this installer again"
      PREVIOUS="$STAGING/previous"
      # What was moved is what will be deleted, so that is what has to be Axon.
      check_replaceable "$PREVIOUS"
    fi
    if [ -e "$APP" ] || [ -L "$APP" ]; then
      fail "something else was put at $APP during the install; it was left alone"
    fi
    mv "$STAGING/Axon.app" "$APP" || fail "could not move the verified Axon to $APP"
    PLACED=1
  else
    STAGED_INSTALL="$INSTALL_DIR.installing"
    rm -rf "$STAGED_INSTALL" || fail "could not clear incomplete staging directory $STAGED_INSTALL"
    mkdir -p "$STAGED_INSTALL" || fail "could not create staging directory $STAGED_INSTALL"
    cp -R "$SOURCE_DIR"/. "$STAGED_INSTALL"/ || fail "could not stage Axon beside permanent install directory $INSTALL_DIR"
    executable_file "$STAGED_INSTALL/$RELATIVE_CLI" || fail "the staged CLI is not executable"
    if [ -e "$INSTALL_DIR" ]; then
      rm -rf "$INSTALL_DIR" || fail "could not replace incomplete install directory $INSTALL_DIR"
    fi
    mv "$STAGED_INSTALL" "$INSTALL_DIR" || fail "could not move the verified install into permanent path $INSTALL_DIR"
    printf '%s\n' "$VERSION" > "$MARKER" || fail "could not write installation marker at $MARKER"
  fi
else
  printf 'Axon %s is already installed at %s; reconciling daemon and PATH state.\n' "$VERSION" "${APP:-$INSTALL_DIR}"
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
  LINK_TARGET="$CURRENT_LINK/$RELATIVE_CLI"
  CLIENT_CLI="$LINK_TARGET"
else
  LINK_TARGET="$CLI"
  # The link, because it has led to the current Axon in every release, wherever the app was kept.
  CLIENT_CLI="$LINK_PATH"
fi

printf 'Registering the daemon from permanent path %s...\n' "$CLI"
if ! "$CLI" daemon install; then
  [ "$OS" != linux ] || rm -f "$STAGED_CURRENT"
  fail "daemon registration failed; the stable client path was not changed"
fi
# Registered, so whatever it replaced is no longer needed.
PREVIOUS=""
if [ "$OS" = linux ]; then
  mv -fT "$STAGED_CURRENT" "$CURRENT_LINK" || fail "could not update stable install link $CURRENT_LINK"
fi
ln -sfn "$LINK_TARGET" "$LINK_PATH" || fail "could not link $LINK_PATH to $LINK_TARGET"

printf '\nAxon %s installed successfully.\n' "$VERSION"
printf 'CLI: %s -> %s\n' "$LINK_PATH" "$LINK_TARGET"
case ":${PATH:-}:" in
  *":$BIN_DIR:"*) ;;
  *) printf 'Add %s to PATH, then open a new shell.\n' "$BIN_DIR" ;;
esac
printf '\nRegister Axon with an MCP client:\n'
printf "  claude mcp add axon -- '%s' mcp\n" "$CLIENT_CLI"
printf "  codex mcp add axon -- '%s' mcp\n" "$CLIENT_CLI"
if [ "$OS" = macos ]; then
  printf '\nApprove Axon.app in System Settings -> Privacy & Security -> Accessibility.\n'
  printf 'macOS also asks once whether Axon may bypass the system private window picker; choose Allow.\n'
fi