//! The miniquad browser platform: a CSPRNG, and the page services a canvas
//! cannot reach.
//!
//! miniquad's `gl.js` runtime carries no wasm-bindgen glue, so a Rust crate
//! that needs a browser API has exactly one route: a miniquad plugin. This
//! crate is that plugin for the platform services a game or wallet uses.
//!
//! # Randomness
//!
//! `getrandom 0.2` errors at compile time on `wasm32-unknown-unknown`
//! unless one of `js`, `custom`, or 0.3's `wasm_js` is on. The `js`
//! feature pulls `wasm-bindgen`, which miniquad's plugin-based bridge
//! doesn't satisfy. The `custom` feature lets us register our own
//! backend — which we route through the same plugin (`js/platform.js`)
//! that calls `crypto.getRandomValues()`.
//!
//! The browser's `crypto.getRandomValues()` is a CSPRNG seeded from
//! OS entropy. Functionally equivalent to the wasm-bindgen path; same
//! security guarantees, different ABI.
//!
//! # The page
//!
//! Alongside the CSPRNG, `platform.js` exposes:
//!
//! - the page's query parameter, hostname and path ([`launch_query`], [`launch_host`],
//!   [`launch_path`]), for a bundle served under several names;
//! - `localStorage` ([`storage_get`], [`storage_set`]), for preference-shaped values;
//! - a reload ([`reload_page`]), for a transport that cannot reconnect in place;
//! - how many times the page has come back to the visitor ([`FocusWatch`]);
//! - the text and image clipboards ([`clipboard_write`], [`clipboard_image_copy`]);
//! - the device's share sheet, with an image attached ([`share_image`]): on a phone it hands a
//!   picture to X or Discord ready to post, which a post link cannot carry;
//! - a fullscreen zone the page answers itself ([`fullscreen_zone`]);
//! - a link zone for a [`Link`], opened from the tap's own handler ([`link_zone`]).
//!
//! The browser grants fullscreen and a new tab only from inside a user gesture, and a frame loop
//! is not one. So each of those is a zone the game names every frame, which the page watches for
//! a tap itself. Rust checks the link's shape and the page checks it again.
//!
//! ## Wiring it into a consumer
//!
//! 1. Add this crate as a dep.
//! 2. In your binary crate's `main.rs` add `extern crate miniquad_platform;`
//!    (or, equivalently, `use miniquad_platform as _;` at the top level).
//!    This forces the custom-getrandom symbol into the wasm exports — the
//!    `register_custom_getrandom!` macro registration only takes effect
//!    if the crate is referenced from a reachable code path.
//! 3. Add the `platform.js` plugin to your HTML shell, BEFORE `gl.js`
//!    runs `load(...)`. The JS file's content is exposed as
//!    [`PLUGIN_JS`] so consumer build scripts can stamp it onto disk:
//!
//!    ```ignore
//!    // build.rs
//!    fs::write("web/platform.js", miniquad_platform::PLUGIN_JS)?;
//!    ```
//!
//! Native builds skip the plugin — every function has a native stand-in that returns
//! nothing — and `getrandom`'s native backends work out of the box.

/// JavaScript source for the miniquad plugin. Consumers materialise
/// this into their HTML shell directory (typically via `build.rs`).
pub const PLUGIN_JS: &str = include_str!("../js/platform.js");

pub mod link;

pub use link::{HttpsUrl, Link, LinkError};

#[cfg(target_arch = "wasm32")]
use sapp_jsutils::JsObject;

// `unsafe extern` and `#[unsafe(no_mangle)]` below are edition-2024 syntax:
// the edition made both explicit rather than implicit. Purely a spelling
// change — same ABI, same behaviour.
// `#[link(wasm_import_module = "env")]` is the sanctioned fix for rustc 1.96+,
// which stopped passing `--allow-undefined` to wasm-ld: without it these
// imports do not link at all. Note the failure is at LINK time only — a plain
// `cargo check` still passes, which is how this class of breakage reaches a
// deploy unnoticed.
#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "env")]
unsafe extern "C" {
    fn platform_random_bytes(len: u32) -> JsObject;
    fn platform_query_param(key: JsObject) -> JsObject;
    fn platform_location_host() -> JsObject;
    fn platform_location_path() -> JsObject;
    fn platform_reload();
    fn platform_storage_get(key: JsObject) -> JsObject;
    fn platform_storage_set(key: JsObject, value: JsObject);
    fn platform_storage_remove(key: JsObject);
    fn platform_fullscreen_zone(x0: f32, y0: f32, x1: f32, y1: f32);
    fn platform_fullscreen_state() -> u32;
    fn platform_clipboard_write(text: JsObject);
    fn platform_clipboard_prepare_image(url: JsObject);
    fn platform_clipboard_copy_image(url: JsObject) -> u32;
    fn platform_clipboard_image_poll(id: u32) -> u32;
    fn platform_share_files_supported() -> u32;
    fn platform_touch_primary() -> u32;
    fn platform_share_image(url: JsObject, name: JsObject, text: JsObject) -> u32;
    fn platform_share_poll(id: u32) -> u32;
    fn platform_focus_returns() -> u32;
    fn platform_link_zone(x0: f32, y0: f32, x1: f32, y1: f32, kind: u32, url: JsObject);
    fn platform_key_link(kind: u32, url: JsObject);
}

/// How many times the page has come back to the visitor: the tab shown again,
/// or the window focused again. Only the change matters, so read it through a
/// [`FocusWatch`]. Natively it never moves.
#[cfg(target_arch = "wasm32")]
pub fn focus_returns() -> u32 {
    unsafe { platform_focus_returns() }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn focus_returns() -> u32 {
    0
}

/// Notices the page coming back to the visitor, once per return.
///
/// The moment to recheck whatever may have changed while the visitor was
/// elsewhere — a wallet switched to another account in its extension is the
/// case this exists for. A tab switch usually fires both the browser's
/// visibility and focus events; that is still one return here, as long as
/// [`FocusWatch::returned`] is read each frame.
#[derive(Debug, Default)]
pub struct FocusWatch {
    seen: u32,
}

impl FocusWatch {
    /// Starts from the page's count now, so a watch made late does not report
    /// returns from before it existed.
    pub fn new() -> Self {
        Self {
            seen: focus_returns(),
        }
    }

    /// `true` once for each frame on which the page has come back since the
    /// last call.
    pub fn returned(&mut self) -> bool {
        self.saw(focus_returns())
    }

    /// The comparison, apart from the browser: the count wraps rather than
    /// overflowing, and any change is a return.
    fn saw(&mut self, now: u32) -> bool {
        let changed = now != self.seen;
        self.seen = now;
        changed
    }
}

/// Put `text` on the system clipboard, from a tap. `true` when the page took
/// it; `false` natively, where there is no page and the caller writes through
/// miniquad's own `clipboard_set` instead.
///
/// On the web miniquad's clipboard only answers the browser's copy event, so a
/// Copy button needs this. The browser allows it within the activation a tap
/// grants — the frame that handles the tap is still inside it — and the plugin
/// falls back to `execCommand('copy')` where the async clipboard is refused.
#[cfg(target_arch = "wasm32")]
pub fn clipboard_write(text: &str) -> bool {
    unsafe { platform_clipboard_write(JsObject::string(text)) };
    true
}

#[cfg(not(target_arch = "wasm32"))]
pub fn clipboard_write(_text: &str) -> bool {
    false
}

/// What became of an image copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageCopy {
    /// The image is on the clipboard.
    Copied,
    /// The page refused: no clipboard API, no activation, or the image would
    /// not fetch or decode.
    Failed,
}

/// Ask the page for `url`'s image now, so a Copy button later writes from a
/// ready PNG rather than waiting on the network. Asking twice for a URL is
/// cheap; the page keeps one fetch per image.
#[cfg(target_arch = "wasm32")]
pub fn clipboard_image_prepare(url: &str) {
    unsafe { platform_clipboard_prepare_image(JsObject::string(url)) };
}

#[cfg(not(target_arch = "wasm32"))]
pub fn clipboard_image_prepare(_url: &str) {}

/// Start copying the image at `url` to the system clipboard, from a tap.
/// Returns the page's request id, or `None` natively, where there is no page
/// to copy through.
///
/// Call this in the frame that handles the tap: like [`clipboard_write`], the
/// browser allows it within the activation a tap grants, and a fetch before the
/// write would spend it. The image itself may still be arriving — the page
/// hands the clipboard a promise — so poll [`clipboard_image_poll`].
#[cfg(target_arch = "wasm32")]
pub fn clipboard_image_copy(url: &str) -> Option<u32> {
    Some(unsafe { platform_clipboard_copy_image(JsObject::string(url)) })
}

#[cfg(not(target_arch = "wasm32"))]
pub fn clipboard_image_copy(_url: &str) -> Option<u32> {
    None
}

/// Whether a copy started with [`clipboard_image_copy`] has finished. `None`
/// while it is pending, and natively always.
#[cfg(target_arch = "wasm32")]
pub fn clipboard_image_poll(id: u32) -> Option<ImageCopy> {
    match unsafe { platform_clipboard_image_poll(id) } {
        0 => None,
        1 => Some(ImageCopy::Copied),
        _ => Some(ImageCopy::Failed),
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn clipboard_image_poll(_id: u32) -> Option<ImageCopy> {
    None
}

/// What became of a share.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageShare {
    /// The device's share sheet took it, and the reader sent it somewhere.
    Shared,
    /// The reader closed the sheet: a choice, not a failure.
    Cancelled,
    /// This browser cannot share this file (desktop Firefox, an older
    /// browser): copy it instead.
    Unsupported,
    /// The image was not in hand to share at once: not a `data:` URL, and not
    /// warmed with [`clipboard_image_prepare`] and finished. Copy it instead.
    NotReady,
    /// The browser refused: no activation left, or the sheet failed.
    Failed,
}

/// Whether this browser can share an image through the device's share sheet:
/// phones, Safari, and Chrome on Windows and ChromeOS can. Cheap; ask it to
/// decide between offering "share" and "copy". Natively, never.
#[cfg(target_arch = "wasm32")]
pub fn share_files_supported() -> bool {
    unsafe { platform_share_files_supported() == 1 }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn share_files_supported() -> bool {
    false
}

/// Whether the page's main pointer is a finger (`pointer: coarse`): a phone or
/// a tablet. Where it is not, a share sheet is a desktop's — Mail, Notes,
/// Messages, and not X or Discord, which take no shares there — so a page
/// posting to those may want to offer the sheet only here. Natively, never.
#[cfg(target_arch = "wasm32")]
pub fn touch_primary() -> bool {
    unsafe { platform_touch_primary() == 1 }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn touch_primary() -> bool {
    false
}

/// Open the device's share sheet with the image at `url` attached, as a file
/// named `name`, and `text` beside it (some apps drop the text when a file
/// comes with it). Returns the page's request id, or `None` natively.
///
/// Call this in the frame that handles the tap: the browser shares only inside
/// a tap's activation, and Safari's runs out across a network wait. So the
/// file is made at once: pass a `data:` URL, which is decoded on the spot, or
/// a URL warmed with [`clipboard_image_prepare`] whose image has arrived.
/// Anything else polls as [`ImageShare::NotReady`].
#[cfg(target_arch = "wasm32")]
pub fn share_image(url: &str, name: &str, text: &str) -> Option<u32> {
    Some(unsafe {
        platform_share_image(
            JsObject::string(url),
            JsObject::string(name),
            JsObject::string(text),
        )
    })
}

#[cfg(not(target_arch = "wasm32"))]
pub fn share_image(_url: &str, _name: &str, _text: &str) -> Option<u32> {
    None
}

/// Whether a share started with [`share_image`] has finished. `None` while
/// the sheet is open, and natively always.
#[cfg(target_arch = "wasm32")]
pub fn share_image_poll(id: u32) -> Option<ImageShare> {
    share_outcome(unsafe { platform_share_poll(id) })
}

#[cfg(not(target_arch = "wasm32"))]
pub fn share_image_poll(_id: u32) -> Option<ImageShare> {
    None
}

/// The page's answer to a share poll: 0 pending, then what became of it.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn share_outcome(code: u32) -> Option<ImageShare> {
    match code {
        0 => None,
        1 => Some(ImageShare::Shared),
        2 => Some(ImageShare::Cancelled),
        3 => Some(ImageShare::Unsupported),
        4 => Some(ImageShare::NotReady),
        _ => Some(ImageShare::Failed),
    }
}

/// Whether the page can go fullscreen, and whether it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fullscreen {
    /// No fullscreen here: an iPhone's Safari (only video gets it; Add to
    /// Home Screen is the way there), an embed that does not allow it, or a
    /// native build. Offer no button.
    Unavailable,
    Windowed,
    Full,
}

/// The page's fullscreen now.
#[cfg(target_arch = "wasm32")]
pub fn fullscreen() -> Fullscreen {
    match unsafe { platform_fullscreen_state() } {
        2 => Fullscreen::Full,
        1 => Fullscreen::Windowed,
        _ => Fullscreen::Unavailable,
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn fullscreen() -> Fullscreen {
    Fullscreen::Unavailable
}

/// Where the game's fullscreen button is, as `[left, top, right, bottom]`
/// fractions of the canvas, or `None` while there is none. Call it every
/// frame the button is drawn: a layout moves it.
///
/// A browser grants fullscreen only from inside a gesture's handler, and the
/// frame loop is not one — macroquad's `set_fullscreen` is refused on the
/// web. So `platform.js` listens for the tap itself, and one that ends inside
/// the zone toggles fullscreen there. The game sees the same tap and should
/// do nothing with it.
#[cfg(target_arch = "wasm32")]
pub fn fullscreen_zone(zone: Option<[f32; 4]>) {
    let [x0, y0, x1, y1] = zone.unwrap_or([0.0; 4]);
    unsafe { platform_fullscreen_zone(x0, y0, x1, y1) }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn fullscreen_zone(_zone: Option<[f32; 4]>) {}

/// Where a link is drawn, as `[left, top, right, bottom]` fractions of the
/// canvas, and the [`Link`] a tap on it opens; `None` while no link is drawn.
/// Call it every frame the link is shown, and with `None` on the frames it is
/// not: a stale zone would open the link from a tap meant for something else.
///
/// A browser opens a page or hands one to an app only from inside a gesture's
/// handler, so, as with [`fullscreen_zone`], `platform.js` listens for the tap
/// itself: a [`Link::Page`] opens in a new tab, a [`Link::CardanoWallet`] is
/// followed in place. The game sees the same tap and should do nothing more
/// with it. Natively there is no browser: nothing happens, and the host shows
/// the address instead.
#[cfg(target_arch = "wasm32")]
pub fn link_zone(zone: Option<([f32; 4], &Link)>) {
    match zone {
        Some(([x0, y0, x1, y1], link)) => unsafe {
            platform_link_zone(
                x0,
                y0,
                x1,
                y1,
                link.kind_code(),
                JsObject::string(&link.href()),
            )
        },
        None => unsafe { platform_link_zone(0.0, 0.0, 0.0, 0.0, 0, JsObject::string("")) },
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn link_zone(_zone: Option<([f32; 4], &Link)>) {}

/// The [`Link`] the Enter key opens, while something on screen is picked; `None`
/// otherwise. Call it every frame, as [`link_zone`]: a stale one would open
/// from an Enter meant for a text field.
///
/// The same rule as a tap: a browser opens a page only from inside a key's own
/// handler, which a frame loop is not, so `platform.js` listens for Enter
/// itself. Only a [`Link::Page`] is taken; Enter never follows a wallet link.
/// Natively nothing happens.
#[cfg(target_arch = "wasm32")]
pub fn key_link(link: Option<&Link>) {
    match link {
        Some(link) => unsafe {
            platform_key_link(link.kind_code(), JsObject::string(&link.href()))
        },
        None => unsafe { platform_key_link(0, JsObject::string("")) },
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn key_link(_link: Option<&Link>) {}

/// Reload the page: the way back for a game whose connection died while the
/// phone was locked or the tab was hidden, when its transport cannot
/// reconnect in place (quad-net's browser WebSocket cannot). Requires
/// `platform.js`, like the rest of this crate.
#[cfg(target_arch = "wasm32")]
pub fn reload_page() {
    unsafe { platform_reload() };
}

/// Native builds have no page to reload: nothing happens.
#[cfg(not(target_arch = "wasm32"))]
pub fn reload_page() {}

/// Read one parameter from the page's query string.
///
/// The miniquad answer to `web_sys::window().location().search()`, which does
/// not exist here: miniquad's `gl.js` carries no wasm-bindgen glue, so the
/// browser is reachable only through the plugin protocol. Requires
/// `platform.js` to be loaded before the wasm — the same requirement the
/// random-bytes route already has.
///
/// `None` when the parameter is absent *or* empty.
#[cfg(target_arch = "wasm32")]
pub fn launch_query(key: &str) -> Option<String> {
    let js = unsafe { platform_query_param(JsObject::string(key)) };
    let mut value = String::new();
    js.to_string(&mut value);
    (!value.is_empty()).then_some(value)
}

/// Native builds have no page and therefore no query string.
#[cfg(not(target_arch = "wasm32"))]
pub fn launch_query(_key: &str) -> Option<String> {
    None
}

/// The page's hostname, without a port: `buy.example.xyz`.
///
/// For a page served under several names that must know which one it was
/// opened as — one bundle answering for several sites. `None` when there is
/// none (a `file:` page).
#[cfg(target_arch = "wasm32")]
pub fn launch_host() -> Option<String> {
    let js = unsafe { platform_location_host() };
    let mut value = String::new();
    js.to_string(&mut value);
    (!value.is_empty()).then_some(value)
}

/// Native builds have no page and therefore no host.
#[cfg(not(target_arch = "wasm32"))]
pub fn launch_host() -> Option<String> {
    None
}

/// The page's path, from its leading `/`: `/aliens`.
///
/// For a page that answers at several paths and must know which one it was
/// opened at.
#[cfg(target_arch = "wasm32")]
pub fn launch_path() -> Option<String> {
    let js = unsafe { platform_location_path() };
    let mut value = String::new();
    js.to_string(&mut value);
    (!value.is_empty()).then_some(value)
}

/// Native builds have no page and therefore no path.
#[cfg(not(target_arch = "wasm32"))]
pub fn launch_path() -> Option<String> {
    None
}

/// Read one value this origin stored on a previous visit.
///
/// The only durable, synchronous store a page has. A plugin call, because
/// miniquad reaches no browser API without one; `localStorage` itself throws
/// in a private window, under disabled site data, or when the quota is full,
/// and this reads all three as "nothing stored".
///
/// For preference-shaped values only — which wallet the reader picked, a
/// locale. Not for secrets: any script on this origin can read it.
#[cfg(target_arch = "wasm32")]
pub fn storage_get(key: &str) -> Option<String> {
    let js = unsafe { platform_storage_get(JsObject::string(key)) };
    let mut value = String::new();
    js.to_string(&mut value);
    (!value.is_empty()).then_some(value)
}

/// Native builds have no origin to remember anything at.
#[cfg(not(target_arch = "wasm32"))]
pub fn storage_get(_key: &str) -> Option<String> {
    None
}

/// Store `value` under `key` for the next visit.
#[cfg(target_arch = "wasm32")]
pub fn storage_set(key: &str, value: &str) {
    unsafe { platform_storage_set(JsObject::string(key), JsObject::string(value)) }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn storage_set(_key: &str, _value: &str) {}

/// Forget `key`. A no-op when nothing is stored, or when storage is unavailable.
#[cfg(target_arch = "wasm32")]
pub fn storage_remove(key: &str) {
    unsafe { platform_storage_remove(JsObject::string(key)) }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn storage_remove(_key: &str) {}

#[cfg(target_arch = "wasm32")]
fn webcrypto_getrandom(buf: &mut [u8]) -> Result<(), getrandom::Error> {
    if buf.is_empty() {
        return Ok(());
    }
    let js = unsafe { platform_random_bytes(buf.len() as u32) };
    let mut bytes: Vec<u8> = Vec::with_capacity(buf.len());
    js.to_byte_buffer(&mut bytes);
    if bytes.len() != buf.len() {
        // Either the plugin isn't registered (no platform.js in the
        // HTML shell) or the wasm/js boundary corrupted the transfer.
        // Either way, fail loudly — silently zero-filling here would
        // be a subtle catastrophe (predictable "random" keys).
        return Err(getrandom::Error::UNSUPPORTED);
    }
    buf.copy_from_slice(&bytes);
    Ok(())
}

#[cfg(target_arch = "wasm32")]
getrandom::register_custom_getrandom!(webcrypto_getrandom);

/// Plugin handshake for `gl.js` — silences the
/// `Plugin platform is present in JS bundle, but is not used in the
/// rust code` warning. JS-side `version: 10`, must match.
///
/// Bumped 1 → 2 with the `localStorage` calls, 2 → 3 with the page's host
/// and path, 3 → 4 with fullscreen, 4 → 5 with the clipboard, 5 → 6 with the
/// focus count, 6 → 7 with link zones, 7 → 8 with the image clipboard, 8 → 9
/// with typed links, and 9 → 10 with the share sheet: a consumer carrying an
/// older `platform.js` then fails the handshake at instantiate rather than
/// calling a function gl.js would stub out.
#[cfg(target_arch = "wasm32")]
#[unsafe(no_mangle)]
extern "C" fn platform_crate_version() -> u32 {
    10
}

#[cfg(test)]
mod tests {
    use super::FocusWatch;

    #[test]
    fn a_return_is_reported_once() {
        let mut watch = FocusWatch::default();
        assert!(!watch.saw(0));
        assert!(watch.saw(2), "a tab switch's two events, one return");
        assert!(!watch.saw(2));
        assert!(watch.saw(3));
    }

    #[test]
    fn a_share_poll_reads_the_pages_codes() {
        use super::{ImageShare, share_outcome};
        assert_eq!(share_outcome(0), None, "pending");
        assert_eq!(share_outcome(1), Some(ImageShare::Shared));
        assert_eq!(share_outcome(2), Some(ImageShare::Cancelled));
        assert_eq!(share_outcome(3), Some(ImageShare::Unsupported));
        assert_eq!(share_outcome(4), Some(ImageShare::NotReady));
        assert_eq!(share_outcome(5), Some(ImageShare::Failed));
        assert_eq!(
            share_outcome(99),
            Some(ImageShare::Failed),
            "unknown is a failure"
        );
    }

    #[test]
    fn natively_there_is_no_share_sheet() {
        assert!(!super::share_files_supported());
        assert_eq!(
            super::share_image("data:image/png;base64,AA==", "x.png", ""),
            None
        );
    }

    #[test]
    fn the_plugin_and_the_crate_agree_on_the_version() {
        assert!(
            super::PLUGIN_JS.contains("version: 10, name: 'platform'"),
            "platform.js and platform_crate_version move together"
        );
        for import in [
            "platform_share_files_supported",
            "platform_touch_primary",
            "platform_key_link",
            "platform_share_image",
            "platform_share_poll",
        ] {
            assert!(
                super::PLUGIN_JS.contains(&format!("importObject.env.{import} = {import}")),
                "{import} is registered"
            );
        }
    }

    #[test]
    fn natively_nothing_returns() {
        let mut watch = FocusWatch::new();
        assert!(!watch.returned());
    }
}
