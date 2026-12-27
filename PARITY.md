# Feature parity with Files (files-community/files)

Status: done / partial / planned. Updated each batch.

| Files feature | Status | Notes |
|---|---|---|
| Tabs, dual pane | done | |
| Details layout | done | responsive, resizable columns whose widths are remembered; thumbnails |
| Grid (icons) layout | done | zoomable, thumbnails |
| **Columns layout** | done | Miller columns, keyboard Left/Right |
| Cards, List, Adaptive layouts | done | List (Ctrl+4), Cards (Ctrl+5), Adaptive (Ctrl+6) picks Icons for image-heavy folders and Details otherwise |
| **Home page** (quick access, drives, tags, recent files) | done | Start page is Computer and shows Drives by default; Quick access and Recent files are optional in Configure kfiles |
| Sidebar (pinned, drives, tags, trash) | done | drag onto entries, pin/unpin, drag Places to reorder |
| **Status center** (progress, cancel) | done | copy/move show a progress bar, bytes, speed, and time remaining; Pause and Cancel; a copy is refused when the destination is too small; the status bar keeps the copied/moved confirmation after the center closes |
| **Conflict dialog** (replace / keep both / skip) | done | folders are merged on replace |
| **Command palette** (Ctrl+Shift+P) | done | not yet merged into the address bar ("omnibar") |
| Omnibar (path + search + commands in one box) | done | path, filter/search, `?` contents, and `>` commands share one bar; recent folders appear while editing the address |
| Tags (colour tags, tag search, sidebar) | partial | 6 preset tags plus custom names via `user.xdg.tags`; hidden until enabled in Configure kfiles; no AND/OR search |
| Preview / details pane | done | images, PDF, video, audio, archives, Office/EPUB text, other text, and a hex fallback; Space toggles the panel |
| Properties dialog | done | Resizable tabs: General, Permissions, Details, and Checksums; the window size is remembered |
| Archives: compress / extract | done | ZIP, tar, tar.gz and 7z create; extract via bsdtar/unzip/7z/tar; Ctrl+Shift+E smart extract; double-click browses zip/tar/7z/rar/iso. Drop or paste adds files to zip, tar, and 7z |
| Live refresh (inotify) | done | folders update when files change outside the app |
| Devices: USB / SD cards, eject, phones, shares | done | unmounted sticks listed (lsblk), mounted via udisks, GVfs mounts shown |
| Undo | done | rename, move, copy, create, trash; Redo is Ctrl+Shift+Z |
| Drag and drop (in, out, between panes) | done | A plain drop moves; Ctrl copies. Dropping into a writable archive adds the files |
| Git integration (branch, status, commit columns) | partial | Branch and dirty count in the status bar; per-file Git column in Details. No commit UI |
| Folder sizes | done | optional in Configure kfiles; calculated in the background |
| Group by | done | name, date modified, type, size |
| Rubber-band / checkbox selection | done | drag a box to select; optional checkboxes in Configure kfiles; Select by Name matches `*.mp4` and similar patterns; Filter narrows the folder to folders, images, or videos |
| Reopen closed tab | done | Ctrl+Shift+T |
| System clipboard file copy/paste | done | text/uri-list and GNOME cut/copy on Wayland; X11 needs xclip |
| Open path from command line | done | folders open, files open their folder and get selected; `file://` URIs work; a second launch reuses the running window |
| Desktop file-manager API | done | `org.freedesktop.FileManager1` ShowFolders/ShowItems/ShowItemProperties; claimed when Files is the default or the name is free |
| Shared recent files | done | writes GTK `recently-used.xbel` and KDE `RecentDocuments` |
| Per-folder views | done | each folder remembers layout, sort and grouping unless "same layout everywhere" is on |
| Content search | done | Ctrl+Shift+F searches text inside files up to 2 MB; results show the parent folder and clicking it jumps there |
| Bulk rename, "Open with" chooser | partial | bulk rename with patterns; Open With already lists installed apps |
| Context menu integrations | done | Open With, MediaInfo, players, editor, KDE Connect; noisy extras (checksums, hex dump, copy name/location, permanent delete) are off by default |
| Shelf, custom toolbar | planned | |
| Custom folder icons | done | Set Icon writes a Dolphin `.directory` icon |
| Image tools (rotate, set as wallpaper) | done | Rotate with jpegtran or ffmpeg; wallpaper via plasma-apply-wallpaperimage, GNOME gsettings, or feh |
| Cloud drives, FTP / network | partial | smb, sftp, ftp and WebDAV via gio; saved in the Network sidebar. No cloud-provider accounts |
