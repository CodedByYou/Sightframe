//! What to install when a runtime is missing (one card, wherever it shows:
//! a service's diagnosis, the New service dialog, an IIS application's
//! inspector), and what this server has installed.

use std::path::PathBuf;

use gpui_kit::component::button::Button;
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use np_formats::runtime::InstallHelp;

use crate::workspace::Workspace;

/// Is winget on this machine (Windows 10/11, newer Servers)?
pub(crate) fn winget_available() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        cfg!(windows)
            && std::env::var_os("LOCALAPPDATA")
                .map(|d| PathBuf::from(d).join("Microsoft").join("WindowsApps").join("winget.exe"))
                .is_some_and(|p| p.exists())
    })
}

/// The card: what to install and why, the download page, and for a server
/// without internet the file to fetch elsewhere and the command to run.
/// Nothing is downloaded or installed by the app.
pub(crate) fn install_card(help: &InstallHelp, id: &str, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let page = help.page.clone();
    let command = help.command.clone();
    let winget = help.winget.clone();
    let tip = format!("Run as administrator, in the folder of the downloaded file:\n{command}");
    v_flex()
        .gap_1p5()
        .p_3()
        .rounded(px(6.))
        .border_1()
        .border_color(theme.info.opacity(0.35))
        .bg(theme.info.opacity(0.06))
        .child(
            h_flex()
                .gap_2()
                .items_start()
                .child(Icon::new(IconName::Info).small().text_color(theme.info).mt(px(2.)))
                .child(div().flex_1().min_w_0().text_sm().font_weight(FontWeight::MEDIUM).child(format!("Install the {}", help.product))),
        )
        .child(div().text_xs().text_color(theme.muted_foreground).child(help.why.clone()))
        .child(
            h_flex()
                .gap_2()
                .flex_wrap()
                .child(
                    Button::new(SharedString::from(format!("{id}-page")))
                        .icon(IconName::ExternalLink)
                        .label("Open the download page")
                        .xsmall()
                        .on_click(move |_, _, cx| cx.open_url(&page)),
                )
                .child(
                    Button::new(SharedString::from(format!("{id}-cmd")))
                        .icon(IconName::Copy)
                        .label("Copy the install command")
                        .xsmall()
                        .outline()
                        .tooltip(tip)
                        .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(command.clone()))),
                )
                .when(winget_available() && !winget.is_empty(), |el| {
                    el.child(
                        Button::new(SharedString::from(format!("{id}-winget")))
                            .icon(IconName::Copy)
                            .label("Copy the winget command")
                            .xsmall()
                            .outline()
                            .tooltip(winget.clone())
                            .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(winget.clone()))),
                    )
                }),
        )
        .child(div().text_xs().text_color(theme.muted_foreground).child(format!(
            "No internet on this server? Download {} on another computer (the newest patch), copy it here, and run it.",
            help.file
        )))
        .when_some(help.after.clone(), |el, a| el.child(div().text_xs().text_color(theme.muted_foreground).child(format!("Afterwards: {a}"))))
        .into_any_element()
}

/// What this server has: the .NET runtimes, .NET Framework, the IIS
/// modules people install by hand.
#[derive(Clone, Debug, Default)]
pub struct ServerSummary {
    pub installed: Option<np_services::diagnose::Installed>,
    pub iis: bool,
    pub hosting_module: bool,
    pub url_rewrite: bool,
    pub arr: bool,
    pub winget: bool,
}

/// Read it (file checks and one registry read: fast; still off the UI thread).
pub fn server_summary() -> ServerSummary {
    let env = |v: &str| std::env::var_os(v).map(PathBuf::from);
    let pf = env("ProgramFiles");
    let windir = env("windir").or_else(|| env("SystemRoot"));
    let inetsrv = windir.map(|w| w.join("System32").join("inetsrv"));
    ServerSummary {
        installed: np_services::diagnose::installed(),
        iis: inetsrv.as_ref().is_some_and(|i| i.join("appcmd.exe").exists()),
        hosting_module: pf.as_ref().is_some_and(|p| p.join("IIS").join("Asp.Net Core Module").join("V2").join("aspnetcorev2.dll").exists()),
        url_rewrite: inetsrv.as_ref().is_some_and(|i| i.join("rewrite.dll").exists()),
        arr: pf.as_ref().is_some_and(|p| p.join("IIS").join("Application Request Routing").join("requestRouter.dll").exists()),
        winget: winget_available(),
    }
}

/// The "This server" dialog's content.
pub struct ServerDialog {
    summary: Option<ServerSummary>,
    _task: Task<()>,
}

impl Render for ServerDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let Some(s) = &self.summary else {
            return v_flex().child(div().text_sm().text_color(theme.muted_foreground).child("Reading…"));
        };
        let yes_no = |label: &str, on: bool, note: &str| {
            h_flex()
                .gap_2()
                .items_center()
                .text_sm()
                .child(Icon::new(if on { IconName::CircleCheck } else { IconName::Minus }).small().text_color(if on { theme.success } else { theme.muted_foreground }))
                .child(div().w(px(220.)).child(label.to_string()))
                .child(div().text_xs().text_color(theme.muted_foreground).child(if on { "installed".to_string() } else { note.to_string() }))
        };
        let mut body = v_flex().gap_2();
        let Some(inst) = &s.installed else {
            return body.child(div().text_sm().text_color(theme.muted_foreground).child("This is read on the Windows server itself."));
        };
        body = body.child(div().text_xs().font_weight(FontWeight::MEDIUM).text_color(theme.muted_foreground).child(".NET"));
        if inst.runtimes.is_empty() {
            body = body.child(div().text_sm().child("No .NET (Core / 5+) runtime: .NET programs that aren't self-contained can't run here."));
        }
        let mut names: Vec<&String> = inst.runtimes.iter().map(|(n, _)| n).collect();
        names.dedup();
        for n in names {
            let versions: Vec<&str> = inst.runtimes.iter().filter(|(m, _)| m == n).map(|(_, v)| v.as_str()).collect();
            let friendly = match n.as_str() {
                "Microsoft.NETCore.App" => ".NET Runtime",
                "Microsoft.AspNetCore.App" => "ASP.NET Core Runtime",
                "Microsoft.WindowsDesktop.App" => ".NET Desktop Runtime",
                other => other,
            };
            let label = if versions.len() == 1 { "version" } else { "versions" };
            body = body.child(yes_no(friendly, true, "")).child(
                div()
                    .pl(px(26.))
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(format!("{label} {}", versions.join(", "))),
            );
        }
        body = body.child(yes_no(
            ".NET Framework",
            inst.netfx_release.is_some(),
            "not found",
        ));
        if let Some(v) = inst.netfx_release.and_then(np_formats::runtime::netfx_version) {
            body = body.child(div().pl(px(26.)).text_xs().text_color(theme.muted_foreground).child(format!("version {v}")));
        }
        if s.iis {
            body = body
                .child(div().pt_2().text_xs().font_weight(FontWeight::MEDIUM).text_color(theme.muted_foreground).child("IIS"))
                .child(yes_no("ASP.NET Core Module (Hosting Bundle)", s.hosting_module, "not installed: ASP.NET Core sites can't run"))
                .child(yes_no("URL Rewrite", s.url_rewrite, "not installed: <rewrite> rules fail with 500.19"))
                .child(yes_no("Application Request Routing", s.arr, "not installed: reverse proxy rules can't forward"));
        }
        body.child(div().pt_2().text_xs().text_color(theme.muted_foreground).child(if s.winget {
            "winget is available: install cards offer a winget command too."
        } else {
            "winget isn't available here: install from the downloaded installers."
        }))
    }
}

impl Workspace {
    /// What this server has installed.
    pub(crate) fn open_server_info(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dialog = cx.new(|cx| ServerDialog {
            summary: None,
            _task: cx.spawn(async move |this, cx| {
                let s = cx.background_spawn(async { server_summary() }).await;
                let _ = this.update(cx, |d: &mut ServerDialog, cx| {
                    d.summary = Some(s);
                    cx.notify();
                });
            }),
        });
        window.open_dialog(cx, move |d, _, _| d.title("This server").w(px(560.)).child(dialog.clone()));
    }
}
