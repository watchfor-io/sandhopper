# sandhopper at each provider

**Tried** means: run in a real sandbox there, on 2026-12-24, with version 0.1.2 or 0.1.3. **From their documentation** means exactly that: read, not run.

| Provider | Tried | Id and region found | Memory and CPU limits | When memory runs out |
|---|---|---|---|---|
| [E2B](#e2b) | yes | yes, region no | yes | the kill is reported, by name |
| [Daytona](#daytona) | yes, container sandboxes; no reports out on tiers 1 and 2 | yes | yes | the kill is seen, by name |
| [Modal](#modal) | yes | yes | **no**, state them | the whole sandbox is gone at once. Its [last words](#last-words) say that memory was high, if you stated the limit |
| [Vercel Sandbox](#vercel-sandbox) | yes | no, comes from the token | yes | the kill is reported, by name |
| [Docker, Podman](#docker-and-podman) | yes, with Podman | container number | yes | the kill is reported, by name |
| [Kubernetes](#kubernetes) | one pod, with version 0.1.1; the rest from their documentation | pod name | yes | by default the whole container is killed at once: [last words](#last-words) |
| [Cloudflare](#cloudflare) | from their documentation | yes | should be right, it is a virtual machine | should work |
| [Fly.io](#flyio) | from their documentation | Machines yes, Sprites not known | should be right | should work |

## The same everywhere

**The key stays in your backend, a token goes into the sandbox.** A token is made offline, without a call to WatchFor:

```ts
import { createHash, createHmac } from "node:crypto";

function sandboxToken(sandboxId: string, days = 7) {
  const key = process.env.WATCHFOR_KEY!;
  const claims = { s: sandboxId, e: Math.floor(Date.now() / 1000) + days * 86400 };
  const body = `wfs1.${key.slice(5, 17)}.${Buffer.from(JSON.stringify(claims)).toString("base64url")}`;
  const secret = createHash("sha256").update(key).digest();
  return `${body}.${createHmac("sha256", secret).update(body).digest("base64url")}`;
}
```

```python
import base64, hashlib, hmac, json, os, time

def sandbox_token(sandbox_id: str, days: int = 7) -> str:
    key = os.environ["WATCHFOR_KEY"]
    b64 = lambda b: base64.urlsafe_b64encode(b).rstrip(b"=").decode()
    claims = {"s": sandbox_id, "e": int(time.time()) + days * 86400}
    body = f"wfs1.{key[5:17]}.{b64(json.dumps(claims).encode())}"
    secret = hashlib.sha256(key.encode()).digest()
    return f"{body}.{b64(hmac.new(secret, body.encode(), hashlib.sha256).digest())}"
```

**Start it with `sandhopper start`, which returns at once.** Several providers count a running command as activity. An agent that is itself a long command keeps such a sandbox awake, and you pay for it. `start` leaves a background process behind and its command is over.

**For one command, use `sandhopper run -- command`.** Then the report also says how the command ended.

<a id="last-words"></a>**Last words.** When memory in use reaches 90 % of the limit, or would be full within 3 seconds at its present pace, a report goes out at once. Some providers take the whole sandbox away when its memory is full, the agent included. Then this report is the last one and says why it went silent. It needs a known limit, and can come too late if the memory fills up within 3 seconds.

**In containers, make it the entrypoint.** Only the first process of a container is told that it is being stopped; all others are killed with it. As `sandhopper run -- command` the agent is that process and says goodbye. Started next to your program it cannot, and a stop at a moment when memory is nearly full looks like running out of it.

**Not sure whether it works?** Run `sandhopper check` in the sandbox. It says what is missing and what to do.

## E2B

Tried: start, `run`, `check`, `test`, pause and resume, a copy from a snapshot, running out of memory suddenly and slowly.

```ts
import { Sandbox } from "e2b";

const sandbox = await Sandbox.create();
await sandbox.commands.run(
  "curl -fsSL https://watchfor.io/sandhopper/install.sh | sh && sandhopper start",
  { envs: { WATCHFOR_TOKEN: sandboxToken(sandbox.sandboxId) } },
);
```

- **In a template:** install it in the image and start it after `create()`. A start command of the template runs while the template is built and does not see the variables of `Sandbox.create()`. If you start it there anyway, write the token to `/run/watchfor/token` in each sandbox: the agent waits for the file and picks it up within 2 seconds.
- **Pause and resume:** reported as a restore of the same sandbox, about 0.1 s after waking. A copy from a snapshot gets its own id and names the original. A token for the original does not fit a copy, so give each copy its own in that file.
- **Memory:** programs started through E2B's API share a group with a limit below the size of the sandbox (414 of 473 MB in the base template). The agent measures against that limit, because that is where programs are killed.

## Daytona

Tried with container sandboxes: limits, throttling and a memory kill are seen correctly. **On tiers 1 and 2 no report gets out:** a sandbox there reaches only a fixed list of hosts, and WatchFor is not on it. `sandhopper check` says so. Tier 3 and up have full internet; neither that nor the snippet below was tried to the end.

```ts
import { Daytona } from "@daytonaio/sdk";

const sandbox = await new Daytona().create();
await sandbox.process.executeCommand(
  "curl -fsSL https://watchfor.io/sandhopper/install.sh | sh && ~/.local/bin/sandhopper start",
  undefined,
  { WATCHFOR_TOKEN: sandboxToken(sandbox.id) },
);
```

- From their documentation: a stop ends all processes, so start the agent again after a start, or make it the entrypoint of your image. A long command restarts the countdown to the automatic stop, a background process does not.

## Modal

Tried: start, `run`, `check`, running out of memory slowly. Modal hides the limits: the sandbox shows many processors and all the memory of the machine. State what you asked for, or percentages are missing:

```python
import modal

app = modal.App.lookup("my-app", create_if_missing=True)
image = (
    modal.Image.debian_slim()
    .apt_install("curl")
    .run_commands("curl -fsSL https://watchfor.io/sandhopper/install.sh | sh")
)
sandbox = modal.Sandbox.create(app=app, image=image, cpu=1, memory=1024)
sandbox.exec("sandhopper", "start", env={
    "WATCHFOR_TOKEN": sandbox_token(sandbox.object_id),
    "WATCHFOR_CPUS": "1",
    "WATCHFOR_MEMORY_MB": "1024",
})
```

- By default Modal runs gVisor, which has no counters for memory kills, pressure and disk traffic. These are left out, not sent as 0.
- **Memory:** when it reaches the limit (`memory=(512, 512)` in our try), Modal ends the whole sandbox. At 9 MB more every second, the last words arrived about 3 seconds before that. Without `WATCHFOR_MEMORY_MB` there are none.
- From their documentation: a running `exec` counts as activity. `start` returns, so it does not.

## Vercel Sandbox

Tried: start, `run`, `check`, running out of memory.

```ts
import { Sandbox } from "@vercel/sandbox";

const sandbox = await Sandbox.create({ runtime: "node24" });
await sandbox.runCommand({
  cmd: "sh",
  args: ["-c", "curl -fsSL https://watchfor.io/sandhopper/install.sh | sh && ~/.local/bin/sandhopper start"],
  env: { WATCHFOR_TOKEN: sandboxToken(sandbox.name) },
});
```

- There is no id inside the sandbox, so make the token for one sandbox, as here, or set `WATCHFOR_ID`.
- From their documentation: `ENTRYPOINT` and `CMD` of an image are not run, and processes end with the session. Start the agent again after a resume.

## Docker and Podman

Tried with Podman: as the first process and beside others, signals, orphans, read-only, without rights, with 64 to 512 MB, pause, no network, killed for memory.

```dockerfile
RUN curl -fsSL https://watchfor.io/sandhopper/install.sh | sh
ENTRYPOINT ["sandhopper", "run", "--"]
CMD ["python3", "agent.py"]
```

```sh
NAME="agent-$(date +%s)"
docker run --name "$NAME" -e WATCHFOR_TOKEN="$(sandhopper token --sandbox "$NAME" --ttl 7d)" my-image
```

- As the first process of a container `sandhopper run` does what an init does: it passes signals on, collects orphans and gives back the exit code.
- Without a name in the token the sandbox reports under the number that `docker ps` shows.
- With `--network host` this number is found, too. Containers without any are told apart by when they started.

## Kubernetes

A pod like this one was run once, with version 0.1.1, and reported. Everything about memory here is from their documentation.

```yaml
containers:
  - name: agent
    image: my-image            # with sandhopper in it, see Docker
    command: ["sandhopper", "run", "--", "python3", "agent.py"]
    env:
      - name: WATCHFOR_TOKEN
        valueFrom: { secretKeyRef: { name: watchfor, key: token } }
      - name: WATCHFOR_ID
        valueFrom: { fieldRef: { fieldPath: metadata.name } }
```

- **Memory kills:** on nodes with cgroup v2 Kubernetes tells the kernel to kill the whole container at once, the agent included. The sandbox then goes silent, and its [last words](#last-words) are what tells why. With [`singleProcessOOMKill: true`](https://kubernetes.io/docs/reference/config-api/kubelet-config.v1beta1/) in the kubelet's settings only the process is killed, and it is reported by name.
- The secret above can hold a token without a sandbox name. Every pod that has it can report about any sandbox of that monitor, so for code you do not trust, make one token per pod.
- A network policy has to allow HTTPS to `ingest.watchfor.io`.

## Cloudflare

From their documentation. Put the agent into the image and make it the entrypoint, as with Docker.

- The container needs internet access (`enableInternet`), which many examples switch off.
- Work in the container does not keep it alive, only requests to its Durable Object do. The agent changes nothing about that.
- The id is `CLOUDFLARE_DURABLE_OBJECT_ID`, which the agent reads. The disk is fresh at every start.

## Fly.io

From their documentation.

- **Machines:** as with Docker. Id and region come from `FLY_MACHINE_ID` and `FLY_REGION`. After a suspend the clock can be wrong for a second or two; the agent notices when it is set right.
- **Sprites:** make it a service with the command `sandhopper`. Services do not keep a Sprite awake, a running `exec` does.
