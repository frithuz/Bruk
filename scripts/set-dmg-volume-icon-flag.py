#!/usr/bin/env python3
"""Sets the custom icon flag on the root folder of the HFS+ volume in a raw disk image.

Finder shows a volume's .VolumeIcon.icns only when the volume's root folder has the custom icon
flag. hdiutil create -srcfolder copies a folder's contents into a new volume but not the folder's
own Finder flags, and the release runner can't attach an image to set the flag afterwards, so
scripts/make-dmg.sh asks hdiutil for a raw image with no partition map and this sets the flag in
the root folder's catalog record. HFS+ keeps no checksums of its catalog. It needs only the
Python standard library.

Usage: set-dmg-volume-icon-flag.py IMAGE
"""

import struct
import sys

HAS_CUSTOM_ICON = 0x0400
ROOT_FOLDER_ID = 2
FOLDER_RECORD = 1
LEAF_NODE = -1


class Volume:
    def __init__(self, image):
        self.image = image
        header = self.read(1024, 512)
        signature, version = struct.unpack_from(">2sH", header, 0)
        if signature != b"H+" or version != 4:
            raise SystemExit("error: the image doesn't start with an HFS+ volume")
        (self.journal_block,) = struct.unpack_from(">I", header, 12)
        attributes = struct.unpack_from(">I", header, 4)[0]
        if attributes & 0x2000:  # kHFSVolumeJournaledBit
            raise SystemExit("error: the volume is journaled, which this doesn't update")
        (self.block_size,) = struct.unpack_from(">I", header, 40)
        # The catalog file's fork: its size in blocks and its first eight extents.
        total_blocks = struct.unpack_from(">I", header, 272 + 12)[0]
        self.extents = [struct.unpack_from(">II", header, 272 + 16 + 8 * n) for n in range(8)]
        if sum(count for _, count in self.extents) != total_blocks:
            raise SystemExit("error: the catalog has more extents than its fork lists")

    def read(self, offset, size):
        self.image.seek(offset)
        data = self.image.read(size)
        if len(data) != size:
            raise SystemExit("error: the image ends inside its HFS+ volume")
        return data

    def catalog_offset(self, offset):
        """The image offset of the byte at OFFSET in the catalog file."""
        for start, count in self.extents:
            size = count * self.block_size
            if offset < size:
                return start * self.block_size + offset
            offset -= size
        raise SystemExit("error: a catalog node lies past the catalog's extents")


def set_root_custom_icon(image):
    volume = Volume(image)
    first = volume.read(volume.catalog_offset(0), 512)
    (first_leaf,) = struct.unpack_from(">I", first, 14 + 10)
    (node_size,) = struct.unpack_from(">H", first, 14 + 18)

    node_number = first_leaf
    while node_number:
        node_offset = volume.catalog_offset(node_number * node_size)
        if volume.catalog_offset(node_number * node_size + node_size - 1) != node_offset + node_size - 1:
            raise SystemExit("error: a catalog node spans two extents")
        node = volume.read(node_offset, node_size)
        forward, _, kind, _, records = struct.unpack_from(">IIbBH", node, 0)
        if kind != LEAF_NODE:
            raise SystemExit("error: the catalog's leaf nodes link to a node that isn't a leaf")
        for index in range(records):
            (record,) = struct.unpack_from(">H", node, node_size - 2 * (index + 1))
            (key_length,) = struct.unpack_from(">H", node, record)
            data = record + 2 + key_length
            record_type, _, _, folder_id = struct.unpack_from(">hHII", node, data)
            if record_type == FOLDER_RECORD and folder_id == ROOT_FOLDER_ID:
                # The folder's FolderInfo starts 48 bytes in, and its Finder flags 8 bytes later.
                flags_offset = node_offset + data + 48 + 8
                (flags,) = struct.unpack(">H", volume.read(flags_offset, 2))
                image.seek(flags_offset)
                image.write(struct.pack(">H", flags | HAS_CUSTOM_ICON))
                return
        node_number = forward
    raise SystemExit("error: the catalog has no record of the root folder")


def main(argv):
    if len(argv) != 1:
        raise SystemExit(__doc__.strip().splitlines()[-1])
    with open(argv[0], "r+b") as image:
        set_root_custom_icon(image)


if __name__ == "__main__":
    main(sys.argv[1:])
