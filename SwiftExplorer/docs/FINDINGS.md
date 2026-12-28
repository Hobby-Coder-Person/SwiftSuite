# How Windows File Explorer works, and what this app does instead

Source: Ghidra decompilation of `ExplorerFrame.dll`, `shell32.dll` and
`windows.storage.dll` with Microsoft's public symbols (Windows 11, build 26200).

| Area | Explorer | SwiftExplorer |
|---|---|---|
| Listing | `CFileSysEnum` / `CEnumFiles`: `NtQueryDirectoryFile`, 64 KB buffer, then a WIN32_FIND_DATA and an item ID (PIDL) for every file | `GetFileInformationByHandleEx`, 256 KB buffer, names packed in one block, no per-file objects. PIDLs are built only for the selection |
| Navigation | `CShellBrowser::_NavigateToPidl`: one at a time, posted to the UI thread; returns busy while another runs | Worker thread per load; a newer navigation cancels the older one |
| Sorting | `StrCmpLogicalW` per comparison, up to 4 sort columns | `LCMapStringEx` sort keys built in parallel, same order |
| Cloud status | From attributes and reparse tag; `System.StorageProviderState` | Same rules in `cloud.rs`. Folders whose attributes are ambiguous are looked up through the shell in the background |
| Menus, copy engine, icons, previews | Shell COM | The same shell COM, so extensions and OneDrive verbs keep working |

## Cloud status values (`System.StorageProviderState`)

1 online-only, 2 in sync, 3 always kept, 4 pending upload, 9 excluded, 10 pending.

An online-only folder can have exactly the same attributes and reparse tag as an
available one. That is why `cloud::needs_shell` exists.

## Fast index

`mft.rs` reads the NTFS master file table directly, written from the public
description of the format. It needs administrator rights, so it runs in a small
elevated helper reached over a named pipe; the app itself stays unelevated.

Three ways of reading are tried in turn: plain raw reads, unbuffered raw reads,
then `FSCTL_GET_NTFS_FILE_RECORD`. Windows can refuse raw reads of a volume with
"The request is not supported" even to an administrator; one test drive did.

Measured: 556,695 items in 0.5 s (record by record) and 3.5 million in 5 s (raw).
A whole-drive name search of the larger drive took 19.5 s without the index.
The index also lists names inside folders the user cannot open.

WizTree uses the same approach. Its licence forbids decompiling, disassembling
or reverse engineering it, so its code was not examined beyond a scan of the
text strings in the program file.

## Menus and Properties

Explorer cannot show its classic menu before every installed extension has
answered `QueryContextMenu` (65-100 ms here once warm, 300-600 ms the first
time). Ours is on screen at once with our own entries. The extensions are asked
on another thread, and their entries are added underneath, so nothing moves
under the pointer. Room is kept for as many as that kind of item had last time.

Measured with `dialog_bench` (window on screen, median of repeats / first use):
our Properties 9-11 / 63-80 ms, stock 52-57 / 167-170 ms.

Things that cost time to find:

- `SetEntriesInAcl` with `REVOKE_ACCESS` leaves "deny" entries in place. They
  are deleted one by one instead.
- A file with no permission list at all lets everyone in. Adding one entry to
  it would shut out everybody else, so that is refused.
- A property store open for writing and one open for reading wait for each other
  on pictures. Ask what is writable first, close it, then read.
- `tar.exe` misreads names outside the system code page. Zip files are handled
  in Rust; other archives are passed under a plain-named hard link.
- On a desktop without the text input service, every new window waits two
  seconds for it. The benchmark turns that service off for both sides.

## Copying, moving and deleting

`IFileOperation` works through files one at a time with a lot of shell work for
each. `files.rs` walks the tree on one thread and copies small files on up to
eight (one on a hard disk, where parallel reads only move the heads).

Rules, each with a test in `src/files/tests.rs`:

- Name clashes are found and asked about before anything is changed.
- A replacement is copied beside the old file and swapped in when complete.
- A source is deleted only after its copy is complete and of the same size.
- Links are handled as links. A folder reached under two names is recognised.
- Test builds refuse to move or delete anything outside the tests' own folders.

Things that cost time to find:

- `CopyFile2` can report an error before it has made the new file. Cleaning up
  "our" half-finished copy then deletes the file that was already there. Only
  `STREAM_STARTED` with a destination handle proves that the file is ours.
- `IFileOperation` told not to ask destroys an item that is too big for the
  Recycle Bin, and `PreDeleteItem` still calls it "recycle if possible". The
  size has to be compared with the bin's limit first.
- Moving a folder that has something open inside it fails with "access denied",
  the same as missing permission.

## Moving tabs between windows

Each window is its own process. A dragged tab goes over as text in a
`WM_COPYDATA` message: folder, view, history, selection, scroll position and
search. It is closed in the old window only after the other one has answered
that it has it, so a refusal (an older build, a window run as administrator)
leaves the tab where it was. A tab that is pulled out starts a new process with
the same text on its command line, which limits it to about 32,000 characters.

- The only tab of a window drags the whole window with `SC_MOVE | HTCAPTION`,
  so that Windows' snapping still works. That loop ends at once unless a real
  mouse button is held, so posted messages cannot test it.
- Windows sends the capturing window the real pointer position whenever windows
  below change. Simulated drags are only reliable on a desktop of their own.
