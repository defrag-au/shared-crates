//! A marketplace's own picture of a token, asked for at the size it is drawn.
//!
//! An EVM token has no IIIF identifier a Cardano one would, and its picture comes from the
//! marketplace that indexed it: OpenSea's `image_url`, on its CDN (`i2c.seadn.io`). The stored
//! URL names no size, and the CDN then answers with its own default — so a grid of thumbnails
//! and a detail view would both draw whatever that is. Asked for `?w=` it resizes, and caches
//! by the full URL — so every surface asking for the same [`ImageSize`] shares one cached
//! derivative, which is why the widths are this crate's warm ones and not each caller's.
//!
//! MEASURED (2026-11-30, a Robinhood Chain token): no `Accept` header still gets AVIF, ~18 KB at
//! 400 and ~57 KB at 1686; `&format=png` gets PNG (~300 KB at 400). The browser decodes AVIF;
//! natively macroquad decodes PNG and nothing else, so [`Format`] picks as it does for IIIF.
//!
//! Any other host's URL is used as it is: there is no size to ask it for.

use crate::url::{Format, ImageSize};

/// OpenSea's image CDN, which resizes on `?w=`.
pub const OPENSEA_CDN: &str = "https://i2c.seadn.io/";

/// `image` — a marketplace's stored URL for a token — at `size`, in `format`. OpenSea's CDN is
/// asked for the size's width, and for PNG when `format` names a container; a URL that already
/// carries a query is the caller's own choice and is left alone, as is any other host's.
///
/// [`Format::Jpg`] gets PNG too: MEASURED, the CDN ignores `format=jpg` and answers AVIF, which
/// is exactly what a caller naming a container cannot decode.
pub fn marketplace_image_url(image: &str, size: ImageSize, format: Format) -> String {
    if !image.starts_with(OPENSEA_CDN) || image.contains('?') {
        return image.to_string();
    }
    let px = size.px();
    match format {
        // The CDN negotiates: AVIF to a browser and to a bare client alike.
        Format::Auto => format!("{image}?w={px}"),
        Format::Png | Format::Jpg => format!("{image}?w={px}&format=png"),
    }
}

/// [`marketplace_image_url`] in the format this platform decodes: whatever the CDN picks in the
/// browser, PNG natively.
pub fn marketplace_image_url_here(image: &str, size: ImageSize) -> String {
    let format = if cfg!(target_arch = "wasm32") {
        Format::Auto
    } else {
        Format::Png
    };
    marketplace_image_url(image, size, format)
}

#[cfg(test)]
mod tests {
    use super::*;

    const IMAGE: &str = "https://i2c.seadn.io/robinhood/0x88a85ef2c2fc428c2d22446572edf8622d6e4a96/4a1276460690b811e5de27a9ff65c2/ca4a1276460690b811e5de27a9ff65c2.png";

    #[test]
    fn opensea_s_cdn_is_asked_for_a_warm_width() {
        assert_eq!(
            marketplace_image_url(IMAGE, ImageSize::Thumb, Format::Auto),
            format!("{IMAGE}?w=400")
        );
        assert_eq!(
            marketplace_image_url(IMAGE, ImageSize::Full, Format::Auto),
            format!("{IMAGE}?w=1686")
        );
    }

    #[test]
    fn a_native_reader_asks_for_png() {
        assert_eq!(
            marketplace_image_url(IMAGE, ImageSize::Thumb, Format::Png),
            format!("{IMAGE}?w=400&format=png")
        );
        // The CDN has no JPEG; the decodable container is the one asked for.
        assert_eq!(
            marketplace_image_url(IMAGE, ImageSize::Thumb, Format::Jpg),
            format!("{IMAGE}?w=400&format=png")
        );
    }

    #[test]
    fn a_sized_url_and_other_hosts_are_left_alone() {
        let sized = format!("{IMAGE}?w=64");
        assert_eq!(
            marketplace_image_url(&sized, ImageSize::Thumb, Format::Auto),
            sized
        );
        assert_eq!(
            marketplace_image_url("https://example.com/a.png", ImageSize::Full, Format::Png),
            "https://example.com/a.png"
        );
        // The raw-original host does not resize; asking it would be a lie about the size.
        let raw = "https://raw2.seadn.io/robinhood/0x88a8/a.png";
        assert_eq!(
            marketplace_image_url(raw, ImageSize::Thumb, Format::Auto),
            raw
        );
    }
}
