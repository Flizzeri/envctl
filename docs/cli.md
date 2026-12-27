# The envctl command line

> **Status: implemented.** First run against real containers on rootless
> Podman on macOS, on 2026-12-18: `plan`, `apply`, `status`, `down` and `up`,
> an SSH login, and a command through the runner and the proxy.

This document specifies the `envctl` commands of phase 1: `validate`,
`plan`, `apply`, `up`, `down` and `status`, and where envctl keeps its
files. In phase 1 the CLI does the work itself. When the daemon arrives,
the commands keep their meaning and become clients of its control socket.

What `apply` asks the container engine to do (resource names, volumes,
the exact engine commands) is the engine layer's job; see
[The engine layer](engine.md). This document says what each command must achieve and what it
refuses.

## Where envctl keeps its files

| Folder | Default | Holds |
|---|---|---|
| Configuration | `$XDG_CONFIG_HOME/envctl`, else `~/.config/envctl` | `environments/<name>.toml`, one file per environment |
| State | `$XDG_STATE_HOME/envctl`, else `~/.local/state/envctl` | Per environment: SSH keys and known hosts, the saved plan, what was applied, the proxy's allow-list file, a lock, logs. Also `ssh_config`, the SSH host entries. |
| Control socket | `$XDG_RUNTIME_DIR/envctl/control.sock`, else `control.sock` in the state folder | Reserved for the daemon. Nothing listens in phase 1. |

The same layout is used on Linux and macOS.

**Environment variables.** An `XDG_*` variable is used only if it is an
absolute path; otherwise it is ignored, as the XDG specification says.
`HOME` must be set and absolute, or every command that needs it refuses.

**Permissions.** envctl creates its folders with mode `0700` and its files
with `0600`. Before reading anything, it checks the configuration and state
folders and refuses to go on if either is:
- owned by another user;
- writable by group or others.

Someone who can write there can rewrite an environment's limits.

The same check applies to the `environments` folder. An environment file
found by name is refused when it is:
- owned by another user;
- writable by group or others;
- a symbolic link;
- not a regular file.

A file given by path to `validate` is only read, so it is not held to this.

**Environment files.** These live in the configuration folder, named after
the environment: `myproject.toml` holds `name = "myproject"`. A file whose
`name` differs from its file name is refused.

Validation already refuses a mount that contains the configuration or state
folder, so the agent can never write here.

**SSH.** envctl writes its host entries, one `Host envctl-<name>` per
environment, to `ssh_config` in the state folder. It never edits
`~/.ssh/config`. You add this line to your own configuration once, before
any `Host` or `Match` line (after one, OpenSSH applies it only within that
block):

```
Include ~/.local/state/envctl/ssh_config
```

`plan` reminds you of it when the line is missing from `~/.ssh/config`.
That check only reads the file.

## Common behaviour

- **Names.** Commands take an environment's name, which is resolved to the
  file in the configuration folder. `validate` also accepts a path to a
  `.toml` file, for checking a file while it is edited elsewhere.
- **Platforms.** Linux and macOS. On any other platform every command
  refuses.
- **Exit codes:**
  - `0`: success, warnings included;
  - `1`: refused or failed, with the reason on stderr;
  - `2`: a usage error.
- **`--json`.** `validate`, `plan` and `status` take `--json`: one JSON
  document on stdout with a `schema` version field, for the desktop mod.
  Without it, output is plain text for a person.
- **Errors** follow the configuration errors' style: where (`mounts[2].host`,
  with line and column when the file has them), what was refused, and why.

## `envctl validate <name | file>`

Runs both stages, [parsing](configuration.md) and
[validation](validation.md), and reports every error and warning. It
changes nothing and starts nothing.

Validation's inputs come from this machine:
- the home folder, from `HOME`;
- the platform;
- envctl's configuration and state folders and control socket, as above;
- the environment file's resolved path;
- `XDG_RUNTIME_DIR`;
- the engine's socket, asked of the engine with a short time limit.

If the engine doesn't answer, the socket is left out and validation warns
that it couldn't be checked.

## `envctl plan <name>`

Shows what `apply` would do, and saves it.

1. **Validate.** On any error, print the errors and stop. Nothing is saved.
2. **Work out the desired environment:**
   - the networks;
   - the proxy, with its allow-list;
   - the workspace, with its image, mounts and resolved host paths;
   - the volumes;
   - the mount points to create;
   - the SSH entry.
3. **Compare it with what was last applied,** and sort every difference by
   what it costs, as in [Changes and their cost](architecture.md#changes-and-their-cost):
   - **live**, with no interruption: the allow-list;
   - **restart**, where the workspace is recreated: mounts, and any
     mount point still missing on the host. Mount points are work to do,
     not state: they are never compared with the record, and the change
     goes away once `apply` has created them;
   - **rebuild**: the image. Images are compared by name, so one rebuilt
     under the same tag, as in development, is not seen. To pick it up,
     remove the workspace container by hand, then `plan` and `apply`.
4. **Print the plan.** It shows:
   - the changes, grouped by cost;
   - for each bind mount, the path as written and as resolved, and its
     access;
   - **credential locations** covered by `sensitive` mounts, at the top,
     each named;
   - host folders and files `apply` will create as mount points;
   - `rw` folders whose mode `apply` will change on the host, to add
     group write (`group_write` in `--json`). A folder that gains group
     write by other means before `apply` is not a difference; one that
     loses it is;
   - plain-HTTP rules, each with the note that downloads through it have
     no integrity protection;
   - every warning;
   - whether the `Include` line is missing.
5. **Save the plan** in the environment's state folder. The plan saved is
   the desired environment, resolved paths included, and the environment
   file's text, not the printed plan. `apply` refuses if the file's text
   changed since.

With nothing to change, `plan` says so and saves nothing. If an earlier
plan was saved, it is removed, and `plan` says so.

## `envctl apply <name>`

Makes the environment match the saved plan, after checking that it still
can.

1. **Take the environment's lock,** once its environment file is found, so a
   mistyped name leaves nothing behind. If another `apply` holds it,
   refuse.
2. **Re-check before acting:**
   - There must be a saved plan. If not, refuse and say to run `plan`.
   - Recompute the plan as `plan` does. If it differs from the saved one
     in any way, a resolved path included, refuse: show what changed and
     say to run `plan` again. What was approved is what gets applied.
   - Mount points that the saved plan listed and that now exist are not a
     difference: an earlier failed `apply` may have made them.
   - Both images must exist, and `podman` must be found in `PATH`.
   - Every resource the run will use, and every other environment's
     record (for the SSH entries), is checked now: a resource with an
     envctl name but not its labels refuses before anything is stopped.
   - If the saved plan matches what is applied, there is nothing to do:
     `apply` says so and removes the plan.
3. **Confirm.** On a terminal, show the summary and ask; only `y` goes on.
   Without a terminal, `--yes` is required. `--yes` never skips step 2.
4. **When a change needs a restart,** stop the workspace first. If any
   checked host path lies inside an `rw` mount of this environment, run
   validation again now, with the workspace stopped, and compare as in
   step 2. See [When it runs](validation.md#when-it-runs).
5. **Create** the mount points the plan lists, and nothing else on the
   host outside envctl's own folders.
6. **Apply** through the engine layer:
   - networks, volumes and containers;
   - the proxy's allow-list file, reloaded with `SIGHUP` for a live change;
   - the SSH keys on first apply;
   - the SSH entry.
7. **Record** what was applied, then delete the saved plan, so a second
   `apply` needs a new `plan`.

If a step fails, `apply` stops and says what was done and what was not. The
record keeps what was really applied, so the next `plan` shows the rest.

## `envctl up <name>` and `envctl down <name>`

- **`up`** starts an applied environment: the proxy first, then the
  workspace, then the runner, skipping whatever already runs. The runner
  counts as running only if it answers on its socket. It refuses
  an environment that was never applied, or whose container is missing.
  It re-validates first:
  - a mount added or removed, or a resolved path that moved since
    `apply`, refuses: run `plan`;
  - any other edit since `apply`, such as the allow-list, is a warning,
    and so is an `rw` folder that lost its group write. `up` starts what
    was applied, never the newer file.

  The hidden notes, the redacted copies and the workspace's own files
  (sshd's settings, the managed instructions) are rewritten just before the
  workspace starts.
- **`down`** stops the workspace, then the proxy. Volumes, keys and the
  record of what was applied stay. It works on an applied environment
  whose file has been deleted.

**The applied record** keeps the environment file's text as well as what
was applied. A container that was removed by hand shows in `plan` as a
restart change, so `plan` and `apply` recreate it. An edit that changes
only the file's text, such as a comment, is a live change that `apply`
records without touching the workspace.

A held lock refuses every command but `status`, saying another envctl
command is working on that environment.

Removing an environment's containers, networks, volumes and state is a
separate command that asks for confirmation. It is not part of phase 1.

## `envctl status [name]`

For one environment, or for all with no name:
- whether it is applied;
- whether it is running;
- whether a saved plan is waiting;
- whether the file has changed since the last apply (by content, not by
  date);
- the SSH host alias to connect to.

With no name, it lists every environment that has a file or a record. If
Podman doesn't answer, the containers' state shows as unknown and the rest
still shows. An environment whose record can't be read shows its error,
and `status` exits 1.

It changes nothing and takes no lock.

## Engines

Phase 1 supports rootless Podman. `engine = "docker"` passes `validate`;
`plan`, `apply` and `up` refuse it, saying Docker comes in phase 5.

## Not in phase 1

- the daemon and its control socket;
- request approvals, and live toolchain changes (phase 3);
- the git-history warning for hidden paths, which runs in a disposable
  container (see [Not validation](validation.md#not-validation));
- `instructions` and `redact` as separate commands;
- removing an environment.
