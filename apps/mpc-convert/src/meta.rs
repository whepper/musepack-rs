//! Source metadata extraction and APEv2 tag mapping.
//!
//! Source tags are read through Symphonia (FLAC Vorbis comments, AIFF chunks,
//! ALAC-in-M4A `ilst` atoms) plus a bounded direct reader for WAV `LIST`/`INFO`.
//! They are normalized into a neutral [`TagSet`] and serialized as APEv2 items
//! by [`TagSet::text_items`]. Cover art is selected once and embedded in the
//! trailing APEv2 tag as the binary `Cover Art (Front)` item.

use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use symphonia::core::formats::FormatOptions;
use symphonia::core::formats::probe::Hint;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::{MetadataOptions, RawValue, StandardTag, StandardVisualKey, Visual};

use crate::ConvertError;

/// Maximum embedded cover image size (16 MiB).
pub(crate) const COVER_MAX_BYTES: usize = 16 * 1024 * 1024;

/// One source metadata value as surfaced by Symphonia.
#[derive(Debug, Clone)]
pub(crate) enum TagValue {
    Text(String),
    Opaque,
}

/// Neutral metadata set mapped to APEv2 items.
#[derive(Debug, Clone, Default)]
pub(crate) struct TagSet {
    pub(crate) title: Option<String>,
    pub(crate) artist: Option<String>,
    pub(crate) album: Option<String>,
    pub(crate) track: Option<(u16, u16)>,
    pub(crate) disc: Option<(u16, u16)>,
    pub(crate) albumartist: Option<String>,
    pub(crate) date: Option<String>,
    pub(crate) genre: Option<String>,
    pub(crate) composer: Option<String>,
    pub(crate) comment: Option<String>,
    pub(crate) grouping: Option<String>,
    pub(crate) lyrics: Option<String>,
    pub(crate) copyright: Option<String>,
    pub(crate) compilation: bool,
    pub(crate) bpm: Option<u16>,
    pub(crate) sort_title: Option<String>,
    pub(crate) sort_artist: Option<String>,
    pub(crate) sort_album_artist: Option<String>,
    pub(crate) sort_album: Option<String>,
    pub(crate) sort_composer: Option<String>,
    /// Selected cover art, excluded from `mapped_count`.
    pub(crate) cover: Option<CoverArt>,
    /// Additional text items as `(APEv2 key, value)`, sorted by key.
    pub(crate) extra: Vec<(String, String)>,
    /// Distinct source keys not written in any form (lowercased, sorted).
    not_copied: BTreeMap<String, NotCopied>,
    /// Per-file warnings. Warnings never fail the conversion.
    pub(crate) warnings: Vec<String>,
}

/// Why a source key is not written to the APEv2 tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NotCopied {
    /// Superseded by the converter's own `ENCODER` item.
    EncoderIdentification,
    /// A ReplayGain/iTunNORM/iTunSMPB key replaced by converter analysis.
    Loudness,
    /// Binary value, invalid key, or an empty/non-text value.
    Unrepresentable,
    /// Value larger than the per-item limit.
    TooLarge,
}

impl NotCopied {
    fn reason(self) -> &'static str {
        match self {
            Self::EncoderIdentification => "superseded by the converter's own ENCODER tag",
            Self::Loudness => {
                "source loudness tags are never copied; only the converter's own \
                 loudness analysis is written"
            }
            Self::Unrepresentable => "binary values or a source key that cannot be an APEv2 tag",
            Self::TooLarge => "value larger than 1 MiB",
        }
    }
}

/// Keys that feed a mapped APEv2 item.
const RECOGNIZED_KEYS: &[&str] = &[
    "title",
    "artist",
    "album",
    "tracknumber",
    "tracktotal",
    "totaltracks",
    "discnumber",
    "disctotal",
    "totaldiscs",
    "albumartist",
    "date",
    "year",
    "genre",
    "composer",
    "comment",
    "description",
    "lyrics",
    "grouping",
    "copyright",
    "compilation",
    "tcmp",
    "bpm",
    "titlesort",
    "artistsort",
    "albumartistsort",
    "albumsort",
    "composersort",
];

const ARTWORK_KEYS: &[&str] = &["metadata_block_picture", "coverart", "coverartmime"];

const EXTRA_VALUE_MAX_BYTES: usize = 1024 * 1024;

impl TagSet {
    /// Number of mapped text items written (canonical fields + extra keys).
    pub(crate) fn mapped_count(&self) -> usize {
        let canonical = [
            self.title.is_some(),
            self.artist.is_some(),
            self.album.is_some(),
            self.track.is_some(),
            self.disc.is_some(),
            self.albumartist.is_some(),
            self.date.is_some(),
            self.genre.is_some(),
            self.composer.is_some(),
            self.comment.is_some(),
            self.grouping.is_some(),
            self.lyrics.is_some(),
            self.copyright.is_some(),
            self.compilation,
            self.bpm.is_some(),
            self.sort_title.is_some(),
            self.sort_artist.is_some(),
            self.sort_album_artist.is_some(),
            self.sort_album.is_some(),
            self.sort_composer.is_some(),
        ]
        .into_iter()
        .filter(|present| *present)
        .count();
        canonical + self.extra.len()
    }

    /// Distinct source keys not written, lowercased and sorted.
    pub(crate) fn unmapped(&self) -> Vec<String> {
        self.not_copied.keys().cloned().collect()
    }

    /// Extra APEv2 keys written, sorted.
    pub(crate) fn extra_names(&self) -> Vec<String> {
        self.extra.iter().map(|(key, _)| key.clone()).collect()
    }

    fn lost_keys(&self, loudness_written: bool) -> Vec<(String, NotCopied)> {
        self.not_copied
            .iter()
            .filter(|(_, reason)| match reason {
                NotCopied::EncoderIdentification => false,
                NotCopied::Loudness => !loudness_written,
                NotCopied::Unrepresentable | NotCopied::TooLarge => true,
            })
            .map(|(key, reason)| (key.clone(), *reason))
            .collect()
    }

    /// One `tags not copied` warning per reason for keys genuinely lost.
    pub(crate) fn not_copied_warnings(&self, loudness_written: bool) -> Vec<String> {
        const REASONS: &[NotCopied] = &[
            NotCopied::Unrepresentable,
            NotCopied::TooLarge,
            NotCopied::Loudness,
        ];
        let lost = self.lost_keys(loudness_written);
        REASONS
            .iter()
            .filter_map(|reason| {
                let keys: Vec<&str> = lost
                    .iter()
                    .filter(|(_, lost_reason)| *lost_reason == *reason)
                    .map(|(key, _)| key.as_str())
                    .collect();
                (!keys.is_empty())
                    .then(|| format!("tags not copied: {} ({})", keys.join(", "), reason.reason()))
            })
            .collect()
    }

    /// Text items in deterministic APEv2 order.
    pub(crate) fn text_items(&self) -> Vec<(String, String)> {
        fn push(out: &mut Vec<(String, String)>, key: &str, value: Option<&String>) {
            if let Some(value) = value {
                if !value.trim().is_empty() {
                    out.push((key.to_string(), value.clone()));
                }
            }
        }
        let mut items = Vec::new();
        push(&mut items, "TITLE", self.title.as_ref());
        push(&mut items, "ARTIST", self.artist.as_ref());
        push(&mut items, "ALBUM", self.album.as_ref());
        if let Some((number, total)) = self.track {
            items.push((
                "TRACK".to_string(),
                if total == 0 {
                    number.to_string()
                } else {
                    format!("{number}/{total}")
                },
            ));
        }
        if let Some((number, total)) = self.disc {
            items.push((
                "DISC".to_string(),
                if total == 0 {
                    number.to_string()
                } else {
                    format!("{number}/{total}")
                },
            ));
        }
        push(&mut items, "ALBUMARTIST", self.albumartist.as_ref());
        push(&mut items, "YEAR", self.date.as_ref());
        push(&mut items, "GENRE", self.genre.as_ref());
        push(&mut items, "COMPOSER", self.composer.as_ref());
        push(&mut items, "COMMENT", self.comment.as_ref());
        push(&mut items, "GROUPING", self.grouping.as_ref());
        push(&mut items, "LYRICS", self.lyrics.as_ref());
        push(&mut items, "COPYRIGHT", self.copyright.as_ref());
        if self.compilation {
            items.push(("COMPILATION".to_string(), "1".to_string()));
        }
        if let Some(bpm) = self.bpm {
            items.push(("BPM".to_string(), bpm.to_string()));
        }
        push(&mut items, "TITLESORT", self.sort_title.as_ref());
        push(&mut items, "ARTISTSORT", self.sort_artist.as_ref());
        push(
            &mut items,
            "ALBUMARTISTSORT",
            self.sort_album_artist.as_ref(),
        );
        push(&mut items, "ALBUMSORT", self.sort_album.as_ref());
        push(&mut items, "COMPOSERSORT", self.sort_composer.as_ref());
        items.extend(self.extra.iter().cloned());
        items
    }
}

fn canonical_key(lowered: &str) -> String {
    match lowered {
        // MP4 `ilst` atom names as surfaced by Symphonia's isomp4 reader
        // (raw keys keep the © byte, lowercased by the caller).
        "\u{a9}lyr" => return "lyrics".to_string(),
        "\u{a9}grp" => return "grouping".to_string(),
        "cprt" => return "copyright".to_string(),
        "cpil" => return "compilation".to_string(),
        "tmpo" => return "bpm".to_string(),
        "desc" => return "description".to_string(),
        "sonm" => return "titlesort".to_string(),
        "soar" => return "artistsort".to_string(),
        "soaa" => return "albumartistsort".to_string(),
        "soal" => return "albumsort".to_string(),
        "soco" => return "composersort".to_string(),
        _ => {}
    }
    // `LYRICS-ENG`, `lyrics_de`, `Lyrics (fr)`: a language suffix never
    // changes what the value is.
    if let Some(rest) = lowered.strip_prefix("lyrics") {
        if matches!(rest.as_bytes().first(), Some(b'-' | b'_' | b' ')) {
            return "lyrics".to_string();
        }
    }
    let folded: String = lowered
        .chars()
        .filter(|c| !matches!(c, '-' | '_' | ' '))
        .collect();
    match folded.as_str() {
        "albumartist" => "albumartist".to_string(),
        "titlesort" => "titlesort".to_string(),
        "artistsort" => "artistsort".to_string(),
        "albumartistsort" => "albumartistsort".to_string(),
        "albumsort" => "albumsort".to_string(),
        "composersort" => "composersort".to_string(),
        "unsyncedlyrics" => "lyrics".to_string(),
        // Converter-owned names take one canonical spelling, so the
        // `unmapped` diagnostic does not depend on how the source spelled
        // them and [`owned_output`] can match exactly.
        "replaygaintrackgain" => "replaygain_track_gain".to_string(),
        "replaygaintrackpeak" => "replaygain_track_peak".to_string(),
        "replaygainalbumgain" => "replaygain_album_gain".to_string(),
        "replaygainalbumpeak" => "replaygain_album_peak".to_string(),
        _ => lowered.to_string(),
    }
}

/// The converter-owned output a source key collides with, if any.
///
/// `lowered` is a canonical key ([`canonical_key`]).
fn owned_output(lowered: &str) -> Option<NotCopied> {
    match lowered {
        "encoder" => Some(NotCopied::EncoderIdentification),
        "replaygain_track_gain"
        | "replaygain_track_peak"
        | "replaygain_album_gain"
        | "replaygain_album_peak"
        | "itunnorm"
        | "itunsmpb" => Some(NotCopied::Loudness),
        _ => None,
    }
}

/// Image formats accepted for APEv2 front-cover embedding: JPEG and PNG only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]

pub(crate) enum CoverFormat {
    Jpeg,
    Png,
}

impl CoverFormat {
    /// File extension used for external cover-art extraction.
    pub(crate) fn extension(self) -> &'static str {
        match self {
            Self::Jpeg => "jpg",
            Self::Png => "png",
        }
    }
}

/// Selected cover art: format plus the original image bytes, unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CoverArt {
    pub(crate) format: CoverFormat,
    pub(crate) data: Vec<u8>,
}

impl CoverArt {
    /// Conventional external file name for this image format.
    pub(crate) fn file_name(&self) -> String {
        format!("cover.{}", self.format.extension())
    }
}

/// Detect JPEG/PNG by magic bytes only; never decode the image.
///
/// `media_type` is deliberately ignored: it is source-supplied and is
/// missing or wrong on some paths (`COVERART`, untyped blocks).
fn sniff_cover_format(data: &[u8]) -> Option<CoverFormat> {
    if data.len() >= 2 && data[0] == 0xFF && data[1] == 0xD8 {
        Some(CoverFormat::Jpeg)
    } else if data.len() >= 8 && data[..8] == [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A] {
        Some(CoverFormat::Png)
    } else {
        None
    }
}

/// Parsed pixel count (`width * height`) for a JPEG or PNG cover image.
///
/// The header parser is bounded: it only inspects bytes already present in
/// the in-memory image (which the callers already cap at [`COVER_MAX_BYTES`])
/// and never decodes pixels or allocates. `None` means the format could not
/// be parsed (corrupt/truncated header or zero dimension); callers treat an
/// unknown resolution as lower priority than a known one and fall back to the
/// deterministic source-folder tie-break.
pub(crate) fn cover_pixel_count(format: CoverFormat, data: &[u8]) -> Option<u64> {
    let (width, height) = match format {
        CoverFormat::Jpeg => jpeg_dimensions(data)?,
        CoverFormat::Png => png_dimensions(data)?,
    };
    Some(u64::from(width) * u64::from(height))
}

/// Parse PNG `IHDR` width/height from the first chunk header (bounded O(1)).
fn png_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    if data.len() < 24 || data[..8] != SIGNATURE {
        return None;
    }
    let chunk_len = u32::from_be_bytes(data[8..12].try_into().ok()?);
    if chunk_len < 13 || &data[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes(data[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(data[20..24].try_into().ok()?);
    (width > 0 && height > 0).then_some((width, height))
}

/// Parse JPEG start-of-frame dimensions, walking bounded marker segments
/// until SOF, SOS, EOI, or end of data. Does not decode entropy-coded bytes.
fn jpeg_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return None;
    }
    let mut pos = 2usize;
    while pos < data.len() {
        if data[pos] != 0xFF {
            return None;
        }
        while pos < data.len() && data[pos] == 0xFF {
            pos += 1;
        }
        let marker = *data.get(pos)?;
        pos += 1;
        match marker {
            // Standalone markers without a length field.
            0xD8 | 0x01 | 0xD0..=0xD7 => continue,
            // End of image or start of scan: no SOF precedes the scan.
            0xD9 | 0xDA | 0x00 => return None,
            _ => {}
        }
        let length = usize::from(u16::from_be_bytes([*data.get(pos)?, *data.get(pos + 1)?]));
        if length < 2 {
            return None;
        }
        let end = pos.checked_add(length)?;
        if end > data.len() {
            return None;
        }
        // SOF0..SOF3, SOF5..SOF7, SOF9..SOF11, SOF13..SOF15 carry height and
        // width; DHT (C4), JPG (C8), and DAC (CC) share the range but do not.
        if matches!(
            marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
        ) {
            if length < 7 {
                return None;
            }
            let height = u16::from_be_bytes([data[pos + 3], data[pos + 4]]);
            let width = u16::from_be_bytes([data[pos + 5], data[pos + 6]]);
            return (width > 0 && height > 0).then_some((u32::from(width), u32::from(height)));
        }
        pos = end;
    }
    None
}

/// Selection tier for one picture: front cover first, then other typed
/// pictures (including `Other`), then untyped pictures (`COVERART`,
/// unknown picture types). Lower wins.
fn cover_tier(usage: Option<StandardVisualKey>) -> u8 {
    match usage {
        Some(StandardVisualKey::FrontCover) => 0,
        Some(_) => 1,
        None => 2,
    }
}

/// Select at most one cover image from `visuals` in tier, then emission,
/// order.
///
/// Pure and total like the tag slots: never fails, only records warnings.
/// Each skipped candidate warns individually; absent artwork is silent
/// (cover art is optional). Callers with `--no-tags` skip selection entirely
/// and warn nothing.
fn select_cover(visuals: &[Visual]) -> (Option<CoverArt>, Vec<String>) {
    let mut warnings = Vec::new();
    for tier in [0u8, 1, 2] {
        for visual in visuals {
            if cover_tier(visual.usage) != tier {
                continue;
            }
            let data = &visual.data;
            if data.is_empty() {
                warnings.push("empty cover image: skipped".to_string());
                continue;
            }
            let Some(format) = sniff_cover_format(data) else {
                warnings.push("unsupported cover image format: skipped".to_string());
                continue;
            };
            if data.len() > COVER_MAX_BYTES {
                warnings.push(format!(
                    "cover image too large ({} bytes, limit {}): skipped",
                    data.len(),
                    COVER_MAX_BYTES
                ));
                continue;
            }
            return (
                Some(CoverArt {
                    format,
                    data: data.to_vec(),
                }),
                warnings,
            );
        }
    }
    (None, warnings)
}

/// Lowercased file extension of `path`, for format-specific tag reading.
fn lower_extension(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| extension.to_ascii_lowercase())
}

/// Map a Symphonia tag key to the vocabulary `build_tag_set` expects.
///
/// FLAC Vorbis keys already match. AIFF native chunks are translated by
/// container semantics (NAME→title, ANNO→comment; AUTH→author and
/// `(c)`→copyright stay deferred/unmapped, matching ffprobe). For any
/// other unrecognized raw key (e.g. ID3 frames in an AIFF `ID3 ` chunk),
/// Symphonia's standard-tag mapping supplies the G0 key when it has one.
fn normalized_tag_key(raw_key: &str, std: &Option<StandardTag>) -> String {
    let lowered = raw_key.trim().to_ascii_lowercase();
    match lowered.as_str() {
        "name" => return "title".to_string(),
        "anno" => return "comment".to_string(),
        "auth" => return "author".to_string(),
        "(c)" => return "copyright".to_string(),
        // MP4 `ilst` atom names as surfaced by Symphonia's isomp4
        // metadata reader (raw keys keep the © byte, lowercased here).
        // `trkn`/`disk` are deliberately not translated here: Symphonia
        // emits separate number/total tags whose standard-tag mapping
        // below distinguishes them.
        "\u{a9}nam" => return "title".to_string(),
        "\u{a9}art" => return "artist".to_string(),
        "\u{a9}alb" => return "album".to_string(),
        "aart" => return "albumartist".to_string(),
        "\u{a9}day" => return "date".to_string(),
        "\u{a9}gen" => return "genre".to_string(),
        "\u{a9}wrt" => return "composer".to_string(),
        "\u{a9}cmt" => return "comment".to_string(),
        "\u{a9}too" => return "encoder".to_string(),
        "\u{a9}cpy" => return "copyright".to_string(),
        _ => {}
    }
    if RECOGNIZED_KEYS.contains(&lowered.as_str()) {
        return lowered;
    }
    if let Some(std) = std {
        let mapped = match std {
            StandardTag::TrackTitle(_) => Some("title"),
            StandardTag::Artist(_) => Some("artist"),
            StandardTag::Album(_) => Some("album"),
            StandardTag::AlbumArtist(_) => Some("albumartist"),
            StandardTag::Composer(_) | StandardTag::Writer(_) => Some("composer"),
            StandardTag::Genre(_) => Some("genre"),
            StandardTag::Comment(_) => Some("comment"),
            StandardTag::RecordingDate(_) | StandardTag::ReleaseDate(_) => Some("date"),
            StandardTag::RecordingYear(_) | StandardTag::ReleaseYear(_) => Some("year"),
            StandardTag::TrackNumber(_) => Some("tracknumber"),
            StandardTag::TrackTotal(_) => Some("tracktotal"),
            StandardTag::DiscNumber(_) => Some("discnumber"),
            StandardTag::DiscTotal(_) => Some("disctotal"),
            // Extended native atoms and the freeform fallback.
            StandardTag::Description(_) => Some("description"),
            StandardTag::Lyrics(_) => Some("lyrics"),
            StandardTag::Grouping(_) => Some("grouping"),
            StandardTag::Copyright(_) => Some("copyright"),
            StandardTag::CompilationFlag(_) => Some("compilation"),
            StandardTag::Bpm(_) => Some("bpm"),
            StandardTag::SortTrackTitle(_) => Some("titlesort"),
            StandardTag::SortArtist(_) => Some("artistsort"),
            StandardTag::SortAlbumArtist(_) => Some("albumartistsort"),
            StandardTag::SortAlbum(_) => Some("albumsort"),
            StandardTag::SortComposer(_) => Some("composersort"),
            // The encoder name is converter-owned, whatever the source
            // format calls it.
            StandardTag::EncodedBy(_) | StandardTag::Encoder(_) => Some("encoder"),
            StandardTag::IdentIsrc(_) => Some("isrc"),
            StandardTag::IdentBarcode(_) => Some("barcode"),
            StandardTag::IdentCatalogNumber(_) => Some("catalognumber"),
            StandardTag::Label(_) => Some("label"),
            StandardTag::InitialKey(_) => Some("initialkey"),
            StandardTag::AcoustIdId(_) => Some("acoustid_id"),
            StandardTag::AcoustIdFingerprint(_) => Some("acoustid_fingerprint"),
            StandardTag::ReleaseCountry(_) => Some("releasecountry"),
            StandardTag::MusicBrainzReleaseStatus(_) => Some("releasestatus"),
            StandardTag::MusicBrainzReleaseType(_) => Some("releasetype"),
            StandardTag::MusicBrainzArtistId(_) => Some("musicbrainz_artistid"),
            StandardTag::MusicBrainzAlbumId(_) => Some("musicbrainz_albumid"),
            StandardTag::MusicBrainzAlbumArtistId(_) => Some("musicbrainz_albumartistid"),
            StandardTag::MusicBrainzReleaseGroupId(_) => Some("musicbrainz_releasegroupid"),
            StandardTag::MusicBrainzReleaseTrackId(_) => Some("musicbrainz_releasetrackid"),
            // Picard's `MusicBrainz Track Id` names the recording ID.
            StandardTag::MusicBrainzTrackId(_) | StandardTag::MusicBrainzRecordingId(_) => {
                Some("musicbrainz_trackid")
            }
            StandardTag::MusicBrainzDiscId(_) => Some("musicbrainz_discid"),
            StandardTag::MusicBrainzWorkId(_) => Some("musicbrainz_workid"),
            StandardTag::MusicBrainzTrmId(_) => Some("musicbrainz_trmid"),
            _ => None,
        };
        if let Some(mapped) = mapped {
            return mapped.to_string();
        }
    }
    lowered
}

/// Read RIFF `LIST`/`INFO` pairs from a WAVE file directly.
///
/// Symphonia 0.6.1's WAV reader parses the INFO chunk during probing
/// but constructs the reader with an empty external metadata log, so
/// INFO tags never reach the metadata log. This bounded reader fills
/// that gap: values are read with a per-chunk cap, structural errors
/// degrade to whatever pairs were collected so far (the Symphonia log
/// is the fallback), and known INFO ids are translated to the
/// Vorbis-style keys `build_tag_set` expects. Unknown ids pass through
/// lowercased so they still count as unmapped diagnostics.
fn read_riff_info_pairs(path: &Path) -> Vec<(String, TagValue)> {
    const MAX_VALUE_BYTES: u64 = 1024 * 1024;
    let Ok(mut file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let mut header = [0u8; 12];
    if file.read_exact(&mut header).is_err()
        || &header[0..4] != b"RIFF"
        || &header[8..12] != b"WAVE"
    {
        return Vec::new();
    }
    let mut pairs = Vec::new();
    loop {
        let mut chunk_header = [0u8; 8];
        if file.read_exact(&mut chunk_header).is_err() {
            break;
        }
        let id = &chunk_header[0..4];
        let size = u64::from(u32::from_le_bytes(chunk_header[4..8].try_into().unwrap()));
        if id == b"LIST" {
            if size < 4 {
                break;
            }
            let mut form = [0u8; 4];
            if file.read_exact(&mut form).is_err() {
                break;
            }
            let mut remaining = size - 4;
            if &form == b"INFO" {
                while remaining >= 8 {
                    let mut sub_header = [0u8; 8];
                    if file.read_exact(&mut sub_header).is_err() {
                        return pairs;
                    }
                    let sub_id = String::from_utf8_lossy(&sub_header[0..4]).to_ascii_uppercase();
                    let sub_size =
                        u64::from(u32::from_le_bytes(sub_header[4..8].try_into().unwrap()));
                    let sub_padded = sub_size + (sub_size % 2);
                    if sub_size <= MAX_VALUE_BYTES {
                        let mut buf = vec![0u8; sub_size as usize];
                        if file.read_exact(&mut buf).is_err() {
                            return pairs;
                        }
                        while buf.last() == Some(&0) {
                            buf.pop();
                        }
                        let value = String::from_utf8_lossy(&buf).to_string();
                        let key = match sub_id.as_str() {
                            "INAM" => "title".to_string(),
                            "IART" => "artist".to_string(),
                            "IPRD" => "album".to_string(),
                            "ICMT" => "comment".to_string(),
                            "IGNR" => "genre".to_string(),
                            "ICRD" => "date".to_string(),
                            "IMUS" => "composer".to_string(),
                            "ITRK" | "IPRT" => "tracknumber".to_string(),
                            "ISFT" => "encoder".to_string(),
                            "ICOP" => "copyright".to_string(),
                            _ => sub_id.to_ascii_lowercase(),
                        };
                        pairs.push((key, TagValue::Text(value)));
                        if sub_size % 2 == 1 && file.seek(SeekFrom::Current(1)).is_err() {
                            return pairs;
                        }
                    } else if file.seek(SeekFrom::Current(sub_padded as i64)).is_err() {
                        return pairs;
                    }
                    remaining = remaining.saturating_sub(8 + sub_padded);
                }
            }
            let skip = remaining + (size % 2);
            if file.seek(SeekFrom::Current(skip as i64)).is_err() {
                break;
            }
        } else if file
            .seek(SeekFrom::Current((size + (size % 2)) as i64))
            .is_err()
        {
            break;
        }
    }
    pairs
}

/// Open `path` and probe only its metadata container.
///
/// Any probe failure maps to [`ConvertError::Metadata`]: callers have already
/// decoded the file successfully (or are reading metadata as an optional
/// pre-pass), so an unreadable comment block is a metadata-phase failure.
fn probe_format(
    path: &Path,
) -> Result<Box<dyn symphonia::core::formats::FormatReader>, ConvertError> {
    // Same probing-overflow guard as `AudioSource::open` (this probe can run
    // before any audio open, e.g. cover pre-reads); see `audio::probe_hazard`.
    if crate::audio::probe_hazard(path).is_some() {
        return Err(ConvertError::Metadata("could not read tags"));
    }
    let file =
        std::fs::File::open(path).map_err(|_| ConvertError::Metadata("could not read tags"))?;
    let source = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(extension) = crate::audio::hint_for_path(path) {
        hint.with_extension(extension);
    }
    symphonia::default::get_probe()
        .probe(
            &hint,
            source,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|_| ConvertError::Metadata("could not read tags"))
}

/// Read source tags from `path` through Symphonia and build the core set.
///
/// FLAC Vorbis comments, AIFF native chunks (plus an AIFF `ID3 ` chunk
/// when present), and WAV `LIST`/`INFO` are all normalized into the
/// same pair stream. Only metadata logs are read; no audio is decoded.
/// Cover selection runs on the probed visuals when `select_cover_art`
/// is set; external-only extraction passes `true` so cover diagnostics
/// still surface, then drops the selected image before atom
/// serialization. `--no-tags` passes `false` and skips artwork entirely.
pub(crate) fn read_tags(path: &Path, select_cover_art: bool) -> Result<TagSet, ConvertError> {
    let mut format = probe_format(path)?;

    let mut pairs: Vec<(String, TagValue)> = Vec::new();
    let mut cover: Option<CoverArt> = None;
    let mut cover_warnings: Vec<String> = Vec::new();
    let mut visuals: Vec<Visual> = Vec::new();
    // Merge every metadata revision (AIFF can carry a native-chunk
    // revision followed by an ID3-chunk revision); FLAC has exactly one.
    // `pop()` discards the just-read oldest revision and advances.
    let mut metadata = format.metadata();
    while let Some(revision) = metadata.current() {
        for tag in &revision.media.tags {
            let key = tag.raw.key.clone();
            let key = normalized_tag_key(&key, &tag.std);
            match &tag.raw.value {
                RawValue::String(value) => {
                    pairs.push((key, TagValue::Text(value.to_string())));
                }
                RawValue::StringList(values) => {
                    for value in values.iter() {
                        pairs.push((key.clone(), TagValue::Text(value.to_string())));
                    }
                }
                RawValue::UnsignedInt(value) => {
                    pairs.push((key, TagValue::Text(value.to_string())));
                }
                RawValue::SignedInt(value) => {
                    pairs.push((key, TagValue::Text(value.to_string())));
                }
                _ => pairs.push((key, TagValue::Opaque)),
            }
        }
        visuals.extend(revision.media.visuals.iter().cloned());
        if metadata.pop().is_none() {
            break;
        }
    }
    // WAV LIST/INFO is dropped by Symphonia's reader (see
    // `read_riff_info_pairs`); prefer the directly-read INFO pairs when
    // the file carries them.
    if lower_extension(path).as_deref() == Some("wav") {
        let info_pairs = read_riff_info_pairs(path);
        if !info_pairs.is_empty() {
            pairs = info_pairs;
        }
    }
    if select_cover_art && !visuals.is_empty() {
        let (selected, warnings) = select_cover(&visuals);
        cover = selected;
        cover_warnings = warnings;
    }
    let mut set = build_tag_set(&pairs);
    set.cover = cover;
    // Tag warnings keep their order; cover warnings follow (S1.3 F1). The
    // 24-bit precision notice, if any, is inserted ahead of both by the
    // caller (`convert_inner`).
    set.warnings.extend(cover_warnings);
    Ok(set)
}

/// Read only the selected cover image from `path`.
///
/// Used by external cover-art extraction and its batch conflict pre-scan.
/// Text tags are not materialized. A missing image returns `None` with no
/// warning; invalid or unsupported candidates retain their selection warnings.
pub(crate) fn read_cover(path: &Path) -> Result<(Option<CoverArt>, Vec<String>), ConvertError> {
    let mut format = probe_format(path)?;
    let mut metadata = format.metadata();
    let Some(revision) = metadata.skip_to_latest() else {
        return Ok((None, Vec::new()));
    };
    Ok(select_cover(&revision.media.visuals))
}

/// Distinct non-empty trimmed text values for `keys`, in source order.
fn text_values_any(pairs: &[(String, &TagValue)], keys: &[&str]) -> Vec<String> {
    let mut values = Vec::new();
    for (candidate, value) in pairs {
        if !keys.contains(&candidate.as_str()) {
            continue;
        }
        if let TagValue::Text(text) = value {
            let trimmed = text.trim();
            if !trimmed.is_empty() && !values.iter().any(|value| value == trimmed) {
                values.push(trimmed.to_string());
            }
        }
    }
    values
}

/// [`text_values_any`] for a single `key`.
fn text_values(pairs: &[(String, &TagValue)], key: &str) -> Vec<String> {
    text_values_any(pairs, &[key])
}

/// True when any of `keys` has at least one non-text value.
fn has_opaque_any(pairs: &[(String, &TagValue)], keys: &[&str]) -> bool {
    pairs.iter().any(|(candidate, value)| {
        keys.contains(&candidate.as_str()) && matches!(value, TagValue::Opaque)
    })
}

/// True when `key` has at least one non-text value.
fn has_opaque(pairs: &[(String, &TagValue)], key: &str) -> bool {
    has_opaque_any(pairs, &[key])
}

/// One APEv2 text value from all distinct non-empty values of `keys`.
///
/// Multiple values are joined with `; ` in source order. A missing key is
/// silent; an unsupported opaque value warns, named by the key that carried
/// it.
fn text_slot(
    pairs: &[(String, &TagValue)],
    keys: &[&str],
    warnings: &mut Vec<String>,
) -> Option<String> {
    let values = text_values_any(pairs, keys);
    for key in keys {
        if has_opaque(pairs, key) {
            warnings.push(format!("unsupported {key} value: skipped"));
        }
    }
    if values.is_empty() {
        None
    } else {
        Some(values.join("; "))
    }
}

/// `©lyr` from every lyrics key.
///
/// Lyrics are multi-line text, so distinct values (for example two
/// languages) are separated by a blank line rather than the `; ` used for
/// the other text atoms. Absence is silent.
fn lyrics_slot(pairs: &[(String, &TagValue)], warnings: &mut Vec<String>) -> Option<String> {
    let values = text_values_any(pairs, &["lyrics"]);
    if has_opaque(pairs, "lyrics") {
        warnings.push("unsupported lyrics value: skipped".to_string());
    }
    if values.is_empty() {
        None
    } else {
        Some(values.join("\n\n"))
    }
}

/// `cpil` from `compilation`/`tcmp`: `true` writes the flag, `false` or
/// absence writes nothing.
///
/// `1`, `true` and `yes` (any case) mean true; `0`, `false` and `no` mean
/// false. Like the numeric tuples, the first value wins when several
/// distinct values are present, and an unparseable value skips the atom with
/// a warning, never a failure.
fn compilation_slot(pairs: &[(String, &TagValue)], warnings: &mut Vec<String>) -> bool {
    const KEYS: &[&str] = &["compilation", "tcmp"];
    let values = text_values_any(pairs, KEYS);
    for key in KEYS {
        if has_opaque(pairs, key) {
            warnings.push(format!("unsupported {key} value: skipped"));
        }
    }
    let Some(raw) = values.first() else {
        return false;
    };
    if values.len() > 1 {
        warnings.push(format!(
            "multi-valued compilation: using first value '{raw}' (flags are not joined)"
        ));
    }
    match raw.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" => true,
        "0" | "false" | "no" => false,
        _ => {
            warnings.push(format!("invalid compilation '{raw}': skipped"));
            false
        }
    }
}

/// `tmpo` from `bpm`: nearest 16-bit integer (fractional values round to
/// nearest, half away from zero), first value wins, and an unparseable,
/// negative, non-finite or out-of-range value skips the atom with a warning,
/// never a failure.
fn bpm_slot(pairs: &[(String, &TagValue)], warnings: &mut Vec<String>) -> Option<u16> {
    let values = text_values(pairs, "bpm");
    if has_opaque(pairs, "bpm") {
        warnings.push("unsupported bpm value: skipped".to_string());
    }
    let raw = values.first()?;
    if values.len() > 1 {
        warnings.push(format!(
            "multi-valued bpm: using first value '{raw}' (numeric fields are not joined)"
        ));
    }
    let bpm = raw
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite() && *value >= 0.0)
        .map(f64::round)
        .filter(|rounded| *rounded <= f64::from(u16::MAX));
    match bpm {
        Some(rounded) => Some(rounded as u16),
        None => {
            warnings.push(format!("invalid bpm '{raw}': skipped"));
            None
        }
    }
}

/// `date`-wins-over-`year` shared slot (G0 §2 row 7), with the same
/// multi-value text policy.
///
/// The two source keys are never joined with each other: `date` is used when
/// it has any non-empty value, otherwise `year`. Absence is silent.
fn date_slot(pairs: &[(String, &TagValue)], warnings: &mut Vec<String>) -> Option<String> {
    let dates = text_values(pairs, "date");
    let years = text_values(pairs, "year");
    if has_opaque(pairs, "date") || has_opaque(pairs, "year") {
        warnings.push("unsupported date/year value: skipped".to_string());
    }
    let values = if dates.is_empty() { years } else { dates };
    if values.is_empty() {
        None
    } else {
        Some(values.join("; "))
    }
}

/// `trkn`/`disk` tuple slot: `N` or `N/M`, then fallback totals.
///
/// Numeric fields are not text-joined. Multiple distinct primary values keep
/// the first and warn because the numeric tuple cannot represent the rest.
/// Returns the tuple (or `None` when the atom must be skipped) plus warnings.
/// An unparseable number skips the whole atom, never the file.
#[allow(clippy::type_complexity)]
fn pair_slot(
    pairs: &[(String, &TagValue)],
    key: &str,
    fallback_keys: &[&str],
) -> (Option<(u16, u16)>, Vec<String>) {
    let mut warnings = Vec::new();
    let values = text_values(pairs, key);
    if has_opaque(pairs, key) {
        warnings.push(format!("unsupported {key} value: skipped"));
    }
    let Some(raw) = values.first() else {
        return (None, warnings);
    };
    if values.len() > 1 {
        warnings.push(format!(
            "multi-valued {key}: using first value '{raw}' (numeric fields are not joined)"
        ));
    }
    let raw = raw.as_str();

    let (number_part, slash_total) = match raw.split_once('/') {
        Some((number, total)) => (number.trim(), Some(total.trim())),
        None => (raw, None),
    };
    let number: u16 = match number_part.parse() {
        Ok(number) => number,
        Err(_) => {
            warnings.push(format!("invalid {key} '{raw}': skipped"));
            return (None, warnings);
        }
    };

    let total = if let Some(slash) = slash_total {
        match slash.parse::<u16>() {
            Ok(total) => total,
            Err(_) => {
                warnings.push(format!("invalid {key} '{raw}': skipped"));
                return (None, warnings);
            }
        }
    } else {
        fallback_total(pairs, fallback_keys, &mut warnings)
    };
    (Some((number, total)), warnings)
}

/// First parseable fallback total, else `0` (unknown).
///
/// A present-but-unparseable fallback warns once and falls through to the
/// next key; a wholly absent fallback is silent (totals are commonly absent).
/// Multiple distinct fallback values keep the first parseable one and warn,
/// matching the numeric no-join policy.
fn fallback_total(
    pairs: &[(String, &TagValue)],
    fallback_keys: &[&str],
    warnings: &mut Vec<String>,
) -> u16 {
    let mut warned_unparseable = false;
    for fallback in fallback_keys {
        let values = text_values(pairs, fallback);
        for value in &values {
            if let Ok(total) = value.parse::<u16>() {
                if values.len() > 1 {
                    warnings.push(format!(
                        "multi-valued {fallback}: using first parseable value '{total}' \
                         (numeric fields are not joined)"
                    ));
                }
                return total;
            }
            if !warned_unparseable {
                warnings.push(format!("invalid {fallback} '{value}': ignored"));
                warned_unparseable = true;
            }
        }
    }
    0
}

/// Build the tag set from `(key, value)` pairs in encounter order.
pub(crate) fn build_tag_set(pairs: &[(String, TagValue)]) -> TagSet {
    let lowered: Vec<(String, &TagValue)> = pairs
        .iter()
        .map(|(key, value)| (canonical_key(&key.to_ascii_lowercase()), value))
        .collect();

    let mut set = TagSet::default();
    set.title = text_slot(&lowered, &["title"], &mut set.warnings);
    set.artist = text_slot(&lowered, &["artist"], &mut set.warnings);
    set.album = text_slot(&lowered, &["album"], &mut set.warnings);
    let (track, track_warnings) =
        pair_slot(&lowered, "tracknumber", &["tracktotal", "totaltracks"]);
    set.warnings.extend(track_warnings);
    set.track = track;
    let (disc, disc_warnings) = pair_slot(&lowered, "discnumber", &["disctotal", "totaldiscs"]);
    set.warnings.extend(disc_warnings);
    set.disc = disc;
    set.albumartist = text_slot(&lowered, &["albumartist"], &mut set.warnings);
    set.date = date_slot(&lowered, &mut set.warnings);
    set.genre = text_slot(&lowered, &["genre"], &mut set.warnings);
    set.composer = text_slot(&lowered, &["composer"], &mut set.warnings);
    set.comment = text_slot(&lowered, &["comment", "description"], &mut set.warnings);
    set.grouping = text_slot(&lowered, &["grouping"], &mut set.warnings);
    set.lyrics = lyrics_slot(&lowered, &mut set.warnings);
    set.copyright = text_slot(&lowered, &["copyright"], &mut set.warnings);
    set.compilation = compilation_slot(&lowered, &mut set.warnings);
    set.bpm = bpm_slot(&lowered, &mut set.warnings);
    set.sort_title = text_slot(&lowered, &["titlesort"], &mut set.warnings);
    set.sort_artist = text_slot(&lowered, &["artistsort"], &mut set.warnings);
    set.sort_album_artist = text_slot(&lowered, &["albumartistsort"], &mut set.warnings);
    set.sort_album = text_slot(&lowered, &["albumsort"], &mut set.warnings);
    set.sort_composer = text_slot(&lowered, &["composersort"], &mut set.warnings);

    // Every other source text key maps to an APEv2 key: uppercased source
    // spelling, printable ASCII and 2..=255 bytes. APEv2 has no fixed schema,
    // so arbitrary source keys are preserved instead of being dropped.
    let mut extra: BTreeMap<String, ExtraValues> = BTreeMap::new();
    for (key, value) in &lowered {
        if RECOGNIZED_KEYS.contains(&key.as_str()) || ARTWORK_KEYS.contains(&key.as_str()) {
            continue;
        }
        if let Some(owner) = owned_output(key) {
            set.not_copied.entry(key.clone()).or_insert(owner);
            continue;
        }
        let entry = extra.entry(key.clone()).or_default();
        match value {
            TagValue::Text(text) => {
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if trimmed.len() > EXTRA_VALUE_MAX_BYTES {
                    entry.too_large = true;
                } else if !entry.values.iter().any(|existing| existing == trimmed) {
                    entry.values.push(trimmed.to_string());
                }
            }
            TagValue::Opaque => entry.opaque = true,
        }
    }
    for (key, entry) in extra {
        let ape_key = key.to_ascii_uppercase();
        if entry.values.is_empty() {
            let reason = if entry.too_large {
                NotCopied::TooLarge
            } else {
                NotCopied::Unrepresentable
            };
            set.not_copied.insert(key, reason);
            continue;
        }
        if entry.opaque {
            set.warnings
                .push(format!("unsupported {key} value: skipped"));
        }
        if entry.too_large {
            set.warnings.push(format!(
                "{key} value larger than {EXTRA_VALUE_MAX_BYTES} bytes: skipped"
            ));
        }
        if !is_ape_key_valid(&ape_key) {
            set.not_copied.insert(key, NotCopied::Unrepresentable);
            continue;
        }
        set.extra.push((ape_key, entry.values.join("; ")));
    }
    set.extra.sort_by(|left, right| left.0.cmp(&right.0));
    set
}

#[derive(Debug, Clone, Default)]
struct ExtraValues {
    values: Vec<String>,
    opaque: bool,
    too_large: bool,
}

/// APEv2 key rule: 2..=255 printable ASCII bytes.
fn is_ape_key_valid(key: &str) -> bool {
    (2..=255).contains(&key.len()) && key.bytes().all(|byte| (0x20..=0x7e).contains(&byte))
}
