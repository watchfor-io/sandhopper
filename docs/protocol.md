# sandhopper protocol, version 1

What the agent sends, what it gets back, and how it proves who it is. The server and the agent are both tested against this page.

## Keys

| | Looks like | Lives | Can do |
|---|---|---|---|
| **Key** | `wfsk_<id>_<secret>` | Your backend. Made in WatchFor, one per sandbox monitor, shown once | Sign tokens. Also accepted as it is, for a quick start |
| **Token** | `wfs1.<id>.<claims>.<signature>` | Inside one sandbox | Report about that one sandbox until it expires. Nothing else |

`<id>` is 12 characters `[a-z0-9]`, `<secret>` 43 characters base64url (32 random bytes).

A token is made without asking WatchFor, in any language:

```
claims    = base64url(json)                          no padding
signature = base64url(HMAC-SHA256(SHA-256(key), "wfs1." + id + "." + claims))
```

`key` is the whole string `wfsk_…`; `SHA-256(key)` are the 32 raw bytes. Claims:

| Claim | Meaning | |
|---|---|---|
| `e` | expires, unix seconds | required, at most 31 days ahead |
| `s` | the sandbox this token is for, `[A-Za-z0-9._:-]{1,64}` | optional; without it the token may report about any sandbox of the monitor |
| `t` | template name, up to 64 characters | optional |

Neither a key nor a token can read anything, reach another monitor or change a setting. Someone who steals a token can send false numbers for one sandbox until it expires.

Test vector: key `wfsk_abcdefghijkl_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA`, claims `{"s":"run-1","e":1800000000,"t":"python"}` exactly as written here. The expected token is in `tests/vectors.json`.

## Request

`POST /v1/sandbox`, HTTPS only, `Authorization: Bearer <key or token>`, `Content-Type: application/json`, at most 64 KB. No compression.

```json
{
  "v": 1,
  "agent": "0.1.0",
  "id": "run-1",
  "boot": "9f2c61d07ab34e18",
  "seq": 3,
  "why": "tick",
  "from": "",
  "now": 1766588000123,
  "started": 1766587000,
  "every": 15,
  "info": {
    "name": "", "provider": "e2b", "ref": "ilwe0o9dcj307tl6pgv99", "template": "python", "region": "",
    "arch": "amd64", "os": "Debian GNU/Linux 12", "kernel": "6.1.190", "cpus": 2, "mem": 496017408,
    "tags": {"team": "agents"}
  },
  "samples": [{"t": 1766588000, "cpu": 41.2, "mem_used": 61440000, "mem_total": 496017408}],
  "events": [{"t": 1766587990, "k": "oom_kill", "n": 1, "who": "python3"}],
  "run": {"name": "pytest", "code": 1, "ms": 34567},
  "reach": {"t": 1766587999, "list": [
    {"a": "github.com", "ms": 23},
    {"a": "db.internal:5432", "at": "connect", "no": "silent", "since": 1766587994}
  ]}
}
```

- **id**: which sandbox. The token's `s`; else `WATCHFOR_ID`; else the provider's own id; else 16 random hex characters. `[A-Za-z0-9._:-]{1,64}`, and one `/` followed by 1 to 16 such characters for a copy (below). With a token that has `s`, any other id is refused.
- **boot**: 16 random hex characters, new when the agent starts and after every restore. **seq** counts requests of one boot from 1; a repeated request keeps its number, so the server can drop doubles.
- **why**: `start`, `tick`, `event`, `restore`, `end`. `end` means a clean stop: no alert follows.
- **from**: after a restore, the id before it. A copy of a running sandbox reports as `<id>/<first 8 of boot>` when nothing gives it an id of its own.
- **now**: the sandbox's clock in milliseconds when the request is sent. The server shifts all times by the difference to its own clock, so a clock that stood still in a snapshot does no harm.
- **started**: when the sandbox, or this boot of it, began.
- **every**: seconds between this agent's reports as they really are, after the server's `every` and the agent's own setting, 1 to 300. The server waits by it before it calls the sandbox silent.
- **info** goes with `start` and `restore`, and again with every 20th request. All strings are cut to 64 characters, at most 16 tags.
- **run**: only from `sandhopper run -- command`, once, when the command has ended. `code`, or `signal` when it was killed.

- **reach**: what the sandbox saw of the addresses in `WATCHFOR_REACH`, at most 10, with the first report after each look. `t` is when it looked. An address is a host in small letters, with its port unless that is 443. `ms` until the connection stood, or `at` (`lookup`, `connect`, `tls`), `no` (`no_address`, `refused`, `silent`, `cut`, `no_way`, `certificate`, `proxy`, `other`) and `since` when. A new boot forgets what was seen before.

### Samples

One object per moment, `t` in unix seconds, every other field optional. **What cannot be known is left out, never sent as 0.**

| Field | Meaning | Unit |
|---|---|---|
| `cpu` | CPU used, of what the sandbox may use | % |
| `cores` | CPUs it may use | number, 0.25 is fine |
| `thr` | how much of the time the CPU limit held it back: `nr_throttled / nr_periods` | % |
| `steal` | taken by other machines on the same host | % |
| `load` | 1 minute load | number |
| `mem_used`, `mem_total` | memory against the real limit; page cache that can be dropped is not used memory | bytes |
| `swap_used` | | bytes |
| `psi_cpu`, `psi_mem`, `psi_io` | share of the last 10 s in which something waited for it | % |
| `iowait` | CPU time idle while waiting for the disk | % |
| `disk_used`, `disk_total` | the fullest writable disk; `disk_at` is its mount point | bytes |
| `inodes` | used inodes on the same disk | % |
| `dr`, `dw` | disk read and written | bytes/s |
| `rx`, `tx` | network in and out, without loopback | bytes/s |
| `retr` | TCP segments sent again, of all sent | % |
| `dns_ms`, `tcp_ms`, `tls_ms`, `push_ms` | the agent's own last connection and request, each part on its own | ms |
| `procs`, `zombies` | processes, and dead ones nobody collected | number |
| `fds` | open files of all the system allows | % |
| `top_cpu`, `top_mem` | the busiest and the largest process: `{"n": "python3", "v": 87.5}`; names only, never arguments | % of one CPU, bytes |

### Events

| `k` | When |
|---|---|
| `oom_kill` | the kernel killed something for memory; `n` how many, `who` if it can be known |
| `mem_high` | memory in use reached 90 % of the real limit, or at least 50 % and will be full within 3 seconds at this pace: sent at once, because some providers take the whole sandbox away when it is full. Once, until it was below 80 % again; never where the limit is unknown |
| `disk_full` | less than 1 % or 50 MB free on a writable disk (once until it has 5 % free again) |
| `restore` | the sandbox was paused, moved or copied; `n` = seconds it was away |
| `clock` | the clock jumped without a restore; `n` = seconds |
| `test` | result of `sandhopper test`; the numbers are in `v` |

## Answers

| Status | Body | What the agent does |
|---|---|---|
| 202 | `{"ok":true,"every":15,"page":"https://…"}` | forgets what it sent; reports every `every` seconds or slower, 5 to 300. `page` is optional: where people can see this sandbox. Only `sandhopper check` shows it, and only a plain `https://` address of at most 200 characters |
| 400, 413, 422 | | throws that request away; sending it again cannot help |
| 401 | header `X-WatchFor-Reason`: `token_unknown`, `token_expired`, `wrong_sandbox` | reads the token again (file, environment); tries every 60 s, then every 5 min |
| 403 | `limit_reached`, with `Retry-After: 30` | waits that long, 5 s to 5 min, and up to a tenth more; without the header 5 min |
| 403 | `plan_forbidden`, `paused` | tries again after 5 min |
| 429, 503 | `Retry-After` | waits that long, 5 min at most |
| anything else, or no answer | | keeps the samples, tries again after 1, 2, 4 … 60 s, ±20 % |

The answer never carries a command. There is nothing in the agent that would run one.
