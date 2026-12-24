# Building

```sh
scripts/build.sh          # both files, or: scripts/build.sh amd64
```

makes a folder for the version in `Cargo.toml`, and an `install.sh` that loads from it:

```
dist/install.sh
dist/0.1.4/SHA256SUMS
dist/0.1.4/sandhopper-linux-amd64
dist/0.1.4/sandhopper-linux-arm64
```

All of `dist/` goes to `https://watchfor.io/sandhopper/`, the folder first and `install.sh` last. Folders of older versions stay, so an install that has just begun ends well, and `WATCHFOR_VERSION=0.1.4` chooses one.

It needs Rust with the targets `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl`, and a C compiler for ring: zig, or clang for both targets. All crates are pinned in `Cargo.lock`.

## Same source, same bytes

rustc writes the source path of every possible panic into a program. The script cuts all these paths short, so the files do not depend on the folder and say nothing about the machine that built them. Afterwards it searches them for its home folder, user name and build folders, and throws a file away if it finds any.

Tried with version 0.1.3 (commit aaabd77) on 2026-12-24, on one machine, with Rust 1.100.1 and zig 0.17.1 as the C compiler: a build from a fresh clone in another folder, with its own cargo home and target folder, gave the same sums as the release.

```
940b278f2e59c045cf3afea261d36bbc0f3540cbfa0b34bcd7770b4c59af4288  sandhopper-linux-amd64
68d4e804249c803d8b6916088fee9cb0fa2bbd818522e87f3cbe43899c96dcfb  sandhopper-linux-arm64
```

Not tried: another machine, or clang instead of zig. Another compiler will give other bytes.
