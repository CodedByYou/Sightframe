//! The Preview panel: the open Markdown file rendered as you type, with
//! ```mermaid blocks drawn as diagrams (see `mermaid`). Built while shown;
//! closing the panel stops the diagram worker and drops its images.

use std::sync::Arc;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::text::{MarkdownNode, TextView};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{IconName, Sizable as _, v_flex};
use gpui_kit::*;

use crate::mermaid::{self, Slot};
use crate::workspace::Workspace;

/// Larger files are not previewed (the whole text is parsed on change).
const MAX_BYTES: usize = 2 << 20;
/// Largest local image shown.
const MAX_IMAGE: u64 = 20 << 20;

/// Where a clicked link (or an image) points, and whether it may be
/// followed. A document never makes the app run anything or reach the
/// network on its own: local links open as text in Sightframe, web links
/// open in the browser only when clicked, and everything else (other
/// schemes, network shares, `file://` on another machine) is refused.
#[derive(Debug, PartialEq, Eq)]
pub enum Link {
    /// `#section`: within this document.
    Anchor,
    /// `http`, `https` or `mailto`, for the browser.
    Web(String),
    /// A file on this machine.
    Local(std::path::PathBuf),
    Refused(&'static str),
}

pub fn classify(url: &str, base: Option<&std::path::Path>) -> Link {
    let url = url.trim();
    if url.is_empty() {
        return Link::Refused("an empty link");
    }
    if url.starts_with('#') {
        return Link::Anchor;
    }
    // Network shares: opening one makes Windows sign in to that server.
    if url.starts_with("\\\\") || url.starts_with("//") {
        return Link::Refused("network paths are not opened from documents");
    }
    let scheme_end = url.find(':').filter(|&i| {
        i > 1 && url[..i].chars().all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c)) && url.as_bytes()[0].is_ascii_alphabetic()
    });
    let local = match scheme_end {
        Some(i) => {
            let scheme = url[..i].to_ascii_lowercase();
            match scheme.as_str() {
                "http" | "https" => {
                    let rest = &url[i + 1..];
                    return if rest.starts_with("//") && rest.len() > 2 { Link::Web(url.to_string()) } else { Link::Refused("a malformed web link") };
                }
                "mailto" => return Link::Web(url.to_string()),
                "file" => {
                    let rest = url[i + 1..].trim_start_matches('/');
                    let host_part = url[i + 1..].strip_prefix("//").unwrap_or("");
                    let host = host_part.split('/').next().unwrap_or("");
                    if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
                        return Link::Refused("files on other machines are not opened from documents");
                    }
                    if !cfg!(windows) {
                        format!("/{rest}")
                    } else if rest.as_bytes().get(1) == Some(&b':') && rest.as_bytes()[0].is_ascii_alphabetic() {
                        rest.to_string() // file:///C:/docs/x.md
                    } else {
                        return Link::Refused("a file link without a drive");
                    }
                }
                _ => return Link::Refused("links of this kind are not opened from documents"),
            }
        }
        None => url.to_string(),
    };
    // A path: without its #fragment or ?query, %-escapes decoded.
    let local = local.split(['#', '?']).next().unwrap_or("");
    let decoded = percent_decode(local);
    if decoded.starts_with("\\\\") || decoded.starts_with("//") {
        return Link::Refused("network paths are not opened from documents");
    }
    let path = std::path::PathBuf::from(decoded);
    let path = if path.is_absolute() { path } else if let Some(b) = base { b.join(path) } else { return Link::Refused("the file is not saved yet") };
    Link::Local(path)
}

fn percent_decode(s: &str) -> String {
    let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2]))
        {
            out.push(h * 16 + l);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A local image for the preview, or nothing: remote, `data:`, SVG and
/// anything outside a plain local file are not loaded.
fn image_for(url: &str, base: Option<&std::path::Path>) -> Option<Arc<Image>> {
    static CACHE: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, Arc<Image>>>> =
        std::sync::LazyLock::new(Default::default);
    let Link::Local(path) = classify(url, base) else { return None };
    let ext = path.extension()?.to_string_lossy().to_ascii_lowercase();
    let format = match ext.as_str() {
        "png" => ImageFormat::Png,
        "jpg" | "jpeg" => ImageFormat::Jpeg,
        "gif" => ImageFormat::Gif,
        "webp" => ImageFormat::Webp,
        "bmp" => ImageFormat::Bmp,
        _ => return None,
    };
    if let Some(i) = CACHE.lock().ok()?.get(&path) {
        return Some(i.clone());
    }
    let meta = std::fs::metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > MAX_IMAGE {
        return None;
    }
    let image = Arc::new(Image::from_bytes(format, std::fs::read(&path).ok()?));
    let mut c = CACHE.lock().ok()?;
    if c.len() > 64 {
        c.clear();
    }
    c.insert(path, image.clone());
    Some(image)
}

pub fn is_markdown(path: Option<&std::path::Path>) -> bool {
    path.and_then(|p| p.extension())
        .is_some_and(|e| ["md", "markdown", "mdown", "mkd"].iter().any(|x| e.eq_ignore_ascii_case(x)))
}

fn seahash(s: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

fn hex(c: Hsla) -> String {
    let c = c.to_rgb();
    format!("#{:02x}{:02x}{:02x}", (c.r * 255.0) as u8, (c.g * 255.0) as u8, (c.b * 255.0) as u8)
}

/// pele's colours and fonts from the app's theme, so diagrams match it.
fn theme_vars(cx: &App) -> Vec<(String, String)> {
    let t = cx.theme();
    vec![
        ("bg".into(), hex(t.background)),
        ("fg".into(), hex(t.foreground)),
        ("muted".into(), hex(t.muted_foreground)),
        ("line".into(), hex(t.foreground)),
        ("surface".into(), hex(t.secondary)),
        ("surface-alt".into(), hex(t.muted)),
        ("border".into(), hex(t.border)),
        ("accent".into(), hex(t.primary)),
        ("error".into(), hex(t.danger)),
        ("font".into(), "Arial, Helvetica, sans-serif".into()),
        ("font-mono".into(), "Menlo, Consolas, monospace".into()),
    ]
}

pub fn render(ws: &Workspace, window: &mut Window, cx: &mut Context<Workspace>) -> AnyElement {
    let theme = cx.theme().clone();
    let note = |s: &str| div().p_4().text_sm().text_color(theme.muted_foreground).child(s.to_string()).into_any_element();
    let Some(doc) = ws.active_doc() else {
        return note("Open a Markdown file to see it here.");
    };
    if !is_markdown(doc.path.as_deref()) {
        return note("The preview is for Markdown files (.md).");
    }
    if doc.editor.read(cx).text().len() > MAX_BYTES {
        return note("This file is too large to preview (over 2 MB).");
    }
    let text = doc.text(cx);
    let base = doc.path.as_deref().and_then(|p| p.parent()).map(|p| p.to_path_buf());
    let (img_base, link_base) = (base.clone(), base);
    let ws = cx.entity().downgrade();
    let ws_copy = ws.clone();
    let scale = window.scale_factor();
    let vars = Arc::new(theme_vars(cx));
    let (muted, danger) = (theme.muted_foreground, theme.danger);
    let view = TextView::markdown(("md-preview", doc.id as usize), text)
        // Images: local files only, never fetched from anywhere.
        .image_source(move |url| match image_for(url.as_ref(), img_base.as_deref()) {
            Some(i) => ImageSource::Image(i),
            None => ImageSource::Image(Arc::new(Image::from_bytes(ImageFormat::Png, Vec::new()))),
        })
        // Links: never handed to the system as they are (see `Link`).
        .on_link_click(move |url, event, window, cx| {
            if let ClickEvent::Mouse(m) = event
                && m.up.button != MouseButton::Left
            {
                return;
            }
            let target = classify(url, link_base.as_deref());
            let _ = ws.update(cx, |this, cx| match target {
                Link::Anchor => {}
                Link::Web(u) => cx.open_url(&u),
                Link::Local(p) if p.is_file() => {
                    this.open_path(p, window, cx);
                }
                Link::Local(p) => this.notify_info(format!("{} is not a file here.", p.display()), window, cx),
                Link::Refused(why) => this.notify_info(format!("Not opened: {why}."), window, cx),
            });
        })
        .markdown_block_parser(|node, _| match node {
            markdown::mdast::Node::Code(code) if code.lang.as_deref().is_some_and(|l| l.eq_ignore_ascii_case("mermaid")) => {
                Some(MarkdownNode::new("mermaid", code.value.clone()).text(code.value.clone()))
            }
            _ => None,
        })
        .markdown_block_renderer("mermaid", move |node, _window, cx| {
            let src = node.data::<String>().cloned().unwrap_or_default();
            match mermaid::diagram(&src, scale, (*vars).clone(), cx) {
                // At its own size (text stays readable); a wide one scrolls sideways.
                Slot::Ready(d) => {
                    let key = seahash(&src);
                    let (ws, image) = (ws_copy.clone(), d.image.clone());
                    div()
                        .relative()
                        .w_full()
                        .child(
                            div()
                                .id(SharedString::from(format!("mermaid-{key:x}")))
                                .py_2()
                                .w_full()
                                // Narrower panel: the whole diagram, smaller (Copy keeps full size).
                                .child(img(d.image.clone()).w_full().max_w(px(d.width)).aspect_ratio(d.width / d.height)),
                        )
                        .child(
                            Button::new(SharedString::from(format!("mermaid-copy-{key:x}")))
                                .icon(IconName::Copy)
                                .ghost()
                                .xsmall()
                                .tooltip("Copy diagram as image")
                                .absolute()
                                .top_2()
                                .right_0()
                                .on_click(move |_, window, cx| {
                                    let bg = cx.theme().background.to_rgb();
                                    let bg = [bg.r, bg.g, bg.b].map(|c| (c * 255.0).round() as u8);
                                    let _ = ws.update(cx, |this, cx| {
                                        let done = crate::capture::over(image.bytes(), bg)
                                            .and_then(|shot| this.picture_to_clipboard(&shot, cx));
                                        match done {
                                            Ok(()) => this.notify_info("Copied the diagram as an image.", window, cx),
                                            Err(e) => this.notify_info(format!("The diagram could not be copied: {e}."), window, cx),
                                        }
                                    });
                                }),
                        )
                        .into_any_element()
                }
                Slot::Drawing => div().py_3().text_sm().text_color(muted).child("Drawing diagram…").into_any_element(),
                Slot::Failed(e) => v_flex()
                    .py_2()
                    .gap_1()
                    .child(div().text_sm().text_color(danger).child(format!("Diagram not drawn: {e}")))
                    .child(div().text_xs().text_color(muted).child(src))
                    .into_any_element(),
            }
        });
    div()
        .id(("md-preview-scroll", doc.id as usize))
        .size_full()
        .overflow_y_scroll()
        .px_5()
        .py_4()
        .child(view)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{Link, classify};
    use std::path::Path;

    #[test]
    fn links_are_followed_only_where_safe() {
        let base = Some(Path::new("/srv/docs"));
        assert_eq!(classify("#setup", base), Link::Anchor);
        assert_eq!(classify("https://example.com/a", base), Link::Web("https://example.com/a".into()));
        assert_eq!(classify("mailto:ops@contoso.test", base), Link::Web("mailto:ops@contoso.test".into()));
        assert_eq!(classify("other.md#part", base), Link::Local("/srv/docs/other.md".into()));
        assert_eq!(classify("../a%20b.md", base), Link::Local("/srv/docs/../a b.md".into()));
        for bad in ["javascript:alert(1)", "ms-msdt:/id x", "search-ms:query=x", "ms-appinstaller:?source=x", "vbscript:x",
                    "\\\\server\\share\\x.md", "//server/share/x.md", "file://server/share/x.md", "data:text/html,x", "http:x"] {
            assert!(matches!(classify(bad, base), Link::Refused(_)), "{bad}");
        }
        #[cfg(not(windows))]
        assert_eq!(classify("file:///srv/docs/x.md", base), Link::Local("/srv/docs/x.md".into()));
        #[cfg(windows)]
        {
            assert_eq!(classify("file:///C:/docs/x.md", base), Link::Local("C:/docs/x.md".into()));
            assert!(matches!(classify("file:///srv/docs/x.md", base), Link::Refused(_)), "no drive");
        }
        assert!(matches!(classify("x.md", None), Link::Refused(_)), "unsaved files have no folder");
        // Odd escapes and non-ASCII names do not panic.
        assert_eq!(classify("مرحبا%2.md", base), Link::Local("/srv/docs/مرحبا%2.md".into()));
        assert_eq!(classify("%", base), Link::Local("/srv/docs/%".into()));
    }
}
