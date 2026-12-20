//! Follow the allocator and tree links in Finder's store to locate each record.
use std::{collections::BTreeMap, fs};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use factory_types::ChildCommand;

use super::{run, success};

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> &'a [u8] {
        let (bytes, rest) = self.0.split_at(len);
        self.0 = rest;
        bytes
    }

    fn word(&mut self) -> usize {
        usize::from(u16::from_be_bytes(self.take(2).try_into().unwrap()))
    }

    fn long(&mut self) -> usize {
        u32::from_be_bytes(self.take(4).try_into().unwrap()) as usize
    }

    fn text(&mut self, units: usize) -> String {
        let words = (0..units).map(|_| self.word() as u16).collect::<Vec<_>>();
        String::from_utf16(&words).unwrap()
    }
}

fn single_leaf(data: &[u8]) -> Reader<'_> {
    let mut header = Reader(data);
    assert_eq!(header.long(), 1);
    assert_eq!(header.take(4), b"Bud1");
    let root = (header.long(), header.long());
    assert_eq!(header.long(), root.0);
    // Offsets exclude the initial word.
    let bytes = &data[4..];
    let mut block = Reader(&bytes[root.0..][..root.1]);
    let count = block.long();
    block.long();
    let mut allocated = Vec::new();
    for _ in 0..count {
        let packed = block.long();
        allocated.push((packed & !31, 1usize << (packed & 31)));
    }
    assert!(allocated.contains(&root));
    block.take(4 * (count.next_multiple_of(256) - count));
    let mut toc = BTreeMap::new();
    for _ in 0..block.long() {
        let length = usize::from(block.take(1)[0]);
        toc.insert(block.take(length), block.long());
    }
    let mut spans = allocated.clone();
    spans.push((0, 32)); // header
    for width in 0..32 {
        for _ in 0..block.long() {
            spans.push((block.long(), 1usize << width));
        }
    }
    spans.sort_unstable();
    let mut next = 0;
    for (start, size) in spans {
        assert_eq!(start, next, "gap or overlap at offset {next}");
        assert_eq!(start % size, 0, "misaligned block at {start}");
        next += size;
    }
    assert_eq!(next, 1 << 31);

    let (dsdb, size) = allocated[toc[b"DSDB".as_slice()]];
    let mut tree = Reader(&bytes[dsdb..][..size]);
    let (offset, size) = allocated[tree.long()];
    assert_eq!(tree.long(), 0, "tree levels");
    assert_eq!(tree.long(), 8, "DSDB record count");
    assert_eq!(tree.long(), 1, "node count");
    let page = tree.long();
    assert_eq!(page, 4096);
    let mut leaf = Reader(&bytes[offset..][..size][..page]);
    assert_eq!(leaf.long(), 0, "leaf child pointer");
    assert_eq!(leaf.long(), 8, "leaf record count");
    leaf
}

fn records(data: &[u8]) -> BTreeMap<(String, String), &[u8]> {
    let mut leaf = single_leaf(data);
    let mut records = BTreeMap::new();
    let mut previous = None;
    for _ in 0..8 {
        let len = leaf.long();
        let name = leaf.text(len);
        let code = std::str::from_utf8(leaf.take(4)).unwrap().to_owned();
        let key = (name.to_lowercase(), code.clone());
        if let Some(last) = previous {
            assert!(
                last < key,
                "unsorted or duplicate Finder records {last:?}, {key:?}"
            );
        } else {
            assert_eq!(name, ".");
        }
        previous = Some(key);
        let kind = leaf.take(4);
        let len = match code.as_str() {
            "icvl" => {
                assert_eq!(kind, b"type");
                4
            }
            "vSrn" => {
                assert_eq!(kind, b"long");
                4
            }
            _ => {
                assert_eq!(kind, b"blob");
                leaf.long()
            }
        };
        records.insert((name, code), leaf.take(len));
    }
    records
}

fn property(plist: &[u8], key: &str, kind: &str) -> String {
    eprintln!("Checking Finder property {key}");
    assert!(plist.starts_with(b"bplist00"));
    let raw = success(
        ChildCommand::new("/usr/bin/plutil")
            .args(["-extract", key, "raw", "-expect", kind, "-n", "--", "-"])
            .stdin_bytes(plist),
    );
    String::from_utf8(raw).unwrap()
}

fn background_alias(alias: &[u8]) {
    let mut fixed = Reader(alias);
    fixed.take(4);
    assert_eq!(fixed.word(), alias.len());
    assert_eq!(fixed.word(), 2, "classic alias version");
    assert_eq!(&alias[10..15], b"\x04Bruk");
    assert_eq!(&alias[42..44], b"H+");
    assert_eq!(Reader(&alias[46..]).long(), 2, "parent CNID");
    assert_eq!(&alias[50..67], b"\x10.background.tiff");
    let mut tags = BTreeMap::new();
    let mut bytes = Reader(&alias[150..]);
    loop {
        let tag = bytes.word();
        let length = bytes.word();
        if tag == 0xffff {
            assert_eq!(length, 0);
            assert!(bytes.0.is_empty());
            break;
        }
        assert!(tags.insert(tag, bytes.take(length)).is_none());
        bytes.take(length % 2);
    }
    assert_eq!(tags[&2], b"Bruk:.background.tiff");
    for (tag, expected) in [(14, ".background.tiff"), (15, "Bruk")] {
        let mut text = Reader(
            tags.get(&tag)
                .unwrap_or_else(|| panic!("missing alias tag {tag}")),
        );
        let units = text.word();
        assert_eq!(text.text(units), expected, "alias tag {tag}");
        assert!(text.0.is_empty(), "extra data in alias tag {tag}");
    }
    assert_eq!(tags[&18], b"/.background.tiff");
    assert_eq!(tags[&19], b"/Volumes/Bruk");
}

#[test]
fn stage_finder_layout() {
    let temp = tempfile::tempdir().unwrap();
    let tool = super::tool(temp.path());
    let stage = temp.path().join("fresh stage");
    let cmd = |dir: &std::path::Path| {
        tool.clone()
            .arg("stage")
            .arg(dir)
            .arg("Bruk")
            .arg(super::repo().join("assets/icon.png"))
    };
    fs::create_dir(&stage).unwrap();
    let store = stage.join(".DS_Store");
    let bad = run(cmd(&stage).args(["--background", ".background/picture.tiff"]));
    assert_eq!(
        bad.status.code(),
        Some(1),
        "alternate background outside the volume root"
    );
    assert!(
        bad.stderr_text().contains("usage: dmg stage"),
        "{}",
        bad.stderr_text()
    );
    assert!(!store.exists());
    success(cmd(&stage));
    check_stage(&stage);
    let fallback = temp.path().join("empty disk icon override");
    fs::create_dir(&fallback).unwrap();
    success(cmd(&fallback).env("DMG_BASE_DISK_ICNS", ""));
    check_stage(&fallback);
}

fn check_stage(stage: &std::path::Path) {
    eprintln!("Checking {}", stage.display());
    let tiff = fs::read(stage.join(".background.tiff")).unwrap();
    assert!(tiff.starts_with(b"II*\0") || tiff.starts_with(b"MM\0*"));
    let icns = fs::read(stage.join(".VolumeIcon.icns")).unwrap();
    assert_eq!(&icns[..4], b"icns");
    assert_eq!(Reader(&icns[4..]).long(), icns.len());

    let data = fs::read(stage.join(".DS_Store")).unwrap();
    let entries = records(&data);
    let get = |name: &str, code: &str| {
        *entries
            .get(&(name.to_owned(), code.to_owned()))
            .unwrap_or_else(|| panic!("missing {code} record for {name}"))
    };
    for (name, x, y) in [
        ("Applications", 240, 128),
        ("Bruk.app", 240, 410),
        (".background.tiff", 160, 760),
        (".VolumeIcon.icns", 320, 760),
    ] {
        let mut location = Reader(get(name, "Iloc"));
        assert_eq!(location.0.len(), 16, "{name}");
        assert_eq!((location.long(), location.long()), (x, y), "{name}");
        assert_eq!(location.take(8), b"\xff\xff\xff\xff\xff\xff\0\0", "{name}");
    }
    let window = get(".", "bwsp");
    assert_eq!(
        property(window, "WindowBounds", "string"),
        "{{480, 200}, {480, 632}}"
    );
    for key in [
        "ShowToolbar",
        "ShowSidebar",
        "ShowPathbar",
        "ShowStatusBar",
        "ShowTabView",
    ] {
        assert_eq!(property(window, key, "bool"), "false", "{key}");
    }
    assert_eq!(get(".", "icvl"), b"icnv");
    assert_eq!(Reader(get(".", "vSrn")).long(), 1);
    let view = get(".", "icvp");
    assert_eq!(property(view, "backgroundType", "integer"), "2");
    assert_eq!(property(view, "arrangeBy", "string"), "none");
    assert_eq!(property(view, "labelOnBottom", "bool"), "true");
    for (key, points) in [("iconSize", 128.0), ("textSize", 13.0)] {
        assert_eq!(
            property(view, key, "float").parse::<f64>().unwrap(),
            points,
            "{key}"
        );
    }
    background_alias(
        &STANDARD
            .decode(property(view, "backgroundImageAlias", "data"))
            .unwrap(),
    );
}
