//! The front end's files, baked into the binary.
//!
//! Dev notes:
//! - Everything in `crates/qwill/web/` is embedded with `include_bytes!`, so
//!   `qwill devnet --serve` is one file with nothing to install or fetch, and
//!   the page can never load anything from another site (see the CSP in
//!   `http.rs`).
//! - To add a file: put it in `web/`, add one line to `ASSETS`. The path is
//!   what the browser asks for.
//! - `include_bytes!` is read when `qwill` is compiled, so after editing a
//!   file in `web/`, run `cargo build` again to see it.
//! - Fonts carry their own licences next to them (`web/fonts/LICENSE-*`).

const HTML: &str = "text/html; charset=utf-8";
const JS: &str = "text/javascript; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";
const SVG: &str = "image/svg+xml";
const FONT: &str = "font/woff2";

/// `(path, content type, bytes)`.
const ASSETS: &[(&str, &str, &[u8])] = &[
    ("/", HTML, include_bytes!("../../web/index.html")),
    ("/index.html", HTML, include_bytes!("../../web/index.html")),
    ("/style.css", CSS, include_bytes!("../../web/style.css")),
    ("/favicon.svg", SVG, include_bytes!("../../web/favicon.svg")),
    ("/app.js", JS, include_bytes!("../../web/app.js")),
    ("/dom.js", JS, include_bytes!("../../web/dom.js")),
    ("/format.js", JS, include_bytes!("../../web/format.js")),
    ("/live.js", JS, include_bytes!("../../web/live.js")),
    ("/epoch.js", JS, include_bytes!("../../web/epoch.js")),
    ("/stats.js", JS, include_bytes!("../../web/stats.js")),
    ("/explorer.js", JS, include_bytes!("../../web/explorer.js")),
    ("/spaces.js", JS, include_bytes!("../../web/spaces.js")),
    ("/streams.js", JS, include_bytes!("../../web/streams.js")),
    ("/media.js", JS, include_bytes!("../../web/media.js")),
    (
        "/space-templates.js",
        JS,
        include_bytes!("../../web/space-templates.js"),
    ),
    (
        "/space-backend.js",
        JS,
        include_bytes!("../../web/space-backend.js"),
    ),
    ("/endpoint.js", JS, include_bytes!("../../web/endpoint.js")),
    ("/wallet.js", JS, include_bytes!("../../web/wallet.js")),
    (
        "/wallet-panel.js",
        JS,
        include_bytes!("../../web/wallet-panel.js"),
    ),
    // Built from snap/src/qwill.ts by `npm run build:web` in snap/.
    (
        "/vendor/qwill-core.js",
        JS,
        include_bytes!("../../web/vendor/qwill-core.js"),
    ),
    // Mediabunny (MPL-2.0), bundled unmodified by `npm run build:media`;
    // media.js loads it only when someone picks a video or a sound.
    (
        "/vendor/mediabunny.js",
        JS,
        include_bytes!("../../web/vendor/mediabunny.js"),
    ),
    (
        "/spaces-sdk.js",
        JS,
        include_bytes!("../../web/spaces-sdk.js"),
    ),
    (
        "/validators.js",
        JS,
        include_bytes!("../../web/validators.js"),
    ),
    ("/accounts.js", JS, include_bytes!("../../web/accounts.js")),
    ("/snap.js", JS, include_bytes!("../../web/snap.js")),
    (
        "/contracts.js",
        JS,
        include_bytes!("../../web/contracts.js"),
    ),
    ("/keys.js", JS, include_bytes!("../../web/keys.js")),
    (
        "/fonts/hanken-grotesk.woff2",
        FONT,
        include_bytes!("../../web/fonts/hanken-grotesk.woff2"),
    ),
];

pub fn find(path: &str) -> Option<(&'static str, &'static [u8])> {
    ASSETS
        .iter()
        .find(|(known, _, _)| *known == path)
        .map(|(_, kind, bytes)| (*kind, *bytes))
}
