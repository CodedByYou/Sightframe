//! Carrying out a plan: back up, take the application offline, wait for its
//! files to be released, copy, bring it back; or roll back.
//!
//! Every step is written to a journal (`journal.json` in the deploy's own
//! folder, outside the web root) before the next starts, so a deploy cut
//! short (the app closed, the machine restarted) is found again
//! (`unfinished`) and can be finished or rolled back: a site is never left
//! offline behind an `app_offline.htm` nobody remembers.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::Plan;

/// IIS (ASP.NET and the ASP.NET Core module) serves this file instead of
/// the application while it is there, and lets the application's files go.
pub const OFFLINE_FILE: &str = "app_offline.htm";
/// Marks an `app_offline.htm` as ours (we only ever remove our own).
const OFFLINE_MARK: &str = "<!-- Sightframe deploy -->";
/// The mark before the rename: its pages are ours too.
const OLD_OFFLINE_MARK: &str = "<!-- NotePad Pro deploy -->";

/// An app_offline.htm this app wrote (under either name).
fn ours(page: &str) -> bool {
    page.contains(OFFLINE_MARK) || page.contains(OLD_OFFLINE_MARK)
}
/// Shown while a rollback puts the previous version back.
const ROLLBACK_PAGE: &str = "<!doctype html><meta charset=\"utf-8\"><title>Updating</title><body style=\"font-family:sans-serif;margin:4em\"><h1>Updating</h1><p>Please try again in a minute.</p></body>";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum State {
    /// Backed up; nothing on the site changed yet.
    Started,
    /// `app_offline.htm` placed (when `offline_created`).
    Offline,
    /// Copying: `copied` files done.
    Copying,
    /// All copied; still offline.
    Copied,
    Done,
    /// Putting the previous version back (offline meanwhile).
    RollingBack,
    RolledBack,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JournalFile {
    /// Relative, `/` separated.
    pub rel: String,
    /// The server had it: its copy is in the backup (else it is new and goes
    /// away on rollback).
    pub backed_up: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Journal {
    /// What is deployed: `Api/v1`.
    pub label: String,
    pub target: PathBuf,
    pub package: PathBuf,
    /// Unix seconds.
    pub started: u64,
    pub state: State,
    pub offline_created: bool,
    pub files: Vec<JournalFile>,
    /// How many of `files` are copied.
    pub copied: usize,
    /// Folders the deploy made (for new files), removed again on rollback
    /// when empty.
    #[serde(default)]
    pub created_dirs: Vec<String>,
    /// The folder next to the site where the new files were prepared (same
    /// volume: swapping them in is a rename). `None`: copied from the
    /// package instead.
    #[serde(default)]
    pub staged: Option<PathBuf>,
    /// How many of `files` (the first ones) are new and not programs: those
    /// can be swapped in while the application is still online.
    #[serde(default)]
    pub online_first: usize,
    /// Where the replaced files were kept: next to the site (same volume:
    /// hard links, instant) or, without one, the deploy's own folder.
    #[serde(default)]
    pub backup: Option<PathBuf>,
}

/// One deploy, with its folder (backup and journal).
pub struct Deploy {
    pub dir: PathBuf,
    pub journal: Journal,
    /// How long a rollback waits for the program files to be released
    /// (the application stops once offline).
    pub unlock_wait: Duration,
}

fn err(what: &str, e: impl std::fmt::Display) -> String {
    format!("{what}: {e}")
}

impl Deploy {
    fn save(&self) -> Result<(), String> {
        let json = serde_json::to_vec_pretty(&self.journal).map_err(|e| err("Journal", e))?;
        let tmp = self.dir.join("journal.json.tmp");
        fs::write(&tmp, json).map_err(|e| err("Journal", e))?;
        fs::rename(&tmp, self.dir.join("journal.json")).map_err(|e| err("Journal", e))
    }

    fn rel_path(root: &Path, rel: &str) -> PathBuf {
        rel.split('/')
            .fold(root.to_path_buf(), |p, part| p.join(part))
    }

    /// Back up what the plan replaces, in a new folder under `deploys` (the
    /// app's own data folder, never the web root), and write the journal.
    pub fn start(
        plan: &Plan,
        label: &str,
        package: &Path,
        target: &Path,
        deploys: &Path,
    ) -> Result<Deploy, String> {
        // Rolling an unfinished deploy back later puts back what it found,
        // undoing every deploy made after it: settle it first.
        if unfinished(deploys)
            .iter()
            .any(|d| d.journal.target == target)
        {
            return Err(UNFINISHED.into());
        }
        if let Some(bad) = unreadable(deploys).first() {
            return Err(format!(
                "A deploy record cannot be read ({}): it may be a deploy that did not finish. Fix or remove it first.",
                bad.display()
            ));
        }
        // Writing into `current` would change the live release in place.
        if crate::link::is_link(target) {
            return Err("This site deploys by release folders: its folder is a link to the live release, never written in place.".into());
        }
        let started = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let mut dir = deploys.join(format!("{started}"));
        let mut n = 1;
        while dir.exists() {
            dir = deploys.join(format!("{started}-{n}"));
            n += 1;
        }
        fs::create_dir_all(&dir).map_err(|e| err("Deploy folder", e))?;
        // Backups next to the site when possible: a hard link there is a
        // second name for the same data, made instantly whatever the size
        // (slow server disks), and it survives the new file being renamed
        // over the original. Else a copy in the deploy's own folder.
        // Named after this deploy's own (unique) folder: never shared.
        let id = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let beside = target
            .parent()
            .zip(target.file_name())
            .map(|(parent, name)| {
                parent.join(format!(".{}.npdeploy-{id}.backup", name.to_string_lossy()))
            });
        let backup = match beside.filter(|b| !b.exists() && fs::create_dir_all(b).is_ok()) {
            Some(b) => b,
            None => {
                let b = dir.join("files");
                fs::create_dir_all(&b).map_err(|e| err("Backup folder", e))?;
                b
            }
        };
        prune_backups(target, deploys, 3);
        let mut files = Vec::new();
        for rel in &plan.changed {
            let from = Self::rel_path(target, rel);
            let to = Self::rel_path(&backup, rel);
            if let Some(parent) = to.parent() {
                fs::create_dir_all(parent).map_err(|e| err("Backup", e))?;
            }
            fs::hard_link(&from, &to)
                .or_else(|_| fs::copy(&from, &to).map(drop))
                .map_err(|e| err(&format!("Backing up {rel}"), e))?;
            files.push(JournalFile {
                rel: rel.clone(),
                backed_up: true,
            });
        }
        // New files that are not programs go first: the running version
        // does not use them, so they can be swapped in while it is online.
        // Changed files and new programs follow, while it is offline.
        // (Configuration files count with the programs: ASP.NET Core reloads
        // appsettings*.json when one appears, IIS restarts on a web.config.)
        let new = |program: bool| {
            plan.new_files
                .iter()
                .filter(move |rel| (is_program(rel) || crate::is_config_name(rel)) == program)
                .map(|rel| JournalFile {
                    rel: rel.clone(),
                    backed_up: false,
                })
        };
        let online_first = new(false).count();
        let changed = std::mem::take(&mut files);
        files.extend(new(false));
        files.extend(changed);
        files.extend(new(true));
        let deploy = Deploy {
            unlock_wait: Duration::from_secs(60),
            dir,
            journal: Journal {
                label: label.to_string(),
                target: target.to_path_buf(),
                package: package.to_path_buf(),
                started,
                state: State::Started,
                offline_created: false,
                files,
                copied: 0,
                created_dirs: Vec::new(),
                staged: None,
                online_first,
                backup: Some(backup),
            },
        };
        deploy.save()?;
        Ok(deploy)
    }

    /// Put `app_offline.htm` in the site folder. Refused when one is there
    /// already that is not ours (someone else's maintenance).
    pub fn take_offline(&mut self, page: &str) -> Result<(), String> {
        let path = self.journal.target.join(OFFLINE_FILE);
        if let Ok(existing) = fs::read_to_string(&path)
            && !ours(&existing)
        {
            return Err(format!(
                "{} already has an {OFFLINE_FILE} that Sightframe did not put there (someone's maintenance?). Nothing was changed.",
                self.journal.target.display()
            ));
        }
        // Recorded first: a crash right after writing still knows to remove it.
        self.journal.offline_created = true;
        self.journal.state = State::Offline;
        self.save()?;
        fs::write(&path, format!("{OFFLINE_MARK}\n{page}")).map_err(|e| err("app_offline.htm", e))
    }

    /// Wait until the program files to be replaced can be written (the
    /// worker process let them go). Gives up after `timeout`.
    pub fn wait_unlocked(&self, timeout: Duration, cancel: &AtomicBool) -> Result<(), String> {
        let programs: Vec<PathBuf> = self
            .journal
            .files
            .iter()
            .filter(|f| f.backed_up && is_program(&f.rel))
            .map(|f| Self::rel_path(&self.journal.target, &f.rel))
            .collect();
        wait_writable(&programs, timeout, cancel).map_err(|e| format!("{e} Nothing was copied."))
    }
}

/// Keep the newest `keep` backup folders next to `target` (and any an
/// unfinished deploy still needs); remove older ones. Only folders named
/// `.<site>.npdeploy-<id>.backup` are ever touched.
fn prune_backups(target: &Path, deploys: &Path, keep: usize) {
    let (Some(parent), Some(name)) = (target.parent(), target.file_name()) else {
        return;
    };
    let prefix = format!(".{}.npdeploy-", name.to_string_lossy());
    let in_use: Vec<PathBuf> = unfinished(deploys)
        .into_iter()
        .filter_map(|d| d.journal.backup)
        .collect();
    let mut found: Vec<PathBuf> = fs::read_dir(parent)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .is_some_and(|n| n.starts_with(&prefix) && n.ends_with(".backup"))
        })
        .collect();
    // Ids are "<unix time>" or "<unix time>-<n>" for more in the same second.
    let order = |p: &PathBuf| -> (u64, u64) {
        let n = p.file_name().unwrap_or_default().to_string_lossy();
        let id = n[prefix.len()..].trim_end_matches(".backup");
        let (t, k) = id.split_once('-').unwrap_or((id, "0"));
        (t.parse().unwrap_or(0), k.parse().unwrap_or(0))
    };
    found.sort_by_key(order);
    let old = found.len().saturating_sub(keep);
    for p in found.into_iter().take(old) {
        if !in_use.contains(&p) {
            let _ = fs::remove_dir_all(p);
        }
    }
}

/// Put `saved` (a backup) back at `site` in one step: moved back by a
/// rename when it is next to the site (instant; afterwards the site's file
/// shares nothing with any backup), else copied.
fn restore(saved: &Path, site: &Path) -> Result<(), np_core::FileError> {
    np_core::replace_file_with(saved, site).or_else(|_| np_core::replace_file_from(saved, site))
}

fn is_program(rel: &str) -> bool {
    let l = rel.to_lowercase();
    l.ends_with(".dll") || l.ends_with(".exe")
}

/// Wait until every file in `paths` can be opened for writing.
fn wait_writable(paths: &[PathBuf], timeout: Duration, cancel: &AtomicBool) -> Result<(), String> {
    let start = Instant::now();
    {
        let programs = paths;
        loop {
            let busy = programs
                .iter()
                .find(|p| fs::OpenOptions::new().write(true).open(p).is_err());
            let Some(busy) = busy else { return Ok(()) };
            if cancel.load(Ordering::Relaxed) {
                return Err("Stopped.".into());
            }
            if start.elapsed() >= timeout {
                return Err(format!(
                    "{} is still in use after {} s: the application did not stop, or another program (antivirus, backup software) has it open.",
                    busy.display(),
                    timeout.as_secs()
                ));
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
}

impl Deploy {
    /// Copy the files (each replaced in one step); `progress(done, total)`.
    /// Picks up where a previous run stopped.
    pub fn copy(
        &mut self,
        cancel: &AtomicBool,
        progress: impl FnMut(usize, usize),
    ) -> Result<(), String> {
        let total = self.journal.files.len();
        self.copy_to(total, cancel, progress)?;
        self.journal.state = State::Copied;
        self.save()
    }

    /// Swap in the new files that are not programs (`online_first`), while
    /// the application is still online: the running version does not use
    /// them, so the offline part is only what it does use.
    pub fn copy_new_files(
        &mut self,
        cancel: &AtomicBool,
        progress: impl FnMut(usize, usize),
    ) -> Result<(), String> {
        let n = self.journal.online_first.min(self.journal.files.len());
        self.copy_to(n, cancel, progress)
    }

    fn copy_to(
        &mut self,
        limit: usize,
        cancel: &AtomicBool,
        mut progress: impl FnMut(usize, usize),
    ) -> Result<(), String> {
        self.journal.state = State::Copying;
        self.save()?;

        while self.journal.copied < limit {
            if cancel.load(Ordering::Relaxed) {
                self.save()?;
                return Err("Stopped.".into());
            }
            let rel = self.journal.files[self.journal.copied].rel.clone();
            let from = Self::rel_path(&self.journal.package, &rel);
            let to = Self::rel_path(&self.journal.target, &rel);
            if let Some(parent) = to.parent()
                && !parent.is_dir()
            {
                // Note each folder this makes, before making it.
                let mut missing = Vec::new();
                let mut dir = Some(parent);
                while let Some(d) =
                    dir.filter(|d| !d.is_dir() && d.starts_with(&self.journal.target))
                {
                    if let Ok(r) = d.strip_prefix(&self.journal.target) {
                        missing.push(r.to_string_lossy().replace('\\', "/"));
                    }
                    dir = d.parent();
                }
                missing.reverse();
                self.journal.created_dirs.extend(missing);
                self.save()?;
                fs::create_dir_all(parent)
                    .map_err(|e| err(&format!("Creating the folder of {rel}"), e))?;
            }
            // Prepared next to the site: a rename. Otherwise (no stage, or
            // after a crash moved it already) a copy from the package.
            let staged = self
                .journal
                .staged
                .as_ref()
                .map(|d| Self::rel_path(d, &rel))
                .filter(|p| p.is_file());
            match staged {
                Some(staged) => np_core::replace_file_with(&staged, &to),
                // Swapping straight from an unpacked zip: gone from it means
                // moved in already (before a crash).
                None if self.journal.staged.as_ref() == Some(&self.journal.package)
                    && !from.exists()
                    && to.is_file() =>
                {
                    Ok(())
                }
                None => np_core::replace_file_from(&from, &to),
            }
            .map_err(|e| err(&format!("Copying {rel}"), e))?;
            self.journal.copied += 1;
            if self.journal.copied.is_multiple_of(25) {
                self.save()?;
            }
            // Out of this part's files (the online block, or all).
            progress(self.journal.copied, limit);
        }
        self.save()
    }

    /// Copy the new files into a folder next to the site (same volume,
    /// outside the web root) while it is still online, so that the offline
    /// part of the deploy is renames only. Without such a folder (no rights
    /// next to the site) the copy step copies from the package instead.
    pub fn prepare(
        &mut self,
        cancel: &AtomicBool,
        mut progress: impl FnMut(usize, usize),
    ) -> Result<(), String> {
        let Some(parent) = self.journal.target.parent() else {
            return Ok(());
        };
        let name = self
            .journal
            .target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        // A zip unpacked next to the site is already where the files need to
        // be: swap straight from it.
        let package = &self.journal.package;
        if crate::unpack::is_unpack_dir(package) && package.parent() == Some(parent) {
            self.journal.staged = Some(package.clone());
            self.save()?;
            let total = self.journal.files.len();
            progress(total, total);
            return Ok(());
        }
        let stage = parent.join(format!(".{name}.npdeploy-{}", self.journal.started));
        if fs::create_dir_all(&stage).is_err() {
            return Ok(());
        }
        self.journal.staged = Some(stage.clone());
        self.save()?;
        let total = self.journal.files.len();
        for (i, f) in self.journal.files.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                return Err("Stopped.".into());
            }
            let to = Self::rel_path(&stage, &f.rel);
            if let Some(dir) = to.parent() {
                fs::create_dir_all(dir).map_err(|e| err("Preparing", e))?;
            }
            fs::copy(Self::rel_path(&self.journal.package, &f.rel), &to)
                .map_err(|e| err(&format!("Preparing {}", f.rel), e))?;
            progress(i + 1, total);
        }
        Ok(())
    }

    /// Remove the preparation folder (only ever our own, by its name).
    fn remove_stage(&mut self) {
        if let Some(stage) = self.journal.staged.take()
            && stage
                .file_name()
                .is_some_and(|n| n.to_string_lossy().contains(".npdeploy-"))
        {
            let _ = fs::remove_dir_all(stage);
        }
    }

    /// Take our `app_offline.htm` away.
    pub fn bring_online(&mut self) -> Result<(), String> {
        self.remove_offline()?;
        self.remove_stage();
        self.journal.state = State::Done;
        self.save()
    }

    fn remove_offline(&mut self) -> Result<(), String> {
        if self.journal.offline_created {
            let path = self.journal.target.join(OFFLINE_FILE);
            if fs::read_to_string(&path).is_ok_and(|t| ours(&t)) {
                fs::remove_file(&path).map_err(|e| err("Removing app_offline.htm", e))?;
            }
            self.journal.offline_created = false;
        }
        Ok(())
    }

    /// Put back what was replaced, remove what was added, bring the
    /// application back. Safe to repeat.
    ///
    /// Files still as they were are not touched (a deploy that stopped
    /// before copying, e.g. because the application kept its DLL locked,
    /// writes nothing). When a file cannot be put back, the site would run
    /// old and new files together: it stays offline, and rolling back again
    /// later (the banner) finishes the job.
    pub fn rollback(&mut self) -> Result<(), String> {
        // Its backup is what the site held before it: putting that back now
        // would also undo the deploys finished since.
        if let Some(later) = self.later_deploy() {
            return Err(format!(
                "A later deploy of this application finished after this one ({}): rolling this one back would undo that one too. Roll back the later one first.",
                later.dir.file_name().unwrap_or_default().to_string_lossy()
            ));
        }
        // Offline first, also when the deploy had finished and the site is
        // back up: never serve old and new files together. (Someone else's
        // app_offline.htm already keeps it offline; it is left as it is.)
        let page = self.journal.target.join(OFFLINE_FILE);
        let foreign = fs::read_to_string(&page).is_ok_and(|t| !ours(&t));
        self.journal.state = State::RollingBack;
        if !foreign && !page.exists() {
            self.journal.offline_created = true;
            self.save()?;
            fs::write(&page, format!("{OFFLINE_MARK}\n{ROLLBACK_PAGE}"))
                .map_err(|e| err("app_offline.htm", e))?;
        } else {
            self.save()?;
        }
        // The program files to put back must be free (the application stops
        // once offline).
        let to_restore: Vec<PathBuf> = self
            .journal
            .files
            .iter()
            .filter(|f| f.backed_up && is_program(&f.rel))
            .filter(|f| {
                let saved = Self::rel_path(&self.backup_root(), &f.rel);
                !crate::same_content(&saved, &Self::rel_path(&self.journal.target, &f.rel))
                    .unwrap_or(false)
            })
            .map(|f| Self::rel_path(&self.journal.target, &f.rel))
            .collect();
        let _ = wait_writable(&to_restore, self.unlock_wait, &AtomicBool::new(false));
        let mut failed = Vec::new();
        // Every file, not only the `copied` ones: the count is saved every 25
        // files, so after a crash more may have been copied than it says.
        for f in &self.journal.files {
            let site = Self::rel_path(&self.journal.target, &f.rel);
            if f.backed_up {
                let saved = Self::rel_path(&self.backup_root(), &f.rel);
                // Moved back by an earlier (interrupted) rollback already.
                if !saved.exists() && site.is_file() {
                    continue;
                }
                if crate::same_content(&saved, &site).unwrap_or(false) {
                    continue;
                }
                if let Err(e) = restore(&saved, &site) {
                    failed.push(format!(
                        "{}: {}",
                        f.rel,
                        e.to_string().trim_end_matches('.')
                    ));
                }
            } else if site.is_file()
                && let Err(e) = fs::remove_file(&site)
            {
                failed.push(format!(
                    "{}: {}",
                    f.rel,
                    e.to_string().trim_end_matches('.')
                ));
            }
        }
        // Folders made for new files, deepest first, when empty now.
        for d in self.journal.created_dirs.iter().rev() {
            let _ = fs::remove_dir(Self::rel_path(&self.journal.target, d));
        }
        if !failed.is_empty() {
            self.save()?;
            return Err(format!(
                "Could not put back {}. The site stays offline (app_offline.htm) so it does not run old and new files together; roll back again from the IIS tab once the files are free.",
                failed.join("; ")
            ));
        }
        self.journal.copied = 0;
        self.remove_offline()?;
        self.remove_stage();
        self.journal.state = State::RolledBack;
        self.save()
    }

    /// Where this deploy's backups are.
    fn backup_root(&self) -> PathBuf {
        self.journal
            .backup
            .clone()
            .unwrap_or_else(|| self.dir.join("files"))
    }

    /// Read a deploy back from its folder.
    pub fn open(dir: &Path) -> Result<Deploy, String> {
        let bytes = fs::read(dir.join("journal.json")).map_err(|e| err("Journal", e))?;
        // Saved by an editor (Notepad) with a byte-order mark: still ours.
        let text = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
        let journal = serde_json::from_slice(text).map_err(|e| err("Journal", e))?;
        Ok(Deploy {
            unlock_wait: Duration::from_secs(60),
            dir: dir.to_path_buf(),
            journal,
        })
    }
}

/// Deploy records under `deploys` that cannot be read (edited by hand,
/// damaged): each may be a deploy that did not finish, so they are shown,
/// never skipped. Their `journal.json` paths.
pub fn unreadable(deploys: &Path) -> Vec<PathBuf> {
    fs::read_dir(deploys)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|d| d.join("journal.json").is_file() && Deploy::open(d).is_err())
        .map(|d| d.join("journal.json"))
        .collect()
}

/// Why a deploy is refused while an earlier one is unfinished.
pub const UNFINISHED: &str = "An earlier deploy of this application did not finish: finish it or roll it back first (the banner on the IIS tab).";

/// Deploy folders are named `<unix time>` or `<unix time>-<n>`: their order.
fn id_order(dir: &Path) -> (u64, u64) {
    let n = dir.file_name().unwrap_or_default().to_string_lossy();
    let (t, k) = n.split_once('-').unwrap_or((&n, "0"));
    (t.parse().unwrap_or(0), k.parse().unwrap_or(0))
}

impl Deploy {
    /// A deploy of the same folder that finished after this one started.
    fn later_deploy(&self) -> Option<Deploy> {
        let me = id_order(&self.dir);
        fs::read_dir(self.dir.parent()?)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| id_order(&e.path()) > me)
            .filter_map(|e| Deploy::open(&e.path()).ok())
            .find(|d| d.journal.target == self.journal.target && d.journal.state == State::Done)
    }
}

/// Deploys under `deploys` that did not finish or roll back (the app was
/// closed, the machine restarted): oldest first.
pub fn unfinished(deploys: &Path) -> Vec<Deploy> {
    let mut out: Vec<Deploy> = fs::read_dir(deploys)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| Deploy::open(&e.path()).ok())
        .filter(|d| !matches!(d.journal.state, State::Done | State::RolledBack))
        .collect();
    out.sort_by_key(|d| d.journal.started);
    out
}

#[cfg(test)]
mod mark_tests {
    #[test]
    fn pages_from_before_the_rename_are_ours() {
        assert!(super::ours("<!-- NotePad Pro deploy -->\n<html></html>"));
        assert!(super::ours("<!-- Sightframe deploy -->\n<html></html>"));
        assert!(!super::ours("<html>maintenance</html>"));
    }
}
