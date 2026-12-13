# Sightframe

**A fast, plain, offline editor for macOS and Windows: the Notepad the Mac
never had, that also knows config files, big logs and the IIS server they
end up on.**

<picture>
  <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/files-light.png">
  <img alt="Sightframe on a Mac: production and staging appsettings.json side by side in the sidebar, and the Keys panel showing which file each setting comes from" src="docs/screenshots/files.png">
</picture>

`appsettings.json`, `web.config`, `NLog.config`, a 1.5 GB log at 2 a.m.:
Sightframe opens them fast, tells you what is wrong in words a tired person
can act on, and never phones home. It's written in Rust on
[GPUI](https://www.gpui.rs) and [gpui-kit](https://github.com/longbridge/gpui-component),
and it is a side project built for fun, so expect opinions.

No telemetry, no accounts, no updates checking in. The only time it touches
the network is when you press *Test connection*, which checks that a server
answers on its port. The dependency tree has no HTTP client, TLS or socket
crate, and `deny.toml` keeps it that way.

## Download

[**Get the latest release**](https://github.com/CodedByYou/Sightframe/releases/latest):
`Sightframe-macos.dmg` (Apple silicon, about 10 MB) or
`Sightframe-windows-x64.zip` (one portable `.exe`, about 17 MB).

The builds aren't signed with an Apple or Microsoft certificate yet, so the
first launch needs one extra step:

- **macOS:** open the `.dmg` and drag Sightframe to Applications. The first
  time, macOS says it can't verify it: click *Done*, then **System Settings ▸
  Privacy & Security ▸ Open Anyway**.
- **Windows:** unzip anywhere and run `notepadpro.exe`. If SmartScreen says
  *Windows protected your PC*, click **More info ▸ Run anyway**.

## How fast, how much memory

Time from launch to the file on screen, and the most memory it used along
the way. Release builds; the Mac rows were measured on 2026-11-30 (the
1.5 GB row a few days earlier, with `HUGE=1 scripts/bench.sh`), the Windows
ones on 2026-11-27.

**Mac** (Apple-silicon MacBook):

| File | On screen | Fully checked | Peak memory |
|---|---|---|---|
| `appsettings.json` (4 KB) | 0.12 s | 0.18 s | 115 MB |
| JSON, 26 MB, 1.5 M lines | 0.18 s | 0.36 s | 305 MB (260 MB once settled) |
| Log, 107 MB | 0.19 s | 0.19 s | 120 MB, search 50 ms |
| Log, 1.5 GB | 0.2 s | 0.4 s | 130 MB, search all 11.8 M lines 0.25 s |

About 80 MB of every Mac figure is the window's drawing buffers, the same
for any file. Big logs open in a viewer that reads only the lines on screen,
so a 1.5 GB log costs barely more than a small one.

**Windows** (Windows Server 2025 VM, next to Notepad, medians of 5):

| File | Sightframe | Notepad |
|---|---|---|
| Log, 500 MB | 0.42 s, 26 MB | 1.37 s, 1,020 MB |
| Log, 100 MB | 0.32 s, 23 MB | 0.38 s, 206 MB |
| Small file, 2.5 KB | 0.32 s, 28.5 MB | **0.11 s, 2 MB** |

Notepad wins on a tiny file and it's fair to say so. Windows figures are
private memory, so they're not comparable with the Mac column. How the
memory was brought down is in [docs/json-memory.md](docs/json-memory.md);
`scripts/bench.sh` and `scripts/bench_json.py` reproduce the Mac numbers.

## Why it exists

Deploying to IIS means opening the same five config files on a server,
squinting at which `appsettings.json` is which, and hunting for the one
missing comma that turns into an HTTP 500.19. Notepad doesn't know what a
connection string is. VS Code is heavy for a production box. So: a small
editor that knows these files.

And the Mac never had a Notepad. TextEdit wants to be a word processor,
curls your quotes and asks about rich text; the alternatives are full IDEs or
editors you have to set up first. Sometimes you just want to open a file,
see it plainly, fix one line and close it. Sightframe is that on the Mac
too: quick to open, plain text, saved exactly as it was found.

## What it's good at

- **Tells files apart.** Two `appsettings.json` tabs show `prod/Api` and
  `staging/Api` and a coloured environment dot (red for production).
- **Errors you can act on.** JSON the way .NET reads it (comments and
  trailing commas fine, duplicate keys flagged), XML the way IIS reads it.
  A missing `,` says after which key; an unescaped `&` in a connection
  string is pinpointed before IIS rejects it.
- **Layered settings.** `appsettings.json` + `appsettings.Production.json`
  merged the way .NET loads them, with which file each value came from.
- **Connection strings.** One row per setting, passwords masked, quoting
  and escaping done for you, and *Test connection* says whether the server
  is unreachable, refused or blocked by a firewall, without sending a
  password.
- **Big logs.** Errors / Warnings filters, regex search, *Follow* like
  `tail -f` (it survives log rotation), bookmarks, and *Open lines in
  editor* for the part you care about, all without loading the file.
- **IIS and services.** Application pools, their sites, start / stop /
  recycle (it asks first and names what you'd interrupt), recent recycles
  and crashes from the event log, and a *Read-Only Mode* for when you're
  only looking.
- **History.** Every open, save and *changed on disk by a deployment* is
  snapshotted locally, so "what did this look like before the release?"
  has an answer. Tracked folders show what a deployment added, changed or
  deleted, and put deleted files back in one click.
- **Tabs come back.** Quit, crash or reboot: the tabs and the unsaved
  text come back. On Windows the stored copies are sealed for your
  account with DPAPI.
- **Small pleasures.** Markdown preview with Mermaid diagrams, *Copy View
  as Image* that blanks out secrets, `web.config` snippets (`.https`,
  `.spa`, `.mp4.mime`), byte-exact saves in UTF-8, UTF-16, Windows-1252
  and Windows-1256, right-to-left text that puts the caret where you
  clicked, and an optional typing glow.

The full list, with the details, is in [docs/features.md](docs/features.md).

## A look around

**A web.config that will not load.** The duplicate `<mimeMap>` is underlined,
and the message says what IIS will do (HTTP 500.19) and how to fix it.

![A web.config with a duplicate mimeMap: the error under the line, its message on hover, and the Health panel](docs/screenshots/health.png)

**Staging against production.** The settings that differ, by key, with
buttons to copy a value across, above the line diff.

![Comparing staging and production appsettings.json: three settings differ in the Features section](docs/screenshots/compare.png)

**A 1.5 GB log.** 14.5 million lines, every error found and only those lines
shown, without loading the file.

![The large-file viewer on a 1.5 GB log, filtered to its 21,979 error lines](docs/screenshots/biglog.png)

**IIS on the server.** Pools, the sites and applications each one runs, and
Recycle / Stop that ask first. (Demo data here; on Windows it reads the
server's own IIS.)

![The IIS tab: application pools on the left, ApiPool's settings and its two sites on the right](docs/screenshots/iis.png)

**Markdown with diagrams.** Mermaid drawn in the app's own theme.

![The Markdown preview of a deployment note with a checklist, a table and a Mermaid flowchart](docs/screenshots/preview.png)

## On the Mac

Sightframe started on a Mac and is a proper Mac app, not a port: everything
but the server tools (IIS, Windows services, deploys) works the same there,
so you can edit and check a release's config before it goes near a server.

- **One bar, as in Xcode.** The window buttons, the file's icon and name
  over its folder (and *Edited*), and the command launcher in the middle.
  `NOTEPADPRO_NATIVE_TITLEBAR=1` gives you the system's bar back.
- **Mac keys.** ⌘ shortcuts throughout, ⌘G / ⌘⇧G for next and previous
  match, and the menu bar where you expect it.
- **Light and dark** follow the system, title bar included.
- **No permissions asked.** *Copy View as Image* copies only Sightframe's
  own window (CoreGraphics), so macOS never asks for Screen Recording.
- **Gentle on the battery.** Find in Folder runs its threads at background
  priority, which on Apple silicon puts them on the efficiency cores.
- **Your data.** History and unsaved drafts live in the app's local data
  folder; FileVault encrypts them with the rest of the disk (sealing with
  DPAPI is a Windows thing).

The speed numbers above that don't mention the VM were measured on an
Apple-silicon MacBook.

## Status

| | |
|---|---|
| Windows (the target) | CI builds, tests and starts it on every push to main. The editor, big logs, deploys and the IIS tab have been run on a Windows Server 2025 VM. |
| macOS | Where it's developed and used every day; Apple silicon. CI builds and tests it on request. |
| Linux | Not tried. |
| Releases | [Downloads](https://github.com/CodedByYou/Sightframe/releases/latest) for macOS (Apple silicon) and Windows (x64). Not signed with an Apple or Microsoft certificate yet, so the first launch asks once (see below). |

## Build it

Needs a recent stable Rust (built with 1.100).

```bash
cargo run --release -- path/to/appsettings.json path/to/web.config
```

On macOS, make the app bundle and drop it in Applications:

```bash
scripts/bundle-macos.sh   # target/release/Sightframe.app
```

On Windows, `cargo build --release` makes `target\release\notepadpro.exe`, a
single portable file. Put a folder named `NotePadPro-data` next to it to keep
settings and history there instead of in your profile. (NotePad Pro was the
working name; it lives on in a few file names.)

Tests: `cargo test --workspace`. The editor library is a lightly patched copy
of gpui-kit's `gpui-base` and `gpui-pre` in `vendor/` (see each
`PATCHES.md`); `scripts/vendor_tests.sh` runs their suites.

## How it's put together

```
app/        the GPUI application: tabs, panels, compare, IIS and services UI
crates/
  np-core         encodings, atomic saves, environments, sealing
  np-formats      lenient JSON / XML / YAML, layering, NLog
  np-diff         line and key-path diffs
  np-history      local snapshot store
  np-track        tracked folders and checkpoints
  np-search       find and replace
  np-grep         Find in Folder (ripgrep's libraries)
  np-bigfile      the large-file viewer: line index, streamed search, follow
  np-iis          IIS checks: log folders, pool identity, permissions
  np-iis-manager  IIS pools, sites and applications
  np-services     Windows services
  np-deploy       deploying a published app to an IIS site, with rollback
vendor/     patched gpui-base and gpui-pre
docs/       design notes and measurements
```

Some notes are worth a read on their own:
[where the memory went on a 26 MB JSON file](docs/json-memory.md),
[how saves stay safe](docs/file-safety.md) and
[connection-string parsing checked against .NET on 6,000 strings](docs/connection-strings.md).

## Built with

Sightframe stands on some lovely work:

- [GPUI](https://www.gpui.rs) (from the Zed editor) and
  [gpui-kit](https://github.com/longbridge/gpui-component) by Longbridge:
  the UI, the editor, the windows. Patched copies of two of its crates live
  in `vendor/`.
- [syntect](https://github.com/trishume/syntect): syntax colouring for
  every language. Big JSON files use Sightframe's own lazy colouring so a
  26 MB file opens at once.
- [pele](https://github.com/obsidianmd/pele) by kepano (Obsidian's Mermaid
  renderer, MIT): the diagrams in the Markdown preview, run in
  [QuickJS](https://bellard.org/quickjs/) through
  [rquickjs](https://github.com/DelSkayn/rquickjs) in a separate, sandboxed
  worker process.
- [markdown-rs](https://github.com/wooorm/markdown-rs) for the Markdown
  preview and [resvg](https://github.com/linebender/resvg) for drawing SVG.
- [ripgrep](https://github.com/BurntSushi/ripgrep)'s libraries (`grep-*`,
  `ignore`) for Find in Folder.
- [mimalloc](https://github.com/microsoft/mimalloc), which hands freed memory
  back to the system when you close a big file, and
  [jiff](https://github.com/BurntSushi/jiff) for dates and times.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at
your option. The vendored crates in `vendor/` keep their own Apache-2.0
license, and pele (`app/assets/pele`) its MIT license.
