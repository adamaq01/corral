#!/usr/bin/env bash
# Starts base images the way the Docker engine starts a sandbox, with the overlay as an image
# mount, and checks each is a whole Corral sandbox over SSH, reached the way the gate reaches it:
# the overlay's corral-sshd, run by an exec as the sandbox user.
# CORRAL_OVERLAY_IMAGE names a prebuilt overlay; when unset, this checkout's is built
# (tests/checkout.sh). Its containers, volume and images are named after CORRAL_RUN_ID.
# CORRAL_OVERLAY_TEST_BASES lists the base images, space-separated, to check instead of the default.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd "$here/../.." && pwd)
source "$repo/tests/checkout.sh"
overlay=$CORRAL_OVERLAY_IMAGE
read -r -a bases <<<"${CORRAL_OVERLAY_TEST_BASES:-ubuntu:24.04 debian:trixie-slim alpine:3.24 gcr.io/distroless/static-debian13}"
prefix=corral-overlay-test-$CORRAL_RUN_ID
volume=$prefix-home
server=$prefix-sandbox
connector=$prefix-connector
baked=$prefix-baked:test
groups=$prefix-groups:test
with_git=$prefix-git:test
work=$(mktemp -d "${TMPDIR:-/tmp}/corral-overlay-test.XXXXXX")

remove_resources() {
  docker rm --force "$connector" "$server" >/dev/null 2>&1 || true
  docker volume rm "$volume" >/dev/null 2>&1 || true
  docker rmi "$baked" "$groups" "$with_git" >/dev/null 2>&1 || true
}
trap 'remove_resources; rm -rf "$work"' EXIT
trap 'echo "FAIL: line $LINENO: $BASH_COMMAND" >&2' ERR
remove_resources

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

base=
installs_skill="corral-init: installs the corral skill at ~/.claude/skills/corral/SKILL.md and ~/.agents/skills/corral/SKILL.md"
check() {
  if [[ "$3" != "$2" ]]; then
    fail "$base: $1: expected [$2], got [$3]"
  fi
  echo "ok - $base: $1"
}

"$repo/tests/images.sh" overlay

# What the gate does for each connection: a fresh key, and corral-sshd run with its public half.
ssh-keygen -q -t ed25519 -N '' -C gate -f "$work/key"
public_key=$(cut -d' ' -f1,2 "$work/key.pub")
# The session variables, as the engine writes them before each start: the SetEnv line $1.
write_session_env() {
  local file=$work/session/etc/corral/sshd_env.conf
  mkdir -p "${file%/*}"
  rm -f "$file"
  echo "$1" >"$file"
  chmod 0400 "$file"
}
write_session_env 'SetEnv "FOO_TOKEN=bar"'

ssh_options=(-F /dev/null -i "$work/key" -o BatchMode=yes -o IdentitiesOnly=yes
  -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR
  -o "ProxyCommand=docker exec -i -u 1000 $server /opt/corral/libexec/corral-sshd '$public_key'")

ssh_run() {
  ssh "${ssh_options[@]}" sandbox@sandbox "$@"
}

interactive_login() {
  printf 'echo "shell=$SHELL"; exit\n' | ssh -tt "${ssh_options[@]}" sandbox@sandbox 2>/dev/null |
    tr -d '\r'
}

# The home files the engine stages, as corral-init reads them: "<key> <mode> <path>" lines on
# stdin, key 0 holding $1, key 1 holding $2 or "plain", and key 2 "blocked".
stage_home_files() {
  local dir=$work/home-files/etc/corral/home-files
  rm -rf "$work/home-files" && mkdir -p "$dir"
  cat >"$dir/manifest"
  printf "%s" "$1" >"$dir/0"
  printf "%s" "${2:-plain}" >"$dir/1"
  printf "blocked" >"$dir/2"
  chmod 0700 "$dir" && chmod 0600 "$dir"/*
  tar -C "$work/home-files" --owner=1000 --group=1000 --numeric-owner \
    -cf "$work/home-files.tar" etc/corral/home-files
}

# As the Docker engine makes and starts a sandbox's container from the image $1, with any more
# options to docker create after it.
start_server() {
  local image=$1
  shift
  docker create --name "$server" --network none --user 0 \
    --mount "type=volume,source=$volume,target=/home/sandbox" \
    --mount "type=image,source=$overlay,target=/opt/corral" \
    --tmpfs /run/corral:mode=0755 "$@" \
    --entrypoint /opt/corral/bin/tini "$image" -- /opt/corral/bin/corral-init docker >/dev/null
  tar -C "$work/session" --owner=1000 --group=1000 --numeric-owner -cf - etc | docker cp - "$server:/"
  docker cp - "$server:/" <"$work/home-files.tar"
  docker start "$server" >/dev/null
  for _ in $(seq 50); do
    if docker exec "$server" test -e /run/corral/ready && ssh_run true 2>/dev/null; then
      return
    fi
    if [[ "$(docker inspect --format '{{.State.Running}}' "$server")" != true ]]; then
      docker logs "$server" >&2
      fail "$image: the sandbox container exited"
    fi
    sleep 0.2
  done
  docker logs "$server" >&2
  ssh_run true || fail "$image: ssh never succeeded"
}

# The bash a base image's logins run: its own, or the overlay's.
bash_of() {
  docker run --rm --user 0 --entrypoint /opt/corral/bin/sh \
    --mount "type=image,source=$overlay,target=/opt/corral" "$1" -c '
      for shell in /bin/bash /usr/bin/bash /opt/corral/bin/bash; do
        [ -x "$shell" ] && echo "$shell" && break
      done'
}

# As the Kubernetes engine's init container prepares a pod: what it logs, and the account files
# it mounts.
check_prepare() {
  check "the Kubernetes init container logs its start and writes the sandbox user into the account files" \
    "corral-init: writes no home files
$installs_skill
corral-init: ready for sessions
sandbox:x:1000:1000:Corral sandbox:/home/sandbox:/opt/corral/bin/corral-shell" \
    "$(docker run --rm --user 0 --entrypoint /opt/corral/bin/sh \
      --mount "type=image,source=$overlay,target=/opt/corral" \
      --mount "type=tmpfs,destination=/home/sandbox,tmpfs-mode=0777" "$base" -c '
        /opt/corral/bin/busybox mkdir /tmp/accounts
        /opt/corral/bin/corral-init prepare /tmp/accounts 2>&1 >/dev/null
        /opt/corral/bin/busybox grep ^sandbox: /tmp/accounts/passwd')"
}

check_base() {
  base=$1
  docker image inspect "$base" >/dev/null 2>&1 || docker pull --quiet "$base" >/dev/null
  stage_home_files first <<'MANIFEST'
0 0600 .config/corral test/secret
1 0644 notes.txt
2 0600 notes.txt/blocked
MANIFEST
  start_server "$base"
  check_prepare
  check "a start logs how many home files it writes, each notice, the skill it installs, and that it is ready" \
    "corral-init: writes 2 home files
corral-init: notice: $(ssh_run 'cat ~/.config/corral/notices')
$installs_skill
corral-init: ready for sessions" "$(docker logs "$server" 2>&1)"

  check "a session runs as the sandbox user, uid 1000" "sandbox 1000" "$(ssh_run 'echo "$(id -un) $(id -u)"')"
  check "uid 1000 is the sandbox user alone" "sandbox" \
    "$(ssh_run "awk -F: '\$3 == 1000 { print \$1 }' /etc/passwd")"
  check "passwordless sudo" root "$(ssh_run 'sudo -n id -un')"
  check "the login shell is a bash" bash "$(ssh_run 'basename "$SHELL"')"
  check "a command's SHELL is the bash a login runs" "$(bash_of "$base")" "$(ssh_run 'echo "$SHELL"')"
  check "the sandbox user is in its own group alone" "1000" "$(ssh_run 'id -G')"
  check "the written SetEnv reaches the session" bar "$(ssh_run 'printenv FOO_TOKEN')"
  check "no CORRAL_ variable reaches the session" "" "$(ssh_run 'env | grep ^CORRAL_; true')"
  check "corral is on PATH" "corral acts on the Corral sandbox it runs in." \
    "$(ssh_run 'corral help | head -n 1')"
  check "the connector's cloudflared is no command in a session" "" \
    "$(ssh_run 'command -v cloudflared; true')"
  [[ "$(ssh_run 'hc --version')" =~ [0-9]+\.[0-9]+\.[0-9]+ ]] || fail "$base: hc --version"
  echo "ok - $base: hc is on PATH"

  local login
  login=$(interactive_login)
  check "an interactive login prints the motd once" 1 "$(grep -c 'This is a Corral sandbox' <<<"$login" || true)"
  [[ "$login" == *"shell=/"*bash* ]] || fail "$base: an interactive login: $login"
  check "a login that cannot ask Corral says nothing of the reach" 0 \
    "$(grep -c -E '^Reach|No reach|^corral:' <<<"$login" || true)"
  check "a command prints only its output" "only this" "$(ssh_run 'echo only this')"

  echo "put $work/key.pub uploaded" >"$work/batch"
  sftp -q -b "$work/batch" "${ssh_options[@]}" sandbox@sandbox >/dev/null
  check "sftp writes into the home" "$(cat "$work/key.pub")" "$(ssh_run 'cat ~/uploaded')"
  check "no sshd runs in the sandbox" "" \
    "$(docker exec "$server" /opt/corral/bin/busybox ps -o args | grep -E 'listener|sshd -D' || true)"

  check "the first start copies a skeleton home" initialized \
    "$(ssh_run 'test -f ~/.corral-initialized && test -f ~/.profile && echo initialized')"
  check "a staged home file is written with its mode, by the sandbox user, its directories made" \
    "first
600 sandbox
755 sandbox
644 sandbox" \
    "$(ssh_run 'cat ~/".config/corral test/secret"; echo; stat -c "%a %U" ~/".config/corral test/secret" ~/".config/corral test" ~/notes.txt')"
  check "a staged file that cannot be written is skipped" plain "$(ssh_run 'cat ~/notes.txt')"
  check "a file it could not write is reported at login and by corral status" 1 \
    "$(grep -c 'Corral could not write ~/notes.txt/blocked' <<<"$login" || true)"
  [[ "$(ssh_run 'cat ~/.config/corral/notices')" == *"~/notes.txt/blocked"* ]] ||
    fail "$base: the notice of an unwritten file"
  echo "ok - $base: corral status reads the notices corral-init writes"

  ssh_run 'echo kept > ~/kept && echo "edited inside" > ~/".config/corral test/secret"'
  stage_home_files second <<'MANIFEST'
0 0600 .config/corral test/secret
1 0644 notes.txt
2 0644 unchanged
MANIFEST
  docker rm --force "$server" >/dev/null
  start_server "$base"
  check "a new container keeps the home and replaces the staged files" "kept
second
plain" "$(ssh_run 'cat ~/kept; cat ~/".config/corral test/secret"; echo; cat ~/notes.txt')"
  check "nothing to report leaves no notices" absent "$(ssh_run 'test -e ~/.config/corral/notices || echo absent')"
  check "a start with nothing to report and the skill in place logs the home files and that it is ready" \
    "corral-init: writes 3 home files
corral-init: ready for sessions" "$(docker logs "$server" 2>&1)"

  stage_home_files third <<'MANIFEST'
0 0600 .config/corral test/secret
MANIFEST
  docker rm --force "$server" >/dev/null
  start_server "$base"
  check "a file Corral wrote and no longer stages is removed" gone \
    "$(ssh_run 'test -e ~/unchanged || test -e ~/notes.txt || echo gone')"
  check "a file Corral never wrote stays" kept "$(ssh_run 'cat ~/kept')"

  ssh_run 'echo "edited inside" > ~/".config/corral test/secret"'
  stage_home_files fourth </dev/null
  docker rm --force "$server" >/dev/null
  start_server "$base"
  check "a file changed in the sandbox is left and reported" "edited inside
~/.config/corral test/secret is no longer attached, but it was changed in the sandbox, so Corral left it." \
    "$(ssh_run 'cat ~/".config/corral test/secret"; cat ~/.config/corral/notices')"

  docker rm --force "$server" >/dev/null
  docker volume rm "$volume" >/dev/null
}

# The sandbox file Corral writes, naming the repository $1, as the only staged home file.
stage_repository() {
  stage_home_files "{\"api\": \"http://corral.invalid\", \"web\": \"http://corral.invalid\",
    \"sandbox\": \"main\", \"token\": \"corral_sbx_test\",
    \"repository\": {\"url\": \"$1\", \"branch\": null}}" <<<'0 0600 .config/corral/sandbox.json'
}

# A bare repository of one commit at $work/$1.git, which a test mounts read-only where a file of
# the setup names it, holding the file $2 with the line $3, the file $4 with the line $5, and so on.
make_repository() {
  local source=$work/$1
  local git=(env GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 git -c user.name=corral
    -c user.email=corral@example.com)
  shift
  "${git[@]}" init -q -b main "$source"
  while (($#)); do
    mkdir -p "$(dirname "$source/$1")"
    echo "$2" >"$source/$1"
    shift 2
  done
  "${git[@]}" -C "$source" add -A
  "${git[@]}" -C "$source" commit -q -m first
  "${git[@]}" clone -q --bare "$source" "$source.git"
  chmod -R a+rX "$source.git"
}

# The first start clones the repository the sandbox file names, with the image's git.
check_repository() {
  local repository=(--mount "type=bind,source=$work/repo.git,target=/srv/repo.git,readonly")
  base=$with_git
  make_repository repo README hello

  stage_repository file:///srv/repo.git
  start_server "$with_git" "${repository[@]}"
  check "the first start clones the repository into the home" "hello
Cloned file:///srv/repo.git into ~/repo" \
    "$(ssh_run 'test -d ~/repo/.git && cat ~/repo/README ~/.config/corral/notices')"
  ssh_run 'rm -rf ~/repo'
  docker rm --force "$server" >/dev/null
  start_server "$with_git" "${repository[@]}"
  check "a later start clones nothing" "absent absent" \
    "$(ssh_run 'echo $(test -e ~/repo || echo absent) $(test -e ~/.config/corral/notices || echo absent)')"
  docker rm --force "$server" >/dev/null
  docker volume rm "$volume" >/dev/null

  stage_repository https://nowhere.invalid/x.git
  start_server "$with_git"
  local failed
  failed=$(ssh_run 'cat ~/.config/corral/notices')
  [[ "$failed" == "Cloning https://nowhere.invalid/x.git failed: fatal: "?* ]] ||
    fail "$base: the notice of a failed clone: $failed"
  echo "ok - $base: a failed clone is a notice with git's reason and the sandbox starts"
  check "a failed clone logs the URL and the directory, then git's reason as the notice says it" \
    "corral-init: writes 1 home file
$installs_skill
corral-init: clones https://nowhere.invalid/x.git into ~/x
corral-init: notice: $failed
corral-init: ready for sessions" "$(docker logs "$server" 2>&1)"
  [[ "$(interactive_login | grep -A1 "^At this sandbox's last start:" | tail -n 1)" == \
    "  Cloning https://nowhere.invalid/x.git failed: "?* ]] || fail "$base: the login's notices"
  echo "ok - $base: an interactive login prints the failed clone under the last start"
  docker rm --force "$server" >/dev/null
  docker volume rm "$volume" >/dev/null

  base=alpine:3.24
  stage_repository file:///srv/repo.git
  start_server "$base" "${repository[@]}"
  check "an image without git starts and says it cannot clone" \
    "Cloning file:///srv/repo.git needs git, which this image does not have" \
    "$(ssh_run 'cat ~/.config/corral/notices; test -e ~/repo && echo cloned; true')"
  docker rm --force "$server" >/dev/null
  docker volume rm "$volume" >/dev/null
}

# The dotfiles file of the setup, naming the repository $1, as the only staged home file.
stage_dotfiles() {
  stage_home_files "{\"url\": \"$1\", \"branch\": null}" <<<'0 0644 .config/corral-agents/dotfiles.json'
}

# The first start checks out the dotfiles the setup names into the home, over the skeleton.
check_dotfiles() {
  local dotfiles=(--mount "type=bind,source=$work/dotfiles.git,target=/srv/dotfiles.git,readonly")
  base=$with_git
  make_repository dotfiles .bashrc '# from the dotfiles' .config/tool/x x

  stage_dotfiles file:///srv/dotfiles.git
  start_server "$with_git" "${dotfiles[@]}"
  check "the first start checks out the dotfiles into the home, the skeleton's .bashrc replaced" \
    "# from the dotfiles
x
Dotfiles from file:///srv/dotfiles.git checked out into the home" \
    "$(ssh_run 'cat ~/.bashrc ~/.config/tool/x ~/.config/corral/notices')"
  check "the first start logs the dotfiles' URL, then how their checkout went" \
    "corral-init: checks out the dotfiles from file:///srv/dotfiles.git into the home
corral-init: notice: Dotfiles from file:///srv/dotfiles.git checked out into the home
corral-init: writes 1 home file
$installs_skill
corral-init: ready for sessions" "$(docker logs "$server" 2>&1)"
  ssh_run 'echo "# changed" >~/.bashrc && rm ~/.config/tool/x'
  docker rm --force "$server" >/dev/null
  start_server "$with_git" "${dotfiles[@]}"
  check "a later start checks nothing out" "# changed absent absent" \
    "$(ssh_run 'echo $(cat ~/.bashrc) $(test -e ~/.config/tool/x || echo absent) $(test -e ~/.config/corral/notices || echo absent)')"
  docker rm --force "$server" >/dev/null
  docker volume rm "$volume" >/dev/null

  make_repository mine .gitconfig '[user] name = From the dotfiles' .inputrc 'set bell-style none'
  local mine=(--mount "type=bind,source=$work/mine.git,target=/srv/mine.git,readonly")
  stage_home_files '{"url": "file:///srv/mine.git", "branch": null}' \
    "$(printf '[user]\n\tname = From the setup\n')" <<'MANIFEST'
0 0644 .config/corral-agents/dotfiles.json
1 0644 .gitconfig
MANIFEST
  start_server "$with_git" "${mine[@]}"
  check "the setup's file wins over the dotfiles' at the same path, and their other files are there" \
    "From the setup
set bell-style none
Dotfiles from file:///srv/mine.git checked out into the home
2" "$(ssh_run 'git config --global user.name; cat ~/.inputrc ~/.config/corral/notices
      wc -l <~/.config/corral/home-files')"
  docker rm --force "$server" >/dev/null
  docker volume rm "$volume" >/dev/null

  stage_dotfiles https://nowhere.invalid/dotfiles.git
  start_server "$with_git"
  [[ "$(ssh_run 'cat ~/.config/corral/notices')" == \
    "Checking out dotfiles from https://nowhere.invalid/dotfiles.git failed: "?* ]] ||
    fail "$base: the notice of failed dotfiles: $(ssh_run 'cat ~/.config/corral/notices')"
  echo "ok - $base: dotfiles that cannot be checked out are a notice and the sandbox starts"
  check "dotfiles that cannot be checked out leave no bare clone" absent \
    "$(ssh_run 'test -e ~/.config/corral-agents/dotfiles.git || echo absent')"
  docker rm --force "$server" >/dev/null
  docker volume rm "$volume" >/dev/null
}

# Each start applies the setup's MCP servers and gateway addresses to the files of the agents a
# sandbox may run, and leaves the rest of those files as the agents wrote them.
check_agents() {
  base=alpine:3.24
  local fetch='{"fetch":{"args":["mcp-server-fetch"],"command":"uvx"}}'
  local codex='model = "gpt-5"

[mcp_servers.fetch]
command = "uvx"
args = ["mcp-server-fetch"]'
  stage_home_files "" </dev/null
  start_server "$base"
  check "with neither servers nor addresses, no agent file is created" "" \
    "$(ssh_run 'cd ~ && ls -d .claude.json .codex .pi .omp 2>/dev/null; true')"
  check_skill

  ssh_run 'cat >~/.claude.json' <<<'{"numStartups": 3, "mcpServers": {"local": {"command": "local"}}}'
  ssh_run 'mkdir ~/.codex && cat >~/.codex/config.toml' <<<'model = "gpt-5"'
  stage_home_files '{"fetch": {"command": "uvx", "args": ["mcp-server-fetch"]}}' \
    <<<'0 0644 .config/corral-agents/mcp.json'
  write_session_env 'SetEnv "ANTHROPIC_BASE_URL=https://llm.home.example/anthropic" "OPENAI_BASE_URL=https://llm.home.example/openai"'
  docker rm --force "$server" >/dev/null
  start_server "$base"
  check "Claude Code's servers are merged by name and its other keys stay" \
    '{"mcpServers":{"fetch":{"args":["mcp-server-fetch"],"command":"uvx"},"local":{"command":"local"}},"numStartups":3}' \
    "$(ssh_run 'cat ~/.claude.json' | jq -cS .)"
  check "Pi's and oh-my-pi's mcp.json are created with the same servers" \
    "{\"mcpServers\":$fetch}
{\"mcpServers\":$fetch}" "$(ssh_run 'cat ~/.pi/agent/mcp.json ~/.omp/agent/mcp.json' | jq -cS .)"
  check "Codex's config keeps its model and gains the servers and the OpenAI address" \
    'model = "gpt-5"
openai_base_url = "https://llm.home.example/openai"

[mcp_servers.fetch]
command = "uvx"
args = ["mcp-server-fetch"]' "$(ssh_run 'cat ~/.codex/config.toml')"
  check "Pi's models.json has both addresses" \
    '{"providers":{"anthropic":{"baseUrl":"https://llm.home.example/anthropic"},"openai":{"baseUrl":"https://llm.home.example/openai"}}}' \
    "$(ssh_run 'cat ~/.pi/agent/models.json' | jq -cS .)"
  check "the notices say what was applied to which agents" \
    "Applied 1 MCP server to Claude Code, Codex, Pi and oh-my-pi
Applied the gateway address to Claude Code, Codex, Pi and oh-my-pi" \
    "$(ssh_run 'cat ~/.config/corral/notices')"
  check "the start logs the agents' files it writes and each notice" \
    "corral-init: writes 1 home file
corral-init: writes the agents' files ~/.claude.json, ~/.pi/agent/mcp.json, ~/.omp/agent/mcp.json, ~/.codex/config.toml and ~/.pi/agent/models.json
corral-init: notice: Applied 1 MCP server to Claude Code, Codex, Pi and oh-my-pi
corral-init: notice: Applied the gateway address to Claude Code, Codex, Pi and oh-my-pi
corral-init: ready for sessions" "$(docker logs "$server" 2>&1)"

  write_session_env 'SetEnv "FOO_TOKEN=bar"'
  docker rm --force "$server" >/dev/null
  start_server "$base"
  check "a later start without the addresses removes them from Codex's config" "$codex" \
    "$(ssh_run 'cat ~/.codex/config.toml')"
  check "a later start without the addresses removes them from Pi's models.json" '{"providers":{}}' \
    "$(ssh_run 'cat ~/.pi/agent/models.json' | jq -cS .)"

  stage_home_files "" </dev/null
  docker rm --force "$server" >/dev/null
  start_server "$base"
  check "a later start without mcp.json removes the servers Corral applied and keeps the others" \
    '{"mcpServers":{"local":{"command":"local"}},"numStartups":3}
{"mcpServers":{}}
{"mcpServers":{}}
model = "gpt-5"' \
    "$(ssh_run 'cat ~/.claude.json ~/.pi/agent/mcp.json ~/.omp/agent/mcp.json' | jq -cS .
      ssh_run 'cat ~/.codex/config.toml')"

  local mine='model = "gpt-5"
openai_base_url = "https://mine.example/openai"'
  ssh_run 'cat >~/.codex/config.toml' <<<"$mine"
  docker rm --force "$server" >/dev/null
  start_server "$base"
  check "a start without the address keeps an openai_base_url set by hand" "$mine" \
    "$(ssh_run 'cat ~/.codex/config.toml')"

  docker rm --force "$server" >/dev/null
  docker volume rm "$volume" >/dev/null
}

# Each start installs the overlay's corral skill where Claude Code reads skills, and where Codex,
# Pi and oh-my-pi do, and records both.
check_skill() {
  local skill=/opt/corral/share/skills/corral/SKILL.md
  check "the overlay's skill starts with its name and a description" "---
name: corral
description" "$(ssh_run "sed -n '1,3p' $skill" | sed '3s/:.*//')"
  check "and its frontmatter ends before its body" "---" "$(ssh_run "sed -n 4p $skill")"
  check "the skill is where Claude Code reads it, and where Codex, Pi and oh-my-pi do" "same
same" "$(ssh_run "for file in ~/.claude/skills/corral/SKILL.md ~/.agents/skills/corral/SKILL.md; do
      cmp -s $skill \$file && echo same || echo different; done")"
  check "agents-applied.json records both" \
    '[".agents/skills/corral/SKILL.md",".claude/skills/corral/SKILL.md"]' \
    "$(ssh_run 'cat ~/.config/corral/agents-applied.json' | jq -c '.skills | keys')"
}

# Corral's API as the sandbox file names it, faked inside the sandbox: each request is answered
# by ~/fake-corral, which reads the request's head and runs $1.
fake_corral() {
  ssh_run 'cat >~/fake-corral && chmod 0755 ~/fake-corral' <<EOF
#!/opt/corral/bin/sh
cr=\$(printf '\r')
while IFS= read -r line && [ "\$line" != "\$cr" ]; do :; done
$1
EOF
}

# The sandbox's JSON answer to GET /api/sandbox, with the reach $1 and the exposures $2, none by
# default.
answer_with_reach() {
  local none='{"ports": [], "privateAddress": null}'
  local body="{\"ssh\": {\"username\": \"main.adam\"}, \"state\": \"running\", \"image\": \"alpine\",
    \"size\": \"small\", \"reach\": $1, \"exposures\": ${2:-$none}}"
  fake_corral "printf 'HTTP/1.1 200 OK\r\ncontent-length: ${#body}\r\nconnection: close\r\n\r\n%s' '$body'"
}

# An interactive login says the sandbox's reach and what it exposes when Corral answers within 2
# seconds.
check_reach() {
  base=alpine:3.24
  stage_home_files '{"api": "http://127.0.0.1:8080", "web": "http://corral.invalid",
    "sandbox": "main", "token": "corral_sbx_test", "repository": null}' \
    <<<'0 0600 .config/corral/sandbox.json'
  start_server "$base"
  docker exec -d -u 1000 "$server" /opt/corral/bin/busybox nc -lk -s 127.0.0.1 -p 8080 \
    -e /home/sandbox/fake-corral

  local reach='{"requested": [{"number": 8080, "protocol": "tcp"}, {"number": 9000,
    "protocol": "udp"}], "ports": [{"number": 8080, "protocol": "tcp"}, {"number": 9000,
    "protocol": "udp"}], "address": "192.168.2.241", "pending": false, "stale": false}'
  answer_with_reach "$reach"
  local login
  login=$(interactive_login)
  check "an interactive login prints the reach after the motd" \
    "settings in your home directory.

Reach       192.168.2.241, ports 8080/tcp, 9000/udp" \
    "$(grep -A2 '^settings in your home directory.$' <<<"$login")"

  local exposures='{"ports": [{"port": {"number": 8080, "protocol": "tcp"}, "kind": "hostname",
    "hostname": "adam.corral.example", "origin": "http", "insecure": false,
    "audience": "only-me", "pending": false}, {"port": {"number": 53, "protocol": "udp"},
    "kind": "private", "hostname": null, "origin": null, "insecure": false, "audience": null,
    "pending": true}], "privateAddress": "100.64.0.1"}'
  local public="Public      https://adam.corral.example, port 8080/tcp, Only me
            Private: 100.64.0.1:53/udp, through WARP (being set up)"
  answer_with_reach "$reach" "$exposures"
  check "an interactive login prints what the sandbox exposes after its reach" \
    "Reach       192.168.2.241, ports 8080/tcp, 9000/udp
$public" \
    "$(interactive_login | grep -A2 '^Reach')"

  answer_with_reach null "$exposures"
  check "a login of a sandbox without reach prints what it exposes" "$public" \
    "$(interactive_login | grep -E -A1 '^(Reach|Public)')"

  answer_with_reach null
  check "a login of a sandbox without reach or exposures says nothing of either" 0 \
    "$(interactive_login | grep -c -E '^Reach|^Public|No reach' || true)"

  fake_corral 'sleep 30'
  SECONDS=0
  login=$(interactive_login)
  ((SECONDS < 10)) || fail "$base: a login waited ${SECONDS}s for a Corral that does not answer"
  check "a login waits at most 2 seconds for Corral, then says nothing of the reach" 0 \
    "$(grep -c -E '^Reach|^Public|No reach' <<<"$login" || true)"
  docker rm --force "$server" >/dev/null
  docker volume rm "$volume" >/dev/null
}

# Prints what the function $2 prints once that is $1, or what it printed last after $3 seconds.
eventually() {
  local printed
  for _ in $(seq "$(($3 * 2))"); do
    printed=$("$2" 2>/dev/null || true)
    [[ "$printed" == "$1" ]] && break
    sleep 0.5
  done
  echo "$printed"
}

cloudflared_runs() { docker exec "$connector" /bin/busybox cat /cloudflared.runs; }
asked() { docker exec "$server" grep -c '^GET ' /asked; }
cloudflared_running() { docker exec "$connector" /bin/busybox ps -o args | grep -c '^/bin/busybox sleep 1000$'; }

# The connector beside a sandbox, as both engines run it: the overlay image's `corral connector`
# under tini, in the sandbox's network namespace, without any capability and with the sandbox's
# own token file at /etc/corral/sandbox.json. The sandbox here fakes Corral's API with
# the answer in its /answer, and a fake cloudflared takes the real one's place.
check_connector() {
  base=connector
  check "the overlay's cloudflared is the pinned release" "cloudflared version 2026.11.2" \
    "$(docker run --rm --entrypoint /libexec/cloudflared "$overlay" --version | cut -d' ' -f1-3)"
  check "the connector reads the CA bundle cloudflared verifies an HTTPS origin with" \
    "/etc/ssl/certs/ca-certificates.crt -----BEGIN CERTIFICATE-----" \
    "$(docker run --rm --cap-drop ALL --entrypoint /bin/busybox "$overlay" sh -c \
      'test -s "$SSL_CERT_FILE" && echo "$SSL_CERT_FILE $(/bin/busybox head -c 27 "$SSL_CERT_FILE")"')"

  local dir=$work/connector
  mkdir -p "$dir/sandbox" "$dir/connector/etc/corral" "$dir/connector/libexec"
  cat >"$dir/sandbox/fake-corral" <<'EOF2'
#!/bin/sh
cr=$(printf '\r')
while IFS= read -r line && [ "$line" != "$cr" ]; do
  case "$line" in GET* | [Aa]uthorization:*) printf '%s\n' "${line%"$cr"}" >>/asked ;; esac
done
body=$(cat /answer)
printf 'HTTP/1.1 200 OK\r\ncontent-length: %s\r\nconnection: close\r\n\r\n%s' "${#body}" "$body"
EOF2
  echo '{"token": null, "privateAddress": null, "ingressVersion": 1}' >"$dir/sandbox/answer"
  chmod 0755 "$dir/sandbox/fake-corral"
  cat >"$dir/connector/libexec/cloudflared" <<'EOF2'
#!/bin/sh
echo "TUNNEL_TOKEN=$TUNNEL_TOKEN $*" >>/cloudflared.runs
exec /bin/busybox sleep 1000
EOF2
  chmod 0755 "$dir/connector/libexec/cloudflared"
  echo '{"api": "http://127.0.0.1:8080", "web": "http://corral.invalid", "sandbox": "main",
    "token": "corral_sbx_test", "repository": null}' >"$dir/connector/etc/corral/sandbox.json"
  chmod 0400 "$dir/connector/etc/corral/sandbox.json"

  docker create --name "$server" --network none \
    --mount "type=image,source=$overlay,target=/opt/corral" alpine:3.24 \
    /opt/corral/bin/busybox nc -lk -s 127.0.0.1 -p 8080 -e /fake-corral >/dev/null
  tar -C "$dir/sandbox" -cf - . | docker cp - "$server:/"
  docker start "$server" >/dev/null
  docker create --name "$connector" --network "container:$server" --cap-drop ALL \
    --entrypoint /bin/tini "$overlay" -- /bin/corral connector >/dev/null
  tar -C "$dir/connector" --owner=0 --group=0 --numeric-owner -cf - . |
    docker cp - "$connector:/"
  docker start "$connector" >/dev/null

  local served="corral connector: serves the sandbox main, asking Corral at http://127.0.0.1:8080 every 15s while it has no tunnel and every 60s while it has one
corral connector: the sandbox has no tunnel yet"
  check "the connector asks Corral twice without a tunnel" 2 "$(eventually 2 asked 40)"
  sleep 1
  check "the connector logs what it serves, and once across two asks that there is no tunnel" \
    "$served" "$(docker logs "$connector" 2>&1)"

  docker exec "$server" sh -c \
    'echo "{\"token\": \"tunnel-token-test\", \"privateAddress\": \"10.96.0.9\", \"ingressVersion\": 1}" >/answer'
  check "a tunnel in Corral's answer runs cloudflared with its token" \
    "TUNNEL_TOKEN=tunnel-token-test tunnel --no-autoupdate run" \
    "$(eventually "TUNNEL_TOKEN=tunnel-token-test tunnel --no-autoupdate run" cloudflared_runs 30)"
  check "the connector asks Corral with the sandbox's own token" \
    "GET /api/sandbox/connector HTTP/1.1
authorization: Bearer corral_sbx_test" \
    "$(docker exec "$server" head -n 2 /asked | sed 's/^Authorization:/authorization:/')"
  check "the connector logs the sandbox's private address and the tunnel token's arrival" \
    "$served
corral connector: the sandbox's private address is 10.96.0.9
corral connector: a tunnel token arrives
corral connector: cloudflared runs, ingress version 1" "$(docker logs "$connector" 2>&1)"

  docker exec "$server" sh -c \
    'echo "{\"token\": null, \"privateAddress\": null, \"ingressVersion\": 1}" >/answer'
  check "an answer without a tunnel ends cloudflared" 0 "$(eventually 0 cloudflared_running 80)"
  check "and the connector goes on" true \
    "$(docker inspect --format '{{.State.Running}}' "$connector")"
  check "the connector never prints the tunnel's token" 0 \
    "$(docker logs "$connector" 2>&1 | grep -c tunnel-token-test || true)"
  docker rm --force "$connector" "$server" >/dev/null
}

for each in "${bases[@]}"; do
  check_base "$each"
done
check_reach
check_connector
docker build --quiet --tag "$with_git" - >/dev/null <<'EOF2'
FROM alpine:3.24
RUN apk add --no-cache git
EOF2
check_repository
check_dotfiles
check_agents

# An image whose own uid 1000, and a group listing sandbox, would give the sandbox user more
# groups.
docker build --quiet --tag "$groups" - >/dev/null <<'EOF2'
FROM alpine:3.24
RUN adduser -D -u 1000 olduser && addgroup -g 1500 extra && addgroup olduser extra \
 && addgroup olduser wheel && echo 'tools:x:1600:sandbox' >> /etc/group
EOF2
check_base "$groups"

# An image that bakes the overlay in still starts the same way.
base=recipe
docker build --quiet --tag "$baked" - >/dev/null <<EOF
FROM alpine:3.24
USER root
COPY --from=$overlay / /opt/corral/
RUN ["/opt/corral/bin/corral-init", "build"]
USER 1000
EOF
check "the build makes the sandbox user and its home" "sandbox:x:1000:1000:Corral sandbox:/home/sandbox:/opt/corral/bin/corral-shell 1000" \
  "$(docker run --rm --user 0 --entrypoint /opt/corral/bin/sh "$baked" -c 'grep ^sandbox: /etc/passwd; stat -c %u /home/sandbox' | tr '\n' ' ' | sed 's/ $//')"
check_base "$baked"

echo "all checks passed"
