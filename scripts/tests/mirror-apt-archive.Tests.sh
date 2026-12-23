#!/usr/bin/env bash
# Behavioural tests for scripts/mirror-apt-archive.sh (issue #1518).
#
# They source the real script and run its entry point against a small archive signed with a
# throwaway key and served over file://. The properties that matter: a good archive arrives
# byte for byte, and anything unsigned, altered or missing leaves no output at all.
#
# The archive-damaging functions are passed to refuses() by name.
# shellcheck disable=SC2329
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
WORK="$(mktemp -d)"
trap 'rm -rf -- "$WORK"' EXIT

# shellcheck source=/dev/null
source "$ROOT/scripts/mirror-apt-archive.sh"

new_key() {
  # new_key <home>: create a signing key and print its fingerprint
  mkdir -m 700 "$1"
  gpg --homedir "$1" --batch --quiet --pinentry-mode loopback --passphrase '' \
    --quick-generate-key 'Mirror Test <test@example.invalid>' ed25519 sign never 2>/dev/null
  gpg --homedir "$1" --batch --with-colons --list-keys | awk -F: '$1 == "fpr" { print $10; exit }'
}

sign_suite() {
  # sign_suite <key home> <dists/suite directory>
  rm -f "$2/InRelease" "$2/Release.gpg"
  gpg --homedir "$1" --batch --quiet --clearsign --output "$2/InRelease" "$2/Release"
  gpg --homedir "$1" --batch --quiet --armor --detach-sign --output "$2/Release.gpg" "$2/Release"
}

write_release() {
  # write_release <archive> <suite>
  local dist="$1/dists/$2" index=main/binary-amd64/Packages
  printf 'Origin: Test\nSuite: %s\nSHA256:\n %s %s %s\n' "$2" \
    "$(sha256sum "$dist/$index" | cut -d ' ' -f 1)" "$(stat -c %s "$dist/$index")" "$index" \
    >"$dist/Release"
}

add_package() {
  # add_package <archive> <suite> <pool path>
  printf 'Package: ok-player\nFilename: %s\nSize: %s\nSHA256: %s\n\n' "$3" \
    "$(stat -c %s "$1/$3")" "$(sha256sum "$1/$3" | cut -d ' ' -f 1)" \
    >>"$1/dists/$2/main/binary-amd64/Packages"
}

FINGERPRINT="$(new_key "$WORK/key")"
new_key "$WORK/other" >/dev/null

# Point the sourced script at the throwaway identity; the production values have no override.
# shellcheck disable=SC2034
{
  OKP_APT_SIGNING_FINGERPRINT="$FINGERPRINT"
  OKP_APT_MIRROR_ROOT="$WORK"
  OKP_APT_PUBLIC_KEY_RELATIVE='public.asc'
  OKP_APT_MIRROR_RETRIES=0
}
gpg --homedir "$WORK/key" --batch --armor --export --output "$WORK/public.asc"

GOOD="$WORK/good"
mkdir -p "$GOOD/pool/main"
printf 'shared package' >"$GOOD/pool/main/shared.deb"
printf 'candidate package' >"$GOOD/pool/main/candidate.deb"
for suite in stable candidate; do
  mkdir -p "$GOOD/dists/$suite/main/binary-amd64"
  add_package "$GOOD" "$suite" pool/main/shared.deb
done
add_package "$GOOD" candidate pool/main/candidate.deb
for suite in stable candidate; do
  write_release "$GOOD" "$suite"
  sign_suite "$WORK/key" "$GOOD/dists/$suite"
done
cp "$WORK/public.asc" "$GOOD/ok-player-archive-keyring.asc"
gpg --homedir "$WORK/key" --batch --export --output "$GOOD/ok-player-archive-keyring.gpg"
okp_apt_write_sources_stanza "$GOOD/ok-player.sources" "$OKP_APT_BASE_URL_DEFAULT" stable
okp_apt_write_sources_stanza "$GOOD/ok-player-candidate.sources" "$OKP_APT_BASE_URL_DEFAULT" candidate

# The entry point runs in its own shell with errexit on. Called from an `if` it would run with
# errexit suspended, which is not how the workflow runs it.
mirror() {
  set +e
  (set -e; okp_apt_mirror_main "$2" "file://$1") >"$WORK/log" 2>&1
  status=$?
  set -e
}

failures=0
mkdir "$WORK/site"
touch "$WORK/site/index.html"
mirror "$GOOD" "$WORK/site"
if ((status == 0)) && diff -r "$GOOD" "$WORK/site/apt" && [[ -e "$WORK/site/index.html" ]]; then
  echo 'PASS a signed archive is carried over byte for byte'
else
  cat "$WORK/log" >&2
  echo 'FAIL a signed archive is carried over byte for byte' >&2
  failures=1
fi

refuses() {
  # refuses <label> <expected message> <function that damages $BAD>
  BAD="$WORK/bad"
  rm -rf "$BAD" "$WORK/out"
  cp -a "$GOOD" "$BAD"
  "$3"
  mirror "$BAD" "$WORK/out"
  if ((status == 0)); then
    echo "FAIL $1: the archive was accepted" >&2
  elif [[ -e "$WORK/out/apt" ]]; then
    echo "FAIL $1: a refused archive was left in the site" >&2
  elif ! grep -qF -- "$2" "$WORK/log"; then
    echo "FAIL $1: expected '$2', got: $(cat "$WORK/log")" >&2
  else
    echo "PASS refuses $1"
    return
  fi
  failures=1
}

unsigned() { cp "$BAD/dists/stable/Release" "$BAD/dists/stable/InRelease"; }
no_detached_signature() { rm "$BAD/dists/stable/Release.gpg"; }
wrong_key() { sign_suite "$WORK/other" "$BAD/dists/candidate"; }
swapped_suite() { cp "$BAD"/dists/stable/{InRelease,Release,Release.gpg} "$BAD/dists/candidate/"; }
altered_index() { sed -i 's/ok-player/ok-playex/' "$BAD/dists/stable/main/binary-amd64/Packages"; }
altered_package() { printf 'shared pAckage' >"$BAD/pool/main/shared.deb"; }
missing_package() { rm "$BAD/pool/main/candidate.deb"; }
missing_suite() { rm -r "$BAD/dists/candidate"; }
foreign_keyring() { gpg --homedir "$WORK/other" --batch --yes --export --output "$BAD/ok-player-archive-keyring.gpg"; }
altered_stanza() { sed -i 's/^Suites: .*/Suites: candidate/' "$BAD/ok-player.sources"; }
escaping_path() {
  sed -i 's#pool/main/shared.deb#pool/../../escape.deb#' "$BAD/dists/stable/main/binary-amd64/Packages"
  write_release "$BAD" stable
  sign_suite "$WORK/key" "$BAD/dists/stable"
}

refuses 'an unsigned InRelease' 'InRelease is not signed by the trusted archive key' unsigned
refuses 'a missing detached signature' 'could not fetch dists/stable/Release.gpg' no_detached_signature
refuses 'a suite signed by another key' 'candidate InRelease is not signed' wrong_key
refuses 'one suite served as the other' 'names another suite' swapped_suite
refuses 'an altered index' 'does not match the SHA256' altered_index
refuses 'an altered package' 'does not match the SHA256' altered_package
refuses 'a missing package' 'could not fetch pool/main/candidate.deb' missing_package
refuses 'a missing suite' 'could not fetch dists/candidate/InRelease' missing_suite
refuses 'a keyring with another key' 'does not carry exactly the trusted archive keys' foreign_keyring
refuses 'an altered source stanza' 'is not the stanza this repository defines' altered_stanza
refuses 'a signed path outside the pool' 'names an unexpected path' escaping_path

exit "$failures"
