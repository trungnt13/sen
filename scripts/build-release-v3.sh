#!/usr/bin/env bash
set -euo pipefail

tag=${1:?expected a release tag}
output=${2:?expected a local output directory}
v8_dir=${3:?expected a directory with the fork V8 assets and release.json}
python=${PYTHON:-/usr/bin/python3.14}
target=x86_64-unknown-linux-musl
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
cd "$root"

if [[ "$(uname -s):$(uname -m)" != Linux:x86_64 || "$(getconf GNU_LIBC_VERSION)" != "glibc 2.35" ]]; then
  echo 'Build on x86-64 Ubuntu 22.04 (glibc 2.35), natively or in a local container.' >&2
  exit 1
fi
if ! LC_ALL=C /lib64/ld-linux-x86-64.so.2 --help | grep -F 'x86-64-v3 (supported, searched)' >/dev/null; then
  echo 'The build machine must expose the full x86-64-v3 feature set.' >&2
  exit 1
fi
if [[ -n ${SEN_V3_BUILDER_ID:-} && $SEN_V3_BUILDER_ID != "$(<scripts/musl-v3-builder.id)" ]]; then
  echo 'Use the pinned musl-v3 builder image from scripts/musl-v3-builder.id.' >&2
  exit 1
fi
if ! python=$(command -v "$python") || [[ "$("$python" -I --version)" != "Python 3.14.11" ]]; then
  echo 'Use Python 3.14.11 for musl v3. Check the builder image and PYTHON.' >&2
  exit 1
fi
sha=$(git rev-parse --verify "refs/tags/${tag}^{commit}")
if [[ "$(git rev-parse HEAD)" != "$sha" || -n "$(git status --porcelain --untracked-files=no)" ]]; then
  echo "Build from the clean checkout of $tag ($sha)." >&2
  exit 1
fi
version=$("$python" -I -c 'import tomllib; print(tomllib.load(open("codex-rs/Cargo.toml", "rb"))["workspace"]["package"]["version"])')
if [[ "$tag" != "v$version" ]]; then
  echo "Release tag $tag does not match Cargo version $version." >&2
  exit 1
fi

[[ "$output" = /* && "$v8_dir" = /* ]] || { echo 'Use absolute output and V8 paths.' >&2; exit 1; }
mkdir -p -- "$output"
output=$(cd -- "$output" && pwd -P)
exec 9>"$output/build.lock"
flock -n 9
release_target="$target-v3"
for path in "$output"/sen*"-$release_target.tar.gz"{,.provenance}; do
  if [[ -e "$path" || -L "$path" ]]; then
    echo "Preserving existing release output: $path" >&2
    exit 1
  fi
done

jobs=${SEN_V3_JOBS:-4}
[[ $jobs == 1 || $jobs == 4 ]] || { echo 'Set SEN_V3_JOBS to 1 or 4.' >&2; exit 1; }

# A reusable cache is separate from the candidate's immutable output.
cache=$output
if [[ -n ${SEN_V3_CACHE_DIR:-} ]]; then
  [[ $SEN_V3_CACHE_DIR = /* && ${SEN_V3_BUILDER_ID:-} =~ ^sha256:[0-9a-f]{64}$ ]] ||
    { echo 'Set an absolute v3 cache directory and the builder image ID.' >&2; exit 1; }
  cache=$(cd -- "$SEN_V3_CACHE_DIR" && pwd -P)
  [[ $(stat -c '%u:%a' "$cache") == "$UID:700" && $cache/ != "$output/"* && $output/ != "$cache/"* ]] ||
    { echo 'Use a separate, owner-only (0700) v3 cache.' >&2; exit 1; }
  [[ $(findmnt -rn -o VFS-OPTIONS -T /) == ro,* ]] ||
    { echo 'Run the pinned v3 builder image with --read-only for reuse.' >&2; exit 1; }
  exec 7<"$cache"
  flock -n 7 || { echo 'The v3 cache is busy.' >&2; exit 1; }
fi

# Cargo also loads config from the checkout's ancestors and CARGO_HOME.
cargo_home="$cache/cargo-home"
for config in "$cargo_home"/config{,.toml}; do
  if [[ -e "$config" || -L "$config" ]]; then
    echo "Remove local Cargo configuration from the release build: $config" >&2
    exit 1
  fi
done
directory="$root/codex-rs"
while :; do
  for config in "$directory"/.cargo/config{,.toml}; do
    if [[ -e "$config" || -L "$config" ]]; then
      if [[ "$config" != "$root/"* ]] || ! git ls-files --error-unmatch -- "$config" >/dev/null 2>&1; then
        echo "Release build cannot use untracked Cargo configuration: $config" >&2
        exit 1
      fi
    fi
  done
  [[ "$directory" == / ]] && break
  directory=$(dirname -- "$directory")
done

rustup=$(command -v rustup)
zig=$(command -v zig) || { echo 'Install Zig 0.14.0 for musl v3.' >&2; exit 1; }
if [[ "$("$zig" version)" != 0.14.0 ]]; then
  echo 'Install Zig 0.14.0 for musl v3.' >&2
  exit 1
fi
toolchain=$("$python" -I -c 'import tomllib; print(tomllib.load(open("codex-rs/rust-toolchain.toml", "rb"))["toolchain"]["channel"])')
build_env=(
  env -i "HOME=$HOME" "PATH=$(dirname -- "$rustup"):$(dirname -- "$zig"):/usr/bin:/bin"
  "RUSTUP_HOME=${RUSTUP_HOME:-$HOME/.rustup}" "RUSTUP_TOOLCHAIN=$toolchain"
  "CARGO_HOME=$cargo_home" "CARGO_TARGET_DIR=$cache/target" CARGO_NET_GIT_FETCH_WITH_CLI=true
  CARGO_PROFILE_RELEASE_LTO=fat CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1 CARGO_BUILD_JOBS=1
  CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO=off
  "RUSTFLAGS=-Ctarget-cpu=x86-64-v3 -Clink-arg=-Wl,--no-dynamic-linker -Cforce-unwind-tables=no"
  "STABLE_GIT_COMMIT=$sha"
  "CODEX_BWRAP_SOURCE_DIR=$root/codex-rs/vendor/bubblewrap"
  "RUSTY_V8_ARCHIVE=$v8_dir/librusty_v8_ptrcomp_sandbox_release_${target}.a.gz"
  "RUSTY_V8_SRC_BINDING_PATH=$v8_dir/src_binding_ptrcomp_sandbox_release_${target}.rs"
  AWS_LC_SYS_NO_JITTER_ENTROPY=1 AWS_LC_SYS_NO_JITTER_ENTROPY_x86_64_unknown_linux_musl=1
)

installed_targets=$("${build_env[@]}" "$rustup" target list --installed --toolchain "$toolchain")
if ! grep -Fxq "$target" <<< "$installed_targets"; then
  echo "Install the musl Rust standard library: rustup target add --toolchain $toolchain $target" >&2
  exit 1
fi

v8_version=$("${build_env[@]}" "$python" .github/scripts/rusty_v8_bazel.py resolved-v8-crate-version)
"${build_env[@]}" "$python" .github/scripts/verify-fork-v8.py "$v8_dir/release.json" "$v8_dir" "$target" "$v8_version"

# Cargo fingerprints do not cover changes to a profile at the same path,
# external native tools, or corruption of previously compiled dependencies.
cache_digest() {
  (
    cd "$root"
    printf '%s\n' "$cache" "$SEN_V3_BUILDER_ID" "$jobs"
    "${build_env[@]}" rustc -Vv
    "${build_env[@]}" dpkg-query -W
    "${build_env[@]}" tar -C "$sysroot" --sort=name --format=gnu -cf - bin lib
    sha256sum codex-rs/{rust-toolchain.toml,.cargo/config.toml} \
      scripts/{build-release-v3.sh,v3-rustc.sh,local-cargo.py,local-rustc-workspace.sh} \
      scripts/pgo/{setup.py,agent-linux-musl.json,code-mode-v3.order.gz,link-code-mode-v3.py,link-code-mode-v3.sh} \
      .github/scripts/install-musl-build-tools.sh
    cat "$v8_dir/rusty_v8_ptrcomp_sandbox_release_${target}.sha256"
    "${build_env[@]}" tar -C "$cache" --sort=name --format=gnu -cf - cargo-home target tools pgo
  ) | "${build_env[@]}" openssl dgst -sha256 -r
}

if [[ $cache != "$output" ]]; then
  sysroot=$("${build_env[@]}" rustc --print sysroot)
  [[ $(findmnt -rn -o VFS-OPTIONS -T "$sysroot") == ro,* ]] ||
    { echo 'Mount the pinned Rust toolchain read-only.' >&2; exit 1; }
  if [[ -f $cache/verified.sha256 ]]; then
    cache_digest > "$output/cache-input.sha256"
    cmp "$output/cache-input.sha256" "$cache/verified.sha256" ||
      { echo 'v3 cache or build inputs changed. Start with a fresh cache.' >&2; exit 1; }
    rm -- "$cache/verified.sha256"
    echo 'Verified Linux v3 dependency cache'
  elif [[ -n $(find "$cache" -mindepth 1 -maxdepth 1 -print -quit) ]]; then
    echo 'Unverified or interrupted v3 cache. Use an empty directory.' >&2
    exit 1
  fi
fi

musl_settings="$output/musl.env"
: > "$musl_settings"
"${build_env[@]}" TARGET="$target" GITHUB_ENV="$musl_settings" RUNNER_TEMP="$cache/tools" \
  CODEX_MUSL_SKIP_APT=1 CODEX_MUSL_RELEASE_LINK_FLAGS=relr bash .github/scripts/install-musl-build-tools.sh
while IFS= read -r setting; do
  case "$setting" in
    # Zig spells the x86-64-v3 CPU name with underscores.
    CFLAGS=*|CXXFLAGS=*) setting+=" -march=x86_64_v3" ;;
  esac
  build_env+=("$setting")
done < "$musl_settings"

cd codex-rs
echo "Building $tag at $sha: $target, x86-64-v3, Fat LTO, 1 codegen unit, PGO, $jobs Cargo jobs"
: > "$output/pgo.env"
"${build_env[@]}" "$python" ../scripts/pgo/setup.py --target "$target" --lto fat --cargo-jobs "$jobs" --output "$cache/pgo" --env-file "$output/pgo.env"
"${build_env[@]}" "$python" ../scripts/local-cargo.py build --locked --release --target "$target" --bin bwrap 2>&1 | tee "$output/bwrap.log"
release_dir="$cache/target/$target/release"
digest=$(sha256sum "$release_dir/bwrap")
mapfile -t pgo_env < "$output/pgo.env"
"${build_env[@]}" "${pgo_env[@]}" "RUSTC_WRAPPER=$root/scripts/v3-rustc.sh" ASM_BUILD_VARIANT=x86-64-v3-pgo "CODEX_BWRAP_SHA256=${digest%% *}" \
  CARGO_PROFILE_RELEASE_OPT_LEVEL=s "SEN_V3_PYTHON=$python" \
  "$python" ../scripts/local-cargo.py build --locked --release --target "$target" \
  --bin codex --bin codex-app-server --bin codex-code-mode-host --bin codex-exec-server --timings 2>&1 | tee "$output/build.log"

sha256sum "$cache/target/code-mode-v3.order" | tee "$output/code-mode-v3.order.sha256"
for executable in codex codex-app-server codex-code-mode-host codex-exec-server bwrap; do
  elf=$(LC_ALL=C readelf -hlWd "$release_dir/$executable")
  if [[ "$elf" != *'(Position-Independent Executable file)'* || "$elf" != *GNU_RELRO* ||
    "$elf" == *' INTERP '* || "$elf" == *'(NEEDED)'* || "$elf" != *'(RELRSZ)'* ]]; then
    echo "$executable must be a static PIE with GNU RELRO and packed relative relocations." >&2
    exit 1
  fi
done

mkdir -p "$output/staging"
attempt=$(mktemp -d "$output/staging/attempt.XXXXXX")
cd "$root"
TMPDIR="${RUNNER_TEMP:-$attempt}" "$python" .github/scripts/package-sen-release.py "$release_target" "$release_dir" "$attempt"
TMPDIR="${RUNNER_TEMP:-$attempt}" "$python" .github/scripts/smoke-codex-archive.py "$attempt" "$release_target" | tee "$attempt/smoke.log"

if [[ $cache != "$output" ]]; then
  # Only external dependencies may survive a change of candidate.
  mkdir -p "$output/pgo"
  cp "$cache/pgo/"{validation.json,agent.profdata} "$output/pgo/"
  (cd codex-rs && "${build_env[@]}" cargo clean --workspace --release --target "$target" --frozen)
  cache_digest > "$cache/pending.sha256"
  mv -- "$cache/pending.sha256" "$cache/verified.sha256"
fi

printf 'Source: %s (%s)\n' "$tag" "$sha"
for archive in "$attempt"/*.tar.gz; do
  name=${archive##*/}
  digest=$(sha256sum "$archive")
  printf '%s\n%s\n' "$sha" "${digest%% *}" > "$archive.provenance"
  mv -- "$archive.provenance" "$output/$name.provenance"
  mv -- "$archive" "$output/$name"
  printf '%s  %s\n' "${digest%% *}" "$output/$name"
done
