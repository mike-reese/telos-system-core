//! The views the catalog declares: pages that draw the system's own records, live or later.
//!
//! Each view is one self-contained HTML document, joined at compile time from its sources in
//! `src/views/`: the shared style and script, and the view's own markup, style, and script.
//! Cytoscape.js is vendored in `src/views/vendor/`, with its licence. A view loads nothing. Its
//! only input is the messages of its parent window: `{"kind": "reset"}`, and `{"kind": "lines",
//! "lines": [...]}`, each string one stdout line of this process, in the order it was written.
//! Its picture is a function of the lines since the last reset, and it sends nothing back.
//! `view <name>` prints one.

/// The document of one view, or None for a name the catalog does not declare.
pub fn document(name: &str) -> Option<&'static str> {
    match name {
        "loop" => Some(LOOP),
        "knowledge" => Some(KNOWLEDGE),
        "browser" => Some(BROWSER),
        "passes" => Some(PASSES),
        _ => None,
    }
}

/// One page: the shared style, then the view's style, its markup, and its scripts, in order.
macro_rules! page {
    ($title:expr, $style:expr, $body:expr, $($script:expr),+ $(,)?) => {
        concat!(
            "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n",
            "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n",
            "<title>", $title, "</title>\n<style>\n", include_str!("views/view.css"), $style,
            "</style>\n</head>\n<body>\n", $body,
            $("<script>\n", $script, "\n</script>\n",)+
            "</body>\n</html>\n"
        )
    };
}

const LOOP: &str = page!(
    "The loop",
    include_str!("views/loop.css"),
    include_str!("views/loop.html"),
    include_str!("views/view.js"),
    include_str!("views/loop.js"),
);

const KNOWLEDGE: &str = page!(
    "The knowledge graph",
    include_str!("views/knowledge.css"),
    include_str!("views/knowledge.html"),
    include_str!("views/vendor/cytoscape.min.js"),
    include_str!("views/view.js"),
    include_str!("views/knowledge.js"),
);

const BROWSER: &str = page!(
    "The browser",
    include_str!("views/browser.css"),
    include_str!("views/browser.html"),
    include_str!("views/view.js"),
    include_str!("views/browser.js"),
);

const PASSES: &str = page!(
    "The passes",
    include_str!("views/passes.css"),
    include_str!("views/passes.html"),
    include_str!("views/view.js"),
    include_str!("views/passes.js"),
);
