//! Mermaid diagrams for the Markdown preview.
//!
//! Drawn by pele (Obsidian's Mermaid renderer, MIT, vendored in
//! `assets/pele`), which is JavaScript: it runs in QuickJS in a worker
//! process, this same program started with [`WORKER_ARG`]. The editor never
//! loads the engine, pele or the system font database; it gets PNG images
//! back. The worker starts with the first diagram, is stopped when the
//! preview closes or after [`IDLE`] without work, and then gives all its
//! memory back. A diagram that runs away is cut off by the engine's memory
//! limit and time limit, and only the worker would ever crash.
//!
//! Protocol, one request at a time: a JSON line `{src, scale, vars}` in;
//! a JSON line `{ok, w, h, len}` (or `{ok: false, error}`) out, followed by
//! `len` bytes of PNG.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use gpui_kit::{App, AppContext as _, Image, ImageFormat};
use resvg::{tiny_skia, usvg};
use serde::{Deserialize, Serialize};

/// Run as the diagram worker (see the module doc).
pub const WORKER_ARG: &str = "--mermaid-worker";
/// The worker stops after this long without a diagram to draw.
const IDLE: Duration = Duration::from_secs(60);
/// The engine's heap; a diagram needing more fails instead of growing.
const JS_MEMORY: usize = 64 << 20;
/// Longest a single diagram may take in the engine.
const JS_TIME: Duration = Duration::from_secs(5);
/// Largest image drawn, in pixels per side.
const MAX_SIDE: f32 = 4096.0;
/// Diagrams kept drawn (by source, theme and scale).
const CACHE: usize = 48;

const PELE: &str = include_str!("../assets/pele/pele.global.js");

#[derive(Serialize, Deserialize)]
struct Request {
    src: String,
    scale: f32,
    /// `--pele-*` colours and fonts, by name without the prefix (`fg`).
    vars: Vec<(String, String)>,
}

#[derive(Serialize, Deserialize, Default)]
struct Reply {
    ok: bool,
    #[serde(default)]
    w: f32,
    #[serde(default)]
    h: f32,
    #[serde(default)]
    len: usize,
    #[serde(default)]
    error: String,
}

// ----- worker -----------------------------------------------------------------------------

/// The worker's main: draw diagrams until stdin closes.
pub fn run_worker() {
    let mut fonts = safe_svg_options();
    fonts.fontdb_mut().load_system_fonts();
    let engine = match Engine::new() {
        Ok(e) => e,
        Err(e) => {
            let _ = reply(&Reply { error: format!("the diagram engine did not start: {e}"), ..Default::default() }, &[]);
            return;
        }
    };
    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { return };
        let Ok(req) = serde_json::from_str::<Request>(&line) else { continue };
        let result = engine.render(&req.src).and_then(|(svg, _, _)| rasterize(&themed(&svg, &req.vars), req.scale, &fonts));
        let ok = match result {
            Ok((png, w, h)) => reply(&Reply { ok: true, w, h, len: png.len(), ..Default::default() }, &png),
            Err(e) => reply(&Reply { error: e, ..Default::default() }, &[]),
        };
        if ok.is_err() {
            return; // the editor went away
        }
    }
}

fn reply(r: &Reply, bytes: &[u8]) -> std::io::Result<()> {
    let mut out = std::io::stdout().lock();
    serde_json::to_writer(&mut out, r)?;
    out.write_all(b"\n")?;
    out.write_all(bytes)?;
    out.flush()
}

struct Engine {
    rt: rquickjs::Runtime,
    ctx: rquickjs::Context,
    started: Arc<Mutex<Instant>>,
}

impl Engine {
    fn new() -> Result<Self, String> {
        let rt = rquickjs::Runtime::new().map_err(|e| e.to_string())?;
        rt.set_memory_limit(JS_MEMORY);
        rt.set_max_stack_size(1 << 20);
        let started = Arc::new(Mutex::new(Instant::now()));
        let s = started.clone();
        // Stop a diagram that takes too long (checked by the engine as it runs).
        rt.set_interrupt_handler(Some(Box::new(move || s.lock().map(|t| t.elapsed() > JS_TIME).unwrap_or(false))));
        let ctx = rquickjs::Context::full(&rt).map_err(|e| e.to_string())?;
        ctx.with(|ctx| -> Result<(), String> {
            *started.lock().unwrap() = Instant::now() + Duration::from_secs(30); // loading is not a diagram
            ctx.eval::<(), _>(PELE).map_err(|e| exception(&ctx, e))?;
            ctx.eval::<(), _>(
                // No links, no images: a diagram draws only its own shapes and text.
                "globalThis.__sf = (src) => { const r = pele.render(src, { padding: 12, links: false, images: false }); \
                 return JSON.stringify({ svg: r.svg, w: r.width, h: r.height }); };",
            )
            .map_err(|e| exception(&ctx, e))
        })?;
        Ok(Self { rt, ctx, started })
    }

    /// The SVG pele draws for `src`, and its size in pixels.
    fn render(&self, src: &str) -> Result<(String, f32, f32), String> {
        *self.started.lock().unwrap() = Instant::now();
        let out = self.ctx.with(|ctx| -> Result<String, String> {
            let f: rquickjs::Function = ctx.globals().get("__sf").map_err(|e| e.to_string())?;
            f.call::<_, String>((src,)).map_err(|e| exception(&ctx, e))
        });
        self.rt.run_gc();
        #[derive(Deserialize)]
        struct Out {
            svg: String,
            w: f32,
            h: f32,
        }
        let o: Out = serde_json::from_str(&out?).map_err(|e| e.to_string())?;
        Ok((o.svg, o.w, o.h))
    }
}

/// The message of a thrown JavaScript error, or the engine's own.
fn exception(ctx: &rquickjs::Ctx<'_>, e: rquickjs::Error) -> String {
    if matches!(e, rquickjs::Error::Exception) {
        let v = ctx.catch();
        if let Some(obj) = v.as_object()
            && let Ok(msg) = obj.get::<_, String>("message")
        {
            return msg;
        }
        if let Some(s) = v.as_string()
            && let Ok(s) = s.to_string()
        {
            return s;
        }
        return "the diagram could not be drawn".into();
    }
    e.to_string()
}

/// `var(--NAME[, fallback])` replaced by concrete values (the SVG renderer
/// does not do CSS variables). Names are the app's `--pele-*` colours and
/// the SVG's own `--x: value` declarations (pele defines short ones on the
/// root, like `--_s: var(--pele-surface, #f3f3f3)`); innermost first.
fn themed(svg: &str, vars: &[(String, String)]) -> String {
    static VAR: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"var\(\s*--([a-zA-Z0-9_-]+)\s*(?:,\s*([^()]*?))?\s*\)").unwrap());
    static DECL: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"--([a-zA-Z0-9_-]+)\s*:\s*([^;\x22]+)").unwrap());
    let ours: HashMap<String, String> = vars.iter().map(|(k, v)| (format!("pele-{k}"), v.clone())).collect();
    let mut s = svg.to_string();
    for _ in 0..8 {
        let mut map = ours.clone();
        for c in DECL.captures_iter(&s) {
            map.entry(c[1].to_string()).or_insert_with(|| c[2].trim().to_string());
        }
        let next = VAR.replace_all(&s, |c: &regex::Captures| match map.get(&c[1]) {
            Some(v) => v.clone(),
            None => c.get(2).map_or_else(|| "currentColor".to_string(), |m| m.as_str().to_string()),
        });
        if next == s {
            break;
        }
        s = next.into_owned();
    }
    s
}

/// SVG options that never read a file or URL named in the SVG (an
/// `<image href>` is refused; only inline `data:` images are drawn).
fn safe_svg_options() -> usvg::Options<'static> {
    let mut opt = usvg::Options { font_family: "Arial".into(), ..Default::default() };
    opt.resources_dir = None;
    opt.image_href_resolver.resolve_string = Box::new(|_, _| None);
    opt
}

/// PNG of `svg` at `scale` (device pixels per pixel), and its size in pixels.
fn rasterize(svg: &str, scale: f32, opt: &usvg::Options) -> Result<(Vec<u8>, f32, f32), String> {
    let tree = usvg::Tree::from_str(svg, opt).map_err(|e| format!("the diagram's SVG could not be read: {e}"))?;
    let size = tree.size();
    let (w, h) = (size.width(), size.height());
    let scale = scale.clamp(0.5, 4.0).min(MAX_SIDE / w.max(1.0)).min(MAX_SIDE / h.max(1.0));
    let mut pixmap = tiny_skia::Pixmap::new((w * scale).ceil() as u32, (h * scale).ceil() as u32)
        .ok_or("the diagram is empty")?;
    resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    let png = pixmap.encode_png().map_err(|e| e.to_string())?;
    Ok((png, w, h))
}

// ----- editor side --------------------------------------------------------------------------

/// A drawn diagram: the image and its size in pixels.
pub struct Diagram {
    pub image: Arc<Image>,
    pub width: f32,
    pub height: f32,
}

#[derive(Clone)]
pub enum Slot {
    Drawing,
    Ready(Arc<Diagram>),
    Failed(Arc<str>),
}

struct Worker {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        // Closing stdin ends it; make sure.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Default)]
struct Pool {
    worker: Mutex<Option<Worker>>,
    cache: Mutex<(HashMap<u64, Slot>, Vec<u64>)>,
    last_used: Mutex<Option<Instant>>,
}

static POOL: LazyLock<Pool> = LazyLock::new(Pool::default);

fn key(src: &str, scale: f32, vars: &[(String, String)]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    src.hash(&mut h);
    scale.to_bits().hash(&mut h);
    vars.hash(&mut h);
    h.finish()
}

/// The diagram for `src`, drawing it in the worker when it is not yet; the
/// windows are refreshed once it is.
pub fn diagram(src: &str, scale: f32, vars: Vec<(String, String)>, cx: &mut App) -> Slot {
    let k = key(src, scale, &vars);
    {
        let mut c = POOL.cache.lock().unwrap();
        if let Some(s) = c.0.get(&k) {
            return s.clone();
        }
        c.0.insert(k, Slot::Drawing);
        c.1.push(k);
        while c.1.len() > CACHE {
            let old = c.1.remove(0);
            c.0.remove(&old);
        }
    }
    let req = Request { src: src.to_string(), scale, vars };
    cx.spawn(async move |cx| {
        let slot = cx.background_spawn(async move { draw(&req) }).await;
        POOL.cache.lock().unwrap().0.insert(k, slot);
        cx.update(|cx| cx.refresh_windows());
        // Stop the worker once nothing has been drawn for a while.
        cx.background_executor().timer(IDLE + Duration::from_secs(1)).await;
        if POOL.last_used.lock().unwrap().is_some_and(|t| t.elapsed() >= IDLE) {
            stop();
        }
    })
    .detach();
    Slot::Drawing
}

/// Stop the worker and forget the drawn diagrams (the preview closed).
pub fn release() {
    stop();
    let mut c = POOL.cache.lock().unwrap();
    c.0.clear();
    c.1.clear();
}

fn stop() {
    POOL.worker.lock().unwrap().take();
}

fn draw(req: &Request) -> Slot {
    let mut guard = POOL.worker.lock().unwrap();
    // One retry: a worker that died (a crash, the time limit) is started again.
    for _ in 0..2 {
        if guard.is_none() {
            match spawn() {
                Ok(w) => *guard = Some(w),
                Err(e) => return Slot::Failed(format!("the diagram worker did not start: {e}").into()),
            }
        }
        let w = guard.as_mut().unwrap();
        match exchange(w, req) {
            Ok(slot) => {
                *POOL.last_used.lock().unwrap() = Some(Instant::now());
                return slot;
            }
            Err(_) => {
                guard.take();
            }
        }
    }
    Slot::Failed("the diagram worker stopped".into())
}

fn spawn() -> std::io::Result<Worker> {
    let exe = std::env::current_exe()?;
    let mut cmd = Command::new(exe);
    cmd.arg(WORKER_ARG).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn()?;
    let stdin = child.stdin.take().ok_or_else(|| std::io::Error::other("no stdin"))?;
    let stdout = BufReader::new(child.stdout.take().ok_or_else(|| std::io::Error::other("no stdout"))?);
    Ok(Worker { child, stdin, stdout })
}

fn exchange(w: &mut Worker, req: &Request) -> std::io::Result<Slot> {
    serde_json::to_writer(&mut w.stdin, req)?;
    w.stdin.write_all(b"\n")?;
    w.stdin.flush()?;
    let mut line = String::new();
    if w.stdout.read_line(&mut line)? == 0 {
        return Err(std::io::Error::other("worker ended"));
    }
    let r: Reply = serde_json::from_str(&line).map_err(std::io::Error::other)?;
    if !r.ok {
        return Ok(Slot::Failed(r.error.into()));
    }
    let mut png = vec![0u8; r.len];
    w.stdout.read_exact(&mut png)?;
    Ok(Slot::Ready(Arc::new(Diagram {
        image: Arc::new(Image::from_bytes(ImageFormat::Png, png)),
        width: r.w,
        height: r.h,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pele_draws_a_flowchart_in_the_engine() {
        let e = Engine::new().expect("engine");
        let (svg, w, h) = e.render("flowchart LR\n  A[web.config] --> B{loads?}\n  B -->|yes| C[app]").expect("render");
        assert!(svg.starts_with("<svg") && w > 50.0 && h > 20.0, "{w}x{h}");
        let svg = themed(&svg, &[("fg".into(), "#111111".into()), ("bg".into(), "#ffffff".into())]);
        assert!(!svg.contains("var(--pele-fg"));
        let mut opt = safe_svg_options();
        opt.fontdb_mut().load_system_fonts();
        let (png, _, _) = rasterize(&svg, 2.0, &opt).expect("png");
        assert!(png.starts_with(b"\x89PNG"));
    }

    #[test]
    fn a_bad_diagram_is_an_error_not_a_crash() {
        let e = Engine::new().expect("engine");
        assert!(e.render("flowchart LR\n  A --> ((((").is_err() || e.render("not mermaid at all").is_err());
    }

    #[test]
    fn svg_cannot_reach_files_or_urls() {
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("secret.png");
        // A real image on disk: an SVG naming it must still not draw it.
        let mut pix = tiny_skia::Pixmap::new(4, 4).unwrap();
        pix.fill(tiny_skia::Color::from_rgba8(255, 0, 0, 255));
        pix.save_png(&png).unwrap();
        let svg = format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4"><image href="{}" width="4" height="4"/></svg>"#, png.display());
        let (out, _, _) = rasterize(&svg, 1.0, &safe_svg_options()).unwrap();
        let drawn = tiny_skia::Pixmap::decode_png(&out).unwrap();
        assert!(drawn.pixels().iter().all(|p| p.alpha() == 0), "the file was drawn into the diagram");
    }

    #[test]
    fn the_engine_has_no_host_access() {
        let e = Engine::new().unwrap();
        e.ctx.with(|ctx| {
            for probe in ["typeof require", "typeof process", "typeof fetch", "typeof XMLHttpRequest", "typeof std", "typeof os"] {
                let t: String = ctx.eval(probe).unwrap();
                assert_eq!(t, "undefined", "{probe}");
            }
            assert!(ctx.eval::<(), _>("import('os')").is_err() || ctx.eval::<String, _>("typeof os").unwrap() == "undefined");
        });
    }

    #[test]
    fn a_runaway_diagram_is_cut_off() {
        let e = Engine::new().unwrap();
        *e.started.lock().unwrap() = Instant::now();
        let r = e.ctx.with(|ctx| ctx.eval::<(), _>("while (true) {}").is_err());
        assert!(r, "an endless loop must be interrupted");
    }

    #[test]
    fn variables_take_values_or_fallbacks() {
        let vars = [("line".to_string(), "#abcdef".to_string())];
        assert_eq!(themed("stroke:var(--pele-line)", &vars), "stroke:#abcdef");
        assert_eq!(themed("fill:var(--pele-x, #123)", &vars), "fill:#123");
        assert_eq!(themed("fill:var(--pele-x, var(--pele-line))", &vars), "fill:#abcdef");
        // pele's own short names, defined on the root.
        let svg = r#"<svg style="--_s:var(--pele-line,#f3f3f3)"><rect fill="var(--_s)"/></svg>"#;
        assert!(themed(svg, &vars).contains("fill=\"#abcdef\""), "{}", themed(svg, &vars));
    }
}

#[cfg(test)]
mod dump {
    #[test]
    #[ignore]
    fn dump_svg() {
        let e = super::Engine::new().unwrap();
        let (svg, _, _) = e.render("flowchart LR\n  A[Package] --> B{Plan OK?}\n  B -->|yes| C[Copy]").unwrap();
        std::fs::write(std::env::var("SVG_OUT").unwrap(), svg).unwrap();
    }
}
