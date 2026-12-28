# Taking over the OneDrive folder

SwiftDrive can use a folder that OneDrive synced before, where it is, without downloading it again.

1. Copy what must not be lost, and is not in the cloud, to another drive.
2. `sdctl check <folder>` compares the folder with the cloud. It reads names and sizes only and changes nothing.
3. Unlink this PC in OneDrive's settings. Windows then makes files with content ordinary files and removes
   the online-only ones; those are still in the cloud and come back in step 6.
4. Run the check again. It must end with "Ready for a takeover."
5. `sdctl quit`, then `sdctl takeover <folder>`. This switches to read-only mode.
6. Start SwiftDrive. It links files that match the cloud (it reads them to compare), keeps both versions where
   they differ, and shows the rest as online-only. Nothing is uploaded yet.
7. When it looks right: `sdctl writes on`, then restart SwiftDrive. Files that are only here are uploaded.

`sdctl release <old folder>` stops syncing the folder used before.

The takeover refuses to begin while another program holds the folder, while the old SwiftDrive folder has
changes that were not sent, or when an online-only file is not in the cloud list. The old database is kept as
`sync.before-takeover.db`. Links, and folders that cannot be read, are left alone and not uploaded.

Tested with random made-up folders against a stand-in cloud, and done once for real, after OneDrive had been
unlinked, with a folder of several hundred thousand files.
