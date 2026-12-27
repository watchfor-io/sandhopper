# Building

```sh
scripts/build.sh          # both files, or: scripts/build.sh amd64
```

makes a folder for the version in `Cargo.toml`, and an `install.sh` that loads from it:

```
dist/install.sh
dist/0.2.1/SHA256SUMS
dist/0.2.1/sandhopper-linux-amd64
dist/0.2.1/sandhopper-linux-arm64
```

All of `dist/` goes to `https://watchfor.io/sandhopper/`, the folder first and `install.sh` last. Folders of older versions stay, so an install that has just begun ends well, and `WATCHFOR_VERSION=0.2.0` chooses one. `install.sh` gets the version and both sums written into it.

It needs Rust with the targets `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl`, and a C compiler for ring: zig, or clang for both targets. All crates are pinned in `Cargo.lock`.

## Same source, same bytes

rustc writes the source path of every possible panic into a program. The script cuts all these paths short, so the files do not depend on the folder and say nothing about the machine that built them. Afterwards it searches them for its home folder, user name and build folders, and throws a file away if it finds any.

Every release is built twice by GitHub, on two fresh machines and in different folders, and is published only if every byte is the same ([release.yml](../.github/workflows/release.yml)). The compilers are the ones in [tools/action.yml](../.github/actions/tools/action.yml): Rust 1.100.1 and zig 0.17.1 as the C compiler. To compare with your own build:

```sh
scripts/build.sh && curl -fsSL https://github.com/watchfor-io/sandhopper/releases/latest/download/SHA256SUMS | diff - dist/0.2.1/SHA256SUMS
```

Version 0.2.0 was built on a machine of ours, before there was a release workflow. A build from the public source on 2026-12-27 gave the same sums as the released files.

Not tried: clang instead of zig. Another compiler will give other bytes.
