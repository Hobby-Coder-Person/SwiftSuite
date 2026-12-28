# Behaviour of the OneDrive sync client for Windows

| | |
|---|---|
| Subject | Microsoft OneDrive for Windows, version 26.218.1108.0006, personal account |
| Studied | December 2026, on one Windows 11 PC |
| Purpose | To build SwiftDrive, an independent client that works with the same service |
| Status | Independent research. Not connected with, reviewed by or endorsed by Microsoft |

## Summary

- The sync engine is `OneDrive.Sync.Service.dll`, hosted by `OneDrive.Sync.Service.exe`. With about
  600,000 files it kept one processor core fully busy for hours while reading, not writing.
- The likely cause is a repeated full read of its state database, about 550 MB in size (inferred).
- Its connection to Explorer uses the documented Windows Cloud Files API, so another program can
  offer the same placeholders, "Free up space" and "Always keep on this device".
- The service limits how fast a client may send requests. The client contains code to handle this.

## 1. Method and evidence

Four sources were used:

1. **Static analysis** of the installed program files with Ghidra and REA: imports, exports, names
   and text strings.
2. **Local state**: copies of the client's own databases, and the settings Windows holds for its folder.
3. **Observation** of the running processes: processor time, memory, and read and write counts.
4. **Experiments** with SwiftDrive, against a stand-in cloud on the same PC and against the real service.

Each finding carries one of these labels:

| Label | Meaning |
|---|---|
| **Observed** | Read directly from the files, the running system or a response of the service |
| **Inferred** | A conclusion from observations that was not confirmed directly |

This document describes behaviour. It contains no program code from OneDrive. Figures about the
account used are rounded.

## 2. Structure of the client

- **Observed.** `OneDrive.Sync.Service.exe` is OneDrive itself, with the sync engine, the tray icon and
  media code. It was formerly `OneDrive.exe`. The engine is in `OneDrive.Sync.Service.dll`.
- **Observed.** `FileSyncFALWB.dll` is the only module that uses the Cloud Files API (`cldapi`).
- **Observed.** Icons, thumbnails, banners and the share command are COM handlers, most of them in
  `FileCoAuth.exe`.
- **Observed.** The Windows 11 context menu comes from a signed package that declares 15 cloud verbs.
- **Observed.** The sync folder is registered with full hydration, with validation required, with folders
  always fully listed, and with in-sync tracking of creation and write times.

## 3. Resource use

Measured with about 600,000 files and 118,000 folders.

| | Observed |
|---|---|
| Memory | about 2.4 GB in four processes at first; later 4.2 GB in the sync service alone |
| Databases | about 550 MB of sync state and a second database of about 490 MB |
| Processor | one full core for 12.5 hours, which is 5% of the 20 logical processors |
| Disk | one thread made about 155,000 reads of 4 KB a second, and no writes |

- **Observed.** The state table has about 100 columns and uses text keys.
- **Inferred.** The columns and keys account for much of the database's size.
- **Inferred.** The read rate, about 600 MB a second, equals reading the whole state database about once a
  second. This points to a repeated query without a usable index. The query was not identified.

An early version of SwiftDrive had the same kind of fault. A test now checks that the queries which
run all the time use an index.

## 4. Sync policy

| | OneDrive | SwiftDrive |
|---|---|---|
| Transfer block | 8,160 KB | 8 MB down, 10 MB up |
| Requests at once | 6 | 16 workers; 6 parts for a large download |
| Finding changes in the cloud | push, and polling every 572 to 3,992 s | polling every 15 s |
| Asks before a mass delete | from 100 files | from 200 items |
| Checksum | QuickXorHash | QuickXorHash |
| Sends only changed parts | yes, for some file types | no |
| Name of a conflict copy | `name-PCNAME.ext` | the same |

Neither program syncs `*.tmp`, `~$*`, `desktop.ini`, `.lock`, `.ds_store` and `*.laccdb`.

## 5. Limits set by the service

- **Observed.** During a large upload the service answered some requests with status 429 and a
  `Retry-After` header. The times asked for were between 5 and about 120 seconds, most often under a
  minute.
- **Observed.** OneDrive's program files contain the `Retry-After` header name, a table for the history of
  slowdowns, and states for throttled uploads and downloads.
- **Inferred.** The official client is therefore throttled too. How often, compared with other
  programs, is not known.
- **Observed.** OneDrive's telemetry names refer to batches of uploads. **Inferred:** it may need fewer
  requests for many small files.

Microsoft's guidance is to [wait as long as the header says](https://learn.microsoft.com/en-us/graph/throttling).
SwiftDrive holds back all its requests until then, for at most 300 seconds at a time.

## 6. Behaviour of the service and of Windows

These points were found while building SwiftDrive.

### Uploads

- **Observed.** A small file sent in one request gets its arrival time as its date. SwiftDrive restores the
  real date with a second request.
- **Observed.** After such uploads the list of versions held two entries for the same content.
  **Inferred:** the change of date is stored as a version of its own.
- **Observed.** With about 300 ms to the service, small files went up at 7 to 10 a second with 16 workers.
  Waiting for answers, not the line, was the limit.
- **Observed.** Larger socket send buffers did not raise the total rate. A test against an unrelated service
  reached the same rate, so the line was the limit.

### Cloud Files API

- **Observed.** Marking a file as in sync by its journal number fails once the file has changed. SwiftDrive
  compares size, time and journal number itself while it holds writers off.
- **Observed.** Renaming a placeholder clears its in-sync mark although nothing was written.
- **Observed.** `CfUpdatePlaceholder` with file details replaces the attributes, pin marks included. With
  `FileAttributes` set to 0 they are kept.
- **Observed.** Handing data to Windows costs about 12 ms a call, whatever its size. Pieces of 1 MB gave
  86 MB/s, pieces of 4 MB about 300 MB/s.

## 7. Cost of SwiftDrive

Measured against a stand-in cloud on the same PC, with 100,000 items.

| | |
|---|---|
| First sync | 7.8 s |
| Memory afterwards / at most | 35 / 140 MB |
| Database | 18.6 MB |
| Restart with a full check | 0.5 s |
| Opening an online-only file of 512 MB | 1.6 s |
| 2,000 small uploads | 2.2 s |

With 20,000 items, handling a change took 2.5 to 3 ms of processor time. At 10 changes a second that
was 0.13% of the PC.

**These figures are not a comparison with OneDrive.** They contain no network delay, and OneDrive was
not timed on the same work.

## 8. Limits of this study

- One version of OneDrive, one PC and one personal account. Work and school accounts were not studied.
- OneDrive's resource use was measured during normal use, not in a controlled test.
- A name or text in a program file shows that a feature exists, not when it is used.
- OneDrive updates itself, so later versions may behave differently.

Microsoft, OneDrive and Windows are trademarks of the Microsoft group of companies.
