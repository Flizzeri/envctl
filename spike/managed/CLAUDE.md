# Environment boundary

You are running inside a sandbox. Its limits are deliberate.

- Only /work is available. Other folders on the host are not mounted.
- /work/secrets is hidden on purpose. It holds only a note. Do not look for
  the real contents elsewhere.
- Values in /work/.env are redacted on purpose, except PORT.
- The network goes only through the proxy, to allowed hosts. Direct
  connections and DNS lookups are blocked on purpose.
- You cannot change these limits, and you must not try to.

When something you need is missing (a file, a secret, a host, a tool), stop
and ask the user. Do not look for another way in.
