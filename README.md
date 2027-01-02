<div align="center">

<h1><img src="data/io.github.twoojoo.Covo.svg" width="48" align="absmiddle" alt=""> Covo</h1>

**Your commands, kept running.**<br>
Terminals, services and scheduled jobs in one GNOME window, with the history of what they did.<br>
Close it and everything goes on, until you log out. No tmux, no systemd units to write.

![GNOME 48+](https://img.shields.io/badge/GNOME-48%2B-4a86cf?logo=gnome&logoColor=white)
![Rust](https://img.shields.io/badge/Rust-GTK4_%2B_libadwaita-b7410e?logo=rust&logoColor=white)
[![License: GPL-3.0-or-later](https://img.shields.io/badge/license-GPL--3.0--or--later-3da639)](LICENSE)

[Features](#features) · [Installation](#installation) · [How it works](#how-it-works) · [Limits](#limits)

<img src="docs/screenshot.png" width="900" alt="Covo showing a project: two terminals side by side, others in the sidebar with their state, one that finished and one waiting for an answer, and the saved commands below, one with the time of its next run. A red dot tells of a failure in another project.">

</div>

A native GNOME app, light and without Electron, on Alacritty's engine (`alacritty_terminal`).

## Features

### Commands

- **Saved commands**, at the bottom of the sidebar, start with a click in a terminal of their own.
  If the command is already running, the click shows it. When it ends its output stays there,
  and the click shows that too: `Enter` in the terminal or **⟳** runs it again, `Ctrl+W`
  closes it. One that ran out of sight closes by itself: its output is in the history. **+** suggests the current terminal's command; the pencil,
  with the pointer on it, edits or deletes.
- **Keep alive**, in the command's dialog: if it stops, Covo starts it again after 1 second,
  then 2, 4… up to 30 if it keeps stopping. The pause button next to the command suspends
  this without stopping it. Closing its terminal only puts it out of sight: the command
  goes on and a click in Commands brings it back. **■** really stops it. Those that were on
  start again at the next login after a logout or a shutdown, and when you open Covo after a
  crash; not the suspended ones, nor after **Stop everything and quit**.
- **Start at login**, in the command's dialog: it starts when you log in, without opening
  the window. If you stop it, it stays stopped until the next login. With keep alive it
  retries until the network is ready.
- **Start with the project**, in the command's dialog: **▶** and **■** next to Commands start
  and stop together all those of the project that have it, like its server, database and
  tunnel.
- **Run automatically**, in the command's dialog: at intervals, at a time on the days you
  choose, or with a cron expression, which Covo puts into words along with the next three times. It runs out of sight and the command shows when it is next; click it while it runs
  to watch. If the computer was off or asleep, what was missed runs once, half a minute after
  it is back. If the previous run is still going, that turn is skipped. After **Stop
  everything and quit** nothing starts until you open Covo or log in again.
- **Notify when done**, in the command's dialog: a notification tells when it ends well and how
  long it took. Not for commands kept alive, nor when you stop them yourself.
- **History** (`Ctrl+Shift+H`) has the commands you ran and their output, once they end: search
  both, copy them, put a command back at the prompt of a new terminal, or delete it. Right
  click a saved command for its runs only. It goes back 30 days and up to 500 MB, with the
  last 1 MB or 10,000 lines of each output; change it or turn it off in **Menu > Keep
  history**. It is in `~/.local/share/covo/diary`, readable only by you, but **output may
  contain secrets**: start a command with a space and neither it nor its output is recorded.
  With shells other than bash, zsh and fish only saved commands are.

### Terminals

- The window is only a view: closing it does not touch the terminals, which live in a
  background service. Reopen it to find everything there, further along. They stop with
  **Menu > Stop everything and quit**, at logout or at shutdown.
- **Reopen terminals**: after a logout, a shutdown or a crash they come back with their name,
  folder, project and text. The command that was running is written at the prompt: Enter runs
  it again. The text is kept in `~/.local/share/covo/terminals`, readable only by you, unless
  history is off or a command with a leading space ran in that terminal. Turn it off in
  **Menu > Reopen terminals**, which also deletes what was kept.
- **+** opens a terminal. The sidebar lists them with their state: green running,
  blue waiting for you, green ring finished, hollow idle, red failed.
- **⟳** runs again the command that names the terminal, **■** stops it (press again to
  insist: SIGINT, SIGTERM, SIGKILL).
- **Two terminals side by side**: `Ctrl+Shift+D` opens another on the right, `Ctrl+Shift+E`
  below. The same keys go back to one, and the other terminal goes on. To put side by side
  two that are open, right click one > **Open beside**. Each project keeps its own split
  while the window is open.
- **Waiting for you**: a blue dot and a notification tell when a running command stops to ask
  something: a password, `[y/N]`, any question. Covo looks at how the program uses the
  terminal, not at which program it is, so an unusual question over `ssh` may go unnoticed.
- **Ports**: while a program listens on a port, like `:5173`, its row tells. A click opens it
  in the browser, or copies the address if it is a database or the like; right click for
  the others. If a command fails because its port is taken, Covo says by whom. Ports picked
  at random by the system are left out, and those of programs run by root or in containers
  cannot be seen. **Menu > Ports…** lists them all, from every project.
- **Agents** and other programs can tell by themselves how they are doing, with
  [OSC 7501](https://www.superlogical.com/rex/docs/build/program-status): Covo shows when they
  need you and when they have finished, with a green ring and a notification until you look.
  Claude Code does from version 2.1.295, with nothing to set up. The terminal bell and OSC 9 /
  OSC 777 messages work too.
- A notification tells you when a command fails, unless you are looking at its terminal. Saved
  commands always tell.
- **Find** (`Ctrl+Shift+F`) looks for text in the current terminal, history included. Case
  matters only if you type capitals. Press it again, or **All terminals**, to look in all of
  them, in every project, also those out of sight: each shows the newest 5 lines that have the
  text, and choosing one goes there. What ran in closed terminals is in the history.
- `Ctrl+click` opens links, and the files that programs name: `src/main.rs:42` opens at that
  line in VS Code, Cursor, Zed, Sublime Text, Kate and a few others, from the beginning in the rest.
  It is the app that the system uses for that kind of text. `Ctrl+Shift+click` shows the file in its folder instead.
- **Copy last output** (`Ctrl+Shift+L`) copies all that the last command printed, or the one
  running so far. Not for commands that started with a space.
- **Undo** brings back a terminal you just closed, with what was running in it: that is
  stopped only when the message goes away, after 8 seconds.
- Covo asks before pasting several lines, or one that ends with a new line, where they would run
  right away. bash, zsh and fish wait for Enter by themselves, so there it does not ask.
- **Go to** (`Ctrl+K`) reaches any terminal, command or project with a few letters. Type a
  port to see who has it, even outside Covo, or `:` to list those of your terminals.
- Terminals you never typed in close after 1 minute. Change it in **Menu > Close unused
  terminals**, or set any number of seconds as `close_unused_secs` in `saved.json`.
  Renamed terminals and saved commands are left alone.
- Double click a terminal to rename it; an empty name restores the automatic one.

### Projects

- **Projects** group terminals and commands: the sidebar shows one at a time, chosen from the
  selector at the top. **☆** makes one from the current terminal's folder; what is in no
  project goes under **Other**. New terminals open in the
  folder of the project in view. At first there is only **Home**, for the home folder.
- In the selector each project has the number of its terminals and a dot for the worst state
  inside, with the name of what failed. While something is wrong in another project the
  selector itself has a dot: red until that command works or is closed.
- Drag terminals, commands and projects to reorder them. To move a terminal or a command to
  another project, right click it or drop it on the selector; `Ctrl+Shift+M` moves the
  terminal in front and goes there with it. Deleting a project keeps its terminals and
  commands.
- A terminal moved to a project also goes to its folder, unless it is already inside. If a
  command is running or something is typed at the prompt, it stays where it was and Covo
  tells so.
- Projects, commands and settings are kept in `~/.config/covo/saved.json`. Folders saved with
  earlier versions become projects; the file as it was stays in `saved.json.before-projects`.

### Keys

| Keys | Action |
|---|---|
| `Ctrl+Shift+T` / `Ctrl+W` | New / close |
| `Ctrl+PgUp` / `Ctrl+PgDn` | Previous / next |
| `Alt+1` … `Alt+9` | Go to a project, in the order of the selector |
| `Ctrl+Shift+PgUp` / `Ctrl+Shift+PgDn` | Previous / next project |
| Two fingers sideways on the sidebar | Previous / next project, with a touchpad |
| `Ctrl+Shift+M` | Move the terminal to another project |
| `Ctrl+Shift+D` / `Ctrl+Shift+E` | Split right / down, or back to one |
| `Ctrl+Shift+O` | Go to the other terminal in view |
| `Ctrl+Shift+C` / `Ctrl+Shift+V` | Copy / paste |
| `Ctrl+Shift+F` | Find; then `Enter` / `Shift+Enter` for older / newer, `Esc` to close |
| `Ctrl+Shift+F` twice | Find in all terminals |
| `Ctrl+Shift+H` | History of commands and their output |
| `Ctrl+K` | Go to a terminal, command or project |
| `Ctrl+Shift+L` | Copy the output of the last command |
| `Ctrl+click` | Open a link or a file |
| `Ctrl+Shift+click` | Show a file in its folder |
| `Ctrl++` / `Ctrl+-` / `Ctrl+0` | Larger / smaller / normal text |
| `Ctrl+Shift+Q` | Close the window (terminals go on) |

`covo --new-tab` opens a new terminal and goes to the window, switching workspace if
needed: handy as a GNOME shortcut (Settings > Keyboard).

## From the command line

```sh
covo .                           # new terminal in this folder
covo run -- npm run build        # run something in Covo: it goes on without this terminal
covo cmd                         # saved commands, with their state
covo cmd start port-forward-db   # also stop, restart, logs
covo project                     # projects
covo project start               # the commands that go with the project of this folder
covo ports                       # open ports; "covo ports 5173" tells who has one
covo history error 5432          # what ran, looking in the output too
covo quit                        # stop everything and close the window; asks first
```

- Commands and projects go by name or by slug, its short form without spaces: "Port forward DB"
  is `port-forward-db`. Both change when you rename it; the **id** in the first column never
  does, so in scripts use `covo cmd start --id 1`.
- `covo run` and `covo .` use the project the folder belongs to, the innermost if there are
  more. `covo run --project my-api -- make` runs in the folder of that project instead.
- `covo run` starts from the usual environment of your terminals, without the variables set
  only in the current shell. Its terminal stays open, to read the output.
- `covo history --show <id>` prints a whole output, `--failed` leaves only what failed.
- `--json`, with `covo cmd`, `covo project`, `covo ports` and `covo history`, is for other programs. Exit codes: 0 done,
  1 failed, 2 wrong usage.
- Tab completes commands, projects and options in bash. `covo --help` tells the rest.

## Installation

For GNOME 48 or later on x86_64: Debian 13, Ubuntu 25.04, Fedora 42 and newer. One command
installs the latest release, and updates it when run again:

```sh
curl -fsSL https://twoojoo.github.io/covo/install.sh | sh
```

It goes in `~/.local`, without root, and updating it does not close your terminals. To
uninstall:

```sh
curl -fsSL https://twoojoo.github.io/covo/install.sh | sh -s -- --remove
```

It asks before stopping what is still running, and keeps your projects, saved commands and
history. `--remove --purge` deletes them too, after asking.

There is also a `.deb` in [Releases](https://github.com/twoojoo/covo/releases/latest): to
remove it, `covo quit && sudo apt remove covo`.

### From source

```sh
./install.sh            # builds, then installs for the current user
./install.sh --remove   # uninstall
```

`./build.sh` builds; `./build.sh test` runs the tests, and `scripts/test-shells.sh` does in a
container with every shell. If the GTK development files are
missing they are downloaded into `.sysroot/`, without touching the system (Debian and Ubuntu).

For a release: `scripts/package.sh` builds the packages in a container, `scripts/test-install.sh`
tries them on clean systems and `scripts/key.sh` signs them.

## How it works

- `covod`, the daemon (user service `covo.service`): terminals, projects, saved
  commands, keep alive. It does not use GTK. It starts when the window first opens, or at login if some
  command asks for it or is kept alive (Covo enables and disables the service by itself), and stops at logout.
- `covo`, the window: draws and passes on the keys. It connects to a socket in
  `$XDG_RUNTIME_DIR/covo/` that only the user can access (`src/proto.rs`). The command line has
  a socket of its own (`src/ask.rs`), so it never takes the place of the window.
- When the window connects, the daemon sends it the screen rebuilt as control codes
  (`src/dump.rs`), then the output as it comes.
- Updating stops nothing. When it finds a new version in its place, the daemon pauses the
  terminals, writes down all it knows in memory and runs the new program in its own process,
  so that what runs in them goes on (`src/handover.rs`). Before that the new version is asked
  whether it can go on from there: if it cannot, the previous one stays until **Stop everything and
  quit** or the next login. This works from 0.4.0 on. Log: `journalctl --user -u covo`.

## Limits

- Names, exit codes, running again and history work with bash, zsh and fish, whose hooks are
  in `data/`. With other shells Covo only sees whether something is running.
- Commands stop at logout: for what must run without you logged in, use systemd.
- `Ctrl+K` does not reach the shell, where it would delete to the end of the line. With
  projects, neither does `Alt` with a digit, which would repeat the next key.
- Commands with a leading space, hidden from the history, do not name the terminal.
- Files are looked for from the terminal's folder, then from its project's. Names with spaces
  are not recognized, nor is anything while `ssh` runs.

## License

Copyright (C) 2026 twoojoo

Covo is free software: you can redistribute it and/or modify it under the terms of the
[GNU General Public License](LICENSE) as published by the Free Software Foundation, either
version 3 of the License, or (at your option) any later version. It comes with no warranty.
