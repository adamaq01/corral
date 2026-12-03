---
name: corral
description: What the Corral sandbox you run in is, what persists in it and what its corral command does; load it when you wonder where you run or what survives sleep, when you need to open a port to the outside, or when you see the corral command.
---

# Corral

You run in a Corral sandbox. Corral keeps named, persistent sandboxes for coding agents on a home
server. This one belongs to one member, the person you work for, who reaches it over SSH through
Corral's gate as `<sandbox>.<handle>`.

## What persists

- The home, `/home/sandbox`, persists through sleep, restarts and a new image. Keep code, tools
  and settings there.
- Anything outside the home, such as packages installed with `apt` or `apk`, may be gone after
  the next wake.
- Asleep, the sandbox runs nothing: its programs end, your session and processes among them. The
  next SSH connection wakes it. Corral never puts it to sleep on its own.
- The member decides when it sleeps, restarts or is deleted, not you.

## Learn the specifics

Ask `corral` rather than guess:

- `corral status` prints the sandbox's name, its state, image and size, its reach, each port it
  exposes (under `Public`), and the notices of its last start (under `At the last start:`).
- `corral reach` prints the reach and the exposed ports alone, or `No reach`.

## The corral command

`corral` acts on this sandbox with the sandbox's own token. This is its usage, as `corral help`
prints it:

```
Usage:
  corral status                   Show this sandbox and its state
  corral reach                    Show this sandbox's address on the home network and its ports,
                                  and what it exposes
  corral expose <port>[/tcp|/udp] [--private] [--https [--insecure]] [--anyone]
                                  Expose a port at a public hostname that only you may open, or
                                  anyone with --anyone; --https when the port serves HTTPS, with
                                  --insecure when its certificate is self-signed. With --private,
                                  expose it at this sandbox's private address instead, which you
                                  reach through WARP. A port is tcp unless it says /udp
  corral unexpose <port>[/tcp|/udp]
                                  Unexpose a port
  corral restart                  Restart this sandbox, which ends this session
  corral sleep                    Put this sandbox to sleep, which ends this session; connecting
                                  again wakes it
  corral delete --confirm <name>  Put this sandbox to sleep now and delete it with its home
                                  after a grace period, once you turn it on in your Account
  corral help                     Show this help
```

- `status`, `reach` and `help` change nothing. Run them whenever you need to know.
- `expose` opens a port of this sandbox to the internet, for when the member wants to reach
  something you run from outside the home network, such as a dev server from their phone.
  - By default the port is at a public hostname that only the member may open, after signing
    in. `--anyone` opens it to everyone on the internet: never add it unless the member asked
    for exactly that.
  - Corral reaches a port at a public hostname as `localhost:<port>`. Add `--https` when the
    port itself serves HTTPS, and `--insecure` too when its certificate is self-signed.
  - `--private` puts the port at this sandbox's private address instead, which is not on the
    internet: the member reaches it through WARP, the Cloudflare One client. Use it for what is
    not a website, such as a database or a UDP port. The program must listen on every address,
    such as `0.0.0.0`, not on `127.0.0.1` alone.
  - A port is tcp unless it says `/udp`, and a UDP port goes only at the private address.
  - Port 22, the sandbox's SSH, is never exposed.
  - It prints the hostname or the address. `(being set up)` after it means it is not ready
    yet; `corral status` shows when it is.
- `unexpose` closes a port again. Close a port you exposed once the member no longer needs it,
  and leave the ports the member exposed alone.
- `restart` and `sleep` end this session and every program in the sandbox, yours included. Run
  them only when the member asked you to.
- `delete --confirm <name>` puts the sandbox to sleep and deletes it, with its home, after a
  grace period. Run it only when the member asked for this sandbox's deletion in so many words.
  Corral refuses it until the member turns it on in their Account.

## Reach

Reach is the sandbox's address on the home network and the ports it answers on there. The
member sets it from Corral's web UI or console, never from inside: you cannot add a port to it.
When the member needs one, tell them the port and its protocol. A change applies at the
sandbox's next restart, and `corral status` says when one waits for it. A program on a reach
port must listen on every address, such as `0.0.0.0`.

## The setup

The setup is what this sandbox comes with: the variables and files the member attached, some of
them secret. They are already here: each variable is set in every session and each file is in
the home. Use them as they are, and never print, log or send a secret value anywhere. The setup
also gives the agents their MCP servers and gateway addresses, which Corral writes into the
agents' own files at every start. A change to the setup reaches the sandbox at its next start.

`~/.config/corral/` is Corral's own. `sandbox.json` there holds this sandbox's token: never read,
print, copy or send it anywhere, and change nothing in that directory. `corral` uses the token
for you.

## Notices

What the last start could not do, such as a setup file Corral could not write, a repository it
could not clone or a file changed in the sandbox that Corral left alone, is in the notices.
`corral status` ends with them, and an interactive login prints them. Read them when something
the setup should give you is missing.

## Limits

The member's admin decides what this Corral offers: whether a sandbox may have reach, whether it
may expose ports at all, and how many. When Corral refuses, `corral` prints the reason as a
sentence, such as `this Corral does not expose sandboxes`. Tell the member that sentence, and do
not work around it, such as with a tunnel of your own.
