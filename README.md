# basechangefs

basechangefs is a FUSE filesystem for Linux and macOS that lets you edit an upstream Git working tree while keeping your changes in a separate repository.

## Why we hate maintaining long-lived forks

Imagine changing a few files in one Linux kernel driver. Your fork contains the entire kernel tree. To see which files you maintain, you have to find the right upstream revision and compare the two trees. Keeping the fork current takes work even when the driver itself hasn't changed.

We want to open our repository and see exactly what we maintain. With basechangefs, upstream evolves in `base`, and our modified files live at their original paths in `change`. If upstream adopts the same edits, the next mount removes the redundant copies under the default rules.

## How it works

**`merge` never stores data of its own. It always reflects the two live directories, `base` and `change`.** It also reads `.basechangefs` files directly from directories in `change` without keeping copies of the rules.

basechangefs has one command.

```sh
basechangefs mount base change merge
```

- **`base`** holds the upstream Git working tree.
- **`change`** holds your files and path rules.
- **`merge`** gives you an editable view of both trees. By default, it reads from `change` first, then falls back to `base`. Writing to an upstream file first copies it into `change`. Deleting that copy reveals the upstream file again. Through `merge`, you can only delete or move files in `change`.

You can edit all three directories at once. Each lookup reads the current files and rules. Open file descriptors keep pointing to the files they originally opened. There is no static file index or background sync interval.

## Install and mount

Download the [latest release](https://github.com/array2d/basechangefs/releases/latest) for your operating system and processor. Choose `amd64` for Intel or AMD x86-64 and `arm64` for Apple Silicon or ARM64 Linux. Verify the downloaded file against `SHA256SUMS`, make it executable with `chmod +x`, and install it as `basechangefs` on your PATH.

Both platforms require Git.

- **Linux** binaries use static musl and do not require glibc. You need FUSE kernel support, access to `/dev/fuse`, and `fusermount3`. On Ubuntu, run `sudo apt install fuse3 git`.
- **macOS** requires macFUSE. Run `brew install --cask macfuse` and follow the system prompts to enable it.

To build from source, install stable Rust and a C toolchain. On macOS, also install `pkg-config` and set `PKG_CONFIG_PATH=/usr/local/lib/pkgconfig`.

```sh
cargo install --locked --git https://github.com/array2d/basechangefs --tag v0.1.1 basechangefs
```

Set `UPSTREAM_URL` to the URL of your upstream Git repository. Run these commands in an empty directory. If you already have both repositories, skip the first two lines and make sure `merge` is empty.

```sh
git clone "$UPSTREAM_URL" base
git init -b main change
mkdir -p merge
basechangefs mount base change merge
```

The mount runs in the foreground. Open a second terminal in the same directory, edit files under `merge`, and run `git -C change status --short` to inspect your changes. When you're done, run `fusermount3 -u merge` on Linux or `umount merge` on macOS.

## Choose which layer to read

On first mount, basechangefs creates `change/.basechangefs` if it is missing. The file records the current upstream commit on the first line, followed by the default path rules. Existing configuration files stay untouched.

For example, these rules keep the upstream license and entry point while letting you supply the rest of the source files.

```text
base /LICENSE
base /LICENSE.*
change /src/**
base /src/main.rs
```

- `base` shows only the upstream version and blocks writes through `merge`.
- `change` shows only your version and allows creation and edits through `merge`.
- If a file is missing from the selected layer, the path is hidden. In this example, `src/main.rs` comes from `base` and all other files under `src` come from `change`.
- Paths are relative to the directory containing the rule file. Rules in deeper directories take precedence. Within one file, the last matching rule wins. Edits take effect on the next lookup.

By default, `merge` reads the root-level files `AUTHORS`, `COPYING`, `COPYRIGHT`, `LICENCE`, `LICENSE`, and `NOTICE` from `base`. This also covers names with extensions such as `LICENSE.md`. You can commit a separate license in `change`. The merged view hides `.git` and `.basechangefs`.

## Upstream updates and duplicate files

Update upstream in `base` and commit your edits in `change` independently. The recorded upstream commit is for reference only. If both repositories change the same file, reconcile the edits yourself.

Under the default rules, basechangefs removes copies in `change` that match `base` when you mount the filesystem or close the last writable handle to a file in `merge`. It compares contents and executable permissions for regular files and targets for symbolic links. Explicit layer rules preserve both copies.

## Limitations and tests

Use only trusted source trees. Symbolic links follow system path resolution, so the mount provides no security sandbox. Git does not track empty directories. Hard links, device files, and extended attributes are unsupported.

Run the following commands from the basechangefs source directory. The integration tests use temporary Git repositories and real FUSE mounts.

```sh
cargo test --locked
cargo clippy --all-targets --locked -- -D warnings
```

## License

[MIT License](LICENSE)
