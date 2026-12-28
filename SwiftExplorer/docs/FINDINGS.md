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

## Sync status and SwiftDrive

Seen in `MicrosoftWindows.Client.FileExp` (`FileExplorerExtensions.dll`), `Windows.FileExplorer.Common.dll`
and `windows.storage.dll`: the sync button is not part of `explorer.exe`. A provider hands over one object
(`IStorageProviderStatusUISource`) with fixed parts, and Explorer draws them.

| Part of Explorer's flyout | Here |
|---|---|
| State, label and icon | First line of the OneDrive menu, the button's picture, the tree |
| Sync status command | "Can't be synced", "Delete them from OneDrive too", "Bring the deleted items back" |
| Storage used and total | `drive` request |
| More information | Files sent and left, time left |
| Primary and secondary commands | View online, sync now, pause, recycle bin, open SwiftDrive |

- An item's Status comes from attributes, which know neither errors nor progress. Explorer has the
  provider's own properties for those; here they come from SwiftDrive (`problems`, `moves`) and
  also mark the folders above.
- Explorer needs a signed package before it shows thumbnails of online-only files. Asking
  SwiftDrive (`thumb`) does not, and leaves the file online-only (attributes checked before and after).
- Requests go over a pipe on worker threads: once a second with a synced folder on screen, else
  every ten seconds. A SwiftDrive that does not know a request answers `unknown request`; that
  part is then left out.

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

## Network

- The Network folder finds devices within about 2 seconds, but its list only
  ends after about 30. Explorer shows items as they arrive, and so do we.
- The folder's own properties are nearly empty. Category, IP address and MAC
  address can be asked for one at a time (`IShellItem2::GetProperty`, format
  `656a3bb3-ecc0-43fd-8477-4ae0404a96cd`, 12292, 12297 and 12294). Maker and
  model come from the device itself, by its UPnP identifier.
- Names of shell places start with `::`, whose second letter looks like that of
  a drive path. Test for `::` first.

## Changes from outside

- Registering for shell notifications on the Recycle Bin gave nothing when
  files were recycled from here. The bin is a folder on each drive,
  `$Recycle.Bin\<user's SID>`, and watching those works for everyone's changes.
- Drives coming and going do arrive as shell notifications.

## Zips and phones

- Windows takes 2.2 s to list a zip of 10,000 files. Reading its table of
  contents directly takes under 0.1 s, window included.
- The shell's data object for things in a zip offers no file paths
  (`CF_HDROP`), but `SHCreateShellItemArrayFromDataObject` gives their names.
- A phone's files are named under This PC: `::{20D04FE0-...}\\\?\usb#...`. They
  are read through `BHID_Stream`; the size has to be checked at the end, since
  an unplugged phone looks like the end of the file.
- Files taken out of a downloaded zip must be given its `Zone.Identifier`.

## Home

- "Unpin" (`unpinfromhome`) exists only on Home's own entry for a folder. The
  same folder or drive found by its path fails with 0x80070483. Folders that
  are there from use, not pinned, need `removefromhome`.

## Previous versions and PDF

- Dated snapshots are listed with `FSCTL_SRV_ENUMERATE_SNAPSHOTS` (0x144064)
  on `\\localhost\X$\`, and restore points as `HarddiskVolumeShadowCopyN`.
- Ending a process normally after `Windows.Data.Pdf` was used can hang, so the
  program saves its settings and then ends itself.

## Taking Explorer's place

Tried on build 26300. All of it is under `HKCU\Software\Classes`.

- `Folder\shell\open` and `explore`, with a plain command and an empty
  `DelegateExecute`, catch folders, drives, This PC, Network, the Recycle Bin,
  libraries, `\\server\share`, `file:` links, `start .` and Shell.Application.
  Open and Save windows still move about in place. `CompressedFolder` and
  `ArchiveFolder` catch archives, `CLSID\{52205fd8-…}\shell\opennewwindow`
  Win+E, the taskbar button and `explorer.exe` with nothing after it.
- `explorer.exe <path>`, `/select,` and `/root,` never ask the registry. The
  started process hands over to `explorer.exe /factory,{75dff2b7-…}` and is gone
  before a window exists, so the only one who knows the place is that window.
  The helper makes it see-through on creation, asks it, and closes it. What was
  to be selected is selected by the time the window can be asked.
- `SHOpenFolderAndSelectItems` ("Show in folder") is in windows.storage.dll and
  uses shell32's `SHOpenOrGetFolderView`: `IShellWindows::FindWindowSW` with
  `SWC_BROWSER`; if nothing is found, ShellExecuteEx on the folder, and another
  look **only when a window is registered**, for at most 20 s, then E_ABORT. So
  the place must be known at `Register`: `RegisterPending` first. From the window
  it takes `Document`, asks that for the service `IFolderView` as `IShellView`,
  and calls `SelectItem`.
- Downloads, Desktop, Documents and the like have two item IDs that Windows does
  not see as equal: a short one (`SHParseDisplayName`, `shell:Downloads`) and the
  long one from the desktop down (`IShellFolder::ParseDisplayName`, which Chrome
  uses). `FindWindowSW` compares them as they are. Explorer registers a window
  under the ID it was opened with. A command line cannot get that: `%I` is a
  heap address cut to 32 bits on 64-bit Windows. So a new window is registered
  under both for 21 s, and after that under the long one, as Explorer does for a
  path. Test with real programs' way of asking, not only with one's own.
- An `explorer.exe` restart empties the list; windows register again on
  `TaskbarCreated`.
- A program run as administrator would start our window with its rights. Explorer
  does not, so such a call goes to the helper, which has the ordinary ones.
- A fresh Windows has no VCRUNTIME140.dll: the C runtime is linked in
  (`.cargo/config.toml`).

## Administrator steps

- The elevated copy reports how to undo its work through a pipe that the asker
  made. It opens the pipe with `SECURITY_IDENTIFICATION`, so a listener cannot
  borrow its rights, and only the answer from that very process is believed.

## Backgrounds

- `IDesktopWallpaper` sets pictures, for each screen, and slide shows. It waits for
  Explorer, so it never answers while that restarts.
- Message 0x052C to `Progman` makes Windows draw the wallpaper apart from the
  icons. Since 24H2 both layers are inside `Progman`; before, the wallpaper had a
  `WorkerW` of its own. A window put between them is behind the icons.
- When Explorer ends, it takes child windows of `Progman` with it. A Media
  Foundation player that lost its window never lets go of it, so the process
  starts anew.
- `Windows.System.UserProfile.LockScreen` sets the lock screen, with a still picture. Nothing else can be drawn there.
- Wallpaper Engine is driven with its own commands (`-control openWallpaper`).

## Small things of Explorer's

- Favourites on Home: the verb `pintohomefile` adds a file; `unpinfromhomefile`
  removes it and exists only on Home's own entry. `System.Home.IsPinned` tells.
- Searches made before are in `Explorer\WordWheelQuery`, typed addresses in
  `Explorer\TypedPaths`.
- What the details pane lists is `System.PropList.PreviewDetails` of the file.
- Pictures of folders of 256 pixels come with colours that are not multiplied by
  their alpha when only folders are inside: white where they are clear.
- `ShellExecute` completes names: with `x.ps1` beside a folder `x`, opening `x`
  opens the script.
