# Windows release: portable exe and enterprise scanning

## Building on Windows

Clone into a short folder such as `C:\src\NotePadPro`, or turn on long paths
with `git config --global core.longpaths true`. Tracked paths are up to 96
characters (the IIS demo fixtures, the editor's `text_wrapper` modules).
Cargo's `target\…\build\<crate>-<hash>\out` folders go deeper than that.
Under a long folder such as a deep Desktop or OneDrive path, the checkout
then fails with "Filename too long" (Windows' 260-character limit).

## One portable file

- **No installer and no runtime to install.** The C runtime is linked
  statically (`.cargo/config.toml`, `+crt-static`), so `notepadpro.exe` runs
  on a bare Windows Server without the Visual C++ Redistributable. *Not yet
  verified on a Windows build.*
- **No console window:** release builds use the Windows GUI subsystem
  (`app/src/main.rs`). Probe output still reaches a redirected stdout
  (`notepadpro.exe file > out.txt`).
- **Portable mode:** create a folder named `NotePadPro-data` next to `notepadpro.exe`.
  Settings, History and tracked workspaces then live in it, and nothing is
  written to the user profile or the registry (`crates/np-core/src/paths.rs`). The name is
  deliberately distinctive: a plain `data` folder is common inside site
  folders. Without that folder they go
  to `%APPDATA%\NotePadPro` (settings) and `%LOCALAPPDATA%\NotePadPro` (History,
  workspaces).
  - History holds copies of the configs, connection strings included, so a
    portable `data` folder is as sensitive as the configs themselves.
- **No admin rights needed:** the app never asks for elevation. Editing files
  under `C:\inetpub` still needs whatever rights the user has there.

Build:

```
cargo build --release
```

The result is `target\release\notepadpro.exe`.

## Enterprise security scanning

What a security team usually checks, and where the app stands:

| Check | Status |
|---|---|
| Network access | None. The dependency tree has no HTTP client, TLS or socket crate. `deny.toml` bans them, so one can't creep in. The macOS binary imports no socket, DNS or URL-session function. Repeat the import check on the Windows exe: `dumpbin /imports notepadpro.exe` must not list `ws2_32.dll`, `winhttp.dll` or `wininet.dll`. |
| Known-vulnerable dependencies | `cargo audit` (RustSec database). Not run yet. |
| Licenses, crate sources | `cargo deny check` with `deny.toml`. Not run yet. |
| SBOM | `cargo cyclonedx --format json` produces a CycloneDX bill of materials for the scanner. Not set up yet. |
| Code signing | Unsigned. Sign with the organisation's Authenticode certificate: `signtool sign /fd SHA256 /tr <timestamp-url> /td SHA256 notepadpro.exe`. Unsigned exes trigger SmartScreen and are blocked by many AppLocker / WDAC policies. Seen on a Windows 11 PC with Smart App Control on: Windows blocked even cargo's unsigned build scripts (CodeIntegrity event 3077, os error 4551), so that machine can neither build the app nor run an unsigned copy. |
| Version information | No version resource or manifest is embedded yet. Some scanners and AppLocker publisher rules read the version resource. Adding one needs a Windows build to test (`winresource` in a `build.rs`), so it was left out rather than risk breaking the first Windows build. |
| Defender / AV | Scan the built exe before shipping. |

Release checklist (on the Windows build machine):

```
cargo test --workspace
cargo audit
cargo deny check
cargo build --release
dumpbin /imports target\release\notepadpro.exe
signtool sign /fd SHA256 /tr <timestamp-url> /td SHA256 target\release\notepadpro.exe
```

## Searching on a shared server

Find in Folder (`crates/np-grep`) and the large-log search
(`crates/np-bigfile`) are built to stay out of IIS's way:

- **Few threads:** half the cores, never more than 4.
- **Background priority on every search thread** (`np_core::priority`):
  - Windows: `THREAD_MODE_BACKGROUND_BEGIN`, i.e. lowest CPU priority plus low
    disk-I/O and memory priority. On an idle server it still runs at full
    speed; when IIS needs the CPU or disk, the search yields.
  - macOS: `PRIO_DARWIN_BG` (Apple silicon: efficiency cores, throttled I/O).
  - Linux: nice 10.
- **Cancellable:** Stop, or closing the tab, ends the search within one file.
- **Bounded:**
  - 5,000 hits at most;
  - files over 64 MB are skipped (they belong in the large-file viewer);
  - long lines are cut around the match;
  - files are read, never memory-mapped.

Ripgrep's libraries (`ignore`, `grep-searcher`, `grep-regex`; MIT or
Unlicense) are linked in instead of shipping `rg.exe`. That means one signed
executable, no child process for AppLocker or antivirus to flag, and the
thread and priority controls above, which a separate `rg.exe` would not
follow.

Measured on a 10-core Mac, 63,391 files (1.6 GB) in the OS cache, no match:

| | Time | CPU |
|---|---|---|
| NotePad Pro, 4 threads, background priority | 3.8 s | ~2.8 of 10 cores |
| NotePad Pro, 4 threads, normal priority (for comparison) | 0.9–1.5 s | |
| `rg -j1` | 1.3 s | 1 core |
| `rg -j4` | 0.6 s | 4 cores |
| `rg` (all cores) | 1.0 s | all cores |

Memory: 117 MB after a search that stopped at the 5,000-hit limit (113 MB
before it; peak 125 MB).
