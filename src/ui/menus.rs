//! The macOS menu bar (also the app menu on other platforms that have one).
//!
//! Without a main menu, macOS can leave the previously active app's menus in
//! the menu bar while traqueur is frontmost. Shortcuts shown in the menus
//! come from the keymap, so they always match the real bindings.

use gpui::{App, KeyBinding, Menu, MenuItem, SystemMenuType, actions};

use super::app::*;

actions!(traqueur_app, [Hide, HideOthers, ShowAll]);

pub fn install(cx: &mut App) {
    cx.on_action(|_: &Hide, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    cx.bind_keys([
        KeyBinding::new("cmd-h", Hide, None),
        KeyBinding::new("alt-cmd-h", HideOthers, None),
        KeyBinding::new("cmd-m", Minimize, None),
        KeyBinding::new("ctrl-cmd-f", ToggleFullscreen, None),
    ]);
    set(cx, false);
}

/// Sets the menus, with "Export Video..." when there is an `ffmpeg` to
/// export with.
pub fn set(cx: &mut App, video: bool) {
    let mut file = vec![
        MenuItem::action("Add Modules...", OpenFiles),
        MenuItem::action("Add Folder...", OpenFolder),
        MenuItem::separator(),
        MenuItem::action("Export Audio...", ExportAudio),
    ];
    if video {
        file.push(MenuItem::action("Export Video...", ExportVideo));
    }
    file.extend([
        MenuItem::action("Reveal Module", RevealFile),
    ]);

    cx.set_menus([
        Menu::new("traqueur").items([
            MenuItem::action("Settings...", ToggleSettings),
            MenuItem::action("Open config.toml", OpenConfig),
            MenuItem::separator(),
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action("Hide traqueur", Hide),
            MenuItem::action("Hide Others", HideOthers),
            MenuItem::action("Show All", ShowAll),
            MenuItem::separator(),
            MenuItem::action("Quit traqueur", Quit),
        ]),
        Menu::new("File").items(file),
        Menu::new("Playlist").items([
            MenuItem::action("Undo Remove", UndoRemove),
            MenuItem::separator(),
            MenuItem::action("Select All", SelectAll),
            MenuItem::action("Play Next", PlayNext),
            MenuItem::action("Move Up", MoveUp),
            MenuItem::action("Move Down", MoveDown),
            MenuItem::separator(),
            // Not the delete key's own action: a menu would take that key
            // from the rest of the window.
            MenuItem::action("Remove Selected", RemoveFromPlaylist),
            MenuItem::action("Remove Others", KeepSelected),
            MenuItem::action("Remove Duplicates", RemoveDuplicates),
            MenuItem::action("Remove Missing Files", RemoveMissing),
            MenuItem::action("Clear Playlist", ClearPlaylist),
            MenuItem::separator(),
            MenuItem::action("Sort by Title", SortByTitle),
            MenuItem::action("Sort by Filename", SortByFilename),
            MenuItem::action("Sort by Format", SortByFormat),
            MenuItem::action("Sort by Length", SortByLength),
            MenuItem::action("Reverse Order", ReverseOrder),
            MenuItem::action("Shuffle Order", ShuffleOrder),
            MenuItem::separator(),
            MenuItem::action("Collapse All", CollapseAll),
            MenuItem::action("Expand All", ExpandAll),
            MenuItem::action("Group by Folder", GroupByFolder),
        ]),
        Menu::new("Playback").items([
            MenuItem::action("Play / Pause", PlayPause),
            MenuItem::action("Stop", Stop),
            MenuItem::separator(),
            MenuItem::action("Next Module", NextTrack),
            MenuItem::action("Previous Module", PrevTrack),
            MenuItem::action("Next Pattern", NextOrder),
            MenuItem::action("Previous Pattern", PrevOrder),
            MenuItem::separator(),
            MenuItem::action("Seek Forward", SeekForward),
            MenuItem::action("Seek Backward", SeekBackward),
            MenuItem::separator(),
            MenuItem::action("Cycle Repeat", CycleRepeat),
            MenuItem::action("Shuffle", ToggleShuffle),
            MenuItem::action("Automix", ToggleAutomix),
            MenuItem::separator(),
            MenuItem::action("Faster", TempoUp),
            MenuItem::action("Slower", TempoDown),
            MenuItem::action("Pitch Up", PitchUp),
            MenuItem::action("Pitch Down", PitchDown),
            MenuItem::action("Reset Tempo and Pitch", ResetTempoPitch),
            MenuItem::separator(),
            MenuItem::action("Unmute All Channels", UnmuteAll),
        ]),
        Menu::new("View").items([
            MenuItem::action("Playlist", ToggleSidebar),
            MenuItem::action("Oscilloscopes", ToggleScopes),
            MenuItem::action("Details", ToggleDetail),
            MenuItem::separator(),
            MenuItem::action("Next Theme", NextTheme),
            MenuItem::action("Previous Theme", PrevTheme),
            MenuItem::action("Bigger Text", FontBigger),
            MenuItem::action("Smaller Text", FontSmaller),
            MenuItem::separator(),
            MenuItem::action("Enter Full Screen", ToggleFullscreen),
        ]),
        Menu::new("Window").items([
            MenuItem::action("Minimize", Minimize),
            MenuItem::action("Zoom", Zoom),
        ]),
        Menu::new("Help").items([MenuItem::action("Keys", ToggleHelp)]),
    ]);
}
