#!/usr/bin/env bash
# The Docker Compose install end to end: tests/e2e/compose.sh [smoke|all], or CORRAL_E2E_PART.
# smoke, the default, checks the stack comes up, sign-in, SSH, refusals, reach, the setup,
# corral-new, persistence across restarts, the console on lines and deletion. all adds, in the
# same stack, Herdr, the installer on a terminal, the corral command inside a sandbox, a gate
# restart that leaves every sandbox as it was, a Herdr line across a restart of its sandbox, and a
# slow wake.
# CORRAL_SERVER_IMAGE, CORRAL_SANDBOX_IMAGE and CORRAL_OVERLAY_IMAGE name prebuilt images; when
# unset, this checkout's are built (tests/checkout.sh). The stack, its networks and its ports are
# CORRAL_RUN_ID's, so runs with different ids share a Docker host.
set -euo pipefail

repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
source "$repo/tests/checkout.sh"
part=${1:-${CORRAL_E2E_PART:-smoke}}
if [[ "$part" != smoke && "$part" != all ]]; then
  echo "usage: tests/e2e/compose.sh [smoke|all]" >&2
  exit 2
fi
project=corral-e2e-$CORRAL_RUN_ID
# Its own network and ports, so a run never touches a real install on the same host.
sandbox_network=$project-sandboxes

started=$SECONDS
passed=0
work=

ok() {
  passed=$((passed + 1))
  echo "ok $passed - $*"
}

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

expect() {
  if [[ "$3" != "$2" ]]; then
    fail "$1: expected [$2], got [$3]"
  fi
}

hc_local() {
  HOME=$work/hc-home XDG_RUNTIME_DIR=$work/hc-run hc "$@"
}

remove_stack() {
  local container volumes volume
  for container in $(docker ps --all --quiet --filter "network=$sandbox_network"); do
    volumes=$(docker inspect --format '{{range .Mounts}}{{if eq .Type "volume"}}{{.Name}} {{end}}{{end}}' "$container")
    docker rm --force "$container" >/dev/null
    for volume in $volumes; do
      docker volume rm "$volume" >/dev/null
    done
  done
  (cd / && env -u COMPOSE_FILE -u COMPOSE_PROJECT_NAME \
    docker compose --project-name "$project" down --volumes --remove-orphans --timeout 5 >/dev/null 2>&1)
  docker network rm "$sandbox_network" "$sandbox_network-subnet" >/dev/null 2>&1 || true
}

cleanup() {
  local status=$?
  if [[ -n "$work" && -d "$work/hc-home" ]]; then
    hc_local server stop >/dev/null 2>&1 || true
  fi
  if ((status != 0)) && [[ -n "$work" ]]; then
    tail -n 60 "$work/run.log" >&2 2>/dev/null || true
    (cd "$work" && docker compose logs --no-color --tail 40 >&2 2>&1) || true
  fi
  remove_stack || true
  if [[ -n "$work" ]]; then
    rm -rf "$work"
  fi
  return "$status"
}
trap cleanup EXIT
trap 'echo "FAIL: line $LINENO: $BASH_COMMAND" >&2' ERR

tools=(docker ssh ssh-keygen curl jq)
if [[ "$part" == all ]]; then
  tools+=(hc cargo)
fi
for tool in "${tools[@]}"; do
  command -v "$tool" >/dev/null || fail "$tool is not on PATH"
done
remove_stack
http_port=$(corral_port 0)
ssh_port=$(corral_port 1)
forward_port=$(corral_port 2)
sandbox_api_port=$(corral_port 3)
reach_port=$(corral_port 4)
base=http://127.0.0.1:$http_port
work=$(mktemp -d "${TMPDIR:-/tmp}/corral-e2e.XXXXXX")
log=$work/run.log

"$repo/tests/images.sh" server sandbox overlay >>"$log" 2>&1
server_image=$CORRAL_SERVER_IMAGE
sandbox_image=$CORRAL_SANDBOX_IMAGE
overlay_image=$CORRAL_OVERLAY_IMAGE
ok "$part checks of run $CORRAL_RUN_ID, images: server $server_image, sandbox $sandbox_image, overlay $overlay_image"

# Corral makes the sandbox network when it is missing; made here as Corral makes it, with a subnet
# Docker's pool has free and the label that lets Corral pin sandboxes' addresses, its gateway is
# known first. Sandboxes reach the API through the host at that gateway, as they would through the
# host's LAN address in a real install.
docker network create "$sandbox_network-subnet" >/dev/null
sandbox_subnet=$(docker network inspect --format '{{(index .IPAM.Config 0).Subnet}}' "$sandbox_network-subnet")
docker network rm "$sandbox_network-subnet" >/dev/null
docker network create --subnet "$sandbox_subnet" --label app.kubernetes.io/managed-by=corral \
  --label corral.adamaq01.fr/pinned-subnet=true "$sandbox_network" >/dev/null
sandbox_gateway=$(docker network inspect --format '{{(index .IPAM.Config 0).Gateway}}' "$sandbox_network")

cp -R "$repo/deploy/compose/." "$work/"
cd "$work"
chmod 700 .
sed -e "s|^base_url = .*|base_url = \"$base\"\nsandbox_base_url = \"http://$sandbox_gateway:$sandbox_api_port\"|" \
  -e 's|^public_host = .*|public_host = "127.0.0.1"|' \
  "$repo/deploy/compose/config.toml" >config.toml
cat >>config.toml <<EOF
public_port = $ssh_port

[engine]
kind = "docker"
network = "$sandbox_network"
overlay_image = "$overlay_image"
host_address = "127.0.0.1"

[limits]
max_sandboxes_per_member = 2

[[catalog.images]]
key = "dev"
label = "Local build"
reference = "$sandbox_image"

[[catalog.sizes]]
key = "small"
label = "Small"
cpu_request = "500m"
cpu_limit = "2"
memory_request = "1Gi"
memory_limit = "4Gi"
home_size = "10Gi"

[[catalog.sizes]]
key = "roomy"
label = "Roomy"
cpu_request = "500m"
cpu_limit = "3"
memory_request = "1Gi"
memory_limit = "6Gi"
home_size = "20Gi"
EOF
cat >compose.e2e.yaml <<EOF
services:
  corral:
    image: $server_image
    ports: !override
      - "127.0.0.1:$http_port:8080"
      - "$sandbox_gateway:$sandbox_api_port:8080"
  gate:
    image: $server_image
    ports: !override
      - "127.0.0.1:$ssh_port:2222"
EOF
export COMPOSE_PROJECT_NAME=$project COMPOSE_FILE=compose.yaml:compose.e2e.yaml
ok "copied deploy/compose to a private directory and set base_url and public_host"

docker compose run --rm corral keys generate >.env 2>>"$log"
expect "keys generate" "CORRAL_SESSION_KEY CORRAL_SECRETS_KEY CORRAL_GATE_SECRET" "$(cut -d= -f1 .env | xargs)"
ok "docker compose run --rm corral keys generate > .env wrote the three keys"

ssh-keygen -q -t ed25519 -N '' -C corral -f ssh_host_key
ok "generated the gate's host key"

docker compose up -d --wait >>"$log" 2>&1
ok "docker compose up -d --wait: corral and the gate are healthy"

page=$(curl -sS --fail-with-body -D "$work/ui.headers" "$base/sandboxes/main")
[[ "$page" == *"<title>Corral</title>"* ]] || fail "GET /sandboxes/main is not the web UI: $page"
grep -qi "^content-security-policy: .*script-src 'self' 'sha256-" "$work/ui.headers" \
  || fail "the web UI's CSP allows no inline script: $(cat "$work/ui.headers")"
expect "GET /api/nope" '{"error":"not found"}' "$(curl -sS "$base/api/nope")"
ok "the image serves the web UI at a deep link with its CSP, and the API's JSON 404s"

admin_password=$(head -c 18 /dev/urandom | base64)
docker compose exec corral corral-server local-account create adam --admin <<<"$admin_password" >>"$log"
ok "docker compose exec corral corral-server local-account create adam --admin"

login() {
  jq -cn --arg u "$1" --arg p "$2" '{username: $u, password: $p}' \
    | curl -sS --fail-with-body -c "$work/$1.jar" -H 'Content-Type: application/json' \
      --data @- "$base/auth/local/login" >/dev/null
}

api() {
  local args=(-sS --fail-with-body -X "$2" -b "$work/$1.jar" -H 'Content-Type: application/json')
  if (($# > 3)); then
    args+=(--data "$4")
  fi
  curl "${args[@]}" "$base/$3"
}

http_status() {
  curl -sS -o /dev/null -w '%{http_code}' -X "$2" -b "$work/$1.jar" "$base/$3"
}

add_key() {
  api "$1" POST api/keys "$(jq -cn --arg k "$(cat "keys/$1.pub")" '{label: "e2e", publicKey: $k}')" >/dev/null
}

expect "GET /auth/providers" local "$(curl -sS --fail-with-body "$base/auth/providers" | jq -r '.[].id')"
login adam "$admin_password"
expect "GET /api/me" "adam admin" "$(api adam GET api/me | jq -r '"\(.handle) \(.role)"')"
ok "adam logs in with POST /auth/local/login"

mkdir -m 700 keys
for name in adam bob stranger; do
  ssh-keygen -q -t ed25519 -N '' -C "$name" -f "keys/$name"
done
add_key adam
expect "sandbox ssh username" "main.adam" \
  "$(api adam POST api/sandboxes '{"name":"main"}' | jq -r .ssh.username)"
adam_container=$(docker ps --format '{{.Names}}' --filter "network=$sandbox_network" \
  --filter label=corral.adamaq01.fr/owner=adam)
[[ -n "$adam_container" ]] || fail "no container for adam's sandbox on $sandbox_network"
adam_home=$(docker inspect --format '{{range .Mounts}}{{.Name}}{{end}}' "$adam_container")
ok "adam registered a key and created sandbox main ($adam_container)"

echo "[127.0.0.1]:$ssh_port $(cut -d' ' -f1,2 ssh_host_key.pub)" >known_hosts
cat >ssh_config <<EOF
Host corral-e2e
  HostName 127.0.0.1
  Port $ssh_port
  IdentitiesOnly yes
  IdentityAgent none
  BatchMode yes
  PreferredAuthentications publickey
  UserKnownHostsFile $work/known_hosts
  StrictHostKeyChecking yes
  ConnectTimeout 10
  LogLevel ERROR
EOF
as() {
  ssh -n -F "$work/ssh_config" -i "$work/keys/$1" "$2@corral-e2e" "$3"
}

refused() {
  local output
  if output=$(as "$1" "$2" true 2>&1); then
    fail "$2 let $1's key in"
  fi
  [[ "$output" == *"Permission denied"* ]] || fail "$2 with $1's key: unexpected error: $output"
}

# A connection that reaches no sandbox: within 5 seconds, exit status 1, and $3 on stderr.
told() {
  local output status began=$SECONDS
  output=$(as "$1" "$2" true 2>&1) && status=0 || status=$?
  expect "the exit status of $2 with $1's key" 1 "$status"
  [[ "$output" == "corral: $3"* ]] || fail "$2 with $1's key: expected [corral: $3...], got [$output]"
  ((SECONDS - began <= 5)) || fail "$2 with $1's key took $((SECONDS - began))s to be told why"
}

expect "ssh -n main.adam id -un" sandbox "$(as adam main.adam "id -un")"
as adam main.adam 'echo adam >~/owner'
ok "ssh -n main.adam@127.0.0.1 -p $ssh_port runs as sandbox, the gate's host key pinned"

expect "bytes from ssh -n main.adam with a 200 kB output" 200000 \
  "$(as adam main.adam 'head -c 200000 /dev/zero | tr "\0" a' | wc -c | xargs)"
ok "a one-shot command's 200 kB output arrives whole with stdin closed"

printf '#!/bin/sh\ntouch "%s/asked"\necho guess\n' "$work" >askpass
chmod 700 askpass
if output=$(SSH_ASKPASS=$work/askpass SSH_ASKPASS_REQUIRE=force ssh -F ssh_config -o BatchMode=no \
  -o PreferredAuthentications=password,keyboard-interactive -o NumberOfPasswordPrompts=1 \
  main.adam@corral-e2e true 2>&1 </dev/null); then
  fail "a password login was let in"
fi
[[ "$output" == *"Permission denied (publickey)"* ]] || fail "password login: unexpected error: $output"
[[ ! -e asked ]] || fail "ssh asked for a password"
ok "password and keyboard-interactive logins are not offered"

refused stranger main.adam
ok "an unregistered key is refused"

expect "ssh scratch.adam before scratch exists" sandbox "$(as adam scratch.adam "id -un")"
expect "scratch's image and size" "dev small" \
  "$(api adam GET api/sandboxes/scratch | jq -r '"\(.image) \(.size)"')"
ok "ssh scratch.adam made sandbox scratch from adam's defaults, then opened it"

expect "ssh ssh://main.adam@corral-e2e:$ssh_port" sandbox \
  "$(ssh -n -F ssh_config -i keys/adam "ssh://main.adam@corral-e2e:$ssh_port" 'id -un')"
ok "an ssh:// URI takes main.adam as written, as hc machine add passes it"

refused adam adam+main
told adam Scratch_2.adam 'sandbox name "Scratch_2" must match [a-z0-9-]{1,32}'
ok "adam+main is refused, and an invalid sandbox name is told why"

told adam extra.adam "cannot make sandbox extra: at most 2 sandboxes per user"
expect "adam's sandboxes at his limit" "main scratch" \
  "$(api adam GET api/sandboxes | jq -r '.[].name' | xargs)"
ok "ssh extra.adam past adam's limit is told why at once and makes nothing"
api adam DELETE api/sandboxes/scratch >/dev/null

bob_password=$(head -c 18 /dev/urandom | base64)
api adam POST auth/local/accounts \
  "$(jq -cn --arg p "$bob_password" '{username: "bob", password: $p, role: "member"}')" >/dev/null
login bob "$bob_password"
add_key bob
api bob POST api/sandboxes '{"name":"main"}' >/dev/null
bob_home=$(docker inspect --format '{{range .Mounts}}{{.Name}}{{end}}' \
  "$(docker ps --quiet --filter "network=$sandbox_network" --filter label=corral.adamaq01.fr/owner=bob)")
expect "ssh main.bob id -un" sandbox "$(as bob main.bob "id -un")"
expect "bob's home" none "$(as bob main.bob 'cat ~/owner 2>/dev/null || echo none')"
ok "bob, added with the admin API, reaches his own sandbox and home"

refused adam main.bob
ok "adam's key is refused for main.bob"

if [[ "$part" == all ]]; then
  mkdir -m 700 hc-home hc-run
  # ssh reads ~/.ssh/config from the passwd home, not $HOME, so hc gets the e2e's ssh command.
  hc_local machine add --name e2e --install \
    --via "ssh -F $work/ssh_config -i $work/keys/adam main.adam@corral-e2e" >>"$log"
  expect "hc exec --on e2e echo ok" ok "$(hc_local exec --on e2e echo ok)"
  hc_local server stop >>"$log"
  ok "hc machine add over the gate, then hc exec --on e2e echo ok prints ok"
fi

as adam main.adam 'nohup node -e "require(\"http\").createServer((q, r) => r.end(\"forwarded\")).listen(8000, \"127.0.0.1\")" </dev/null >/dev/null 2>&1 &'
inside=
for _ in $(seq 50); do
  inside=$(as adam main.adam 'curl -s http://127.0.0.1:8000/') && break
  sleep 0.2
done
expect "the server inside the sandbox" forwarded "$inside"
ssh -F ssh_config -i keys/adam -o ExitOnForwardFailure=yes -N \
  -L "127.0.0.1:$forward_port:127.0.0.1:8000" main.adam@corral-e2e &
forward=$!
body=
for _ in $(seq 50); do
  body=$(curl -s "http://127.0.0.1:$forward_port/") && break
  sleep 0.2
done
kill "$forward" 2>/dev/null || true
wait "$forward" 2>/dev/null || true
expect "ssh -L" forwarded "$body"
ok "ssh -L $forward_port:127.0.0.1:8000 reaches a server inside the sandbox"

api adam PUT api/admin/settings/reach '{"enabled":true}' >/dev/null
asked=$(jq -cn --argjson n "$reach_port" '{ports: [{number: $n, protocol: "tcp"}]}')
expect "main's reach once asked for" "true true" \
  "$(api adam PUT api/sandboxes/main/reach "$asked" | jq -r '.reach | "\(.stale) \(.pending)"')"
api adam POST api/sandboxes/main/restart >/dev/null
expect "main's reach after a restart" "127.0.0.1 $reach_port/tcp false" \
  "$(api adam GET api/sandboxes/main \
    | jq -r '.reach | "\(.address) \(.ports | map("\(.number)/\(.protocol)") | join(" ")) \(.stale)"')"
as adam main.adam "nohup node -e 'require(\"http\").createServer((q, r) => r.end(\"reached\")).listen($reach_port, \"0.0.0.0\")' </dev/null >/dev/null 2>&1 &"
body=
for _ in $(seq 50); do
  body=$(curl -s -m 5 "http://127.0.0.1:$reach_port/") && break
  sleep 0.2
done
expect "curl on main's address" reached "$body"
# Offered, reach is a step of the installer, which the installer check below does not take.
api adam PUT api/admin/settings/reach '{}' >/dev/null
ok "main asked for $reach_port/tcp through the API, and after a restart the host reaches a server in it at 127.0.0.1:$reach_port, the address Corral gives"

corral_ip=$(docker inspect --format \
  "{{(index .NetworkSettings.Networks \"${project}_corral\").IPAddress}}" "$project-corral-1")
codes=
for url in http://corral:8081/healthz "http://$corral_ip:8081/healthz" "http://$corral_ip:8080/healthz"; do
  code=$(as adam main.adam "curl -s -m 5 -o /dev/null $url; echo \$?")
  [[ "$code" =~ ^[0-9]+$ && "$code" != 0 ]] || fail "from the sandbox, $url answered (curl exit [$code])"
  codes+=" $code"
done
ok "from the sandbox, Corral is unreachable by name and at $corral_ip (curl exits:$codes)"

api adam POST api/sandboxes/main/sleep >/dev/null
expect "container after sleep" exited "$(docker inspect --format '{{.State.Status}}' "$adam_container")"
expect "state after sleep" sleeping "$(api adam GET api/sandboxes/main | jq -r .state)"
token="e2e-$(head -c 12 /dev/urandom | base64 | tr -d '/+=')"
entry() {
  jq -cn --arg kind "$1" --arg target "$2" --argjson secret "$3" --argjson template "$4" \
    --argjson new "$5" --arg value "$6" \
    '{kind: $kind, target: $target, secret: $secret, template: $template, applyToNew: $new,
      value: {text: $value}}'
}
attach() {
  local id
  id=$(api adam POST api/setup "$(entry "$@")" | jq -r .id)
  [[ "$id" != null ]] || fail "creating $2 was refused"
  api adam PUT "api/sandboxes/main/setup/$id" >/dev/null
  echo "$id"
}
attach variable E2E_PLAIN false false false plain-value >/dev/null
token_id=$(attach variable E2E_TOKEN true false true "$token")
attach file .e2e/plain.txt false false false "plain file" >/dev/null
attach file .e2e/secret.key true false false "secret-key-$token" >/dev/null
attach file .e2e/config.toml false true false 'token = "{{ E2E_TOKEN }}"' >/dev/null
api adam PUT "api/sandboxes/main/setup/$token_id/override" \
  "$(jq -cn --arg v "$token-main" '{text: $v}')" >/dev/null
listed=$(api adam GET api/setup)
expect "GET /api/setup" "E2E_PLAIN E2E_TOKEN .e2e/config.toml .e2e/plain.txt .e2e/secret.key" \
  "$(jq -r '.[].target' <<<"$listed" | xargs)"
expect "the secret variable as listed" "masked $((${#token})) e2e-" \
  "$(jq -r '.[] | select(.target == "E2E_TOKEN") | "\(.value.shown) \(.value.length) \(.value.head)"' <<<"$listed")"
attached=$(api adam GET api/sandboxes/main/setup)
[[ "$listed$attached" != *"$token"* ]] || fail "the API returned a secret value"
ok "a plain and a secret variable, a plain, a secret and a template file attached to main as it slept"

woke_at=$SECONDS
expect "after the wake" "plain-value $token-main adam" \
  "$(as adam main.adam 'echo "$E2E_PLAIN $E2E_TOKEN $(cat ~/owner)"')"
ok "the variables reached SSH on the wake ($((SECONDS - woke_at))s), main's own value in place of the shared one, home kept"

files() {
  as adam main.adam 'cd ~/.e2e && for f in plain.txt secret.key config.toml; do
    echo "$f $(stat -c "%a %U" "$f") $(cat "$f")"; done'
}
expect "the files in main's home" "plain.txt 644 sandbox plain file
secret.key 600 sandbox secret-key-$token
config.toml 600 sandbox token = \"$token-main\"" "$(files)"
ok "the files are in main's home, the secret one and the template that takes a secret 0600"

api adam POST api/sandboxes '{"name":"other"}' >/dev/null
expect "the shared value in other" "$token" "$(as adam other.adam 'printenv E2E_TOKEN')"
expect "what other has of the rest" "unset absent" \
  "$(as adam other.adam 'echo "${E2E_PLAIN:-unset} $(test -e ~/.e2e && echo present || echo absent)"')"
api adam DELETE api/sandboxes/other >/dev/null
ok "a new sandbox gets the entry that applies to new sandboxes, with the shared value: the override is main's alone"

if [[ "$part" == all ]]; then
  # A person on a terminal, driven through a real pty and read with a terminal emulator.
  CORRAL_E2E_SSH_CONFIG=$work/ssh_config CORRAL_E2E_SSH_KEY=$work/keys/adam \
    CORRAL_E2E_LOBBY_LOGIN=lobby.adam@corral-e2e \
    cargo test --quiet --manifest-path "$repo/Cargo.toml" --all-features \
    --package corral-frontdoor-gate --test stack >>"$log" 2>&1 \
    || fail "the installer on a terminal: $(tail -n 40 "$log")"
  expect "lobby's size and entries" "roomy E2E_PLAIN E2E_TOKEN" \
    "$(api adam GET api/sandboxes/lobby | jq -r .size) $(api adam GET api/sandboxes/lobby/setup \
      | jq -r '[.[].entry.target] | join(" ")')"
  api adam DELETE api/sandboxes/lobby >/dev/null
  ok "ssh lobby.adam on a terminal: the installer made it roomy with E2E_PLAIN, and its shell showed corral status and the variable"
fi

made=$(ssh -F ssh_config -i keys/adam script.adam@corral-e2e corral-new \
  <<<'{"size": "roomy", "setup": ["E2E_PLAIN"]}')
expect "corral-new's output" "script script.adam dev roomy E2E_PLAIN" \
  "$(jq -r '"\(.name) \(.sshUsername) \(.image) \(.size) \([.setup[].name] | join(" "))"' <<<"$made")"
expect "E2E_PLAIN in script" plain-value "$(as adam script.adam 'printenv E2E_PLAIN')"
if out=$(ssh -F ssh_config -i keys/adam main.adam@corral-e2e corral-new <<<'{}' 2>&1); then
  fail "corral-new made main again: $out"
fi
expect "corral-new on main" "sandbox main exists already" "$(jq -r .error <<<"$out")"
api adam DELETE api/sandboxes/script >/dev/null
ok "corral-new made script from a JSON spec on stdin, and refuses main, which exists"

if docker compose logs --no-color 2>&1 | grep -qF "$token"; then
  fail "a secret value appears in the service logs"
fi
ok "no secret value is in either service's logs"

bob_id=$(api adam GET api/admin/users | jq -r '.[] | select(.handle == "bob") | .id')
expect "bob's status once disabled" disabled \
  "$(api adam POST "api/admin/users/$bob_id/disable" | jq -r .status)"
told bob main.bob "this account is disabled"
expect "disabled bob's GET /api/me" 403 "$(http_status bob GET api/me)"
ok "a disabled user is told why over SSH, and refused by the API"

docker compose restart corral >>"$log" 2>&1
docker compose up -d --wait >>"$log" 2>&1
login adam "$admin_password"
expect "keys after the restart" 1 "$(api adam GET api/keys | jq length)"
expect "sandboxes after the restart" main "$(api adam GET api/sandboxes | jq -r '.[].name')"
expect "entries after the restart" 5 "$(api adam GET api/setup | jq length)"
expect "ssh after the restart" sandbox "$(as adam main.adam "id -un")"
api adam POST api/sandboxes/main/restart >/dev/null
expect "the variable after an API restart" "$token-main" "$(as adam main.adam 'printenv E2E_TOKEN')"
expect "the files after an API restart" "plain.txt 644 sandbox plain file
secret.key 600 sandbox secret-key-$token
config.toml 600 sandbox token = \"$token-main\"" "$(files)"
ok "after docker compose restart corral, the user, key, sandbox and setup persist, and a restart delivers it"

# The console ends at the end of its input, so its input stays open until q.
mkfifo console.in
timeout 120 ssh -F ssh_config -i keys/adam adam@corral-e2e corral-console <console.in >console.out 2>&1 &
console=$!
exec 3>console.in
shown() {
  local waited=0
  until grep -qE "$1" console.out; do
    ((waited < 30)) || fail "the console did not show [$1]: $(cat -v console.out)"
    sleep 1
    waited=$((waited + 1))
  done
}
shown '1\) main +running'
printf 's 1\n' >&3
shown 'main is going to sleep\.'
expect "main after s 1 in the console" sleeping "$(api adam GET api/sandboxes/main | jq -r .state)"
printf 'q\n' >&3
exited=0
wait "$console" || exited=$?
exec 3>&-
expect "the console's exit status after q" 0 "$exited"
api adam POST api/sandboxes/main/wake >/dev/null
expect "main after a wake" running "$(api adam GET api/sandboxes/main | jq -r .state)"
ok "corral-console on lines listed main, put it to sleep with s 1, and q left with status 0"

if [[ "$part" == all ]]; then
  started_at() {
    docker inspect --format '{{.State.StartedAt}}' "$adam_container"
  }

  until_state() {
    local waited=0
    while [[ "$(api adam GET api/sandboxes/main | jq -r .state)" != "$1" ]]; do
      ((waited < 60)) || fail "main was not $1 after 60s"
      sleep 1
      waited=$((waited + 1))
    done
  }

  out=$(as adam main.adam 'corral status')
  [[ "$out" == *"Sandbox     main.adam"*"State       running"* ]] || fail "corral status: $out"
  ok "corral status inside main shows main.adam running"

  before=$(started_at)
  out=$(as adam main.adam 'corral restart' 2>&1 || true)
  [[ "$out" == "Corral accepted the restart of main."* ]] || fail "corral restart: $out"
  waited=0
  while [[ "$(started_at)" == "$before" || "$(api adam GET api/sandboxes/main | jq -r .state)" != running ]]; do
    ((waited < 60)) || fail "main did not come back within 60s of corral restart"
    sleep 1
    waited=$((waited + 1))
  done
  expect "ssh after corral restart" "sandbox $token-main" "$(as adam main.adam 'echo "$(id -un) $E2E_TOKEN"')"
  ok "corral restart inside main was accepted, and main came back (${waited}s)"

  out=$(as adam main.adam 'corral sleep' 2>&1 || true)
  [[ "$out" == "main goes to sleep now"* ]] || fail "corral sleep: $out"
  until_state sleeping
  expect "container after corral sleep" exited "$(docker inspect --format '{{.State.Status}}' "$adam_container")"
  ok "corral sleep inside main was accepted, and main went to sleep"

  out=$(as adam main.adam 'corral delete 2>&1; echo "exit $?"')
  [[ "$out" == *"To go ahead, run: corral delete --confirm main"*"exit 1" ]] || fail "corral delete: $out"
  out=$(as adam main.adam 'corral delete --confirm main 2>&1; echo "exit $?"')
  [[ "$out" == *"deleting a sandbox from inside it is off"*"exit 1" ]] \
    || fail "corral delete --confirm while off: $out"
  expect "deleteAt while off" null "$(api adam GET api/sandboxes/main | jq -r .deleteAt)"
  ok "corral delete asks for --confirm, then is refused while adam's profile has it off"

  api adam PUT api/me/delete-from-inside '{"enabled":true}' >/dev/null
  out=$(as adam main.adam 'corral delete --confirm main' 2>&1 || true)
  [[ "$out" == "main goes to sleep now and is deleted at "*"cancel the deletion on its page: $base/sandboxes/main" ]] \
    || fail "corral delete --confirm main: $out"
  until_state sleeping
  delete_at=$(api adam GET api/sandboxes/main | jq -r .deleteAt)
  [[ "$delete_at" != null ]] || fail "no deleteAt after corral delete"
  told adam main.adam "sandbox main is to be deleted at"
  expect "container while scheduled" exited "$(docker inspect --format '{{.State.Status}}' "$adam_container")"
  ok "with it on, corral delete --confirm main stopped main and scheduled its deletion for $delete_at"

  docker compose restart corral >>"$log" 2>&1
  docker compose up -d --wait >>"$log" 2>&1
  login adam "$admin_password"
  expect "deleteAt after a restart of corral" "$delete_at" "$(api adam GET api/sandboxes/main | jq -r .deleteAt)"
  expect "cancel the deletion" 204 "$(http_status adam DELETE api/sandboxes/main/deletion)"
  expect "deleteAt after the cancel" null "$(api adam GET api/sandboxes/main | jq -r .deleteAt)"
  expect "ssh after the cancel" "sandbox adam" "$(as adam main.adam 'echo "$(id -un) $(cat ~/owner)"')"
  ok "the schedule outlived a restart of corral; cancelling it through the API kept main and its home"
fi

docker compose restart gate >>"$log" 2>&1
docker compose up -d --wait >>"$log" 2>&1
expect "ssh after a gate restart" sandbox "$(as adam main.adam "id -un")"
ok "after docker compose restart gate, the pinned host key still matches"

if [[ "$part" == all ]]; then
  CORRAL_E2E_URL=$base CORRAL_E2E_ADMIN_PASSWORD=$admin_password CORRAL_E2E_COMPOSE_DIR=$work \
    cargo test --quiet --manifest-path "$repo/Cargo.toml" --all-features \
    --package corral-frontdoor-gate --test stack >>"$log" 2>&1 \
    || fail "a gate restart with a sandbox asleep: $(tail -n 40 "$log")"
  ok "a gate restart left a sleeping sandbox asleep and a running one running for a minute"

  CORRAL_E2E_URL=$base CORRAL_E2E_ADMIN_PASSWORD=$admin_password CORRAL_E2E_COMPOSE_DIR=$work \
    CORRAL_E2E_SSH_CONFIG=$work/ssh_config CORRAL_E2E_SSH_KEY=$work/keys/adam \
    cargo test --quiet --manifest-path "$repo/Cargo.toml" --all-features \
    --package corral-frontdoor-gate --test stack a_herdr_line_survives_its_sandbox_being_replaced \
    >>"$log" 2>&1 || fail "a Herdr line across a restart of its sandbox: $(tail -n 40 "$log")"
  ok "a Herdr line to a sandbox restarted through the API reached it again over the same line"

  # A wake deadline a slow wake can exceed. The bind mount follows config.toml's inode, so it is
  # rewritten in place.
  awk '{ print } /^public_port = / { print "wake_deadline_secs = 2" }' config.toml >config.new
  cat config.new >config.toml
  docker compose restart corral >>"$log" 2>&1
  docker compose up -d --wait >>"$log" 2>&1
  login adam "$admin_password"
  # Starved of CPU, main cannot wake within the deadline; the gate waits on, counting the seconds on
  # a terminal.
  api adam POST api/sandboxes/main/sleep >/dev/null
  cpus=$(docker inspect --format '{{.HostConfig.NanoCpus}}' "$adam_container")
  # Throttled while stopped: the sandbox is ready within milliseconds of starting, before a limit set
  # once it runs would bite.
  docker update --cpus 0.01 "$adam_container" >/dev/null
  woke_at=$SECONDS
  # Input stays open until the shell answers: a pty session ends at the end of its input.
  { printf 'id -un; exit\n'; sleep 15; } | ssh -tt -F ssh_config -i keys/adam main.adam@corral-e2e >slow-login.out 2>&1 &
  slow_login=$!
  sleep 6
  docker update --cpus "$(awk -v n="$cpus" 'BEGIN { print n / 1e9 }')" "$adam_container" >/dev/null
  wait "$slow_login" || true
  took=$((SECONDS - woke_at))
  # The terminal's control sequences share the answer's line.
  tr -d '\r' <slow-login.out | grep -q "sandbox$" || fail "ssh into the slow sandbox: $(cat -v slow-login.out)"
  grep -q "Waking main\.\.\. [0-9]* s" slow-login.out || fail "no progress line: $(cat -v slow-login.out)"
  ((took >= 2)) || fail "ssh got in after ${took}s, within the wake deadline"
  ok "a wake past the deadline: the gate waits on with a progress line, and gets in once main is up (${took}s)"

  # Herdr's line to a machine stays open, talks every 3 s, and redials at once when it drops.
  api adam POST api/sandboxes '{"name":"herdr"}' >/dev/null
  herdr=$(docker ps --format '{{.Names}}' --filter "network=$sandbox_network" \
    --filter label=corral.adamaq01.fr/sandbox=herdr)
  herdr_home=$(docker inspect --format '{{range .Mounts}}{{.Name}}{{end}}' "$herdr")
  state() {
    docker inspect --format '{{.State.Status}}' "$herdr"
  }
  hc_local machine add --name herdr \
    --via "ssh -F $work/ssh_config -i $work/keys/adam herdr.adam@corral-e2e" >>"$log"
  machine_state() {
    hc_local machine ls --json | jq -r '(.machines? // .)[] | select(.name == "herdr") | .state'
  }
  # Once added, Herdr dials the machine again and holds that line.
  connects() {
    for _ in $(seq 30); do
      [[ "$(machine_state)" == connected ]] && return
      sleep 1
    done
    fail "the Herdr machine herdr $1 is $(machine_state): $(hc_local machine ls --json)"
  }
  connects "once added"
  ok "created sandbox herdr, and Herdr holds a line to it"

  api adam POST api/sandboxes/herdr/sleep >/dev/null
  expect "herdr once put to sleep under a Herdr line" exited "$(state)"
  sleep 20
  expect "herdr 20 s after it went to sleep under a Herdr line" exited "$(state)"
  expect "the Herdr machine herdr while it sleeps" connected "$(machine_state)"
  expect "Herdr's terminals on herdr while it sleeps" 0 \
    "$(hc_local ls --json | jq '[.terminals[] | select(.address | startswith("herdr/"))] | length')"
  ok "Herdr stays connected to sleeping herdr, shows no terminals, and neither redials nor wakes it"

  hc_local run --on herdr --bg --name woke sleep 60 >>"$log"
  expect "herdr after hc run --on herdr" running "$(state)"
  expect "hc exec --on herdr once woken" ok "$(hc_local exec --on herdr echo ok)"
  expect "the terminal hc run started on herdr" live \
    "$(hc_local ls --json | jq -r '.terminals[] | select(.name == "woke") | .state')"
  ok "hc run --on herdr woke herdr through the same line and runs there"

  hc_local kill herdr/woke >>"$log" 2>&1 || true
  api adam POST api/sandboxes/herdr/sleep >/dev/null
  docker compose restart gate >>"$log" 2>&1
  docker compose up -d --wait >>"$log" 2>&1
  connects "after the gate restarted"
  sleep 10
  expect "herdr after the gate restarted under Herdr" exited "$(state)"
  expect "hc exec --on herdr after the gate restarted" ok "$(hc_local exec --on herdr echo ok)"
  hc_local server stop >>"$log"
  ok "put to sleep again, herdr stays asleep across a gate restart that reconnects Herdr, and wakes on use"
fi

api adam POST "api/admin/users/$bob_id/enable" >/dev/null
login bob "$bob_password"
api bob POST api/setup "$(entry variable BOB_TOKEN true false true bob-secret)" >/dev/null
expect "bob's sandboxes, keys and setup" "1 1 1" "$(for listing in sandboxes keys setup; do
  api bob GET "api/$listing" | jq length; done | xargs)"
api adam DELETE "api/admin/users/$bob_id" >/dev/null
expect "bob's containers after deleting bob" "" \
  "$(docker ps --all --quiet --filter "network=$sandbox_network" --filter label=corral.adamaq01.fr/owner=bob)"
if docker volume inspect "$bob_home" >/dev/null 2>&1; then
  fail "$bob_home survived deleting bob"
fi
refused bob main.bob
expect "deleted bob's GET /api/me" 403 "$(http_status bob GET api/me)"
expect "bob in the user list" "" "$(api adam GET api/admin/users | jq -r '.[] | select(.handle == "bob") | .id')"
ok "deleting bob removed his container and home, and his key is refused over SSH"

api adam POST auth/local/accounts \
  "$(jq -cn --arg p "$bob_password" '{username: "bob", password: $p, role: "member"}')" >/dev/null
login bob "$bob_password"
expect "the new bob's sandboxes, keys and setup" "0 0 0" "$(for listing in sandboxes keys setup; do
  api bob GET "api/$listing" | jq length; done | xargs)"
new_bob_id=$(api adam GET api/admin/users | jq -r '.[] | select(.handle == "bob") | .id')
[[ -n "$new_bob_id" && "$new_bob_id" != "$bob_id" ]] || fail "the new bob reused id [$new_bob_id]"
refused bob main.bob
ok "recreating the local account bob gives a new, empty user"

# Last of the logins: failures from one address hold back every account's until Corral restarts.
for _ in 1 2 3 4 5; do
  expect "a wrong password" 403 "$(curl -sS -o /dev/null -w '%{http_code}' -H 'Content-Type: application/json' \
    --data '{"username":"adam","password":"not the password"}' "$base/auth/local/login")"
done
expect "the right password after 5 wrong ones" 429 "$(jq -cn --arg p "$admin_password" \
  '{username: "adam", password: $p}' | curl -sS -o /dev/null -w '%{http_code}' \
  -H 'Content-Type: application/json' --data @- "$base/auth/local/login")"
ok "after 5 wrong passwords, POST /auth/local/login answers 429 even to the right one"

api adam DELETE api/sandboxes/main >/dev/null
homes=("$adam_home")
if [[ "$part" == all ]]; then
  api adam DELETE api/sandboxes/herdr >/dev/null
  homes+=("$herdr_home")
fi
expect "sandbox containers after the deletes" "" \
  "$(docker ps --all --quiet --filter "network=$sandbox_network" --filter label=app.kubernetes.io/managed-by=corral)"
for volume in "${homes[@]}"; do
  if docker volume inspect "$volume" >/dev/null 2>&1; then
    fail "$volume survived its sandbox's delete"
  fi
done
ok "deleting the sandboxes through the API removed their containers and homes"

docker compose down --volumes >>"$log" 2>&1
expect "project containers after down" "" \
  "$(docker ps --all --quiet --filter "label=com.docker.compose.project=$project")"
ok "docker compose down --volumes removed the stack"

echo "e2e $part: $passed checks passed in $((SECONDS - started))s"
