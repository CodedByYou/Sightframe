# IIS Manager add-on

Status (2026-11-26): milestones 1 and 2 built, plus much more since (sites view,
pool and site settings, new pools and sites, deploy with release folders,
runtime and certificate checks, Windows services). Run and tested on a real
IIS (Windows Server 2025 VM). The *Built* list below describes the first
version only; the README describes the current one.

**Next (planned 2026-11-26):** where each setting comes from (inherited,
overridden, locked across applicationHost.config and the web.config files),
and troubleshooting (worker-process CPU and memory, recycle and crash history
from the event log, clickable 500.19 / 500.3x errors). Both wait on captured
output from a real server, requested from the VM.

## Goal

From inside NotePad Pro, on the IIS server itself:

- See every **application pool** with its state (Started / Stopped / Unknown), .NET
  runtime, pipeline mode and identity.
- See which **sites and applications** each pool runs, with bindings and physical
  path.
- **Start / stop / recycle** a pool; **start / stop** a site.
- **Open** a site's folder in the sidebar, its `web.config` / `appsettings*.json` in
  tabs, its logs folder, or its URL in the browser; **track** the folder in one click.
- Keep the app's existing safety style: show the impact before acting, mark
  production, never act on anything silently.

Out of scope for the first version: remote servers, creating/deleting pools or
sites, editing bindings or certificates.

## Where the data comes from

| Option | Speed | Needs | Verdict |
|---|---|---|---|
| `%windir%\system32\inetsrv\appcmd.exe list … /xml` | ~50–150 ms | IIS installed (always there with IIS) | **Use** |
| PowerShell `IISAdministration` / `WebAdministration` | 1–2 s per call (PowerShell start) | PowerShell modules | Fallback only |
| `Microsoft.Web.Administration` (.NET) | fast | .NET runtime + interop | No: heavy dependency |
| Read `applicationHost.config` directly | instant | read access (admin) | Config only, **no runtime state** |

Commands:

```
appcmd list apppool /xml          name, state, runtime, pipeline
appcmd list apppool /config /xml  + processModel identity, recycling
appcmd list site /xml             id, name, state, bindings
appcmd list app /xml              path, site, app pool, physical path (via vdir)
appcmd list vdir /xml             physical paths
appcmd list wp /xml               worker processes (PID per pool) — optional
appcmd start|stop|recycle apppool /apppool.name:"X"
appcmd start|stop site /site.name:"X"
```

The XML is parsed with the existing `np-formats` XML code, so parsing is
unit-testable on any OS from captured fixtures.

## Elevation

Listing works for administrators; starting, stopping and recycling need an
elevated process.

- Detect elevation at startup (`IsUserAnAdmin` / token query).
- When not elevated, actions show **"Restart NotePad Pro as administrator"**
  (relaunch via `ShellExecute` with `runas`, reopening the current tabs), rather
  than failing.

## Architecture

```
crates/np-iis-manager   (new, UI-free)
  model.rs      AppPool, Site, App, Binding, WorkerProcess, State
  parse.rs      appcmd /xml → model   (tested with fixtures, any OS)
  join.rs       pool ↔ apps ↔ sites ↔ physical paths; folder → pool lookup
  command.rs    the appcmd argument lists for each action (tested)
  run.rs        Windows only: run appcmd, timeouts, error text → message
app/src/iis_ui.rs
  IIS panel gets two tabs: "Pools & sites" (new) and "Log folders" (today's check)
```

The existing `np-iis` (log folders, icacls, identity) stays as is and is
reused: each pool row can show "logs writable ✓ / ✗" for its apps.

## UI sketch

```
IIS — 4 pools · 6 sites                     [Refresh]  auto-refresh 5 s
─────────────────────────────────────────────────────────────────────
● ApiPool          Started   v4.0 · Integrated · IIS AppPool\ApiPool
    Default Web Site/api    C:\inetpub\api          ● Production
        [Open folder] [web.config] [appsettings] [Logs] [Browse] [Track]
  [Recycle] [Stop]
○ ReportsPool      Stopped   No managed code · SpecificUser CORP\svc
    Reports                 D:\sites\reports
  [Start]
```

- Green / grey dot for state; red label for production folders.
- Recycle / Stop ask first, naming every app affected:
  *"Recycle ApiPool? This restarts: Default Web Site/api, Default Web Site/admin."*
- A pool in a failed state (stopped by Rapid-Fail Protection) is highlighted with
  a hint to check the stdout log folder (links to the existing log check).

## Milestones

1. **Read-only list** (pools, sites, apps, state, paths) + open folder / files.
   Unit tests from fixture XML.
2. **Actions**: start / stop / recycle with confirmation and elevation handling.
3. **Integration**: environment labels, track folder, per-app log-folder check,
   jump from an open `web.config` to its pool.
4. *Optional*: worker processes (PID, memory), recent errors for the pool from the
   Windows event log.

## What I need from you

- Run these once on a real IIS server and send the files (they contain no
  secrets, but check before sending): they become the test fixtures.
  ```
  %windir%\system32\inetsrv\appcmd list apppool /config /xml > pools.xml
  %windir%\system32\inetsrv\appcmd list site /xml > sites.xml
  %windir%\system32\inetsrv\appcmd list app /xml > apps.xml
  %windir%\system32\inetsrv\appcmd list vdir /xml > vdirs.xml
  ```
- Decide: local server only for v1 (recommended), or remote servers too (needs
  WinRM / remote PowerShell and credentials — a bigger, separate piece)?

## Built

- `crates/np-iis-manager`: model, `appcmd /xml` parsing, joining
  (pool → sites and applications → folders, bindings, URLs), actions, Windows
  runner (`appcmd` without a console window, elevation check, *Restart as
  administrator* through the UAC prompt). Nine tests run on any OS, against
  `tests/fixtures/demo`.
- **IIS tab** (`app/src/iis_ui.rs`). Open it from the network button in the tab
  bar, which only appears where IIS is installed or the demo is on, or from
  *View ▸ IIS Pools and Sites*.
  - Pools on the left, with state dots and app counts, and a filter that also
    matches site names and folders.
  - The selected pool on the right: runtime, pipeline, identity, start mode and
    worker process, with Start / Stop / Recycle.
  - One card per site or application: production label, folder, bindings,
    site state with Start / Stop site, and buttons for *Open folder*,
    *web.config*, *appsettings*, *Check log folders* (the existing check) and
    *Browse*.
  - Stop and Recycle ask first and name every application affected.
  - Without administrator rights the tab is read-only and offers a restart as
    administrator.
- **Cost:** nothing until opened, and about 0–1 MB with it open (113 MB with
  and without, demo data). States refresh every 5 s, and only while the tab is
  in front. Closing the tab drops everything.
- **Demo on any OS:**

  ```
  NOTEPADPRO_IIS_DEMO=crates/np-iis-manager/tests/fixtures/demo
  ```

  The fixtures are written in appcmd's format, not captured from a real
  server. Actions in the demo change only what is on screen.

**Still to do:**
- Replace the fixtures with real appcmd output (the commands are listed above).
- Jump from an open `web.config` to its pool; worker-process memory; event-log
  errors (the troubleshooting sprint above).
- Track a site folder in one click (today: *Open folder*, then *Track Folder*).

