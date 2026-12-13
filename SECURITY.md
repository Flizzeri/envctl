# Security policy

envctl is a security boundary, so reports of ways around it are the most
valuable contributions it can get.

## Reporting a vulnerability

Report privately through GitHub: on the repository's **Security** tab,
choose **Report a vulnerability**. Do not open a public issue or pull
request for a vulnerability.

Please include what you did, what you expected the boundary to stop, and
what got through: a file read, a host reached, a limit changed, the host
affected. A minimal environment file and the commands you ran help most.

You will get an acknowledgement within a week. Once a fix is released, the
advisory is published with credit to you, unless you would rather not be
named.

## In scope

Anything that crosses a boundary envctl claims to enforce, as described in
[docs/architecture.md](docs/architecture.md):

- Reading a path that is not mounted, is `hidden`, or a value that is
  `redacted`.
- Reaching a host, port or address the allow-list does not permit.
- Changing mounts, network access or approvals from inside a workspace.
- Reaching the control socket, the container engine, or the host's
  identity (SSH keys, agent, credentials) from inside a workspace.
- Validation accepting a configuration it should refuse.

## Out of scope

What the architecture lists as not defended: exfiltration through hosts you
allowed, the Claude sign-in passed into the container, files written to
`rw` mounts that you later run on the host, and kernel or container runtime
escapes (please report those upstream, though we want to hear about them).

## Supported versions

envctl has no release yet. Until 1.0, only the latest release gets fixes.
