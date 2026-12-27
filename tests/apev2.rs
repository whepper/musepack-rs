//! Narrow APEv2 trailing-tag reader and writer tests: text tags and front
//! cover art.

use std::io::Cursor;

use musepack_rs::Error;
use musepack_rs::apev2::{self, TagItem, TagValue};

/// An APEv2 tag: optional 32-byte header + items + 32-byte footer.
fn apev2_bytes(items: &[(&str, &[u8], u32)]) -> Vec<u8> {
    fn footer(tag_size: u32, count: u32, flags: u32) -> Vec<u8> {
        let mut f = b"APETAGEX".to_vec();
        f.extend_from_slice(&2000u32.to_le_bytes()); // APEv2.00
        f.extend_from_slice(&tag_size.to_le_bytes());
        f.extend_from_slice(&count.to_le_bytes());
        f.extend_from_slice(&flags.to_le_bytes());
        f.extend_from_slice(&[0u8; 8]);
        f
    }
    let mut body = Vec::new();
    for (key, value, flags) in items {
        body.extend_from_slice(&(value.len() as u32).to_le_bytes());
        body.extend_from_slice(&flags.to_le_bytes());
        body.extend_from_slice(key.as_bytes());
        body.push(0);
        body.extend_from_slice(value);
    }
    let tag_size = (64 + body.len()) as u32;
    let count = items.len() as u32;
    let mut out = footer(tag_size, count, 0x2000_0000 | 0x4000_0000); // is-header|has-footer
    out.extend_from_slice(&body);
    out.extend_from_slice(&footer(tag_size, count, 0x8000_0000 | 0x4000_0000)); // has-header|has-footer
    out
}

const JPEG_IMAGE: &[u8] = b"\xff\xd8\xff\xe0\x00\x10JFIF\x00\x01\xff\xd9";

#[test]
fn apev2_text_tags_round_trip_from_the_file_tail() {
    let mut data = b"not a real stream, but seekable bytes".to_vec();
    data.extend(apev2_bytes(&[
        ("Title", b"Alpha".as_slice(), 0),
        ("Track", b"3".as_slice(), 0),
    ]));
    let mut cur = Cursor::new(data);
    let tags = apev2::read_tags(&mut cur).unwrap();
    assert_eq!(
        tags,
        vec![
            ("Title".to_string(), "Alpha".to_string()),
            ("Track".to_string(), "3".to_string()),
        ]
    );
}

#[test]
fn apev2_absent_binary_non_utf8_and_malformed() {
    // No tag at the tail → empty, not an error.
    let mut plain = Cursor::new(b"plain bytes".to_vec());
    assert!(apev2::read_tags(&mut plain).unwrap().is_empty());

    // Binary items (cover art) and non-UTF-8 text items are skipped;
    // valid text items around them are kept, in tag order.
    let mut data = b"payload".to_vec();
    data.extend(apev2_bytes(&[
        (
            "Cover Art (Front)",
            b"folder.jpg\0\xff\xd8binary".as_slice(),
            0x8000_0000, // binary
        ),
        ("Comment", [0xffu8, 0xfe].as_slice(), 0), // not UTF-8
        ("Title", b"Gamma".as_slice(), 0),
    ]));
    let mut cur = Cursor::new(data);
    assert_eq!(
        apev2::read_tags(&mut cur).unwrap(),
        vec![("Title".to_string(), "Gamma".to_string())]
    );

    // A footer claiming more items than the tag holds → truncated → error.
    let mut item = Vec::new();
    item.extend_from_slice(&1u32.to_le_bytes()); // value size
    item.extend_from_slice(&0u32.to_le_bytes()); // flags (text)
    item.extend_from_slice(b"Title\0");
    item.extend_from_slice(b"x");
    let tag_size = (64 + item.len()) as u32; // header + one item + footer
    let mut f = b"APETAGEX".to_vec();
    f.extend_from_slice(&2000u32.to_le_bytes());
    f.extend_from_slice(&tag_size.to_le_bytes());
    f.extend_from_slice(&5u32.to_le_bytes()); // claims 5 items, holds 1
    f.extend_from_slice(&0x4000_0000u32.to_le_bytes()); // has-footer, no header
    f.extend_from_slice(&[0u8; 8]);
    let mut truncated = b"payload".to_vec();
    truncated.extend_from_slice(&f); // leading copy (no-header layout: items start at tag_start)
    truncated.extend_from_slice(&item);
    truncated.extend_from_slice(&f); // footer
    let mut cur = Cursor::new(truncated);
    assert!(apev2::read_tags(&mut cur).is_err());

    // An unsupported footer version → error.
    let mut bad_version = b"payload".to_vec();
    let mut f = b"APETAGEX".to_vec();
    f.extend_from_slice(&4242u32.to_le_bytes());
    f.extend_from_slice(&32u32.to_le_bytes());
    f.extend_from_slice(&0u32.to_le_bytes());
    f.extend_from_slice(&0u32.to_le_bytes());
    f.extend_from_slice(&[0u8; 8]);
    bad_version.extend_from_slice(&f);
    let mut cur = Cursor::new(bad_version);
    assert!(apev2::read_tags(&mut cur).is_err());
}

#[test]
fn apev2_front_cover_strips_the_prefix_and_preserves_bytes() {
    let mut data = b"fake mpc stream bytes".to_vec();
    data.extend(apev2_bytes(&[
        ("Title", b"Covered".as_slice(), 0),
        (
            "Cover Art (Front)",
            b"folder.jpg\0\xff\xd8\xff\xe0rest".as_slice(),
            0x8000_0000, // binary
        ),
    ]));
    let mut cur = Cursor::new(data);
    let image = apev2::read_cover_art(&mut cur)
        .unwrap()
        .expect("front cover present");
    assert_eq!(
        image, b"\xff\xd8\xff\xe0rest",
        "prefix stripped, bytes exact"
    );

    // PNG artwork, with the reference's case-insensitive key match.
    let mut data = b"fake mpc stream bytes".to_vec();
    data.extend(apev2_bytes(&[(
        "cover art (front)",
        b"cover.png\0\x89PNG\r\n\x1a\ntrailing".as_slice(),
        0x8000_0000,
    )]));
    let mut cur = Cursor::new(data);
    let image = apev2::read_cover_art(&mut cur)
        .unwrap()
        .expect("front cover present");
    assert_eq!(image, b"\x89PNG\r\n\x1a\ntrailing");
}

#[test]
fn apev2_front_cover_selection_and_prefix_variants() {
    // No tag at all → None, not an error.
    let mut plain = Cursor::new(b"plain bytes".to_vec());
    assert!(apev2::read_cover_art(&mut plain).unwrap().is_none());

    // Legacy value without any NUL: the whole value is the image.
    let mut data = b"stream".to_vec();
    data.extend(apev2_bytes(&[(
        "Cover Art (Front)",
        b"\xff\xd8\xff-no-prefix".as_slice(),
        0x8000_0000,
    )]));
    let mut cur = Cursor::new(data);
    assert_eq!(
        apev2::read_cover_art(&mut cur).unwrap(),
        Some(b"\xff\xd8\xff-no-prefix".to_vec())
    );

    // Only a back cover → None (the reference reads the front item).
    let mut data = b"stream".to_vec();
    data.extend(apev2_bytes(&[(
        "Cover Art (Back)",
        b"back.png\0\x89PNG\r\n\x1a\n".as_slice(),
        0x8000_0000,
    )]));
    let mut cur = Cursor::new(data);
    assert!(apev2::read_cover_art(&mut cur).unwrap().is_none());

    // A text item wearing the front-cover key is not artwork.
    let mut data = b"stream".to_vec();
    data.extend(apev2_bytes(&[("Cover Art (Front)", b"\xff\xd8\xff", 0)]));
    let mut cur = Cursor::new(data);
    assert!(apev2::read_cover_art(&mut cur).unwrap().is_none());

    // Several front-cover items: the first in tag order wins.
    let mut data = b"stream".to_vec();
    data.extend(apev2_bytes(&[
        (
            "Cover Art (Front)",
            b"first.jpg\0\xff\xd8\xfffirst".as_slice(),
            0x8000_0000,
        ),
        (
            "Cover Art (Front)",
            b"second.jpg\0\xff\xd8\xffsecond".as_slice(),
            0x8000_0000,
        ),
    ]));
    let mut cur = Cursor::new(data);
    assert_eq!(
        apev2::read_cover_art(&mut cur).unwrap(),
        Some(b"\xff\xd8\xfffirst".to_vec())
    );
}

#[test]
fn apev2_front_cover_fails_closed_on_malformed_tags() {
    // A footer claiming more items than the tag holds → truncated → Err.
    let mut item = Vec::new();
    item.extend_from_slice(&1u32.to_be_bytes()); // value size
    item.extend_from_slice(&0u32.to_be_bytes()); // flags (text)
    item.extend_from_slice(b"Title\0");
    item.extend_from_slice(b"x");
    let tag_size = (64 + item.len()) as u32; // header + one item + footer
    let mut f = b"APETAGEX".to_vec();
    f.extend_from_slice(&2000u32.to_le_bytes());
    f.extend_from_slice(&tag_size.to_le_bytes());
    f.extend_from_slice(&5u32.to_le_bytes()); // claims 5 items, holds 1
    f.extend_from_slice(&0x4000_0000u32.to_le_bytes()); // has-footer, no header
    f.extend_from_slice(&[0u8; 8]);
    let mut truncated = b"payload".to_vec();
    truncated.extend_from_slice(&f);
    truncated.extend_from_slice(&item);
    truncated.extend_from_slice(&f);
    assert!(apev2::read_cover_art(&mut Cursor::new(truncated)).is_err());

    // An unsupported footer version → Err.
    let mut bad_version = b"payload".to_vec();
    let mut f = b"APETAGEX".to_vec();
    f.extend_from_slice(&4242u32.to_le_bytes());
    f.extend_from_slice(&32u32.to_le_bytes());
    f.extend_from_slice(&0u32.to_le_bytes());
    f.extend_from_slice(&0u32.to_le_bytes());
    f.extend_from_slice(&[0u8; 8]);
    bad_version.extend_from_slice(&f);
    assert!(apev2::read_cover_art(&mut Cursor::new(bad_version)).is_err());

    // A "file name" prefix beyond the bound is malformed, not an image:
    // 4097 bytes then the NUL.
    let mut prefix = vec![b'a'; 4097];
    prefix.push(0);
    prefix.extend_from_slice(JPEG_IMAGE);
    let mut data = b"stream".to_vec();
    data.extend(apev2_bytes(&[("Cover Art (Front)", &prefix, 0x8000_0000)]));
    assert!(apev2::read_cover_art(&mut Cursor::new(data)).is_err());
}

#[test]
fn apev2_writer_round_trips_text_and_cover_art() {
    // Include non-UTF-8 bytes and embedded NULs: the cover payload must be
    // preserved verbatim after the filename prefix.
    let image = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\xff\xd8\x00\xff\xd9";
    let cover = apev2::encode_cover_art("folder.png", image).unwrap();
    assert_eq!(
        cover,
        [b"folder.png".as_slice(), &[0u8], image.as_slice()].concat()
    );

    let items = [
        TagItem {
            key: "Title",
            value: TagValue::Text("Alpha"),
        },
        TagItem {
            key: "Artist",
            value: TagValue::Text("Björk"),
        },
        TagItem {
            key: "Cover Art (Front)",
            value: TagValue::Binary(&cover),
        },
    ];

    let mut file = b"fake mpc stream bytes".to_vec();
    apev2::write_tag(&mut file, &items).unwrap();
    let mut cur = Cursor::new(file);

    assert_eq!(
        apev2::read_tags(&mut cur).unwrap(),
        vec![
            ("Title".to_string(), "Alpha".to_string()),
            ("Artist".to_string(), "Björk".to_string()),
        ]
    );
    let decoded_cover = apev2::read_cover_art(&mut cur)
        .unwrap()
        .expect("front cover present");
    assert_eq!(decoded_cover, image, "cover bytes preserved verbatim");
}

#[test]
fn apev2_writer_emits_valid_header_and_footer_layout() {
    let text = "Hello";
    let image = b"\x00\x01\xff";
    let cover = apev2::encode_cover_art("c.jpg", image).unwrap();
    let items = [
        TagItem {
            key: "Title",
            value: TagValue::Text(text),
        },
        TagItem {
            key: "Cover Art (Front)",
            value: TagValue::Binary(&cover),
        },
    ];

    let tag = apev2::encode_tag(&items).unwrap();
    let text_item_len = 8 + "Title".len() + 1 + text.len();
    let cover_item_len = 8 + "Cover Art (Front)".len() + 1 + cover.len();
    assert_eq!(tag.len(), 64 + text_item_len + cover_item_len);

    let u32_at = |bytes: &[u8], at: usize| -> u32 {
        u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
    };

    // Header: is-header | has-footer.
    assert_eq!(&tag[0..8], b"APETAGEX");
    assert_eq!(u32_at(&tag, 8), 2000);
    assert_eq!(u32_at(&tag, 12), tag.len() as u32);
    assert_eq!(u32_at(&tag, 16), items.len() as u32);
    assert_eq!(u32_at(&tag, 20), 0x2000_0000 | 0x4000_0000);
    assert_eq!(&tag[24..32], &[0u8; 8]);

    // Items begin immediately after the header.
    let mut pos = 32;
    assert_eq!(u32_at(&tag, pos), text.len() as u32);
    pos += 4;
    assert_eq!(u32_at(&tag, pos), 0, "text item has no binary flag");
    pos += 4;
    assert_eq!(&tag[pos..pos + 6], b"Title\0");
    pos += 6;
    assert_eq!(&tag[pos..pos + text.len()], text.as_bytes());
    pos += text.len();

    assert_eq!(u32_at(&tag, pos), cover.len() as u32);
    pos += 4;
    assert_eq!(u32_at(&tag, pos), 0x8000_0000, "binary item flag");
    pos += 4;
    let cover_key = b"Cover Art (Front)\0";
    assert_eq!(&tag[pos..pos + cover_key.len()], cover_key);
    pos += cover_key.len();
    assert_eq!(&tag[pos..pos + cover.len()], cover.as_slice());
    pos += cover.len();
    assert_eq!(pos, tag.len() - 32);

    // Footer: has-header | has-footer, mirroring version/size/count.
    let footer = &tag[tag.len() - 32..];
    assert_eq!(&footer[0..8], b"APETAGEX");
    assert_eq!(u32_at(footer, 8), 2000);
    assert_eq!(u32_at(footer, 12), tag.len() as u32);
    assert_eq!(u32_at(footer, 16), items.len() as u32);
    assert_eq!(u32_at(footer, 20), 0x8000_0000 | 0x4000_0000);
    assert_eq!(&footer[24..32], &[0u8; 8]);
}

#[test]
fn apev2_writer_empty_tag_is_a_valid_empty_tag() {
    let tag = apev2::encode_tag(&[]).unwrap();
    assert_eq!(tag.len(), 64);

    let u32_at = |bytes: &[u8], at: usize| -> u32 {
        u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
    };
    for (frame, flags) in [
        (&tag[..32], 0x2000_0000 | 0x4000_0000),
        (&tag[32..], 0x8000_0000 | 0x4000_0000),
    ] {
        assert_eq!(&frame[0..8], b"APETAGEX");
        assert_eq!(u32_at(frame, 8), 2000);
        assert_eq!(u32_at(frame, 12), 64);
        assert_eq!(u32_at(frame, 16), 0);
        assert_eq!(u32_at(frame, 20), flags);
        assert_eq!(&frame[24..32], &[0u8; 8]);
    }

    let mut cur = Cursor::new(tag.clone());
    assert!(apev2::read_tags(&mut cur).unwrap().is_empty());
    assert!(apev2::read_cover_art(&mut cur).unwrap().is_none());

    let mut out = Vec::new();
    apev2::write_tag(&mut out, &[]).unwrap();
    assert_eq!(out, tag);
}

#[test]
fn apev2_writer_rejects_invalid_items() {
    fn assert_invalid(items: &[TagItem<'_>]) {
        match apev2::encode_tag(items) {
            Err(Error::Invalid { detail }) => assert!(!detail.is_empty()),
            other => panic!("expected Error::Invalid, got {other:?}"),
        }
    }

    // Key length: 0 and 1 bytes are too short; 256 bytes is too long.
    let too_short_one = [TagItem {
        key: "A",
        value: TagValue::Text("x"),
    }];
    assert_invalid(&too_short_one);
    let empty_key = [TagItem {
        key: "",
        value: TagValue::Text("x"),
    }];
    assert_invalid(&empty_key);
    let long_key = "k".repeat(256);
    let too_long = [TagItem {
        key: &long_key,
        value: TagValue::Text("x"),
    }];
    assert_invalid(&too_long);

    // Non-printable ASCII, non-ASCII, and embedded NUL keys.
    for key in ["bad\nkey", "caf\u{e9}", "a\0b", "tab\tkey", "\x7fkey"] {
        let items = [TagItem {
            key,
            value: TagValue::Text("x"),
        }];
        assert_invalid(&items);
    }

    // Duplicate keys, including case-insensitive duplicates.
    for items in [
        [
            TagItem {
                key: "Title",
                value: TagValue::Text("a"),
            },
            TagItem {
                key: "Title",
                value: TagValue::Text("b"),
            },
        ],
        [
            TagItem {
                key: "Title",
                value: TagValue::Text("a"),
            },
            TagItem {
                key: "title",
                value: TagValue::Text("b"),
            },
        ],
    ] {
        assert_invalid(&items);
    }

    // Text values must not contain NUL.
    let nul_text = [TagItem {
        key: "Comment",
        value: TagValue::Text("a\0b"),
    }];
    assert_invalid(&nul_text);

    // A value whose tag would exceed the 16 MiB bound.
    let huge_value = vec![0u8; 16 * 1024 * 1024];
    let oversized = [TagItem {
        key: "Big",
        value: TagValue::Binary(&huge_value),
    }];
    assert_invalid(&oversized);

    // Too many items (> 4096), with unique keys.
    let keys: Vec<String> = (0..4097).map(|i| format!("K{i:04}")).collect();
    let too_many: Vec<TagItem<'_>> = keys
        .iter()
        .map(|key| TagItem {
            key: key.as_str(),
            value: TagValue::Text("x"),
        })
        .collect();
    assert_invalid(&too_many);
}

#[test]
fn apev2_cover_art_helper_validates_file_name_and_payload() {
    for file_name in ["", "bad\0name.jpg"] {
        match apev2::encode_cover_art(file_name, JPEG_IMAGE) {
            Err(Error::Invalid { detail }) => assert!(!detail.is_empty()),
            other => panic!("expected Error::Invalid, got {other:?}"),
        }
    }

    let long_name = "a".repeat(4097);
    assert!(matches!(
        apev2::encode_cover_art(&long_name, JPEG_IMAGE),
        Err(Error::Invalid { .. })
    ));

    let huge_image = vec![0u8; 16 * 1024 * 1024];
    assert!(matches!(
        apev2::encode_cover_art("cover.jpg", &huge_image),
        Err(Error::Invalid { .. })
    ));

    // The reader's 4096-byte prefix boundary is accepted end to end.
    let max_name = "b".repeat(4096);
    let payload = apev2::encode_cover_art(&max_name, JPEG_IMAGE).unwrap();
    let item = [TagItem {
        key: "Cover Art (Front)",
        value: TagValue::Binary(&payload),
    }];
    let mut cur = Cursor::new(apev2::encode_tag(&item).unwrap());
    assert_eq!(
        apev2::read_cover_art(&mut cur).unwrap().as_deref(),
        Some(JPEG_IMAGE)
    );
}

#[test]
fn apev2_writer_surfaces_io_failures() {
    struct FailingWriter;
    impl std::io::Write for FailingWriter {
        fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("full"))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let items = [TagItem {
        key: "Title",
        value: TagValue::Text("Alpha"),
    }];
    let err = apev2::write_tag(&mut FailingWriter, &items).unwrap_err();
    assert!(matches!(err, Error::Io { .. }));
}
