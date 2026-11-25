# NotePad Pro

A small, fast, fully offline editor for the files you touch during deployments:
`appsettings*.json`, `web.config`, `*.csproj`, `NLog.config` and plain text.
Built in Rust on [GPUI](https://www.gpui.rs) with [gpui-kit](https://github.com/longbridge/gpui-component).
No network access, no telemetry, no accounts.

## What it does

| | |
|---|---|
| **Tabs that tell files apart** | Two open `appsettings.json` tabs show the folder that differs (`prod/Api`, `staging/Api`) and a coloured environment dot (name on hover). The path bar is a clickable breadcrumb with that folder highlighted, plus one-click chips to jump to the other same-named file. |
| **Open-files sidebar** | A full-height left column listing open files grouped by deployment folder with their environment badge, so `prod/Api` and `staging/Api` sit side by side. The toggle stays in the top-left corner whether it is open or closed (⌘B); remembered. |
| **Environment labels** | Production, Staging, UAT, QA, Test, Development detected from the file name (`appsettings.Production.json`) or folders (`…\prod\…`, `Api-Staging`), shown as a coloured dot and name (red for production) in the tabs, sidebar and path bar. |
| **Layered settings** | Any `name.json` + `name.{Environment}.json` set (`appsettings`, `auth`, `ocelot`, …) is understood the way .NET loads it. The Keys panel's **Effective** view shows the merged result, which file each value came from, and the base value it overrides. Keys that exist only in an environment file are flagged as possible typos (`Featrues:…`). |
| **Languages** | JSON, XML (`.config`, `.csproj`, …) and YAML are understood: health checks, keys, folding, compare. Click the language in the status bar to pick one (an Untitled tab can become JSON), or choose from INI, TOML, PowerShell, Batch, Shell, SQL, Markdown, HTML, CSS, JavaScript, C#. YAML is checked (syntax errors, duplicate keys, tabs) but never reformatted, since rewriting YAML loses comments. |
| **Health checks** | JSON the way .NET reads it: comments and trailing commas are fine; duplicate keys (case-insensitive, last wins) are flagged. XML well-formedness with line/column, plus IIS lints: duplicate `<add>` / `<mimeMap>` entries (HTTP 500.19), duplicate connection strings, stdout logging hints. Problems show inline (a squiggle under the whole key, value or tag at fault) and in the Health panel, each with **where** it is: the key path (`Logging:LogLevel:Default`, as .NET names it) or element path (`configuration/system.webServer/handlers`). Messages name the culprit: a missing `,` says after which key and marks where it goes; an unclosed `{` or `<appSettings>` names the object or element left open and links to the line where it was opened, including when a misplaced `}` closed the wrong object; an unquoted attribute value or an unescaped `&` in a connection string (which IIS rejects with 500.19) is pinpointed. XML stops at the first well-formedness error, as IIS does. |
| **Connection strings** | *Edit ▸ Edit Connection String…* (or the gear on a connection string in the Keys panel) shows one row per setting, password masked with a show toggle. Type any password, `;` `"` `'` `&` `<` `\` included: the value is quoted only if it has to be, then escaped for the file (`\\` and `\"` in JSON, `&amp;` and `&quot;` in web.config), and a preview shows exactly what will be written. Everything else in the string and the file stays byte for byte, and Apply is one undo step. Entity Framework strings open on the SQL connection inside. The reader follows .NET's own rules, checked against .NET on 6,000 strings. The Health panel catches what makes an app fail when it connects: `Password=ab;cd` (the password silently becomes `ab`; one click puts it in quotes), an unclosed quote, a misspelt setting (`Databse` → did you mean `Database`?), Integrated Security next to a User ID or Password (which SQL Server ignores), and `\S` or `\t` in a JSON server name (`.\SQLEXPRESS` must be `.\\SQLEXPRESS`). The Keys panel and compares hide only the secret parts (`Server=sql01;Password=••••`). **Reuse:** save a connection to a library on this computer (passwords and keys are never saved), then *Add Connection String…* or *Saved Connection Strings…* puts it into another project's `appsettings.json` or `web.config`, creating the `ConnectionStrings` section if needed. Copy as raw text, JSON, XML attribute or `ConnectionStrings__Name=` environment variable. |
| **Folding** | Fold arrows appear next to the line numbers on hover for every multi-line JSON object/array, XML element and YAML block; Fold All ⌘K ⌘0, Unfold All ⌘K ⌘J. **Expand object to lines / Collapse object to one line** (JSON, right-click or Format menu) turns `{ "Name": "File", "Args": { … } }` into indented lines and back. |
| **Format / minify** | JSON re-indent keeps comments, key order and number spelling. XML re-indent keeps comments, CDATA, the declaration, entity references and attribute order. Both are one undo step. |
| **Find & replace** | A floating widget in the editor corner (like VS Code); literal or regex, match case, whole word, `$1` / `${name}` captures, `\n` in replacements, all matches highlighted, Replace All is one undo step. |
| **Compare** | With another tab, a file (opened as a tab so both sides stay editable), the saved version, or any history snapshot. On top: the **settings that differ** by key path, ignoring order, whitespace and formatting, with **→ / ←** buttons to copy a value into the other file (missing keys are inserted, one undo step) and *Copy all*. Narrow to one **section** (`ConnectionStrings`, `Logging`, `configuration/appSettings`). **Ignore rules**: key patterns (`ConnectionStrings:*`, `*:Password`) and line regexes, remembered. Below: side-by-side or unified line diff. Secrets are masked by default. Compares of open tabs update live as you edit. |
| **Deployment history** | Every open, save, and *change on disk while open* (a deployment overwriting the file) is snapshotted locally, deduplicated by SHA-256. Label snapshots ("before v2.4"), compare, or restore. |
| **Tracked folders** | *File ▸ Track Folder…* (or the Changes switch in the status bar) takes an initial checkpoint of a site folder. Only text/config files are tracked (`.json .xml .config .yaml .yml .txt .ini .env .toml .ps1 .sql …`); `bin obj logs temp uploads node_modules packages App_Data .git` folders, binaries and files over 2 MB are skipped. Rules are editable per folder. The **Changes** panel (⌘⇧K) lists files added, modified or deleted since the last checkpoint, by you or by a deployment, live. Changes are measured against the last checkpoint *you* made. Take described checkpoints; compare a changed file against the checkpoint it changed in; revert a file; **restore deleted files in one click** (a banner and a notification appear as soon as tracked files disappear, even if the whole folder went; tracked folders stay listed so you can reopen them); restore one file or a whole checkpoint after a preview (restores never delete files and take an automatic checkpoint first, so they can be undone); **blame** shows which checkpoint introduced each line. |
| **Live reload** | Files changed on disk by another program reload automatically (undoable). If you have unsaved edits they are never overwritten: a banner offers Compare / Use disk version / Keep mine, and the disk version is kept in History. |
| **Welcome & folders** | An empty tab shows a welcome screen with Open file / Open folder / Track folder / Theme and recent files. Dropping a folder (or File ▸ Open Folder…) lists its config files in the sidebar, using the same allowlist as tracking. Right-click a tab for Close others / Close saved / Copy path / Reveal / Compare with…. |
| **Themes & size** | NotePad Pro Light and Dark by default, following the system (the title bar follows the theme too), plus Catppuccin, Tokyo Night, Gruvbox, Solarized, Ayu, Everforest and Flexoki (NotePad Pro ▸ Theme…). Text size ⌘+ / ⌘− / ⌘0 or the status-bar size menu. Sidebar and side panel widths are resizable by dragging their edge. All remembered. |
| **Windows integration** | NotePad Pro ▸ *Add to Explorer “Open with” menu* writes per-user registry entries (no admin): “Open with NotePad Pro” on files and folders, and NotePad Pro in “Open with” for `.config .json .xml .yaml .txt .ini .env .toml .log`. *Set as Default Editor…* opens Windows' Default apps page (Windows doesn't let apps make themselves default). |
| **Calm UI** | Clicking the error/warning count in the status bar jumps to the next problem. The side panel only opens when you ask (a status-bar switch, a shortcut, or dropping a site folder, which opens the IIS check); its switches (Health, Keys, History, IIS) live in the status bar and its state is remembered. Word wrap defaults to *auto* (wraps when the editor is narrower than about 110 columns, whatever squeezes it), or pick on/off from the status bar. Encoding and line endings are menus that open upward, with *Reopen with encoding*. Go to line (Ctrl+G) is a small floating bar that jumps as you type. |
| **Byte-exact saves** | UTF-8, UTF-8 BOM, UTF-16 LE/BE, Windows-1252 and Windows-1256 (Arabic) are detected and written back as found (a file that is not UTF-8 opens as Windows-1256 on a Windows machine set to Arabic, else Windows-1252), CRLF/LF preserved, via write-to-temp-then-rename so a failed save never leaves half a config. Encoding and line ending are switchable in the status bar. A save that would lose characters (Arabic typed into a Windows-1252 file) is refused with a message instead of writing `&#1601;`-style codes. |
| **Keys panel** | Every setting as a flat key path with its line, filterable; copy one or all as environment variables (`Logging__LogLevel__Default=Warning`) for IIS `environmentVariables` or Docker. |
| **Large logs** | Files over 48 MB, and `.log`/`.txt` files over 8 MB, open in a read-only **large-file viewer** that never loads the file into memory: it keeps a small line index and reads only the lines on screen, so a 1.5 GB log shows its first page in ~0.2 s at ~130 MB of memory, and scrolls anywhere instantly (tested to line 30,000,000). Search (literal or regex, match case) takes ~0.25 s for all 11.8 M lines of a 1.5 GB log, with progress and Stop (keeps the hits found so far). It uses at most half the CPU cores and never more than 4, so it stays light on a production server; up to 5 million hits are kept (~230 MB peak when nearly every line matches). **Errors / Warnings** one-click filters, **Only matching** to show just hit lines, ↑↓ through hits, go to line, `50%` or `end`, **Follow** (like `tail -f`, survives log rotation), bookmarks, copy line, and **Open lines in editor** to pull the 20,000 lines around the selection into a normal tab. UTF-8 and UTF-16 logs, Arabic included; the file stays writable by IIS while open, and a log rotated by rename is picked up again. |
| **Find in Folder** | ⌘⇧F (Ctrl+Shift+F) searches every text file under a folder: literal or regex, match case, whole word, file filter (`*.config, *.json`), with live progress and Stop. Results are grouped by file with the match highlighted; click to open at that line. Built on ripgrep's libraries (linked in, no `rg.exe`). Written for shared servers: at most 4 threads (half the cores), every search thread at background priority (on Windows also low disk-I/O priority; on Apple silicon the efficiency cores), files read rather than memory-mapped, binaries, `.git` and `node_modules` skipped, files over 64 MB skipped, and a 5,000-hit limit. Closing the tab stops the search. The IIS tab's *Search* button searches a site's folder. |
| **IIS pools and sites** | On the server, an IIS tab (network button in the tab bar) lists every application pool with its state, .NET runtime, pipeline, identity and worker process. Under each pool are the sites and applications it runs, with their folders, bindings and site state. Start / Stop / Recycle a pool and start / stop a site; Stop and Recycle first name every application they interrupt. One click opens a site's folder, its `web.config` or `appsettings*.json`, its log-folder check, or its URL. Read-only without administrator rights, with a *Restart as administrator* button. About 1 MB with the tab open, nothing otherwise. |
| **IIS check** | For a site folder: finds the log folders (web.config `stdoutLogFile`, Serilog file sinks, NLog `fileName`), works out the app pool identity from `applicationHost.config`, checks NTFS write access with `icacls`, and gives you the exact fix commands. |

## Layout

```
app/                 the GPUI application (UI only)
  main.rs            window, theme, menus
  actions.rs         commands, key bindings, menu bar
  workspace.rs       state and behaviour: tabs, saving, file watching, find, compare, history
  document.rs        one open file and its derived state
  find.rs            find / replace bar
  chrome.rs          tab strip, sidebar, path bar, find / go-to bars, status bar
  compare.rs         compare model: sections, ignore rules, copy across
  panels.rs          Health, Keys, History, IIS panels and the compare layout
  settings.rs        remembered preferences (panel, wrap, sidebar, ignore rules)
  track_ui.rs        tracked-folder state and the Changes panel
crates/
  np-core            decode/encode, atomic save, tab labels, breadcrumbs, environments
  np-formats         lenient JSON + XML: check, format, minify, flatten, set values; layering
  np-diff            line diff, key-path diff, secret detection
  np-history         offline snapshot store
  np-search          literal/regex find and replace
  np-iis             log folders, app pool identity, icacls parsing, fix commands
  np-track           tracked folders: scan rules, checkpoints, status, restore, blame
```

The `np-*` crates have no UI dependency and carry the unit tests
(`cargo test --workspace`).

## Build

Needs a recent stable Rust: gpui uses `std::hint::cold_path`, so 1.94 fails; built and tested with 1.100.

```bash
cargo run --release -- path/to/appsettings.json path/to/web.config
```

macOS app bundle:

```bash
scripts/bundle-macos.sh          # → target/release/NotePad Pro.app
```

Windows: `cargo build --release` produces `target\release\notepadpro.exe`,
a single portable file with the C runtime linked in. Put a folder named
`NotePadPro-data` next to it to keep settings and History there instead of the
user profile.
Signing, scanning and the release checklist are in
[docs/windows-release.md](docs/windows-release.md). Not yet built or tested on
Windows; see below.

Saves are atomic and keep the encoding, BOM, line endings, permissions and ACLs.
What is tested where is in [docs/file-safety.md](docs/file-safety.md).

## Speed

Measured with `scripts/bench.sh` on an Apple-silicon MacBook (release build):
time from process start to the first frame with the file shown, and peak memory.

| File | Size | First frame (checks ready) | Peak memory | Search all lines |
|---|---|---|---|---|
| appsettings.json | 4 KB | ~135 ms (ready ~210 ms) | ~115 MB | |
| generated JSON | 26 MB | ~140 ms (ready ~0.35 s) | ~325 MB peak, ~275 MB retained | |
| generated log (large-file viewer) | 102 MB | ~200 ms (indexed ~0.2 s) | ~120 MB | ~30 ms |
| generated log (large-file viewer) | 1.5 GB | ~200 ms (indexed ~0.4 s) | ~130 MB | ~0.25 s |

Health checks, key lists and folding for big files finish in the background
after the first frame. Ten files open together (three 26 MB JSON, 26 MB XML
and YAML, a 102 MB log, small configs) take ~430 MB, and closing them gives the
memory back (~170 MB), cycle after cycle (see
[docs/json-memory.md](docs/json-memory.md), *Closing files*). Logs and files over 48 MB open in the large-file viewer
(see *Large logs* above); before it existed the 102 MB log took ~920 MB.
Numbers above are warm: app and file already in the OS cache (a 10-core Mac,
search on 4 threads). **Cold**, the first launch after a reboot, measured with
`COLD=1 scripts/bench.sh` (clears the cache with `sudo purge` before every run,
so the app, fonts and file all come from disk):

| File | Size | First frame (ready) | Search all lines |
|---|---|---|---|
| appsettings.json | 4 KB | ~0.4–0.57 s (~0.5–0.65 s) | |
| generated JSON | 26 MB | ~0.6 s (~1.5–1.7 s), measured before the JSON memory work | |
| generated log | 102 MB | ~0.55–0.68 s (indexed ~0.03 s later) | ~35 ms |
| generated log | 1.5 GB | ~0.67–0.69 s (indexed ~0.3 s later) | ~0.29 s |

A cold start costs ~0.3–0.5 s more, the same for every file: that is loading
the app and the system graphics and font libraries from disk. The 1.5 GB log is
indexed from disk at ~5 GB/s on this SSD; on a server with a slower disk the
first screen still shows at once, and the line count and search catch up at
disk speed. `HUGE=1 scripts/bench.sh` adds the 1.5 GB case. There is no Windows Notepad comparison yet: run
`scripts\bench-windows.ps1` on a Windows machine to time both side by side.

## Keys

`⌘` is Ctrl on Windows/Linux.

| | |
|---|---|
| New / Open / Save / Save As | ⌘N / ⌘O / ⌘S / ⌘⇧S |
| Close tab / Reopen closed | ⌘W / ⌘⇧T |
| Next / previous tab | Ctrl+Tab / Ctrl+⇧Tab |
| Find / Replace | ⌘F / ⌘⌥F (Ctrl+H on Windows) |
| Next / previous match | Enter or F3 / ⇧Enter or ⇧F3 (also ⌘G / ⌘⇧G on macOS) |
| Format document | ⌥⇧F |
| Go to line | Ctrl+G |
| Word wrap | ⌥Z |
| Fold all / unfold all | ⌘K ⌘0 / ⌘K ⌘J |
| Text size | ⌘+ / ⌘− / ⌘0 |
| Open-files sidebar | ⌘B |
| Health / Keys / History / IIS / Changes panels | ⌘⇧M / ⌘⇧O / ⌘⇧Y / ⌘⇧I / ⌘⇧K |
| Compare with file | ⌘⇧D |
| Find in Folder | ⌘⇧F |

Drop files or a site folder onto the window to open them.

## Known gaps

- **Windows has not been built or run yet.** It is the IIS target, so this matters most: the code avoids Unix-only APIs and strips `\\?\` paths, but file dialogs, the `icacls` permission check and the app pool lookup have only been exercised with recorded output in tests.

- `icacls` output is parsed in English; localized Windows principal names may
  not match.
- Reading `applicationHost.config` needs an elevated process; otherwise type
  the app pool identity in the IIS panel.
- Tracked folders are scanned every 1.5 s while the app is open; changes made
  while it is closed show up on the next scan, but intermediate versions in
  between are not captured. Blame works per checkpoint, not per save.
- History only knows versions NotePad Pro saw. For older deployments use
  *Compare ▸ Compare with File…*.
- Section-scoped line diffs are JSON only; for XML a section narrows the key list
  and the line diff shows the whole file.
- Copy → / ← cannot create a missing XML element (only attributes and text of
  existing ones) or a missing JSON array.
- The IIS tab (app pools, their sites, start/stop/recycle, opening a site's
  files) is built but has only run against sample data, not a real IIS. See
  [docs/iis-manager-plan.md](docs/iis-manager-plan.md).
- The large-file viewer is read-only. A big JSON file (tens of MB) is edited in
  the normal editor: colouring, health check and folds are lazy or streamed
  (see [docs/json-memory.md](docs/json-memory.md)), but the editor library
  still keeps ~100–140 bytes of layout per line (~170 MB for 1.5 M lines).
  Big XML/YAML files (8 MB and up) open without colouring (the language menu
  turns it on). Untitled tabs use the library's colouring.
- Documents over 1 MB are not exposed to screen readers as one value (a
  patched gpui-base, see `vendor/gpui-base/PATCHES.md`; exposing them made
  memory explode while any accessibility client was connected).
- Switching a JSON file's tab to another language recreates its editor (the
  lazy JSON colouring cannot be swapped back in place), so that tab's undo
  history starts afresh.
- The large-file viewer reads UTF-8 and UTF-16 only: a big log saved in
  Windows-1256 shows its Arabic as garbled characters there (IIS writes UTF-8
  logs by default). Arabic in the code font looks a little spaced out, since
  every character gets the same width.
- Search results in the large-file viewer are a snapshot: lines appended while
  following are not added to the hit list until you search again.
