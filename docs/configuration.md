# Environment file reference

One TOML file describes one environment. It lives in envctl's
configuration folder, named after the environment; see
[where envctl keeps its files](cli.md#where-envctl-keeps-its-files).
envctl reads it in two stages:

1. **Parsing** checks the file's shape: known keys, right types, well-formed
   values, and fields that belong together. It never touches the
   filesystem. This document specifies parsing; it is what the
   `envctl-config` crate implements first.
2. **Validation** checks what the file would do on this machine: resolving
   host paths, the [mount validation](architecture.md#mount-validation)
   tiers, nesting and overlap of mounts, and reserved container paths.
   It is specified in [Validation](validation.md).

Egress rules are parsed in the first stage: their syntax says everything
about them, and what a host resolves to is checked by the proxy at each
connection.

Everything is fail-closed: anything not described here is an error, and an
error names where it is (`mounts[2].show`, with line and column) and what
was refused and why.

## Example

```toml
envctl = 1
name = "myproject"
engine = "podman"
toolchains = ["node@22"]

mounts = [
  { host = "~/code/myproject", at = "/work", mode = "rw" },
  { at = "/work/secrets", mode = "hidden" },
  { at = "/work/.env", mode = "redacted", show = ["PORT"] },
  { at = "/home/agent/.cache", mode = "volume" },
]

[network]
allow = ["api.anthropic.com", "registry.npmjs.org"]

[ssh]
kex = "pq-only"
```

## Top level

| Key | Type | Required | Rules |
|---|---|---|---|
| `envctl` | integer | yes | The schema version. See [Schema version](#schema-version). |
| `name` | string | yes | 1 to 32 characters: lowercase ASCII letters, digits and `-`; starts with a letter; does not end with `-` and has no `--`. It names containers, networks and the SSH host entry, so it has to be safe in all of them. |
| `engine` | string | no, default `"podman"` | `"podman"` or `"docker"`. |
| `toolchains` | array of strings | no, default empty | See [Toolchains](#toolchains). |
| `mounts` | array of tables | no, default empty | See [Mounts](#mounts). |
| `network` | table | no | See [Network](#network). With no table, nothing is allowed out. |
| `ssh` | table | no | See [SSH](#ssh). |

Unknown keys are refused at every level, including inside each mount.

### Schema version

`envctl` says which version of this format the file is written for. The
format described here is version `1`.

The version is checked before anything else. When it is missing or not
supported, parsing returns only that error, because the rest of the file
cannot be judged against the wrong format:

- missing: refused, saying that `envctl = 1` is needed;
- not a positive integer: refused;
- higher than this envctl supports: refused, saying the file needs a newer
  envctl and which versions this one reads.

## Mounts

Each mount has a container path `at` and a `mode`. Which other keys a mount
may have depends on its mode; a key that does not belong to the mode is an
error, not ignored.

| `mode` | `host` | `show` | `sensitive` | Meaning |
|---|---|---|---|---|
| `"rw"` | required | refused | optional, default `false` | Host path, read-write. |
| `"ro"` | required | refused | optional, default `false` | Host path, read-only. |
| `"volume"` | refused | refused | refused | Workspace-only storage, never on the host. |
| `"hidden"` | refused | refused | refused | A note in place of the path. |
| `"redacted"` | refused | optional, default empty | refused | A dotenv file shown with values replaced, except the names in `show`. |

`mode` is required: there is no default access to a host path.

`hidden` and `redacted` take no `host`: they hide or redact a path that
another mount brings in. Validation checks that such a mount exists.

### `at`: container path

- Absolute: starts with `/`.
- Not `/` itself.
- Components are not empty (`//`), `.` or `..`.
- No trailing `/`.
- No control characters.
- No two mounts have the same `at`. (Nesting is allowed and is checked
  in validation.)

### `host`: host path

- Absolute (starts with `/`), or starts with `~/`, meaning the home
  directory of the user running envctl. `~` alone is allowed, and
  validation will look hard at it.
- Not relative (relative to what?) and not `~user/...`.
- No control characters.

Parsing keeps the text as written. Expanding `~`, following symbolic links
and the security checks happen in validation.

### `show`: visible variable names

Each entry is a dotenv variable name: an ASCII letter or `_`, then ASCII
letters, digits or `_`. No duplicates.

### `sensitive`

A boolean. It marks a deliberate mount of a credential folder. Parsing
only checks where it may appear; validation decides when it is needed.

## Toolchains

Each entry is `name@version`:

- `name`: lowercase ASCII letters, digits and `-`, starting with a letter.
- `version`: ASCII letters, digits, `.`, `-` and `_`, not empty.
- Exactly one `@`.
- A toolchain name appears at most once.

Parsing does not check that the toolchain or version exists. That comes
with the toolchain catalogue in phase 3.

## Network

| Key | Type | Required | Rules |
|---|---|---|---|
| `allow` | array of strings | no, default empty | Each entry is one rule, below, and appears at most once. |

Every rule names a host. What the host resolves to is checked again when a
connection is made; see [Egress](architecture.md#egress).

| Rule | Allows |
|---|---|
| `example.com` | HTTPS: a `CONNECT` tunnel to port 443. |
| `example.com:22` | A `CONNECT` tunnel to that port, for any TCP protocol (SSH, say). |
| `http://example.com` | Plain HTTP to port 80, with the proxy as a forward proxy. Downloads have no integrity protection, and `plan` says so. |

A host is a DNS name written in lowercase:

- labels of ASCII letters, digits and `-`, 1 to 63 characters each, not
  starting or ending with `-`, separated by `.`; 253 characters at most;
- at least two labels, so `localhost` and other single-label names are
  refused;
- no trailing `.`;
- names under `localhost` or `local` are refused: they name this machine
  or the local network, which the proxy never reaches;
- the last label must start with a letter, as every top-level domain
  does. Names made of digits and dots (`127.0.0.1`, `10.1`) are refused
  as IP addresses, and so is any other name whose last label starts with
  a digit (`1.0x7f`, `a.0177`): resolvers read some of these as IPv4
  addresses in hexadecimal or octal.

Refused, each with a message saying why:

- IP addresses, IPv4 or IPv6, in any form;
- wildcards (`*.example.com`): name each host;
- uppercase letters: write the name in lowercase;
- names with non-ASCII characters: write them in their `xn--` form;
- a port of 443 (`example.com:443`): write just `example.com`;
- a port of 0, above 65535, with a sign or leading zeros, or a range;
- `https://example.com`: write just `example.com`;
- in an `http://` rule, a port, a path (even `/`), a query, a fragment or
  a user name;
- any other scheme.

Two entries that mean the same rule are refused as a duplicate.

## SSH

| Key | Type | Required | Rules |
|---|---|---|---|
| `kex` | string | no, default `"pq-only"` | `"pq-only"`: only hybrid post-quantum key exchange (`mlkem768x25519-sha256`, `sntrup761x25519-sha512`). `"pq-preferred"`: those first, classical ones allowed as a fallback. |

## Limits

- The file is at most 64 KiB, so a huge input is refused before parsing.
- At most 256 mounts, 64 toolchains and 1024 `allow` entries.

## What parsing returns

A typed environment where states that make no sense cannot be expressed.
For example, a mount is one of:

- **bind:** `host`, `at`, read-only or read-write, `sensitive`;
- **volume:** `at`;
- **hidden:** `at`;
- **redacted:** `at`, `show`.

There is no "mount with optional fields" for later code to second-guess.

When there are errors, parsing reports **all** the errors it can find in one
pass, each with its location, rather than stopping at the first. The
exceptions are a file that is not valid TOML, an unknown key, or a value of
the wrong type: those come from the TOML parser as a single error, located
at `document` with the line and column, and the message names the key.

A list over its limit is reported once, on the list, and its entries are
not checked one by one; the rest of the file still is.
