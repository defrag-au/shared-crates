//! The two published lists keyed by source id: the manifest (what each source
//! is) and the image list (the exact bytes each source publishes).

use std::collections::BTreeMap;

use crate::{Error, Hash32, Result, sha256};

/// The image list's header.
pub const IMAGES_HEADER: &str = "source_id\tsha256";

/// The image list's header when some source also publishes an animation.
pub const ANIMATED_IMAGES_HEADER: &str = "source_id\tsha256\tanimation_sha256";

/// A manifest: TSV, a header whose first field is `source_id`, then rows keyed
/// by ascending source id, every id `1..=N` present.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    hash: Hash32,
    /// Each source's rows, every one with its `\n`, in file order.
    slots: Vec<String>,
}

impl Manifest {
    /// Reads a manifest's exact bytes, refusing anything the specification
    /// does not allow (so two parties never hash different readings).
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let what = "manifest";
        let lines = lines(what, bytes)?;
        let (header, rows) = lines
            .split_first()
            .ok_or_else(|| format_error(what, 1, "the file is empty"))?;
        if header.split('\t').next() != Some("source_id") {
            return Err(format_error(
                what,
                1,
                "the header's first field is not `source_id`",
            ));
        }
        let mut slots: Vec<String> = Vec::new();
        for (i, row) in rows.iter().enumerate() {
            let line = i + 2;
            let id = source_id(what, line, row.split('\t').next().unwrap_or(""))?;
            let expected_next = slots.len() as u32 + 1;
            if id == expected_next {
                slots.push(String::new());
            } else if id != slots.len() as u32 {
                return Err(format_error(
                    what,
                    line,
                    &format!(
                        "source {id} out of order: expected {} or {expected_next}",
                        slots.len()
                    ),
                ));
            }
            let slot = slots.last_mut().expect("a slot was pushed for this id");
            slot.push_str(row);
            slot.push('\n');
        }
        if slots.is_empty() {
            return Err(format_error(what, 2, "no sources"));
        }
        Ok(Self {
            hash: sha256(bytes),
            slots,
        })
    }

    /// `sha256` of the file's bytes: what goes on chain.
    pub fn hash(&self) -> Hash32 {
        self.hash
    }

    /// N, the number of sources.
    pub fn len(&self) -> u32 {
        self.slots.len() as u32
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Source `id`'s rows, each with its `\n`.
    pub fn slot(&self, id: u32) -> Option<&str> {
        self.slots
            .get(id.checked_sub(1)? as usize)
            .map(String::as_str)
    }

    /// Source `id`'s slot digest: `sha256` of its rows.
    pub fn slot_digest(&self, id: u32) -> Option<Hash32> {
        self.slot(id).map(|rows| sha256(rows.as_bytes()))
    }
}

/// The image list: `source_id\tsha256`, one row per source, ascending. When
/// some sources also publish an animation (a token's `animation_url` beside its
/// still), a third column `animation_sha256` carries its hash, empty for the
/// sources without one. A list with no animation has no third column, so each
/// set of hashes has exactly one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageList {
    hash: Hash32,
    images: Vec<Hash32>,
    animations: BTreeMap<u32, Hash32>,
}

impl ImageList {
    /// Writes the list for images given in source order (source 1 first).
    pub fn render(images: &[Hash32]) -> String {
        Self::render_with_animations(images, &BTreeMap::new())
    }

    /// Writes the list for images in source order and the animations of the
    /// sources that have one. With no animation it is [`ImageList::render`].
    pub fn render_with_animations(images: &[Hash32], animations: &BTreeMap<u32, Hash32>) -> String {
        if animations.is_empty() {
            let mut out = format!("{IMAGES_HEADER}\n");
            for (i, image) in images.iter().enumerate() {
                out.push_str(&format!("{}\t{}\n", i + 1, image.bare()));
            }
            return out;
        }
        let mut out = format!("{ANIMATED_IMAGES_HEADER}\n");
        for (id, image) in (1u32..).zip(images) {
            let animation = animations.get(&id).map(Hash32::bare).unwrap_or_default();
            out.push_str(&format!("{id}\t{}\t{animation}\n", image.bare()));
        }
        out
    }

    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let what = "image list";
        let lines = lines(what, bytes)?;
        let (header, rows) = lines
            .split_first()
            .ok_or_else(|| format_error(what, 1, "the file is empty"))?;
        let animated = match *header {
            IMAGES_HEADER => false,
            ANIMATED_IMAGES_HEADER => true,
            _ => {
                return Err(format_error(
                    what,
                    1,
                    &format!("the header is not `{IMAGES_HEADER}` or `{ANIMATED_IMAGES_HEADER}`"),
                ));
            }
        };
        let digest = |line: usize, text: &str| {
            Hash32::parse_bare(text).map_err(|e| format_error(what, line, &e.to_string()))
        };
        let mut images = Vec::with_capacity(rows.len());
        let mut animations = BTreeMap::new();
        for (i, row) in rows.iter().enumerate() {
            let line = i + 2;
            let fields: Vec<&str> = row.split('\t').collect();
            let expected = if animated { 3 } else { 2 };
            if fields.len() != expected {
                return Err(format_error(what, line, &format!("not {expected} fields")));
            }
            let id = source_id(what, line, fields[0])?;
            if id != i as u32 + 1 {
                return Err(format_error(
                    what,
                    line,
                    &format!("expected source {}", i + 1),
                ));
            }
            images.push(digest(line, fields[1])?);
            if animated && !fields[2].is_empty() {
                animations.insert(id, digest(line, fields[2])?);
            }
        }
        if images.is_empty() {
            return Err(format_error(what, 2, "no sources"));
        }
        if animated && animations.is_empty() {
            return Err(format_error(
                what,
                1,
                "an animation column with no animation: write the two-column list",
            ));
        }
        Ok(Self {
            hash: sha256(bytes),
            images,
            animations,
        })
    }

    pub fn hash(&self) -> Hash32 {
        self.hash
    }

    pub fn len(&self) -> u32 {
        self.images.len() as u32
    }

    pub fn is_empty(&self) -> bool {
        self.images.is_empty()
    }

    /// Source `id`'s image hash.
    pub fn image(&self, id: u32) -> Option<Hash32> {
        self.images.get(id.checked_sub(1)? as usize).copied()
    }

    /// Every image hash by source id, for lookups by hash.
    pub fn by_source(&self) -> BTreeMap<u32, Hash32> {
        (1..).zip(self.images.iter().copied()).collect()
    }

    /// Source `id`'s animation hash, if it publishes one.
    pub fn animation(&self, id: u32) -> Option<Hash32> {
        self.animations.get(&id).copied()
    }

    /// The animation hashes, by source id: only the sources that have one.
    pub fn animations(&self) -> &BTreeMap<u32, Hash32> {
        &self.animations
    }
}

/// The file split into lines: UTF-8, `\n` endings, a final newline, no `\r`.
pub(crate) fn lines<'a>(what: &'static str, bytes: &'a [u8]) -> Result<Vec<&'a str>> {
    let text = std::str::from_utf8(bytes).map_err(|e| Error::Format {
        what,
        line: 0,
        problem: format!("not UTF-8: {e}"),
    })?;
    if text.contains('\r') {
        return Err(format_error(
            what,
            0,
            "carries a \\r: line endings must be \\n",
        ));
    }
    let body = text
        .strip_suffix('\n')
        .ok_or_else(|| format_error(what, 0, "does not end with a newline"))?;
    Ok(body.split('\n').collect())
}

/// A source id: decimal, no sign, no leading zero, at least 1.
pub(crate) fn source_id(what: &'static str, line: usize, text: &str) -> Result<u32> {
    let ok = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) && !text.starts_with('0');
    let id = ok.then(|| text.parse::<u32>().ok()).flatten();
    id.ok_or_else(|| format_error(what, line, &format!("`{text}` is not a source id")))
}

pub(crate) fn format_error(what: &'static str, line: usize, problem: &str) -> Error {
    Error::Format {
        what,
        line,
        problem: problem.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRAITS: &str = "source_id\ttrait\tvalue\n\
                          1\tBackground\tMidnight\n\
                          1\tFace\tUwu\n\
                          2\tBackground\tMeadow\n\
                          3\tBackground\tSewers\n\
                          3\tHeld Item\tGM Cup\n";

    #[test]
    fn a_manifest_groups_rows_by_source() {
        let m = Manifest::parse(TRAITS.as_bytes()).unwrap();
        assert_eq!(m.len(), 3);
        assert_eq!(m.slot(1), Some("1\tBackground\tMidnight\n1\tFace\tUwu\n"));
        assert_eq!(m.slot(2), Some("2\tBackground\tMeadow\n"));
        assert_eq!(m.slot(4), None);
        assert_eq!(m.slot(0), None);
        assert_eq!(m.hash(), sha256(TRAITS.as_bytes()));
        assert_eq!(m.slot_digest(2), Some(sha256(b"2\tBackground\tMeadow\n")));
    }

    #[test]
    fn a_manifest_refuses_what_could_be_read_two_ways() {
        let bad = [
            ("", "empty"),
            ("id\tx\n1\ta\n", "wrong header"),
            ("source_id\tx\n1\ta", "no final newline"),
            ("source_id\tx\r\n1\ta\r\n", "CRLF"),
            ("source_id\tx\n2\ta\n", "starts at 2"),
            ("source_id\tx\n1\ta\n3\tb\n", "skips 2"),
            ("source_id\tx\n1\ta\n2\tb\n1\tc\n", "goes back"),
            ("source_id\tx\n01\ta\n", "leading zero"),
            ("source_id\tx\n", "no sources"),
        ];
        for (text, why) in bad {
            assert!(
                Manifest::parse(text.as_bytes()).is_err(),
                "{why} was accepted"
            );
        }
    }

    #[test]
    fn an_image_list_round_trips() {
        let images = [sha256(b"one"), sha256(b"two")];
        let text = ImageList::render(&images);
        assert_eq!(
            text,
            format!(
                "source_id\tsha256\n1\t{}\n2\t{}\n",
                images[0].bare(),
                images[1].bare()
            )
        );
        let list = ImageList::parse(text.as_bytes()).unwrap();
        assert_eq!((list.len(), list.image(2)), (2, Some(images[1])));
        assert_eq!(list.hash(), sha256(text.as_bytes()));

        let skipped = format!("source_id\tsha256\n2\t{}\n", images[0].bare());
        assert!(ImageList::parse(skipped.as_bytes()).is_err());
        assert_eq!(list.animation(1), None);
        assert!(list.animations().is_empty());
    }

    #[test]
    fn an_animated_image_list_round_trips() {
        let images = [sha256(b"one"), sha256(b"two")];
        let animations = BTreeMap::from([(2, sha256(b"loop"))]);
        let text = ImageList::render_with_animations(&images, &animations);
        assert_eq!(
            text,
            format!(
                "source_id\tsha256\tanimation_sha256\n1\t{}\t\n2\t{}\t{}\n",
                images[0].bare(),
                images[1].bare(),
                animations[&2].bare()
            )
        );
        let list = ImageList::parse(text.as_bytes()).unwrap();
        assert_eq!(list.image(2), Some(images[1]));
        assert_eq!(list.animation(1), None);
        assert_eq!(list.animation(2), Some(sha256(b"loop")));
        assert_eq!(list.hash(), sha256(text.as_bytes()));
        // No animation: exactly the two-column list.
        assert_eq!(
            ImageList::render_with_animations(&images, &BTreeMap::new()),
            ImageList::render(&images)
        );
    }

    #[test]
    fn an_image_list_has_one_reading() {
        let (a, b) = (sha256(b"one").bare(), sha256(b"loop").bare());
        let bad = [
            (
                format!("source_id\tsha256\tanimation_sha256\n1\t{a}\t\n"),
                "an animation column with no animation",
            ),
            (
                format!("source_id\tsha256\n1\t{a}\t{b}\n"),
                "a third field without the header",
            ),
            (
                format!("source_id\tsha256\tanimation_sha256\n1\t{a}\n"),
                "a missing third field",
            ),
            (
                format!("source_id\tsha256\tanimation_sha256\n1\t{a}\tnot-a-hash\n"),
                "a bad animation hash",
            ),
            (format!("source_id\tsha\n1\t{a}\n"), "an unknown header"),
        ];
        for (text, why) in bad {
            assert!(
                ImageList::parse(text.as_bytes()).is_err(),
                "{why} was accepted"
            );
        }
    }
}
