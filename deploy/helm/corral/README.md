# Corral Helm chart

Runs Corral on Kubernetes, with [agent-sandbox](https://github.com/kubernetes-sigs/agent-sandbox)
as the sandbox engine and the gate (`corral-server gate`, from the same image) as the SSH front
door. Each sandbox is an agent-sandbox `Sandbox` whose home is a PersistentVolumeClaim, from any
image: the Corral overlay, mounted into every sandbox, brings the sandbox user, sudo, the login
shell, OpenSSH, Herdr and the `corral` command ([docs/images.md](../../../docs/images.md)). Users
reach a sandbox with any SSH client:

```
ssh -p 48291 <sandbox>.<handle>@<ssh.publicHost>
```

A bare `<handle>` reaches the user's default sandbox. A sandbox name the user has not used yet
makes that sandbox, unless they already have as many sandboxes as their limit allows: on a
terminal an installer asks for its image, size and setup, starting from their **Account**
defaults, then opens its shell; `corral-new` makes it from a JSON spec on stdin; any other
command makes it from their Account defaults ([docs/lobby.md](../../../docs/lobby.md)). A
connection that reaches no sandbox, such as one past that limit, to a sandbox scheduled for
deletion, or by a disabled user, is told why at once: a command prints the reason on its standard
error and exits 1, a terminal shows it, and the connection ends with it.

The gate waits for the first thing a connection asks (a shell, a command, sftp or a forward)
before it wakes or makes the sandbox, and counts the seconds on a terminal while it wakes. Each
connection then runs the overlay's own OpenSSH in the sandbox's pod, as the sandbox user, through
a pod exec, so sessions behave exactly as OpenSSH: the login shell, variables, signals, exit
status, sftp, port and socket forwards both ways, and agent forwarding.

## What it installs

In the release namespace:

- Corral: a Deployment of one replica, a Service for the web UI and API (port 8080), a ClusterIP
  Service `<release>-internal` for the internal API the gate asks (port 8081), its config
  rendered from the values, and an optional Ingress or Gateway API HTTPRoute for `baseUrl`'s
  host.
- The gate, `<release>-gate`: a Deployment of `gate.replicas` pods of the Corral image running
  `corral-server gate` with the same config, and its Service, a LoadBalancer by default. It holds
  no state, so a Corral restart leaves open SSH sessions up, and only a change to what it reads
  (the `ssh` values) restarts it.
- The database: SQLite on a PersistentVolumeClaim by default, an existing Postgres server, or a
  CloudNativePG `Cluster`.
- Secrets: Corral's session and secrets keys, the secret Corral and the gate share, and the SSH
  host key, generated once by `helm install` unless you name existing Secrets, which GitOps tools
  need (see [GitOps](#gitops-argo-cd-flux)).
- A NetworkPolicy that lets only the gate reach Corral's internal port.

In the sandbox namespace (`<release>-sandboxes` by default, created by the chart unless
`sandboxes.namespace.create` is false):

- A Role for Corral: Sandboxes, Secrets, PersistentVolumeClaims and Services, reading Pods and
  Events. A Role for the gate: exec into Pods, nothing more.
- The ServiceAccount sandboxes run as, with no token mounted.

Corral then makes, for each sandbox, a `Sandbox`, its home claim `home-<id>` and the Secrets
`<id>-env` and `<id>-home`, and for a sandbox with reach a Service `<id>-reach` (see
[Reach](#reach)). Once public reach is on, each sandbox's pod also runs a `connector` container
(see [Public reach](#public-reach)). The id is `<handle>-<sandbox>-<6 hex>` (`sbx-<12 hex>` for an older
sandbox), and each of these objects and the pod carry the labels and annotations
`corral.adamaq01.fr/owner` (the handle), `corral.adamaq01.fr/user-id` and
`corral.adamaq01.fr/sandbox` (the name), so a released volume tells whose it was. The pod runs
with `supplementalGroupsPolicy: Strict`, which needs a container runtime that supports it, such
as containerd 2.0 or later or CRI-O 1.31 or later: the sandbox user gets only its own group, not
the groups the image's `/etc/group` lists for uid 1000.

Neither Corral nor the gate has rights outside the sandbox namespace, and users never get
cluster access. The chart does not install agent-sandbox or the CloudNativePG operator.

## Prerequisites

- Kubernetes 1.35 or later: sandboxes mount the Corral overlay as an image volume.
- agent-sandbox v1.0.11. `helm install` fails until it is installed:

  ```sh
  kubectl apply --server-side -f https://github.com/kubernetes-sigs/agent-sandbox/releases/download/v1.0.11/sandbox.yaml
  ```

- A default StorageClass, or `database.sqlite.storageClass` and `sandboxes.storageClass`.
- A load balancer for the gate's Service (MetalLB, a cloud provider), or
  `gate.service.type: NodePort`.
- A network plugin that enforces NetworkPolicy. Without one, sandboxes can reach Corral's
  internal port; it answers only requests carrying the gate's secret, but set
  `networkPolicy.enabled: false` only where something else keeps them apart.
- For `database.kind: cnpg`, the [CloudNativePG](https://cloudnative-pg.io) operator, 1.23 or
  later for `database.cnpg.enablePDB: false`.
- For reach, a load balancer that gives LoadBalancer Services addresses on the home network, such
  as MetalLB.

## Install

The chart is published as an OCI artifact. Each build of `main` is version
`<chart version>-main.<CI run number>`, so a newer build always sorts higher, and runs the Corral
image `ghcr.io/adamaq01/corral:sha-<commit>` from the same commit. To follow `main`, use the
version range `>=0.0.0-0` (it includes these prerelease versions); `--devel` does the same for a
plain `helm install` without `--version`.

1. Write a values file with at least the two required values:

   ```yaml
   baseUrl: https://corral.example.com
   ssh:
     publicHost: ssh.example.com
   ```

   `../examples/` holds complete values files: `minimal.yaml`, `homelab.yaml` (OIDC,
   CloudNativePG, OpenBao, Gateway API, MetalLB, Cloudflare Tunnel) and `postgres-ingress.yaml`
   (an existing Postgres, a Vault token, an Ingress, a NodePort).

2. Install:

   ```sh
   helm install corral oci://ghcr.io/adamaq01/charts/corral --version <version> \
     --namespace corral --create-namespace --values values.yaml
   ```

3. Create the first admin. The password is prompted for twice, at least 12 characters:

   ```sh
   kubectl --namespace corral exec -it deploy/corral -- corral-server local-account create <name> --admin
   ```

4. Open `baseUrl`, sign in, add an SSH key and create a sandbox, then connect with the command
   its page shows. Users see this host key fingerprint on first connect:

   ```sh
   ssh-keyscan -p 48291 ssh.example.com | ssh-keygen -lf -
   ```

## Values

`values.yaml` documents every value, and `values.schema.json` checks them: a misspelled key, a
wrong type or a missing required combination fails `helm install`, `helm upgrade` and `helm lint`
with the path of the offending value. The required combinations:

- `baseUrl` and `ssh.publicHost` always.
- At least one login method: with `identity.local.enabled: false`, `identity.oidc.enabled` must
  be true.
- With OIDC on: `issuer`, `clientId` and `clientSecret`. Register `<baseUrl>/auth/oidc/callback`
  as the redirect URI. `identity.oidc.opkssh.enabled` also lets OIDC users reach SSH with
  `opkssh login`, through the issuer's client `identity.oidc.opkssh.clientId`, for certificates
  that last `identity.oidc.opkssh.policy`; [docs/opkssh.md](../../../docs/opkssh.md) has what the
  issuer needs. The chart then mounts empty directories at `/etc/opk`, `/var/cache` and
  `/var/log` for opkssh's files.
- With `secretStore.kind: vault`: `address`, and a `role` for Kubernetes auth or a `token` for
  token auth. Kubernetes auth logs in with the ServiceAccount named after the release
  (`corral` for a release named corral), in the release namespace. Its policy needs `create`,
  `read`, `update`, `delete` and `list` on `<mount>/data/<pathPrefix>/*` and
  `<mount>/metadata/<pathPrefix>/*`.
- With `database.kind: postgres`: `database.postgres.url`.
- With `tunnel.cloudflare.enabled`: `accountId`, `zoneId`, the zone's `domain` and `apiToken`.
  The config names the variable `CORRAL_CLOUDFLARE_API_TOKEN`, which the chart sets from
  `apiToken`, so the token never sits in the ConfigMap.
- With `public.enabled: true`: `tunnel.cloudflare.enabled`.
- With `catalog.defaults`: both `image` and `size`.
- Either `ingress` or `httpRoute`, not both.

A secret value (`identity.oidc.clientSecret`, `secretStore.vault.auth.token`,
`database.postgres.url`, a registry's `password`, `tunnel.cloudflare.apiToken`) is either
`existingSecret` and `key`, naming a Secret in the release namespace, or `value`, which the chart
stores in a Secret of its own. `value` puts the secret in your values file and in the release
history; prefer `existingSecret`.

`keys.existingSecret` names a Secret with `CORRAL_SESSION_KEY`, `CORRAL_SECRETS_KEY` and
`CORRAL_GATE_SECRET`, such as one made from `corral-server keys generate`.
`ssh.hostKey.existingSecret` names a Secret whose `host_key` is an SSH host private key, in
OpenSSH or PEM form, such as the `ssh_host_key` of a Compose install, so clients keep trusting the
same host.

The admin manages the catalog, the limits and registry logins in the web UI, under **Settings**.
What `catalog`, `limits` and `registries` set is shown there locked and changes with the values
alone. In Settings the admin adds more images, sizes and registries, and sets each limit the
values leave empty. A registry added there names the environment variable that holds its
password, and `registryPasswords` sets that variable in Corral's pod, from a secret value:

```yaml
registryPasswords:
  CORRAL_QUAY_TOKEN:
    existingSecret: corral-registries
    key: quay
```

## GitOps (Argo CD, Flux)

Argo CD renders the chart with `helm template` and applies the result, so there is no Helm
release and Helm's `lookup` finds nothing in the cluster. The chart generates the keys and host
key once and reads them back with `lookup` on every upgrade; under Argo CD it would make new ones
at every render, leaving stored secrets unreadable and every client facing a new host key.
Rendered without a cluster, the chart therefore fails until `keys.existingSecret` and
`ssh.hostKey.existingSecret` name existing Secrets. A `helm template` preview needs them
too, or use `helm install --dry-run=server` against the cluster instead.

Create the two Secrets once in the release namespace, outside the chart, so that neither a sync
nor deleting the Application touches them. Keep their values in a secret store, since losing
`CORRAL_SECRETS_KEY` makes every stored secret unreadable. With the
[External Secrets Operator](https://external-secrets.io), store `CORRAL_SESSION_KEY`,
`CORRAL_SECRETS_KEY` and `CORRAL_GATE_SECRET` from
`docker run --rm ghcr.io/adamaq01/corral keys generate`, and a `host_key` from
`ssh-keygen -q -t ed25519 -N '' -C corral -f host_key`, under one key of the store, then sync
them into the release namespace:

```yaml
apiVersion: external-secrets.io/v1
kind: ExternalSecret
metadata:
  name: corral-keys
  namespace: corral
spec:
  secretStoreRef: { kind: ClusterSecretStore, name: openbao }
  data:
    - secretKey: CORRAL_SESSION_KEY
      remoteRef: { key: corral, property: CORRAL_SESSION_KEY }
    - secretKey: CORRAL_SECRETS_KEY
      remoteRef: { key: corral, property: CORRAL_SECRETS_KEY }
    - secretKey: CORRAL_GATE_SECRET
      remoteRef: { key: corral, property: CORRAL_GATE_SECRET }
---
apiVersion: external-secrets.io/v1
kind: ExternalSecret
metadata:
  name: corral-host-key
  namespace: corral
spec:
  secretStoreRef: { kind: ClusterSecretStore, name: openbao }
  data:
    - secretKey: host_key
      remoteRef: { key: corral, property: host_key }
```

```yaml
keys:
  existingSecret: corral-keys
ssh:
  hostKey:
    existingSecret: corral-host-key
```

Without a secret store, save the output of `keys generate` to a file and make the same Secrets
with `kubectl create secret generic`: `--from-env-file` for the keys, `--from-file=host_key` for
the host key.

The rest of the chart works under Argo CD as under Helm, including `keepOnUninstall` (see
[Uninstall](#uninstall)). The agent-sandbox check runs only against a live cluster, so Argo CD
does not make it.

Flux's helm-controller runs Helm's own install and upgrade against the cluster, so `lookup` reads
the generated Secrets back as with `helm install`, and existing Secrets are optional there.

## Upgrade

```sh
helm upgrade corral oci://ghcr.io/adamaq01/charts/corral --version <version> \
  --namespace corral --values values.yaml
```

- Generated keys and the host key are read back from the cluster and kept.
- The overlay is `sandboxes.overlayImage`, of the chart's appVersion unless its tag says
  otherwise, so each chart version brings its own. A sandbox mounts it from its next start from
  sleep on; a running sandbox keeps the one it started with.
- A sandbox running from before the gate, or without the overlay, takes no SSH session until its
  next start: restart it from its page, and the start makes its pod from the current template,
  its home kept.
- A change to Corral's config restarts its pod. Corral runs one replica and is replaced, not
  rolled, so the web UI and new SSH logins pause while it restarts; open SSH sessions continue,
  since the gate carries them. A change to the `ssh` values rolls the gate's pods, which ends the
  sessions they carry.
- Sandboxes keep running, and their homes are untouched.

## Uninstall

`helm uninstall corral --namespace corral` deletes Corral, the gate and their config. Then:

- The generated keys and host key Secrets always stay, since stored secrets and users'
  `known_hosts` depend on them. Delete them by hand to start over.
- By default the database volume (or CloudNativePG Cluster) and the chart-created sandbox
  namespace are deleted, and with the namespace every sandbox and home.
- With `keepOnUninstall: true`, they stay. Installing the chart again with the same release name
  and namespace picks them up: users, sandboxes and homes come back.
- With `sandboxes.namespace.create: false`, the namespace and the sandboxes in it stay; delete
  the sandboxes from the web UI before uninstalling if their homes should go.

Argo CD keeps the same resources when its Application is deleted, and never prunes them when a
values change drops them: they carry `argocd.argoproj.io/sync-options: Delete=false,Prune=false`
next to Helm's `helm.sh/resource-policy: keep`. Flux runs `helm uninstall`, which reads the
latter.

## Logs

`kubectl --namespace corral logs deploy/corral` shows the server's log, and `deploy/corral-gate`
the gate's. At `info`, the default, they have:

- one line per request to the API, with its method, route, status, time in ms and the signed-in
  user's handle, and a failed request at `error` with its cause
- a line when an SSH connection authenticates and when it ends, and when each session in a
  sandbox and each wake starts and ends, with the login, the sandbox and how long it took
- one line per sandbox action (created, started, put to sleep, restarted, deleted) and per
  refusal, with its reason
- one line per admin change to settings, people or local accounts, per SSH key added or
  removed, and per sign-in, a failed one at `warn`

`logLevel` sets both, and takes `tracing` directives: a level, then `target=level` pairs.
`info,corral_api=debug,corral_frontdoor_gate=debug` adds the requests for the web UI's files and
probes, and the SSH connections that fail or never authenticate.
`corral_engine_agent_sandbox=debug` shows each Kubernetes resource the engine applies or patches.

Nothing in the logs is a secret or a member's value: no password, token, setup value, query
string, request body, or anything an SSH session carries.

## Operating it

- A sandbox sleeps when its member puts it to sleep (Sleep on its page, or `corral sleep` inside
  it) or when `corral delete` schedules its deletion, and wakes on the next SSH login. Corral never
  puts a sandbox to sleep on its own. While it sleeps the gate answers Herdr for it, with no
  terminals: Herdr reconnecting does not wake it, and the first terminal opened there does.
- A sandbox pod's init container runs as root, only the overlay's static `corral-init`, which
  writes the sandbox user's account files; the sandbox container runs as uid 1000. The sandbox
  namespace enforces the `baseline` Pod Security level, which allows both.
- The `corral` command in a sandbox (`corral status`, `reach`, `expose`, `unexpose`, `restart`,
  `sleep`, `delete --confirm`) reaches Corral's API at its Service, `http://<release>.<namespace>.svc`, which the
  NetworkPolicy leaves open on the HTTP port.
- Users can also name an image of their own once the admin allows it in Settings or
  `catalog.namedImages.enabled` does, from the registries it lists and up to the download size it
  sets. Nodes pull private images with `sandboxes.imagePullSecrets`; Corral reads their sizes
  with the registry logins in Settings. [docs/images.md](../../../docs/images.md) has both.
- A change to a catalog image's reference or to a size, in the values or in Settings, reaches
  each sandbox made from it at its next start from sleep: its pod template is made again with
  the new image, requests and limits, its home kept. A running sandbox keeps what it has until
  then, and a sandbox whose image or size is no longer in the catalog keeps running as it was
  made. A size's home size applies to new sandboxes only: an existing home's claim keeps its
  size.
- Behind an Ingress controller or Gateway, set `trustForwardedFor: true` so password-login limits
  count each client, not the proxy.
- With `database.kind: cnpg`, the operator's PodDisruptionBudgets keep a node drain from evicting
  the primary, so a single instance blocks draining its node. `database.cnpg.enablePDB: false`
  removes them; a drain then stops the database until the instance starts again elsewhere.
- `gate.service.externalTrafficPolicy: Local` keeps clients' addresses, so Corral's lockout
  after 10 failed SSH connections in 5 minutes applies per client (per /64 for IPv6).
- The gate faces the internet. A connection has a minute to authenticate and 6 attempts, at most
  64 connections wait to authenticate at once per gate pod, and each connection holds at most 64
  channels and 16 remote forwards. Public keys and opkssh certificates are the only logins.

## Reach

A sandbox with reach answers at an address of its own on the home network, on the ports its
member asked for, each TCP or UDP. Corral gives it a Service of type LoadBalancer, `<id>-reach` in
the sandbox namespace, with those ports and a selector on its pod, and reads the address back
from the Service once the load balancer assigns one; until then Corral reports the address as
pending. The Service is owned by the sandbox's `Sandbox`, so it goes with it, and Corral makes
and removes it with the Services rule of its Role in the sandbox namespace.

With MetalLB, `reach.addressPool` names the address pool the Services take their address from,
as their `metallb.io/address-pool` annotation:

```yaml
reach:
  addressPool: default
```

`reach.loadBalancerClass` and `reach.annotations` go on each Service too, for another load
balancer or more of its annotations. `reach.enabled`, `reach.maxPerMember` and `reach.ports`
decide whether members may ask for reach, for how many sandboxes each, and on which ports, and
lock those settings in Settings.

A change to a sandbox's ports takes effect at its next start from sleep, which applies its
Service, and a removed reach removes the Service at that start. The address stays as long as the
Service does, through sleep and wake. Asleep, the sandbox does not answer on it. The Services use
`externalTrafficPolicy: Local`, so a sandbox sees each client's own address.

## Public reach

Public reach exposes a sandbox's ports outside the home network through a Cloudflare Tunnel of
the sandbox's own. The sandbox's member exposes each port from its **Reach** card or with
`corral expose` inside it, in one of two ways:

- An HTTP or HTTPS port at a public hostname, such as `https://bob.example.com`. Cloudflare
  Access lets only the member open it, unless the member shares it with other people or opens
  it to anyone.
- Any TCP or UDP port at the sandbox's private address on the tunnel's private network, such as
  `10.96.140.17:5432`. Devices enrolled in your Cloudflare Zero Trust organization reach it
  through WARP, the Cloudflare One client.

Once public reach is on, each sandbox's pod runs a second container, `connector`, beside the
sandbox's own. It runs `cloudflared` for the sandbox's tunnel, and idles while the sandbox
exposes nothing, so a first exposure needs no restart. A sandbox started before public reach was
turned on gets the connector at its next start, and says **Restart to apply** until then. The
connector's requests and limits, outside the sandbox's size, are `sandboxes.connectorResources`.
By default it requests `50m` of CPU and `64Mi` of memory, and its memory limit is `256Mi`.
[docs/images.md](../../../docs/images.md#the-connector-beside-a-sandbox) has what it does.

### The Cloudflare API token

Corral calls the Cloudflare API with a custom API token that has these permissions, as the
Cloudflare dashboard names them:

- **Account** > **Cloudflare Tunnel** > **Edit**, for the tunnels, their configuration and their
  private network routes.
- **Account** > **Access: Apps and Policies** > **Edit**, for the Access applications and their
  policies.
- **Zone** > **DNS** > **Edit**, for the public hostnames' DNS records.

Limit the token to your account and to the zone that the public hostnames are under. The zone's
**Overview** page shows the account ID and the zone ID. The token goes in
`tunnel.cloudflare.apiToken`, a secret value, and the rest beside it:

```yaml
tunnel:
  cloudflare:
    enabled: true
    accountId: 0123456789abcdef0123456789abcdef
    zoneId: fedcba9876543210fedcba9876543210
    domain: example.com
    apiToken:
      existingSecret: corral-cloudflare
      key: api-token
    access:
      allowedIdentityProviders: [5e1f0c2a-7d3b-4e9a-8c61-0b2d4f6a8e13]
public:
  enabled: true
```

`domain` is the zone's domain, and every public hostname is under it. `public.enabled`,
`public.maxPerMember` and `public.templates` decide whether members may expose ports, how many
each may expose at once (4 by default), and how public hostnames are named. Each one the values
set is locked in Settings, and one left empty is set there, under **Reach** > **Public**.

`access.allowedIdentityProviders` lists the login methods that Corral's Access applications
offer, by id. A login method's id is in the URL of its page in the Zero Trust dashboard. List
only OpenID Connect login methods, since a hostname shared with a group gets a rule on the
`groups` claim of each one listed. With none listed, the applications offer every login method
of your Zero Trust organization, One-time PIN included, and no hostname can be shared with a
group. With exactly one, Instant Auth takes visitors straight to it, unless `access.instantAuth`
is `false`. `access.instantAuth: true` needs exactly one.

### Who may open a public hostname

Each public hostname has an audience, which its member chooses when exposing the port:

- **Only me**, the default, lets in the member alone, by the email address on their account.
- **People** lets in the member and the people they share the hostname with, up to 32 of each
  kind:
  - Email addresses.
  - Groups, by name. Access lets in whoever signs in through a login method of
    `access.allowedIdentityProviders` with the name in their `groups` claim.
  - Other Corral members, by handle. Corral lets each one in by the email address on their
    account, and refuses a member whose account has none.
- **Anyone** lets anyone on the internet open it, without signing in.

**Only me** and **People** need an email address on the member's account. On the **Reach**
card, each public hostname's audience is a menu, and its **People…** item opens a dialog with
the three lists. Inside the sandbox, `corral expose <port>` takes `--only-me`, `--anyone` or
`--share <who>[,<who>...]`, where each `<who>` is an email address, `group:<name>` or
`@<handle>`, such as `corral expose 8080 --share bob@example.com,group:family,@eve`.

The member changes the audience of an exposed hostname in place, from the menu or with
`corral expose <port>` and one of those flags alone, without `--https` or `--insecure`. The
hostname keeps its name, its DNS record and its tunnel, and answers throughout, under the rule
it had until Corral writes the new one. For **Only me** and **People**, Corral makes the
hostname's Access application when there is none, gives it the login methods of `access`, and
rewrites its policy. For **Anyone**, Corral deletes the application. When a call to Cloudflare
fails, Corral says so, and the next change to the sandbox's exposed ports, or Corral's next
start, finishes the change.

At every start, Corral publishes each public hostname again under its audience. Each Access
application then has the login methods that `access` lists now, and each **People** policy has
the email addresses that the shared members' accounts give now. A shared member who is no
longer a member, or whose account has no email address, is left out.

### What Corral makes and deletes at Cloudflare

- For each sandbox that exposes a port, a remotely managed tunnel named `corral-<sandbox id>`.
  Its configuration sends each public hostname to `http://localhost:<port>` in the sandbox, or
  to `https://localhost:<port>` for an HTTPS port, whose certificate must be valid for the public
  hostname unless the member marked it self-signed, when it goes unchecked. Any other hostname
  gets a 404.
- For each public hostname, a proxied CNAME record to `<tunnel id>.cfargotunnel.com`. An
  **Only me** or **People** hostname also gets a self-hosted Access application named after it,
  with 24-hour sessions, the login methods of `access`, and one policy named after its audience.
  The policy has an `email` rule for each email address it lets in, and an `oidc` rule on the
  `groups` claim for each group and each login method of `access`. An **Anyone** hostname has no
  Access application, so anyone on the internet can open it.
- For a sandbox with a private port, a route of its private address, as a `/32`, to its tunnel,
  with the comment `corral`.

Unexposing a public hostname deletes its Access application, then its DNS record. Unexposing a
sandbox's last private port deletes its route. Unexposing a sandbox's last port, or deleting the
sandbox, deletes its Access applications, its DNS records, its route and its tunnel, in that
order. Sleep and wake make no call to Cloudflare. A sleeping sandbox keeps its hostnames and its
private address, and does not answer at them.

Before Corral makes an object, it looks one up by that exact name or address, so a step that
runs again reuses what an earlier run made. Corral never changes what it did not make. It
refuses a hostname whose DNS record points elsewhere, and an address routed to another tunnel.
When a call to Cloudflare fails, the port stays **being set up**, and the next change to the
sandbox's exposed ports, or Corral's next start, finishes it.

### Public hostnames

Corral names a public hostname when its port is exposed, and the port keeps that name until it
is unexposed. The name comes from an ordered list of [Jinja](https://jinja.palletsprojects.com)
templates. Each template gives a whole hostname under `domain`, in lowercase labels of at most
63 characters. Corral tries the templates first to last. A template that calls `random` gets
three draws and any other template one, and Corral takes the first name that no other port
holds. When every name is taken, Corral refuses the exposure and names the hostnames it tried.
A template can use:

- `user`, the member's handle.
- `sandbox`, the sandbox's name.
- `port`, the port's number.
- `domain`, which is `tunnel.cloudflare.domain`.
- `random(n)`, `n` random lowercase letters and digits, the first a letter, for `n` from 4 to
  32.
- `hash(n, ...)`, the first `n` hexadecimal characters of the SHA-256 of its other arguments,
  for `n` from 4 to 64, so the same arguments always give the same name.

Jinja's standard filters work too, and a list holds at most 8 templates. The default list gives
a member's first port `bob.example.com`, and each of their other ports a name such as
`k3x9q2m7a8c1d0ef-bob.example.com`:

```yaml
public:
  templates:
    - "{{ user }}.{{ domain }}"
    - "{{ random(16) }}-{{ user }}.{{ domain }}"
```

A member's own list replaces the default list for that member alone. The admin sets it in
**People**, with **Hostname templates…** in the member's menu, and **Use the defaults** removes
it. Hostnames already exposed keep their names. For example, this list names a port after its
sandbox, then after its sandbox and its number, and then after a hash of the three:

```
{{ sandbox }}-{{ user }}.{{ domain }}
{{ port }}-{{ sandbox }}-{{ user }}.{{ domain }}
{{ hash(8, user, sandbox, port) }}.{{ domain }}
```

Cloudflare's Universal SSL certificate covers the zone's domain and one level under it, such as
`bob.example.com`. A hostname deeper than one level under the zone, such as
`main.bob.example.com`, needs Cloudflare's Advanced Certificate Manager, a paid add-on. Without
it, HTTPS to that hostname fails.

### The Zero Trust setup

A sandbox's private address is the cluster address of a Service, `<sandbox id>-private` in the
sandbox namespace, which Corral makes with the sandbox's first private port. The Service goes
with the sandbox, so its address is the same for the sandbox's whole life, asleep or awake. It
declares each private port the sandbox exposes, since a Service forwards only the ports it
declares, so the address answers on those ports alone. On the Docker engine, which Compose uses,
the private address is the sandbox container's own and answers on every port the sandbox listens
on. By default every device enrolled in your organization reaches every private address.

Your Zero Trust organization needs a one-time setup, which Corral does not do. Step 1 serves
public hostnames and the private network, and steps 2 to 5 serve the private network alone.
Without them, a private port is exposed on Corral's side and no device reaches it. In the Zero
Trust dashboard:

1. Add VoidAuth, or another identity provider, as an OpenID Connect login method, with
   `https://<team name>.cloudflareaccess.com/cdn-cgi/access/callback` as its redirect URI.
   Access signs members in with it, and WARP enrolls devices with it. The email address it
   gives must be the one on the member's Corral account, since **Only me** and **People**
   policies let a member in by that address. For VoidAuth to send the `groups` claim that a
   shared group needs, add `groups` to the login method's scopes.
2. In Gateway's traffic settings, turn on **Allow Secure Web Gateway to proxy traffic** for
   **TCP** and **UDP**.
3. In each device profile's **Split Tunnels**, send the cluster's Service range through WARP:
   the range Kubernetes gives Services their cluster addresses from, which
   `kubectl cluster-info dump | grep service-cluster-ip-range` shows, such as `10.96.0.0/12`. In
   **Include** mode, add the range. In **Exclude** mode, the default list holds `10.0.0.0/8`,
   which contains a range such as `10.96.0.0/12`. Replace that entry with the parts of it outside
   the range, for `10.96.0.0/12` these: `10.0.0.0/10`, `10.64.0.0/11`, `10.112.0.0/12` and
   `10.128.0.0/9`.
4. In **Device enrollment permissions**, add a rule that lets your members enroll, such as one
   that includes their email addresses.
5. Add Gateway network policies that keep each member to their own sandboxes: a **Block** policy
   whose **Destination IP** is in the Service range, and above it, for each private address, an
   **Allow** policy whose **Destination IP** is that address and whose **User Email** is its
   member's.
   Gateway applies the first network policy that matches. Each route names its tunnel,
   `corral-<sandbox id>`, and the sandbox id starts with the member's handle unless it is an
   older `sbx-` id.

### What a member does

A public hostname needs only a browser. `corral expose 8080` prints `https://bob.example.com`,
and Access asks the visitor to sign in before an **Only me** or **People** hostname opens. To
reach a private address, a member takes these steps:

1. Install [WARP](https://developers.cloudflare.com/cloudflare-one/team-and-resources/devices/cloudflare-one-client/)
   on the device.
2. In WARP, log in to Cloudflare Zero Trust with the team name the admin gives, and sign in
   when it asks.
3. Connect to `<address>:<port>`, as the sandbox's **Reach** card and `corral expose --private`
   show it, such as `psql -h 10.96.140.17 -p 5432`.

A program answers at the private address when it listens on every address, such as `0.0.0.0`,
not on `127.0.0.1` alone.

## Lockout behind a tunnel

Corral locks out a source address after 10 failed SSH connections in 5 minutes. The gate does
not speak the PROXY protocol, so a connection relayed by a TCP tunnel or proxy reaches it
from the relay's address. Every client behind the relay then shares one lockout, and 10
failures by anyone lock everyone out for 5 minutes.

`ssh.lockoutExemptNetworks` lists the networks such relays connect from, in CIDR notation.
Connections from them are never locked out; connections from anywhere else still are. Set it
when public SSH reaches the gate through a tunnel such as rathole, frp or an SSH
reverse tunnel, or through a TCP proxy, and leave it empty when clients connect directly.

Nothing replaces the lockout for exempt connections. The gate accepts public keys and
certificates only, which cannot be guessed, and tries at most 6 keys on each connection. A
lockout per account would let anyone lock a user out by failing as them, so there is none.

For example, a rathole server on a public host forwards port 48291 to a rathole client in the
cluster, which connects to the gate's Service. The server's `server.toml`:

```toml
[server]
bind_addr = "0.0.0.0:2333"

[server.services.corral-ssh]
token = "<a long random secret>"
bind_addr = "0.0.0.0:48291"
```

The client's `client.toml`, run in a pod in the cluster:

```toml
[client]
remote_addr = "tunnel.example.com:2333"

[client.services.corral-ssh]
token = "<the same secret>"
local_addr = "corral-gate.corral.svc.cluster.local:48291"
```

The client connects from its pod's address, which changes when the pod is replaced, so exempt
the pod network it runs in, here k3s's default:

```yaml
ssh:
  publicHost: tunnel.example.com
  lockoutExemptNetworks: [10.42.0.0/16]
```

LAN clients reaching the MetalLB address with `externalTrafficPolicy: Local` keep their own
addresses and stay locked out individually, as long as the LAN is outside the exempt networks.
Every pod in an exempt network is exempt too, sandboxes included; a narrower network, such as
the pod CIDR of the one node the client is pinned to, exempts less.

## Tests

- `deploy/helm/tools.sh <dir>` installs the pinned helm, kubeconform and helm-unittest.
- `deploy/helm/test.sh` lints the chart, checks the schema against `../schema-tests/` and the
  examples, checks that `helm template` refuses to generate keys, validates the rendered
  manifests against the Kubernetes schemas, checks the rendered config with
  `corral-server config check`, and runs the unit tests in `tests/`.
- `deploy/helm/e2e.sh` installs the chart into a kind cluster with agent-sandbox and walks
  through sign-in, SSH, port forwarding, sleep and wake; `deploy/helm/e2e.sh all` adds
  upgrade, uninstall and reinstall.

`just chart` and `just e2e-kind` run them; [docs/testing.md](../../../docs/testing.md) has the
rest.
