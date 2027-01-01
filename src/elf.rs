//! Bounded ELF64 ET_EXEC loader for embedded Ring 3 programs.
use crate::vmm;

const ELF_HEADER_SIZE: usize = 64;
const PROGRAM_HEADER_SIZE: usize = 56;
const MAX_PROGRAM_HEADERS: usize = 16;
const MAX_IMAGE_BYTES: usize = 1024 * 1024;
const PAGE_SIZE: u64 = 4096;
const USER_ADDRESS_MIN: u64 = 0x4000_0000;
const USER_ADDRESS_MAX: u64 = 0x8000_0000;
const USER_STACK_PAGES: u64 = 8;
const USER_STACK_BASE: u64 = USER_ADDRESS_MAX - USER_STACK_PAGES * PAGE_SIZE;
const ELFCLASS64: u8 = 2;
const ELFDATA2LSB: u8 = 1;
const EV_CURRENT: u8 = 1;
const ET_EXEC: u16 = 2;
const EM_X86_64: u16 = 62;
const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
const PT_INTERP: u32 = 3;
const PF_X: u32 = 1;
const PF_W: u32 = 2;

#[derive(Clone, Copy)]
struct LoadSegment {
    file_offset: usize,
    file_size: usize,
    virtual_address: u64,
    page_start: u64,
    page_size: usize,
    flags: u32,
}

impl LoadSegment {
    const EMPTY: Self = Self {
        file_offset: 0,
        file_size: 0,
        virtual_address: 0,
        page_start: 0,
        page_size: 0,
        flags: 0,
    };
}

#[derive(Clone, Copy)]
pub struct LoadedImage {
    pub entry: u64,
    pub stack_pointer: u64,
    pub memory_bytes: usize,
}

pub fn load(image: &[u8]) -> Result<LoadedImage, &'static str> {
    if image.len() < ELF_HEADER_SIZE || image.len() > MAX_IMAGE_BYTES {
        return Err("ukuran ELF di luar batas");
    }
    if image.get(..4) != Some(b"\x7FELF")
        || image[4] != ELFCLASS64
        || image[5] != ELFDATA2LSB
        || image[6] != EV_CURRENT
    {
        return Err("identitas ELF64 little-endian tidak valid");
    }
    if read_u16(image, 16)? != ET_EXEC
        || read_u16(image, 18)? != EM_X86_64
        || read_u32(image, 20)? != u32::from(EV_CURRENT)
        || read_u16(image, 52)? as usize != ELF_HEADER_SIZE
    {
        return Err("header bukan ELF64 x86_64 ET_EXEC");
    }

    let entry = read_u64(image, 24)?;
    let program_header_offset = usize::try_from(read_u64(image, 32)?)
        .map_err(|_| "offset program header ELF terlalu besar")?;
    let program_header_entry_size = read_u16(image, 54)? as usize;
    let program_header_count = read_u16(image, 56)? as usize;
    if program_header_entry_size != PROGRAM_HEADER_SIZE
        || program_header_count == 0
        || program_header_count > MAX_PROGRAM_HEADERS
    {
        return Err("tabel program header ELF tidak didukung");
    }
    let table_size = program_header_entry_size
        .checked_mul(program_header_count)
        .ok_or("ukuran program header ELF overflow")?;
    let table_end = program_header_offset
        .checked_add(table_size)
        .ok_or("rentang program header ELF overflow")?;
    if program_header_offset < ELF_HEADER_SIZE || table_end > image.len() {
        return Err("program header ELF berada di luar image");
    }

    let mut segments = [LoadSegment::EMPTY; MAX_PROGRAM_HEADERS];
    let mut segment_count = 0;
    let mut total_mapped = 0usize;
    let mut entry_is_executable = false;
    for index in 0..program_header_count {
        let offset = program_header_offset + index * program_header_entry_size;
        let kind = read_u32(image, offset)?;
        if kind == PT_DYNAMIC || kind == PT_INTERP {
            return Err("ELF dinamis dan interpreter belum didukung");
        }
        if kind != PT_LOAD {
            continue;
        }

        let flags = read_u32(image, offset + 4)?;
        if flags & !7 != 0 || flags & (PF_W | PF_X) == (PF_W | PF_X) {
            return Err("flag segmen ELF tidak didukung atau melanggar W^X");
        }
        let file_offset = usize::try_from(read_u64(image, offset + 8)?)
            .map_err(|_| "offset segmen ELF terlalu besar")?;
        let virtual_address = read_u64(image, offset + 16)?;
        let file_size = usize::try_from(read_u64(image, offset + 32)?)
            .map_err(|_| "ukuran file segmen ELF terlalu besar")?;
        let memory_size = usize::try_from(read_u64(image, offset + 40)?)
            .map_err(|_| "ukuran memori segmen ELF terlalu besar")?;
        let alignment = read_u64(image, offset + 48)?;
        if memory_size == 0 {
            if file_size == 0 {
                continue;
            }
            return Err("ukuran segmen ELF tidak valid");
        }
        if file_size > memory_size {
            return Err("ukuran segmen ELF tidak valid");
        }
        if alignment > 1
            && (!alignment.is_power_of_two()
                || file_offset as u64 % alignment != virtual_address % alignment)
        {
            return Err("alignment segmen ELF tidak valid");
        }
        let file_end = file_offset
            .checked_add(file_size)
            .ok_or("rentang file segmen ELF overflow")?;
        if file_end > image.len() {
            return Err("segmen ELF melampaui image");
        }
        let memory_end = virtual_address
            .checked_add(memory_size as u64)
            .ok_or("rentang memori segmen ELF overflow")?;
        if virtual_address < USER_ADDRESS_MIN || memory_end > USER_STACK_BASE {
            return Err("segmen ELF berada di luar rentang userspace yang diizinkan");
        }

        let page_start = virtual_address & !(PAGE_SIZE - 1);
        let page_end = memory_end
            .checked_add(PAGE_SIZE - 1)
            .ok_or("rentang halaman segmen ELF overflow")?
            & !(PAGE_SIZE - 1);
        let page_size = usize::try_from(page_end - page_start)
            .map_err(|_| "ukuran halaman segmen ELF terlalu besar")?;
        total_mapped = total_mapped
            .checked_add(page_size)
            .ok_or("ukuran total segmen ELF overflow")?;
        if total_mapped > MAX_IMAGE_BYTES {
            return Err("ukuran total segmen ELF melampaui batas");
        }
        if segments[..segment_count].iter().any(|previous| {
            page_start < previous.page_start + previous.page_size as u64
                && previous.page_start < page_end
        }) {
            return Err("segmen ELF berbagi halaman virtual");
        }
        if flags & PF_X != 0 && entry >= virtual_address && entry < memory_end {
            entry_is_executable = true;
        }
        segments[segment_count] = LoadSegment {
            file_offset,
            file_size,
            virtual_address,
            page_start,
            page_size,
            flags,
        };
        segment_count += 1;
    }
    if segment_count == 0 || !entry_is_executable {
        return Err("entry ELF tidak berada di segmen executable");
    }

    for segment in &segments[..segment_count] {
        vmm::map_user_range(segment.page_start, segment.page_size, true, false)?;
        if segment.file_size != 0 {
            let file_end = segment.file_offset + segment.file_size;
            vmm::copy_to_user(
                segment.virtual_address,
                &image[segment.file_offset..file_end],
            )?;
        }
        for page in 0..segment.page_size / PAGE_SIZE as usize {
            vmm::protect_user_page(
                segment.page_start + page as u64 * PAGE_SIZE,
                segment.flags & PF_W != 0,
                segment.flags & PF_X != 0,
            )?;
        }
    }
    vmm::map_user_range(
        USER_STACK_BASE,
        (USER_STACK_PAGES * PAGE_SIZE) as usize,
        true,
        false,
    )?;

    Ok(LoadedImage {
        entry,
        stack_pointer: USER_ADDRESS_MAX,
        memory_bytes: total_mapped.saturating_add((USER_STACK_PAGES * PAGE_SIZE) as usize),
    })
}

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16, &'static str> {
    let end = offset.checked_add(2).ok_or("offset ELF overflow")?;
    let value = bytes.get(offset..end).ok_or("field ELF terpotong")?;
    Ok(u16::from_le_bytes([value[0], value[1]]))
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, &'static str> {
    let end = offset.checked_add(4).ok_or("offset ELF overflow")?;
    let value = bytes.get(offset..end).ok_or("field ELF terpotong")?;
    Ok(u32::from_le_bytes([value[0], value[1], value[2], value[3]]))
}

fn read_u64(bytes: &[u8], offset: usize) -> Result<u64, &'static str> {
    let end = offset.checked_add(8).ok_or("offset ELF overflow")?;
    let value = bytes.get(offset..end).ok_or("field ELF terpotong")?;
    Ok(u64::from_le_bytes([
        value[0], value[1], value[2], value[3], value[4], value[5], value[6], value[7],
    ]))
}
