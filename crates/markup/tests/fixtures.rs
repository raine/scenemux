//! Snapshots of the shared fixture documents in `tests/fixtures`, the same
//! documents compared against GitHub's own rendering.

mod common;

use common::outline;
use markup::github;

macro_rules! fixtures {
    ($($name:ident: $file:literal,)*) => {$(
        #[test]
        fn $name() {
            let text = include_str!(concat!("fixtures/", $file));
            insta::assert_snapshot!(outline(&github::parse(text)));
        }
    )*};
}

fixtures! {
    github_headings: "github/headings.md",
    github_lists: "github/lists.md",
    github_tables: "github/tables.md",
    github_alerts: "github/alerts.md",
    github_code_quotes: "github/code-quotes.md",
}
