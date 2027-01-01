//! Fixed-capacity MyOS filesystem with an optional GPT-backed persistent store.
use crate::{
    block::{self, BlockDevice, SECTOR_SIZE},
    gpt::{self, Partition},
    sync::IrqLock,
    vfs::{FileSystem, FsError},
};

pub const MAX_FILES: usize = 32;
const MAX_NAME_LEN: usize = 32;
pub const MAX_FILE_SIZE: usize = 4096;
const FILE_SECTORS: u64 = (MAX_FILE_SIZE / SECTOR_SIZE) as u64;
const RECORD_SIZE: usize = 64;
const METADATA_SECTORS: u64 = (MAX_FILES * RECORD_SIZE / SECTOR_SIZE) as u64;
const REQUIRED_SECTORS: u64 = 1 + METADATA_SECTORS + MAX_FILES as u64 * FILE_SECTORS;
const FILESYSTEM_MAGIC: &[u8; 8] = b"MYOSFS01";
const FILESYSTEM_VERSION: u32 = 1;
const SUPERBLOCK_CRC_OFFSET: usize = 36;

#[derive(Clone, Copy)]
struct File {
    name: [u8; MAX_NAME_LEN],
    name_len: usize,
    contents: [u8; MAX_FILE_SIZE],
    size: usize,
    used: bool,
}

impl File {
    const EMPTY: Self = Self {
        name: [0; MAX_NAME_LEN],
        name_len: 0,
        contents: [0; MAX_FILE_SIZE],
        size: 0,
        used: false,
    };

    fn matches(&self, name: &str) -> bool {
        self.used && &self.name[..self.name_len] == name.as_bytes()
    }

    fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..self.name_len])
            .expect("MyOSFS stores names copied from valid UTF-8 paths")
    }
}

struct FsState {
    files: [File; MAX_FILES],
    partition: Option<Partition>,
}

struct MyOsFs {
    state: IrqLock<FsState>,
}

impl MyOsFs {
    const fn new() -> Self {
        Self {
            state: IrqLock::new(FsState {
                files: [File::EMPTY; MAX_FILES],
                partition: None,
            }),
        }
    }
}

impl FileSystem for MyOsFs {
    fn read(&self, path: &str, output: &mut [u8]) -> Result<usize, FsError> {
        self.state.with(|state| {
            let Some(file) = state.files.iter().find(|file| file.matches(path)) else {
                return Err(FsError::NotFound);
            };
            if output.len() < file.size {
                return Err(FsError::BufferTooSmall);
            }
            output[..file.size].copy_from_slice(&file.contents[..file.size]);
            Ok(file.size)
        })
    }

    fn delete(&self, path: &str) -> Result<(), FsError> {
        self.state.with(|state| {
            let Some(index) = state.files.iter().position(|file| file.matches(path)) else {
                return Err(FsError::NotFound);
            };
            if let Some(partition) = state.partition {
                remove_disk_record(partition, index).map_err(|_| FsError::IoError)?;
            }
            state.files[index] = File::EMPTY;
            Ok(())
        })
    }

    fn write(&self, path: &str, contents: &[u8]) -> Result<(), FsError> {
        if !valid_name(path) {
            return Err(FsError::InvalidPath);
        }
        if contents.len() > MAX_FILE_SIZE {
            return Err(FsError::FileTooLarge);
        }

        self.state.with(|state| {
            let existing = state.files.iter().position(|file| file.matches(path));
            let available = state.files.iter().position(|file| !file.used);
            let index = existing.or(available).ok_or(FsError::NoSpace)?;
            let mut file = state.files[index];
            file.name.fill(0);
            file.name[..path.len()].copy_from_slice(path.as_bytes());
            file.name_len = path.len();
            file.contents.fill(0);
            file.contents[..contents.len()].copy_from_slice(contents);
            file.size = contents.len();
            file.used = true;
            if let Some(partition) = state.partition {
                write_disk_file(partition, index, &file).map_err(|_| FsError::IoError)?;
            }
            state.files[index] = file;
            Ok(())
        })
    }

    fn list(&self, visit: &mut dyn FnMut(&str, usize)) {
        self.state.with(|state| {
            for file in state.files.iter().filter(|file| file.used) {
                visit(file.name(), file.size);
            }
        });
    }
}

static ROOT: MyOsFs = MyOsFs::new();

pub fn root() -> &'static dyn FileSystem {
    &ROOT
}

pub fn is_persistent() -> bool {
    ROOT.state.with(|state| state.partition.is_some())
}

pub fn unmount_disk() {
    ROOT.state.with(|state| {
        state.partition = None;
        state.files = [File::EMPTY; MAX_FILES];
    });
}

pub fn usage() -> (usize, usize) {
    ROOT.state.with(|state| {
        state
            .files
            .iter()
            .filter(|file| file.used)
            .fold((0usize, 0usize), |(count, bytes), file| {
                (count + 1, bytes.saturating_add(file.size))
            })
    })
}

pub fn mount_disk() -> Result<(), &'static str> {
    let device = block::device().ok_or("tidak ada block device")?;
    let partition = gpt::find_myosfs(device)?.ok_or("partisi GPT MyOSFS tidak ditemukan")?;
    let partition_sectors = partition
        .last_lba
        .checked_sub(partition.first_lba)
        .and_then(|count| count.checked_add(1))
        .ok_or("rentang partisi MyOSFS overflow")?;
    if partition_sectors < REQUIRED_SECTORS {
        return Err("partisi MyOSFS terlalu kecil");
    }

    let mut superblock = [0; SECTOR_SIZE];
    device.read_sector(partition.first_lba, &mut superblock)?;
    validate_superblock(&mut superblock, partition_sectors)?;

    ROOT.state.with(|state| {
        state.files.fill(File::EMPTY);
        state.partition = None;
        let result = load_disk_files(device, partition, &mut state.files);
        if result.is_ok() {
            state.partition = Some(partition);
        } else {
            state.files.fill(File::EMPTY);
        }
        result
    })
}

pub fn format_disk(partition: Partition) -> Result<(), &'static str> {
    let device = block::device().ok_or("tidak ada block device")?;
    let partition_sectors = partition
        .last_lba
        .checked_sub(partition.first_lba)
        .and_then(|count| count.checked_add(1))
        .ok_or("rentang partisi MyOSFS overflow")?;
    let partition_end = partition
        .last_lba
        .checked_add(1)
        .ok_or("akhir partisi MyOSFS overflow")?;
    if partition.first_lba == 0
        || partition_end > device.sector_count()
        || partition_sectors < REQUIRED_SECTORS
    {
        return Err("partisi tidak valid atau terlalu kecil untuk MyOSFS");
    }

    let mut sector = [0; SECTOR_SIZE];
    device.write_sector(partition.first_lba, &sector)?;
    for index in 0..METADATA_SECTORS {
        device.write_sector(partition.first_lba + 1 + index, &sector)?;
    }
    sector[..8].copy_from_slice(FILESYSTEM_MAGIC);
    put_u32(&mut sector, 8, FILESYSTEM_VERSION);
    put_u32(&mut sector, 12, 40);
    put_u64(&mut sector, 16, partition_sectors);
    put_u32(&mut sector, 24, MAX_FILES as u32);
    put_u32(&mut sector, 28, MAX_FILE_SIZE as u32);
    put_u32(&mut sector, 32, METADATA_SECTORS as u32);
    put_u32(&mut sector, SUPERBLOCK_CRC_OFFSET, 0);
    let checksum = crc32(&sector[..40]);
    put_u32(&mut sector, SUPERBLOCK_CRC_OFFSET, checksum);
    device.write_sector(partition.first_lba, &sector)?;

    ROOT.state.with(|state| {
        state.files.fill(File::EMPTY);
        state.partition = Some(partition);
    });
    Ok(())
}

fn load_disk_files(
    device: &dyn BlockDevice,
    partition: Partition,
    files: &mut [File; MAX_FILES],
) -> Result<(), &'static str> {
    let mut directory_sector = [0; SECTOR_SIZE];
    let mut cached_index = u64::MAX;
    for index in 0..MAX_FILES {
        let sector_index = (index * RECORD_SIZE / SECTOR_SIZE) as u64;
        if sector_index != cached_index {
            device.read_sector(
                partition.first_lba + 1 + sector_index,
                &mut directory_sector,
            )?;
            cached_index = sector_index;
        }
        let offset = index * RECORD_SIZE % SECTOR_SIZE;
        let record = &directory_sector[offset..offset + RECORD_SIZE];
        match record[0] {
            0 => continue,
            1 => {}
            _ => return Err("record MyOSFS memiliki flag tidak valid"),
        }
        let name_len = usize::from(record[1]);
        let size = read_u32(record, 4)? as usize;
        if name_len == 0 || name_len > MAX_NAME_LEN || size > MAX_FILE_SIZE {
            return Err("metadata MyOSFS tidak valid");
        }
        let name = core::str::from_utf8(&record[8..8 + name_len])
            .map_err(|_| "nama MyOSFS bukan UTF-8")?;
        if !valid_name(name) || files[..index].iter().any(|previous| previous.matches(name)) {
            return Err("nama MyOSFS tidak valid atau duplikat");
        }

        let file = &mut files[index];
        file.name[..name_len].copy_from_slice(name.as_bytes());
        file.name_len = name_len;
        file.size = size;
        file.used = true;
        let data_start = data_lba(partition, index);
        let mut remaining = size;
        let mut checksum = Crc32::new();
        for sector_index in 0..FILE_SECTORS {
            if remaining == 0 {
                break;
            }
            let mut data_sector = [0; SECTOR_SIZE];
            device.read_sector(data_start + sector_index, &mut data_sector)?;
            let length = remaining.min(SECTOR_SIZE);
            let offset = sector_index as usize * SECTOR_SIZE;
            file.contents[offset..offset + length].copy_from_slice(&data_sector[..length]);
            checksum.update(&data_sector[..length]);
            remaining -= length;
        }
        if checksum.finish() != read_u32(record, 40)? {
            return Err("checksum isi berkas MyOSFS tidak cocok");
        }
    }
    Ok(())
}

fn validate_superblock(
    sector: &mut [u8; SECTOR_SIZE],
    partition_sectors: u64,
) -> Result<(), &'static str> {
    if &sector[..8] != FILESYSTEM_MAGIC
        || read_u32(sector, 8)? != FILESYSTEM_VERSION
        || read_u32(sector, 12)? != 40
        || read_u64(sector, 16)? != partition_sectors
        || read_u32(sector, 24)? != MAX_FILES as u32
        || read_u32(sector, 28)? != MAX_FILE_SIZE as u32
        || read_u32(sector, 32)? != METADATA_SECTORS as u32
    {
        return Err("partisi belum diformat dengan MyOSFS");
    }
    let expected = read_u32(sector, SUPERBLOCK_CRC_OFFSET)?;
    put_u32(sector, SUPERBLOCK_CRC_OFFSET, 0);
    if crc32(&sector[..40]) != expected {
        return Err("checksum superblock MyOSFS tidak cocok");
    }
    Ok(())
}

fn write_disk_file(partition: Partition, index: usize, file: &File) -> Result<(), &'static str> {
    let device = block::device().ok_or("block device tidak tersedia")?;
    let data_start = data_lba(partition, index);
    let mut remaining = file.size;
    for sector_index in 0..FILE_SECTORS {
        if remaining == 0 {
            break;
        }
        let mut sector = [0; SECTOR_SIZE];
        let length = remaining.min(SECTOR_SIZE);
        let offset = sector_index as usize * SECTOR_SIZE;
        sector[..length].copy_from_slice(&file.contents[offset..offset + length]);
        device.write_sector(data_start + sector_index, &sector)?;
        remaining -= length;
    }
    write_disk_record(partition, index, Some(file))
}

fn remove_disk_record(partition: Partition, index: usize) -> Result<(), &'static str> {
    write_disk_record(partition, index, None)
}

fn write_disk_record(
    partition: Partition,
    index: usize,
    file: Option<&File>,
) -> Result<(), &'static str> {
    let device = block::device().ok_or("block device tidak tersedia")?;
    let sector_lba = partition.first_lba + 1 + (index * RECORD_SIZE / SECTOR_SIZE) as u64;
    let offset = index * RECORD_SIZE % SECTOR_SIZE;
    let mut sector = [0; SECTOR_SIZE];
    device.read_sector(sector_lba, &mut sector)?;
    let record = &mut sector[offset..offset + RECORD_SIZE];
    record.fill(0);
    if let Some(file) = file {
        record[0] = 1;
        record[1] = file.name_len as u8;
        put_u32(record, 4, file.size as u32);
        record[8..8 + file.name_len].copy_from_slice(&file.name[..file.name_len]);
        put_u32(record, 40, crc32(&file.contents[..file.size]));
    }
    device.write_sector(sector_lba, &sector)
}

fn data_lba(partition: Partition, index: usize) -> u64 {
    partition.first_lba + 1 + METADATA_SECTORS + index as u64 * FILE_SECTORS
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME_LEN
        && name != "."
        && name != ".."
        && !name.bytes().any(|byte| byte == b'/' || byte == 0)
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, &'static str> {
    let end = offset.checked_add(4).ok_or("offset MyOSFS overflow")?;
    let field = bytes.get(offset..end).ok_or("metadata MyOSFS terpotong")?;
    Ok(u32::from_le_bytes(field.try_into().unwrap()))
}

fn read_u64(bytes: &[u8], offset: usize) -> Result<u64, &'static str> {
    let end = offset.checked_add(8).ok_or("offset MyOSFS overflow")?;
    let field = bytes.get(offset..end).ok_or("metadata MyOSFS terpotong")?;
    Ok(u64::from_le_bytes(field.try_into().unwrap()))
}

fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u64(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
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
