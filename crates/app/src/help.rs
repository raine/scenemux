//! The keyboard shortcuts, in the sections the shortcuts popover shows.

/// Each row is what it does and its keys, drawn as separate keycaps.
pub const SECTIONS: &[(&str, &[(&str, &[&str])])] = &[
    (
        "Player",
        &[
            ("Play / pause", &["Space"]),
            ("Step a frame", &["←", "→"]),
            ("Step a second", &["⇧←", "⇧→"]),
            ("Previous / next segment", &["[", "]"]),
            ("Loop the segment", &["L"]),
            ("Loop a segment", &["double-click"]),
            ("Range in / out", &["I", "O"]),
            ("Loop a range", &["drag ruler"]),
            ("Clear the range", &["Esc"]),
            ("Back to the start", &["Home"]),
            ("Zoom in / out", &["⌘=", "⌘−"]),
            ("Fit the stage", &["⌘0"]),
            ("Peek at 100%", &["hold Z"]),
            ("Reload the scene", &["⌘R"]),
            ("Render…", &["⌘E"]),
        ],
    ),
    (
        "Annotate",
        &[
            ("Annotate", &["A"]),
            ("Note on the time only", &["A", "↵"]),
            ("Send the note", &["↵"]),
            ("Keep the note", &["⌥↵"]),
            ("Copy the note", &["⌘⇧C"]),
            ("Discard", &["Esc"]),
        ],
    ),
    (
        "Chat",
        &[
            ("Send", &["↵"]),
            ("New line", &["⇧↵"]),
            ("Stop the agent", &["Esc"]),
            ("Show / hide the chat", &["⌘\\"]),
            ("These shortcuts", &["?"]),
        ],
    ),
];
