#!/bin/sh
# Build tuimail, sign it (macOS) and put it in ~/.local/bin.
#
# Why sign: cargo's binaries are signed ad hoc, so the macOS keychain knows
# them only by a hash of their contents. Every rebuild looks like a new
# program, and "Always Allow" has to be clicked again. Signed with a
# certificate, every build is the same program to the keychain.
#
#   TUIMAIL_SIGN_IDENTITY   the certificate to use, by name or hash
#                           (default: the first "Apple Development" one)
#   TUIMAIL_BIN_DIR         where to install (default: ~/.local/bin)
set -eu

cd "$(dirname "$0")/.."
bin_dir=${TUIMAIL_BIN_DIR:-"$HOME/.local/bin"}

# About shows the commit, with "-dirty" when there are changes on top of it.
TUIMAIL_COMMIT=$(git describe --always --dirty --exclude='*' 2>/dev/null || true)
export TUIMAIL_COMMIT

cargo build --release --locked
built=${CARGO_TARGET_DIR:-target}/release/tuimail

mkdir -p "$bin_dir"
# Work on a copy next to the old one, then swap it in: a tuimail that's
# running keeps its own file, and a failure leaves the old one in place.
new=$(mktemp "$bin_dir/.tuimail.XXXXXX")
trap 'rm -f "$new"' EXIT
trap 'exit 1' HUP INT TERM
cp "$built" "$new"
chmod 755 "$new"

if [ "$(uname -s)" = Darwin ]; then
    identity=${TUIMAIL_SIGN_IDENTITY:-$(security find-identity -v -p codesigning |
        awk '/"Apple Development: / { print $2; exit }')}
    if [ -n "$identity" ]; then
        sign() {
            codesign --force --options runtime --identifier tuimail --sign "$identity" "$@" "$new"
        }
        sign
        # Releases are signed with another certificate of the same team. Ask
        # the keychain to go by the team, and it takes them for this program.
        team=$(codesign -dv "$new" 2>&1 | sed -n 's/^TeamIdentifier=//p')
        if [ -n "$team" ] && [ "$team" != "not set" ]; then
            sign -r "=designated => identifier tuimail and anchor apple generic and certificate leaf[subject.OU] = \"$team\""
        fi
        codesign --verify --strict "$new"
    else
        echo "No signing certificate found: the keychain will ask again after each build." >&2
    fi
fi

mv -f "$new" "$bin_dir/tuimail"
echo "Installed $bin_dir/tuimail"
