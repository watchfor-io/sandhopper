#!/bin/sh
# run.sh: tries install.sh in containers. Needs podman, python3, openssl and dist/ from scripts/build.sh.
# Images: ALPINE (busybox and wget) and DEBIAN (curl and sudo); any with these tools will do.
set -u
cd "$(dirname "$0")/../.."
dist=${DIST:-dist}
work=$(mktemp -d); port=${PORT:-18480}; failed=0; passed=0
newest=$(sed -n 's/^newest=//p' "$dist/install.sh")
mkdir "$work/good" "$work/damaged" "$work/unlisted" "$work/empty"
for f in good damaged unlisted; do cp -r "$dist/$newest" "$work/$f/"; done
cp "$dist/install.sh" "$work/good/"
cp install.sh "$work/good/source.sh"
cp -r "$dist/$newest" "$work/good/0.0.1-old"
printf x >>"$work/damaged/$newest/sandhopper-linux-amd64"; printf x >>"$work/damaged/$newest/sandhopper-linux-arm64"
: >"$work/unlisted/$newest/SHA256SUMS"
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 2 -subj /CN=localhost -addext subjectAltName=DNS:localhost \
	-keyout "$work/key.pem" -out "$work/cert.pem" 2>/dev/null
chmod 755 "$work"; chmod 644 "$work/cert.pem"
python3 tests/install/server.py "$port" "$work" & server=$!
trap 'kill $server; rm -rf "$work"' EXIT
sleep 1
url=http://127.0.0.1:$port
secure=https://localhost:$((port + 1))

# try NAME IMAGE EXPECTED SCRIPT: the output of the script has to contain EXPECTED.
try() {
	out=$(podman run --rm --name "sandhopper-install-$$" --network host --entrypoint sh -e "B=$url" -e "T=$secure" -v "$work/cert.pem:/etc/ssl/cert.pem:ro" -e CURL_CA_BUNDLE=/etc/ssl/cert.pem "$2" -c "$4" 2>&1)
	case $out in
	*"$3"*) passed=$((passed + 1)); echo "ok    $1" ;;
	*) failed=$((failed + 1)); echo "WRONG $1"; echo "$out" | sed 's/^/      /' ;;
	esac
}
users='useradd -m plain; useradd -m boss; echo "boss ALL=(ALL) NOPASSWD: ALL" >/etc/sudoers.d/boss; useradd -m asked; echo "asked ALL=(ALL) ALL" >/etc/sudoers.d/asked;'
get='curl -fsSL $B/good/install.sh | SANDHOPPER_BASE=$B/good'

try "Alpine, root, wget and busybox" "$ALPINE" "is installed: /usr/local/bin/sandhopper" 'wget -qO- $B/good/install.sh | SANDHOPPER_BASE=$B/good sh'
try "Alpine, link in the home folder works" "$ALPINE" "sandhopper 0" 'wget -qO- $B/good/install.sh | SANDHOPPER_BASE=$B/good sh >/dev/null && ~/.local/bin/sandhopper version'
try "Alpine, a user" "$ALPINE" "is installed: /tmp/u/.local/bin/sandhopper" 'mkdir -m 777 /tmp/u; su -s /bin/sh nobody -c "wget -qO- $B/good/install.sh | HOME=/tmp/u SANDHOPPER_BASE=$B/good sh"'
for shell in dash bash; do
	try "Debian, root, $shell" "$DEBIAN" "is installed: /usr/local/bin/sandhopper" "$get $shell"
done
try "Debian, sandhopper in the same line" "$DEBIAN" "sandhopper token" "$get sh && sandhopper help"
try "Debian, a user without sudo" "$DEBIAN" "is installed: /home/plain/.local/bin/sandhopper" "$users su plain -c '$get sh'"
try "Debian, a user whose sudo asks" "$DEBIAN" "is installed: /home/asked/.local/bin/sandhopper" "$users su asked -c '$get sh'"
try "Debian, a user with sudo" "$DEBIAN" "is installed: /usr/local/bin/sandhopper" "$users su boss -c '$get sh'"
try "Debian, a user with sudo has the link" "$DEBIAN" "/usr/local/bin/sandhopper boss" "$users su boss -c '$get sh' >/dev/null; echo \$(readlink /home/boss/.local/bin/sandhopper) \$(stat -c %U /home/boss/.local/bin)"
try "Debian, root with somebody else's HOME leaves it alone" "$DEBIAN" "untouched" "$users export HOME=/home/plain; $get sh; test -e /home/plain/.local || echo untouched"
try "no HOME at all" "$DEBIAN" "is installed: /usr/local/bin/sandhopper" "unset HOME; $get sh"
try "while the old one is running" "$DEBIAN" "second: sandhopper 0" "$get sh >/dev/null; sandhopper start >/dev/null; $get sh >/dev/null && echo second: \$(sandhopper version)"
try "exactly one line of output" "$DEBIAN" "lines: 1" "echo lines: \$($get sh 2>&1 | wc -l)"
try "nothing left behind" "$DEBIAN" "left: 0" "$get sh >/dev/null; echo left: \$(ls -A /tmp /usr/local/bin | grep -c 'tmp\.\|\.sandhopper')"
try "a token in the environment is not shown" "$DEBIAN" "shown: 0" "export WATCHFOR_TOKEN=wfs1.secret; echo shown: \$($get sh 2>&1 | grep -c secret)"
try "a damaged file" "$DEBIAN" "is damaged" 'curl -fsSL $B/good/install.sh | SANDHOPPER_BASE=$B/damaged sh'
try "a damaged file is not installed" "$DEBIAN" "absent" 'curl -fsSL $B/good/install.sh | SANDHOPPER_BASE=$B/damaged sh; command -v sandhopper || echo absent'
try "a file without a sum" "$DEBIAN" "is damaged" 'curl -fsSL $B/good/install.sh | SANDHOPPER_BASE=$B/unlisted sh'
try "nothing there" "$DEBIAN" "cannot load" 'curl -fsSL $B/good/install.sh | SANDHOPPER_BASE=$B/empty sh'
try "another version" "$DEBIAN" "/good/0.0.1-old/" 'export WATCHFOR_VERSION=v0.0.1-old; curl -fsSL $B/good/install.sh | SANDHOPPER_BASE=$B/good sh -x 2>&1'
try "a version that does not exist" "$DEBIAN" "cannot load $url/good/9.9.9/" 'curl -fsSL $B/good/install.sh | WATCHFOR_VERSION=9.9.9 SANDHOPPER_BASE=$B/good sh'
try "a version that is none" "$DEBIAN" "has to look like" 'curl -fsSL $B/good/install.sh | WATCHFOR_VERSION="../x" SANDHOPPER_BASE=$B/good sh'
try "the file from the source" "$DEBIAN" "has no version yet" 'curl -fsSL $B/good/source.sh | SANDHOPPER_BASE=$B/good sh'
for image in "$ALPINE" "$DEBIAN"; do
	tool=curl; [ "$image" = "$ALPINE" ] && tool=wget
	try "TLS, $tool" "$image" "is installed: /usr/local/bin/sandhopper" '(wget -qO- $B/good/install.sh || curl -fsSL $B/good/install.sh) 2>/dev/null >/i; SANDHOPPER_BASE=$T/good sh /i'
	try "TLS, led to another place with TLS, $tool" "$image" "is installed: /usr/local/bin/sandhopper" '(wget -qO- $B/good/install.sh || curl -fsSL $B/good/install.sh) 2>/dev/null >/i; SANDHOPPER_BASE=$T/near sh /i'
	try "TLS, led to a place without, $tool" "$image" "cannot load $secure/away/" '(wget -qO- $B/good/install.sh || curl -fsSL $B/good/install.sh) 2>/dev/null >/i; SANDHOPPER_BASE=$T/away sh /i'
done
try "half a download does nothing" "$DEBIAN" "absent" 'curl -fsSL $B/good/install.sh | head -c 3000 | SANDHOPPER_BASE=$B/good sh; command -v sandhopper || echo absent'
try "neither curl nor wget" "$DEBIAN" "curl or wget is needed" 'curl -fsSL $B/good/install.sh >/i; rm $(command -v curl); sh /i'
echo "$passed passed, $failed failed"
[ $failed = 0 ]
