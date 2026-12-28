# SwiftExplorer

A fast file manager for Windows 11, written in Rust, that looks and works like
File Explorer and can take its place.

![SwiftExplorer showing a folder](docs/screenshot.png)

It is young (version 0.1) and has been tested by few people on few computers. It
moves and deletes real files, so keep a backup of anything that matters.

## What it does

- Tabs that can be dragged along the strip, to another window or into a new one
- Folder tree, breadcrumbs, Home with pinned folders and favourites, details and preview panes
- All the usual views, grouping, sorting by two columns, filters and extra columns
- Its own menus, Properties window and copy engine, with the menu entries of other programs kept
- Search by name, kind, size and date, and inside files; an optional index of whole NTFS drives
- Zip files as folders, phones, network drives, earlier versions, undo
- OneDrive status, with "Always keep" and "Free up space"
- Pictures, videos and GIFs as desktop background, also from Wallpaper Engine

## Build and run

You need Windows 11, [Rust](https://rustup.rs) and the Visual Studio C++ build tools.

From the top folder of this repository:

    cargo build --release -p swiftexplorer
    target\release\swiftexplorer.exe [folder ...]

`--time` prints how long the start and each folder took. Settings are kept in
`%LOCALAPPDATA%\SwiftExplorer\settings.txt`; set `theme=dark` or `theme=light`
there to stop following Windows.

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

## Backgrounds

Pictures, videos and GIFs have "Set as background" in their menu and on the
toolbar, for all screens, one of them, or the lock screen. "Backgrounds" in the
address bar lists what is there to choose from, with the wallpapers of Wallpaper
Engine if it is installed. Pictures are set through Windows, so its Settings show
the same. A video or GIF is played by a process of ours (`--background`) behind
the icons; it rests while a window covers the screen, starts again at sign-in, and
gives way when another background is chosen in Settings. The lock screen shows
still pictures only: Windows has no way in for anything else.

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

## More

- [docs/CODE.md](docs/CODE.md): what each file does, and the checks
- [docs/FINDINGS.md](docs/FINDINGS.md): how File Explorer works, what is done differently here, and measurements

This project is not affiliated with or endorsed by Microsoft or the makers of
Wallpaper Engine. Their names belong to them.
