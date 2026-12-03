# Making a sandbox, and the console, over SSH

Connecting over SSH as `<sandbox>.<handle>` to a sandbox you do not have yet makes it. How it is
made depends on what the connection asks for. The command `corral-console` opens the console
instead, where you see your sandboxes and their setup and act on them.

## On a terminal: the installer

`ssh -p 48291 new.<handle>@<host>`, a shell on a terminal, opens an installer in the terminal
before any sandbox exists:

1. **Name**, only when connecting as just `<handle>` with no sandbox at all: the new sandbox's
   name.
2. **Image**: one of the catalog's images, or, where the admin lets users name images, **Another
   image**, then its reference. The reference is checked at once against the registries allowed
   and the most an image may take to download, and a problem shows under it.
3. **Size**: one of the catalog's sizes, with its processors, memory and home.
4. **Setup**: what the sandbox comes with, by name and kind (variable or file, template, secret),
   values never shown. The admin's **required** entries come first, fixed: every sandbox gets
   them. The **offered** shared entries follow, then your own; those that apply to new sandboxes
   come checked, the others unchecked. While one of yours with the same name or path is checked,
   it takes the place of the offered entry, which stays unchecked and cannot be checked.
5. **Repository**: a git repository the first start clones into the home, by its URL, then its
   branch, left empty for the repository's default. An empty URL clones nothing and skips the
   branch. A URL or branch Corral would not clone, such as a URL with a login in it, shows why
   under it.
6. **Reach**, only where the admin offers reach: the ports the home network reaches the sandbox
   on, at an address Corral gives it, typed as `8080/tcp 9000/udp`. Up to 16 ports, each as
   number/tcp or number/udp, not 22; where the admin allows only some ports, the step lists
   them. Empty asks for no reach. A port outside the rule shows why under it.
7. **Summary**, then **Create**: the installer counts the seconds while the sandbox is created
   and started, then the sandbox's shell opens on the same connection.

Each step starts from your **Account** defaults. Keys: Up and Down choose, Space checks an entry,
Enter goes on, Left goes back, and Esc or q leaves with nothing made. In a field you type in, Up
goes back and only Esc leaves. A creation Corral refuses, such as one past your sandbox limit, or
a template whose variable is not chosen, or a port the admin does not allow, shows why, and Enter
goes back to the summary to change the choices.

The installer fits a terminal of 80 by 24 and needs no color: with `NO_COLOR` set (for example
`ssh -o SetEnv=NO_COLOR=1 ...`) it draws without colors. On a terminal that cannot draw a full
screen (`TERM=dumb`) it asks the same questions on lines, each answered with a number, a list of
numbers, or Enter to keep what is shown. The repository's URL and branch, and the ports, are
typed in full, and Enter alone means none, or the default branch.

## From a script: `corral-new`

`ssh new.<handle>@<host> corral-new` reads a JSON spec on its input, makes the sandbox, waits until
it takes sessions, and prints what it made as JSON:

```sh
echo '{"image": "dev", "size": "large", "setup": ["GH_TOKEN", ".gitconfig"]}' \
  | ssh -p 48291 new.<handle>@<host> corral-new
```

```json
{"name":"new","sshUsername":"new.adam","image":"dev","size":"large","setup":[{"id":"…","kind":"variable","name":"GH_TOKEN"},{"id":"…","kind":"file","name":".gitconfig"}],"repository":null,"reach":null}
```

Every field of the spec is optional, and empty input is the empty spec `{}`:

| Field | Value | Left out |
| --- | --- | --- |
| `image` | a catalog image's key, or else an image reference, where users may name images | your default image |
| `size` | a catalog size's key | your default size |
| `setup` | entries to attach, each by its id or by the variable or file it sets (`GH_TOKEN`, `.gitconfig`) | the entries that apply to new sandboxes |
| `repository` | a git repository the first start clones into the home, `{"url": "...", "branch": "..."}`, the branch optional | no repository |
| `reach` | the ports the home network reaches the sandbox on, `{"ports": ["8080/tcp", "9000/udp"]}`, where the admin offers reach | no reach |

`"setup": []` attaches none, and the admin's required entries reach the sandbox whatever `setup`
lists. A name that both your own entry and a shared one set picks yours. A repository URL is
`https://...` without a login, `ssh://...` without a password, `file:///...` or `user@host:path`:
a token goes in Setup, as a git token or SSH key. Reach lists up to 16 ports, each as number/tcp
or number/udp, not 22, within what the admin allows. An unknown field is refused. On a refusal,
such as a bad spec, an unknown size, a port the admin does not allow, or a sandbox by that name
that exists already, nothing is made: it prints `{"error": "..."}` on its error output and exits
with status 1.

## Any other command

Any other command to a sandbox that does not exist yet, such as `hc machine add` pointing at a
new name, or a shell without a terminal, makes the sandbox from your Account defaults with the
entries that apply to new sandboxes, then runs.

## The console: `corral-console`

The console shows your sandboxes and their setup on a terminal, and acts on them as the web UI
does. The gate runs it, so it needs nothing installed beyond an SSH client and your key.

### Opening it

```sh
ssh -t -p 48291 <handle>@<host> corral-console
```

The login may also name a sandbox, as `main.<handle>`: the console is the same, with all your
sandboxes. OpenSSH asks for a terminal for a command only with `-t`. On a terminal, the console
draws a full screen that fits 80 by 24, without colors when `NO_COLOR` is set. Without a
terminal, or on one that cannot draw a full screen (`TERM=dumb`), it works on lines, as
[On lines](#on-lines) describes.

### The Sandboxes screen

The console opens on the Sandboxes screen. It lists your sandboxes in a table: each one's name,
its state (starting, running, sleeping, failed or deleting), whether it is the default, its reach
address, and how many of its ports are public. The selected sandbox's detail shows under the
table, or beside it on a terminal 100 columns wide or more: why it failed if it did, its image
and size, its SSH command, its reach address and ports, and its public ports with their
addresses. The list refreshes every 5 seconds, and the footer says when it last did. With no
sandbox yet, the screen says to press `n` to make one.

| Key | What it does |
| --- | --- |
| Up or `k`, Down or `j` | Selects a sandbox. |
| Enter | Opens a shell in the selected sandbox, waking it first. |
| `w` | Wakes the selected sandbox. |
| `s` | Puts the selected sandbox to sleep. |
| `r` | Restarts the selected sandbox. |
| `*` | Makes the selected sandbox the default. |
| `x` | Deletes the selected sandbox, once you type its name. |
| `n` | Makes a sandbox with the installer. |
| Tab | Opens the Setup screen on the selected sandbox. |
| `q`, Esc, Ctrl-C or Ctrl-D | Ends the SSH session. |

One action runs at a time, and a key pressed while one is under way shows "Still working...".
What Corral did shows on the status line for 5 seconds, as "main is going to sleep." An action
Corral refuses shows the reason under the sandbox's row until the next key.

Enter wakes a sleeping sandbox first and counts the seconds, as "Waking main... 12 s". The SSH
session then becomes a shell in the sandbox, with the terminal, the variables and the forwarded
agent the console had. Leaving that shell ends the SSH session: it does not come back
to the console. When the sandbox cannot wake, the reason shows under its row and the console
stays.

`x` asks for the sandbox's name, because deleting it loses its home. Type the name and press
Enter to delete it, or press Esc to keep it. A name that is not the sandbox's is refused before
Corral is asked.

`n` opens [the installer](#on-a-terminal-the-installer) without its Setup step: the new sandbox
gets the entries that apply to new sandboxes. Once the sandbox is made, the console comes back to
its list with the new sandbox selected. Leaving the installer comes back with nothing made.

### The Setup screen

The Setup screen lists the entries you can attach to the sandbox it shows: the admin's shared
entries, then the entries a preset wrote under the preset's name (LLM providers, Git identity,
MCP servers or Dotfiles), then your own. Each row is a variable's name or a file's path in the
home, then what the entry is, such as `variable, set` or `file, template, secret`. No value
shows.

In front of each row, `[x]` marks an entry attached to the sandbox and `[ ]` one that is not. `=`
marks an entry the admin requires: every sandbox gets it, its row says "Required by your admin",
and it cannot be detached. A row also says "Yours takes its place" on a shared entry that one of
yours replaces, "Yours, in place of the shared one" on that entry of yours, and "overridden here"
where the sandbox has its own value. The screen's last line gives the address of the web UI's
Setup page, where you make entries, presets and overrides.

| Key | What it does |
| --- | --- |
| Up or `k`, Down or `j` | Selects an entry. |
| Space | Attaches the selected entry to the sandbox shown, or detaches it. |
| Enter | Opens a list of your sandboxes: Up and Down select one, Enter shows its entries, and Esc goes back. |
| Tab | Goes back to the Sandboxes screen. |
| `q`, Esc, Ctrl-C or Ctrl-D | Ends the SSH session. |

### On lines

Without a terminal, or with `TERM=dumb`, the console prints the table of sandboxes as numbered
lines and waits at `> ` for a command. It prints the list again when the list changes.

| Command | What it does |
| --- | --- |
| `2` or `enter 2` | Opens a shell in sandbox 2, waking it first. |
| `w 2` | Wakes sandbox 2. |
| `s 2` | Puts sandbox 2 to sleep. |
| `r 2` | Restarts sandbox 2. |
| `* 2` | Makes sandbox 2 the default. |
| `x 2` | Deletes sandbox 2, once you type its name. Enter alone keeps it. |
| `n` | Makes a sandbox. The installer asks its questions on lines. |
| `setup 2` | Shows the entries on sandbox 2. `setup` alone shows them on the first sandbox, or on the one a command numbered last. |
| Enter alone | Lists the sandboxes again. |
| `q` | Ends the SSH session. |

Anything else, `?` included, says what can be typed. The entries show as numbered lines under
their groups, with the same marks, and take these commands:

| Command | What it does |
| --- | --- |
| `a 3` | Attaches entry 3 to the sandbox shown. |
| `t 3` | Detaches entry 3 from the sandbox shown. |
| `setup 2` | Shows the entries on sandbox 2. |
| Enter alone | Goes back to the sandboxes. |
| `q` | Ends the SSH session. |

`q` ends the SSH session with exit status 0. The end of the input also ends it, so a script that
types commands keeps its input open until `q`.

### The session the console acts with

The console reads and acts through Corral's API, as the web UI does, with a session that Corral
mints for your SSH login when the console opens. You sign in to nothing else. The session lasts
an hour unless the operator sets another length. When it ends while the console is open, the gate
mints another one and repeats the request. When Corral mints none, as for an account disabled
meanwhile, or refuses the new one too, the console ends with "Your session ended. Open the
console again." The console never shows a secret value, a token or the session.

### In a Herdr pane

A Herdr pane can hold the console beside your agents. Give the pane this command:

```sh
ssh -t -p 48291 <handle>@<host> corral-console
```

Run the pane in a sandbox you connected to with your agent forwarded (`ssh -A`), or on any
computer that has your key. The pane gets the full screen, and Enter turns it into a shell in the
sandbox you select.
