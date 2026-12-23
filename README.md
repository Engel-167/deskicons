# Desk Icons

Desktop icons for GNOME that use **about 1 MB of memory**.

![Desk Icons on a GNOME desktop](docs/screenshot.png)

Files, folders, launchers, Home and Trash on your desktop, with:

- drag and drop, to and from Files too (hold Ctrl to copy)
- box selection, right-click menus and keyboard shortcuts
- cut, copy, paste, rename, new folder, and moving to Trash
- icons that stay where you put them
- your icon theme, font and accent color, and fractional scaling

## Install

You need GNOME 49, 50 or 51 on Wayland, on an x86_64 computer. Run:

```bash
curl -fsSL https://raw.githubusercontent.com/Engel-167/deskicons/main/install.sh | bash
```

Then **log out and back in**. Run the same command again to update.

If you use another desktop icons extension, turn it off first in the Extensions app.

So far it has only been tested on GNOME 51 (CachyOS). Reports from other versions are welcome.

### Settings

Open the Extensions app and choose Settings for Desk Icons. You can change the icon size, turn on
label shadows, and hide Home or Trash.

### Uninstall

```bash
curl -fsSL https://raw.githubusercontent.com/Engel-167/deskicons/main/install.sh | bash -s -- --remove
```

### Build it yourself

You need Rust 1.88 or newer, `zip`, and the development files of GTK 4 and librsvg:

| System | Packages |
|---|---|
| Arch, CachyOS | `sudo pacman -S --needed rust gtk4 librsvg zip` |
| Fedora | `sudo dnf install cargo gcc gtk4-devel librsvg2-devel glib2-devel zip` |

```bash
git clone https://github.com/Engel-167/deskicons
cd deskicons
./install.sh --build
```

## Memory use

Measured on one laptop at 1920×1080, with few icons on the desktop:

| | Memory (PSS) |
|---|---|
| A build of Gtk4 Desktop Icons NG | ~192 MB |
| Desk Icons 0.2, a single GTK program | 22.5 MB |
| **Desk Icons 0.3** | **0.9 MB** |

PSS counts shared memory fairly between programs. System monitors that show RSS report about
3.3 MB. To check yours:

```bash
grep ^Pss: /proc/$(pgrep -x deskicons)/smaps_rollup
```

### How it stays small

- `deskicons` is all that stays running. It speaks Wayland directly, without a toolkit, fonts or
  image libraries.
- `deskicons-paint` draws icons and menus into shared memory, then exits. It takes about 40 ms.
- `deskicons-ui` opens files, shows dialogs and asks Files to copy, move or trash, then exits.
- The window is one transparent pixel stretched over the desktop, and each icon is a small surface
  on top. A full-screen picture would take 8 MB at 1080p.
- The extension in `extension/` starts the program and pins its window to the desktop, which GNOME
  only lets extensions do.

Building for `x86-64-v3` (+1%) and static linking (+95%) were measured too. Both used more memory,
so neither is used.

## Good to know

- `.desktop` launchers only run after you right-click them and choose Allow Launching.
- Icon positions are stored the way Gtk4 Desktop Icons NG does it, so they carry over.
- Image previews appear once Files has made them.
- Copying, moving and trashing go through Files (Nautilus), so it has to be installed.
- Not supported: icons on secondary monitors, touch, screen readers, mounted drives, and stacks.

## Development

```bash
cargo test
cargo clippy --release
./pack.sh        # makes target/deskicons@local.shell-extension.zip
```

Pushing a tag such as `v0.3.1` builds and publishes a release.

## License

[GPL-3.0-or-later](LICENSE)
