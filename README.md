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
| **Health checks** | JSON the way .NET reads it: comments and trailing commas are fine; duplicate keys (case-insensitive, last wins) are flagged. XML well-formedness with line/column, plus IIS lints: duplicate `<add>` / `<mimeMap>` entries (HTTP 500.19), duplicate connection strings, stdout logging hints. Problems show inline and in the Health panel. |
| **Format / minify** | JSON re-indent keeps comments, key order and number spelling. XML re-indent keeps comments, CDATA, the declaration, entity references and attribute order. Both are one undo step. |
| **Find & replace** | A floating widget in the editor corner (like VS Code); literal or regex, match case, whole word, `$1` / `${name}` captures, `\n` in replacements, all matches highlighted, Replace All is one undo step. |
| **Compare** | With another tab, a file (opened as a tab so both sides stay editable), the saved version, or any history snapshot. On top: the **settings that differ** by key path, ignoring order, whitespace and formatting, with **→ / ←** buttons to copy a value into the other file (missing keys are inserted, one undo step) and *Copy all*. Narrow to one **section** (`ConnectionStrings`, `Logging`, `configuration/appSettings`). **Ignore rules**: key patterns (`ConnectionStrings:*`, `*:Password`) and line regexes, remembered. Below: side-by-side or unified line diff. Secrets are masked by default. Compares of open tabs update live as you edit. |
| **Deployment history** | Every open, save, and *change on disk while open* (a deployment overwriting the file) is snapshotted locally, deduplicated by SHA-256. Label snapshots ("before v2.4"), compare, or restore. |
| **Tracked folders** | *File ▸ Track Folder…* (or the Changes switch in the status bar) takes an initial checkpoint of a site folder. Only text/config files are tracked (`.json .xml .config .yaml .yml .txt .ini .env .toml .ps1 .sql …`); `bin obj logs temp uploads node_modules packages App_Data .git` folders, binaries and files over 2 MB are skipped. Rules are editable per folder. The **Changes** panel (⌘⇧K) lists files added, modified or deleted since the last checkpoint, by you or by a deployment, live. Changes are measured against the last checkpoint *you* made. Take described checkpoints; compare a changed file against the checkpoint it changed in; revert a file; **restore deleted files in one click** (a banner and a notification appear as soon as tracked files disappear, even if the whole folder went; tracked folders stay listed so you can reopen them); restore one file or a whole checkpoint after a preview (restores never delete files and take an automatic checkpoint first, so they can be undone); **blame** shows which checkpoint introduced each line. |
| **Live reload** | Files changed on disk by another program reload automatically (undoable). If you have unsaved edits they are never overwritten: a banner offers Compare / Use disk version / Keep mine, and the disk version is kept in History. |
| **Calm UI** | The side panel only opens when you ask (a status-bar switch, a shortcut, or dropping a site folder, which opens the IIS check); its switches (Health, Keys, History, IIS) live in the status bar and its state is remembered. Word wrap defaults to *auto* (wraps when the editor is narrower than about 110 columns, whatever squeezes it), or pick on/off from the status bar. Encoding and line endings are menus that open upward, with *Reopen with encoding*. Go to line (Ctrl+G) is a small floating bar that jumps as you type. |
| **Byte-exact saves** | UTF-8, UTF-8 BOM, UTF-16 LE/BE and Windows-1252 are detected and written back as found, CRLF/LF preserved, via write-to-temp-then-rename so a failed save never leaves half a config. Encoding and line ending are switchable in the status bar. |
| **Keys panel** | Every setting as a flat key path with its line, filterable; copy one or all as environment variables (`Logging__LogLevel__Default=Warning`) for IIS `environmentVariables` or Docker. |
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

Windows: `cargo build --release` produces `target\release\notepadpro.exe`
(not yet built or tested on Windows; see below).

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
| Open-files sidebar | ⌘B |
| Health / Keys / History / IIS / Changes panels | ⌘⇧M / ⌘⇧O / ⌘⇧Y / ⌘⇧I / ⌘⇧K |
| Compare with file | ⌘⇧D |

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
- Very large files (hundreds of MB) work but are not tuned; this is a config
  editor, not a log viewer.
