# basechangefs

Maintain just the files you change in a separate Git repository, without keeping a full fork in sync.

<p align="center">
  <img src="docs/fork.gif" width="49%" alt="Fork tracks the full tree. Sync the fork to pick up the upstream update to io.rs.">
  <img src="docs/basechange.gif" width="49%" alt="Only math.rs is overridden in change. The update to io.rs appears in merge as soon as base changes.">
</p>

**`merge` stores no data. It shows a live view of `base` and `change`.**

By default, reads prefer `change`, then `base`. Edits through `merge` go to `change` at the original paths. Deleting an override reveals the upstream file. Matching copies are removed on mount or after the last writer closes.

## Quick start

[Download basechangefs](https://github.com/array2d/basechangefs/releases/latest) for AMD64 or ARM64. Make it executable and install it as `basechangefs` on your PATH. Install Git and FUSE 3 on Linux or Git and macFUSE on macOS.

Set `UPSTREAM_URL` to your upstream repository URL.

```sh
git clone "$UPSTREAM_URL" base
git init -b main change
mkdir merge
basechangefs mount base change merge
```

Edit `merge` from another terminal. Unmount with `fusermount3 -u merge` on Linux or `umount merge` on macOS.

## Path rules

Edit `change/.basechangefs` to select a single layer per path.

```text
base /LICENSE
change /src/**
```

Here, `LICENSE` is read-only from upstream and `src` files come exclusively from `change`. Missing files stay hidden. Explicit rules preserve both copies.

[MIT License](LICENSE)
