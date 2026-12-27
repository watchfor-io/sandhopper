# Is this the real file?

What each step protects from, and what it can't.

## `curl … | sh`

```sh
curl -fsSL https://watchfor.io/sandhopper/install.sh | sh
```

- **Somebody answers DNS with another address.** Then the certificate for `watchfor.io` is missing there, `curl` stops, and nothing is installed. The installer accepts no address without TLS, also when it is led to one, unless you name such a place yourself with `SANDHOPPER_BASE`. `-k` or a certificate authority of a stranger in your image would switch this off.
- **A file is changed on the server, in a cache or on the way.** The installer has the SHA-256 of both files written in it and installs nothing else.
- **Somebody can change everything on watchfor.io, this script too, or gets a certificate for it.** The script can't protect you from that, no script can that comes from the same place. The next three ways do.

## Take the installer from GitHub

```sh
curl -fsSL https://github.com/watchfor-io/sandhopper/releases/download/v0.2.1/install.sh | sh
```

It is the same script, and it still loads the program from watchfor.io. But the sums in it come from GitHub, so whoever took over watchfor.io can't get another file installed. What you trust then is this repository: a release needs an approved pull request and a second approval, and from the release after 0.2.1 on GitHub lets nobody change its files or move its tag, us included.

A sandbox that may only reach listed addresses needs `github.com` and `release-assets.githubusercontent.com` for this, besides `watchfor.io`.

## Keep it in your own image

The sum stands in your repository, so nobody but you can change what is installed. This is what we recommend for production, and it saves the download at every start:

```dockerfile
ADD --chmod=755 --checksum=sha256:SUM https://watchfor.io/sandhopper/0.2.1/sandhopper-linux-amd64 /usr/local/bin/sandhopper
```

Where there is no `ADD --checksum`:

```sh
curl -fsSL -o sandhopper https://watchfor.io/sandhopper/0.2.1/sandhopper-linux-amd64
echo "SUM  sandhopper" | sha256sum -c && install -m 755 sandhopper /usr/local/bin/
```

`SUM` is the line of `sandhopper-linux-amd64` in `SHA256SUMS` of [the release on GitHub](https://github.com/watchfor-io/sandhopper/releases/latest). GitHub and watchfor.io are two places with different keys: whoever changes one of them does not have the other.

## Ask GitHub where a file comes from

From 0.2.1 on, every file has a signed record in a public log: built by this workflow, from this commit, at this time. With the [GitHub CLI](https://cli.github.com):

```sh
gh attestation verify sandhopper-linux-amd64 --repo watchfor-io/sandhopper
```

## Build it yourself

The same source gives the same bytes: [building.md](building.md). A second machine does that for every release, before it is published.

## After it is installed

It has no way to update itself, and there is no command in what it speaks with WatchFor. Whoever took over the server could not make a sandbox run anything: [design.md](design.md#security).

## How a release is made

1. A pull request changes the version. It needs an approval and green tests.
2. The tag starts the [release workflow](../.github/workflows/release.yml): build, build again, compare.
3. A person approves the release. Only then is it published. Tags of releases can't be moved or deleted, and from the release after 0.2.1 on its files can't be changed either ([immutable releases](https://docs.github.com/en/code-security/supply-chain-security/understanding-your-software-supply-chain/immutable-releases)).
