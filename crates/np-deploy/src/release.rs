//! Release folders: a site deployed by switching, not by overwriting.
//!
//! ```text
//! Site\                    the site's folder (stays real, keeps its name)
//!   logs\                  data folders stay real, where tools watch them
//!   current  ─────────┐    junction; IIS serves Site\current
//!   .releases\        │
//!     web.config      │    refuses every request (while Site\ is served)
//!     releases.json   │    the manifest (outside every release)
//!     r1795620000\  ◄─┘    a release: the app's files…
//!       logs ──────────►   …and links back to the real data folders
//! ```
//!
//! A deploy builds the next release beside the current one while the site
//! keeps serving: unchanged files are hard links (instant, no space),
//! configuration files are copies (an edit to one release never changes
//! another), new files come from the package, and files the application
//! wrote are carried over. Then `current` is pointed at it and the pool is
//! recycled (IIS does not notice a repoint by itself). Rolling back is
//! pointing it back.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use crate::link;

pub const RELEASES: &str = ".releases";
pub const CURRENT: &str = "current";
const MANIFEST: &str = "releases.json";

/// Refuses every request under `.releases` (it is only reachable while the
/// site's own folder is still the one served): no verb is allowed.
pub const DENY_ALL: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<!-- Sightframe: release folders are never served from here. -->\n<configuration>\n  <system.webServer>\n    <security>\n      <requestFiltering>\n        <verbs allowUnlisted=\"false\" />\n      </requestFiltering>\n    </security>\n  </system.webServer>\n</configuration>\n";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReleaseState {
    /// Being built (or the build stopped): never switched to.
    Building,
    Complete,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Release {
    pub id: String,
    pub state: ReleaseState,
    /// Unix seconds.
    pub created: u64,
    /// What it was built from (a package folder; empty for the first one).
    #[serde(default)]
    pub package: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Manifest {
    /// Folders the application writes to (`logs`, `App_Data`): real folders
    /// in the site's folder, linked from every release.
    pub data: Vec<String>,
    /// Oldest first.
    pub releases: Vec<Release>,
    /// The release served before the last switch (rolling back goes there).
    #[serde(default)]
    pub previous: Option<String>,
    /// A switch whose recycle was not confirmed: `(from, to)`. IIS may serve
    /// either until the pool recycles.
    #[serde(default)]
    pub switching: Option<(String, String)>,
}

/// A site deployed by release folders.
pub struct Releases {
    /// The site's own folder (`Site\`).
    pub site: PathBuf,
    pub manifest: Manifest,
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn err(what: &str, e: impl std::fmt::Display) -> String {
    format!("{what}: {e}")
}

/// What one entry of a folder is, without following links.
enum Entry {
    File,
    Dir,
    Link(PathBuf),
}

/// Every entry under `root` (relative, `/` separated), parents before their
/// contents; links are listed, never entered.
fn walk(root: &Path) -> io::Result<Vec<(String, Entry)>> {
    let mut out = Vec::new();
    let mut stack = vec![String::new()];
    while let Some(rel) = stack.pop() {
        let dir = if rel.is_empty() {
            root.to_path_buf()
        } else {
            root.join(&rel)
        };
        let mut names: Vec<_> = fs::read_dir(&dir)?.flatten().collect();
        names.sort_by_key(|e| e.file_name());
        for e in names {
            let name = e.file_name().to_string_lossy().into_owned();
            let r = if rel.is_empty() {
                name
            } else {
                format!("{rel}/{name}")
            };
            let kind = fs::symlink_metadata(e.path())?.file_type();
            if kind.is_symlink() {
                out.push((r, Entry::Link(link::read(&e.path())?)));
            } else if kind.is_dir() {
                out.push((r.clone(), Entry::Dir));
                stack.push(r);
            } else {
                out.push((r, Entry::File));
            }
        }
    }
    Ok(out)
}

fn rel_path(root: &Path, rel: &str) -> PathBuf {
    rel.split('/')
        .fold(root.to_path_buf(), |p, part| p.join(part))
}

/// A hard link of `from` at `to`, else a copy.
fn link_or_copy(from: &Path, to: &Path) -> io::Result<()> {
    fs::hard_link(from, to).or_else(|_| fs::copy(from, to).map(drop))
}

impl Releases {
    /// The site served from `target` (IIS's folder for it) when it deploys
    /// by release folders: `target` is `Site\current`, a link into
    /// `Site\.releases`. Read from the disk, never from settings: another
    /// machine, or lost settings, must still see it.
    pub fn of(target: &Path) -> Option<Releases> {
        if !target.file_name()?.to_str()?.eq_ignore_ascii_case(CURRENT) || !link::is_link(target) {
            return None;
        }
        let site = target.parent()?.to_path_buf();
        let to = link::read(target).ok()?;
        // Windows paths: case does not matter (IIS may hold `c:\inetpub\site`).
        let lower = |p: &Path| p.to_string_lossy().to_lowercase().replace('/', "\\");
        if !lower(&to).starts_with(&lower(&site.join(RELEASES))) {
            return None;
        }
        let manifest = fs::read_to_string(site.join(RELEASES).join(MANIFEST))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        Some(Releases { site, manifest })
    }

    pub fn dir(&self) -> PathBuf {
        self.site.join(RELEASES)
    }

    pub fn current_link(&self) -> PathBuf {
        self.site.join(CURRENT)
    }

    /// The id of the release `current` points to.
    pub fn current(&self) -> Option<String> {
        let to = link::read(&self.current_link()).ok()?;
        Some(to.file_name()?.to_string_lossy().into_owned())
    }

    fn release_dir(&self, id: &str) -> PathBuf {
        self.dir().join(id)
    }

    fn save(&self) -> Result<(), String> {
        let text = serde_json::to_string_pretty(&self.manifest).map_err(|e| err("Manifest", e))?;
        let tmp = self.dir().join(format!("{MANIFEST}.tmp"));
        fs::write(&tmp, text).map_err(|e| err("Manifest", e))?;
        fs::rename(&tmp, self.dir().join(MANIFEST)).map_err(|e| err("Manifest", e))
    }

    fn new_id(&self) -> String {
        let t = now();
        let mut id = format!("r{t}");
        let mut n = 1;
        while self.release_dir(&id).exists() || self.manifest.releases.iter().any(|r| r.id == id) {
            id = format!("r{t}-{n}");
            n += 1;
        }
        id
    }

    fn is_data(&self, rel: &str) -> bool {
        self.manifest
            .data
            .iter()
            .any(|d| d.eq_ignore_ascii_case(rel))
    }

    /// Build the next release from the current one and `plan` (made against
    /// `Site\current`) while the site keeps serving: unchanged and
    /// server-only files are hard links, configuration files copies, the
    /// changed and new files the package's. Returns its id; it is switched
    /// to by [`Releases::switch`].
    pub fn build(
        &mut self,
        plan: &crate::Plan,
        package: &Path,
        cancel: &AtomicBool,
        mut progress: impl FnMut(usize, usize),
    ) -> Result<String, String> {
        if self.manifest.switching.is_some() {
            return Err(
                "The last switch was not confirmed: recycle the pool or switch back first.".into(),
            );
        }
        let from_id = self
            .current()
            .ok_or("The site's current release cannot be read")?;
        let from = self.release_dir(&from_id);
        let id = self.new_id();
        let to = self.release_dir(&id);
        self.manifest.releases.push(Release {
            id: id.clone(),
            state: ReleaseState::Building,
            created: now(),
            package: package.display().to_string(),
        });
        self.save()?;
        fs::create_dir(&to).map_err(|e| err("New release folder", e))?;

        let from_package: std::collections::BTreeSet<String> = plan
            .changed
            .iter()
            .chain(&plan.new_files)
            .map(|f| f.to_lowercase())
            .collect();
        let entries = walk(&from).map_err(|e| err("Reading the current release", e))?;
        let total = entries.len() + from_package.len();
        let mut done = 0;
        for (rel, kind) in &entries {
            if cancel.load(Ordering::Relaxed) {
                return Err("Stopped.".into());
            }
            let dst = rel_path(&to, rel);
            match kind {
                Entry::Dir => {
                    fs::create_dir_all(&dst).map_err(|e| err(&format!("Creating {rel}"), e))?
                }
                Entry::Link(target) => {
                    link::make(&dst, target).map_err(|e| err(&format!("Linking {rel}"), e))?
                }
                Entry::File if from_package.contains(&rel.to_lowercase()) => {}
                Entry::File => {
                    let src = rel_path(&from, rel);
                    let name = rel.rsplit('/').next().unwrap_or(rel);
                    // Configuration is copied: editing one release's copy
                    // must not change the others (rolling back restores it).
                    let r = if crate::is_config_name(name) {
                        fs::copy(&src, &dst).map(drop)
                    } else {
                        link_or_copy(&src, &dst)
                    };
                    r.map_err(|e| err(&format!("Carrying over {rel}"), e))?;
                }
            }
            done += 1;
            progress(done, total);
        }
        let moving = crate::unpack::is_unpack_dir(package);
        for rel in plan.changed.iter().chain(&plan.new_files) {
            if cancel.load(Ordering::Relaxed) {
                return Err("Stopped.".into());
            }
            let (src, dst) = (rel_path(package, rel), rel_path(&to, rel));
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| err(&format!("Creating the folder of {rel}"), e))?;
            }
            // An unpacked zip next to the site: its files are moved, not copied.
            let r = if moving {
                fs::rename(&src, &dst).or_else(|_| fs::copy(&src, &dst).map(drop))
            } else {
                fs::copy(&src, &dst).map(drop)
            };
            r.map_err(|e| err(&format!("Copying {rel}"), e))?;
            done += 1;
            progress(done, total);
        }
        self.mark(&id, ReleaseState::Complete)?;
        Ok(id)
    }

    fn mark(&mut self, id: &str, state: ReleaseState) -> Result<(), String> {
        if let Some(r) = self.manifest.releases.iter_mut().find(|r| r.id == id) {
            r.state = state;
        }
        self.save()
    }

    /// Files the application wrote to the current release since `id` was
    /// built (uploads, generated files outside the data folders): carried
    /// over, right before switching. Returns how many.
    pub fn catch_up(&self, id: &str) -> Result<usize, String> {
        let from = self.release_dir(&self.current().ok_or("The current release cannot be read")?);
        let to = self.release_dir(id);
        let mut n = 0;
        for (rel, kind) in walk(&from).map_err(|e| err("Reading the current release", e))? {
            let dst = rel_path(&to, &rel);
            if fs::symlink_metadata(&dst).is_ok() {
                continue;
            }
            match kind {
                Entry::Dir => fs::create_dir_all(&dst).map_err(|e| err(&rel, e))?,
                Entry::Link(t) => link::make(&dst, &t).map_err(|e| err(&rel, e))?,
                Entry::File => {
                    link_or_copy(&rel_path(&from, &rel), &dst).map_err(|e| err(&rel, e))?;
                    n += 1;
                }
            }
        }
        Ok(n)
    }

    /// Point `current` at release `id` (complete ones only). Until the pool
    /// recycles IIS keeps the old one: call [`Releases::confirm`] after the
    /// recycle, or [`Releases::switch_back`] when it failed.
    pub fn switch(&mut self, id: &str) -> Result<(), String> {
        let ok = self
            .manifest
            .releases
            .iter()
            .any(|r| r.id == id && r.state == ReleaseState::Complete);
        if !ok || !self.release_dir(id).is_dir() {
            return Err(format!(
                "Release {id} is not complete: it is never switched to."
            ));
        }
        let from = self.current().ok_or("The current release cannot be read")?;
        if from == id {
            return Ok(());
        }
        self.manifest.switching = Some((from.clone(), id.to_string()));
        self.save()?;
        link::repoint(&self.current_link(), &self.release_dir(id)).map_err(|e| {
            self.manifest.switching = None;
            let _ = self.save();
            err("Switching", e)
        })?;
        self.manifest.previous = Some(from);
        self.save()
    }

    /// The pool recycled: the switch is done.
    pub fn confirm(&mut self) -> Result<(), String> {
        self.manifest.switching = None;
        self.save()
    }

    /// The recycle failed: point `current` back at once, so that the next
    /// recycle (idle timeout, schedule) does not switch versions unannounced.
    pub fn switch_back(&mut self) -> Result<(), String> {
        let Some((from, _)) = self.manifest.switching.clone() else {
            return Ok(());
        };
        link::repoint(&self.current_link(), &self.release_dir(&from))
            .map_err(|e| err("Switching back", e))?;
        self.manifest.switching = None;
        self.manifest.previous = None;
        self.save()
    }

    /// Remove old releases, keeping the newest `keep` complete ones and
    /// always the current and previous one. Links inside are removed as
    /// links (the real data folders are never entered).
    pub fn prune(&mut self, keep: usize) -> Result<(), String> {
        let current = self.current();
        let busy = |id: &str| {
            Some(id) == current.as_deref() || Some(id) == self.manifest.previous.as_deref()
        };
        let complete: Vec<String> = self
            .manifest
            .releases
            .iter()
            .filter(|r| r.state == ReleaseState::Complete)
            .map(|r| r.id.clone())
            .collect();
        let old = complete.len().saturating_sub(keep);
        let mut gone: Vec<String> = complete
            .into_iter()
            .take(old)
            .filter(|id| !busy(id))
            .collect();
        // Builds that stopped half-way.
        gone.extend(
            self.manifest
                .releases
                .iter()
                .filter(|r| r.state == ReleaseState::Building && !busy(&r.id))
                .map(|r| r.id.clone()),
        );
        for id in &gone {
            let dir = self.release_dir(id);
            if dir.exists() {
                link::remove_tree(&dir).map_err(|e| err(&format!("Removing release {id}"), e))?;
            }
        }
        self.manifest.releases.retain(|r| !gone.contains(&r.id));
        self.save()
    }
}

impl Releases {
    /// Going back to a plain folder, step 1 (IIS still serves `current`):
    /// make the site's own folder hold the live release's files. Hard links
    /// (instant), each put in place by a rename; files already the same are
    /// left alone; data folders (real all along) and links are skipped;
    /// nothing is deleted. Safe to repeat. Returns how many files it placed.
    pub fn copy_live_back(
        &self,
        cancel: &AtomicBool,
        mut progress: impl FnMut(usize, usize),
    ) -> Result<usize, String> {
        if self.manifest.switching.is_some() {
            return Err(
                "The last switch was not confirmed: recycle the pool or switch back first.".into(),
            );
        }
        let live = self.release_dir(&self.current().ok_or("The live release cannot be read")?);
        let entries = walk(&live).map_err(|e| err("Reading the live release", e))?;
        let total = entries.len();
        let mut placed = 0;
        for (i, (rel, kind)) in entries.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                return Err("Stopped.".into());
            }
            let dst = rel_path(&self.site, rel);
            match kind {
                // Data folders (and any other link): the real ones are there.
                Entry::Link(_) => {}
                Entry::Dir => {
                    if !link::is_link(&dst) {
                        fs::create_dir_all(&dst).map_err(|e| err(&format!("Creating {rel}"), e))?;
                    }
                }
                Entry::File => {
                    let src = rel_path(&live, rel);
                    if dst.is_file() && crate::same_content(&src, &dst).unwrap_or(false) {
                        continue;
                    }
                    let name = dst
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned();
                    let tmp = dst.with_file_name(format!(".{name}.npback"));
                    let _ = fs::remove_file(&tmp);
                    link_or_copy(&src, &tmp)
                        .and_then(|_| fs::rename(&tmp, &dst))
                        .map_err(|e| {
                            let _ = fs::remove_file(&tmp);
                            err(&format!("Putting back {rel}"), e)
                        })?;
                    placed += 1;
                }
            }
            progress(i + 1, total);
        }
        Ok(placed)
    }
}

/// Going back to a plain folder, last step (IIS serves the site's own
/// folder again): files the application wrote to the live release in the
/// meantime are carried over, then `current` and the release folders go.
pub fn finish_going_back(site: &Path) -> Result<(), String> {
    if let Some(r) = Releases::of(&site.join(CURRENT)) {
        r.copy_live_back(&AtomicBool::new(false), |_, _| {})?;
    }
    unconvert(site)
}

/// What converting the site's folder would do.
#[derive(Clone, Debug, Default)]
pub struct Conversion {
    /// Files of the first release (hard links of the site's files).
    pub files: usize,
    /// Data folders: stay real, linked from every release.
    pub data: Vec<String>,
    /// Other applications' and virtual directories' folders: not part of
    /// the release (IIS serves them by their own paths).
    pub skipped: Vec<String>,
}

/// Folders the application probably writes to: suggested as data folders.
pub fn suggest_data(site: &Path) -> Vec<String> {
    const NAMES: [&str; 6] = ["logs", "App_Data", "uploads", "Uploads", "temp", "files"];
    let mut out: Vec<String> = Vec::new();
    for e in fs::read_dir(site).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if e.file_type().is_ok_and(|t| t.is_dir())
            && NAMES.iter().any(|n| n.eq_ignore_ascii_case(&name))
        {
            out.push(name);
        }
    }
    out.sort();
    out
}

/// Turn the site's folder `site` into release folders: `.releases` (refusing
/// requests), the first release built from the site's files (hard links;
/// configuration copied; `data` folders linked; `skip` folders, other
/// applications', left out), then `current`. The site's own files stay
/// where they are (IIS keeps serving them until its folder is changed to
/// `current`; changing it back undoes everything). `skip` and `data` are
/// relative folder names.
pub fn convert(site: &Path, data: &[String], skip: &[String]) -> Result<Releases, String> {
    let current = site.join(CURRENT);
    if fs::symlink_metadata(&current).is_ok() {
        return Err(format!("{} already exists", current.display()));
    }
    if link::is_link(site) {
        return Err("The site's folder is itself a link: it cannot hold release folders.".into());
    }
    let dir = site.join(RELEASES);
    fs::create_dir_all(&dir).map_err(|e| err("Release folder", e))?;
    fs::write(dir.join("web.config"), DENY_ALL).map_err(|e| err("Release folder", e))?;
    preflight(&dir)?;
    for d in data {
        fs::create_dir_all(rel_path(site, d)).map_err(|e| err(&format!("Data folder {d}"), e))?;
    }
    let mut r = Releases {
        site: site.to_path_buf(),
        manifest: Manifest {
            data: data.to_vec(),
            ..Default::default()
        },
    };
    let id = r.new_id();
    let to = r.release_dir(&id);
    r.manifest.releases.push(Release {
        id: id.clone(),
        state: ReleaseState::Building,
        created: now(),
        package: String::new(),
    });
    r.save()?;
    fs::create_dir(&to).map_err(|e| err("First release", e))?;
    let left_out = |rel: &str| {
        let l = rel.to_lowercase();
        let top = l.split('/').next().unwrap_or(&l);
        top.starts_with('.') && (top == RELEASES || top.contains(".npdeploy-"))
            || skip.iter().any(|s| {
                let s = s.to_lowercase();
                l == s || l.starts_with(&format!("{s}/"))
            })
    };
    for (rel, kind) in walk(site).map_err(|e| err("Reading the site", e))? {
        if left_out(&rel)
            || data.iter().any(|d| {
                rel.to_lowercase()
                    .starts_with(&format!("{}/", d.to_lowercase()))
            })
        {
            continue;
        }
        let dst = rel_path(&to, &rel);
        if r.is_data(&rel) {
            link::make(&dst, &rel_path(site, &rel))
                .map_err(|e| err(&format!("Linking {rel}"), e))?;
            continue;
        }
        match kind {
            Entry::Dir => fs::create_dir_all(&dst).map_err(|e| err(&rel, e))?,
            Entry::Link(t) => link::make(&dst, &t).map_err(|e| err(&rel, e))?,
            Entry::File => {
                let src = rel_path(site, &rel);
                let name = rel.rsplit('/').next().unwrap_or(&rel);
                let res = if crate::is_config_name(name) {
                    fs::copy(&src, &dst).map(drop)
                } else {
                    link_or_copy(&src, &dst)
                };
                res.map_err(|e| err(&rel, e))?;
            }
        }
    }
    // Data folders inside other folders (`wwwroot/uploads`).
    for d in data.iter().filter(|d| d.contains('/')) {
        let dst = rel_path(&to, d);
        if fs::symlink_metadata(&dst).is_err() {
            if let Some(p) = dst.parent() {
                fs::create_dir_all(p).map_err(|e| err(d, e))?;
            }
            link::make(&dst, &rel_path(site, d)).map_err(|e| err(d, e))?;
        }
    }
    r.mark(&id, ReleaseState::Complete)?;
    link::make(&current, &to).map_err(|e| err("Linking current", e))?;
    Ok(r)
}

/// Can this volume hold release folders (hard links and links)? ReFS, FAT
/// and network shares may not.
fn preflight(dir: &Path) -> Result<(), String> {
    let a = dir.join(".preflight-a");
    let b = dir.join(".preflight-b");
    let l = dir.join(".preflight-link");
    let _ = (fs::remove_file(&a), fs::remove_file(&b), link::remove(&l));
    let r = (|| -> io::Result<()> {
        fs::write(&a, b"x")?;
        fs::hard_link(&a, &b)?;
        link::make(&l, &fs::canonicalize(dir)?)?;
        Ok(())
    })();
    let _ = (fs::remove_file(&a), fs::remove_file(&b), link::remove(&l));
    r.map_err(|e| format!("This folder's drive cannot hold release folders (hard links and junctions are needed): {e}"))
}

/// Undo [`convert`] after IIS was pointed back at the site's own folder:
/// remove `current` and the release folders (the site's own files were
/// never moved).
pub fn unconvert(site: &Path) -> Result<(), String> {
    let current = site.join(CURRENT);
    if link::is_link(&current) {
        link::remove(&current).map_err(|e| err("Removing current", e))?;
    }
    let dir = site.join(RELEASES);
    if dir.exists() {
        link::remove_tree(&dir).map_err(|e| err("Removing the release folders", e))?;
    }
    // Zips unpacked for a release deploy sit next to `current`, inside the
    // site's folder, which is served again now.
    let ours = format!(".{CURRENT}.npdeploy-");
    for e in fs::read_dir(site).into_iter().flatten().flatten() {
        if e.file_name().to_string_lossy().starts_with(&ours) {
            let _ = link::remove_tree(&e.path());
        }
    }
    Ok(())
}
