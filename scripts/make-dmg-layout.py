#!/usr/bin/env python3
"""Writes the .DS_Store that lays out Bruk's disk image in Finder.

Finder reads a folder's window size, view, background picture and icon positions from the
folder's .DS_Store. Tools such as dmgbuild write that file on a writable image they mount, but
the release runner can't attach one, so scripts/make-dmg.sh puts this file in the staging folder
that hdiutil makehybrid copies into the image. It needs only the Python standard library.

The file is a buddy-allocated B-tree ("Bud1"). Everything the image needs fits in one leaf node,
and the blocks are laid out byte for byte as dmgbuild's ds_store package writes a new store with
one node, which it gives an 8 KiB block.
The background is named by a classic alias, as Finder and dmgbuild name it. The image's volume
doesn't exist yet, so the alias can't hold its creation date or the picture's file ID: Finder
finds the picture by the volume's name and the path in it.

Usage:
  make-dmg-layout.py OUTPUT --volume-name NAME --window WIDTHxHEIGHT --icon-size POINTS
      --text-size POINTS --background FILE --icon NAME X Y [--icon NAME X Y ...]

The window size is the size of its content, which the background fills. FILE is the background
picture's name at the root of the volume. X and Y place an icon's center, in points from the
content's top left corner.
"""

import argparse
import plistlib
import struct
import sys

# Where Finder opens the window: its bottom left corner, from the bottom left of the main screen.
WINDOW_ORIGIN = (480, 200)
# Finder's title bar from macOS 26, which the window's bounds include. It was 28 points before,
# so make-dmg-background.sh draws the background taller than the content.
TITLE_BAR_HEIGHT = 32

BLOCK_ROOT, BLOCK_DSDB, BLOCK_LEAF = 0, 1, 2
# Each block's address with log2 of its size in the low five bits.
BLOCK_ADDRESSES = [2048 | 11, 32 | 5, 8192 | 13]
PAGE_SIZE = 4096
# Bytes 20 to 36 of the header. Their meaning is unknown, and Finder writes these.
HEADER_UNKNOWN = bytes.fromhex("0000100c000000870000200b00000000")


def free_blocks(width):
    """The free buddy blocks of 2**width bytes once the header, root, DSDB and leaf are placed."""
    if 6 <= width <= 10 or width == 12 or 14 <= width <= 30:
        return [1 << width]
    return []


def utf16(text):
    return text.encode("utf-16-be")


def even(data):
    return data + b"\0" if len(data) & 1 else data


def alias_tag(tag, data):
    return struct.pack(">hh", tag, len(data)) + even(data)


def alias_unicode_tag(tag, text):
    data = utf16(text)
    return struct.pack(">hhh", tag, len(data) + 2, len(data) // 2) + data


def root_file_alias(volume_name, filename):
    """A version 2 alias to FILENAME at the root of the volume VOLUME_NAME, as mac_alias writes one."""
    volume = volume_name.replace(":", "/").encode()
    name = filename.replace(":", "/").encode()
    if len(volume) > 27 or len(name) > 63:
        raise ValueError("an alias holds volume names to 27 bytes and file names to 63")
    fixed = struct.pack(
        ">h28pI2shI64pII4s4shhI2s10s",
        0,  # a file
        volume,
        0,  # the volume's creation date, which isn't known
        b"H+",
        0,  # a fixed disk
        2,  # the root folder's catalog node ID
        name,
        0,  # the file's catalog node ID, which isn't known
        0,  # the file's creation date
        b"\0\0\0\0",
        b"\0\0\0\0",
        -1,
        -1,
        0,
        b"\0\0",
        b"\0" * 10,
    )
    tags = b"".join(
        [
            alias_tag(0, volume),  # the parent folder's name, which at the root is the volume's
            struct.pack(">hhQhhQ", 16, 8, 0, 17, 8, 0),  # high-resolution dates
            alias_tag(2, volume + b":" + name),  # the Carbon path
            alias_unicode_tag(14, filename),
            alias_unicode_tag(15, volume_name),
            alias_tag(18, ("/" + filename).encode()),  # the path in the volume
            alias_tag(19, ("/Volumes/" + volume_name).encode()),  # where it's usually mounted
            struct.pack(">hh", -1, 0),
        ]
    )
    record = fixed + tags
    return struct.pack(">4shh", b"\0\0\0\0", 8 + len(record), 2) + record


def binary_plist(value):
    return plistlib.dumps(value, fmt=plistlib.FMT_BINARY, sort_keys=True)


def layout_records(volume_name, width, height, icon_size, text_size, background, icons):
    """The (file name, code, type, value) records of the volume root's .DS_Store."""
    x, y = WINDOW_ORIGIN
    window = {
        "ContainerShowSidebar": False,
        "PreviewPaneVisibility": False,
        "ShowPathbar": False,
        "ShowSidebar": False,
        "ShowStatusBar": False,
        "ShowTabView": False,
        "ShowToolbar": False,
        "SidebarWidth": 0,
        "WindowBounds": "{{%d, %d}, {%d, %d}}" % (x, y, width, height + TITLE_BAR_HEIGHT),
    }
    icon_view = {
        "arrangeBy": "none",
        "backgroundColorBlue": 1.0,
        "backgroundColorGreen": 1.0,
        "backgroundColorRed": 1.0,
        "backgroundImageAlias": root_file_alias(volume_name, background),
        "backgroundType": 2,  # a picture
        "gridOffsetX": 0.0,
        "gridOffsetY": 0.0,
        "gridSpacing": 100.0,
        "iconSize": float(icon_size),
        "labelOnBottom": True,
        "scrollPositionX": 0.0,
        "scrollPositionY": 0.0,
        "showIconPreview": False,
        "showItemInfo": False,
        "textSize": float(text_size),
        "viewOptionsVersion": 1,
    }
    records = [
        (".", b"bwsp", b"blob", binary_plist(window)),
        (".", b"icvl", b"type", b"icnv"),
        (".", b"icvp", b"blob", binary_plist(icon_view)),
        (".", b"vSrn", b"long", 1),
    ]
    for name, (icon_x, icon_y) in icons.items():
        location = struct.pack(">IIII", icon_x, icon_y, 0xFFFFFFFF, 0xFFFF0000)
        records.append((name, b"Iloc", b"blob", location))
    # The order ds_store keeps, which Finder's lookups expect: by name ignoring case, then code.
    records.sort(key=lambda record: (record[0].lower(), record[1]))
    return records


def encode_record(name, code, kind, value):
    encoded = struct.pack(">I", len(name)) + utf16(name) + code + kind
    if kind == b"blob":
        return encoded + struct.pack(">I", len(value)) + value
    if kind == b"type":
        return encoded + value
    if kind == b"long":
        return encoded + struct.pack(">I", value)
    raise ValueError("unsupported record type %r" % kind)


def ds_store(records):
    """The bytes of a .DS_Store holding RECORDS, which must be sorted, in one leaf node."""
    leaf = struct.pack(">II", 0, len(records))
    leaf += b"".join(encode_record(*record) for record in records)
    if len(leaf) > PAGE_SIZE:
        raise ValueError("the layout's records don't fit in one node")

    root = struct.pack(">II", len(BLOCK_ADDRESSES), 0)
    root += struct.pack(">256I", *(BLOCK_ADDRESSES + [0] * (256 - len(BLOCK_ADDRESSES))))
    root += struct.pack(">IB4sI", 1, 4, b"DSDB", BLOCK_DSDB)
    for width in range(32):
        blocks = free_blocks(width)
        root += struct.pack(">I%dI" % len(blocks), len(blocks), *blocks)

    dsdb = struct.pack(">IIIII", BLOCK_LEAF, 0, len(records), 1, PAGE_SIZE)

    # Addresses count from byte 4 of the file, after its first word.
    data = bytearray(4 + 16384)
    data[0:36] = struct.pack(">I4sIII16s", 1, b"Bud1", 2048, 2048, 2048, HEADER_UNKNOWN)
    data[4 + 2048 : 4 + 2048 + len(root)] = root
    data[4 + 32 : 4 + 32 + len(dsdb)] = dsdb
    data[4 + 8192 : 4 + 8192 + len(leaf)] = leaf
    return bytes(data)


def parse_size(text):
    width, _, height = text.partition("x")
    return int(width), int(height)


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("output")
    parser.add_argument("--volume-name", required=True)
    parser.add_argument("--window", type=parse_size, required=True)
    parser.add_argument("--icon-size", type=int, required=True)
    parser.add_argument("--text-size", type=int, required=True)
    parser.add_argument("--background", required=True)
    parser.add_argument("--icon", nargs=3, action="append", metavar=("NAME", "X", "Y"), required=True)
    args = parser.parse_args(argv)

    if "/" in args.background:
        parser.error("--background names a file at the root of the volume")
    width, height = args.window
    icons = {name: (int(x), int(y)) for name, x, y in args.icon}
    records = layout_records(
        args.volume_name, width, height, args.icon_size, args.text_size, args.background, icons
    )
    with open(args.output, "wb") as output:
        output.write(ds_store(records))


if __name__ == "__main__":
    main(sys.argv[1:])
