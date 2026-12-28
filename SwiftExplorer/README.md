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
| `columns.rs` | The extra detail columns |
| `mft.rs` | NTFS index and its elevated helper |
| `cloud.rs` | OneDrive status, keep / free up space |
| `drive.rs` | SwiftDrive: sync state, links, pictures of online-only files |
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
| `replace.rs` | Opening folders and Win+E here instead of in File Explorer, and back |
| `app.rs` | Input, commands, window |
| `app/tabs.rs` | Dragging tabs: along the strip, between windows, into a new window |

## In place of File Explorer

"…" → Options → "Use SwiftExplorer for folders and Win+E". It is off until
chosen, for the current user only, and the same entry puts back what was there.
The desktop, taskbar and the Open and Save windows of programs stay Windows' own.

The icon is drawn by `assets/make_icon.py`.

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

- Screen readers see only the items that are on screen.
- Copying onto a phone, moving things off one, zips with a password or rare compression, and Outlook attachments are left to Windows, with its own windows. Copying from a phone is ours but has not been tried with a real one.
- Changes inside a zip cannot be undone. A zip inside a zip opens as a read-only copy.
- The Recycle Bin itself is Windows' own (used without its windows).
- Undoing a step that needed administrator rights asks for them again.
- Sharing and drive tools, and "Add a network location", open Windows' own windows.
- Windows lets only its own Settings page change which program opens a file type.
- Office and similar previews come from the handler their program installed. PDF pages are drawn here.
- Explorer's folder options for the desktop and taskbar are not here.
