#!/bin/bash
# Cuts a release: tags the version in Cargo.toml on main, pushes the tag,
# and has goreleaser publish the archives on git.mills.io (see
# .goreleaser.yml).
#
#   scripts/release.sh             release the version in Cargo.toml
#   scripts/release.sh --snapshot  the archives a release would have, in
#                                  dist/, signed and notarised, with
#                                  nothing tagged or published
#
# UNSIGNED=1 does either without signing or notarising.
#
# GITEA_TOKEN (scope write:repository) must be set to release. The notes
# are docs/releases/<tag>.md when it exists, or the file NOTES names, else
# the commits since the last tag. GORELEASER is the command that runs
# goreleaser; by default go fetches and runs a pinned one. It also needs
# rustup, and zig and cargo-zigbuild for the Linux binaries.
#
# The macOS binaries are signed with a Developer ID and notarised by
# Apple, with the same signing files as wisp's and twtxter's releases.
# $SIGNING_DIR (~/.config/wisp-signing) holds notary.env, which sets
# MACOS_SIGN_P12 (the Developer ID .p12), MACOS_NOTARY_KEY (an App Store
# Connect API key's .p8), MACOS_NOTARY_KEY_ID and MACOS_NOTARY_ISSUER_ID;
# the .p12's password is in the login keychain, as the generic password
# wisp-developer-id-p12.
set -euo pipefail

cd "$(dirname "$0")/.."

GORELEASER=${GORELEASER:-go run github.com/goreleaser/goreleaser/v2@v2.20.2}
SIGNING=${SIGNING_DIR:-$HOME/.config/wisp-signing}

fail() {
	echo "release: $*" >&2
	exit 1
}

# toolchain puts rustup's cargo first: another one on the PATH, such as
# Homebrew's, can only build for this Mac.
toolchain() {
	for t in rustup zig cargo-zigbuild "${GORELEASER%% *}"; do
		command -v "$t" >/dev/null || fail "$t isn't installed"
	done
	local cargo
	cargo=$(rustup which cargo) || fail "rustup has no toolchain; try: rustup default stable"
	export PATH="${cargo%/*}:$PATH"
	# rustup's rust-objcopy, which strips the macOS binaries, doesn't find
	# its libLLVM by itself.
	export DYLD_FALLBACK_LIBRARY_PATH="${cargo%/bin/*}/lib:/usr/local/lib:/usr/lib"
	# goreleaser looks for what cargo built in target/.
	unset CARGO_TARGET_DIR CARGO_BUILD_TARGET_DIR
	# Keep this Mac's home directory out of the binaries' panic messages.
	export RUSTFLAGS="--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo"
	# The commit, which About shows beside the version.
	TUIMAIL_COMMIT=$(git describe --always --dirty --exclude='*')
	export TUIMAIL_COMMIT
}

# signing exports what .goreleaser.yml's notarize reads, having checked
# that the .p12 opens with the keychain's password.
signing() {
	if [ -n "${UNSIGNED:-}" ]; then
		unset MACOS_SIGN_P12
		echo "Not signing or notarising the macOS binaries (UNSIGNED is set)"
		return
	fi
	[ -f "$SIGNING/notary.env" ] ||
		fail "no $SIGNING/notary.env to sign the macOS binaries with (UNSIGNED=1 releases without)"
	set -a
	# shellcheck source=/dev/null
	. "$SIGNING/notary.env"
	set +a
	for v in MACOS_SIGN_P12 MACOS_NOTARY_KEY MACOS_NOTARY_KEY_ID MACOS_NOTARY_ISSUER_ID; do
		[ -n "${!v:-}" ] || fail "$SIGNING/notary.env doesn't set $v"
	done
	[ -f "$MACOS_SIGN_P12" ] || fail "no $MACOS_SIGN_P12"
	[ -f "$MACOS_NOTARY_KEY" ] || fail "no $MACOS_NOTARY_KEY"
	MACOS_SIGN_PASSWORD=$(security find-generic-password -a "$USER" -s wisp-developer-id-p12 -w) ||
		fail "no wisp-developer-id-p12 password in the login keychain"
	export MACOS_SIGN_PASSWORD
	local certs cert
	certs=$(openssl pkcs12 -in "$MACOS_SIGN_P12" -passin env:MACOS_SIGN_PASSWORD -nokeys 2>/dev/null) ||
		fail "$MACOS_SIGN_P12 doesn't open with the keychain's password"
	# quill, which signs for goreleaser, writes a designated requirement
	# nothing satisfies (certificate root[…] for the intermediate's mark)
	# unless the .p12's chain runs up to Apple Root CA.
	grep -q '^subject=.*CN *= *Apple Root CA$' <<<"$certs" ||
		fail "$MACOS_SIGN_P12 has no Apple Root CA; build it with the whole chain"
	cert=$(openssl pkcs12 -in "$MACOS_SIGN_P12" -passin env:MACOS_SIGN_PASSWORD -nokeys -clcerts 2>/dev/null)
	openssl x509 -noout -checkend $((30 * 86400)) <<<"$cert" >/dev/null ||
		echo "release: the Developer ID certificate runs out within 30 days ($(openssl x509 -noout -enddate <<<"$cert")); renew it" >&2
	echo "Signing and notarising the macOS binaries as $(openssl x509 -noout -subject -nameopt multiline <<<"$cert" | sed -n 's/^ *commonName *= //p')"
}

case ${1:-} in
--snapshot)
	toolchain
	signing
	# Word splitting is wanted: GORELEASER may be "go run …@version".
	$GORELEASER release --snapshot --clean
	exit
	;;
"") ;;
*) fail "unknown argument $1; the version comes from Cargo.toml" ;;
esac

version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)
tag=v$version
[[ $tag =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail "a version looks like 1.2.3, not \"$version\" (Cargo.toml)"
[ -n "${GITEA_TOKEN:-}" ] || fail "GITEA_TOKEN isn't set"
[ "$(git branch --show-current)" = main ] || fail "releases are cut from main"
[ -z "$(git status --porcelain)" ] || fail "the working tree has changes"
remote=$(git ls-remote origin refs/heads/main | cut -f1)
[ "$(git rev-parse HEAD)" = "$remote" ] || fail "main isn't what origin has; push or pull first"
if git rev-parse -q --verify "refs/tags/$tag" >/dev/null ||
	[ -n "$(git ls-remote origin "refs/tags/$tag")" ]; then
	fail "$tag exists already; set the next version in Cargo.toml and commit it"
fi
[ -z "${NOTES:-}" ] || [ -f "$NOTES" ] || fail "no notes file $NOTES"
if [ -z "${NOTES:-}" ] && [ -f "docs/releases/$tag.md" ]; then
	NOTES="docs/releases/$tag.md"
fi
echo "Notes: ${NOTES:-the commits since the last tag}"

toolchain
signing

echo "Testing $(git rev-parse --short HEAD) before tagging it $tag ..."
cargo test --locked

echo "Releasing $tag ..."
git tag -a -m "Release $tag" "$tag"
git push origin "refs/tags/$tag"
$GORELEASER release --clean ${NOTES:+--release-notes "$NOTES"}
echo "Released: https://git.mills.io/fastidious/tuimail/releases/tag/$tag"
