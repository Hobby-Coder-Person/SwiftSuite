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
| `mft.rs` | NTFS index and its elevated helper |
| `cloud.rs` | OneDrive status, keep / free up space |
| `drive.rs` | SwiftDrive: sync state, links, pictures of online-only files |
| `menu.rs` | Our menus: a small window that is drawn like the rest |
| `exts.rs` | Menu entries of other programs, loaded and run on their own thread |
| `props.rs`, `info.rs` | Properties window; the facts it shows and the changes it makes |
| `preview.rs` | Preview pane: pictures, text, folder contents |
| `files.rs` | Copy, move, delete, rename and undo |
| `jobs.rs` | Their window: progress, name clashes, problems, confirmations |
| `shell.rs` | Recycle Bin, clipboard, drag and drop, icons |
| `work.rs` | Background threads |
| `model.rs` | Tabs, selection, view layout |
| `gfx.rs`, `ui.rs` | Drawing |
| `app.rs` | Input, commands, window |
| `app/tabs.rs` | Dragging tabs: along the strip, between windows, into a new window |

## Checks

    cargo test --lib
    cargo run --profile fast --example verify_sort      order against the shell
    cargo run --profile fast --example verify_cloud     OneDrive status against the shell
    cargo run --profile fast --example copy_bench <new folder> <new folder on another drive>   against the shell's engine
    cargo run --profile fast --example drop_check  <empty folder>
    cargo run --profile fast --example clip_check  <empty folder>
    cargo run --profile fast --example dialog_bench <file>...   Properties and menu against stock, on a hidden desktop
    cargo run --profile fast --example explorer_bench   paths on stdin, times Explorer's own view

## Known gaps

- No screen-reader (UI Automation) support for the custom-drawn list.
- Phones, zip contents and Outlook attachments are not files on a disk. Windows copies those, with its own windows.
- The Recycle Bin itself is Windows' own (used without its windows).
- After a step that needed administrator rights, that step cannot be undone here.
- Properties has no Sharing, Previous Versions, Customise or drive Tools pages.
- Windows lets only its own Settings page change which program opens a file type.
- PDF, Office and similar previews come from the handler their program installed.
- No customisable detail columns, Gallery page or Libraries.
