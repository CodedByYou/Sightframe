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
        ShowHealth,
        ShowKeys,
        ShowHistory,
        ShowIis,
        ShowChanges,
        TrackFolder,
        HidePanel,
        TakeSnapshot,
        CompareWithFile,
        CompareWithSaved,
        CompareWithTab,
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
        KeyBinding::new(k("secondary-shift-f"), FindReplace, input),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-h", FindReplace, input),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-h", FindReplace, ws),
        // Ctrl+G is Go to Line off macOS, so Cmd+G find-next is macOS only.
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-g", FindNext, ws),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-g", FindPrev, ws),
        KeyBinding::new("f3", FindNext, ws),
        KeyBinding::new("shift-f3", FindPrev, ws),
        KeyBinding::new("escape", CloseFind, Some("FindBar")),
        KeyBinding::new("escape", CloseGoTo, Some("GoToBar")),
        KeyBinding::new(k("secondary-b"), ToggleSidebar, ws),
        KeyBinding::new("alt-shift-f", FormatDocument, ws),
        KeyBinding::new("alt-shift-f", FormatDocument, input),
        KeyBinding::new("ctrl-g", GoToLine, ws),
        KeyBinding::new("ctrl-g", GoToLine, input),
        KeyBinding::new("alt-z", ToggleWordWrap, ws),
        KeyBinding::new("alt-z", ToggleWordWrap, input),
        KeyBinding::new(k("secondary-shift-m"), ShowHealth, ws),
        KeyBinding::new(k("secondary-shift-o"), ShowKeys, ws),
        KeyBinding::new(k("secondary-shift-y"), ShowHistory, ws),
        KeyBinding::new(k("secondary-shift-i"), ShowIis, ws),
        KeyBinding::new(k("secondary-shift-k"), ShowChanges, ws),
        KeyBinding::new(k("secondary-shift-d"), CompareWithFile, ws),
        KeyBinding::new(k("secondary-q"), Quit, None),
    ]);
}

pub fn menus() -> Vec<Menu> {
    vec![
        Menu::new("NotePad Pro").items([
            MenuItem::action("Toggle Dark Mode", ToggleTheme),
            MenuItem::separator(),
            MenuItem::action("Quit NotePad Pro", Quit),
        ]),
        Menu::new("File").items([
            MenuItem::action("New", NewFile),
            MenuItem::action("Open…", OpenFile),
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
        ]),
        Menu::new("Edit").items([
            MenuItem::action("Find", Find),
            MenuItem::action("Find and Replace", FindReplace),
            MenuItem::action("Find Next", FindNext),
            MenuItem::action("Find Previous", FindPrev),
            MenuItem::separator(),
            MenuItem::action("Go to Line…", GoToLine),
        ]),
        Menu::new("Format").items([
            MenuItem::action("Format Document", FormatDocument),
            MenuItem::action("Minify JSON", MinifyDocument),
            MenuItem::separator(),
            MenuItem::action("Toggle Word Wrap", ToggleWordWrap),
        ]),
        Menu::new("Compare").items([
            MenuItem::action("Compare with File…", CompareWithFile),
            MenuItem::action("Compare with Open Tab…", CompareWithTab),
            MenuItem::action("Compare with Saved Version", CompareWithSaved),
            MenuItem::separator(),
            MenuItem::action("Take Snapshot…", TakeSnapshot),
        ]),
        Menu::new("View").items([
            MenuItem::action("Open Files Sidebar", ToggleSidebar),
            MenuItem::separator(),
            MenuItem::action("Health", ShowHealth),
            MenuItem::action("Keys", ShowKeys),
            MenuItem::action("History", ShowHistory),
            MenuItem::action("IIS Check", ShowIis),
            MenuItem::action("Changes (tracked folder)", ShowChanges),
            MenuItem::action("Hide Panel", HidePanel),
            MenuItem::separator(),
            MenuItem::action("Next Tab", NextTab),
            MenuItem::action("Previous Tab", PrevTab),
        ]),
    ]
}
