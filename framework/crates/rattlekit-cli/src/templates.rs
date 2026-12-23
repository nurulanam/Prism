//! Embedded project templates.

/// Files written by `rattlekit init`, as (relative path, contents).
pub const TEMPLATES: &[(&str, &str)] = &[
    (".gitignore", include_str!("../templates/app/.gitignore")),
    (
        "rattlekit.json",
        include_str!("../templates/app/rattlekit.json"),
    ),
    (
        "capabilities/default.json",
        include_str!("../templates/app/capabilities/default.json"),
    ),
    (
        "ui/index.html",
        include_str!("../templates/app/ui/index.html"),
    ),
    ("ui/main.js", include_str!("../templates/app/ui/main.js")),
    (
        "ui/rattlekit.css",
        include_str!("../../rattlekit/ui/rattlekit.css"),
    ),
    (
        "host/Cargo.toml",
        include_str!("../templates/app/host/Cargo.toml"),
    ),
    (
        "host/build.rs",
        include_str!("../templates/app/host/build.rs"),
    ),
    (
        "host/src/main.rs",
        include_str!("../templates/app/host/src/main.rs"),
    ),
    ("README.md", include_str!("../templates/app/README.md")),
];
