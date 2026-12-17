# Hidden and redacted paths

> **Status: specified.** Agreed, not yet implemented.

A `hidden` or `redacted` mount covers a path that a bind mount brings into
the workspace ([configuration](configuration.md#mounts),
[validation](validation.md#hidden-and-redacted)). This document says what
the agent sees there instead, and how envctl makes it. Both are pure
functions in `envctl-config`, with no file or engine access; the engine
layer writes their output to the state folder and mounts it read-only
([The engine layer](engine.md#the-workspace)).

## Hidden: a note

The agent sees a note in place of the path:

- **a folder** holding one file, `NOTE.md`, when the hidden path is a
  folder;
- **a file** with the same text, when it is a file.

The text:

> This path is hidden on purpose. Its real contents are not available to
> you. Ask the user if you need something from it.

The note is the same for every hidden path and names nothing from the host.

## Redacted: a dotenv file with its values replaced

The agent sees the file's variable names, with every value replaced by
`REDACTED`, except the names listed in `show`, which keep their values.
The agent can then tell which settings exist and which are shown, and
code that reads the file still finds every name.

**Redaction fails closed.** If any part of the file can't be read with
certainty, the whole file is refused, the workspace isn't started, and the
error gives the file and the line number. It never quotes the line, which
may hold a secret.

### Reading the file

- At most 1 MiB, UTF-8, with no NUL bytes. Lines end with `\n` or `\r\n`.
- Each line is one of:
  - **blank:** only spaces and tabs. Kept as an empty line.
  - **a comment:** its first non-blank character is `#`. Replaced by an
    empty line: comments often hold old values. Line numbers stay as in the
    host file.
  - **an assignment:** optional leading blanks, an optional `export `, a
    name (`[A-Za-z_][A-Za-z0-9_]*`), optional blanks, `=`, then the value.
- Anything else refuses the file.

### Values

- **Unquoted:** the rest of the line.
- **Quoted:** a value starting with `"`, `'` or `` ` `` runs to the
  matching closing quote, which may be on a later line. Inside `"`, a
  backslash escapes the next character; inside `'` and `` ` ``, nothing is
  escaped. The rest of the closing line belongs to the value too. A quote
  never closed by the end of the file refuses the file.

### Writing the copy

- **A name not in `show`:** written as `NAME=REDACTED`, keeping `export `
  if it was there. A quoted value's further lines become empty lines, so
  line numbers still match.
- **A name in `show`:** its lines are copied as they are, the whole value
  included.
- **Every assignment of a name follows that rule,** including repeats.
- **An empty value is redacted too,** so the copy doesn't tell empty from
  set.
- The copy ends with `\n` line endings.

A name in `show` that the file never assigns gets a warning from `plan`.

## When they are made

The note and the copy are written into `<state>/<name>/notes/` and
`<state>/<name>/redacted/`, named after the mount's position in the
environment file. They are mode `0644`, folders `0755`, so both `agent`
and `claude` can read them inside the workspace; the state folder above
them is `0700` on the host.

They are rewritten atomically just before the workspace starts, on every
`apply` and `up`. A container mounts the file that is there when it
starts, so the copy is what the host file held then. A change to the host
file reaches the workspace at the next `up` or restart.

`plan` reads redacted files too, so that a file that would be refused is
refused at `plan`, before anything changes.
