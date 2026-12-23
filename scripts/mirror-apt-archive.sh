#!/usr/bin/env bash
# Carry the already published, already signed APT archive into a new Pages site (issue #1518).
#
# A Pages deploy replaces the whole site, so a deploy that does not contain apt/ deletes the
# archive every provisioned .deb install points at. The archive is frozen: nothing builds new
# Linux .deb packages, and the signing key is not reachable from a hosted runner. So this copies
# the live archive byte for byte, original signatures included, and signs nothing.
#
# Nothing is trusted because of where it was downloaded from. For each suite, InRelease and
# Release.gpg must verify against the key committed in this repository, every index must match
# the digest in the signed Release, and every package must match the digest in its signed index.
# Any gap aborts before the output directory is touched; there is no unsigned or partial result.
#
# Usage: mirror-apt-archive.sh <output-dir> [archive-base-url]
# Requires: curl, gpg, gpgv, sha256sum.
set -euo pipefail

OKP_APT_MIRROR_ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=/dev/null
source "$OKP_APT_MIRROR_ROOT/scripts/apt-archive-identity.sh"

# Not an environment knob: the tests lower it so a deliberately missing file fails at once.
OKP_APT_MIRROR_RETRIES=5

okp_apt_mirror_fail() {
  printf '::error::%s\n' "$*" >&2
  exit 1
}

# file:// is allowed so the tests can serve a fixture archive without a network.
okp_apt_mirror_fetch() {
  # okp_apt_mirror_fetch <base-url> <relative path> <staging root>
  local base_url="$1" path="$2" root="$3"
  mkdir -p "$(dirname -- "${root}/${path}")"
  curl --proto '=https,file' --fail --silent --show-error --location \
    --retry "$OKP_APT_MIRROR_RETRIES" --retry-all-errors --connect-timeout 20 --max-time 300 \
    --output "${root}/${path}" "${base_url}/${path}" \
    || okp_apt_mirror_fail "could not fetch ${path} from the published APT archive; refusing to deploy a site without it."
}

# Paths come from downloaded text, so they are checked before they become file names.
okp_apt_mirror_check_path() {
  # okp_apt_mirror_check_path <path> <required prefix>
  [[ "$1" == "$2"* && "$1" =~ ^[A-Za-z0-9._+~/-]+$ && "/$1/" != */../* ]] \
    || okp_apt_mirror_fail "the published APT archive names an unexpected path: $1"
}

okp_apt_mirror_check_file() {
  # okp_apt_mirror_check_file <file> <sha256> <size> <label>
  [[ "$(stat -c %s -- "$1")" == "$3" ]] \
    || okp_apt_mirror_fail "$4 does not have the size the signed archive records."
  [[ "$(sha256sum -- "$1" | cut -d ' ' -f 1)" == "$2" ]] \
    || okp_apt_mirror_fail "$4 does not match the SHA256 the signed archive records."
}

okp_apt_mirror_suite() {
  # okp_apt_mirror_suite <base-url> <suite> <staging root> <trusted keyring> <scratch dir>
  local base_url="$1" suite="$2" root="$3" keyring="$4" scratch="$5"
  local dist="dists/${suite}" file sha size path
  local index="${dist}/${OKP_APT_COMPONENT}/binary-${OKP_APT_ARCH}/Packages"

  for file in InRelease Release Release.gpg; do
    okp_apt_mirror_fetch "$base_url" "${dist}/${file}" "$root"
  done
  gpgv --quiet --keyring "$keyring" --output "${scratch}/${suite}.signed" \
    "${root}/${dist}/InRelease" \
    || okp_apt_mirror_fail "the ${suite} InRelease is not signed by the trusted archive key."
  gpgv --quiet --keyring "$keyring" "${root}/${dist}/Release.gpg" "${root}/${dist}/Release" \
    || okp_apt_mirror_fail "the ${suite} Release is not signed by the trusted archive key."
  cmp --silent "${scratch}/${suite}.signed" "${root}/${dist}/Release" \
    || okp_apt_mirror_fail "the ${suite} InRelease and Release describe different archives."
  # Both suites carry the same key, so a valid signature alone would accept one served as the other.
  grep -qx "Suite: ${suite}" "${root}/${dist}/Release" \
    || okp_apt_mirror_fail "the Release published for ${suite} names another suite."

  awk '/^[^ ]/ { wanted = ($1 == "SHA256:"); next } wanted { print $1, $2, $3 }' \
    "${root}/${dist}/Release" >"${scratch}/${suite}.indexes"
  while read -r sha size path; do
    okp_apt_mirror_check_path "$path" "${OKP_APT_COMPONENT}/"
    okp_apt_mirror_fetch "$base_url" "${dist}/${path}" "$root"
    okp_apt_mirror_check_file "${root}/${dist}/${path}" "$sha" "$size" "${dist}/${path}"
  done <"${scratch}/${suite}.indexes"
  [[ -s "${root}/${index}" ]] \
    || okp_apt_mirror_fail "the signed ${suite} Release lists no package index."

  awk '
    /^Filename: / { path = $2 }
    /^Size: / { size = $2 }
    /^SHA256: / { sha = $2 }
    /^$/ { if (seen) print sha, size, path; sha = size = path = ""; seen = 0; next }
    { seen = 1 }
    END { if (seen) print sha, size, path }
  ' "${root}/${index}" >"${scratch}/${suite}.packages"
  [[ -s "${scratch}/${suite}.packages" ]] \
    || okp_apt_mirror_fail "the signed ${suite} index lists no packages."
  while read -r sha size path; do
    okp_apt_mirror_check_path "$path" 'pool/'
    # The suites share one pool, so a package both carry is fetched once and checked twice.
    [[ -e "${root}/${path}" ]] || okp_apt_mirror_fetch "$base_url" "$path" "$root"
    okp_apt_mirror_check_file "${root}/${path}" "$sha" "$size" "$path"
  done <"${scratch}/${suite}.packages"
  printf 'APT suite %s: signature valid, %s package(s) verified\n' \
    "$suite" "$(wc -l <"${scratch}/${suite}.packages")"
}

# The keyring and source stanzas are not covered by a signature, so they are compared with what
# this repository says they must be.
okp_apt_mirror_client_material() {
  # okp_apt_mirror_client_material <base-url> <staging root> <scratch dir>
  local base_url="$1" root="$2" scratch="$3" extension suite name
  for extension in asc gpg; do
    name="${OKP_APT_KEYRING_BASENAME}.${extension}"
    okp_apt_mirror_fetch "$base_url" "$name" "$root"
    [[ "$(okp_apt_key_fingerprints "${root}/${name}" | sort)" \
      == "$(okp_apt_trusted_fingerprints | sort)" ]] \
      || okp_apt_mirror_fail "the published ${name} does not carry exactly the trusted archive keys."
  done
  for suite in "$OKP_APT_STABLE_SUITE" "$OKP_APT_CANDIDATE_SUITE"; do
    name="$OKP_APT_SOURCES_BASENAME"
    [[ "$suite" == "$OKP_APT_STABLE_SUITE" ]] || name="ok-player-${suite}.sources"
    okp_apt_mirror_fetch "$base_url" "$name" "$root"
    okp_apt_write_sources_stanza "${scratch}/${name}" "$OKP_APT_BASE_URL_DEFAULT" "$suite"
    cmp --silent "${scratch}/${name}" "${root}/${name}" \
      || okp_apt_mirror_fail "the published ${name} is not the stanza this repository defines."
  done
}

okp_apt_mirror_main() {
  local out="${1:?usage: mirror-apt-archive.sh <output-dir> [archive-base-url]}"
  local base_url="${2:-$OKP_APT_BASE_URL_DEFAULT}"
  local public_key="${OKP_APT_MIRROR_ROOT}/${OKP_APT_PUBLIC_KEY_RELATIVE}" suite
  [[ ! -e "${out}/apt" ]] || okp_apt_mirror_fail "${out}/apt already exists; refusing to merge archives."

  OKP_APT_MIRROR_WORK="$(mktemp -d)"
  trap 'rm -rf -- "$OKP_APT_MIRROR_WORK"' EXIT
  local root="${OKP_APT_MIRROR_WORK}/apt" scratch="${OKP_APT_MIRROR_WORK}/scratch"
  mkdir -p "$root" "$scratch"

  [[ "$(okp_apt_key_fingerprints "$public_key" | sort)" \
    == "$(okp_apt_trusted_fingerprints | sort)" ]] \
    || okp_apt_mirror_fail "the committed archive key is not exactly the trusted set."
  gpg --batch --no-tty --quiet --dearmor --output "${scratch}/trusted.gpg" "$public_key"

  for suite in "$OKP_APT_STABLE_SUITE" "$OKP_APT_CANDIDATE_SUITE"; do
    okp_apt_mirror_suite "$base_url" "$suite" "$root" "${scratch}/trusted.gpg" "$scratch"
  done
  okp_apt_mirror_client_material "$base_url" "$root" "$scratch"

  mkdir -p "$out"
  mv -- "$root" "${out}/apt"
  printf 'Signed APT archive carried over from %s (%s)\n' \
    "$base_url" "$(du -sh -- "${out}/apt" | cut -f 1)"
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  okp_apt_mirror_main "$@"
fi
