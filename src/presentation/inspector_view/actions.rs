use gpui::{App, KeyBinding, actions};

actions!(
    jsonl_lens,
    [
        SelectNext,
        SelectPrev,
        SelectFirst,
        SelectLast,
        ToggleError,
        ToggleWarn,
        ToggleInfo,
        ToggleDebug,
        ToggleTrace,
        ToggleOther,
        ToggleInvalidOnly,
        ResetFilters,
        ToggleSearch,
        ToggleFollow,
        CopySelectedJson,
        CopyRawLine,
        CopyFilteredLines,
        ExportFiltered,
        ReloadFile,
    ]
);

pub fn register_keybindings(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("down", SelectNext, Some("LogInspector")),
        KeyBinding::new("j", SelectNext, Some("LogInspector")),
        KeyBinding::new("up", SelectPrev, Some("LogInspector")),
        KeyBinding::new("k", SelectPrev, Some("LogInspector")),
        KeyBinding::new("g", SelectFirst, Some("LogInspector")),
        KeyBinding::new("shift-g", SelectLast, Some("LogInspector")),
        KeyBinding::new("1", ToggleError, Some("LogInspector")),
        KeyBinding::new("2", ToggleWarn, Some("LogInspector")),
        KeyBinding::new("3", ToggleInfo, Some("LogInspector")),
        KeyBinding::new("4", ToggleDebug, Some("LogInspector")),
        KeyBinding::new("5", ToggleTrace, Some("LogInspector")),
        KeyBinding::new("6", ToggleOther, Some("LogInspector")),
        KeyBinding::new("7", ToggleInvalidOnly, Some("LogInspector")),
        KeyBinding::new("0", ResetFilters, Some("LogInspector")),
        KeyBinding::new("/", ToggleSearch, Some("LogInspector")),
        KeyBinding::new("f", ToggleFollow, Some("LogInspector")),
        KeyBinding::new("c", CopySelectedJson, Some("LogInspector")),
        KeyBinding::new("shift-c", CopyRawLine, Some("LogInspector")),
        KeyBinding::new("e", ExportFiltered, Some("LogInspector")),
        KeyBinding::new("shift-e", CopyFilteredLines, Some("LogInspector")),
        KeyBinding::new("r", ReloadFile, Some("LogInspector")),
    ]);
}
