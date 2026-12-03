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
            ("Set range in / out", &["I", "O"]),
            ("Draw a range on the timeline", &["⇧", "Drag"]),
            ("Loop segment / clear range", &["L"]),
            ("Clear range", &["Esc"]),
            ("Slower / faster", &[",", "."]),
            ("Go to start", &["Home"]),
            ("Render…", &["⌘E"]),
            ("Reload the scene", &["⌘R"]),
        ],
    ),
    (
        "Annotate",
        &[
            ("Annotate mode", &["A"]),
            ("Note on this frame", &["T"]),
            ("Send note to chat", &["↵"]),
            ("Keep note", &["⌥↵"]),
            ("Copy note", &["⌘⇧C"]),
            ("Cancel / discard", &["Esc"]),
        ],
    ),
    (
        "Chat",
        &[
            ("Focus chat", &["⌘L"]),
            ("Stop the agent", &["⌘."]),
            ("New chat", &["⇧⌘N"]),
            ("This reference", &["?"]),
        ],
    ),
    (
        "Scenes",
        &[
            ("Show scene 1–9", &["⌘1", "…", "⌘9"]),
            ("Next / previous scene", &["⌃Tab", "⌃⇧Tab"]),
            ("Archive scene", &["⌘W"]),
            ("New / open scene", &["⌘N", "⌘O"]),
            ("Hide / show sidebar", &["⌃⌘S"]),
        ],
    ),
    (
        "View",
        &[
            ("Zoom in / out", &["⌘+", "⌘−"]),
            ("Fit", &["⌘0"]),
            ("Peek at 100%", &["hold Z"]),
            ("Hide / show chat", &["⌘\\"]),
        ],
    ),
];
