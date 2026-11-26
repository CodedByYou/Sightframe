//! Drive release folders by hand (testing on a real IIS; the app's own
//! screens come later). Nothing here touches IIS: point the site at
//! `<site>\current` and recycle its pool with appcmd yourself.
//!
//! releases convert <site> [data folder…] [--skip <folder>…]
//! releases build <site> <package folder>     builds, catches up, prints the id
//! releases switch <site> <id>                points current at it
//! releases confirm <site> | back <site>      after the recycle / it failed
//! releases prune <site> <keep>
//! releases status <site>
//! releases unconvert <site>                  after IIS points at <site> again

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use np_deploy::release::{self, CURRENT, Releases};

fn open(site: &str) -> Releases {
    Releases::of(&PathBuf::from(site).join(CURRENT))
        .unwrap_or_else(|| fail("not a release-folder site"))
}

fn fail(e: &str) -> ! {
    eprintln!("error: {e}");
    std::process::exit(1)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let site = args.get(1).cloned().unwrap_or_default();
    let ok = |r: Result<(), String>| r.unwrap_or_else(|e| fail(&e));
    match args.first().map(String::as_str) {
        Some("convert") => {
            let (mut data, mut skip, mut to_skip) = (Vec::new(), Vec::new(), false);
            for a in &args[2..] {
                match a.as_str() {
                    "--skip" => to_skip = true,
                    _ if to_skip => skip.push(a.clone()),
                    _ => data.push(a.clone()),
                }
            }
            if data.is_empty() {
                data = release::suggest_data(&PathBuf::from(&site));
                println!("data folders (suggested): {data:?}");
            }
            let r =
                release::convert(&PathBuf::from(&site), &data, &skip).unwrap_or_else(|e| fail(&e));
            println!("converted: current -> {}", r.current().unwrap_or_default());
        }
        Some("build") => {
            let mut r = open(&site);
            let package = PathBuf::from(args.get(2).unwrap_or_else(|| fail("package folder?")));
            let current = r.current_link();
            let t = std::time::Instant::now();
            let plan = np_deploy::plan(&package, &current, &[], &[], &np_deploy::Rules::default())
                .unwrap_or_else(|e| fail(&e.to_string()));
            println!(
                "plan: {} changed, {} new, {} kept, {} unchanged",
                plan.changed.len(),
                plan.new_files.len(),
                plan.kept.len(),
                plan.unchanged
            );
            let id = r
                .build(&plan, &package, &AtomicBool::new(false), |_, _| {})
                .unwrap_or_else(|e| fail(&e));
            let n = r.catch_up(&id).unwrap_or_else(|e| fail(&e));
            println!(
                "built {id} in {:.2} s ({n} caught up)",
                t.elapsed().as_secs_f64()
            );
        }
        Some("switch") => {
            let mut r = open(&site);
            ok(r.switch(args.get(2).unwrap_or_else(|| fail("id?"))));
            println!(
                "current -> {} (recycle the pool, then confirm; or back)",
                r.current().unwrap_or_default()
            );
        }
        Some("confirm") => {
            let mut r = open(&site);
            ok(r.confirm());
            println!("confirmed: current is {}", r.current().unwrap_or_default());
        }
        Some("back") => {
            let mut r = open(&site);
            ok(r.switch_back());
            println!("current -> {}", r.current().unwrap_or_default());
        }
        Some("prune") => {
            let mut r = open(&site);
            let before: Vec<String> = r.manifest.releases.iter().map(|x| x.id.clone()).collect();
            ok(r.prune(args.get(2).and_then(|k| k.parse().ok()).unwrap_or(3)));
            let removed: Vec<&String> = before
                .iter()
                .filter(|id| !r.manifest.releases.iter().any(|x| &x.id == *id))
                .collect();
            println!(
                "removed {removed:?}; kept {:?}",
                r.manifest
                    .releases
                    .iter()
                    .map(|x| &x.id)
                    .collect::<Vec<_>>()
            );
        }
        Some("status") => {
            let r = open(&site);
            println!("current: {}", r.current().unwrap_or_default());
            println!(
                "{}",
                serde_json::to_string_pretty(&r.manifest).unwrap_or_default()
            );
        }
        Some("unconvert") => {
            ok(release::unconvert(&PathBuf::from(&site)));
            println!("unconverted: current and .releases removed; the site's own files untouched");
        }
        _ => fail("usage: see the top of examples/releases.rs"),
    }
}
