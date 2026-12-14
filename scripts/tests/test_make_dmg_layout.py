"""Tests for scripts/make-dmg-layout.py, which writes the .DS_Store of Bruk's disk image.

The store is read back here the way Finder walks it: the buddy allocator's root block, the DSDB
block it names, and the one leaf node that holds every record.
"""

from __future__ import annotations

import plistlib
import struct
import subprocess
import sys
import unittest

from support import SCRIPTS_DIR, TempDirTestCase, load_script

layout = load_script("make-dmg-layout.py")

ICONS = {"Applications": (240, 128), "Bruk.app": (240, 410), ".background.tiff": (160, 760)}


def blocks_of(data: bytes):
    """The header's root address, and each block's (address, size), from the root block."""
    one, magic, root, size, root_copy = struct.unpack_from(">I4sIII", data, 0)
    assert (one, magic, root) == (1, b"Bud1", root_copy), (one, magic, root, root_copy)
    base = 4 + root
    count, _ = struct.unpack_from(">II", data, base)
    addresses = struct.unpack_from(">%dI" % count, data, base + 8)
    position = base + 8 + 4 * ((count + 255) // 256 * 256)
    (toc_count,) = struct.unpack_from(">I", data, position)
    position += 4
    toc = {}
    for _ in range(toc_count):
        length = data[position]
        name = data[position + 1 : position + 1 + length]
        (toc[name],) = struct.unpack_from(">I", data, position + 1 + length)
        position += 5 + length
    free = []
    for width in range(32):
        (free_count,) = struct.unpack_from(">I", data, position)
        free += [(address, 1 << width) for address in struct.unpack_from(">%dI" % free_count, data, position + 4)]
        position += 4 + 4 * free_count
    blocks = [(address & ~0x1F, 1 << (address & 0x1F)) for address in addresses]
    return (root, size), blocks, toc, free


def read_store(data: bytes):
    """The DSDB header and the leaf node's records as (name, code, type, value)."""
    _, blocks, toc, _ = blocks_of(data)
    dsdb_address, _ = blocks[toc[b"DSDB"]]
    root_node, levels, record_count, nodes, page_size = struct.unpack_from(">IIIII", data, 4 + dsdb_address)
    node_address, _ = blocks[root_node]
    position = 4 + node_address
    pointer, count = struct.unpack_from(">II", data, position)
    position += 8
    records = []
    for _ in range(count):
        (length,) = struct.unpack_from(">I", data, position)
        name = data[position + 4 : position + 4 + 2 * length].decode("utf-16-be")
        position += 4 + 2 * length
        code, kind = data[position : position + 4], data[position + 4 : position + 8]
        position += 8
        if kind == b"blob":
            (size,) = struct.unpack_from(">I", data, position)
            value = data[position + 4 : position + 4 + size]
            position += 4 + size
        elif kind == b"type":
            value = data[position : position + 4]
            position += 4
        elif kind == b"long":
            (value,) = struct.unpack_from(">I", data, position)
            position += 4
        else:
            raise AssertionError(f"unexpected record type {kind!r}")
        records.append((name, code, kind, value))
    header = {"pointer": pointer, "levels": levels, "records": record_count, "nodes": nodes, "page_size": page_size}
    return header, records


def alias_tags(alias: bytes) -> dict[int, bytes]:
    tags = {}
    position = 150
    while True:
        tag, length = struct.unpack_from(">hH", alias, position)
        if tag == -1:
            return tags
        tags[tag] = alias[position + 4 : position + 4 + length]
        position += 4 + length + (length & 1)


class MakeDmgLayoutTests(TempDirTestCase):
    def store(self) -> bytes:
        records = layout.layout_records("Bruk", 480, 600, 128, 13, ".background.tiff", ICONS)
        return layout.ds_store(records)

    def records(self) -> dict[tuple[str, bytes], object]:
        _, records = read_store(self.store())
        return {(name, code): value for name, code, _, value in records}

    def test_holds_every_record_in_one_leaf_node(self) -> None:
        header, records = read_store(self.store())
        self.assertEqual(header, {"pointer": 0, "levels": 0, "records": 7, "nodes": 1, "page_size": 4096})
        self.assertEqual(len(records), 7)

    def test_its_blocks_and_free_lists_cover_the_address_space_once(self) -> None:
        (root, size), blocks, _, free = blocks_of(self.store())
        self.assertIn((root, size), blocks)
        # The header holds the first 32 bytes.
        spans = sorted([(0, 32)] + blocks + free)
        position = 0
        for address, span in spans:
            self.assertEqual(address, position, spans)
            self.assertEqual(address % span, 0, (address, span))
            position += span
        self.assertEqual(position, 1 << 31)

    def test_sorts_records_by_name_ignoring_case_then_by_code(self) -> None:
        _, records = read_store(self.store())
        keys = [(name.lower(), code) for name, code, _, _ in records]
        self.assertEqual(keys, sorted(keys))
        self.assertEqual(records[0][0], ".")

    def test_centers_each_icon_where_it_was_asked(self) -> None:
        records = self.records()
        for name, (x, y) in ICONS.items():
            self.assertEqual(records[(name, b"Iloc")], struct.pack(">IIII", x, y, 0xFFFFFFFF, 0xFFFF0000), name)

    def test_sizes_the_window_for_its_content_and_title_bar_without_other_chrome(self) -> None:
        window = plistlib.loads(self.records()[(".", b"bwsp")])
        x, y = layout.WINDOW_ORIGIN
        self.assertEqual(window["WindowBounds"], "{{%d, %d}, {480, %d}}" % (x, y, 600 + layout.TITLE_BAR_HEIGHT))
        for key in ("ShowToolbar", "ShowSidebar", "ShowPathbar", "ShowStatusBar", "ShowTabView"):
            self.assertIs(window[key], False, key)

    def test_opens_in_icon_view_with_the_background_picture(self) -> None:
        records = self.records()
        self.assertEqual(records[(".", b"icvl")], b"icnv")
        self.assertEqual(records[(".", b"vSrn")], 1)
        view = plistlib.loads(records[(".", b"icvp")])
        self.assertEqual(view["backgroundType"], 2)
        self.assertEqual(view["arrangeBy"], "none")
        self.assertEqual(view["iconSize"], 128.0)
        self.assertEqual(view["textSize"], 13.0)
        self.assertTrue(view["labelOnBottom"])

    def test_names_the_background_by_an_alias_to_the_volume_root(self) -> None:
        alias = plistlib.loads(self.records()[(".", b"icvp")])["backgroundImageAlias"]
        size, version = struct.unpack_from(">HH", alias, 4)
        self.assertEqual((size, version), (len(alias), 2))
        self.assertEqual(alias[10 : 10 + 1 + alias[10]], b"\x04Bruk")
        self.assertEqual(alias[42:44], b"H+")
        (parent,) = struct.unpack_from(">I", alias, 46)
        self.assertEqual(parent, 2)
        self.assertEqual(alias[50 : 50 + 1 + alias[50]], b"\x10.background.tiff")
        tags = alias_tags(alias)
        self.assertEqual(tags[2], b"Bruk:.background.tiff")
        self.assertEqual(tags[14][2:].decode("utf-16-be"), ".background.tiff")
        self.assertEqual(tags[15][2:].decode("utf-16-be"), "Bruk")
        self.assertEqual(tags[18], b"/.background.tiff")
        self.assertEqual(tags[19], b"/Volumes/Bruk")
        self.assertEqual(alias[-4:], b"\xff\xff\x00\x00")

    def run_layout(self, *args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, str(SCRIPTS_DIR / "make-dmg-layout.py"), *args],
            capture_output=True,
            text=True,
            check=False,
        )

    def test_writes_the_store_it_is_given_a_layout_for(self) -> None:
        output = self.tmp / ".DS_Store"
        proc = self.run_layout(
            str(output), "--volume-name", "Bruk", "--window", "480x600", "--icon-size", "128",
            "--text-size", "13", "--background", ".background.tiff",
            "--icon", "Applications", "240", "128", "--icon", "Bruk.app", "240", "410",
            "--icon", ".background.tiff", "160", "760",
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(output.read_bytes(), self.store())

    def test_refuses_a_background_outside_the_volume_root(self) -> None:
        proc = self.run_layout(
            str(self.tmp / ".DS_Store"), "--volume-name", "Bruk", "--window", "480x600",
            "--icon-size", "128", "--text-size", "13", "--background", ".background/picture.tiff",
            "--icon", "Bruk.app", "240", "410",
        )
        self.assertEqual(proc.returncode, 2)
        self.assertIn("--background names a file at the root of the volume", proc.stderr)
        self.assertFalse((self.tmp / ".DS_Store").exists())


if __name__ == "__main__":
    unittest.main()
