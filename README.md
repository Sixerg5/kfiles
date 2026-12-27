# kfiles

**Alpha.** kfiles is an early public build. It can still lose data. Keep another copy of anything important, and do not make it your only file manager yet.

kfiles is a file manager for Linux inspired by Files (files-community/files) and Dolphin, written in Rust with
[GPUI](https://github.com/zed-industries/gpui). It is not a line-by-line port. It reimplements that kind of
file-manager UX natively and uses Linux system APIs.

License: MIT. See `LICENSE`.

## Get the Alpha

Source and downloads: https://github.com/Sixerg5/kfiles

The Alpha build is `kfiles-x86_64-alpha.AppImage`.

```bash
chmod +x kfiles-x86_64-alpha.AppImage
./kfiles-x86_64-alpha.AppImage
```

The AppImage needs the host Vulkan, Wayland or X11, fontconfig, and xkbcommon libraries. Mounting USB sticks needs `udisks2`. Video and PDF thumbnails need `ffmpegthumbnailer` or `ffmpeg`, and `pdftoppm`.

## Report a bug

Open an issue at https://github.com/Sixerg5/kfiles/issues

Say what you did, what you expected, and what happened. Include the Alpha AppImage name and whether you are on KDE, GNOME, Wayland, or X11. If a file operation went wrong, say which files were involved and whether Undo or Trash still has them.

## Ported from Files (see PARITY.md)
- **Computer** start page with drives (Quick access and recent files can be turned on in Configure kfiles)
- **Network places**: type `smb://` or `sftp://` in the address bar, pin the share, and reopen it from the sidebar. The Network section stays hidden until you turn it on in Configure kfiles.
- **Session restore** is a setting and stays off until you turn it on
- **Search as you type** in the address bar, with This folder or Everywhere
- **Archives**: create ZIP, tar, tar.gz and 7z
- **Columns layout** (Ctrl+3), List (Ctrl+4), Cards (Ctrl+5) and Adaptive (Ctrl+6), in addition to Details and Icons
- **Status center**: live progress, speed, and time remaining for copy/move, with Pause and Cancel, and an activity list
- **Conflict dialog**: Replace / Keep both / Skip (folders merge on replace)
- **Command palette** (Ctrl+Shift+P): fuzzy-search every command

## Linux integration
- **Devices**: USB sticks and SD cards appear even when not mounted (KDE doesn't auto-mount); click to mount
  through udisks (`udisksctl`, falling back to `gio`), eject button / "Safely Remove" for removable drives,
  GVfs mounts (phones over MTP, SMB/SFTP shares) listed too. Plug/unplug is detected within a couple of seconds.
- **Live refresh**: folders update by themselves when files change (inotify).
- **XDG user directories**: localized or relocated Documents/Downloads/... are found via `user-dirs.dirs`.
- **Desktop requests**: answers `org.freedesktop.FileManager1` (`ShowFolders`, `ShowItems`, `ShowItemProperties`)
  so browsers and other apps can "Show in folder". A second launch hands its paths to the running window.
- **Shared recent files**: opening a file updates `recently-used.xbel` (GNOME/GTK) and KDE `RecentDocuments`.
- **KDE and GNOME settings**: colours, icons, single-click and the default terminal follow kdeglobals when
  present, otherwise GNOME `gsettings`. A user `kfiles.desktop` is installed on launch.
- **Default file manager** is a setting and stays off until you turn it on, so Dolphin or GNOME Files keeps
  handling folders until you choose kfiles.
- Debug aids: `KFILES_DEBUG=1` logs events; `KFILES_LSBLK_FILE=<file>` pretends the devices in a saved
  `lsblk -P -b -o NAME,PATH,LABEL,FSTYPE,SIZE,MOUNTPOINT,RM,HOTPLUG,TYPE,MODEL,PKNAME` listing exist.
- Needs `udisks2` for mounting (standard on KDE and GNOME).

## Animations
Menus, dialogs, the command palette and the status center slide in, folder listings and the Computer page
slide in, the information panel and folders panel slide in when opened, progress and usage bars glide, settings
toggles slide, and the activity indicator pulses while busy. Configure kfiles can turn animations off or set
their speed to Slow, Normal or Fast.

## Features (Dolphin-inspired behaviour)
- **Thumbnails** for images, video, PDFs and AppImages, generated in the background into the shared
  `~/.cache/thumbnails` cache (also used by Dolphin). Videos need `ffmpegthumbnailer` or `ffmpeg`,
  PDFs need `pdftoppm` (poppler). Folders that contain pictures or videos show Dolphin-style previews:
  one large cover, two pictures on the folder face, or a 2×2 grid. Shown in both details and icon view.
- **Context menus** like Dolphin: Open, Open With (from your installed apps), Cut/Copy/Paste, Rename, Trash,
  Compress/Extract, Assign Tags, Add to Places, Properties; folder background menu with Create New,
  Sort By, View Mode. Submenus, icons, shortcut hints and keyboard navigation.
  Properties opens on **General**, then Permissions, then **Details**. For a video, Details lists the full MediaInfo report. Checksums stay beside those tabs when that menu option is on. The window can be resized, and that size is remembered.
  Media files can open in **MediaInfo**, VLC or mpv, and extract audio when those tools exist.
  Text editor, KDE Connect and terminal actions appear when the matching software is installed,
  each with that program's icon. Checksums, hex dump, copy name/location and
  permanent delete stay off until you turn them on in Configure kfiles → **Context menu**.
- **Drag and drop**: between panes, onto folders and Places, from other apps, and (Wayland) out to other apps.
  A plain drop moves the items. Hold Ctrl while dropping to copy instead.
- **Single-click or double-click to open**, defaulting to your KDE or GNOME setting
- **Omnibar** with breadcrumbs, editable with Ctrl+L or Ctrl+F: type a path, filter or search, `?` for file contents, or `>` for commands. Recent folders appear while the address is being edited. Middle-click a breadcrumb to open that folder in a new tab.
- **Tabs and split view (F3)**, **Folders panel (F7)**, **Information panel (F11)**
- **Details, Icons, Columns, List and Cards layouts** (Ctrl+1/2/3/4/5) with zoom (Ctrl+scroll, Ctrl +/-, status bar),
  responsive columns, scrollbars, natural sorting, keyboard search by typing, mouse back/forward buttons,
  middle-click to open in a tab
- **File operations** with background progress and Undo (Ctrl+Z) / Redo (Ctrl+Shift+Z): copy, move, rename, new folder/file, Trash,
  restore, delete permanently, compress/extract. A copy is refused when the destination does not have enough free space.
  Copy and paste work with Dolphin and other apps.
  Opening a folder or file from the command line or a desktop launcher works too.
- **Search**: type in the omnibar to filter, Enter to search subfolders; Ctrl+Shift+F or a `?` prefix searches inside files. Search results show the parent folder; click it to jump there. Optional **tags** stored in `user.xdg.tags` (shared with Dolphin), off until you turn them on in Configure kfiles. Assign Tags can add your own tag names.
- **Archives**: double-click to browse inside zip, tar, 7z, rar, iso and other common formats; copy items out or extract. Drop or paste into a zip, tar, or 7z you are browsing to add files. Rar and iso stay read-only.
- **Preview**: images, PDF pages, video frames, audio details, archive listings, Office/EPUB text, other text files, and a hex view for everything else
- **Rubber-band selection**, **Select by Name** (`*.mp4` and similar), **Filter** for folders, images, or videos, **group by** name/date/type/size, and **per-folder views** (each folder can remember its layout). Details columns can be resized, and those widths are remembered.
- **Bulk rename** (F2 with several items selected): `{name}`, `{stem}`, `{ext}`, `{date}`, `{n}`, `{n:02}`
- **Places, Devices** (with usage bars) and Trash in the sidebar. Drag Places to reorder them.
- **Configure kfiles** dialog (Ctrl+,): click behaviour, thumbnails, hidden files, folders first, tags, icon sizes,
  confirmations, startup folder, status bar, folders panel, folder sizes, theme (system/dark/light), animations and their speed,
  and transparency (clear or blurred backdrop, plus separate opacity for the window, the file listing and menus).
  Layout can hide the command bar, hide the tab strip while one tab is open, switch the address bar to the full path,
  change the sidebar width, choose status-bar contents, and show sizes in the icon grid. Appearance has an interface
  text size. Behaviour can skip the replace prompt (existing files are kept) and turn off middle-click to open a tab.
- Colours, font and icons follow KDE (`kdeglobals`) or GNOME (`gsettings`)

Run with `KFILES_DEBUG=1 ./kfiles-x86_64-alpha.AppImage` to log drag/drop, menu and thumbnail events.

## Keys
| Key | Action | Key | Action |
|---|---|---|---|
| Arrows, Home/End, Shift+arrows | Select | Enter | Open |
| type letters | Jump to matching name | Ctrl+A | Select all |
| Ctrl+C / X / V | Copy / cut / paste | F2 | Rename |
| Delete / Shift+Delete | Trash / delete permanently | Ctrl+Z / Ctrl+Shift+Z | Undo / Redo |
| Ctrl+Shift+N / Ctrl+Alt+N | New folder / file | Alt+Enter | Properties |
| Backspace, Alt+Left/Right/Up | Back / forward / up | F5, Ctrl+R | Refresh |
| Ctrl+T / Ctrl+W / Ctrl+Tab | Tabs | Ctrl+Shift+T | Reopen closed tab |
| Alt+C / Alt+M | Copy / move to other pane | F11 / F7 / Space | Info panel / folders panel |
| Ctrl+L / Ctrl+F | Omnibar (path / search) | Ctrl+Shift+F | Search file contents |
| Ctrl+H | Hidden files | F2 | Rename / bulk rename |
| Ctrl+1 / 2 / 3 / 4 / 5 | Details / icons / columns / list / cards |
| Ctrl+Shift+E | Smart extract | F3 / Tab | Split view / switch pane |
| Ctrl+Shift+P | Command palette | Ctrl +, -, 0 | Zoom |
| F4 | Terminal here | Ctrl+, | Configure |
| Ctrl+Shift+C | Copy path | Ctrl+Q | Quit |

## Build
Rust 1.100+ and these dev packages.

Arch: `sudo pacman -S --needed base-devel clang cmake fontconfig wayland libxkbcommon libxcb vulkan-icd-loader` (optional: `ffmpegthumbnailer poppler zip libarchive`)
Debian/Ubuntu: `sudo apt install build-essential clang cmake pkg-config libfontconfig-dev libwayland-dev libxkbcommon-dev libxkbcommon-x11-dev libxcb1-dev libvulkan1`

    cargo run --release
    ./packaging/build-appimage.sh      # -> dist/kfiles-x86_64-alpha.AppImage

GPUI is pinned by git rev in Cargo.toml. The AppImage does not bundle Vulkan/Wayland/X11 libs.

## Not done yet
Cloud accounts, shelf, and a custom toolbar.
On X11, file copy/paste with other apps needs `xclip`. Wayland uses the compositor clipboard directly.
