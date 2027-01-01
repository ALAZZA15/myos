import os
import sys
import uuid
import zlib

SECTOR_SIZE = 512
SECTOR_COUNT = 131072
ENTRY_COUNT = 128
ENTRY_SIZE = 128
ENTRY_BYTES = ENTRY_COUNT * ENTRY_SIZE
ENTRY_SECTORS = ENTRY_BYTES // SECTOR_SIZE
MYOSFS_TYPE = uuid.UUID("4d594f53-0001-4d59-8000-4d594f534653")


def make_header(current_lba, backup_lba, first_usable, last_usable, entries_lba, disk_guid, entries_crc):
    header = bytearray(SECTOR_SIZE)
    header[:8] = b"EFI PART"
    header[8:12] = (0x00010000).to_bytes(4, "little")
    header[12:16] = (92).to_bytes(4, "little")
    header[24:32] = current_lba.to_bytes(8, "little")
    header[32:40] = backup_lba.to_bytes(8, "little")
    header[40:48] = first_usable.to_bytes(8, "little")
    header[48:56] = last_usable.to_bytes(8, "little")
    header[56:72] = disk_guid.bytes_le
    header[72:80] = entries_lba.to_bytes(8, "little")
    header[80:84] = ENTRY_COUNT.to_bytes(4, "little")
    header[84:88] = ENTRY_SIZE.to_bytes(4, "little")
    header[88:92] = entries_crc.to_bytes(4, "little")
    header[16:20] = zlib.crc32(header[:92]).to_bytes(4, "little")
    return header


def create_image(path):
    backup_entries_lba = SECTOR_COUNT - 1 - ENTRY_SECTORS
    first_usable = 2 + ENTRY_SECTORS
    last_usable = backup_entries_lba - 1
    entries = bytearray(ENTRY_BYTES)
    entry = memoryview(entries)[:ENTRY_SIZE]
    entry[:16] = MYOSFS_TYPE.bytes_le
    entry[16:32] = uuid.uuid4().bytes_le
    entry[32:40] = (2048).to_bytes(8, "little")
    entry[40:48] = last_usable.to_bytes(8, "little")
    entry[56:64] = "MyOS".encode("utf-16le")
    entries_crc = zlib.crc32(entries)
    disk_guid = uuid.uuid4()
    primary = make_header(1, SECTOR_COUNT - 1, first_usable, last_usable, 2, disk_guid, entries_crc)
    backup = make_header(
        SECTOR_COUNT - 1,
        1,
        first_usable,
        last_usable,
        backup_entries_lba,
        disk_guid,
        entries_crc,
    )
    protective_mbr = bytearray(SECTOR_SIZE)
    protective_mbr[446 + 4] = 0xEE
    protective_mbr[446 + 8 : 446 + 12] = (1).to_bytes(4, "little")
    protective_mbr[446 + 12 : 446 + 16] = min(SECTOR_COUNT - 1, 0xFFFFFFFF).to_bytes(4, "little")
    protective_mbr[510:512] = b"\x55\xAA"

    with open(path, "wb") as image:
        image.truncate(SECTOR_COUNT * SECTOR_SIZE)
        image.seek(0)
        image.write(protective_mbr)
        image.write(primary)
        image.write(entries)
        image.seek(backup_entries_lba * SECTOR_SIZE)
        image.write(entries)
        image.write(backup)


if __name__ == "__main__":
    if len(sys.argv) != 2:
        raise SystemExit("usage: make_qemu_disk.py OUTPUT.img")
    if os.path.exists(sys.argv[1]):
        raise SystemExit(f"refusing to overwrite existing disk image: {sys.argv[1]}")
    create_image(sys.argv[1])
