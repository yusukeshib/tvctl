#!/bin/sh
# Installs tvctl from main, signs it with a stable code signature, restarts the
# local server, and copies the signed binary to other Macs.
#
# Why: `cargo install` gives an ad-hoc signature, which macOS identifies by the
# binary's hash, so every new build asks again for keychain access (the
# WireGuard keys and Chrome's cookie key). Signed with a certificate and the
# fixed identifier `tvctl`, every build is the same app to the keychain, and
# "Always Allow" is asked once.
#
# Usage: scripts/install-signed.sh [ssh-host ...]
#   TVCTL_SIGN_IDENTITY  certificate SHA-1 or name (default: the first
#                        "Developer ID Application" identity)
#   TVCTL_SOURCE         cargo install source args (default: --git <repo> --branch main tvctl)
#
# The other hosts need the same CPU architecture and a macOS no older than the
# one building. Their servers are not restarted: `tvctl server up` needs the
# keychain, which an SSH session cannot use, so restart them on their screens.
set -eu

identity=${TVCTL_SIGN_IDENTITY:-$(security find-identity -v -p codesigning |
	awk -F'"' '/Developer ID Application/ { split($1, a, " "); print a[2]; exit }')}
[ -n "$identity" ] || {
	echo "no code signing identity; set TVCTL_SIGN_IDENTITY" >&2
	exit 1
}

# shellcheck disable=SC2086 # word splitting is intended
cargo install --locked ${TVCTL_SOURCE:---git https://github.com/yusukeshib/tvctl.git --branch main tvctl}
bin=$(command -v tvctl)
codesign --force --sign "$identity" --identifier tvctl "$bin"
codesign -dr - "$bin" 2>&1 | tail -n 1

tvctl server down >/dev/null 2>&1 || true
tvctl server up >/dev/null
echo "local server restarted; allow keychain access if macOS asks (Always Allow)"

for host in "$@"; do
	dest=$(ssh "$host" 'echo "${CARGO_HOME:-$HOME/.cargo}/bin"')
	scp -q "$bin" "$host:$dest/tvctl.new"
	ssh "$host" "mv '$dest/tvctl.new' '$dest/tvctl' && codesign -v '$dest/tvctl' && '$dest/tvctl' --version"
	echo "$host: installed; restart its server on its screen: tvctl server down; tvctl server up"
done
