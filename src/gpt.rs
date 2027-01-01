//! Bounded reader, writer, and CRC validator for GPT partition tables.
use crate::block::{BlockDevice, SECTOR_SIZE};

const GPT_HEADER_SIZE: usize = 92;
const MAX_PARTITION_ENTRIES: u32 = 128;
const GPT_ENTRY_SIZE: u32 = 128;
const GPT_ENTRY_BYTES: usize = (MAX_PARTITION_ENTRIES * GPT_ENTRY_SIZE) as usize;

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
    disk_guid: [u8; 16],
    backup_lba: u64,
    first_usable_lba: u64,
    last_usable_lba: u64,
    entries_lba: u64,
    entry_count: u32,
    entry_size: u32,
    entries_crc: u32,
}

fn read_entries(device: &dyn BlockDevice, header: &GptHeader) -> Result<[u8; GPT_ENTRY_BYTES], &'static str> {
    let mut entries = [0; GPT_ENTRY_BYTES];
    let entry_bytes = u64::from(header.entry_count)
        .checked_mul(u64::from(header.entry_size))
        .ok_or("ukuran tabel GPT overflow")?;
    let mut remaining = entry_bytes as usize;
    for sector_index in 0..entry_bytes.div_ceil(SECTOR_SIZE as u64) {
        let mut sector = [0; SECTOR_SIZE];
        device.read_sector(header.entries_lba + sector_index, &mut sector)?;
        let bytes = remaining.min(SECTOR_SIZE);
        let offset = sector_index as usize * SECTOR_SIZE;
        entries[offset..offset + bytes].copy_from_slice(&sector[..bytes]);
        remaining -= bytes;
    }
    if crc32(&entries[..entry_bytes as usize]) != header.entries_crc {
        return Err("CRC tabel partisi GPT tidak cocok");
    }
    Ok(entries)
}

fn read_partition_entries(
    device: &dyn BlockDevice,
    header: &GptHeader,
) -> Result<[Option<Partition>; MAX_PARTITION_ENTRIES as usize], &'static str> {
    let entries = read_entries(device, header)?;
    let mut partitions = [None; MAX_PARTITION_ENTRIES as usize];
    for index in 0..header.entry_count as usize {
        let offset = index * GPT_ENTRY_SIZE as usize;
        let entry = &entries[offset..offset + GPT_ENTRY_SIZE as usize];
        if entry[..16] == [0; 16] {
            continue;
        }
        let type_guid: [u8; 16] = entry[..16].try_into().unwrap();
        let unique_guid: [u8; 16] = entry[16..32].try_into().unwrap();
        let first_lba = read_u64(entry, 32)?;
        let last_lba = read_u64(entry, 40)?;
        if unique_guid == [0; 16]
            || first_lba > last_lba
            || first_lba < header.first_usable_lba
            || last_lba > header.last_usable_lba
        {
            return Err("entri partisi GPT tidak valid");
        }
        partitions[index] = Some(Partition {
            index: index as u32 + 1,
            type_guid,
            unique_guid,
            first_lba,
            last_lba,
            attributes: read_u64(entry, 48)?,
        });
    }
    Ok(partitions)
}

pub fn largest_free_range(device: &dyn BlockDevice) -> Result<Option<(u64, u64)>, &'static str> {
    let header = read_header(device)?;
    let partitions = read_partition_entries(device, &header)?;
    let mut cursor = header.first_usable_lba;
    let mut best = None;
    let mut best_len = 0u64;
    let mut used = partitions
        .into_iter()
        .flatten()
        .collect::<alloc::vec::Vec<_>>();
    used.sort_by_key(|partition| partition.first_lba);
    for partition in used {
        if partition.first_lba > cursor {
            let length = partition.first_lba - cursor;
            if length > best_len {
                best_len = length;
                best = Some((cursor, partition.first_lba - 1));
            }
        }
        cursor = cursor.max(partition.last_lba.saturating_add(1));
    }
    if cursor <= header.last_usable_lba {
        let length = header.last_usable_lba - cursor + 1;
        if length > best_len {
            best = Some((cursor, header.last_usable_lba));
        }
    }
    Ok(best)
}

pub fn create_partition(
    device: &dyn BlockDevice,
    type_guid: [u8; 16],
    first_lba: u64,
    last_lba: u64,
) -> Result<u32, &'static str> {
    if first_lba > last_lba {
        return Err("rentang partisi tidak valid");
    }
    let header = read_header(device)?;
    if first_lba < header.first_usable_lba || last_lba > header.last_usable_lba {
        return Err("rentang partisi di luar area usable");
    }
    let partitions = read_partition_entries(device, &header)?;
    for partition in partitions.into_iter().flatten() {
        if first_lba <= partition.last_lba && last_lba >= partition.first_lba {
            return Err("rentang partisi bertabrakan");
        }
    }
    let entries = read_entries(device, &header)?;
    let mut table = entries;
    let mut slot = None;
    for index in 0..header.entry_count as usize {
        let offset = index * GPT_ENTRY_SIZE as usize;
        if table[offset..offset + 16] == [0; 16] {
            slot = Some(index);
            break;
        }
    }
    let slot = slot.ok_or("tabel partisi GPT penuh")?;
    let offset = slot * GPT_ENTRY_SIZE as usize;
    table[offset..offset + 16].copy_from_slice(&type_guid);
    let ticks = crate::timer::ticks();
    let mut unique_guid = [0; 16];
    unique_guid[..8].copy_from_slice(&ticks.to_le_bytes());
    unique_guid[8..].copy_from_slice(&crate::timer::ticks().to_le_bytes());
    table[offset + 16..offset + 32].copy_from_slice(&unique_guid);
    table[offset + 32..offset + 40].copy_from_slice(&first_lba.to_le_bytes());
    table[offset + 40..offset + 48].copy_from_slice(&last_lba.to_le_bytes());
    write_tables(device, &header, &table)?;
    Ok(slot as u32 + 1)
}

pub fn delete_partition(device: &dyn BlockDevice, index: u32) -> Result<(), &'static str> {
    let header = read_header(device)?;
    if index == 0 || index > header.entry_count {
        return Err("nomor partisi tidak valid");
    }
    let mut table = read_entries(device, &header)?;
    let offset = (index as usize - 1) * GPT_ENTRY_SIZE as usize;
    if table[offset..offset + 16] == [0; 16] {
        return Err("partisi tidak ditemukan");
    }
    table[offset..offset + GPT_ENTRY_SIZE as usize].fill(0);
    write_tables(device, &header, &table)
}

fn write_tables(
    device: &dyn BlockDevice,
    header: &GptHeader,
    table: &[u8; GPT_ENTRY_BYTES],
) -> Result<(), &'static str> {
    let table_sectors = GPT_ENTRY_BYTES.div_ceil(SECTOR_SIZE) as u64;
    let backup_entries_lba = header.backup_lba.checked_sub(table_sectors).ok_or("LBA tabel backup overflow")?;
    let entries_crc = crc32(&table[..GPT_ENTRY_BYTES]);
    for (entries_lba, current_lba, backup_lba) in [
        (header.entries_lba, 1, header.backup_lba),
        (backup_entries_lba, header.backup_lba, 1),
    ] {
        for sector_index in 0..table_sectors {
            let offset = sector_index as usize * SECTOR_SIZE;
            let mut sector = [0; SECTOR_SIZE];
            sector.copy_from_slice(&table[offset..offset + SECTOR_SIZE]);
            device.write_sector(entries_lba + sector_index, &sector)?;
        }
        let header_bytes =
            make_header(current_lba, backup_lba, header, entries_lba, entries_crc)?;
        device.write_sector(current_lba, &header_bytes)?;
    }
    Ok(())
}

fn make_header(
    current_lba: u64,
    backup_lba: u64,
    existing: &GptHeader,
    entries_lba: u64,
    entries_crc: u32,
) -> Result<[u8; SECTOR_SIZE], &'static str> {
    let mut sector = [0; SECTOR_SIZE];
    sector[..8].copy_from_slice(b"EFI PART");
    put_u32(&mut sector, 8, 0x0001_0000)?;
    put_u32(&mut sector, 12, GPT_HEADER_SIZE as u32)?;
    put_u64(&mut sector, 24, current_lba)?;
    put_u64(&mut sector, 32, backup_lba)?;
    put_u64(&mut sector, 40, existing.first_usable_lba)?;
    put_u64(&mut sector, 48, existing.last_usable_lba)?;
    sector[56..72].copy_from_slice(&existing.disk_guid);
    put_u64(&mut sector, 72, entries_lba)?;
    put_u32(&mut sector, 80, existing.entry_count)?;
    put_u32(&mut sector, 84, existing.entry_size)?;
    put_u32(&mut sector, 88, entries_crc)?;
    let checksum = crc32(&sector[..GPT_HEADER_SIZE]);
    put_u32(&mut sector, 16, checksum)?;
    Ok(sector)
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
    let disk_guid: [u8; 16] = sector[56..72].try_into().unwrap();
    let entries_lba = read_u64(&sector, 72)?;
    let entry_count = read_u32(&sector, 80)?;
    let entry_size = read_u32(&sector, 84)?;
    let entries_crc = read_u32(&sector, 88)?;
    let table_sectors = u64::from(entry_count)
        .checked_mul(u64::from(entry_size))
        .and_then(|bytes| bytes.checked_add(SECTOR_SIZE as u64 - 1))
        .map(|bytes| bytes / SECTOR_SIZE as u64)
        .ok_or("ukuran tabel GPT overflow")?;
    let entries_end = entries_lba
        .checked_add(table_sectors)
        .ok_or("rentang tabel GPT overflow")?;
    let backup_entries_lba = backup_lba
        .checked_sub(table_sectors)
        .ok_or("LBA tabel backup overflow")?;
    if backup_lba == 1
        || backup_lba >= device.sector_count()
        || first_usable_lba < 2
        || first_usable_lba > last_usable_lba
        || entries_lba < 2
        || entries_end > first_usable_lba
        || backup_entries_lba <= last_usable_lba
        || backup_lba != backup_entries_lba + table_sectors
        || entry_count == 0
        || entry_count > MAX_PARTITION_ENTRIES
        || entry_size != GPT_ENTRY_SIZE
    {
        return Err("parameter tabel GPT tidak didukung");
    }
    Ok(GptHeader {
        disk_guid,
        backup_lba,
        first_usable_lba,
        last_usable_lba,
        entries_lba,
        entry_count,
        entry_size,
        entries_crc,
    })
}

fn put_u32(bytes: &mut [u8], offset: usize, value: u32) -> Result<(), &'static str> {
    let end = offset.checked_add(4).ok_or("offset GPT overflow")?;
    let field = bytes.get_mut(offset..end).ok_or("field GPT terpotong")?;
    field.copy_from_slice(&value.to_le_bytes());
    Ok(())
}

fn put_u64(bytes: &mut [u8], offset: usize, value: u64) -> Result<(), &'static str> {
    let end = offset.checked_add(8).ok_or("offset GPT overflow")?;
    let field = bytes.get_mut(offset..end).ok_or("field GPT terpotong")?;
    field.copy_from_slice(&value.to_le_bytes());
    Ok(())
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
