//! Bounded reader and CRC validator for primary GPT partition tables.
use crate::block::{BlockDevice, SECTOR_SIZE};

const GPT_HEADER_SIZE: usize = 92;
const MAX_PARTITION_ENTRIES: u32 = 128;
const GPT_ENTRY_SIZE: u32 = 128;

pub const MYOSFS_TYPE_GUID: [u8; 16] = [
    0x53, 0x4F, 0x59, 0x4D, 0x01, 0x00, 0x59, 0x4D, 0x80, 0x00, 0x4D, 0x59, 0x4F, 0x53, 0x46, 0x53,
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Partition {
    pub index: u32,
    pub type_guid: [u8; 16],
    pub unique_guid: [u8; 16],
    pub first_lba: u64,
    pub last_lba: u64,
    pub attributes: u64,
}

#[derive(Clone, Copy)]
struct GptHeader {
    backup_lba: u64,
    first_usable_lba: u64,
    last_usable_lba: u64,
    entries_lba: u64,
    entry_count: u32,
    entry_size: u32,
    entries_crc: u32,
}

pub fn enumerate(
    device: &dyn BlockDevice,
    mut visit: impl FnMut(&Partition),
) -> Result<usize, &'static str> {
    let header = read_header(device)?;
    let entry_bytes = u64::from(header.entry_count)
        .checked_mul(u64::from(header.entry_size))
        .ok_or("ukuran tabel GPT overflow")?;
    let table_sectors = entry_bytes.div_ceil(SECTOR_SIZE as u64);
    let entries_end = header
        .entries_lba
        .checked_add(table_sectors)
        .ok_or("rentang tabel GPT overflow")?;
    if header.entries_lba < 2
        || entries_end > header.first_usable_lba
        || header.last_usable_lba >= header.backup_lba
        || header.backup_lba >= device.sector_count()
    {
        return Err("rentang GPT bertabrakan atau di luar disk");
    }

    let mut sector = [0; SECTOR_SIZE];
    let mut crc = Crc32::new();
    let mut remaining = entry_bytes as usize;
    for sector_index in 0..table_sectors {
        device.read_sector(header.entries_lba + sector_index, &mut sector)?;
        let bytes = remaining.min(SECTOR_SIZE);
        crc.update(&sector[..bytes]);
        remaining -= bytes;
    }
    if crc.finish() != header.entries_crc {
        return Err("CRC tabel partisi GPT tidak cocok");
    }

    let mut found = 0;
    let mut cached_sector_index = u64::MAX;
    for index in 0..header.entry_count {
        let entry_offset = u64::from(index) * u64::from(header.entry_size);
        let sector_index = entry_offset / SECTOR_SIZE as u64;
        if sector_index != cached_sector_index {
            device.read_sector(header.entries_lba + sector_index, &mut sector)?;
            cached_sector_index = sector_index;
        }
        let offset = (entry_offset % SECTOR_SIZE as u64) as usize;
        let entry = &sector[offset..offset + GPT_ENTRY_SIZE as usize];
        let type_guid: [u8; 16] = entry[..16].try_into().unwrap();
        if type_guid == [0; 16] {
            continue;
        }
        let partition = Partition {
            index: index + 1,
            type_guid,
            unique_guid: entry[16..32].try_into().unwrap(),
            first_lba: read_u64(entry, 32)?,
            last_lba: read_u64(entry, 40)?,
            attributes: read_u64(entry, 48)?,
        };
        if partition.unique_guid == [0; 16]
            || partition.first_lba > partition.last_lba
            || partition.first_lba < header.first_usable_lba
            || partition.last_lba > header.last_usable_lba
        {
            return Err("entri partisi GPT tidak valid");
        }
        visit(&partition);
        found += 1;
    }
    Ok(found)
}

pub fn find_myosfs(device: &dyn BlockDevice) -> Result<Option<Partition>, &'static str> {
    let mut partition = None;
    enumerate(device, |entry| {
        if entry.type_guid == MYOSFS_TYPE_GUID {
            partition = Some(*entry);
        }
    })?;
    Ok(partition)
}

fn read_header(device: &dyn BlockDevice) -> Result<GptHeader, &'static str> {
    if device.sector_count() < 4 {
        return Err("disk terlalu kecil untuk GPT");
    }
    let mut sector = [0; SECTOR_SIZE];
    device.read_sector(1, &mut sector)?;
    if &sector[..8] != b"EFI PART" {
        return Err("signature GPT tidak ditemukan di LBA 1");
    }
    let header_size = read_u32(&sector, 12)? as usize;
    if !(GPT_HEADER_SIZE..=SECTOR_SIZE).contains(&header_size)
        || read_u32(&sector, 20)? != 0
        || read_u64(&sector, 24)? != 1
    {
        return Err("header GPT tidak valid");
    }
    let expected_crc = read_u32(&sector, 16)?;
    sector[16..20].fill(0);
    if crc32(&sector[..header_size]) != expected_crc {
        return Err("CRC header GPT tidak cocok");
    }
    let backup_lba = read_u64(&sector, 32)?;
    let first_usable_lba = read_u64(&sector, 40)?;
    let last_usable_lba = read_u64(&sector, 48)?;
    let entries_lba = read_u64(&sector, 72)?;
    let entry_count = read_u32(&sector, 80)?;
    let entry_size = read_u32(&sector, 84)?;
    let entries_crc = read_u32(&sector, 88)?;
    if backup_lba == 1
        || first_usable_lba < 2
        || first_usable_lba > last_usable_lba
        || entry_count == 0
        || entry_count > MAX_PARTITION_ENTRIES
        || entry_size != GPT_ENTRY_SIZE
    {
        return Err("parameter tabel GPT tidak didukung");
    }
    Ok(GptHeader {
        backup_lba,
        first_usable_lba,
        last_usable_lba,
        entries_lba,
        entry_count,
        entry_size,
        entries_crc,
    })
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, &'static str> {
    let end = offset.checked_add(4).ok_or("offset GPT overflow")?;
    let field = bytes.get(offset..end).ok_or("field GPT terpotong")?;
    Ok(u32::from_le_bytes(field.try_into().unwrap()))
}

fn read_u64(bytes: &[u8], offset: usize) -> Result<u64, &'static str> {
    let end = offset.checked_add(8).ok_or("offset GPT overflow")?;
    let field = bytes.get(offset..end).ok_or("field GPT terpotong")?;
    Ok(u64::from_le_bytes(field.try_into().unwrap()))
}

struct Crc32(u32);

impl Crc32 {
    const fn new() -> Self {
        Self(u32::MAX)
    }

    fn update(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 ^= u32::from(byte);
            for _ in 0..8 {
                self.0 = (self.0 >> 1) ^ (0xEDB8_8320 & (0u32.wrapping_sub(self.0 & 1)));
            }
        }
    }

    const fn finish(self) -> u32 {
        !self.0
    }
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = Crc32::new();
    crc.update(bytes);
    crc.finish()
}
