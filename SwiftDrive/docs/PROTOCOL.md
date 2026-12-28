# Control protocol

Pipe `\\.\pipe\SwiftDrive.<Windows user name>`, UTF-8, this computer only.
Send one line of tab-separated words, read until the pipe closes.
Answers begin with `ok` or `error<TAB>reason`, except `activity` and `problems`,
which are plain rows. A request this version does not know gets
`error<TAB>unknown request`, so a program can leave out what depends on it.

| Request | Answer |
|---|---|
| `status` | `ok`, then `key<TAB>value` lines: state, text, root, queued, running, downloads, held, problems, up, down, readonly; after an upload also copying and `copy …`: files, bytes, both left, speed, time (`?`: not known yet) |
| `activity` | `time<TAB>what<TAB>path`, newest first |
| `problems` | `path<TAB>reason` |
| `link<TAB>path` | A view link that works for **anyone who has it** |
| `web<TAB>path` | Address in OneDrive on the web |
| `thumb<TAB>path` | A local JPEG showing the file, which is not downloaded |
| `drive` | `ok`, then `key<TAB>value` lines: used, total (bytes), owner. Answers at once with what was last heard, or `not known yet` |
| `moves` | `ok`, then a row for each file on its way: `up` or `down`, bytes done, size, path |
| `versions<TAB>path` | `ok`, then a row for each earlier version, newest first: ID, time, size |
| `getversion<TAB>path<TAB>ID` | A local copy of that version, kept for a day |
| `restoreversion<TAB>path<TAB>ID` | Makes it the present one, which becomes a version. Refused in read-only mode, outside the `only` folder, and while the file has changes that were not sent |
| `pause`, `resume`, `sync`, `quit` | `pause<TAB>hours` (1 to 168) ends by itself |
| `show` | Opens the window above the tray icon |
| `confirm`, `restore` | Delete the held items from the cloud, or bring them back |

state: ok, syncing, paused, starting, held, problems, error.

## Finding SwiftDrive

`sdctl register` writes these for the current user, and `sdctl unregister` removes them. Other
programs may rely on them, whether SwiftDrive is running or not.

Key `HKCU\Software\Classes\AllFilesystemObjects\shell\SwiftDrive.web`:

| Value | Holds |
|---|---|
| `AppliesTo` | The synced folder: `System.ItemPathDisplay:~<"C:\Example\"` |
| default value of `command` | The program: `"C:\Path\swiftdrive.exe" web "%1"` |

While SwiftDrive is running, `root` in the answer to `status` is the folder in use.
