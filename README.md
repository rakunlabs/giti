# giti

[![License](https://img.shields.io/github/license/rakunlabs/giti?color=red&style=flat-square)](https://raw.githubusercontent.com/rakunlabs/giti/main/LICENSE)
[![GitHub Workflow Status](https://img.shields.io/github/actions/workflow/status/rakunlabs/giti/ci.yml?branch=main&logo=github&style=flat-square&label=ci)](https://github.com/rakunlabs/giti/actions)
[![Release](https://img.shields.io/github/v/release/rakunlabs/giti?style=flat-square)](https://github.com/rakunlabs/giti/releases/latest)
[![Rust](https://img.shields.io/badge/rust-1.88%2B-orange?logo=rust&style=flat-square)](https://www.rust-lang.org)

A terminal Git client that puts the commit graph first. History is on top, with the diff and its files below, like in gitk.

![Commit graph with branch and tag labels, and the diff of the selected commit below](docs/graph.png)

## Install

On Linux and macOS (x86-64 and arm64):

```sh
curl -fsSL https://raw.githubusercontent.com/rakunlabs/giti/main/install.sh | sh
```

This downloads the [latest release](https://github.com/rakunlabs/giti/releases/latest), checks its SHA-256 checksum and puts `giti` in `~/.local/bin`. If that folder isn't in your `PATH`, as on a new Mac, the script shows how to add it.

To install for all users, or to choose a version:

```sh
curl -fsSL https://raw.githubusercontent.com/rakunlabs/giti/main/install.sh | sudo env GITI_INSTALL_DIR=/usr/local/bin sh
curl -fsSL https://raw.githubusercontent.com/rakunlabs/giti/main/install.sh | GITI_VERSION=0.3.2 sh
```

To update later, run:

```sh
giti --update
```

It installs the latest release over the current one, after checking its checksum. If giti is installed for all users, use `sudo giti --update`. giti never looks for updates by itself.

On Windows, download `giti-windows-x86_64.zip` from the [latest release](https://github.com/rakunlabs/giti/releases/latest) and put `giti.exe` in a folder in your `PATH`.

You can also download any archive from the [releases page](https://github.com/rakunlabs/giti/releases), or build it with Rust 1.88 or newer:

```sh
cargo install --locked --git https://github.com/rakunlabs/giti
```

The Linux binaries are static, so they run on any distribution. giti runs your own `git`, which has to be in your `PATH`. It looks best in a terminal with 24-bit color.

## Use

```sh
giti           # the repository in this folder
giti ~/project # another one
```

Press `ctrl+p` for a searchable list of every command.

![Searchable command list](docs/commands.png)

### Move around

| Key | Does |
|---|---|
| `j` `k` `g` `G` | Move down, up, to the top, to the bottom |
| `tab` | Switch between the graph, the diff and the files |
| `enter` | Show the diff in full screen |
| `J` `K` `space` | Scroll the diff from the graph |
| `[` `]` | Previous or next file |
| `:` | Go to a line number in the file, in a diff or a blame |
| `/` `n` `N` | Search messages, authors and SHAs, or the diff while it has the focus |
| `<` `>` | Go back to where you were, and forward again. `backspace` goes back too. |
| `b` | Go to a branch or tag |
| `H` `p` `c` | Go to HEAD, the parent or the child |
| `y` | Copy the SHA |
| `z` | Show lines between commits |
| `O` | Show only the graph. The diff comes back while you use it, such as with `enter` or `tab`. |
| `+` `-` | Resize the graph. You can also drag the divider. |
| `r` | Reload. Changes also show up by themselves. |
| `!` | Show the last error in full |
| `q` | Quit |

### Stage and commit

Select `Uncommitted changes` or `Staged changes` at the top of the graph. `s` stages or unstages what has the focus:

| Focus | `s` acts on |
|---|---|
| Graph | Everything |
| Files | The selected file |
| Diff | The hunk under the cursor |
| Diff, after selecting lines with `v` | Only those lines |

`C` commits and `A` amends the last commit. `d` discards what has the focus in `Uncommitted changes`, after asking. Both `C` and `A` open your editor and run your hooks as usual.

If you use `git commit -s -S`, choose `Sign commits` in the command list. It turns GPG signatures and `Signed-off-by` lines on or off, for this repository or for all of them. Signatures also apply to the commits that a rebase, merge or other command in giti makes. giti keeps the choice in your git config as `giti.gpgSign` and `giti.signOff`, so `git` itself doesn't change. Without a choice, giti follows `commit.gpgSign`.

![Selected lines in the diff of uncommitted changes](docs/stage.png)

### Branches and remotes

| Key | Does |
|---|---|
| `o` | Check out a branch or tag |
| `B` `T` | Create a branch or a tag at the selected commit |
| `D` | Delete a branch or tag, here or on the remote |
| `m` | Merge into the current branch |
| `e` | Rebase the current branch onto another branch or a tag |
| `S` `U` | Stash all changes, show stashes |
| `V` | Revert the selected commit |
| `X` | Move the current branch to the selected commit |
| `F` | Choose which branches the graph shows |
| `f` `u` `P` | Fetch, pull, push |
| `R` | Show where the remotes point. Add, rename or remove one, or change its URL. |
| `t` | Show which remote branch the current one follows, or change it |

Pushing a tag, cherry-pick, renaming a branch, worktrees, and continuing or aborting a merge or rebase, are in the command list.

The bottom line shows the current branch and its upstream, such as `main → origin/main`, with the commits to push (`↑`) and pull (`↓`).

giti asks before it deletes a branch or tag, removes a remote, drops a stash, aborts a merge or force pushes. A force push only replaces the remote commits it showed you. If someone pushed in the meantime, it fails.

### Look closer

| Key | Does |
|---|---|
| `\|` | Show the old and the new version of a diff side by side, if there is room |
| `i` | Find the commits on any branch that added or removed a text |
| `L` | List the commits that changed a file, also under its old names |
| `w` | Blame: show who last changed each line of a file. `enter` goes to that commit. |
| `a` | Show what the selected commit adds to a branch, tag or other commit, like a pull request does |
| `W` | Open the commit, the repository or a new pull request in the browser |

`esc` closes these views and goes back to the commit's own diff.

### Change history

`E` on a commit of the current branch changes its message, squashes it into the one before, drops it, or adds the staged changes to it. The commits after it are replayed. This doesn't work across merges, and giti asks first if the commits are already in the upstream.

The last choice, `rebase -i`, opens the list of commits from the selected one up to HEAD in your editor, so you can reorder, combine and change many at once. If it stops halfway, for an `edit` or a conflict, continue or abort it from the command list.

To combine several commits into one, press `v` on each of them in the graph and then `E`. `v` also moves on to the parent, so `v` `v` `v` `E` combines three commits in a row. They don't have to be next to each other. You can edit their messages into one, or keep only the oldest commit's message. `esc` removes the marks.

`Z` lists what recently moved the current branch, such as commits, rebases and resets, and goes back to before any of them. It can't bring back changes that were never committed.

### Conflicts

When a merge, rebase or stash stops on conflicts, select `Uncommitted changes` and press `x`. giti goes through the conflicts one by one, or takes the one under the cursor. You can keep either side or both, or take one side's whole file. A file is staged once its last conflict is resolved.

If you prefer your editor, fix the file there and stage it with `s`. Then press `C` to finish a merge, or continue a rebase from the command list. To start a resolved file over, press `x` on it in `Staged changes`.

![Choices for a merge conflict](docs/conflict.png)

### Symbols

| Symbol | Commit |
|---|---|
| `■` | Ordinary commit |
| `▣` | HEAD |
| `▦` | Merge |
| `□` | Changes you haven't committed |

## Develop

```sh
make run REPO=~/project # try it on a repository
make build              # build target/debug/giti
make check              # formatting, clippy and tests
```

`make` lists the other targets.

To release, set the version in `Cargo.toml`, commit it with `Cargo.lock`, and push a matching tag such as `v0.1.0`. GitHub Actions builds the binaries and publishes the release.

## License

[MIT](LICENSE)
