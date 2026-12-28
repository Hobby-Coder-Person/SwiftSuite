# SwiftDrive

A OneDrive sync program for Windows, in Rust, built from a study of how the
installed OneDrive client behaves ([research](research/onedrive-sync-client.md)).

**Experimental.** It has been in use on one personal account with several hundred thousand items. Keep a
backup, and begin with read-only mode and a folder of its own. It is an independent project, not connected
with Microsoft, and works with personal accounts only.

## Set up

    cargo build --release -p swiftdrive

The programs are then in `target\release` of the repository. Keep `swiftdrive.exe` and `sdctl.exe` together.

1. Register a free app of your own at https://entra.microsoft.com (App registrations):
   personal Microsoft accounts, platform "Mobile and desktop applications",
   redirect address `http://localhost`. Copy the application (client) ID.
2. `sdctl root D:\SwiftDrive`: an empty folder, not your present OneDrive folder.
3. `sdctl login <client-id>`: the browser opens; the token is stored encrypted for your Windows user.
4. `sdctl register`: navigation pane, status icons and menu entries in Explorer.
5. Start `swiftdrive.exe`. It lists everything as online-only and **changes nothing in the cloud**.
6. When you trust it: `sdctl writes on`, then restart it.

`sdctl` alone lists all commands. `sdctl unregister` undoes step 4.
Settings are in `%LOCALAPPDATA%\SwiftDrive\settings.txt`: root, writes, poll (seconds),
mass_delete (ask above this many), workers, only.

`sdctl only <folder>` lets it change the cloud inside one folder only, which is a good way to begin;
`sdctl only off` ends that. Restart it after either.

To use the folder OneDrive syncs now, where it is, see [docs/TAKEOVER.md](docs/TAKEOVER.md).

## What it does

- Files on demand: placeholders, download on open, Always keep, Free up space
- Two-way sync; both sides changed gives a second copy "name-PCNAME.ext"
- Renames and moves without transferring content
- Deletions of 200 or more items wait for your yes; cloud deletions go to the Recycle Bin
- Checks each fully downloaded file against its hash; continues large uploads after a restart
- Sends new and changed files first, and small files beside large ones; waits when the service asks it to
- Window above the tray icon (left click, or start the program again): status with speed, all figures
  of an upload (files, data, time left), progress of each file, recent files (kept over a restart), what can't be synced, storage used, resume, held
  deletions, links to the folder, the website and the recycle bin
- Tray menu (right click, or the gear): sync now, pause for 2/8/24 hours, start with Windows, quit
- Copy link, View online; in [SwiftExplorer](../SwiftExplorer) also earlier versions and pictures of
  online-only files. Any program can use the same [control protocol](docs/PROTOCOL.md)

## Source

| File | Holds |
|---|---|
| `engine.rs` | Compares disk, database and cloud; decides and runs the work |
| `cf.rs`, `hydrate.rs` | Windows cloud files: placeholders, download on demand |
| `graph.rs`, `auth.rs` | Microsoft Graph and sign-in |
| `db.rs`, `watch.rs`, `hash.rs`, `rules.rs` | State, disk changes, QuickXorHash, names |
| `shell.rs`, `tray.rs`, `popup.rs`, `ipc.rs` | Explorer, tray icon and its window, control |
| `copy.rs`, `takeover.rs` | Figures of an upload, taking over OneDrive's folder |
| `mock.rs`, `bench.rs` | Stand-in cloud, measurements |

## Checks

    cargo test -p swiftdrive
    cargo run --profile fast -p swiftdrive --bin sdbench -- 100000

The tests need an NTFS drive. They register folders with Windows inside `target` and remove them again, and
use a stand-in cloud, never a real account.

## Missing compared with OneDrive

- Work and school accounts and SharePoint (left out on purpose: this is for personal use)
- Shared-folder shortcuts, OneNote notebooks, Personal Vault
- Co-editing of open Office files
- Sending only the changed part of a large file (the whole file is sent)
- Desktop/Documents/Pictures backup, a version history window of its own, bandwidth limits, choosing folders
- Push notices: it asks every 15 seconds instead
- The short Windows 11 menu and Explorer thumbnails of online-only files need a signed
  package; the extra entries are under "Show more options"

## Not verified

Large deletions on a real account, the Recycle Bin path, paths over 260 characters.
