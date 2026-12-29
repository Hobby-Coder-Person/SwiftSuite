# The code

## Files in `src`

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
| `app.rs` | The window: its state, messages and start |
| `app/navigate.rs`, `app/tree.rs`, `app/view.rs` | Tabs and places; the folder tree; columns, order and filters |
| `app/input.rs`, `app/edits.rs`, `app/drops.rs` | Mouse and keyboard; text boxes; dropping |
| `app/menus.rs`, `app/commands.rs`, `app/acts.rs` | What menus hold; what commands do; what must run after them |
| `app/settings.rs`, `app/outside.rs` | The settings file; the window as other programs see it |
| `app/tabs.rs` | Dragging tabs: along the strip, between windows, into a new window |

The icon is drawn by `assets/make_icon.py`.

## Rules it keeps to

- The window's thread never touches a disk, a network or a pipe. Workers do, and
  send back messages.
- The app's state is borrowed only while it changes. Whatever runs its own message
  loop (menus, drags, other programs' verbs) is queued as an `Act` and run afterwards.
- Every window is a process of its own.

## Checks

Run these in the `SwiftExplorer` folder:

    cargo test --lib
    cargo run --profile fast --example verify_sort      order against the shell
    cargo run --profile fast --example verify_cloud     OneDrive status against the shell
    cargo run --profile fast --example copy_bench <new folder> <new folder on another drive>   against the shell's engine
    cargo run --profile fast --example drop_check  <empty folder>
    cargo run --profile fast --example clip_check  <empty folder>
    cargo run --profile fast --example dialog_bench <file>...   Properties and menu against stock, on a hidden desktop
    cargo run --profile fast --example net_probe        what a shell folder lists, and when
    cargo run --profile fast --example slow_cloud <new folder> <file> <seconds> [fail]   an online-only file that arrives slowly; for a virtual machine
    cargo run --profile fast --example explorer_bench   paths on stdin, times Explorer's own view

Format with `cargo fmt` and keep `cargo clippy --all-targets` free of warnings.
Several examples open windows or change the folders they are given: read the
first lines of each before running it.
