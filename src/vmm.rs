//! Pengelolaan page table x86_64 dan pemetaan halaman 4 KiB.
use crate::{pmm, sync::IrqLock};
use core::arch::{asm, x86_64::__cpuid};
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};

const PAGE_SIZE: u64 = 4096;
const PRESENT: u64 = 1;
const WRITABLE: u64 = 1 << 1;
const USER_ACCESS: u64 = 1 << 2;
const WRITE_THROUGH: u64 = 1 << 3;
const CACHE_DISABLE: u64 = 1 << 4;
const HUGE_PAGE: u64 = 1 << 7;
const NO_EXECUTE: u64 = 1 << 63;
const ADDRESS_MASK: u64 = 0x000F_FFFF_FFFF_F000;
const DIRECT_MAP_LIMIT: u64 = 1 << 30;
const PHYSICAL_LIMIT: u64 = 1 << 52;
const USER_ADDRESS_MIN: u64 = 0x4000_0000;
const USER_ADDRESS_MAX: u64 = 0x8000_0000;

static PAGE_TABLE_LOCK: IrqLock<()> = IrqLock::new(());
static NX_ENABLED: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy)]
pub struct AddressSpace {
    root: u64,
    user_pdpt: u64,
}

pub fn address_space_root(address_space: &AddressSpace) -> u64 {
    address_space.root
}

pub fn enable_nx() -> bool {
    let max_extended = __cpuid(0x8000_0000).eax;
    if max_extended < 0x8000_0001 || __cpuid(0x8000_0001).edx & (1 << 20) == 0 {
        return false;
    }

    unsafe {
        let mut low: u32;
        let high: u32;
        asm!(
            "rdmsr",
            in("ecx") 0xC000_0080u32,
            out("eax") low,
            out("edx") high,
            options(nostack, preserves_flags)
        );
        low |= 1 << 11;
        asm!(
            "wrmsr",
            in("ecx") 0xC000_0080u32,
            in("eax") low,
            in("edx") high,
            options(nostack, preserves_flags)
        );
    }
    NX_ENABLED.store(true, Ordering::Release);
    true
}

pub fn map_range(virtual_start: u64, size: usize) -> Result<(), &'static str> {
    let page_count = validate_range(virtual_start, size)?;
    let mut mapped = 0;
    for page in 0..page_count {
        let address = virtual_start + page as u64 * PAGE_SIZE;
        let Some(frame) = pmm::alloc_frame() else {
            rollback(virtual_start, mapped);
            return Err("frame fisik habis");
        };
        if let Err(error) = map_frame(address, frame, PRESENT | WRITABLE) {
            pmm::free_frame(frame);
            rollback(virtual_start, mapped);
            return Err(error);
        }
        mapped += 1;
    }
    Ok(())
}

pub fn create_address_space() -> Result<AddressSpace, &'static str> {
    let Some(root) = pmm::alloc_frame() else {
        return Err("frame page table root habis");
    };
    let Some(user_pdpt) = pmm::alloc_frame() else {
        pmm::free_frame(root);
        return Err("frame page table userspace habis");
    };

    let result = PAGE_TABLE_LOCK.with(|_| {
        // SAFETY: frames are newly allocated, zeroed, and identity-mapped.
        unsafe {
            ptr::write_bytes(root as *mut u8, 0, PAGE_SIZE as usize);
            ptr::write_bytes(user_pdpt as *mut u8, 0, PAGE_SIZE as usize);
            let kernel_root = read_cr3() & ADDRESS_MASK;
            if kernel_root >= DIRECT_MAP_LIMIT {
                return Err("page table root di luar identity map 1 GiB");
            }
            let kernel_pdpt_entry = read_entry(kernel_root, 0);
            if kernel_pdpt_entry & PRESENT == 0 {
                return Err("identity map kernel tidak ditemukan");
            }
            ptr::copy_nonoverlapping(
                kernel_root as *const u64,
                root as *mut u64,
                (PAGE_SIZE / 8) as usize,
            );
            ptr::write_volatile((root as *mut u64).add(0), user_pdpt | PRESENT | WRITABLE);
            ptr::write_volatile(
                (user_pdpt as *mut u64).add(0),
                read_entry(kernel_pdpt_entry & ADDRESS_MASK, 0),
            );
            Ok(())
        }
    });
    if let Err(error) = result {
        pmm::free_frame(user_pdpt);
        pmm::free_frame(root);
        return Err(error);
    }
    Ok(AddressSpace { root, user_pdpt })
}

pub fn activate_address_space(address_space: &AddressSpace) -> u64 {
    PAGE_TABLE_LOCK.with(|_| {
        let previous = read_cr3() & ADDRESS_MASK;
        unsafe {
            asm!(
                "mov cr3, {}",
                in(reg) address_space.root,
                options(nostack, preserves_flags)
            );
        }
        previous
    })
}

pub fn restore_address_space(root: u64) {
    PAGE_TABLE_LOCK.with(|_| unsafe {
        asm!("mov cr3, {}", in(reg) root, options(nostack, preserves_flags));
    });
}

pub fn destroy_address_space(address_space: AddressSpace) -> Result<(), &'static str> {
    if read_cr3() & ADDRESS_MASK == address_space.root {
        return Err("tidak dapat menghancurkan address space yang aktif");
    }
    PAGE_TABLE_LOCK.with(|_| {
        // User mappings are confined to PDPT slot 1 (1-2 GiB).
        unsafe {
            let pdpt_entry = read_entry(address_space.user_pdpt, 1);
            if pdpt_entry & PRESENT != 0 {
                if pdpt_entry & HUGE_PAGE != 0 {
                    return Err("pemetaan userspace halaman besar tidak didukung");
                }
                let pd = pdpt_entry & ADDRESS_MASK;
                if pd >= DIRECT_MAP_LIMIT {
                    return Err("page directory userspace di luar identity map");
                }
                for directory_index in 0..512 {
                    let pde = read_entry(pd, directory_index);
                    if pde & PRESENT == 0 {
                        continue;
                    }
                    if pde & HUGE_PAGE != 0 {
                        return Err("pemetaan userspace halaman besar tidak didukung");
                    }
                    let pt = pde & ADDRESS_MASK;
                    if pt >= DIRECT_MAP_LIMIT {
                        return Err("page table userspace di luar identity map");
                    }
                    for table_index in 0..512 {
                        let pte = read_entry(pt, table_index);
                        if pte & PRESENT != 0 {
                            if pte & USER_ACCESS == 0 {
                                return Err("pemetaan non-userspace di address space");
                            }
                            pmm::free_frame(pte & ADDRESS_MASK);
                        }
                    }
                    pmm::free_frame(pt);
                }
                pmm::free_frame(pd);
            }
            pmm::free_frame(address_space.user_pdpt);
            pmm::free_frame(address_space.root);
            Ok(())
        }
    })
}

pub fn map_user_range(
    virtual_start: u64,
    size: usize,
    writable: bool,
    executable: bool,
) -> Result<(), &'static str> {
    let page_count = validate_range(virtual_start, size)?;
    let Some(virtual_end) = virtual_start.checked_add(size as u64) else {
        return Err("rentang userspace overflow");
    };
    if virtual_start < USER_ADDRESS_MIN || virtual_end > USER_ADDRESS_MAX {
        return Err("pemetaan userspace di luar rentang yang diizinkan");
    }
    if !executable && !NX_ENABLED.load(Ordering::Acquire) {
        return Err("CPU tidak mendukung pemetaan non-executable");
    }

    let mut flags = PRESENT | USER_ACCESS;
    if writable {
        flags |= WRITABLE;
    }
    if !executable {
        flags |= NO_EXECUTE;
    }

    let mut mapped = 0;
    for page in 0..page_count {
        let address = virtual_start + page as u64 * PAGE_SIZE;
        let Some(frame) = pmm::alloc_frame() else {
            rollback(virtual_start, mapped);
            return Err("frame fisik userspace habis");
        };
        // SAFETY: PMM returns a free frame inside the identity-mapped first GiB.
        unsafe { ptr::write_bytes(frame as *mut u8, 0, PAGE_SIZE as usize) };
        if let Err(error) = map_frame(address, frame, flags) {
            pmm::free_frame(frame);
            rollback(virtual_start, mapped);
            return Err(error);
        }
        mapped += 1;
    }
    Ok(())
}

pub fn protect_user_page(
    virtual_address: u64,
    writable: bool,
    executable: bool,
) -> Result<(), &'static str> {
    if virtual_address % PAGE_SIZE != 0
        || !(USER_ADDRESS_MIN..USER_ADDRESS_MAX).contains(&virtual_address)
    {
        return Err("alamat userspace tidak valid");
    }
    if !executable && !NX_ENABLED.load(Ordering::Acquire) {
        return Err("CPU tidak mendukung pemetaan non-executable");
    }
    PAGE_TABLE_LOCK.with(|_| {
        // SAFETY: page tables are locked, and the address is restricted to user space.
        unsafe {
            let pte = leaf_entry(virtual_address, false, false)?;
            let mut entry = ptr::read_volatile(pte);
            if entry & (PRESENT | USER_ACCESS) != (PRESENT | USER_ACCESS) {
                return Err("halaman userspace tidak ditemukan");
            }
            if writable {
                entry |= WRITABLE;
            } else {
                entry &= !WRITABLE;
            }
            if executable {
                entry &= !NO_EXECUTE;
            } else {
                entry |= NO_EXECUTE;
            }
            ptr::write_volatile(pte, entry);
            asm!(
                "invlpg [{}]",
                in(reg) virtual_address,
                options(nostack, preserves_flags)
            );
            Ok(())
        }
    })
}

pub fn copy_to_user(virtual_address: u64, input: &[u8]) -> Result<(), &'static str> {
    validate_user_buffer(virtual_address, input.len())?;
    let mut copied = 0;
    while copied < input.len() {
        let address = virtual_address + copied as u64;
        let physical =
            translate_user(address, true).ok_or("userspace tujuan tidak dapat ditulis")?;
        let page_offset = (address % PAGE_SIZE) as usize;
        let length = (PAGE_SIZE as usize - page_offset).min(input.len() - copied);
        // SAFETY: user mapping was checked and physical frames are identity-mapped.
        unsafe {
            ptr::copy_nonoverlapping(input.as_ptr().add(copied), physical as *mut u8, length);
        }
        copied += length;
    }
    Ok(())
}

pub fn copy_from_user(virtual_address: u64, output: &mut [u8]) -> Result<(), &'static str> {
    validate_user_buffer(virtual_address, output.len())?;
    let mut copied = 0;
    while copied < output.len() {
        let address = virtual_address + copied as u64;
        let physical = translate_user(address, false)
            .ok_or("buffer userspace tidak dipetakan atau izin tidak cukup")?;
        let page_offset = (address % PAGE_SIZE) as usize;
        let length = (PAGE_SIZE as usize - page_offset).min(output.len() - copied);
        // SAFETY: user mapping was checked and physical frames are identity-mapped.
        unsafe {
            let user_mapping = physical as *const u8;
            ptr::copy_nonoverlapping(user_mapping, output.as_mut_ptr().add(copied), length);
        }
        copied += length;
    }
    Ok(())
}

fn validate_user_buffer(virtual_address: u64, length: usize) -> Result<(), &'static str> {
    if length == 0 {
        return Ok(());
    }
    let Some(last_address) = virtual_address.checked_add(length as u64 - 1) else {
        return Err("rentang buffer userspace overflow");
    };
    if virtual_address < USER_ADDRESS_MIN || last_address >= USER_ADDRESS_MAX {
        return Err("buffer berada di luar rentang userspace");
    }
    Ok(())
}

pub fn map_mmio_range(
    virtual_start: u64,
    physical_start: u64,
    size: usize,
) -> Result<(), &'static str> {
    let page_count = validate_range(virtual_start, size)?;
    if physical_start % PAGE_SIZE != 0 {
        return Err("alamat fisik MMIO tidak sejajar halaman");
    }
    let Some(physical_end) = physical_start.checked_add(size as u64) else {
        return Err("rentang MMIO overflow");
    };
    if physical_end > PHYSICAL_LIMIT {
        return Err("rentang MMIO melampaui batas alamat fisik");
    }

    for page in 0..page_count {
        let virtual_address = virtual_start + page as u64 * PAGE_SIZE;
        let physical_address = physical_start + page as u64 * PAGE_SIZE;
        if let Err(error) = map_frame(
            virtual_address,
            physical_address,
            PRESENT | WRITABLE | WRITE_THROUGH | CACHE_DISABLE,
        ) {
            for rollback_page in 0..page {
                let address = virtual_start + rollback_page as u64 * PAGE_SIZE;
                if clear_mapping(address).is_err() {
                    panic!("VMM gagal membersihkan pemetaan MMIO parsial");
                }
            }
            return Err(error);
        }
    }
    Ok(())
}

pub fn translate(virtual_address: u64) -> Option<u64> {
    if !is_canonical(virtual_address) {
        return None;
    }
    PAGE_TABLE_LOCK.with(|_| {
        // SAFETY: page table root dan seluruh tabel yang dibuat VMM berada di identity map.
        unsafe {
            let root = read_cr3() & ADDRESS_MASK;
            if root >= DIRECT_MAP_LIMIT {
                return None;
            }
            let pml4e = read_entry(root, index(virtual_address, 39));
            if pml4e & PRESENT == 0 {
                return None;
            }
            let pdpt = pml4e & ADDRESS_MASK;
            if pdpt >= DIRECT_MAP_LIMIT {
                return None;
            }
            let pdpte = read_entry(pdpt, index(virtual_address, 30));
            if pdpte & PRESENT == 0 {
                return None;
            }
            if pdpte & HUGE_PAGE != 0 {
                return Some((pdpte & 0x000F_FFFF_C000_0000) | (virtual_address & 0x3FFF_FFFF));
            }
            let pd = pdpte & ADDRESS_MASK;
            if pd >= DIRECT_MAP_LIMIT {
                return None;
            }
            let pde = read_entry(pd, index(virtual_address, 21));
            if pde & PRESENT == 0 {
                return None;
            }
            if pde & HUGE_PAGE != 0 {
                return Some((pde & 0x000F_FFFF_FFE0_0000) | (virtual_address & 0x1F_FFFF));
            }
            let pt = pde & ADDRESS_MASK;
            if pt >= DIRECT_MAP_LIMIT {
                return None;
            }
            let pte = read_entry(pt, index(virtual_address, 12));
            if pte & PRESENT == 0 {
                None
            } else {
                Some((pte & ADDRESS_MASK) | (virtual_address & 0xFFF))
            }
        }
    })
}

fn map_frame(virtual_address: u64, physical_address: u64, flags: u64) -> Result<(), &'static str> {
    PAGE_TABLE_LOCK.with(|_| {
        // SAFETY: tabel diakses eksklusif, berada dalam identity map, dan alamat sudah tervalidasi.
        unsafe {
            let pte = leaf_entry(virtual_address, true, flags & USER_ACCESS != 0)?;
            if ptr::read_volatile(pte) & PRESENT != 0 {
                return Err("alamat virtual sudah dipetakan");
            }
            ptr::write_volatile(pte, physical_address | flags);
            asm!("invlpg [{}]", in(reg) virtual_address, options(nostack, preserves_flags));
        }
        Ok(())
    })
}

fn unmap_frame(virtual_address: u64) -> Result<(), &'static str> {
    let physical_address = clear_mapping(virtual_address)?;
    pmm::free_frame(physical_address);
    Ok(())
}

fn clear_mapping(virtual_address: u64) -> Result<u64, &'static str> {
    let physical_address = PAGE_TABLE_LOCK.with(|_| {
        // SAFETY: tabel diakses eksklusif dan seluruh tabel VMM berada dalam identity map.
        unsafe {
            let pte = leaf_entry(virtual_address, false, false)?;
            let entry = ptr::read_volatile(pte);
            if entry & PRESENT == 0 {
                return Err("halaman yang dibatalkan tidak dipetakan");
            }
            ptr::write_volatile(pte, 0);
            asm!("invlpg [{}]", in(reg) virtual_address, options(nostack, preserves_flags));
            Ok(entry & ADDRESS_MASK)
        }
    })?;
    Ok(physical_address)
}

fn rollback(virtual_start: u64, mapped: usize) {
    for page in 0..mapped {
        let address = virtual_start + page as u64 * PAGE_SIZE;
        if unmap_frame(address).is_err() {
            panic!("VMM gagal membersihkan pemetaan parsial");
        }
    }
}

unsafe fn leaf_entry(
    virtual_address: u64,
    create: bool,
    user_access: bool,
) -> Result<*mut u64, &'static str> {
    // SAFETY: pembacaan CR3 dilakukan dalam mode kernel.
    let root = read_cr3() & ADDRESS_MASK;
    if root >= DIRECT_MAP_LIMIT {
        return Err("page table root di luar identity map 1 GiB");
    }

    let indices = [
        index(virtual_address, 39),
        index(virtual_address, 30),
        index(virtual_address, 21),
        index(virtual_address, 12),
    ];
    let mut table = root;
    for (level, &slot) in indices[..3].iter().enumerate() {
        // SAFETY: `table` menunjuk page table yang terpetakan secara identity.
        let entry_ptr = unsafe { (table as *mut u64).add(slot) };
        let mut entry = unsafe { ptr::read_volatile(entry_ptr) };
        if entry & PRESENT == 0 {
            if !create {
                return Err("pemetaan tidak ditemukan");
            }
            let Some(next_table) = pmm::alloc_frame() else {
                return Err("frame page table habis");
            };
            // SAFETY: frame baru dialokasikan dan berada dalam identity map.
            unsafe {
                ptr::write_bytes(next_table as *mut u8, 0, PAGE_SIZE as usize);
                ptr::write_volatile(entry_ptr, next_table | PRESENT | WRITABLE);
            }
            entry = next_table | PRESENT | WRITABLE;
        } else if level > 0 && entry & HUGE_PAGE != 0 {
            return Err("tidak dapat mengganti pemetaan halaman besar");
        }
        if user_access {
            entry |= USER_ACCESS;
            // SAFETY: this page-table entry is exclusively accessed under PAGE_TABLE_LOCK.
            unsafe { ptr::write_volatile(entry_ptr, entry) };
        }
        table = entry & ADDRESS_MASK;
        if table >= DIRECT_MAP_LIMIT {
            return Err("page table berada di luar identity map 1 GiB");
        }
    }
    // SAFETY: `table` adalah page table leaf yang dapat diakses melalui identity map.
    Ok(unsafe { (table as *mut u64).add(indices[3]) })
}

fn translate_user(virtual_address: u64, writable: bool) -> Option<u64> {
    if !(USER_ADDRESS_MIN..USER_ADDRESS_MAX).contains(&virtual_address) {
        return None;
    }
    PAGE_TABLE_LOCK.with(|_| {
        // SAFETY: page-table reads are serialized and all tables are inside the direct map.
        unsafe {
            let root = read_cr3() & ADDRESS_MASK;
            if root >= DIRECT_MAP_LIMIT {
                return None;
            }
            let pml4e = read_entry(root, index(virtual_address, 39));
            if !user_entry(pml4e, writable) {
                return None;
            }
            let pdpt = pml4e & ADDRESS_MASK;
            if pdpt >= DIRECT_MAP_LIMIT {
                return None;
            }
            let pdpte = read_entry(pdpt, index(virtual_address, 30));
            if !user_entry(pdpte, writable) {
                return None;
            }
            if pdpte & HUGE_PAGE != 0 {
                return Some((pdpte & 0x000F_FFFF_C000_0000) | (virtual_address & 0x3FFF_FFFF));
            }
            let pd = pdpte & ADDRESS_MASK;
            if pd >= DIRECT_MAP_LIMIT {
                return None;
            }
            let pde = read_entry(pd, index(virtual_address, 21));
            if !user_entry(pde, writable) {
                return None;
            }
            if pde & HUGE_PAGE != 0 {
                return Some((pde & 0x000F_FFFF_FFE0_0000) | (virtual_address & 0x1F_FFFF));
            }
            let pt = pde & ADDRESS_MASK;
            if pt >= DIRECT_MAP_LIMIT {
                return None;
            }
            let pte = read_entry(pt, index(virtual_address, 12));
            if user_entry(pte, writable) {
                Some((pte & ADDRESS_MASK) | (virtual_address & 0xFFF))
            } else {
                None
            }
        }
    })
}

fn user_entry(entry: u64, writable: bool) -> bool {
    entry & (PRESENT | USER_ACCESS) == (PRESENT | USER_ACCESS)
        && (!writable || entry & WRITABLE != 0)
}

unsafe fn read_entry(table: u64, slot: usize) -> u64 {
    // SAFETY: pemanggil memastikan `table` adalah page table yang terpetakan.
    unsafe { ptr::read_volatile((table as *const u64).add(slot)) }
}

fn index(address: u64, shift: u32) -> usize {
    ((address >> shift) & 0x1FF) as usize
}

fn validate_range(virtual_start: u64, size: usize) -> Result<usize, &'static str> {
    if size == 0 || virtual_start % PAGE_SIZE != 0 || size as u64 % PAGE_SIZE != 0 {
        return Err("rentang pemetaan harus sejajar halaman");
    }
    let Some(last_address) = virtual_start.checked_add(size as u64 - 1) else {
        return Err("rentang alamat virtual overflow");
    };
    if !is_canonical(virtual_start)
        || !is_canonical(last_address)
        || (virtual_start ^ last_address) & (1 << 47) != 0
    {
        return Err("alamat virtual bukan alamat canonical");
    }
    Ok((size as u64 / PAGE_SIZE) as usize)
}

fn is_canonical(address: u64) -> bool {
    let sign = address & (1 << 47) != 0;
    if sign {
        address >> 48 == 0xFFFF
    } else {
        address >> 48 == 0
    }
}

fn read_cr3() -> u64 {
    let value: u64;
    // SAFETY: membaca CR3 diperbolehkan dalam ring 0.
    unsafe { asm!("mov {}, cr3", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value
}
