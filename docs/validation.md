# Validation

> **Status: specified.** Agreed, not yet implemented.

[Parsing](configuration.md) checks an environment file's shape without
touching the filesystem. Validation is the second stage: it checks what the
file would do on this machine and resolves every host path to the file or
folder that will really be mounted. `envctl plan` shows its result, and
`envctl apply` runs it again (see [When it runs](#when-it-runs)).

Validation protects envctl's guarantees and catches accidents; it does not
overrule a deliberate choice. See [Mount validation](architecture.md#mount-validation)
for the summary this document specifies.

Like parsing, validation is fail-closed and reports **all** the problems it
finds in one pass, each with its location (`mounts[2].host`), the path as
written and as resolved, and what was refused and why. It also returns
**warnings**: things that are allowed but probably not what was meant.
Warnings never stop `apply`; `plan` shows them.

## What it returns

For each mount, the parsed mount plus what validation found:

- **bind** (`rw`, `ro`): the resolved host path, whether it is a folder
  or a file, and the credential locations it covers (empty unless
  `sensitive = true`);
- **volume**: whether its mount point has to be created in a host folder
  (see [Mount points](#mount-points));
- **hidden**, **redacted**: the host path it covers and the bind mount that
  brings that path in, and whether it is a folder or a file.

Validation reads the host; it never changes it. Anything that `apply` will
create is listed in the result so `plan` can show it.

## Host paths

Every `host` is resolved in this order. The first step that fails is the
error for that mount.

1. **Expand `~`** to the home folder from `HOME`. `HOME` must be set and
   absolute; otherwise every mount that uses `~` is refused.
2. **Resolve** the path: follow every symbolic link, remove `.` and `..`.
   The path must exist; envctl does not create host paths for bind mounts.
3. **Check the kind.** A folder or a regular file. Sockets, devices and
   pipes are refused: a socket is a door to whatever serves it.
4. **Check the text.** The resolved path must be valid UTF-8 and contain no
   `,` or control characters, because it is passed to the engine's mount
   option. The error names the character and suggests a symbolic link with
   a plain name.
5. **Check the tiers**, below, on the resolved path.

### Comparing paths

Paths are compared by **identity**, not by text: device and inode of the
path and of each of its parent folders. Two spellings of one folder (a
symbolic link, a different case on a case-insensitive disk, a macOS
firmlink) are the same folder. "A is inside B" means that B's identity is
found among A's parent folders. "A contains B" means the reverse.

Each protected location below is checked under its own name and, when it
is a symbolic link, at its target. For example, a `~/.ssh` that links into
a dotfiles repository protects that folder in the repository too.

Hard links are not detected. A credential file hard-linked into a mounted
folder is exposed.

## Tiers

A bind mount is checked against each tier. The first tier that applies
decides.

### Refused

Always refused, with or without `sensitive`. Mounting these would let the
agent change its own limits, or envctl could no longer say what the
boundary is. A mount is refused if its resolved path is, is inside, or
contains any of:

- **envctl's own files:** its configuration, state (keys, known hosts,
  logs, approvals), and its control socket, wherever this envctl keeps
  them, including overrides by `XDG_*` variables.
- **The environment file, writable.** An `rw` mount that contains the file
  being validated is refused: the agent could rewrite its own limits and
  wait for the next `apply`. A read-only mount of it is allowed.
- **Container engines:** the socket of the configured engine, as the
  engine reports it, and at least `~/.docker`, `~/.colima`, `~/.lima`,
  `~/.orbstack`, `~/.rd`, `~/.local/share/containers`,
  `~/.config/containers`, `~/Library/Containers/com.docker.docker`, and
  `$XDG_RUNTIME_DIR/podman`. They hold sockets that start containers, and
  virtual machine keys.
- **System paths.** A mount that is or contains `/` is refused. So is one
  inside any of these:
  - on Linux: `/bin`, `/boot`, `/dev`, `/etc`, `/lib`, `/lib32`, `/lib64`,
    `/libx32`, `/proc`, `/root`, `/run`, `/sbin`, `/sys`, `/usr`, `/var`;
  - on macOS: `/System`, `/Library`, `/private`, `/bin`, `/sbin`, `/usr`,
    `/dev`, `/cores`. `/etc`, `/var` and `/tmp` link into `/private`.

  Two exceptions:
  - the home folder and everything inside it are never system paths, even
    when the home folder lives under one (Fedora Silverblue's
    `/var/home`);
  - removable media under `/run/media` are allowed.

The home folder itself contains envctl's state, so `host = "~"` is
refused here, and the error says to mount the folders that are needed.

### Opt-in: credentials

A mount that is, is inside, or contains a credential location is refused
unless it has `sensitive = true`. The error names the credential location
and shows the line to add. With `sensitive = true` the mount is allowed,
and the result lists every credential location it covers, so `plan` can
show them prominently.

Credential locations are at least:

- **Folders:** `~/.ssh`, `~/.gnupg`, `~/.aws`, `~/.azure`,
  `~/.config/gcloud`, `~/.kube`, `~/.password-store`, `~/.terraform.d`,
  `~/.config/gh`, `~/.config/op`, `~/.claude`, `~/Library/Keychains`,
  `~/.local/share/keyrings`.
- **Browser profiles:** they hold signed-in cookies.
- **Files:** `~/.netrc`, `~/.git-credentials`, `~/.npmrc`, `~/.pypirc`,
  `~/.cargo/credentials`, `~/.cargo/credentials.toml`,
  `~/.gem/credentials`, `~/.terraformrc`, `~/.vault-token`,
  `~/.claude.json`, `~/.docker/config.json`.

The list catches accidents; it is not a guarantee that nothing else on
the machine is secret. The code keeps it in one place, and `plan --explain`
prints it.

A mount with `sensitive = true` that covers no credential location gets a
warning, so the flag doesn't outlive its reason.

### Allowed

Everything else.

## Container paths

### Where mounts may go

Every `at` must be inside one of the places the workspace gives to mounts:

- `/work`, and anything inside it;
- inside `/home/agent`, but not `/home/agent` itself;
- `/mnt`, `/srv`, `/data`, and anything inside them;
- inside `/opt`, except `/opt/envctl` and anything inside it.

Anything else is refused, and the error lists these places. The rest of the
workspace belongs to the image and to envctl:
- the system folders;
- `/etc/claude-code`, the managed settings and instructions;
- `/home/claude`, the desktop helper's user;
- `/tmp`, used by the CLI and the helper;
- `/opt/envctl`.

A mount over any of these could change the boundary from inside.

### Nesting

Mounts may sit inside other mounts. The mount that encloses another is the
one with the longest `at` that contains it.

| Inner mount | Inside a bind mount | Inside a volume | Inside hidden or redacted | Inside no mount |
|---|---|---|---|---|
| bind, volume | allowed | allowed | refused | allowed |
| hidden | allowed | refused: it hides nothing on the host | refused | refused: nothing to hide |
| redacted | allowed | refused | refused | refused |

### Hidden and redacted

`hidden` and `redacted` cover a path that a bind mount brings in. Validation
finds that path on the host: the enclosing bind mount's resolved path, plus
the rest of `at`. Then:

- **It must exist.** Nothing to hide is a mistake, not a choice; the error
  says to create it or remove the mount. Validation does not create it.
- **It must not be a symbolic link.** The runtime would follow the link,
  and what the agent sees there would depend on where it points. The error
  says to hide the link's target, or to replace the link.
- **`redacted` must be a regular file**, a dotenv file. `hidden` may be a
  folder or a file, and the note takes the same kind.
- **It must not be reachable through another mount.** If any other bind
  mount's resolved path overlaps the covered path (contains it, or lies
  inside it), some of the content is visible there, uncovered. This is
  refused, naming both mounts. The exception is
  another `hidden` or `redacted` mount that covers the same path at that
  location too.

### Mount points

A bind mount or volume inside a bind mount needs its mount point to exist
in the enclosing host folder, of the same kind (a folder for a folder or a
volume, a file for a file).

- **Missing:** `apply` creates it as an empty folder or file in the host
  folder, and `plan` lists each one it will create. Creating one host-side
  is the only change validation lets `apply` make outside envctl's own
  files.
- **There but of the other kind:** refused.
- **Under a symbolic link:** refused, for the same reason as hidden paths.

### Overlapping host paths

Two bind mounts whose resolved paths overlap are allowed. When the same
host content is reachable read-write through one and read-only through the
other, a warning says the read-only mount doesn't protect it.

### Single files

An `rw` mount of a single file gets a warning. Many tools save a file by
writing a new one and renaming it over the old. Inside the container the
mount then still shows the old file, and on the host the change can be
lost. Mounting the folder avoids this.

## When it runs

- **`plan`** runs validation and shows everything above, with each resolved
  path.
- **`apply`** runs it again and refuses if any resolved path differs from
  the one `plan` showed. "What was approved is what gets mounted."

**The agent can change paths between sessions.** When a host path that
validation checks lies inside an `rw` mount, the agent can rename it,
delete it, or turn it into a symbolic link. Validation sees that, because
it resolves every time. But between the check and the engine's mount there
is a window. So when a mount's host path, or a covered path, lies inside an
`rw` mount of the same environment, `apply` validates after the workspace
has stopped and before it starts again.

## Not validation

- **Git history.** The architecture says `plan` warns when a hidden or
  redacted path is in the mounted repository's history. That check needs
  git, and envctl never runs git on the host in a mounted repository: git
  obeys the repository's config and hooks, which the agent can write. It
  will run in a disposable container instead, and is specified with `plan`.
- **Whether the engine can reach a path,** for example a folder outside
  the Podman machine's shared folders on macOS. The engine layer checks
  this, because it depends on the engine.
- **Toolchains.** These are checked against the catalogue in phase 3.
- **Egress rules.** These are checked in full while parsing; see
  [Network](configuration.md#network).

## Implementation notes

- Validation reads the host through an interface (resolve, metadata, read a
  dotenv file), so its tests run against a fake filesystem and never touch
  the real one.
- The locations it protects are inputs, not constants in the checks:
  - the home folder;
  - envctl's own folders;
  - the environment file's path;
  - the engine socket;
  - the platform.
  Tests can then cover Linux and macOS rules on either machine.
