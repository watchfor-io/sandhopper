# Changelog

## 0.2.1 (2026-12-27)

The agent does the same as 0.2.0. What is new is how it gets to you, and how you can check it.

- **The installer knows the sums of the files it installs.** Before, it read them from the same server as the file, which finds a damaged download but not one that somebody changed together with its sum. `WATCHFOR_SHA256` names the sum when you choose another version.
- **Releases are built in public.** GitHub builds the files from the tag, a second machine builds them again and compares every byte, and a person approves before anything is published.
- **Every file has a record of where it comes from**, in GitHub's public log: `gh attestation verify sandhopper-linux-amd64 --repo watchfor-io/sandhopper`.
- **The build gives the same bytes on a machine that has never built it.** Until now that was so only if the crates were already there.
- [How to check a file, and how to keep one in your own image](docs/verify.md).

## 0.2.0 (2026-12-26)

- `WATCHFOR_REACH`: name up to 10 addresses, and the sandbox looks at them from inside. It tells you which ones it can't reach and what is in the way: the name, the port, the certificate, the proxy, or a connection that is cut.
