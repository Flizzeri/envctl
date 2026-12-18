# The engine layer

> **Status: implemented.** First run against real containers on rootless
> Podman on macOS, on 2026-12-18: `plan`, `apply`, `status`, `down` and `up`,
> an SSH login, and a command through the runner and the proxy.

The engine layer turns a plan ([The envctl command line](cli.md)) into
containers, networks and volumes, and starts, stops and inspects them. In
phase 1 it drives rootless Podman through the `podman` command. It never
talks to an engine socket itself and never mounts one.

What runs inside the workspace (its users, the runner, sshd's settings,
managed settings) belongs to the workspace image. This document gives only
what the engine layer passes to `podman`. The settings come from the
phase 0 spike ([spike/up.sh](../spike/up.sh)), which proved them.

## How it calls Podman

- **Every command line is built by a pure function** and tested by its
  exact arguments. A runner then executes it, with a time limit; tests use
  a fake runner. Unit tests never start Podman.
- **The default connection only.** envctl never passes `--connection` or
  `--url`, never runs `podman machine` commands that change anything, and
  never uses a rootful connection.
- **Before anything else,** `plan`, `apply` and `up` run `podman info` and
  refuse unless:
  - Podman answers;
  - it reports itself rootless;
  - its version is 5.0 or later.

  Each refusal says which condition failed.
- **When a command fails,** the error names the step, the command line and
  Podman's stderr, and `apply` stops (see [apply](cli.md#envctl-apply-name)).

## On macOS: the Podman machine

Containers on macOS run in Podman's virtual machine. Two things come from
`podman machine inspect` for the default connection's machine. It is read
only, never changed.

- **The engine socket** is the host-side API socket
  (`ConnectionInfo.PodmanSocket.Path`). Validation gets it as an input, so
  it can refuse a mount of it instead of warning that it couldn't check.
- **The machine's shared folders.** `podman machine inspect` doesn't list
  them, so envctl reads `Mounts[].Source` from the machine's own
  configuration file, `<ConfigDir.Path>/<Name>.json`, both values taken
  from the inspect output. It reads only that field, and refuses if the
  file can't be read or has no `Mounts` list. A bind mount whose
  resolved path is not inside a shared folder can't reach the container.
  `plan` refuses it and names the folders that are shared. This is the
  [reachability check](validation.md#not-validation) that validation leaves
  to the engine.

  envctl's state folder must be shared too, because the proxy's
  allow-list, the hidden notes and the redacted copies are mounted from
  it. Sharing a folder means recreating the machine with
  `podman machine init --volume`; envctl tells the user and never does it.
- **Ownership in shared folders means nothing.** The machine's
  shared-folder filesystem reports every file as owned by whichever user
  looks at it, with that user's primary group. In the same folder,
  `agent` sees uid 1000 and `claude` sees uid 1001, and mode bits apply as
  though each were the owner. This was seen on the first real run. It
  means that on macOS:
  - group write on `rw` folders and the [file hook](workspace.md#handing-files-back-to-agent)
    change nothing;
  - `claude` can read what only the owner may read, which `agent` can
    already read anyway;
  - nothing envctl keeps from `agent` sits in a shared folder. The SSH
    keys are Podman secrets, `claude`'s home and its `.claude` volume are
    on the machine's own disk, and project `.claude` folders are mounted
    read-only.

  On Linux, ownership works as specified.

## Names and labels

Everything envctl creates for an environment `<name>` is named from it, and
carries the labels `envctl.env=<name>` and `envctl.managed=1`.

| Resource | Name |
|---|---|
| Internal network (`--internal`, no route out) | `envctl-<name>-int` |
| Egress network | `envctl-<name>-out` |
| Proxy container | `envctl-<name>-proxy` |
| Workspace container | `envctl-<name>-ws` |
| Volume for a `volume` mount | `envctl-<name>-vol-<n>` |
| `claude`'s Claude Code folder (`/home/claude/.claude`), where the desktop's helper keeps its install and sign-in | `envctl-<name>-claude` |
| SSH host key and authorized key, Podman secrets | `envctl-<name>-hostkey`, `envctl-<name>-authkey` |

**Volume numbers.** The applied record keeps which number belongs to which
`at`. A new `at` gets the next unused number, so reordering mounts never
swaps data between volumes. A volume whose `at` is gone stays. `plan` says
it is no longer used and is kept, and only the removal command deletes it.

**Labels guard every change.** If a resource with one of these names exists
without the environment's labels, envctl refuses to touch it and says so.
That stops envctl from taking over something it didn't make.

## The proxy

```
podman run -d --name envctl-<name>-proxy
  --network envctl-<name>-int:alias=envctl-proxy --network envctl-<name>-out
  --read-only --cap-drop all --security-opt no-new-privileges
  --user 65532:65532 --pids-limit 256
  --mount type=bind,src=<state>/<name>/egress,dst=/etc/envctl,ro
  --label envctl.env=<name> --label envctl.managed=1
  localhost/envctl-egress-proxy:dev
  --listen 0.0.0.0:3128 --policy /etc/envctl/policy.toml
```

**The allow-list file.** `<state>/<name>/egress/policy.toml` is written
atomically: a new file, then a rename. The proxy mounts the folder, not the
file. A file mount would keep showing the old file after the rename.

**Reload.** A **live** change writes the new file and then runs
`podman kill --signal HUP envctl-<name>-proxy`. The proxy keeps the old
list if the new one is invalid, so `apply` reads the proxy's log after the
signal. It counts the reload events logged before the signal, then waits
up to 5 s for a new one. Only new events count, because an old `reload` in
the same second must not hide a `reload_failed`. Any new `reload_failed`,
or no new event in time, fails `apply`. A running proxy is reloaded the
same way on every restart, in case an earlier failed `apply` left it with
an older list.

## The workspace

```
podman run -d --name envctl-<name>-ws --hostname envctl-<name> --init
  --network envctl-<name>-int
  --userns keep-id:uid=1000,gid=1000
  --cap-drop all --cap-add SETUID --cap-add SETGID --cap-add SYS_CHROOT --cap-add CHOWN
  --security-opt no-new-privileges --security-opt proc-opts=hidepid=2
  --env HTTPS_PROXY=http://envctl-proxy:3128 (and HTTP_PROXY, lower-case forms, NO_PROXY=localhost,127.0.0.1)
  <mounts, below>
  --secret envctl-<name>-hostkey,target=/etc/ssh/envctl-host-keys/ssh_host_ed25519_key,uid=0,gid=0,mode=0400
  --secret envctl-<name>-authkey,target=/etc/ssh/authorized_keys/claude,uid=0,gid=0,mode=0444
  --mount type=volume,src=envctl-<name>-claude,dst=/home/claude/.claude
  --label envctl.env=<name> --label envctl.managed=1
  localhost/envctl-workspace:dev sleep infinity
```

- **The capabilities** are the four `sshd -i` needs to switch to `claude`,
  and no more.
- **`hidepid=2`** keeps `agent` from seeing `claude`'s processes.
- **The keys are Podman secrets, not bind mounts.** With `keep-id`, a
  bind-mounted file would show as owned by `agent`, who could then read
  the host key.

**Mounts** are passed in order of `at` depth, parents before children:

| Mount | Passed as |
|---|---|
| `rw`, `ro` | `type=bind,src=<resolved path>,dst=<at>`, plus `ro` for `ro` |
| `volume` | `type=volume,src=envctl-<name>-vol-<n>,dst=<at>` |
| `hidden` | A read-only bind of a note envctl writes in `<state>/<name>/notes/`. It is a folder holding `NOTE.md`, or a file, matching the kind validation found. |
| `redacted` | A read-only bind of the redacted copy envctl writes in `<state>/<name>/redacted/`, made from the host file just before the container is created. Redaction is specified separately. |

**Project settings.** Every `rw` bind mount of a folder also gets a
read-only mount at `<at>/.claude`. That is the folder's own `.claude` if it
has one, or an empty folder from the state folder if it doesn't, so the
agent can't create one. A `.claude` that is a symbolic link or a file is
refused: the agent can write in that folder, and a link would mount any of
the user's folders as project settings. The CLI runs as `claude` and loads project
settings from there. A mount in the environment file at that same path
is refused by `plan`. See [The desktop session](architecture.md#the-desktop-session).

**Files for the inside of the workspace.** sshd's settings, the managed
instructions and the list of writable mounts are written to
`<state>/<name>/workspace/` and mounted read-only, as
[The workspace](workspace.md#files-envctl-writes-per-environment) says.

**Preparing mounts.** At the workspace's first start, each volume's root is
handed to `agent`, and `apply` gives each `rw` folder mount group write on
the host, as [The workspace](workspace.md#getting-the-mounts-ready) says.

**Starting the runner.** After the container starts, the engine layer
asks whether a runner is listening, with `podman exec -u root
envctl-<name>-ws /usr/local/sbin/envctl-runner --probe`. Only exit 0
means yes. Otherwise it starts the runner with `podman exec -d -u root
envctl-<name>-ws /usr/local/sbin/envctl-runner`, and probes until it gets
exit 0 before `up` reports success. It never checks just for the socket
file, which a stopped container keeps (see
[The runner](workspace.md#the-program)).

## SSH

On first `apply`:
1. Generate a client key and a host key with `ssh-keygen -t ed25519`, in
   `<state>/<name>/`, mode `0600`.
2. Write `known_hosts` there, pinning the host key under the alias
   `envctl-<name>`.
3. Turn both keys into the Podman secrets above. The secrets are
   recreated whenever the workspace is.

Keys that exist are kept. Only one half of a key pair refuses, since
envctl can't tell which half is right.

The entry in `<state>/ssh_config`:

```
Host envctl-<name>
  User claude
  ProxyCommand podman exec -i -u root envctl-<name>-ws /usr/local/sbin/envctl-sshd
  IdentityFile <state>/<name>/id_ed25519
  IdentitiesOnly yes
  UserKnownHostsFile <state>/<name>/known_hosts
  HostKeyAlias envctl-<name>
  StrictHostKeyChecking yes
  ForwardAgent no
  ForwardX11 no
  KexAlgorithms <from the environment's kex setting>
```

The kex setting is part of the applied record. The workspace's sshd
enforces it too, so changing it is a restart change: the workspace is
recreated with the new `sshd` settings, and this entry is rewritten.

**`podman` is written as its full path**, resolved when the entry is
written. The desktop app may run `ssh` with a different `PATH`.

The whole file is rewritten atomically on every `apply`, from every
applied environment. Nothing else is written to it.

## Lifecycle

- **`apply`**, for each kind of change:
  - **create the environment:** in this order:
    1. networks;
    2. volumes;
    3. secrets;
    4. the proxy;
    5. the workspace;
    6. the runner.
  - **restart:** stop and remove the workspace, then create it again.
    Volumes are kept.
  - **rebuild:** the same, with the new image.
  - **live:** the allow-list reload above, or rewriting the SSH entry.
- **`up`** starts the proxy, then the workspace, then the runner.
- **`down`** runs `podman stop -t 10` on the workspace, then on the proxy.
- **`status`** reads `podman ps -a --filter label=envctl.env=<name>`, as
  JSON, and reports each container's state; with no name, one
  `podman ps -a --filter label=envctl.managed=1` covers every environment.

## Not in phase 1

- Docker, which comes in phase 5 with the same names and labels;
- removing an environment;
- envctl's own Podman machine, also phase 5;
- building images. `apply` expects `localhost/envctl-egress-proxy:dev` and
  `localhost/envctl-workspace:dev` to exist, and refuses, naming the
  `just` recipe, when one doesn't.
