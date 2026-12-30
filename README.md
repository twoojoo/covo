<p align="center"><img src="data/dev.covo.Covo.svg" width="128" alt=""></p>
<h1 align="center">Covo</h1>

All your terminals in one place. A native GNOME app: Rust, GTK4/libadwaita and
Alacritty's engine (`alacritty_terminal`).

![Covo with a few terminals in the sidebar and saved commands below](docs/screenshot.png)

- **+** opens a terminal. The sidebar lists them all with their state: green running,
  hollow idle, red failed.
- **⟳** runs again the command that names the terminal, **■** stops it (press again to
  insist: SIGINT, SIGTERM, SIGKILL).
- The window is only a view: closing it does not touch the terminals, which live in a
  background service. Reopen it to find everything there, further along. They stop with
  **Menu > Stop everything and quit**, at logout or at shutdown.
- Drag terminals and commands to reorder them.
- Terminals you never typed in close after 1 minute. Change it in **Menu > Close unused
  terminals**, or set any number of seconds as `close_unused_secs` in `saved.json`.
  Renamed terminals and saved commands are left alone.
- Double click a terminal to rename it; an empty name restores the automatic one.
- **Commands**, at the bottom: saved ones start with a click in a terminal of their own,
  which closes when the command ends. If the command is already running, the click shows
  it. **+** suggests the current terminal's command; the pencil edits or deletes.
- **Keep alive**, in the command's dialog: if it stops, Covo starts it again after 1 second,
  then 2, 4… up to 30 if it keeps stopping. The pause button next to the command suspends
  this without stopping it. Closing the terminal only takes it off the list: the command
  goes on and a click in Commands brings it back. **■** really stops it.
- **Start at login**, in the command's dialog: it starts when you log in, without opening
  the window. If you stop it, it stays stopped until the next login. With keep alive it
  retries until the network is ready.
- **☆** saves the current terminal's folder (again to remove it). Saved folders open from
  the arrow next to **+**.
- Commands, folders and settings are kept in `~/.config/covo/saved.json`.
- A notification tells you when a command fails while you are not looking.

| Keys | Action |
|---|---|
| `Ctrl+Shift+T` / `Ctrl+W` | New / close |
| `Ctrl+PgUp` / `Ctrl+PgDn` | Previous / next |
| `Ctrl+Shift+C` / `Ctrl+Shift+V` | Copy / paste |
| `Ctrl+Shift+Q` | Close the window (terminals go on) |

`covo --new-tab` opens a new terminal and goes to the window, switching workspace if
needed: handy as a GNOME shortcut (Settings > Keyboard).

## Installation

```sh
./install.sh            # for the current user only, without root
./install.sh --remove   # uninstall
```

`./build.sh` builds; `./build.sh test` runs the tests. If the GTK development files are
missing they are downloaded into `.sysroot/`, without touching the system.

## How it works

- `covod`, the daemon (user service `covo.service`): terminals, saved commands, keep
  alive. It does not use GTK. It starts when the window first opens, or at login if some
  command asks for it (Covo enables and disables the service by itself), and stops at logout.
- `covo`, the window: draws and passes on the keys. It connects to a socket in
  `$XDG_RUNTIME_DIR/covo/` that only the user can access (`src/proto.rs`).
- When the window connects, the daemon sends it the screen rebuilt as control codes
  (`src/dump.rs`), then the output as it comes.
- Updating the window stops nothing. An updated daemon is used only after **Stop
  everything and quit**, or from the next login. Log: `journalctl --user -u covo`.

## Limits

- Names, exit codes and running again work with bash (`data/hook.bash`, loaded after
  `~/.bashrc`). With other shells Covo only sees whether something is running.
- Commands with a leading space, hidden from the history, do not name the terminal.

## License

Copyright (C) 2026 twoojoo

Covo is free software: you can redistribute it and/or modify it under the terms of the
[GNU General Public License](LICENSE) as published by the Free Software Foundation, either
version 3 of the License, or (at your option) any later version. It comes with no warranty.
