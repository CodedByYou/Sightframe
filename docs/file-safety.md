# Saving files safely

How NotePad Pro writes files, what survives a save, and what has been tested
where. Code: `crates/np-core/src/file.rs` (`save_atomic`),
`crates/np-core/src/encoding.rs`, and `write_doc_checked` in
`app/src/workspace.rs`.

Status words used below:

- **tested (macOS)**: covered by a test that ran here;
- **written for Windows**: Windows-only code or tests that have not been compiled or run yet;
- **needs a Windows run**: behaviour we expect but have not checked.

## Atomic saves and recovery after interruption

Each save writes the new bytes to `.<name>.notepadpro-<pid>.tmp` in the same
folder, flushes them to disk, then puts that file in place of the original in
one step: `rename` on macOS/Linux (followed by a flush of the folder), and
`ReplaceFileW` on Windows. If the save is cut short, the original is either
untouched or fully replaced. That is tested for a killed process. Power loss
and a full disk are covered by the same design (the new file is complete and
flushed before it replaces anything) but were not tested.

- **Kill test (tested, macOS):** `crates/np-core/tests/interrupted_save.rs`
  kills a process 60 times while it saves a 1.4 MB file in a loop. After every
  kill the file was one whole version. 36 of the kills landed mid-save and left
  a temporary file; `interrupted_saves` found each one.
- **Concurrent reads (tested, macOS):** while 131 saves ran, another thread
  read the file 23,220 times and always got a whole version.
- **Interrupted saves are kept:** when a file is opened, any temporary file an
  earlier interrupted save left beside it is moved into History, labelled
  "Interrupted save", and the user is told. Files written in the last 10
  seconds are left alone, since another window may still be saving. The finding
  is tested; moving the file into History in the app has not been exercised. It may hold edits the crash would
  otherwise have lost. If it can't be stored, the message names the file
  instead of deleting it.
- **Before every save**, the version on disk is copied into History. That is
  the fallback for the in-place writes below. History skips files over 16 MB.
- **Unsaved edits are not recovered after a crash yet.** That would need
  hot-exit style backups of open tabs, which don't exist; see *Not covered*.

**In the app (save probe, `NOTEPADPRO_PROBE_SAVE=1` on scratch copies):**

| File | Save without edits | Save after adding a line |
|---|---|---|
| UTF-8 BOM, CRLF, Arabic | file untouched | bytes match, still UTF-8 BOM + CRLF |
| UTF-16 LE, CRLF | file untouched | bytes match, still UTF-16 LE + CRLF |
| Windows-1252, CRLF | file untouched | bytes match, still Windows-1252 + CRLF |
| Mixed CRLF/LF | file untouched | saved, every line now CRLF (as intended) |

Also found and fixed on the way: opening a file with mixed line endings from
the command line crashed the app at startup (the notice was pushed before the
window existed). Notices now appear on the next frame.

## Encoding, BOM and line endings

A file is decoded to text plus how it was stored (UTF-8, UTF-8 BOM, UTF-16
LE/BE, Windows-1252, Windows-1256; LF, CRLF or CR), and saved back the same
way.

- **Byte-identical round trips (tested):**
  - 20,000 random byte strings, with and without each BOM;
  - every encoding × line ending, with and without a final newline, with Arabic
    and emoji text;
  - edge files: empty, BOM only, a single newline, no final newline.

  Each one is written back byte for byte, unless the case below applies.
- **When a round trip can't be exact, the app says so:**
  - Bytes that are invalid in the file's encoding (bad UTF-8 after a UTF-8 BOM,
    broken UTF-16) show as U+FFFD. The status bar says *Invalid bytes*, and
    saving asks first. "Reopen with encoding" keeps the original bytes.
  - Files with mixed line endings show *Mixed line endings*. Saving an edited
    one converts every line to the most common ending.
- **Saving an unchanged file writes nothing**, so an untouched file (mixed
  endings included) stays exactly as it was. Picking a line ending for a mixed
  file counts as a change.
- **Not handled:** UTF-16 without a BOM is refused as binary (its NUL bytes look
  binary). PowerShell and Visual Studio write UTF-16 with a BOM.

## Permissions and ACLs

| | macOS / Linux | Windows |
|---|---|---|
| Mode bits | kept (**tested**) | n/a |
| Owner, group | kept when allowed (root, or already ours) | owner: not listed as kept by ReplaceFileW (not run) |
| ACL | macOS: kept, `copyfile` (**tested**) / Linux: **not kept** | kept by `ReplaceFileW` (test written, not run) |
| Extended attributes / alternate data streams | macOS: kept / Linux: not kept | kept by `ReplaceFileW` (not run) |
| Creation time, encryption, compression | n/a | kept by `ReplaceFileW` (not run) |
| Symlinks | the link is kept; its target is written (**tested**) | same code path (not run) |
| Hard links | **broken** (the file is replaced) | broken (not run) |
| Read-only file | refused with a clear message, file unchanged (**tested**) | same check on the read-only attribute (not run) |

**Folders the user can't create files in.** On IIS servers a user often has
Modify on `web.config` but can't create files in the site folder. The temporary
file then can't be created, so the save writes the file in place: it overwrites
the bytes of the existing file and keeps its permissions (**tested**, macOS).

**Other cases that also write in place:**
- An ACL forbids replacing the file but allows writing to it (**tested**, macOS,
  "deny delete").
- Windows refuses the replace with access denied (no right to delete the file
  or re-apply its ACL), or with a sharing violation because another program
  reads the file without delete sharing while allowing writes (written for
  Windows, not run).

An in-place write is not atomic, but the History copy taken just before covers
an interruption.

## Concurrent editing and locked files

- **Changed by someone else while open:** files are checked every 1.5 seconds.
  - A clean tab reloads, and the previous version goes into History.
  - A tab with unsaved edits shows a banner: *Compare*, *Use disk version*,
    *Keep mine*.
- **Changed in the 1.5 seconds before a save:** Save now compares the file's
  timestamp and size with what the tab read, and asks *Overwrite / Cancel*
  before replacing someone else's version. Either way it is copied into
  History first. Save As over an existing file doesn't ask: the user chose
  it in the dialog. The question itself has not been exercised in the app;
  it is a modal prompt, which the benchmark windows avoid.
- **Two NotePad Pro windows on one file:** same as any other program.
  Temporary files carry the process id, so they don't collide.
- **Locked files (Windows):** these are files another program holds open
  without letting others write, such as a running w3wp, a virus scanner or a
  backup agent.
  - Save retries for about 0.4 s in all.
  - If the file is still locked, it reports *open in another program that does
    not allow changes* and changes nothing.
  - Test written, **needs a Windows run**.
  - Reading a log that IIS is writing works: files are opened with read, write
    and delete sharing.
- **Partial-failure codes from `ReplaceFileW`:**
  - A backup name is passed, so 1175 and 1176 leave both files under their own
    names. 1175 is retried like a lock.
  - On 1177 the original sits at the backup name, and the code moves it back.
  - Written from the API documentation; not run.

## What still needs a Windows machine

1. `cargo test --workspace` on Windows. It runs the ACL test (an explicit
   `IIS_IUSRS` entry must survive a save) and the locked-file test.
2. Kill test on NTFS: `cargo test -p np-core --test interrupted_save`.
3. Saving over SMB shares (`\\server\c$\inetpub\...`): `ReplaceFileW` on a
   network share has not been exercised.

## Not covered

- Hot exit: unsaved edits survive a crash only if they were saved. Backups of
  open tabs would hold connection strings and other secrets, so they would go
  in the local data folder (or `NotePadPro-data\` in portable mode) and be offered, not
  opened automatically, on the next start.
- Hard links are broken by every save, as in most editors that save atomically.
