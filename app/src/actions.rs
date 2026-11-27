//! Every command the app understands, with its default key bindings and
//! menu placement. `secondary` is Cmd on macOS and Ctrl elsewhere.

use gpui_kit::{App, KeyBinding, Menu, MenuItem, actions};

actions!(
    notepadpro,
    [
        NewFile,
        OpenFile,
        Save,
        SaveAs,
        SaveAll,
        CloseTab,
        NextTab,
        PrevTab,
        ReopenClosedTab,
        Find,
        FindReplace,
        FindNext,
        FindPrev,
        CloseFind,
        CloseGoTo,
        ToggleSidebar,
        FormatDocument,
        MinifyDocument,
        GoToLine,
        ToggleWordWrap,
        ToggleTypingGlow,
        TogglePathBarKeys,
        ToggleJsonSnippets,
        ToggleWebConfigCommands,
        ShowWebConfigCommands,
        ToggleReadOnly,
        OpenLauncher,
        ShowAbout,
        ShowHealth,
        ShowKeys,
        ShowTree,
        ShowPreview,
        CopyViewAsImage,
        ShowHistory,
        ShowIis,
        OpenIisManager,
        OpenServices,
        FindInFolder,
        EditConnectionString,
        AddConnectionString,
        SavedConnections,
        EditNlogTargets,
        QuickFix,
        ShowChanges,
        TrackFolder,
        OpenFolder,
        FoldAll,
        UnfoldAll,
        ExpandNode,
        CollapseNode,
        ChooseTheme,
        ZoomIn,
        ZoomOut,
        ZoomReset,
        AddToExplorer,
        RemoveFromExplorer,
        DefaultApps,
        HidePanel,
        TakeSnapshot,
        CompareWithFile,
        CompareWithSaved,
        CompareWithTab,
        CompareSectionWith,
        SelectBlockForCompare,
        CompareWithSelectedBlock,
        CopyPath,
        RevealInFolder,
        ToggleTheme,
        Quit,
    ]
);

/// Key context of the workspace root element.
pub const WORKSPACE: &str = "Workspace";

/// `secondary` means Cmd on macOS and Ctrl elsewhere.
/// Leaked once at startup: key bindings want `&'static str`.
fn k(keys: &str) -> &'static str {
    let m = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    Box::leak(keys.replace("secondary", m).into_boxed_str())
}

pub fn bind_keys(cx: &mut App) {
    let ws = Some(WORKSPACE);
    // The editor binds Cmd/Ctrl+F to its built-in search inside the "Input"
    // context. Our find bar (regex, whole word, replace with captures)
    // replaces it, so bind the same keys in that context too: later bindings
    // win at equal depth.
    let input = Some("Input");
    cx.bind_keys([
        KeyBinding::new(k("secondary-n"), NewFile, ws),
        KeyBinding::new(k("secondary-o"), OpenFile, ws),
        KeyBinding::new(k("secondary-s"), Save, ws),
        KeyBinding::new(k("secondary-shift-s"), SaveAs, ws),
        KeyBinding::new(k("secondary-alt-s"), SaveAll, ws),
        KeyBinding::new(k("secondary-w"), CloseTab, ws),
        KeyBinding::new("ctrl-tab", NextTab, ws),
        KeyBinding::new("ctrl-shift-tab", PrevTab, ws),
        KeyBinding::new(k("secondary-alt-right"), NextTab, ws),
        KeyBinding::new(k("secondary-alt-left"), PrevTab, ws),
        KeyBinding::new(k("secondary-shift-t"), ReopenClosedTab, ws),
        KeyBinding::new(k("secondary-f"), Find, input),
        KeyBinding::new(k("secondary-f"), Find, ws),
        KeyBinding::new(k("secondary-alt-f"), FindReplace, input),
        KeyBinding::new(k("secondary-alt-f"), FindReplace, ws),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-h", FindReplace, input),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-h", FindReplace, ws),
        // Ctrl+G is Go to Line off macOS, so Cmd+G find-next is macOS only.
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-g", FindNext, ws),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-g", FindPrev, ws),
        KeyBinding::new(k("secondary-shift-f"), FindInFolder, ws),
        KeyBinding::new(k("secondary-shift-f"), FindInFolder, input),
        KeyBinding::new("f3", FindNext, ws),
        KeyBinding::new("shift-f3", FindPrev, ws),
        KeyBinding::new("escape", CloseFind, Some("FindBar")),
        KeyBinding::new("escape", CloseGoTo, Some("GoToBar")),
        KeyBinding::new(k("secondary-b"), ToggleSidebar, ws),
        KeyBinding::new(k("secondary-."), QuickFix, ws),
        KeyBinding::new(k("secondary-."), QuickFix, input),
        KeyBinding::new("alt-shift-f", FormatDocument, ws),
        KeyBinding::new("alt-shift-f", FormatDocument, input),
        KeyBinding::new("ctrl-g", GoToLine, ws),
        KeyBinding::new("ctrl-g", GoToLine, input),
        KeyBinding::new("alt-z", ToggleWordWrap, ws),
        KeyBinding::new("alt-z", ToggleWordWrap, input),
        // Hidden: not in any menu.
        KeyBinding::new(k("secondary-shift-p"), OpenLauncher, ws),
        KeyBinding::new(k("secondary-shift-p"), OpenLauncher, input),
        KeyBinding::new("f1", OpenLauncher, ws),
        KeyBinding::new("f1", OpenLauncher, input),
        KeyBinding::new(k("secondary-alt-shift-g"), ToggleTypingGlow, ws),
        KeyBinding::new(k("secondary-alt-shift-g"), ToggleTypingGlow, input),
        KeyBinding::new(k("secondary-shift-m"), ShowHealth, ws),
        KeyBinding::new(k("secondary-shift-o"), ShowKeys, ws),
        KeyBinding::new(k("secondary-shift-j"), ShowTree, ws),
        KeyBinding::new(k("secondary-shift-v"), ShowPreview, ws),
        KeyBinding::new(k("secondary-shift-c"), CopyViewAsImage, ws),
        KeyBinding::new(k("secondary-shift-c"), CopyViewAsImage, input),
        KeyBinding::new(k("secondary-shift-y"), ShowHistory, ws),
        KeyBinding::new(k("secondary-shift-i"), ShowIis, ws),
        KeyBinding::new(k("secondary-shift-k"), ShowChanges, ws),
        KeyBinding::new(k("secondary-="), ZoomIn, ws),
        KeyBinding::new(k("secondary-="), ZoomIn, input),
        KeyBinding::new(k("secondary-shift-="), ZoomIn, ws),
        KeyBinding::new(k("secondary--"), ZoomOut, ws),
        KeyBinding::new(k("secondary--"), ZoomOut, input),
        KeyBinding::new(k("secondary-0"), ZoomReset, ws),
        KeyBinding::new(k("secondary-0"), ZoomReset, input),
        KeyBinding::new(k("secondary-k secondary-0"), FoldAll, ws),
        KeyBinding::new(k("secondary-k secondary-0"), FoldAll, input),
        KeyBinding::new(k("secondary-k secondary-j"), UnfoldAll, ws),
        KeyBinding::new(k("secondary-k secondary-j"), UnfoldAll, input),
        KeyBinding::new(k("secondary-shift-d"), CompareWithFile, ws),
        KeyBinding::new(k("secondary-q"), Quit, None),
    ]);
}

/// A shortcut hint written the macOS way ("Health (⌘⇧M)"), as Windows writes
/// it elsewhere ("Health (Ctrl+Shift+M)"). Each distinct text is converted
/// once and kept, so callers keep plain `&'static str`s.
pub fn keys(mac: &'static str) -> &'static str {
    if cfg!(target_os = "macos") {
        return mac;
    }
    static DONE: std::sync::Mutex<Vec<(&'static str, &'static str)>> = std::sync::Mutex::new(Vec::new());
    let mut done = DONE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, win)) = done.iter().find(|(m, _)| *m == mac) {
        return win;
    }
    let win: &'static str = Box::leak(windows_keys(mac).into_boxed_str());
    done.push((mac, win));
    win
}

fn windows_keys(mac: &str) -> String {
    let mut out = String::with_capacity(mac.len() + 8);
    for c in mac.chars() {
        match c {
            '⌘' => out.push_str("Ctrl+"),
            '⇧' => out.push_str("Shift+"),
            '⌥' => out.push_str("Alt+"),
            '−' => out.push('-'),
            c => out.push(c),
        }
    }
    out
}


/// The menus. `windows` lays them out the Windows way (in the title bar):
/// no app menu, Exit at the bottom of File, the theme under View and the
/// Explorer entries under Tools.
pub fn menus(windows: bool) -> Vec<Menu> {
    let mut file = vec![
        MenuItem::action("New", NewFile),
        MenuItem::action("Open…", OpenFile),
        MenuItem::action("Open Folder…", OpenFolder),
        MenuItem::action("Track Folder…", TrackFolder),
        MenuItem::action("Reopen Closed Tab", ReopenClosedTab),
        MenuItem::separator(),
        MenuItem::action("Save", Save),
        MenuItem::action("Save As…", SaveAs),
        MenuItem::action("Save All", SaveAll),
        MenuItem::separator(),
        MenuItem::action("Copy Full Path", CopyPath),
        MenuItem::action("Reveal in Folder", RevealInFolder),
        MenuItem::separator(),
        MenuItem::action("Close Tab", CloseTab),
    ];
    let mut view = vec![
        MenuItem::action("Command Launcher\u{2026}", OpenLauncher),
        MenuItem::separator(),
        MenuItem::action("Open Files Sidebar", ToggleSidebar),
        MenuItem::action("Zoom In", ZoomIn),
        MenuItem::action("Zoom Out", ZoomOut),
        MenuItem::action("Actual Size", ZoomReset),
        MenuItem::action("Toggle Keys in Path Bar", TogglePathBarKeys),
        MenuItem::action("Toggle Read-Only Mode (IIS and services)", ToggleReadOnly),
        MenuItem::separator(),
        MenuItem::action("Health", ShowHealth),
        MenuItem::action("Keys", ShowKeys),
        MenuItem::action("Tree", ShowTree),
        MenuItem::action("Markdown Preview", ShowPreview),
        MenuItem::action("History", ShowHistory),
        MenuItem::action("IIS Pools and Sites", OpenIisManager),
        MenuItem::action("Windows Services", OpenServices),
        MenuItem::action("Changes (tracked folder)", ShowChanges),
        MenuItem::action("Hide Panel", HidePanel),
        MenuItem::separator(),
        MenuItem::action("Next Tab", NextTab),
        MenuItem::action("Previous Tab", PrevTab),
    ];
    let theme = [
        MenuItem::action("Theme…", ChooseTheme),
        MenuItem::action("Toggle Light / Dark", ToggleTheme),
    ];
    let system = || {
        vec![
            #[cfg(windows)]
            MenuItem::action("Add to Explorer “Open with” menu", AddToExplorer),
            #[cfg(windows)]
            MenuItem::action("Remove from Explorer menu", RemoveFromExplorer),
            MenuItem::action("Set as Default Editor…", DefaultApps),
        ]
    };
    let mut menus = Vec::new();
    if windows {
        file.extend([MenuItem::separator(), MenuItem::action("Exit", Quit)]);
        view.push(MenuItem::separator());
        view.extend(theme);
    } else {
        let mut app: Vec<MenuItem> = vec![MenuItem::action("About Sightframe", ShowAbout), MenuItem::separator()];
        app.extend(theme);
        app.push(MenuItem::separator());
        app.extend(system());
        app.extend([
            MenuItem::separator(),
            MenuItem::action("Quit Sightframe", Quit),
        ]);
        menus.push(Menu::new("Sightframe").items(app));
    }
    menus.push(Menu::new("File").items(file));
    let help = windows.then(|| Menu::new("Help").items([MenuItem::action("About Sightframe", ShowAbout)]));
    menus.push(Menu::new("Edit").items([
        MenuItem::action("Find", Find),
        MenuItem::action("Find and Replace", FindReplace),
        MenuItem::action("Find Next", FindNext),
        MenuItem::action("Find Previous", FindPrev),
        MenuItem::action("Find in Folder…", FindInFolder),
        MenuItem::separator(),
        MenuItem::action("Copy View as Image", CopyViewAsImage),
        MenuItem::separator(),
        MenuItem::action("Go to Line…", GoToLine),
        MenuItem::action("Quick Fix", QuickFix),
        MenuItem::separator(),
        MenuItem::action("Edit Connection String…", EditConnectionString),
        MenuItem::action("Add Connection String…", AddConnectionString),
        MenuItem::action("Saved Connection Strings…", SavedConnections),
        MenuItem::separator(),
        MenuItem::action("NLog Targets…", EditNlogTargets),
    ]));
    menus.push(Menu::new("Format").items([
        MenuItem::action("Format Document", FormatDocument),
        MenuItem::action("Minify JSON", MinifyDocument),
        MenuItem::action("Expand Object to Lines", ExpandNode),
        MenuItem::action("Collapse Object to One Line", CollapseNode),
        MenuItem::separator(),
        MenuItem::action("Fold All", FoldAll),
        MenuItem::action("Unfold All", UnfoldAll),
        MenuItem::separator(),
        MenuItem::action("Toggle Word Wrap", ToggleWordWrap),
        MenuItem::action("Toggle JSON Tab Snippets", ToggleJsonSnippets),
        MenuItem::action("web.config Commands\u{2026}", ShowWebConfigCommands),
        MenuItem::action("Toggle web.config Commands", ToggleWebConfigCommands),
    ]));
    menus.push(Menu::new("Compare").items([
        MenuItem::action("Compare with File…", CompareWithFile),
        MenuItem::action("Compare with Open Tab…", CompareWithTab),
        MenuItem::action("Compare with Saved Version", CompareWithSaved),
        MenuItem::separator(),
        MenuItem::action("Compare Section With\u{2026}", CompareSectionWith),
        MenuItem::action("Select Block for Compare", SelectBlockForCompare),
        MenuItem::action("Compare with Selected Block", CompareWithSelectedBlock),
        MenuItem::separator(),
        MenuItem::action("Take Snapshot…", TakeSnapshot),
    ]));
    menus.push(Menu::new("View").items(view));
    if windows {
        menus.push(Menu::new("Tools").items(system()));
    }
    menus.extend(help);
    menus
}

#[cfg(test)]
mod tests {
    #[test]
    fn shortcut_hints_read_the_windows_way() {
        assert_eq!(super::windows_keys("Health (⌘⇧M)"), "Health (Ctrl+Shift+M)");
        assert_eq!(super::windows_keys("Toggle replace (⌘⌥F)"), "Toggle replace (Ctrl+Alt+F)");
        assert_eq!(super::windows_keys("Text size (⌘+ / ⌘− / ⌘0)"), "Text size (Ctrl++ / Ctrl+- / Ctrl+0)");
        assert_eq!(super::windows_keys("⌘O"), "Ctrl+O");
    }
}
