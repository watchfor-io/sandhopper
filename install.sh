#!/bin/sh
# Installs sandhopper, the sandbox agent of WatchFor.
#
#   curl -fsSL https://watchfor.io/sandhopper/install.sh | sh
#
# As root, or with a sudo that asks for no password, it goes to /usr/local/bin, otherwise to ~/.local/bin.
# WATCHFOR_VERSION chooses another version than the newest, for example 0.1.2, and WATCHFOR_SHA256 the sum its file must have.
# SANDHOPPER_BASE names another place to load from. Nothing else on the system is changed, and nothing is started.
#
# The sums of the newest files are written below, so a file that was changed on the server, in a cache or on the way is
# not installed. To be sure of this script too, keep a file and its sum in your own image: docs/verify.md.

set -eu

# scripts/build.sh writes these three.
newest=unknown
sum_amd64=unknown
sum_arm64=unknown

fail() {
	echo "sandhopper: $1" >&2
	exit 1
}

has() {
	command -v "$1" >/dev/null 2>&1
}

# load URL FILE: an address with https is not allowed to lead to one without.
load() {
	case $1 in
	https://*) only==https ;;
	*) only==http,https ;;
	esac
	if has curl && curl -fsSL --proto "$only" --retry 2 --connect-timeout 15 -o "$2" "$1" </dev/null; then
		return 0
	fi
	has wget || return 1
	# wget cannot be told that, but it can show where it went.
	wget -S -T 30 -O "$2" "$1" </dev/null 2>"$work/answers" || return 1
	[ "$only" = =http,https ] || ! grep -qi '^ *location: *http:' "$work/answers"
}

sum_of() {
	if has sha256sum; then
		sha256sum "$1"
	elif has shasum; then
		shasum -a 256 "$1"
	elif has openssl; then
		openssl dgst -sha256 -r "$1"
	fi
}

# The sum of file $2 in the list $1, whose lines are "sum  name".
listed_sum() {
	while read -r sum name; do
		if [ "${name#\*}" = "$2" ]; then
			echo "$sum"
			return
		fi
	done <"$1"
}

# put FOLDER [sudo -n]: copies the program there under another name first, so that a running one is not disturbed.
put() {
	folder=$1
	shift
	"$@" mkdir -p "$folder" </dev/null 2>/dev/null &&
		"$@" cp "$work/$file" "$folder/.sandhopper.$$" </dev/null 2>/dev/null &&
		"$@" chmod 755 "$folder/.sandhopper.$$" </dev/null 2>/dev/null &&
		"$@" mv -f "$folder/.sandhopper.$$" "$folder/sandhopper" </dev/null 2>/dev/null && return 0
	"$@" rm -f "$folder/.sandhopper.$$" </dev/null 2>/dev/null || true
	return 1
}

main() {
	base=${SANDHOPPER_BASE:-https://watchfor.io/sandhopper}
	base=${base%/}
	version=${WATCHFOR_VERSION:-$newest}
	version=${version#v}
	case $version in
	unknown) fail "this file has no version yet: scripts/build.sh makes the one to use. Or set WATCHFOR_VERSION." ;;
	*[!0-9A-Za-z.-]* | *..* | [!0-9]*) fail "WATCHFOR_VERSION has to look like 0.1.2." ;;
	esac
	# Each version has a folder of its own, so the file and its sum always belong together.
	from=$base/$version

	[ "$(uname -s)" = Linux ] || fail "it runs on Linux only."
	case $(uname -m) in
	x86_64 | amd64) file=sandhopper-linux-amd64 want=$sum_amd64 ;;
	aarch64 | arm64) file=sandhopper-linux-arm64 want=$sum_arm64 ;;
	*) fail "there is no version for $(uname -m), only for x86-64 and arm64." ;;
	esac
	has curl || has wget || fail "curl or wget is needed to load it."

	umask 022
	work=$(mktemp -d 2>/dev/null) || {
		work=${TMPDIR:-/tmp}/sandhopper-install.$$
		mkdir -m 700 "$work" || fail "there is no folder for temporary files."
	}
	trap 'rm -rf "$work"' EXIT
	trap 'exit 1' HUP INT TERM

	load "$from/$file" "$work/$file" || fail "cannot load $from/$file"
	if [ -n "${WATCHFOR_SHA256:-}" ]; then
		want=$WATCHFOR_SHA256
	elif [ "$version" != "$newest" ]; then
		# This script knows only the sums of the newest version. Those of another one come from where the file does.
		load "$from/SHA256SUMS" "$work/SHA256SUMS" || fail "cannot load $from/SHA256SUMS"
		want=$(listed_sum "$work/SHA256SUMS" "$file")
	fi
	have=$(sum_of "$work/$file")
	have=${have%% *}
	[ -n "$have" ] || fail "sha256sum, shasum or openssl is needed to check the file."
	[ "$want" = "$have" ] || fail "this is not the file that was released: its SHA-256 is $have, not ${want:-in the list}. Nothing was installed."

	system=/usr/local/bin
	home=${HOME:-}
	home=${home%/}
	place=
	if [ "$(id -u)" = 0 ]; then
		put $system env && place=$system
	elif has sudo && sudo -n true </dev/null >/dev/null 2>&1; then
		put $system sudo -n && place=$system
	fi
	if [ -z "$place" ]; then
		[ -n "$home" ] || fail "there is no folder to install to: HOME is not set."
		put "$home/.local/bin" env || fail "cannot write to $home/.local/bin"
		place=$home/.local/bin
	elif [ -n "$home" ] && [ -O "$home" ] && mkdir -p "$home/.local/bin" 2>/dev/null; then
		# So that one path works everywhere. Only in a home that belongs to whoever runs this.
		ln -sf $system/sandhopper "$home/.local/bin/sandhopper" 2>/dev/null || true
	fi

	installed=$("$place/sandhopper" version </dev/null) || fail "it was installed to $place/sandhopper, but does not start here."
	echo "$installed is installed: $place/sandhopper"
}

# The last line, so that half a download does nothing.
main
