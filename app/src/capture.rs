//! Copy view as image: the open tab's area of the window, as a PNG on the
//! clipboard. The app copies its own window's pixels (Windows: PrintWindow
//! with full-content rendering; macOS: CoreGraphics' image of the app's own
//! window); nothing else on the screen is read.

use gpui_kit::*;
use resvg::tiny_skia;

/// The window's pixels, RGBA, top row first, in device pixels.
pub struct Shot {
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// `bounds` (window points) of `shot`, made opaque.
pub fn crop(shot: &Shot, bounds: Bounds<Pixels>, scale: f32) -> Result<Shot, String> {
    let x0 = ((f32::from(bounds.origin.x) * scale).round().max(0.0) as u32).min(shot.width);
    let y0 = ((f32::from(bounds.origin.y) * scale).round().max(0.0) as u32).min(shot.height);
    let x1 = ((f32::from(bounds.origin.x + bounds.size.width) * scale).round() as u32).min(shot.width);
    let y1 = ((f32::from(bounds.origin.y + bounds.size.height) * scale).round() as u32).min(shot.height);
    let (w, h) = (x1.saturating_sub(x0), y1.saturating_sub(y0));
    if w == 0 || h == 0 {
        return Err("the view is empty".into());
    }
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for row in y0..y1 {
        let start = ((row * shot.width + x0) * 4) as usize;
        out.extend_from_slice(&shot.rgba[start..start + (w * 4) as usize]);
    }
    for px in out.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
    Ok(Shot { rgba: out, width: w, height: h })
}

/// A PNG's pixels laid over `bg` (diagrams have a clear background, which
/// many Windows programs paste as black).
pub fn over(png: &[u8], bg: [u8; 3]) -> Result<Shot, String> {
    let p = tiny_skia::Pixmap::decode_png(png).map_err(|e| e.to_string())?;
    let mut rgba = p.data().to_vec(); // premultiplied
    for px in rgba.as_chunks_mut::<4>().0 {
        let a = 255 - px[3] as u32;
        for i in 0..3 {
            px[i] = (px[i] as u32 + (bg[i] as u32 * a + 127) / 255).min(255) as u8;
        }
        px[3] = 255;
    }
    Ok(Shot { rgba, width: p.width(), height: p.height() })
}

/// Where `text` holds a secret value: a password, key or token in a
/// connection string (`Password=…;`), JSON (`"ApiKey": "…"`), YAML or INI
/// (`password: …`), or XML (`<add key="ClientSecret" value="…" />`,
/// `password="…"`, `<Password>…</Password>`). Byte ranges of the values.
pub fn secret_ranges(text: &str) -> Vec<std::ops::Range<usize>> {
    const WORDS: [&str; 14] = [
        "password", "passwd", "pwd", "secret", "token", "apikey", "api_key", "api-key", "accountkey",
        "sharedaccesskey", "sharedaccesssignature", "privatekey", "private_key", "accesskey",
    ];
    // Names of a secret, not the secret (`TokenName`, `SecretUrl`).
    const NOT: [&str; 8] = ["name", "url", "uri", "endpoint", "path", "file", "type", "header"];
    let ident = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.');
    let mut out: Vec<std::ops::Range<usize>> = Vec::new();
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        let base = at;
        at += line.len();
        let body = line.trim_end_matches(['\n', '\r']);
        let low = body.to_ascii_lowercase(); // same byte offsets
        let b = low.as_bytes();
        for w in WORDS {
            let mut from = 0;
            while let Some(i) = low[from..].find(w).map(|i| i + from) {
                from = i + w.len();
                let (mut ks, mut ke) = (i, i + w.len());
                while ks > 0 && ident(b[ks - 1]) {
                    ks -= 1;
                }
                while ke < b.len() && ident(b[ke]) {
                    ke += 1;
                }
                if NOT.iter().any(|n| low[ks..ke].ends_with(n)) {
                    continue;
                }
                let skip_ws = |mut j: usize| {
                    while j < b.len() && b[j] == b' ' {
                        j += 1;
                    }
                    j
                };
                let mut j = ke;
                if j < b.len() && matches!(b[j], b'"' | b'\'') {
                    j += 1; // the key's closing quote
                }
                j = skip_ws(j);
                let start = if j < b.len() && matches!(b[j], b':' | b'=') {
                    skip_ws(j + 1)
                } else if j < b.len() && b[j] == b'>' && ks > 0 && b[ks - 1] == b'<' {
                    j + 1 // <Password>…</Password>
                } else if let Some(v) = low[j..].find("value=") {
                    j + v + 6 // key="ApiKey" value="…"
                } else {
                    continue;
                };
                let (vs, ve) = match b.get(start) {
                    Some(&q @ (b'"' | b'\'')) => {
                        let e = low[start + 1..].find(q as char).map_or(b.len(), |e| start + 1 + e);
                        (start + 1, e)
                    }
                    _ => {
                        let mut e = start;
                        while e < b.len() && !matches!(b[e], b';' | b',' | b'"' | b'\'' | b'<' | b'#' | b'}' | b']') {
                            if low[e..].starts_with("&quot;") {
                                break;
                            }
                            e += 1;
                        }
                        while e > start && b[e - 1] == b' ' {
                            e -= 1;
                        }
                        (start, e)
                    }
                };
                let v = &low[vs..ve];
                if v.is_empty() || matches!(v, "null" | "~" | "true" | "false") || v.starts_with("${") || v.starts_with('{') {
                    continue;
                }
                out.push(base + vs..base + ve);
            }
        }
    }
    out.sort_by_key(|r| r.start);
    out.dedup_by(|b, a| {
        if b.start <= a.end {
            a.end = a.end.max(b.end);
            true
        } else {
            false
        }
    });
    out
}

/// `rects` (window points) of `shot`, whose top left is at `origin`,
/// painted over in `color`: secrets blanked out of a picture.
pub fn redact(shot: &mut Shot, origin: Point<Pixels>, rects: &[Bounds<Pixels>], scale: f32, color: [u8; 3]) {
    for r in rects {
        let dev = |v: Pixels, o: Pixels| ((f32::from(v - o)) * scale).round().max(0.0) as u32;
        let (x0, x1) = (dev(r.origin.x, origin.x).min(shot.width), dev(r.origin.x + r.size.width, origin.x).min(shot.width));
        // A little inside the line, as a bar.
        let inset = r.size.height * 0.12;
        let (y0, y1) = (
            dev(r.origin.y + inset, origin.y).min(shot.height),
            dev(r.origin.y + r.size.height - inset, origin.y).min(shot.height),
        );
        for y in y0..y1 {
            for x in x0..x1 {
                let i = ((y * shot.width + x) * 4) as usize;
                shot.rgba[i..i + 3].copy_from_slice(&color);
            }
        }
    }
}

/// An opaque `shot` as a PNG.
pub fn png(shot: &Shot) -> Result<Vec<u8>, String> {
    let size = tiny_skia::IntSize::from_wh(shot.width, shot.height).ok_or("the view is empty")?;
    let pixmap = tiny_skia::Pixmap::from_vec(shot.rgba.clone(), size).ok_or("the image could not be made")?;
    pixmap.encode_png().map_err(|e| e.to_string())
}

/// An opaque `shot` as a packed DIB (`CF_DIB`): a BITMAPINFOHEADER, then
/// 32-bit BGRA rows, bottom row first.
pub fn dib(shot: &Shot) -> Vec<u8> {
    let (w, h) = (shot.width, shot.height);
    let mut out = Vec::with_capacity(40 + (w * h * 4) as usize);
    for v in [40u32, w, h] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
    for v in [0u32, w * h * 4, 0, 0, 0, 0] {
        out.extend_from_slice(&v.to_le_bytes()); // BI_RGB, size, dpi, colours
    }
    for row in (0..h).rev() {
        let start = (row * w * 4) as usize;
        for px in shot.rgba[start..start + (w * 4) as usize].as_chunks::<4>().0 {
            out.extend_from_slice(&[px[2], px[1], px[0], 255]);
        }
    }
    out
}

/// `shot` on the clipboard as a picture. On Windows both as PNG (Office,
/// Teams, browsers) and as a DIB (Paint, Remote Desktop and most older
/// programs paste only that).
pub fn to_clipboard(shot: &Shot, cx: &mut App) -> Result<(), String> {
    let png = png(shot)?;
    #[cfg(windows)]
    {
        let _ = cx;
        windows_clipboard(&png, &dib(shot))
    }
    #[cfg(not(windows))]
    {
        cx.write_to_clipboard(ClipboardItem::new_image(&Image::from_bytes(ImageFormat::Png, png)));
        Ok(())
    }
}

#[cfg(windows)]
fn windows_clipboard(png: &[u8], dib: &[u8]) -> Result<(), String> {
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
    };
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    const CF_DIB: u32 = 8;
    // SAFETY: the clipboard is opened and closed here; each block of memory
    // is either handed to the system by SetClipboardData or freed.
    unsafe fn put(format: u32, bytes: &[u8]) -> bool {
        unsafe {
            let mem = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
            if mem.is_null() {
                return false;
            }
            let ptr = GlobalLock(mem);
            if ptr.is_null() {
                GlobalFree(mem);
                return false;
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len());
            GlobalUnlock(mem);
            if SetClipboardData(format, mem).is_null() {
                GlobalFree(mem);
                return false;
            }
            true
        }
    }
    unsafe {
        let name: Vec<u16> = "PNG\0".encode_utf16().collect();
        let png_format = RegisterClipboardFormatW(name.as_ptr());
        // Another program may hold the clipboard for a moment.
        let mut open = false;
        for _ in 0..10 {
            if OpenClipboard(std::ptr::null_mut()) != 0 {
                open = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        if !open {
            return Err("another program is using the clipboard".into());
        }
        EmptyClipboard();
        let ok = put(CF_DIB, dib) & (png_format == 0 || put(png_format, png));
        CloseClipboard();
        if ok { Ok(()) } else { Err("the clipboard did not take the picture".into()) }
    }
}

#[cfg(target_os = "macos")]
pub fn window(window: &Window) -> Result<Shot, String> {
    use objc2::runtime::AnyObject;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::ffi::c_void;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGPoint {
        x: f64,
        y: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGSize {
        width: f64,
        height: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGRect {
        origin: CGPoint,
        size: CGSize,
    }
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGWindowListCreateImage(rect: CGRect, list: u32, window: u32, image: u32) -> *mut c_void;
        fn CGImageGetWidth(image: *mut c_void) -> usize;
        fn CGImageGetHeight(image: *mut c_void) -> usize;
        fn CGImageRelease(image: *mut c_void);
        fn CGColorSpaceCreateDeviceRGB() -> *mut c_void;
        fn CGColorSpaceRelease(space: *mut c_void);
        fn CGBitmapContextCreate(
            data: *mut c_void,
            width: usize,
            height: usize,
            bits: usize,
            row: usize,
            space: *mut c_void,
            info: u32,
        ) -> *mut c_void;
        fn CGContextDrawImage(ctx: *mut c_void, rect: CGRect, image: *mut c_void);
        fn CGContextRelease(ctx: *mut c_void);
    }
    const INCLUDING_WINDOW: u32 = 1 << 3;
    const IGNORE_FRAMING: u32 = 1 << 0;
    const BEST_RESOLUTION: u32 = 1 << 3;
    const PREMULTIPLIED_LAST: u32 = 1; // kCGImageAlphaPremultipliedLast, RGBA bytes

    let handle = HasWindowHandle::window_handle(window).map_err(|e| e.to_string())?;
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        return Err("not an AppKit window".into());
    };
    let view = appkit.ns_view.as_ptr().cast::<AnyObject>();
    // SAFETY: AppKit and CoreGraphics calls on the main thread with this
    // window's live view; every CF object created here is released here.
    unsafe {
        let ns_window: *mut AnyObject = objc2::msg_send![view, window];
        if ns_window.is_null() {
            return Err("the window is not shown".into());
        }
        let number: isize = objc2::msg_send![ns_window, windowNumber];
        let null = CGRect { origin: CGPoint { x: f64::INFINITY, y: f64::INFINITY }, size: CGSize { width: 0.0, height: 0.0 } };
        let image = CGWindowListCreateImage(null, INCLUDING_WINDOW, number as u32, IGNORE_FRAMING | BEST_RESOLUTION);
        if image.is_null() {
            return Err("macOS did not give the window's image".into());
        }
        let (w, h) = (CGImageGetWidth(image), CGImageGetHeight(image));
        let mut rgba = vec![0u8; w * h * 4];
        let space = CGColorSpaceCreateDeviceRGB();
        let ctx = CGBitmapContextCreate(rgba.as_mut_ptr().cast(), w, h, 8, w * 4, space, PREMULTIPLIED_LAST);
        if !ctx.is_null() {
            let rect = CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: w as f64, height: h as f64 } };
            CGContextDrawImage(ctx, rect, image);
            CGContextRelease(ctx);
        }
        CGColorSpaceRelease(space);
        CGImageRelease(image);
        if ctx.is_null() {
            return Err("the image could not be read".into());
        }
        Ok(Shot { rgba, width: w as u32, height: h as u32 })
    }
}

#[cfg(windows)]
pub fn window(window: &Window) -> Result<Shot, String> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Foundation::{HWND, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleBitmap, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
        DeleteObject, GetDC, GetDIBits, ReleaseDC, SelectObject,
    };
    use windows_sys::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
    use windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect;
    const PW_CLIENTONLY: PRINT_WINDOW_FLAGS = 1;
    const PW_RENDERFULLCONTENT: PRINT_WINDOW_FLAGS = 2;

    let handle = HasWindowHandle::window_handle(window).map_err(|e| e.to_string())?;
    let RawWindowHandle::Win32(win) = handle.as_raw() else {
        return Err("not a Win32 window".into());
    };
    let hwnd = win.hwnd.get() as HWND;
    // SAFETY: GDI calls on this window's own HWND; every DC and bitmap made
    // here is released here.
    unsafe {
        let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        if GetClientRect(hwnd, &mut rc) == 0 {
            return Err("the window's size could not be read".into());
        }
        let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
        if w <= 0 || h <= 0 {
            return Err("the window is empty".into());
        }
        let screen = GetDC(hwnd);
        let dc = CreateCompatibleDC(screen);
        let bmp = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(dc, bmp as _);
        let ok = PrintWindow(hwnd, dc, PW_CLIENTONLY | PW_RENDERFULLCONTENT) != 0;
        // GetDIBits reads a bitmap that is not selected into a DC.
        SelectObject(dc, old);
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // top row first
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..std::mem::zeroed()
        };
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        let rows = GetDIBits(dc, bmp, 0, h as u32, bgra.as_mut_ptr().cast(), &mut info, DIB_RGB_COLORS);
        DeleteObject(bmp as _);
        DeleteDC(dc);
        ReleaseDC(hwnd, screen);
        if !ok || rows == 0 {
            return Err("Windows did not give the window's image".into());
        }
        for px in bgra.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
        Ok(Shot { rgba: bgra, width: w as u32, height: h as u32 })
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
pub fn window(_window: &Window) -> Result<Shot, String> {
    Err("not supported on this system".into())
}

#[cfg(test)]
mod tests {
    use super::{Shot, crop, dib, over, png, secret_ranges, tiny_skia};
    use gpui_kit::{Bounds, point, px, size};

    #[test]
    fn crops_the_view_at_the_scale() {
        // 4×2 device pixels, each pixel's red = its column, green = its row.
        let mut rgba = Vec::new();
        for y in 0..2u8 {
            for x in 0..4u8 {
                rgba.extend_from_slice(&[x, y, 0, 200]);
            }
        }
        let shot = Shot { rgba, width: 4, height: 2 };
        let b = Bounds { origin: point(px(1.0), px(0.0)), size: size(px(1.0), px(1.0)) };
        let c = crop(&shot, b, 2.0).unwrap();
        assert_eq!((c.width, c.height), (2, 2));
        let p = tiny_skia::Pixmap::decode_png(&png(&c).unwrap()).unwrap();
        let (a, z) = (p.pixel(0, 0).unwrap(), p.pixel(1, 1).unwrap());
        assert_eq!((a.red(), z.red(), z.green(), a.alpha()), (2, 3, 1, 255));
        // DIB: 40-byte header, bottom row first, BGRA.
        let d = dib(&c);
        assert_eq!(d.len(), 40 + 2 * 2 * 4);
        assert_eq!(&d[4..12], &[2, 0, 0, 0, 2, 0, 0, 0]);
        assert_eq!(&d[40..44], &[0, 1, 2, 255], "bottom-left pixel: column 2, row 1");
    }

    #[test]
    fn clear_diagrams_are_laid_over_the_background() {
        let mut p = tiny_skia::Pixmap::new(1, 1).unwrap(); // fully clear
        p.fill(tiny_skia::Color::TRANSPARENT);
        let s = over(&p.encode_png().unwrap(), [250, 249, 248]).unwrap();
        assert_eq!(s.rgba, vec![250, 249, 248, 255]);
    }

    #[test]
    fn secrets_are_found_for_blanking() {
        let found = |t: &str| secret_ranges(t).into_iter().map(|r| t[r].to_string()).collect::<Vec<_>>();
        assert_eq!(found(r#"<add name="Db" connectionString="Server=sql01;User Id=app;Password=Hunter2;" />"#), ["Hunter2"]);
        assert_eq!(found(r#"connectionString="Data Source=x;pwd=a b c&quot; />"#), ["a b c"]);
        assert_eq!(found(r#"{ "Jwt": { "Secret": "abc123" }, "ApiToken": "tok-1" }"#), ["abc123", "tok-1"]);
        assert_eq!(found(r#"<add key="ApiKey" value="k-1" />"#), ["k-1"]);
        assert_eq!(found("redis:\n  password: x y  # local\n"), ["x y"]);
        assert_eq!(found("<Password>p@ss</Password>"), ["p@ss"]);
        assert_eq!(found("Endpoint=sb://x/;SharedAccessKeyName=RootManageSharedAccessKey;SharedAccessKey=abc=;"), ["abc="]);
        assert_eq!(found("cache:6380,password=r3d1s,ssl=True"), ["r3d1s"]);
        // Byte offsets stay right after non-ASCII text.
        assert_eq!(found("// كلمة\n\"Password\": \"سر\""), ["سر"]);
        for none in [
            "# Release flow\n\nSwitching is a pool recycle.",
            r#"{ "Password": "", "Token": null, "TokenName": "x", "SecretUrl": "https://vault" }"#,
            r#"<add name="Db" connectionString="Server=sql01;Integrated Security=true" />"#,
            r#"{ "Password": "${DB_PASSWORD}" }"#,
        ] {
            assert!(secret_ranges(none).is_empty(), "{none}");
        }
    }
}
