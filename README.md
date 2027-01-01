# gitpusher

A terminal UI (TUI) git pusher, built with
[Press](https://github.com/press-lang/press) and
[ratatui](https://ratatui.rs/).

Run `gitp` inside a git work tree, or run it anywhere and let it search the
local file system for git repositories. It tracks uncommitted changes, lets you
tick or untick individual files, write a commit message, and then either commit
the ticked files or commit and push to the selected remote.

## Features

- Finds local git repositories under `$PWD` and `$HOME` (5 levels deep) and
  opens the one you pick; press `f` to search again
- Branch, tracking state, remotes and uncommitted changes at a glance
- Pick the remote with `h`/`l` (or ←/→)
- Tick/untick files with `Space`; ticking stages the file, unticking unstages it
- Write a commit message with `m`, then choose `[c] commit` or `[p] commit & push`
- git command output and errors shown in the output pane
- Plain-text status report when stdin or stdout is not a terminal
- Built with a Press program (`pressSRC/main.pressl`) that steals a Rust
  guest crate wrapping ratatui (`guest/`)

## Build

Requirements: Press tools on `PATH` (`rho`, `press_wasm_compiler`,
`wasm_frontend_default`, `press-window`), Rust with the `wasm32-wasip1` target,
and `git`.

```sh
rho build
./gitp
```

`rho build` compiles `pressSRC/main.pressl`, builds the `ratatui` guest crate
from `guest/` for `wasm32-wasip1`, lowers it into the native binary, and writes
`./gitpusher`. Launch it only through `gitp` (installed as `/usr/bin/gitp` by
the deb, rpm and Arch packages, or via the local `./gitp` launcher).

## Keys

| Key | Action |
| --- | --- |
| `Space` | Tick/untick the selected file (`git add` / unstage) |
| `m` | Edit the commit message; `Enter` saves, `Backspace` deletes |
| `c` | Commit the ticked files with the saved message |
| `p` | Commit the ticked files and push to the selected remote |
| `h` / `l`, ← / → | Select the remote |
| `k` / `j`, ↑ / ↓ | Select a changed file |
| `r` | Refresh status |
| `f` | Search the local file system for git repositories |
| `q` or Ctrl-C | Quit |

In the repo picker: `j`/`k` (or ↑/↓) select a repository, `Enter` opens it,
`f` searches again, `q` or Ctrl-C quits. The picker also opens automatically
when `gitp` starts outside a git work tree.

While editing the message, printable keys add text and `Enter` saves. `Ctrl-C`
always quits.

## How it works

- `pressSRC/main.pressl` has `steal( ratatui @ rust )` and calls
  `gitpusher_run()@rust`.
- `guest/` is a Rust crate named `ratatui` (the frontend picks the crate that
  matches the steal name). It depends on the real `ratatui` crate renamed
  `ratatui_real`, with default features off, so no crossterm is needed.
- The guest renders frames with ratatui's `TestBackend` and writes them to
  stdout as ANSI escape sequences. It reads keys from stdin in raw mode.
- `ecosystems/rust.toml` is a project-local override of the `rust` language
  entry. It adds `frontend_imports` that bind the guest's `env.gp_*` imports
  to host libc symbols (`system`, `calloc`, `pread`, `__libc_free`,
  `getpid`). The guest uses them to run `sh -c` for git commands.
- Temp files use the WASI preopen directory (the Rust sandbox), found at run
  time with `fd_prestat_get` / `fd_prestat_dir_name`.

## Non-terminal use

When stdin or stdout is not a terminal, `gitp` prints a plain report of
the repository status and exits:

```
Git Pusher - /path/to/repo
Branch: main
Remotes: origin
Changes (2):
   M a.txt
  ?? b.txt
```

Outside a repository, the report lists the local repositories found instead:

```
Git Pusher - no repository open
Local repositories (2):
  /home/me/proj
  /home/me/other
```

## Files

| Path | Role |
| --- | --- |
| `pressSRC/main.pressl` | Press entry source |
| `guest/Cargo.toml`, `guest/src/lib.rs` | Rust guest crate with the TUI |
| `ecosystems/rust.toml` | Registry override with host import bindings |
| `gitp` | Local launcher; `gitp` is the only launch command (`/usr/bin/gitp` in packages) |
| `rho.list` | Press project settings (`binary: gitpusher`) |
| `packaging/`, `.github/workflows/release.yml` | Package scripts and release workflow |

Generated build files (`gitpusher`, `press.ll`, `press.o`, `pressINDEX/`,
`press_plugins_gen.rs`) are ignored by git.
