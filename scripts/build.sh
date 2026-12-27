#!/bin/sh
# build.sh [amd64|arm64 …]: static binaries and SHA256SUMS in dist/<version>/, and dist/install.sh that loads them.
# DIST names another folder than dist/.
# Needs cargo with the musl targets and a C compiler for ring: zig, or clang for both targets.
#
# The same source and the same compilers give the same bytes, in whatever folder they are built. For that, and
# because these files are public, no path of this machine may get into them: rustc writes the places of possible
# panics into a program, so all paths are cut short here, and the result is searched for leftovers.
set -eu
cd "$(dirname "$0")/.."
source=$PWD
cargo_home=${CARGO_HOME:-$HOME/.cargo}
target_dir=${CARGO_TARGET_DIR:-$source/target}
sysroot=$(rustc --print sysroot)
commit=$(rustc -vV | sed -n 's/^commit-hash: //p')

# First of all, because the folders of the crates are named in the flags below: on a machine that has none of them yet,
# their paths would stay as they are, and the bytes would be others than everywhere else.
cargo fetch --locked --quiet

unit=$(printf '\037') # separates flags, so that paths may have spaces
flags=
remap() { flags="${flags:+$flags$unit}--remap-path-prefix=$1=$2"; }
# The last one that fits counts, so the most general comes first.
remap "$HOME" /build
remap "$sysroot" /rust
remap "$sysroot/lib/rustlib/src/rust" "/rustc/$commit"
remap "$cargo_home" /cargo
for folder in "$cargo_home"/registry/src/*; do
	remap "$folder" crates
done
remap "$target_dir" /target
remap "$source" sandhopper
export CARGO_ENCODED_RUSTFLAGS="$flags"

# leftovers FILE: what in it tells about the machine that built it.
leftovers() {
	me=$(id -un)
	# "root" is also a word in names of certificate authorities; its home folder is searched for below.
	[ "$me" = root ] && me=/root/
	grep -aoiE "(/home/|/root/|/tmp/[a-z0-9._-]+/|innospike)[ -~]{0,80}" "$1" || true
	for text in "$me" "$HOME/" "$source" "$cargo_home" "$target_dir" "$sysroot"; do
		grep -aoF -- "$text" "$1" || true
	done
}

version=$(sed -n '/^\[package\]/,/^\[/s/^version = "\(.*\)"$/\1/p' Cargo.toml)
[ -n "$version" ] || { echo "build.sh: there is no version in Cargo.toml" >&2; exit 1; }
dist=${DIST:-$source/dist}
files=$dist/$version
mkdir -p "$files"
for arch in ${*:-amd64 arm64}; do
	case $arch in
	amd64) target=x86_64-unknown-linux-musl ;;
	arm64) target=aarch64-unknown-linux-musl ;;
	*) echo "build.sh knows amd64 and arm64" >&2; exit 2 ;;
	esac
	name=$(echo $target | tr - _)
	if command -v zig >/dev/null; then
		export "CC_$name=$source/scripts/zig-cc" "AR_$name=$source/scripts/zig-ar"
	else
		export "CC_$name=clang" "AR_$name=llvm-ar"
	fi
	# Rust brings its own linker and C library for these targets.
	export "CARGO_TARGET_$(echo "$name" | tr a-z A-Z)_LINKER=rust-lld"
	file=$files/sandhopper-linux-$arch
	rm -f "$file" "$files/SHA256SUMS" # nothing old may look like the result of a failed build
	cargo build --release --locked --target $target --jobs "${JOBS:-4}"
	cp "$target_dir/$target/release/sandhopper" "$file.new"
	found=$(leftovers "$file.new" | sort | uniq -c)
	if [ -n "$found" ]; then
		rm -f "$file.new"
		echo "build.sh: paths or names of this machine are in the $arch file, so it is thrown away:" >&2
		echo "$found" | head -20 >&2
		exit 1
	fi
	mv "$file.new" "$file"
done
(cd "$files" && sha256sum sandhopper-linux-* >SHA256SUMS)
# install.sh knows the version and the sums. One architecture alone leaves the other at "unknown", which no file has.
cp install.sh "$dist/install.sh.new"
fill() {
	sed -i "s/^$1=unknown\$/$1=$2/" "$dist/install.sh.new"
	grep -q "^$1=$2\$" "$dist/install.sh.new" || { echo "build.sh: install.sh has no line for $1" >&2; exit 1; }
}
fill newest "$version"
while read -r sum file; do
	fill "sum_${file##*-}" "$sum"
done <"$files/SHA256SUMS"
chmod 755 "$dist/install.sh.new"
mv "$dist/install.sh.new" "$dist/install.sh"
cat "$files/SHA256SUMS"
