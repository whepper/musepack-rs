// Copyright (c) 2026, The MusicPack Development Team
// SPDX-License-Identifier: BSD-3-Clause

//! Minimal APEv2 tag reader and writer for `.mpc` files.
//!
//! The Musepack decoder stops at the stream's end blocks and never reads a
//! trailing APEv2 tag, so callers that need tags read them directly from the
//! file footer. The reader stays deliberately narrow — no general-purpose
//! APEv2 framework:
//!
//! * [`read_tags`] — the trailing **text** items;
//! * [`read_cover_art`] — the single **binary** item for embedded front
//!   artwork (`Cover Art (Front)`).
//!
//! Every other binary item is seeked past without buffering. Reading is
//! best-effort for callers: a file without an `APETAGEX` footer yields an
//! empty list (resp. `None`), while a footer that *claims* to be an APEv2
//! tag but is structurally inconsistent (bad size, truncation, non-ASCII
//! key) fails with [`Error::Invalid`] so malformed
//! tags never silently masquerade as untagged.
//!
//! Writing is provided by [`encode_tag`] (an in-memory complete APEv2 v2000
//! tag: header + items + footer), [`write_tag`] (the same buffer written to
//! any [`Write`]), and [`encode_cover_art`] (the NUL-terminated filename +
//! image payload for a `Cover Art (Front)` binary item).

use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom, Write};

use super::super::invalid;
use crate::{Error, Result};

/// The footer (and optional header) length in bytes.
const FOOTER_LEN: u64 = 32;
/// The header/footer frame length as a `usize`.
const FRAME_LEN: usize = FOOTER_LEN as usize;
/// The APEv2 version written by the encoder.
const APEV2_VERSION: u32 = 2000;
/// The `APETAGEX` preamble shared by header and footer.
const MAGIC: &[u8; 8] = b"APETAGEX";
/// Structural bound on a single tag (header + items + footer). Real tags —
/// including cover art — stay well below this; beyond it the tail is not
/// treated as a tag rather than allocating attacker-chosen sizes.
const MAX_TAG_BYTES: u64 = 16 * 1024 * 1024;
/// Item-count bound (APEv2 keys are small; this is three orders of
/// magnitude above any real tag).
const MAX_ITEMS: u32 = 4096;
/// Item flag: the value is binary (cover art, binary data).
const ITEM_FLAG_BINARY: u32 = 0x8000_0000;
/// Header flag: the tag is followed by a 32-byte footer.
const FLAG_HAS_FOOTER: u32 = 0x4000_0000;
/// Header flag: this frame is a header rather than a footer.
const FLAG_IS_HEADER: u32 = 0x2000_0000;
/// Footer flag: the tag is preceded by a 32-byte header.
const FLAG_HAS_HEADER: u32 = 0x8000_0000;
/// The APEv2 front-cover key (case-insensitive; the reference reads only
/// this item for embedded artwork).
const COVER_ART_FRONT: &[u8] = b"cover art (front)";
/// Bound on the file-name prefix of a cover-art item value. APEv2 stores
/// a short NUL-terminated file name before the image bytes; anything
/// longer than this is not a file name, so the item is rejected instead
/// of guessing where the image starts.
const COVER_PREFIX_MAX: usize = 4096;

fn io_err(e: std::io::Error) -> Error {
    Error::Io {
        detail: format!("APEv2 tag read failed: {e}"),
    }
}

fn write_io_err(e: std::io::Error) -> Error {
    Error::Io {
        detail: format!("APEv2 tag write failed: {e}"),
    }
}

fn u32le(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

/// The located item region of a trailing tag.
struct TagLayout {
    items_start: u64,
    items_end: u64,
    item_count: u32,
}

/// An item selected by [`collect`]: its key and buffered value.
struct Item {
    key: Vec<u8>,
    value: Vec<u8>,
}

/// Locates the trailing APEv2 tag of `source`.
///
/// `Ok(None)` when the file ends without an `APETAGEX` footer (the
/// overwhelmingly common case) or ends within one; `Err` when a footer is
/// present but structurally inconsistent (unsupported version,
/// out-of-bounds size).
fn probe<S: Read + Seek>(source: &mut S) -> Result<Option<TagLayout>> {
    let len = source.seek(SeekFrom::End(0)).map_err(io_err)?;
    if len < FOOTER_LEN {
        return Ok(None);
    }

    // The footer is the last 32 bytes.
    source
        .seek(SeekFrom::End(-(FOOTER_LEN as i64)))
        .map_err(io_err)?;
    let mut footer = [0u8; FOOTER_LEN as usize];
    source.read_exact(&mut footer).map_err(io_err)?;
    if &footer[0..8] != MAGIC {
        return Ok(None); // no tag
    }

    let version = u32le(&footer[8..12]);
    let tag_size = u32le(&footer[12..16]) as u64;
    let item_count = u32le(&footer[16..20]);
    let flags = u32le(&footer[20..24]);

    if version != 1000 && version != 2000 {
        return Err(invalid("APEv2 tag has an unsupported version"));
    }
    if tag_size < FOOTER_LEN || tag_size > len || tag_size > MAX_TAG_BYTES {
        return Err(invalid("APEv2 tag size is out of bounds"));
    }
    if item_count > MAX_ITEMS {
        return Err(invalid("APEv2 tag has too many items"));
    }

    let tag_start = len - tag_size;
    let items_start = tag_start
        + if flags & FLAG_HAS_HEADER != 0 {
            FOOTER_LEN
        } else {
            0
        };
    let items_end = len - FOOTER_LEN;
    if items_start > items_end {
        return Err(invalid("APEv2 header/items region is inconsistent"));
    }
    Ok(Some(TagLayout {
        items_start,
        items_end,
        item_count,
    }))
}

/// Walks the tag's items once with the structural bounds enforced for
/// every item. `want(key, flags)` selects which values are buffered;
/// unselected values are seeked past untouched. The returned items keep
/// tag order.
fn collect<S: Read + Seek>(
    source: &mut S,
    layout: &TagLayout,
    want: impl Fn(&[u8], u32) -> bool,
) -> Result<Vec<Item>> {
    source
        .seek(SeekFrom::Start(layout.items_start))
        .map_err(io_err)?;
    let mut pos = layout.items_start;
    let mut out = Vec::new();
    for _ in 0..layout.item_count {
        if pos + 8 > layout.items_end {
            return Err(invalid("APEv2 item header is truncated"));
        }
        let mut head = [0u8; 8];
        source.read_exact(&mut head).map_err(io_err)?;
        pos += 8;
        let value_size = u32le(&head[0..4]) as u64;
        let item_flags = u32le(&head[4..8]);

        // Key: printable ASCII, NUL-terminated, 2..=255 bytes.
        let mut key = Vec::new();
        loop {
            if pos >= layout.items_end || key.len() >= 255 {
                return Err(invalid("APEv2 item key is malformed"));
            }
            let mut byte = [0u8; 1];
            source.read_exact(&mut byte).map_err(io_err)?;
            pos += 1;
            if byte[0] == 0 {
                break;
            }
            if !(0x20..=0x7e).contains(&byte[0]) {
                return Err(invalid("APEv2 item key is not printable ASCII"));
            }
            key.push(byte[0]);
        }
        if key.len() < 2 {
            return Err(invalid("APEv2 item key is too short"));
        }

        let value_end = pos + value_size;
        if value_end > layout.items_end {
            return Err(invalid("APEv2 item value is truncated"));
        }
        if want(&key, item_flags) {
            let mut value = vec![0u8; value_size as usize];
            source.read_exact(&mut value).map_err(io_err)?;
            out.push(Item { key, value });
        } else {
            // Unselected item (e.g. a binary item for the text reader):
            // skip its bytes untouched.
            source
                .seek(SeekFrom::Current(value_size as i64))
                .map_err(io_err)?;
        }
        pos = value_end;
    }
    Ok(out)
}

/// Reads the trailing APEv2 tag of `source` as `(key, value)` text items,
/// in tag order.
///
/// Returns an empty list when the file ends without an `APETAGEX` footer
/// (the overwhelmingly common case) or ends within one. Keys keep their
/// original casing; values must be valid UTF-8 (non-UTF-8 text items are
/// skipped). Binary items are never materialised. A footer that is present
/// but malformed (unsupported version, out-of-bounds size, truncation,
/// non-printable key) is an error.
pub fn read_tags<S: Read + Seek>(source: &mut S) -> Result<Vec<(String, String)>> {
    let Some(layout) = probe(source)? else {
        return Ok(Vec::new());
    };
    let items = collect(source, &layout, |_, flags| flags & ITEM_FLAG_BINARY == 0)?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        // Text items are UTF-8 by spec; anything else is skipped.
        if let Ok(text) = String::from_utf8(item.value) {
            out.push((String::from_utf8_lossy(&item.key).into_owned(), text));
        }
    }
    Ok(out)
}

/// Reads the trailing APEv2 tag's **front-cover** binary item
/// (`Cover Art (Front)` — the reference's embedded-artwork convention)
/// and returns the image bytes with the APEv2 file-name prefix stripped.
///
/// Returns `Ok(None)` when the tag carries no front-cover binary item (or
/// there is no tag at all); a present-but-malformed tag fails exactly
/// like [`read_tags`]. The value layout follows APEv2: a NUL-terminated
/// file name followed by the image bytes; a legacy value without any NUL
/// is taken as the image whole (the reference does the same). The payload
/// is returned verbatim — callers validate image signatures; nothing is
/// decoded or transcoded.
pub fn read_cover_art<S: Read + Seek>(source: &mut S) -> Result<Option<Vec<u8>>> {
    let Some(layout) = probe(source)? else {
        return Ok(None);
    };
    let items = collect(source, &layout, |key, flags| {
        flags & ITEM_FLAG_BINARY != 0 && key.eq_ignore_ascii_case(COVER_ART_FRONT)
    })?;
    let Some(item) = items.into_iter().next() else {
        return Ok(None); // first front-cover item wins; none present
    };
    split_cover_prefix(&item.value).map(Some)
}

/// Splits an APEv2 cover-art value into its image payload: everything
/// after the first NUL (the file name), or the whole value when the
/// prefix is absent.
fn split_cover_prefix(value: &[u8]) -> Result<Vec<u8>> {
    match value.iter().position(|&b| b == 0) {
        None => Ok(value.to_vec()),
        Some(at) if at > COVER_PREFIX_MAX => {
            Err(invalid("APEv2 cover-art file name prefix is too long"))
        }
        Some(at) => Ok(value[at + 1..].to_vec()),
    }
}

/// The value of an APEv2 tag item passed to [`encode_tag`] or
/// [`write_tag`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TagValue<'a> {
    /// A UTF-8 text value. Embedded NUL bytes are rejected because APEv2
    /// uses NUL-separated multiple values and the reader returns the raw
    /// value as one string.
    Text(&'a str),
    /// Arbitrary binary bytes (for example payload from
    /// [`encode_cover_art`]).
    Binary(&'a [u8]),
}

/// A single APEv2 tag item: a printable-ASCII key and its value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TagItem<'a> {
    /// The item key: printable ASCII, 2..=255 bytes. Must be unique
    /// case-insensitively within a tag (APEv2 keys are case-insensitive).
    pub key: &'a str,
    /// The item value and its type (text or binary).
    pub value: TagValue<'a>,
}

/// Encodes a complete APEv2 v2000 tag (32-byte header + items + 32-byte
/// footer) into a byte buffer.
///
/// The header carries `is-header | has-footer` flags and the footer carries
/// `has-header | has-footer`; both record the total tag size (including both
/// frames) and the item count. Text items use item flags `0`; binary items
/// set bit 31 (`0x8000_0000`).
///
/// An empty `items` slice produces a valid empty tag: a 64-byte header +
/// footer pair with zero items and tag size 64, which [`read_tags`] reads
/// back as an empty list and [`read_cover_art`] as `None`.
///
/// # Errors
///
/// Returns [`Error::Invalid`] when an item key is shorter than 2 bytes,
/// longer than 255 bytes, not printable ASCII (`0x20..=0x7e`), or duplicated
/// case-insensitively; when a [`TagValue::Text`] contains a NUL; when the
/// item count exceeds the reader's `4096`-item bound; or when any value or
/// the total tag size exceeds the `u32` / 16 MiB structural bounds.
pub fn encode_tag(items: &[TagItem<'_>]) -> Result<Vec<u8>> {
    if items.len() > MAX_ITEMS as usize {
        return Err(invalid("APEv2 tag has too many items"));
    }

    let mut seen = HashSet::with_capacity(items.len());
    let mut body = Vec::new();
    let mut body_len: u64 = 0;

    for item in items {
        let key = item.key.as_bytes();
        if key.len() < 2 {
            return Err(invalid("APEv2 item key must be at least 2 bytes"));
        }
        if key.len() > 255 {
            return Err(invalid("APEv2 item key must be at most 255 bytes"));
        }
        if !key.iter().all(|&b| (0x20..=0x7e).contains(&b)) {
            return Err(invalid(
                "APEv2 item key must be printable ASCII without NUL",
            ));
        }
        if !seen.insert(item.key.to_ascii_lowercase()) {
            return Err(invalid("APEv2 tag has a duplicate item key"));
        }

        let (value, flags) = match item.value {
            TagValue::Text(text) => {
                if text.as_bytes().contains(&0) {
                    return Err(invalid("APEv2 text value must not contain NUL"));
                }
                (text.as_bytes(), 0u32)
            }
            TagValue::Binary(bytes) => (bytes, ITEM_FLAG_BINARY),
        };

        let value_len = value.len() as u64;
        if value_len > u32::MAX as u64 {
            return Err(invalid("APEv2 item value is too large for APEv2"));
        }
        let item_len = 8u64 + key.len() as u64 + 1 + value_len;
        body_len = body_len
            .checked_add(item_len)
            .ok_or_else(|| invalid("APEv2 tag size overflows"))?;
        let tag_size = ((FRAME_LEN as u64) * 2)
            .checked_add(body_len)
            .ok_or_else(|| invalid("APEv2 tag size overflows"))?;
        if tag_size > u32::MAX as u64 || tag_size > MAX_TAG_BYTES {
            return Err(invalid("APEv2 tag exceeds the 16 MiB size limit"));
        }

        body.reserve(item_len as usize);
        body.extend_from_slice(&(value_len as u32).to_le_bytes());
        body.extend_from_slice(&flags.to_le_bytes());
        body.extend_from_slice(key);
        body.push(0);
        body.extend_from_slice(value);
    }

    let tag_size = (FRAME_LEN as u64 * 2 + body_len) as u32;
    let item_count = items.len() as u32;
    let mut out = Vec::with_capacity(tag_size as usize);
    push_frame(
        &mut out,
        tag_size,
        item_count,
        FLAG_IS_HEADER | FLAG_HAS_FOOTER,
    );
    out.extend_from_slice(&body);
    push_frame(
        &mut out,
        tag_size,
        item_count,
        FLAG_HAS_HEADER | FLAG_HAS_FOOTER,
    );
    Ok(out)
}

/// Writes the complete APEv2 v2000 tag for `items` to `writer`.
///
/// This is [`encode_tag`] followed by a single `write_all`, so it appends
/// the tag at the writer's current position. Callers appending a trailing
/// tag to an `.mpc` file should seek to the end first. All input validation
/// and errors are those of [`encode_tag`]; write failures surface as
/// [`Error::Io`].
pub fn write_tag<W: Write>(writer: &mut W, items: &[TagItem<'_>]) -> Result<()> {
    let tag = encode_tag(items)?;
    writer.write_all(&tag).map_err(write_io_err)
}

/// Builds the binary value payload for the APEv2 `Cover Art (Front)` item:
/// `file_name` bytes, a NUL terminator, then the exact `image` bytes.
///
/// Pass the result to `TagItem { key: "Cover Art (Front)", value:
/// TagValue::Binary(&payload) }`. [`read_cover_art`] strips the prefix and
/// returns the image bytes verbatim.
///
/// # Errors
///
/// Returns [`Error::Invalid`] when `file_name` is empty, contains a NUL, is
/// longer than the reader's `4096`-byte prefix bound, or when the combined
/// payload exceeds the `u32` / 16 MiB structural bounds.
pub fn encode_cover_art(file_name: &str, image: &[u8]) -> Result<Vec<u8>> {
    if file_name.is_empty() {
        return Err(invalid("APEv2 cover-art file name must not be empty"));
    }
    if file_name.as_bytes().contains(&0) {
        return Err(invalid("APEv2 cover-art file name must not contain NUL"));
    }
    if file_name.len() > COVER_PREFIX_MAX {
        return Err(invalid("APEv2 cover-art file name is too long"));
    }
    let payload_len = file_name.len() as u64 + 1 + image.len() as u64;
    if payload_len > u32::MAX as u64 || payload_len > MAX_TAG_BYTES {
        return Err(invalid(
            "APEv2 cover-art payload exceeds the 16 MiB size limit",
        ));
    }
    let mut out = Vec::with_capacity(payload_len as usize);
    out.extend_from_slice(file_name.as_bytes());
    out.push(0);
    out.extend_from_slice(image);
    Ok(out)
}

/// Appends one 32-byte APEv2 header or footer frame to `out`.
fn push_frame(out: &mut Vec<u8>, tag_size: u32, item_count: u32, flags: u32) {
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&APEV2_VERSION.to_le_bytes());
    out.extend_from_slice(&tag_size.to_le_bytes());
    out.extend_from_slice(&item_count.to_le_bytes());
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&[0u8; 8]);
}
