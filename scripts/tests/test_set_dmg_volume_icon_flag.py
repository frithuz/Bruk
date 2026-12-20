"""Tests for scripts/dmg.swift, which sets the custom icon flag of the root
folder in the raw HFS+ image of Bruk's disk image.

The images here are built by hand: a volume header, and a catalog of a header node and leaf nodes
holding folder, file and thread records, as HFS+ lays them out.
"""

from __future__ import annotations

import struct
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from support import SCRIPTS_DIR, TempDirTestCase

BLOCK_SIZE = 4096
NODE_SIZE = 4096
CATALOG_BLOCK = 2
HAS_BEEN_INITED = 0x0100


def key(parent_id: int, name: str) -> bytes:
    encoded = name.encode("utf-16-be")
    return struct.pack(">HIH", 6 + len(encoded), parent_id, len(encoded) // 2) + encoded


def folder_record(parent_id: int, name: str, folder_id: int, finder_flags: int) -> bytes:
    data = bytearray(88)
    struct.pack_into(">hHII", data, 0, 1, 0, 0, folder_id)
    struct.pack_into(">H", data, 56, finder_flags)
    return key(parent_id, name) + bytes(data)


def file_record(parent_id: int, name: str, file_id: int, finder_flags: int) -> bytes:
    data = bytearray(248)
    struct.pack_into(">hHII", data, 0, 2, 0, 0, file_id)
    struct.pack_into(">H", data, 56, finder_flags)
    return key(parent_id, name) + bytes(data)


def thread_record(folder_id: int, parent_id: int, name: str) -> bytes:
    encoded = name.encode("utf-16-be")
    data = struct.pack(">hHIH", 3, 0, parent_id, len(encoded) // 2) + encoded
    return key(folder_id, "") + data


def leaf(records: list[bytes], forward: int, previous: int) -> bytes:
    node = bytearray(NODE_SIZE)
    struct.pack_into(">IIbBH", node, 0, forward, previous, -1, 1, len(records))
    position = 14
    for index, record in enumerate(records):
        node[position : position + len(record)] = record
        struct.pack_into(">H", node, NODE_SIZE - 2 * (index + 1), position)
        position += len(record)
    struct.pack_into(">H", node, NODE_SIZE - 2 * (len(records) + 1), position)
    return bytes(node)


def hfs_image(leaves: list[list[bytes]], attributes: int = 0x0100) -> bytearray:
    nodes = 1 + len(leaves)
    image = bytearray(BLOCK_SIZE * (CATALOG_BLOCK + nodes))
    struct.pack_into(">2sHI", image, 1024, b"H+", 4, attributes)
    struct.pack_into(">II", image, 1024 + 40, BLOCK_SIZE, CATALOG_BLOCK + nodes)
    struct.pack_into(">QII", image, 1024 + 272, nodes * NODE_SIZE, NODE_SIZE, nodes)
    struct.pack_into(">II", image, 1024 + 272 + 16, CATALOG_BLOCK, nodes)

    header = bytearray(NODE_SIZE)
    struct.pack_into(">IIbBH", header, 0, 0, 0, 1, 0, 3)
    leaf_records = sum(len(records) for records in leaves)
    struct.pack_into(">HIIIIH", header, 14, 1, 1, leaf_records, 1, len(leaves), NODE_SIZE)
    struct.pack_into(">I", header, 36, nodes)
    start = CATALOG_BLOCK * BLOCK_SIZE
    image[start : start + NODE_SIZE] = header
    for index, records in enumerate(leaves):
        forward = index + 2 if index + 1 < len(leaves) else 0
        offset = start + (index + 1) * NODE_SIZE
        image[offset : offset + NODE_SIZE] = leaf(records, forward, index)
    return image


def finder_flags(image: bytes, record: bytes) -> int:
    """The Finder flags of the record in IMAGE with RECORD's key."""
    (key_length,) = struct.unpack_from(">H", record, 0)
    position = image.index(record[: 2 + key_length])
    (flags,) = struct.unpack_from(">H", image, position + 2 + key_length + 56)
    return flags


ROOT = folder_record(1, "Bruk", 2, HAS_BEEN_INITED)
APP = folder_record(2, "Bruk.app", 18, HAS_BEEN_INITED)
ICON = file_record(2, ".VolumeIcon.icns", 17, 0x4000)


@unittest.skipUnless(sys.platform == "darwin", "macOS disk images")
class SetVolumeIconFlagTests(TempDirTestCase):
    @classmethod
    def setUpClass(cls):
        scratch = tempfile.TemporaryDirectory()
        cls.addClassCleanup(scratch.cleanup)
        cls.tool = Path(scratch.name) / "dmg"
        subprocess.run(["swiftc", SCRIPTS_DIR / "dmg.swift", "-o", cls.tool], check=True)

    def set_flag(self, image: bytearray) -> bytes:
        path = self.tmp / "test.cdr"
        path.write_bytes(image)
        proc = subprocess.run([self.tool, "set-icon-flag", path], capture_output=True, text=True)
        if proc.returncode:
            self.assertEqual(path.read_bytes(), image)
            raise SystemExit(proc.stderr)
        return path.read_bytes()

    def test_sets_the_flag_on_the_root_folder_and_keeps_its_other_flags(self) -> None:
        image = hfs_image([[ROOT, thread_record(2, 1, "Bruk"), ICON, APP]])
        patched = self.set_flag(image)
        self.assertEqual(finder_flags(patched, ROOT), HAS_BEEN_INITED | 0x0400)
        changed = [index for index in range(len(image)) if image[index] != patched[index]]
        self.assertEqual(len(changed), 1, changed)
        self.assertEqual(self.set_flag(bytearray(patched)), patched)

    def test_leaves_other_folders_and_files_alone(self) -> None:
        patched = self.set_flag(hfs_image([[APP, ICON, ROOT]]))
        self.assertEqual(finder_flags(patched, APP), HAS_BEEN_INITED)
        self.assertEqual(finder_flags(patched, ICON), 0x4000)

    def test_follows_the_leaf_nodes_to_the_root_folder(self) -> None:
        patched = self.set_flag(hfs_image([[ICON, APP], [ROOT]]))
        self.assertEqual(finder_flags(patched, ROOT), HAS_BEEN_INITED | 0x0400)

    def test_refuses_an_image_without_an_hfs_plus_volume(self) -> None:
        with self.assertRaises(SystemExit) as raised:
            self.set_flag(bytearray(BLOCK_SIZE * 2))
        self.assertIn("doesn't start with an HFS+ volume", str(raised.exception))

    def test_refuses_a_journaled_volume(self) -> None:
        with self.assertRaises(SystemExit) as raised:
            self.set_flag(hfs_image([[ROOT]], attributes=0x2100))
        self.assertIn("journaled", str(raised.exception))

    def test_fails_without_a_root_folder(self) -> None:
        with self.assertRaises(SystemExit) as raised:
            self.set_flag(hfs_image([[APP, ICON]]))
        self.assertIn("no record of the root folder", str(raised.exception))

    def test_refuses_truncation_and_bad_catalog_links_or_offsets(self) -> None:
        image = hfs_image([[ROOT, ICON]])
        first_leaf = (CATALOG_BLOCK + 1) * BLOCK_SIZE
        with self.assertRaisesRegex(SystemExit, "truncated"):
            self.set_flag(image[:-1])
        for offset, value in [(first_leaf, 1), (first_leaf + NODE_SIZE - 4, 0)]:
            bad = image.copy()
            struct.pack_into(">I", bad, offset, value)
            with self.assertRaisesRegex(SystemExit, "invalid catalog"):
                self.set_flag(bad)

    def test_refuses_catalog_extents_after_an_empty_descriptor(self) -> None:
        image = hfs_image([[ROOT]])
        struct.pack_into(">II", image, 1024 + 304, CATALOG_BLOCK, 1)
        with self.assertRaisesRegex(SystemExit, "invalid catalog extent"):
            self.set_flag(image)

    def test_edits_the_image_file_in_place(self) -> None:
        path = self.tmp / "Bruk.cdr"
        path.write_bytes(hfs_image([[ROOT, ICON]]))
        proc = subprocess.run(
            [self.tool, "set-icon-flag", path],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(finder_flags(path.read_bytes(), ROOT), HAS_BEEN_INITED | 0x0400)


if __name__ == "__main__":
    unittest.main()
