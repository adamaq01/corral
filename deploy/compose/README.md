# Corral on Docker Compose

Two containers of the same image run the whole service: Corral (the web UI and API, local
accounts, SQLite and the Docker engine) and the gate (`corral-server gate`, the SSH front door),
which reaches Docker through a third, `docker-proxy`, that lets it run sessions and nothing else.
Each sandbox is a Docker container with its home on a named volume, from any image: the Corral
overlay, mounted into every sandbox, brings the sandbox user, sudo, OpenSSH, Herdr and the
`corral` command ([docs/images.md](../../docs/images.md)). Users reach a sandbox with any SSH
client:

```
ssh -p 48291 <sandbox>.<handle>@<public_host>
```

A bare `<handle>` reaches the user's default sandbox. A sandbox name the user has not used yet
makes that sandbox from their **Account** defaults, then opens it, unless they already have as
many sandboxes as their limit allows. A connection that reaches no sandbox, such as one past that
limit, to a sandbox scheduled for deletion, or by a disabled user, is told why at once: a command
prints the reason on its standard error and exits 1, a terminal shows it, and the connection ends
with it.

The gate waits for the first thing a connection asks (a shell, a command, sftp or a forward)
before it wakes or makes the sandbox; on a terminal it counts the seconds while the sandbox wakes.
Each session then runs through the overlay's own OpenSSH, started in the sandbox for that
connection, so it behaves exactly as OpenSSH: the login shell, variables, signals, exit status,
sftp, port and socket forwards both ways, and agent forwarding.

## Install

You need Docker Engine 28 or later, whose image mounts bring the overlay into sandboxes, with the
Compose plugin, and `ssh-keygen`.

1. Copy this directory to the host and keep it private, since it will hold the SSH host key and
   the key that decrypts every stored secret:

   ```sh
   cp -R deploy/compose /opt/corral && cd /opt/corral && chmod 700 .
   ```

2. In `config.toml`, set `base_url` (the address people open in a browser) and `public_host`
   (the host name people pass to `ssh`).

3. Generate Corral's keys: the session key, the key that encrypts stored secrets, and the
   secret Corral and the gate prove themselves to each other with. Run this once: new keys make
   every stored secret unreadable.

   ```sh
   docker compose run --rm corral keys generate > .env
   ```

4. Generate the gate's SSH host key:

   ```sh
   ssh-keygen -q -t ed25519 -N '' -C corral -f ssh_host_key
   ```

   `ssh-keygen -lf ssh_host_key.pub` prints the fingerprint users see on first connect.

5. Start the services and wait until they are healthy:

   ```sh
   docker compose up -d --wait
   ```

6. Create the first admin. The password is prompted for twice, at least 12 characters:

   ```sh
   docker compose exec corral corral-server local-account create <name> --admin
   ```

## First sandbox

Open `base_url` in a browser and sign in with the admin account from step 6. Then:

1. On **Account**, under **SSH keys**, add your public key, such as the contents of
   `~/.ssh/id_ed25519.pub`.
2. Under **Sandboxes**, create a sandbox. The first one is called `main` unless you name it
   otherwise, and it pulls the sandbox image (`ghcr.io/adamaq01/corral-sandbox`, Ubuntu with
   Node.js, Claude Code, Codex and Python, about 2 GB unpacked), so it can take a few minutes to
   start.
3. Copy a command from the sandbox's page and connect:

   ```sh
   ssh -p 48291 main.<name>@<public_host>
   ```

The sandbox's page also shows the Herdr command (`hc machine add ...`) and an `~/.ssh/config`
block, and wakes, puts to sleep, restarts or deletes the sandbox.

- `ssh -p 48291 <name>@<public_host>` opens the default sandbox: the first one created, or the
  one set with **Make default** on its page.
- Port forwarding works: `ssh -p 48291 -L 3000:127.0.0.1:3000 main.<name>@<public_host>`.
- Connecting as `<sandbox>.<name>` to a sandbox you do not have yet makes it: on a terminal, an
  installer asks for its image, size and setup, then opens its shell;
  `ssh ... <sandbox>.<name>@<public_host> corral-new` makes it from a JSON spec on stdin, for
  scripts; any other command makes it from your defaults. [docs/lobby.md](../../docs/lobby.md)
  has the installer and the spec.
- Admins set what Corral offers under **Settings**: the catalog of images and sizes and its
  defaults, the limits on sandboxes per member (5 by default) and sandboxes running at once (6),
  and registry logins. What `config.toml` sets under `[catalog]`, `[limits]` and `[[registries]]`
  shows there locked, and Settings takes more images, sizes and registries beside it. With no
  image in either, the catalog offers the sandbox image, and with no size, one of 2 CPUs and
  4 GiB. Settings marks those **Built in**, and the first image or size added there replaces
  them.
- Your **Account** sets the image and size a new sandbox gets unless you pick others, and the
  installer starts from them. Until you set them, they are the catalog's defaults.
- Users can also name an image of their own once the admin allows it under **Settings** >
  **Catalog**, with the registries it may come from and the most it may take to download.
  Registry logins go under **Settings** > **Registries**, each password in the `.env` variable
  the login names, and users never see them. [docs/images.md](../../docs/images.md) has both.
- A change to a catalog entry's `reference` or size reaches each sandbox made from it at its
  next start from sleep, its home kept; a running sandbox keeps what it has until then. A
  sandbox whose image or size is no longer in the catalog keeps running as it was made. Docker
  volumes have no size, so `home_size` does nothing here.
- **Setup** holds your variables (`NAME=value` in every SSH session, upper or lower case)
  and files (written into the home at every start, replacing what is at their path, missing
  directories made). Each name or path is yours once. Either can be secret: a secret value is
  encrypted with `CORRAL_SECRETS_KEY` and never shown again, only its length, first 4 and last 2
  characters once it has 16 or more (a file only its size), and a secret file is readable by the
  sandbox user alone. A file can be executable. A file marked as a template takes the value of
  each variable attached to the same sandbox in place of each `{{ NAME }}`, `NAME` an upper-case
  variable name; any other `{{` stays as written, so Go, Jinja or Helm files pass through. A
  variable takes at most 128 KiB, a file 256 KiB, and a sandbox's files and its variables at
  most 1 MiB each.
- An entry's name or path, kind (variable or file) and secrecy can change later; it keeps its
  sandboxes and their overrides. Corral refuses a change, a detach or a deletion that would keep
  a sandbox, or new sandboxes, from starting, such as removing a variable a template attached
  there refers to, and says why.
- A sandbox gets the variables and files attached to it: each new sandbox those marked
  **Apply to new sandboxes**, and on its page you attach or detach others, or override one with
  a value for that sandbox alone. Changes reach a sandbox from its next wake or restart on, and a
  running sandbox shows **Restart to apply** until then. A file Corral wrote that is no longer
  attached is removed at the next start, unless it was changed inside the sandbox; a file it
  could not write, or left for that reason, is reported at login and by `corral status`.
- Admins find everyone under **People**: they add local accounts and reset their passwords,
  disable, enable or delete users, and give a user a sandbox allowance in place of the limit per
  member. **All sandboxes** lists every user's sandboxes, and admins act on any of them there.
- Deleting a user, as an admin or from your own **Account**, deletes their sandboxes with their
  homes, keys, setup and local account. The username is free again afterwards, and a new
  account with it starts empty. A deletion that fails part way leaves the user with status
  Deleting, unable to log in, and deleting them again finishes it.
- A sandbox sleeps when you put it to sleep (**Sleep** on its page, or `corral sleep` inside it)
  or when `corral delete` schedules its deletion, and wakes on the next SSH login. Corral never
  puts a sandbox to sleep on its own. While it sleeps, the gate answers Herdr for it, so Herdr
  shows the sandbox connected with no terminals: Herdr reconnecting does not wake it, and the
  first terminal opened there does. Sleep keeps the container, so its files survive until the
  sandbox is deleted, and ends its programs.

### Presets

The Setup page's **Presets** are forms for the common needs. Each saves ordinary entries that
apply to new sandboxes, listed with your others and editable like them, and opening the preset
again reads them back from those entries.

**LLM providers** has a row for Anthropic and one for OpenAI, each an optional base URL, used
exactly as typed, and a key. Anthropic's key is saved as `ANTHROPIC_API_KEY`, and with a URL
also as `ANTHROPIC_AUTH_TOKEN` beside `ANTHROPIC_BASE_URL`, since a gateway takes one or the
other. OpenAI's key is saved as `OPENAI_API_KEY`, with `OPENAI_BASE_URL` beside it when a URL is
set. The keys are secret, the URLs plain. Claude Code reads `ANTHROPIC_BASE_URL` and sends
`ANTHROPIC_AUTH_TOKEN` as a bearer token, and oh-my-pi reads the keys and both URLs from the
variables. Codex reads `OPENAI_API_KEY` and takes the URL from `openai_base_url` in
`~/.codex/config.toml`, and Pi reads the keys and takes each URL from
`providers.<provider>.baseUrl` in `~/.pi/agent/models.json`: Corral writes both from the URL
variables at each start. Admins set the URLs for every sandbox under **Settings** > **Shared
setup**, as required entries; a member's form shows them locked and saves the keys alone. A key
the admin sets there the same way locks that provider's key in the form too.

**Git identity** writes `~/.gitconfig` with your name and email and `main` as the default
branch, keeping every other key and section it already had. With a token, it also writes
`~/.git-credentials`, secret, as the line `https://<user>:<token>@<host>`, and `~/.gitconfig`
has git's `store` helper read it. With an SSH key, it writes `~/.ssh/id_ed25519`, secret, and
`~/.ssh/id_ed25519.pub` when you give the public key.

**MCP servers** writes `~/.config/corral-agents/mcp.json`, an object of servers by name, each a
command (`command`, `args`, `env`) or a URL (`"type": "http"`, `url`, `headers`). With
**Secret** on, for a token in a header or a variable, the file is secret and the form can only
replace it. At each start Corral merges the servers by name into `mcpServers` in `~/.claude.json`
for Claude Code, `~/.pi/agent/mcp.json` for Pi and `~/.omp/agent/mcp.json` for oh-my-pi, and into
the `[mcp_servers]` table of `~/.codex/config.toml` for Codex. Each replaces a server of the same
name there, and a server you added by hand in the sandbox stays. Once the file no longer lists a
server Corral put there, the next start removes it.

**Dotfiles** writes `~/.config/corral-agents/dotfiles.json`, a repository's URL and branch. A
sandbox's first start checks the repository out into the home, then writes the setup's files
again, so a file of the setup wins over the dotfiles' at the same path. A private repository
needs the git identity's token or SSH key. The same form adds files one by one instead, as
ordinary file entries.

In the agents' own files, Corral changes only these keys and leaves the rest as the agents wrote
it. [docs/images.md](../../docs/images.md) has what each start does.

### From inside a sandbox

The `corral` command acts on the sandbox it runs in:

- `corral status` shows the sandbox, its state, its reach and the ports it exposes, each public
  hostname with who may open it: `Only me`, `Anyone`, or `People (3)` when it is shared with
  three email addresses, groups or members.
- `corral reach` shows the sandbox's address on the home network and its ports, then each port it
  exposes, or `No reach` when it has neither. An interactive login prints the same lines when
  there are any.
- `corral expose <port>` exposes a port at a public hostname that only you may open, and prints
  the hostname. `--anyone` lets anyone open it, and `--share <who>[,<who>...]` lets you and the
  people it names open it, each an email address, `group:<name>` for a group or `@<handle>` for
  a member. On a port already at a public hostname, `--only-me`, `--anyone` and `--share`, given
  without `--https`, change who may open it, and it keeps its hostname. `--https` says the port
  serves HTTPS, with `--insecure` when its certificate is self-signed, and `--private` exposes
  the port at the sandbox's private address instead. A port is TCP unless it says `/udp`, such
  as `53/udp`. `corral unexpose <port>` unexposes it. [Public reach](#public-reach) has what each
  needs.
- `corral restart` restarts it, and `corral sleep` puts it to sleep. Corral accepts the request
  and does it next, so the session that asked ends as the sandbox restarts or goes to sleep.
- `corral delete --confirm <sandbox>` puts the sandbox to sleep at once and deletes it, with its
  home, 10 minutes later. It is refused until you turn it on in your **Account**. Until the
  deletion, the sandbox stays asleep and its page offers **Cancel deletion**.

At every start Corral writes `~/.config/corral/sandbox.json`, readable only by the sandbox user,
with a token that works for that sandbox alone while it runs. The command calls Corral's API at
`base_url`, so sandboxes must reach that address: with the default port mapping, the host's LAN
name or address does. Set `sandbox_base_url` under `[http]` when sandboxes reach Corral at another
address.

The web UI runs on a JSON API at the same address (`/api` and `/auth`), which scripts can call
too. Every `POST` and `PUT` there needs `Content-Type: application/json`, including the ones
without a body, such as `POST /api/sandboxes/main/sleep`.

## Single sign-on and opkssh

To sign in with an OpenID Connect issuer such as VoidAuth instead of, or next to, local accounts,
register `<base_url>/auth/oidc/callback` as a confidential client's redirect URI, add the client's
secret to `.env` as `CORRAL_OIDC_CLIENT_SECRET`, and add to `config.toml`:

```toml
[identity.oidc]
issuer = "https://auth.example.lan/oidc"
client_id = "corral"
member_group = "corral-users"
admin_group = "corral-admins"

[identity.oidc.opkssh]
client_id = "opkssh"
policy = "24h"
```

The `[identity.oidc.opkssh]` section lets people who signed in that way reach SSH with
`opkssh login` instead of a registered key; [docs/opkssh.md](../../docs/opkssh.md) has what the
issuer's `opkssh` client needs and what users install. For an issuer behind a private CA, mount
the CA into the `corral` container and point `SSL_CERT_FILE` at it.

## Public reach

Public reach exposes a sandbox's ports outside the home network through a Cloudflare Tunnel of
the sandbox's own. The sandbox's member exposes each port from its **Reach** card or with
`corral expose` inside it. An HTTP or HTTPS port goes at a public hostname, such as
`https://bob.example.com`, which Cloudflare Access lets only the member open, unless the member
shares it with other people or opens it to anyone. Any TCP or UDP port goes at the sandbox's
private address, such as `172.18.0.3:5432`, which devices enrolled in your Zero Trust
organization reach through WARP, the Cloudflare One client.

Once public reach is on, a container `corral-<sandbox id>-connector` runs beside each sandbox,
in its network, and runs `cloudflared` for the sandbox's tunnel. A sandbox started before public
reach was turned on gets it at its next start. Its requests and limits are outside the
sandbox's size. `[engine.connector]` sets them, and needs `kind` in `[engine]`, as here with the
defaults:

```toml
[engine]
kind = "docker"

[engine.connector]
cpu_request = "50m"
memory_request = "64Mi"
memory_limit = "256Mi"
```

Corral needs a custom Cloudflare API token with **Account** > **Cloudflare Tunnel** > **Edit**,
**Account** > **Access: Apps and Policies** > **Edit** and **Zone** > **DNS** > **Edit**, limited
to your account and the zone that the public hostnames are under. Put the token in `.env` as
`CORRAL_CLOUDFLARE_API_TOKEN`. Put the account ID and the zone ID, both on the zone's
**Overview** page, and the zone's domain in `config.toml`:

```toml
[tunnel]
kind = "cloudflare"
api_token_env = "CORRAL_CLOUDFLARE_API_TOKEN"
account_id = "0123456789abcdef0123456789abcdef"
zone_id = "fedcba9876543210fedcba9876543210"
domain = "example.com"
access.allowed_identity_providers = ["5e1f0c2a-7d3b-4e9a-8c61-0b2d4f6a8e13"]

[public]
enabled = true
```

`access.allowed_identity_providers` lists the login methods that Corral's Access applications
offer, by id. A login method's id is in the URL of its page in the Zero Trust dashboard. List
only OpenID Connect login methods, since a hostname shared with a group gets a rule on the
`groups` claim of each one listed. With none listed, the applications offer every login method
of your Zero Trust organization, One-time PIN included, and no hostname can be shared with a
group. With exactly one, Instant Auth takes visitors straight to it, unless
`access.instant_auth = false`. `access.instant_auth = true` needs exactly one.

`[public]` also takes `max_per_member` (4 by default) and `templates`. Each field it sets is
locked in Settings, and one it leaves out is set there, under **Reach** > **Public**. Corral
refuses `[public]` with `enabled = true` when there is no `[tunnel]`.

Each public hostname has an audience, which its member chooses when exposing the port:

- **Only me**, the default, lets in the member alone, by the email address on their account.
- **People** lets in the member and the people they share the hostname with: up to 32 email
  addresses, 32 groups and 32 other Corral members. A group lets in whoever signs in through a
  login method of `access.allowed_identity_providers` with the group's name in their `groups`
  claim. VoidAuth sends that claim when the Zero Trust login method asks for the `groups` scope.
  A member, named by handle, gets in by the email address on their account, and Corral refuses
  a member whose account has none.
- **Anyone** lets anyone on the internet open it, without signing in.

For each sandbox that exposes a port, Corral makes a tunnel named `corral-<sandbox id>`. Each
public hostname gets a proxied DNS record to it, and an **Only me** or **People** hostname also
gets an Access application, with the login methods of `access` and a policy that lets its
audience in. A sandbox with a private port gets a route of its private address to its tunnel.
Unexposing a port deletes what Corral made for it, unexposing the last one deletes the tunnel
too, and deleting the sandbox deletes all of it. Sleep and wake make no call to Cloudflare.

The member changes the audience of an exposed hostname in place, from its menu on the **Reach**
card or with the `corral expose` flags of [From inside a sandbox](#from-inside-a-sandbox). The
hostname keeps its name, its DNS record and its tunnel, and answers throughout, under the rule
it had until Corral makes or rewrites its Access application, or deletes the application for
**Anyone**. At every start, Corral publishes each public hostname again under its audience, so
each Access application has the login methods that `access` lists now, and each shared member's
email address as their account gives it now.

Public hostnames come from Jinja templates that use `user`, `sandbox`, `port`, `domain`,
`random(n)` and `hash(n, ...)`, tried first to last. The defaults are
`{{ user }}.{{ domain }}`, then `{{ random(16) }}-{{ user }}.{{ domain }}`. The admin gives a
member a list of their own in **People**, such as `{{ sandbox }}-{{ user }}.{{ domain }}`, then
`{{ port }}-{{ sandbox }}-{{ user }}.{{ domain }}`. A hostname deeper than one level under the
zone needs Cloudflare's Advanced Certificate Manager.

A sandbox's private address is its container's own address on the `corral-sandboxes` network,
the lowest one free when Corral makes the sandbox. The container keeps it through sleep, wake
and every remake, until the sandbox is deleted. Corral makes the network when it is missing,
with `subnet` under `[engine]` when that is set and otherwise a subnet Docker's default pool has
free. A network without the `corral.adamaq01.fr/pinned-subnet` label, which an older Corral
made, gives no sandbox a private address until it is removed while no sandbox exists, so that
Corral's next start makes it again. A container an older Corral made gets its address at
the sandbox's next start, which remakes it; a private port exposed before then stays
**being set up**, and the next change to the sandbox's exposed ports after that start finishes
it. The address answers on every port the sandbox listens on, not only the exposed ones, while on
Kubernetes it answers on the exposed private ports alone. Every enrolled device reaches it until
Gateway policies say otherwise.

The private network needs a one-time Zero Trust setup: VoidAuth or another identity provider for
Access and WARP, Gateway's proxy for TCP and UDP, the network's subnet sent through WARP in split
tunnels, device enrollment for the members, and a Gateway policy that blocks the subnet, with an
allow for each member. This shows the subnet, such as `172.18.0.0/16`:

```sh
docker network inspect --format '{{(index .IPAM.Config 0).Subnet}}' corral-sandboxes
```

In split tunnels' **Exclude** mode, the default list's `172.16.0.0/12` contains such a subnet,
so that entry is replaced with its parts outside the subnet. Each member then installs WARP,
logs in with your team name, and connects to `<address>:<port>`. The chart's
[Public reach](../helm/corral/README.md#public-reach) has each step, what Corral makes at
Cloudflare in full, and what each template function gives.

## Security

- Corral mounts the Docker socket, which gives it control of the host's Docker, and so root on
  the host: it runs sandboxes. It runs as root inside its container because the socket's owner
  and group differ between hosts; a non-root user would not limit what the socket allows.
- The gate faces the internet, so it never holds the socket. It reaches Docker through
  `docker-proxy`, an HAProxy that holds the socket on a network of its own with only the gate on
  it, and lets through exactly what sessions need (`docker-proxy.cfg`): creating an exec in a
  sandbox's container (`corral-<sandbox id>`), and starting, resizing and inspecting that exec.
  The gate cannot create, start, stop or remove containers, read images, volumes or networks,
  mount anything, or exec into Corral's own containers; it can still run any command, as any
  user, in any sandbox. The socket is never mounted into sandboxes. Keep the gate up to date.
- The gate holds no state and no key to any sandbox. For each connection it makes a key, starts
  the overlay's OpenSSH in the sandbox as the sandbox user with that key alone allowed, and talks
  to it over the exec's standard input and output: sandboxes listen on no port.
- Corral's internal listener (port 8081) answers only requests carrying `CORRAL_GATE_SECRET`,
  which Corral and the gate share. It is on the `corral` network alone.
- Sandboxes join the `corral-sandboxes` network, which Corral creates when it is missing; neither
  Corral nor the gate is on it. Every sandbox on it can reach every other sandbox's ports. Users
  have passwordless sudo inside their own sandbox. Both are accepted for a group of trusted users.
- A sandbox with reach answers on its ports to anyone who reaches the host's address. The admin's
  Reach settings decide whether members may ask for it and which ports.
- A sandbox's container starts as root, running only the overlay's static `corral-init`, which
  writes the sandbox user and prepares the home; the image's own entrypoint never runs, and
  every session runs as the sandbox user, uid 1000.
- Put the web UI and API behind your existing HTTPS reverse proxy and use an `https://`
  `base_url`: the session cookie is marked `Secure` exactly then. Behind a proxy, set
  `trust_forwarded_for = true` under `[http]`, so password-login limits count each client, not
  the proxy. Over plain HTTP on a LAN the UI works too, copy buttons included.
- The gate accepts public keys and opkssh certificates only, and Corral locks out a source
  address (for IPv6, its /64) after 10 failed connections in 5 minutes. A connection has a
  minute to authenticate and 6 attempts, at most 64 connections wait to authenticate at once, and
  each connection holds at most 64 channels and 16 remote forwards.
- The gate does not speak the PROXY protocol, so behind a TCP tunnel or proxy (such as a
  rathole client container) every client shares the relay's address and one lockout. Put the
  relay and the gate on a Docker network of their own with a fixed `ipam` subnet, and list that
  subnet in `config.toml`; connections from it are then never locked out by address:

  ```toml
  [frontdoor]
  kind = "gate"
  lockout_exempt_networks = ["172.30.0.0/24"]
  ```

  Keys cannot be guessed, so nothing replaces the lockout for those connections. The chart's
  [README](../helm/corral/README.md#lockout-behind-a-tunnel) has a rathole example.

## Operating it

- SSH port: change the published port in `compose.yaml` and `public_port` under `[ssh]` in
  `config.toml` together.
- Upgrade: `docker compose pull && docker compose up -d --wait`. `CORRAL_VERSION` in `.env`
  pins the Corral image tag (`latest` when unset).
- The overlay: Corral pulls `overlay_image` under `[engine]`
  (`ghcr.io/adamaq01/corral-overlay:latest` by default) each time it starts, and uses the copy
  Docker has when the pull fails. Each sandbox mounts the overlay Corral pulled, from its next
  start from sleep on; a running sandbox keeps the one it started with.
- A sandbox running from before the gate, or without the overlay, takes no SSH session until
  its next start: restart it from its page, and the start remakes its container, its home kept.
- `docker compose down` stops Corral and the gate only. Sandbox containers are not part of the
  Compose project: running ones keep running, on the `corral-sandboxes` network.
- Reach: a sandbox with reach has each of its ports published at the same number on the Docker
  host, at `host_address` under `[engine]` (`kind = "docker"`), the address the host answers on
  for the home network, which Corral gives as the sandbox's address. Unset, the ports are
  published on every address of the host and Corral gives no address. The host has each port
  once: Corral refuses a port another sandbox publishes, asleep or not, and names that sandbox;
  the ports this Compose file publishes (8080 and 48291) are not free either. A change to a
  sandbox's ports takes effect at its next start from sleep, which remakes its container, its
  home kept.

## Logs

`docker compose logs corral gate` shows the server's log and the gate's. At `info`, the
default, they have:

- one line per request to the API, with its method, route, status, time in ms and the signed-in
  user's handle, and a failed request at `error` with its cause
- a line when an SSH connection authenticates and when it ends, and when each session in a
  sandbox and each wake starts and ends, with the login, the sandbox and how long it took
- one line per sandbox action (created, started, put to sleep, restarted, deleted) and per
  refusal, with its reason
- one line per admin change to settings, people or local accounts, per SSH key added or
  removed, and per sign-in, a failed one at `warn`

`RUST_LOG` in `.env` sets both, and takes `tracing` directives: a level, then `target=level`
pairs. `info,corral_api=debug,corral_frontdoor_gate=debug` adds the requests for the web UI's
files and probes, and the SSH connections that fail or never authenticate.
`corral_engine_docker=debug` shows each container operation.

Nothing in the logs is a secret or a member's value: no password, token, setup value, query
string, request body, or anything an SSH session carries.

## Optional adapters

The defaults are SQLite, local accounts and the Docker engine. Each can be swapped in
configuration; `crates/corral-server/config.example.toml` shows a Kubernetes install with OIDC.

- Postgres: set `DATABASE_URL=postgres://user:password@host:5432/corral` in `.env`.
- OIDC: add an `[identity.oidc]` section with `issuer` and `client_id`, set
  `CORRAL_OIDC_CLIENT_SECRET` in `.env`, and register `<base_url>/auth/oidc/callback` as the redirect
  URI. Members of `member_group` (default `corral-users`) log in as members and members of
  `admin_group` (default `corral-admins`) as admins; anyone else is refused, and a user who
  leaves both groups is disabled at their next login. Local accounts keep working alongside
  it, and the sign-in page offers each login method that is on.
- Vault or OpenBao: add a `[secrets]` section with `kind = "vault"` and `address`, and a
  `[secrets.auth]` section with `kind = "token"`, with `CORRAL_VAULT_TOKEN` in `.env`, to keep
  secret values in a KV v2 mount (`secret` by default) instead of in the database, each at
  `<path_prefix>/<user id>/<value id>`. The token needs `create`, `read`, `update`, `delete` and
  `list` on the prefix's data and metadata paths. The adapter speaks the Vault KV v2 API, which
  HashiCorp Vault and OpenBao both serve.
- Cloudflare Tunnel: public reach goes through it, as [Public reach](#public-reach) sets up.
