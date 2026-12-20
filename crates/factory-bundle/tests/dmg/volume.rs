//! Hand-built HFS+ catalog fixtures. The expected flags offset comes from writing
//! each record, independent of the CLI's traversal of the leaf links and keys.
use std::{fs, os::unix::fs::MetadataExt, path::Path};

use super::{run, success};
use Record::*;

const BLOCK: usize = 4096;
const HEADER: usize = 1024;
const CATALOG: usize = 2 * BLOCK;
const FIRST_LEAF: usize = CATALOG + BLOCK;

#[derive(Debug)]
enum Record {
    Root,
    Thread,
    App,
    Icon,
}

fn word(bytes: &mut [u8], offset: usize, value: usize) {
    bytes[offset..offset + 2].copy_from_slice(&u16::try_from(value).unwrap().to_be_bytes());
}

fn long(bytes: &mut [u8], offset: usize, value: usize) {
    bytes[offset..offset + 4].copy_from_slice(&u32::try_from(value).unwrap().to_be_bytes());
}

fn name(bytes: &mut [u8], offset: usize, value: &str) -> usize {
    let units = value.encode_utf16().count();
    word(bytes, offset, units);
    for (index, unit) in value.encode_utf16().enumerate() {
        word(bytes, offset + 2 + 2 * index, unit.into());
    }
    offset + 2 + 2 * units
}

fn image(leaves: &[&[Record]]) -> (Vec<u8>, Option<usize>) {
    let nodes = 1 + leaves.len();
    let mut bytes = vec![0; CATALOG + BLOCK * nodes];
    let header = &mut bytes[HEADER..];
    header[..2].copy_from_slice(b"H+");
    word(header, 2, 4);
    long(header, 4, 0x0100);
    long(header, 40, BLOCK);
    long(header, 44, 2 + nodes);
    // Catalog fork: 64-bit logical size, clump size, block count, first extent.
    long(header, 276, nodes * BLOCK);
    long(header, 280, BLOCK);
    long(header, 284, nodes);
    long(header, 288, CATALOG / BLOCK);
    long(header, 292, nodes);

    let tree = &mut bytes[CATALOG..];
    tree[8] = 1;
    word(tree, 10, 3);
    word(tree, 14, 1);
    long(tree, 16, 1);
    long(tree, 20, leaves.iter().map(|leaf| leaf.len()).sum());
    long(tree, 24, 1);
    long(tree, 28, leaves.len());
    word(tree, 32, BLOCK);
    long(tree, 36, nodes);

    let mut root_flags = None;
    for (index, records) in leaves.iter().enumerate() {
        let base = FIRST_LEAF + index * BLOCK;
        let leaf = &mut bytes[base..base + BLOCK];
        if index + 1 < leaves.len() {
            long(leaf, 0, index + 2);
        }
        long(leaf, 4, index);
        leaf[8..10].copy_from_slice(&[0xff, 1]);
        word(leaf, 10, records.len());
        let mut pos = 14;
        for (i, record) in records.iter().enumerate() {
            word(leaf, BLOCK - 2 * (i + 1), pos);
            let (parent, filename) = match record {
                Root => (1, "Bruk"),
                Thread => (2, ""),
                App => (2, "Bruk.app"),
                Icon => (2, ".VolumeIcon.icns"),
            };
            long(leaf, pos + 2, parent);
            let data = name(leaf, pos + 6, filename);
            word(leaf, pos, data - pos - 2);
            pos = match record {
                Thread => {
                    word(leaf, data, 3);
                    long(leaf, data + 4, 1);
                    name(leaf, data + 8, "Bruk")
                }
                Icon => {
                    word(leaf, data, 2);
                    long(leaf, data + 8, 17);
                    word(leaf, data + 56, 0x4000);
                    data + 248
                }
                Root | App => {
                    word(leaf, data, 1);
                    let id = if matches!(record, Root) {
                        root_flags = Some(base + data + 56);
                        2
                    } else {
                        18
                    };
                    long(leaf, data + 8, id);
                    word(leaf, data + 56, 0x0100);
                    data + 88
                }
            };
        }
        word(leaf, BLOCK - 2 * (records.len() + 1), pos);
    }
    (bytes, root_flags)
}

fn compare(path: &Path, expected: &[u8]) {
    let actual = fs::read(path).unwrap();
    assert_eq!(actual.len(), expected.len(), "image length changed");
    if let Some(index) = actual.iter().zip(expected).position(|(a, b)| a != b) {
        panic!(
            "unexpected byte at {index}: got {:#04x}, expected {:#04x}",
            actual[index], expected[index]
        );
    }
}

#[test]
fn set_icon_flag_in_place() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("Bruk Test.cdr");
    let cmd = super::tool(temp.path()).arg("set-icon-flag").arg(&path);
    for leaves in [
        &[&[Root, Thread, Icon, App][..]][..],
        &[&[App, Icon, Root]],
        &[&[Icon, App], &[Root]],
        &[&[Root, Icon]],
    ] {
        eprintln!("Setting the root folder flag in {leaves:?}");
        let (mut expected, flags) = image(leaves);
        fs::write(&path, &expected).unwrap();
        let inode = fs::metadata(&path).unwrap().ino();
        expected[flags.unwrap()] |= 0x04; // kHasCustomIcon, high byte only.
        for pass in 1..=2 {
            eprintln!("Pass {pass}");
            success(cmd.clone());
            assert_eq!(fs::metadata(&path).unwrap().ino(), inode);
            compare(&path, &expected);
        }
    }

    let reject = |case: &str, bytes: &[u8], reason: &str| {
        eprintln!("Rejecting {case}");
        fs::write(&path, bytes).unwrap();
        let output = run(cmd.clone());
        compare(&path, bytes);
        assert_eq!(
            output.status.code(),
            Some(1),
            "{case}: {}",
            output.stderr_text()
        );
        assert!(
            output.stderr_text().contains(reason),
            "{case}: expected {reason}, got {}",
            output.stderr_text()
        );
    };
    reject(
        "non-HFS+ image",
        &vec![0; BLOCK * 2],
        "doesn't start with an HFS+ volume",
    );
    reject(
        "missing root",
        &image(&[&[App, Icon]]).0,
        "no record of the root folder",
    );
    let (valid, _) = image(&[&[Root, Icon]]);
    reject("truncated volume", &valid[..valid.len() - 1], "truncated");
    for (case, offset, value, reason) in [
        ("journaled volume", HEADER + 4, 0x2100, "journaled"),
        ("leaf cycle", FIRST_LEAF, 1, "invalid catalog leaf link"),
        (
            "invalid first offset",
            FIRST_LEAF + BLOCK - 4,
            0,
            "invalid catalog leaf",
        ),
        (
            "record offset",
            FIRST_LEAF + BLOCK - 4,
            14,
            "invalid catalog record offset",
        ),
        ("invalid key", FIRST_LEAF + 14, 0, "invalid catalog key"),
        (
            "empty extent with start block",
            HEADER + 296,
            2,
            "invalid empty catalog extent",
        ),
    ] {
        let mut bytes = valid.clone();
        long(&mut bytes, offset, value);
        reject(case, &bytes, reason);
    }
    let (mut gap, _) = image(&[&[Root]]);
    long(&mut gap, HEADER + 304, 2);
    long(&mut gap, HEADER + 308, 1);
    reject("extent after gap", &gap, "invalid catalog extent");
}
