# SwiftExplorer

A file manager for Windows 11 in Rust that looks and works like File Explorer.

    cargo build --release
    target\release\swiftexplorer.exe [folder ...]

`--time` prints how long the start and each folder took. Settings are kept in
`%LOCALAPPDATA%\SwiftExplorer\settings.txt`; set `theme=dark` or `theme=light`
there to stop following Windows.

## Layout

| File | Job |
|---|---|
| `engine.rs` | Listing, sorting, search |
| `query.rs` | What can be typed in the search box: `kind:picture size:>1mb OR date:today` |
| `find.rs` | Words inside files, from Windows' search index; searches made before |
| `columns.rs` | The extra detail columns |
| `mft.rs` | NTFS index and its elevated helper |
| `cloud.rs` | OneDrive status, keep / free up space |
| `drive.rs` | SwiftDrive: sync state, problems, transfers, storage, links, versions, pictures of online-only files |
| `menu.rs` | Our menus: a small window that is drawn like the rest |
| `exts.rs` | Menu entries of other programs, loaded and run on their own thread |
| `props.rs`, `info.rs` | Properties window; the facts it shows and the changes it makes |
| `preview.rs` | Preview pane: pictures, text, folder contents |
| `files.rs` | Copy, move, delete, rename and undo |
| `archive.rs` | Zip contents: listing, taking out, changing; copying from phones |
| `versions.rs` | Earlier versions of files |
| `netdrive.rs` | Windows for connecting and disconnecting network drives |
| `pdf.rs` | PDF pages for the preview |
| `jobs.rs` | Their window: progress, name clashes, problems, confirmations |
| `shell.rs` | Recycle Bin, clipboard, drag and drop, icons |
| `work.rs` | Background threads |
| `model.rs` | Tabs, selection, view layout |
| `gfx.rs`, `ui.rs` | Drawing |
| `access.rs` | What screen readers see (UI Automation) |
| `replace.rs` | The switch that puts us in File Explorer's place, and back |
| `handover.rs` | What Windows hands us to open, and what goes back to Explorer |
| `helper.rs` | The process that stands by for programs that start `explorer.exe` themselves |
| `announce.rs` | Our windows in Windows' list of folder windows, for "Show in folder" and scripts |
| `backdrop.rs` | Desktop and lock screen backgrounds; the player for videos and GIFs |
| `wallengine.rs` | Wallpapers from Wallpaper Engine |
| `app.rs` | Input, commands, window |
| `app/tabs.rs` | Dragging tabs: along the strip, between windows, into a new window |

## In place of File Explorer

"…" → Options → "Use SwiftExplorer in place of File Explorer", or
`swiftexplorer --replace on|off`. It is off until chosen, for the current user
only, and turning it off puts back what was there. While it is on, folders,
drives, archives, Win+E, the taskbar button, `explorer.exe <anything>`, search
links and "Show in folder" of other programs all open here, and other programs
find our windows as they find Explorer's. Hold Shift for the original.

A helper (`--helper`, no window, starts at sign-in) catches programs that start
`explorer.exe` by name. The Control Panel, the desktop, the taskbar and the Open
and Save windows of programs stay Windows' own.

The icon is drawn by `assets/make_icon.py`.

## Backgrounds

Pictures, videos and GIFs have "Set as background" in their menu and on the
toolbar, for all screens, one of them, or the lock screen. "Backgrounds" in the
address bar lists what is there to choose from, with the wallpapers of Wallpaper
Engine if it is installed. Pictures are set through Windows, so its Settings show
the same. A video or GIF is played by a process of ours (`--background`) behind
the icons; it rests while a window covers the screen, starts again at sign-in, and
gives way when another background is chosen in Settings. The lock screen shows
still pictures only: Windows has no way in for anything else.

## Checks

    cargo test --lib
    cargo run --profile fast --example verify_sort      order against the shell
    cargo run --profile fast --example verify_cloud     OneDrive status against the shell
    cargo run --profile fast --example copy_bench <new folder> <new folder on another drive>   against the shell's engine
    cargo run --profile fast --example drop_check  <empty folder>
    cargo run --profile fast --example clip_check  <empty folder>
    cargo run --profile fast --example dialog_bench <file>...   Properties and menu against stock, on a hidden desktop
    cargo run --profile fast --example net_probe        what a shell folder lists, and when
    cargo run --profile fast --example explorer_bench   paths on stdin, times Explorer's own view

## Known gaps

- Programs that start `explorer.exe C:\folder` take about half a second, as with Explorer itself: it opens unseen first. If the helper is stopped, Explorer's window shows.
- Search links understand a name and a place, not the longer query language.
- Screen readers see only the items that are on screen.
- Copying onto a phone, moving things off one, zips with a password or rare compression, and Outlook attachments are left to Windows, with its own windows. Copying from a phone is ours but has not been tried with a real one.
- Moving a file that has extra data stored beside it to a drive that cannot keep that data asks first; a copy drops it without a word.
- Changes inside a zip cannot be undone. A zip inside a zip opens as a read-only copy.
- The Recycle Bin itself is Windows' own (used without its windows).
- Undoing a step that needed administrator rights asks for them again.
- Sharing and drive tools, and "Add a network location", open Windows' own windows.
- Windows lets only its own Settings page change which program opens a file type.
- Office and similar previews come from the handler their program installed. PDF pages are drawn here.
- Explorer's folder options for the desktop and taskbar are not here.
- Wallpaper Engine must have been started once from Steam before it takes commands. Its scenes are drawn by itself; its videos also play here without it.
- Searches cannot be saved, pins cannot be put in another order by dragging, and each window has its own undo.
- Not followed: names from `desktop.ini`, right-to-left layout, translations, policies that hide drives, and Explorer's settings for drive letters, friendly dates and merge questions.
