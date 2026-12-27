#!/bin/sh

set -eu

RELEASE="${CODEX_RELEASE:-latest}"
NON_INTERACTIVE="${CODEX_NON_INTERACTIVE:-false}"
DAEMON_ONLY="${CODEX_INSTALL_DAEMON_ONLY:-0}"
release_api="https://api.github.com/repositories/1311776648/releases"

voice_root="codex-resources/voice"
voice_dirs="$voice_root $voice_root/bin $voice_root/lib $voice_root/lib/gstreamer-1.0 $voice_root/licenses"
# macOS awk rejects literal newlines in values passed with -v.
voice_files="bin/codex-voice-host manifest.json runtime.json NOTICE.md sources.json \
licenses/LGPL-2.1.txt licenses/Opus.txt licenses/PCRE2.md licenses/libffi.txt \
licenses/proxy-libintl.txt licenses/sljit.txt licenses/zlib.txt"
package_layout_receipt=".sen-package-layout"

component=cli
update_current=""
CODEX_HOME_DIR="${CODEX_HOME:-$HOME/.codex}"
INSTALL_ROOT="$CODEX_HOME_DIR/packages/sen-standalone"
# Releases before the SEN root installed here.
OLD_INSTALL_ROOT="$CODEX_HOME_DIR/packages/asm-standalone"
LOCK_STALE_AFTER_SECS=600

path_action="already"
path_profile=""
conflict_manager=""
lock_kind=""
tmp_dir=""

step() {
  printf '==> %s\n' "$1"
}

warn() {
  printf 'WARNING: %s\n' "$1" >&2
}

validate_version() {
  version="$1"
  if ! printf '%s\n' "$version" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+(-(alpha|beta)(\.[0-9]+)*)?(\+[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$'; then
    echo "Invalid SEN release version: $version. Expected latest or x.y.z[-alpha|-beta], with optional .N numeric parts and +build metadata." >&2
    return 1
  fi
}

# validate_version limits prereleases to alpha/beta followed by numeric fields.
compare_release_versions() {
  LC_ALL=C awk -v latest="$1" -v installed="$2" '
    function parts(v, fields) {
      sub(/\+.*/, "", v)
      if (!sub(/-alpha/, ".0", v) && !sub(/-beta/, ".1", v)) v = v ".2"
      return split(v, fields, /[.]/)
    }
    # Compare as decimal strings without rounding long release counters.
    function compare_number(x, y) {
      sub(/^0+/, "", x)
      sub(/^0+/, "", y)
      if (length(x) != length(y)) return length(x) > length(y) ? 1 : -1
      return ("n" x > "n" y) - ("n" x < "n" y)
    }
    BEGIN {
      n = parts(latest, a)
      m = parts(installed, b)
      for (i = 1; i <= n && i <= m; i++) {
        order = compare_number(a[i], b[i])
        if (order != 0) { print order; exit }
      }
      print (n > m) - (n < m)
    }
  '
}

parse_args() {
  while [ "$#" -gt 0 ]; do
    case "$1" in
      app-server | exec-server)
        if [ "$component" != cli ]; then
          echo "Select only one SEN server per install." >&2
          exit 1
        fi
        component="$1"
        ;;
      --release)
        if [ "$#" -lt 2 ]; then
          echo "--release requires a value." >&2
          exit 1
        fi
        RELEASE="$2"
        shift
        ;;
      --update-current)
        case "${2:-}" in
          /*) update_current="$2" ;;
          *) echo "--update-current requires an absolute executable path." >&2; exit 1 ;;
        esac
        shift
        ;;
      --help | -h)
        cat <<EOF
Usage: install.sh [app-server | exec-server] [--release VERSION]

By default, install the SEN CLI (sen and codex).
  app-server   Install sen-app-server with its headless runtime.
  exec-server  Install sen-exec-server with rg and, on Linux, bwrap.

Server installs do not start a service or replace the CLI.

On Linux, the selected release must provide a musl package.

Environment:
  CODEX_RELEASE          Version to install; overridden by --release.
  CODEX_NON_INTERACTIVE  Set to 1, true, or yes to skip prompts.
  CODEX_HOME             Root for SEN's standalone package state.
  CODEX_INSTALL_DIR      Directory for the selected command links.
EOF
        exit 0
        ;;
      *)
        echo "Unknown argument: $1" >&2
        exit 1
        ;;
    esac
    shift
  done
}

download_file() {
  url="$1"
  output="$2"
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL "$url" -o "$output"
  elif command -v wget >/dev/null 2>&1; then
    wget -q -O "$output" "$url"
  else
    echo "curl or wget is required to install SEN." >&2
    exit 1
  fi
}

download_text() {
  url="$1"
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL "$url"
  elif command -v wget >/dev/null 2>&1; then
    wget -q -O - "$url"
  else
    echo "curl or wget is required to install SEN." >&2
    exit 1
  fi
}

parse_release_metadata() {
  # Bound awk's record size so compact, single-line JSON stays fast on every
  # supported awk implementation. JSON strings cannot contain literal newlines,
  # so the record boundaries inserted by fold do not change the document.
  LC_ALL=C fold -b -w 4096 | LC_ALL=C awk '
    function finish_string(value) {
      if (object_depth == 1 && (key == "tag_name" || key == "url")) {
        print key "\t" value
      } else if (object_depth == asset_object_depth) {
        if (key == "name") {
          asset_name = value
        } else if (key == "digest") {
          asset_digest = value
        } else if (key == "state") {
          asset_state = value
        }
      }

      expecting_value = 0
      key = ""
    }

    {
      for (i = 1; i <= length($0); i++) {
        char = substr($0, i, 1)

        if (in_string) {
          if (escaped) {
            token = token "\\" char
            escaped = 0
          } else if (char == "\\") {
            escaped = 1
          } else if (char == "\"") {
            in_string = 0
            if (string_is_value) {
              finish_string(token)
            } else {
              pending_key = token
            }
          } else {
            token = token char
          }
          continue
        }

        if (char == "\"") {
          in_string = 1
          token = ""
          escaped = 0
          string_is_value = expecting_value
        } else if (char == ":" && pending_key != "") {
          key = pending_key
          pending_key = ""
          expecting_value = 1
        } else if (char == "{") {
          object_depth++
          if (assets_array_depth != 0 &&
              array_depth == assets_array_depth &&
              asset_object_depth == 0) {
            asset_object_depth = object_depth
            asset_name = ""
            asset_digest = ""
            asset_state = ""
          }
          expecting_value = 0
          key = ""
        } else if (char == "}") {
          if (object_depth == asset_object_depth) {
            if (asset_name != "") {
              print "asset\t" asset_name "\t" asset_digest "\t" asset_state
            }
            asset_object_depth = 0
            asset_name = ""
            asset_digest = ""
          }
          object_depth--
          expecting_value = 0
          key = ""
          pending_key = ""
        } else if (char == "[") {
          array_depth++
          if (expecting_value && key == "assets" && object_depth == 1) {
            assets_array_depth = array_depth
          }
          expecting_value = 0
          key = ""
        } else if (char == "]") {
          if (array_depth == assets_array_depth) {
            assets_array_depth = 0
          }
          array_depth--
          expecting_value = 0
          key = ""
          pending_key = ""
        } else if (char == ",") {
          expecting_value = 0
          key = ""
          pending_key = ""
        }
      }
    }

    END {
      if (in_string || object_depth != 0 || array_depth != 0) {
        exit 1
      }
    }
  '
}

release_url_for_asset() {
  printf 'https://github.com/trungnt13/sen/releases/download/v%s/%s\n' "$2" "$1"
}

parse_downloaded_release_metadata() {
  requested_release="$1"
  source_name="$2"
  if ! release_metadata="$(printf '%s\n' "$release_json" | parse_release_metadata)"; then
    echo "Could not parse $source_name release metadata for SEN $requested_release." >&2
    return 1
  fi
}

resolve_metadata_version() {
  release_tag="$(printf '%s\n' "$release_metadata" | awk -F '\t' '$1 == "tag_name" { print $2; exit }')"
  case "$release_tag" in
    v*) metadata_version="${release_tag#v}" ;;
    *) metadata_version="" ;;
  esac
  if [ -z "$metadata_version" ]; then
    echo "Failed to resolve the latest SEN release version." >&2
    return 1
  fi
  validate_version "$metadata_version"
}

resolve_release_metadata() {
  requested_release="${RELEASE#v}"
  if [ -z "$RELEASE" ] || [ "$requested_release" = latest ]; then
    requested_release=latest
    metadata_url="$release_api/latest"
  else
    validate_version "$requested_release"
    metadata_url="$release_api/tags/v$requested_release"
  fi

  if ! release_json="$(download_text "$metadata_url")"; then
    echo "Could not fetch GitHub release metadata for SEN $requested_release. GitHub API may be unavailable or rate limited." >&2
    exit 1
  fi

  parse_downloaded_release_metadata "$requested_release" "GitHub"
  release_url="$(printf '%s\n' "$release_metadata" | awk -F '\t' '$1 == "url" { print $2; exit }')"
  case "$release_url" in
    https://api.github.com/repos/trungnt13/sen/releases/[0-9]*) ;;
    *) echo "GitHub metadata did not identify the SEN release repository." >&2; return 1 ;;
  esac

  resolve_metadata_version
  if [ "$requested_release" != latest ] && [ "$metadata_version" != "$requested_release" ]; then
    echo "GitHub metadata does not match requested SEN release $requested_release." >&2
    return 1
  fi
  resolved_version="$metadata_version"
}

release_asset_digest_or_empty() {
  asset="$1"

  digest="$(printf '%s\n' "$release_metadata" | awk -F '\t' -v asset="$asset" '
    $1 == "asset" && $2 == asset {
      print $3
      exit
    }
  ')"

  case "$digest" in
    sha256:????????????????????????????????????????????????????????????????)
      digest="${digest#sha256:}"
      case "$digest" in
        *[!0-9a-fA-F]*) return 1 ;;
      esac
      printf '%s\n' "$digest"
      ;;
    *)
      return 1
      ;;
  esac
}

release_asset_exists() {
  asset="$1"

  printf '%s\n' "$release_metadata" | awk -F '\t' -v asset="$asset" -v state="${2:-}" '
    $1 == "asset" && $2 == asset && (state == "" || $4 == state) { found = 1 }
    END { exit !found }
  '
}

release_asset_digest() {
  asset="$1"

  digest="$(release_asset_digest_or_empty "$asset" || true)"
  if [ -z "$digest" ]; then
    echo "Could not find SHA-256 digest for release asset $asset." >&2
    exit 1
  fi

  printf '%s\n' "$digest"
}

select_release_assets() {
  asset_target="$vendor_target"
  if [ "$os" = linux ] && release_asset_exists "SHA256SUMS-$vendor_target-v3" uploaded &&
    linux_x86_64_v3_supported; then
    asset_target="$vendor_target-v3"
  fi

  package_asset="sen-$archive_kind-$asset_target.tar.gz"
  checksum_asset="SHA256SUMS-$asset_target"
  if ! release_asset_exists "$package_asset" uploaded || ! release_asset_exists "$checksum_asset" uploaded; then
    if [ "$os" = linux ] && [ "$asset_target" = "$vendor_target" ]; then
      echo "SEN release $resolved_version does not provide a ready Linux x86_64 musl package (archive and target checksum manifest required). This installer only supports musl on Linux." >&2
    else
      echo "Missing SEN release archive ($package_asset) or $checksum_asset for $resolved_version." >&2
    fi
    return 1
  fi
  download_url="$(release_url_for_asset "$package_asset" "$resolved_version")"
  checksum_url="$(release_url_for_asset "$checksum_asset" "$resolved_version")"
}

validate_checksum_manifest() {
  LC_ALL=C awk -v target="$2" '
    BEGIN {
      count = split("-package -app-server -app-server-package -code-mode-host -exec-server", suffixes)
      required["sen-" target ".tar.gz"] = 1
      for (i = 1; i <= count; i++) required["sen" suffixes[i] "-" target ".tar.gz"] = 1
      required["install.sh"] = 1
    }
    NF != 2 || length($1) != 64 || $1 ~ /[^0-9a-fA-F]/ || !($2 in required) || seen[$2]++ { invalid = 1 }
    END { exit invalid || NR != count + 2 }
  ' "$1"
}

package_archive_digest() {
  asset="$1"
  manifest_path="$2"

  digest="$(awk -v asset="$asset" '
    $2 == asset && length($1) == 64 && $1 !~ /[^0-9a-fA-F]/ {
      print tolower($1)
      found = 1
      exit
    }
    END {
      if (!found) {
        exit 1
      }
    }
  ' "$manifest_path" 2>/dev/null || true)"

  if [ -z "$digest" ]; then
    echo "Could not find SHA-256 digest for $asset in SHA256SUMS." >&2
    return 1
  fi

  printf '%s\n' "$digest"
}

file_sha256() {
  path="$1"

  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$path" | awk '{print $1}'
    return
  fi

  if command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$path" | awk '{print $1}'
    return
  fi

  if command -v openssl >/dev/null 2>&1; then
    openssl dgst -sha256 "$path" | sed 's/^.*= //'
    return
  fi

  echo "sha256sum, shasum, or openssl is required to verify the SEN download." >&2
  exit 1
}

verify_archive_digest() {
  verify_path="$1"
  verify_expected_digest="$2"
  verify_actual_digest="$(file_sha256 "$verify_path")"

  if [ "$verify_actual_digest" != "$verify_expected_digest" ]; then
    echo "Downloaded SEN asset checksum did not match expected digest." >&2
    echo "expected: $verify_expected_digest" >&2
    echo "actual:   $verify_actual_digest" >&2
    return 1
  fi
}

linux_x86_64_v3_supported() {
  # glibc checks the whole level, including whether the OS enabled AVX state.
  LC_ALL=C /lib64/ld-linux-x86-64.so.2 --help 2>/dev/null |
    LC_ALL=C grep -Eq '^[[:space:]]+x86-64-v3 \(supported, searched\)$'
}

require_command() {
  if ! command -v "$1" >/dev/null 2>&1; then
    echo "$1 is required to install SEN." >&2
    exit 1
  fi
}

pick_profile() {
  # Use the same shell-specific split Homebrew documents because there is no
  # universal startup file across macOS/Linux login and interactive shells.
  case "$os:${SHELL:-}" in
    darwin:*/zsh)
      printf '%s\n' "$HOME/.zprofile"
      ;;
    darwin:*/bash)
      printf '%s\n' "$HOME/.bash_profile"
      ;;
    linux:*/zsh)
      printf '%s\n' "$HOME/.zshrc"
      ;;
    linux:*/bash)
      printf '%s\n' "$HOME/.bashrc"
      ;;
    *)
      printf '%s\n' "$HOME/.profile"
      ;;
  esac
}

add_to_path() {
  path_action="already"
  path_profile=""

  case ":$PATH:" in
    *":$BIN_DIR:"*)
      if [ -z "$conflict_manager" ] && [ "$(command -v "$command_name" || true)" = "$BIN_PATH" ]; then
        return
      fi
      ;;
  esac

  profile="$(pick_profile)"
  path_profile="$profile"
  begin_marker="# >>> SEN installer >>>"
  end_marker="# <<< SEN installer <<<"
  # Recognize the PATH block written by older installers.
  if [ -f "$profile" ] && ! grep -Fxq "$begin_marker" "$profile" && grep -Fxq "# >>> Codex installer >>>" "$profile"; then
    begin_marker="# >>> Codex installer >>>"
    end_marker="# <<< Codex installer <<<"
  fi
  # Escape the directory for double quotes. Quote ! separately for interactive shells.
  path_prefix=$(printf '%s:\n' "$BIN_DIR" | LC_ALL=C sed 's/[\\"$`]/\\&/g; s/!/"\\!"/g')
  path_line="export PATH=\"$path_prefix\$PATH\""

  if [ -f "$profile" ] && grep -F "$begin_marker" "$profile" >/dev/null 2>&1; then
    if grep -F "$path_line" "$profile" >/dev/null 2>&1; then
      path_action="configured"
      return
    fi

    if grep -F "$end_marker" "$profile" >/dev/null 2>&1; then
      rewrite_path_block "$profile" "$begin_marker" "$end_marker" "$path_line"
      path_action="updated"
      return
    fi
  fi

  append_path_block "$profile" "$begin_marker" "$end_marker" "$path_line"
  path_action="added"
}

append_path_block() {
  profile="$1"
  begin_marker="$2"
  end_marker="$3"
  path_line="$4"

  {
    printf '\n%s\n' "$begin_marker"
    printf '%s\n' "$path_line"
    printf '%s\n' "$end_marker"
  } >>"$profile"
}

rewrite_path_block() {
  profile="$1"
  begin_marker="$2"
  end_marker="$3"
  path_line="$4"
  tmp_profile="$tmp_dir/profile.$$.tmp"

  CODEX_PATH_LINE="$path_line" awk -v begin="$begin_marker" -v end="$end_marker" '
    BEGIN {
      in_block = 0
      replaced = 0
    }
    $0 == begin {
      if (!replaced) {
        print begin
        print ENVIRON["CODEX_PATH_LINE"]
        print end
        replaced = 1
      }
      in_block = 1
      next
    }
    in_block {
      if ($0 == end) {
        in_block = 0
      }
      next
    }
    {
      print
    }
    END {
      if (in_block != 0) {
        exit 1
      }
    }
  ' "$profile" >"$tmp_profile"
  mv "$tmp_profile" "$profile"
}

mkdir_lock_is_stale() {
  [ -d "$LOCK_DIR" ] || return 1

  pid="$(cat "$LOCK_DIR/pid" 2>/dev/null || true)"
  started_at="$(cat "$LOCK_DIR/started_at" 2>/dev/null || true)"
  now="$(date +%s 2>/dev/null || printf '0')"

  case "$started_at" in
    ''|*[!0-9]*)
      started_at=0
      ;;
  esac

  if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; then
    return 1
  fi

  if [ "$started_at" -eq 0 ] || [ "$now" -eq 0 ]; then
    return 0
  fi

  [ $((now - started_at)) -ge "$LOCK_STALE_AFTER_SECS" ]
}

acquire_install_lock() {
  # The lock moves with the old root, so installers of either age share it.
  lock_root="$INSTALL_ROOT"
  if [ -d "$OLD_INSTALL_ROOT" ]; then
    lock_root="$OLD_INSTALL_ROOT"
  fi
  LOCK_FILE="$lock_root/install.lock"
  LOCK_DIR="$lock_root/install.lock.d"
  # Never recreate the old root while another installer is moving it.
  if [ "$lock_root" = "$INSTALL_ROOT" ]; then
    mkdir -p "$INSTALL_ROOT"
  fi

  if [ "$os" = "darwin" ] && command -v lockf >/dev/null 2>&1; then
    : >>"$LOCK_FILE"
    exec 9<>"$LOCK_FILE"
    lockf 9
    lock_kind="lockf"
    return
  fi

  if command -v flock >/dev/null 2>&1; then
    exec 9>"$LOCK_FILE"
    flock 9
    lock_kind="flock"
    return
  fi

  while ! mkdir "$LOCK_DIR" 2>/dev/null; do
    if mkdir_lock_is_stale; then
      warn "Removing stale installer lock at $LOCK_DIR"
      rm -rf "$LOCK_DIR"
      continue
    fi
    sleep 1
  done

  printf '%s\n' "$$" >"$LOCK_DIR/pid"
  date +%s >"$LOCK_DIR/started_at" 2>/dev/null || true
  lock_kind="mkdir"
}

release_install_lock() {
  if [ "$lock_kind" = "mkdir" ]; then
    rm -rf "$LOCK_DIR" 2>/dev/null || true
  elif [ "$lock_kind" = "flock" ] || [ "$lock_kind" = "lockf" ]; then
    exec 9>&-
  fi
  lock_kind=""
}

cleanup_stale_install_artifacts() {
  mkdir -p "$RELEASES_DIR" "$STANDALONE_ROOT"

  find "$RELEASES_DIR" -mindepth 1 -maxdepth 1 -name '.staging.*' -exec rm -rf {} +
  find "$STANDALONE_ROOT" -mindepth 1 -maxdepth 1 -name '.current.*' -exec rm -f {} +

  if [ -z "$update_current" ] && [ "$component" = cli ] && [ -d "$BIN_DIR" ]; then
    find "$BIN_DIR" -mindepth 1 -maxdepth 1 -name '.codex.*' -exec rm -f {} +
  fi
}

replace_path_with_symlink() {
  link_path="$1"
  link_target="$2"
  tmp_link="$3"

  rm -f "$tmp_link"
  ln -s "$link_target" "$tmp_link"

  # Never unlink the selected package between releases.
  if [ "$os" = darwin ]; then
    /bin/mv -hf "$tmp_link" "$link_path"
  else
    mv -Tf "$tmp_link" "$link_path"
  fi
}

version_from_binary() {
  codex_path="$1"

  if [ ! -x "$codex_path" ]; then
    return 1
  fi

  "$codex_path" --version 2>/dev/null | sed -n 's/.* \([0-9][0-9A-Za-z.+-]*\)$/\1/p' | head -n 1
}

resolve_existing_codex() {
  command -v codex 2>/dev/null || true
}

classify_existing_codex() {
  existing_path="$1"

  if [ -z "$existing_path" ] || [ "$existing_path" = "$COMPAT_BIN_PATH" ]; then
    return 1
  fi

  case "$existing_path" in
    /opt/homebrew/* | /usr/local/*)
      if [ "$os" = "darwin" ]; then
        printf 'brew\n'
        return 0
      fi
      ;;
  esac

  if [ -f "$existing_path" ] &&
    LC_ALL=C head -n 1 "$existing_path" 2>/dev/null |
      LC_ALL=C grep -aFx '#!/usr/bin/env node' >/dev/null 2>&1; then
    case "$existing_path" in
      *".bun"*)
        printf 'bun\n'
        ;;
      *)
        printf 'npm\n'
        ;;
    esac
    return 0
  fi

  return 1
}

prompt_yes_no() {
  prompt="$1"

  case "$NON_INTERACTIVE" in
    1 | [Tt][Rr][Uu][Ee] | [Yy][Ee][Ss])
      return 1
      ;;
  esac

  if ( : </dev/tty ) 2>/dev/null; then
    printf '%s [y/N] ' "$prompt" >/dev/tty
    if ! IFS= read -r answer </dev/tty; then
      return 1
    fi
  elif [ -t 0 ]; then
    printf '%s [y/N] ' "$prompt"
    if ! IFS= read -r answer; then
      return 1
    fi
  else
    return 1
  fi

  case "$answer" in
    y | Y | yes | YES)
      return 0
      ;;
    *)
      return 1
      ;;
  esac
}

print_launch_instructions() {
  if [ "$path_action" = "already" ]; then
    step "$BIN_DIR is already on PATH"
    step "Current terminal: $command_name"
  else
    step "Current terminal: $path_line && $command_name"
  fi
  step "Future terminals: open a new terminal and run: $command_name"

  case "$path_action" in
    added) step "PATH was added to $path_profile" ;;
    updated) step "PATH was updated in $path_profile" ;;
    configured) step "PATH is already configured in $path_profile" ;;
  esac
}

maybe_launch_sen_now() {
  if prompt_yes_no "Start SEN now?"; then
    step "Launching SEN"
    if [ -t 0 ]; then
      "$BIN_PATH"
    elif [ "$os" = "darwin" ]; then
      # macOS can't poll /dev/tty for keyboard events. Open the controlling device directly.
      launch_tty="$(ps -p "$$" -o tty= | awk '{print $1}')"
      "$BIN_PATH" <"/dev/$launch_tty"
    else
      "$BIN_PATH" </dev/tty
    fi
  fi
}

detect_conflicting_install() {
  existing_path="$(resolve_existing_codex)"
  manager="$(classify_existing_codex "$existing_path" || true)"

  if [ -z "$manager" ]; then
    return
  fi

  conflict_manager="$manager"
  step "Detected an existing $manager-managed codex command at $existing_path"
  warn "PATH order determines which codex command runs. Use sen to start SEN."
}

handle_conflicting_install() {
  if [ -z "$conflict_manager" ]; then
    return
  fi

  case "$conflict_manager" in
    brew)
      uninstall_cmd="brew uninstall --cask codex"
      ;;
    bun)
      uninstall_cmd="bun remove -g @openai/codex"
      ;;
    *)
      uninstall_cmd="npm uninstall -g @openai/codex"
      ;;
  esac

  if prompt_yes_no "Remove the existing $conflict_manager-managed package with $uninstall_cmd?"; then
    step "Running: $uninstall_cmd"
    if ! sh -c "$uninstall_cmd"; then
      warn "Could not remove the $conflict_manager-managed package. Continuing with the SEN install."
    fi
  else
    warn "Keeping the $conflict_manager-managed package. Use sen to start SEN."
  fi
}

validate_package_manifest() {
  manifest_path="$1"
  expected_version="$2"
  expected_target="$3"

  [ -f "$manifest_path" ] && [ ! -L "$manifest_path" ] &&
    [ "$(wc -c <"$manifest_path")" -le 4096 ] || return 1
  # The canonical manifest is a small flat object with literal names/values.
  # Parse its grammar rather than accepting matching fields in malformed JSON.
  LC_ALL=C awk -v version="$expected_version" -v target="$expected_target" -v variant="$variant" '
    function skip_space() { sub(/^[ \t\r\n]*/, "", rest) }
    function take_string( token) {
      skip_space()
      if (!match(rest, /^"[^"\\]*"/)) { invalid = 1; return "" }
      token = substr(rest, 2, RLENGTH - 2)
      rest = substr(rest, RLENGTH + 1)
      return token
    }
    { document = document $0 "\n" }
    END {
      expected["version"] = version
      expected["target"] = target
      expected["variant"] = variant
      expected["entrypoint"] = "bin/" variant
      expected["resourcesDir"] = "codex-resources"
      expected["pathDir"] = "codex-path"
      expected["execServer"] = "bin/codex-exec-server"
      rest = document
      skip_space()
      if (substr(rest, 1, 1) != "{") exit 1
      rest = substr(rest, 2)
      while (!invalid) {
        key = take_string()
        if (invalid || seen[key]++) exit 1
        skip_space()
        if (substr(rest, 1, 1) != ":") exit 1
        rest = substr(rest, 2)
        skip_space()
        if (key == "layoutVersion") {
          if (substr(rest, 1, 1) != "1") exit 1
          rest = substr(rest, 2)
        } else {
          value = take_string()
          if (!(key in expected) || value != expected[key]) exit 1
        }
        skip_space()
        separator = substr(rest, 1, 1)
        rest = substr(rest, 2)
        if (separator == "}") break
        if (separator != ",") exit 1
      }
      skip_space()
      if (invalid || rest != "" || !seen["layoutVersion"]) exit 1
      for (key in expected) if (!seen[key]) exit 1
    }
  ' "$manifest_path"
}

package_files_are_complete() {
  package_dir="$1"
  expected_version="$2"
  expected_target="$3"

  for directory in bin codex-path codex-resources; do
    [ -d "$package_dir/$directory" ] &&
      [ ! -L "$package_dir/$directory" ] || return 1
  done
  executable_paths="bin/codex-exec-server codex-path/rg"
  if [ "$component" != exec-server ]; then
    executable_paths="$executable_paths $entrypoint bin/codex-code-mode-host"
  fi
  linux_layout=legacy
  if [ "$os" = linux ]; then
    executable_paths="$executable_paths codex-resources/bwrap"
    # Unmarked Linux installs predate voice-free packages and still need voice.
    layout_receipt="$package_dir/$package_layout_receipt"
    if [ -e "$layout_receipt" ] || [ -L "$layout_receipt" ]; then
      [ -f "$layout_receipt" ] && [ ! -L "$layout_receipt" ] &&
        printf 'voice-free\n' | cmp -s "$layout_receipt" - || return 1
      [ ! -e "$package_dir/$voice_root" ] && [ ! -L "$package_dir/$voice_root" ] || return 1
      linux_layout=voice-free
    fi
  fi
  if [ "$os" = linux ] && [ "$linux_layout" = legacy ]; then
    executable_paths="$executable_paths $voice_root/bin/codex-voice-host"
    for directory in $voice_dirs; do
      [ -d "$package_dir/$directory" ] && [ ! -L "$package_dir/$directory" ] || return 1
    done
    # The sealed runtime receipt lists every packaged library and plugin.
    voice_libraries=$(LC_ALL=C awk '
      /^[[:space:]]*"path": "lib\/(gstreamer-1\.0\/)?[A-Za-z0-9_+.-]+\.so(\.[0-9]+)*",$/ {
        print substr($2, 2, length($2) - 3)
      }
    ' "$package_dir/$voice_root/runtime.json") || return 1
    [ -n "$voice_libraries" ] || return 1
    for voice_file in $voice_files $voice_libraries; do
      path="$package_dir/$voice_root/$voice_file"
      [ -f "$path" ] && [ ! -L "$path" ] && [ -s "$path" ] || return 1
    done
  fi
  for executable in $executable_paths; do
    [ -f "$package_dir/$executable" ] &&
      [ ! -L "$package_dir/$executable" ] &&
      [ -x "$package_dir/$executable" ] || return 1
  done
  validate_package_manifest "$package_dir/codex-package.json" "$expected_version" "$expected_target" || return 1
  [ "$(version_from_binary "$package_dir/$entrypoint")" = "$expected_version" ]
}

install_fork_release() {
  release_dir="$1"
  archive_path="$2"
  stage_release="$RELEASES_DIR/.staging.$(basename "$release_dir").$$"

  # Check names AND member types before extraction: even an allowed path could
  # otherwise be a link or device that writes outside the staging directory.
  tar -tzf "$archive_path" >"$tmp_dir/archive-members" || return 1
  tar -tvzf "$archive_path" >"$tmp_dir/archive-types" || return 1
  if ! archive_layout=$(LC_ALL=C awk -v entry="$entrypoint" -v os="$os" -v voice="$voice_root" -v voice_dirs="$voice_dirs" -v voice_files="$voice_files" '
    function member_type(name) {
      if (name in required) return required[name]
      if (name in legacy_voice) return legacy_voice[name]
      if (os == "linux" && name ~ /^codex-resources\/voice\/lib\/(gstreamer-1\.0\/)?[A-Za-z0-9_+.-]+\.so(\.[0-9]+)*$/) return "-"
      return ""
    }
    BEGIN {
      required["bin/"] = "d"
      required["codex-path/"] = "d"
      required["codex-resources/"] = "d"
      required["codex-package.json"] = "-"
      if (entry != "bin/codex-exec-server") {
        required[entry] = "-"
        required["bin/codex-code-mode-host"] = "-"
      }
      required["bin/codex-exec-server"] = "-"
      required["codex-path/rg"] = "-"
      if (os == "linux") {
        required["codex-resources/bwrap"] = "-"
        count = split(voice_dirs, dirs)
        for (i = 1; i <= count; i++) legacy_voice[dirs[i] "/"] = "d"
        count = split(voice_files, files)
        for (i = 1; i <= count; i++) legacy_voice[voice "/" files[i]] = "-"
      }
    }
    NR == FNR {
      if (member_type($0) == "" || members[$0]++) invalid = 1
      if (index($0, voice "/") == 1) has_voice = 1
      next
    }
    {
      name = $NF
      if (types[name]++ || substr($1, 1, 1) != member_type(name)) invalid = 1
    }
    END {
      for (name in required) if (members[name] != 1 || types[name] != 1) invalid = 1
      # Older Linux packages are accepted only with their complete voice bundle.
      if (has_voice && entry == "bin/codex-exec-server") invalid = 1
      if (has_voice) {
        for (name in legacy_voice) if (members[name] != 1 || types[name] != 1) invalid = 1
      }
      for (name in members) if (members[name] != types[name]) invalid = 1
      for (name in types) if (members[name] != types[name]) invalid = 1
      if (invalid) exit 1
      print has_voice ? "legacy" : "voice-free"
    }
  ' "$tmp_dir/archive-members" "$tmp_dir/archive-types"); then
    echo "SEN archive must contain a complete canonical package with regular files only." >&2
    return 1
  fi
  mkdir -p "$RELEASES_DIR"
  rm -rf "$stage_release"
  mkdir "$stage_release"
  tar -xzf "$archive_path" -C "$stage_release"
  if [ "$os" = linux ] && [ "$archive_layout" = voice-free ]; then
    printf '%s\n' "$archive_layout" >"$stage_release/$package_layout_receipt"
  fi
  if ! package_files_are_complete "$stage_release" "$resolved_version" "$vendor_target"; then
    echo "Invalid SEN package metadata or required executables." >&2
    rm -rf "$stage_release"
    return 1
  fi
  if [ -e "$release_dir" ] || [ -L "$release_dir" ]; then
    # Never overwrite a running Linux package. For old embedded updaters,
    # keep the canonical path if the only difference is missing executables.
    if { [ -n "$update_current" ] || [ "$os" = linux ]; } &&
      [ -d "$release_dir" ] && [ ! -L "$release_dir" ] &&
      find "$release_dir" ! -type d ! -type f -print >"$tmp_dir/special" &&
      [ ! -s "$tmp_dir/special" ]; then
      missing=""
      if [ -z "$update_current" ]; then
        for helper in $executable_paths; do
          if [ ! -e "$release_dir/$helper" ]; then
            missing="$missing $helper"
          elif [ ! -x "$release_dir/$helper" ]; then
            missing=""
            break
          fi
        done
        # Compare everything else before publishing any missing file.
        for helper in $missing; do
          mv "$stage_release/$helper" "$stage_release.${helper##*/}"
        done
      fi
      if { [ -n "$update_current" ] || [ -n "$missing" ]; } &&
        diff -r "$stage_release" "$release_dir" >/dev/null; then
        for helper in $missing; do
          mv -T "$stage_release.${helper##*/}" "$release_dir/$helper"
        done
        rm -rf "$stage_release"
        return
      fi
      for helper in $missing; do
        mv "$stage_release.${helper##*/}" "$stage_release/$helper"
      done
    fi
    if [ -n "$update_current" ]; then
      echo "Cannot update $label: cached package differs from the release. Repair $release_dir first." >&2
      rm -rf "$stage_release"
      return 1
    fi
    if [ "$os" = linux ]; then
      release_dir="$release_base.repair-$generation"
    else
      rm -rf "$release_dir"
    fi
  fi
  mv "$stage_release" "$release_dir"
}

matches_release() {
  [ "$1" = "$RELEASES_DIR/$2-$3" ] && return 0
  [ "$os" = linux ] || return 1
  case "${1#"$RELEASES_DIR/$2-$3.repair-"}" in
    ''|0*|*[!0-9]*) return 1 ;;
  esac
}

release_dir_is_complete() {
  release_dir="$1"
  expected_version="$2"
  expected_target="$3"
  expected_asset_target="$4"

  [ -d "$release_dir" ] && [ ! -L "$release_dir" ] &&
    matches_release "$release_dir" "$expected_version" "$expected_asset_target" || return 1
  package_files_are_complete "$release_dir" "$expected_version" "$expected_target"
}

update_current_link() {
  release_dir="$1"
  tmp_link="$STANDALONE_ROOT/.current.$$"

  replace_path_with_symlink "$CURRENT_LINK" "$release_dir" "$tmp_link"
}

# Move the old root once, while its lock is held. Existing daemon and command links
# keep resolving through a symlink. An old installer can still write through it, so
# normalize its receipts and selections on every run.
adopt_old_install_root() {
  if [ -d "$OLD_INSTALL_ROOT" ] && [ ! -L "$OLD_INSTALL_ROOT" ] && [ ! -e "$INSTALL_ROOT" ]; then
    ln -sf sen-standalone "$OLD_INSTALL_ROOT.moved"
    mv "$OLD_INSTALL_ROOT" "$INSTALL_ROOT"
  fi
  # A leftover link means that the move finished but the old path was not restored.
  if [ -L "$OLD_INSTALL_ROOT.moved" ] && [ -d "$INSTALL_ROOT" ]; then
    replace_path_with_symlink "$OLD_INSTALL_ROOT" sen-standalone "$OLD_INSTALL_ROOT.moved"
  fi
  [ -L "$OLD_INSTALL_ROOT" ] || return 0
  for root in "$INSTALL_ROOT" "$INSTALL_ROOT/app-server" "$INSTALL_ROOT/exec-server"; do
    for receipt in "$root"/releases/*/.asm-package-layout; do
      if [ -f "$receipt" ]; then
        mv "$receipt" "${receipt%/*}/$package_layout_receipt"
      fi
    done
    selected="$(readlink "$root/current" || true)"
    case "$selected" in
      "$OLD_INSTALL_ROOT"/*)
        replace_path_with_symlink "$root/current" "$INSTALL_ROOT${selected#"$OLD_INSTALL_ROOT"}" "$root/.current.$$"
        ;;
    esac
  done
  case "$update_current" in
    "$OLD_INSTALL_ROOT"/*) update_current="$INSTALL_ROOT${update_current#"$OLD_INSTALL_ROOT"}" ;;
  esac
}

# Earlier installs linked into the old root, or directly to the single-file executor.
is_old_command_link() {
  old_current="$OLD_INSTALL_ROOT${CURRENT_LINK#"$INSTALL_ROOT"}"
  case "$(readlink "$BIN_PATH" || true)" in
    "$old_current/$entrypoint") ;;
    "$old_current/codex-exec-server") [ "$component" = exec-server ] ;;
    *) return 1 ;;
  esac
}

update_visible_commands() {
  mkdir -p "$BIN_DIR"
  if is_old_command_link; then
    replace_path_with_symlink "$BIN_PATH" "$CURRENT_LINK/$entrypoint" "$BIN_DIR/.$command_name.$$"
  elif [ ! -L "$BIN_PATH" ]; then
    ln -s "$CURRENT_LINK/$entrypoint" "$BIN_PATH"
  fi
  if [ "$component" != cli ]; then
    return
  fi
  tmp_link="$BIN_DIR/.codex.$$"

  replace_path_with_symlink "$COMPAT_BIN_PATH" "$CURRENT_LINK/$entrypoint" "$tmp_link"

  replace_path_with_symlink \
    "$CODE_MODE_HOST_BIN_PATH" \
    "$CURRENT_LINK/bin/codex-code-mode-host" \
    "$BIN_DIR/.codex-code-mode-host.$$"
}

verify_visible_commands() {
  [ "$(readlink "$BIN_PATH")" = "$CURRENT_LINK/$entrypoint" ]
  "$BIN_PATH" --version >/dev/null
  if [ "$component" = cli ]; then
    [ -x "$COMPAT_BIN_PATH" ]
    [ -x "$CODE_MODE_HOST_BIN_PATH" ]
  fi
}

parse_args "$@"
# Share the installer lock for PATH edits, but select each release independently.
if [ "$component" = cli ]; then
  STANDALONE_ROOT="$INSTALL_ROOT"
  command_name=sen
  label="SEN CLI"
  archive_kind=package
  variant=codex
else
  STANDALONE_ROOT="$INSTALL_ROOT/$component"
  command_name="sen-$component"
  label="SEN $component"
  variant="codex-$component"
  archive_kind="$component"
  if [ "$component" = app-server ]; then
    archive_kind=app-server-package
  fi
fi
entrypoint="bin/$variant"
RELEASES_DIR="$STANDALONE_ROOT/releases"
CURRENT_LINK="$STANDALONE_ROOT/current"

if [ -n "$update_current" ]; then
  RELEASE=latest
elif [ "$DAEMON_ONLY" = "1" ] || [ "${CODEX_INSTALL_DEFER_SELECTION:-0}" = "1" ] ||
  [ "${CODEX_INSTALL_IF_LATEST:-0}" = "1" ] || [ "${CODEX_INSTALL_IF_CURRENT:-0}" = "1" ]; then
  echo "SEN installer does not support daemon-only or automatic updater modes." >&2
  exit 1
fi

require_command mktemp
require_command tar

case "$(uname -s)" in
  Darwin)
    os="darwin"
    ;;
  Linux)
    os="linux"
    ;;
  *)
    echo "SEN installer supports macOS Apple Silicon and Linux x86_64 only." >&2
    exit 1
    ;;
esac

machine="$(uname -m)"
if [ "$os" = "darwin" ] && [ "$machine" = "x86_64" ] &&
  [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || true)" = "1" ]; then
  machine="arm64"
fi

case "$os:$machine" in
  darwin:arm64 | darwin:aarch64)
    vendor_target="aarch64-apple-darwin"
    platform_label="macOS (Apple Silicon)"
    ;;
  linux:x86_64 | linux:amd64)
    vendor_target="x86_64-unknown-linux-musl"
    platform_label="Linux (x64)"
    ;;
  *)
    echo "Unsupported SEN release target: $(uname -s) $(uname -m)" >&2
    exit 1
    ;;
esac

resolve_release_metadata
tmp_dir="$(mktemp -d)"
cleanup() {
  release_install_lock
  if [ -n "$tmp_dir" ]; then
    rm -rf "$tmp_dir"
  fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

acquire_install_lock
adopt_old_install_root
if [ -n "$update_current" ]; then
  if [ ! -L "$CURRENT_LINK" ] ||
    ! current_release="$(CDPATH='' cd -P "$CURRENT_LINK" && pwd -P)" ||
    [ "$current_release/$entrypoint" != "$update_current" ] ||
    [ -L "$current_release/bin" ] || [ -L "$update_current" ] || [ ! -f "$update_current" ]; then
    echo "Cannot update $label: $CURRENT_LINK no longer selects this executable." >&2
    exit 1
  fi
  current_version="$(version_from_binary "$update_current")"
  validate_version "$current_version"
  if ! matches_release "$current_release" "$current_version" "$vendor_target" &&
    ! { [ "$os" = linux ] && matches_release "$current_release" "$current_version" "$vendor_target-v3"; }; then
    echo "Cannot update $label: the running executable does not match a managed release." >&2
    exit 1
  fi
  case "$(compare_release_versions "$resolved_version" "$current_version")" in
    0) step "$label $current_version is already up to date."; exit 0 ;;
    -1) step "$label $current_version is newer than Latest ($resolved_version); keeping it."; exit 0 ;;
    1) ;;
    *) echo "Could not compare SEN release versions." >&2; exit 1 ;;
  esac
else
  current_version="$(version_from_binary "$CURRENT_LINK/$entrypoint" || true)"
  BIN_DIR="${CODEX_INSTALL_DIR:-$HOME/.local/bin}"
  BIN_PATH="$BIN_DIR/$command_name"
  COMPAT_BIN_PATH="$BIN_DIR/codex"
  CODE_MODE_HOST_BIN_PATH="$BIN_DIR/codex-code-mode-host"
  if [ "$component" = cli ]; then
    detect_conflicting_install
  fi
  if { [ -e "$BIN_PATH" ] || [ -L "$BIN_PATH" ]; } &&
    [ "$(readlink "$BIN_PATH" || true)" != "$CURRENT_LINK/$entrypoint" ] &&
    ! is_old_command_link; then
    echo "Cannot install SEN: $BIN_PATH already exists. Move it or set CODEX_INSTALL_DIR." >&2
    exit 1
  fi
fi

select_release_assets
release_base="$RELEASES_DIR/$resolved_version-$asset_target"
release_dir="$release_base"
if [ "$os" = linux ]; then
  generation=1
  for repair in "$release_base".repair-*; do
    matches_release "$repair" "$resolved_version" "$asset_target" || continue
    number=${repair##*.repair-}
    if [ "$number" -ge "$generation" ]; then
      release_dir="$repair"
      generation=$((number + 1))
    fi
  done
  # A release-pinned installer can restore the original after a repair.
  if [ -z "$update_current" ] && [ "$generation" -gt 1 ] &&
    selected="$(readlink "$CURRENT_LINK")" && [ "$selected" != "$release_dir" ] &&
    (release_dir_is_complete "$selected" "$resolved_version" "$vendor_target" "$asset_target"); then
    release_dir="$selected"
  fi
fi

if [ -n "$current_version" ] && [ "$current_version" != "$resolved_version" ]; then
  step "Updating $label from $current_version to $resolved_version"
elif [ -n "$current_version" ]; then
  step "Updating $label"
else
  step "Installing $label"
fi
step "Detected platform: $platform_label"
step "Resolved version: $resolved_version"
step "Selected package: $package_asset"

cleanup_stale_install_artifacts

if [ -n "$update_current" ] || ! release_dir_is_complete "$release_dir" "$resolved_version" "$vendor_target" "$asset_target"; then
  if [ -z "$update_current" ] && { [ -e "$release_dir" ] || [ -L "$release_dir" ]; }; then
    warn "Found incomplete existing release at $release_dir; reinstalling."
  fi

  archive_path="$tmp_dir/$package_asset"
  checksum_path="$tmp_dir/$checksum_asset"

  step "Downloading $label archive"
  checksum_digest="$(release_asset_digest "$checksum_asset")"
  download_file "$checksum_url" "$checksum_path"
  verify_archive_digest "$checksum_path" "$checksum_digest"
  if ! validate_checksum_manifest "$checksum_path" "$asset_target"; then
    echo "Invalid platform checksum manifest: $checksum_asset." >&2
    exit 1
  fi
  installer_digest="$(package_archive_digest install.sh "$checksum_path")"
  [ "$installer_digest" = "$(release_asset_digest install.sh)" ] || {
    echo "SEN installer metadata and platform checksum manifest disagree." >&2
    exit 1
  }
  expected_digest="$(package_archive_digest "$package_asset" "$checksum_path")"
  release_digest="$(release_asset_digest "$package_asset")"
  [ "$expected_digest" = "$release_digest" ] || {
    echo "SEN release metadata and SHA256SUMS disagree." >&2
    exit 1
  }
  download_file "$download_url" "$archive_path"
  verify_archive_digest "$archive_path" "$expected_digest"

  step "Installing $label to $release_dir"
  install_fork_release "$release_dir" "$archive_path"
fi
if ! release_dir_is_complete "$release_dir" "$resolved_version" "$vendor_target" "$asset_target"; then
  echo "Installed SEN command did not report expected version $resolved_version." >&2
  exit 1
fi
update_current_link "$release_dir"
if [ "$release_dir" != "$release_base" ] && [ -z "$update_current" ]; then
  step "Older built-in updaters may not recognize a repaired package. If so, rerun the shell installer for $component."
fi
if [ -n "$update_current" ]; then
  printf '%s updated to %s. Restart any running instances to use it.\n' "$label" "$resolved_version"
  exit 0
fi
# Do not create auto-update-version: inherited runtime updaters target OpenAI.
update_visible_commands
add_to_path
verify_visible_commands
release_install_lock
handle_conflicting_install
print_launch_instructions

printf '%s %s installed successfully.\n' "$label" "$resolved_version"
if [ "$component" != cli ]; then
  if [ "$os" = linux ]; then
    step "The package includes rg and bwrap."
  else
    step "The package includes rg."
  fi
  step "To update $label, rerun this installer with $component."
  exit 0
fi
step "To update SEN, rerun this installer."
step "The package includes rg and required platform resources; use a system shell."
if [ "$os" = linux ] && [ -d "$release_dir/$voice_root" ]; then
  step "Voice requires glibc 2.35+ and host audio support; the core CLI does not require glibc."
fi
maybe_launch_sen_now
