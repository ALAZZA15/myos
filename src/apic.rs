//! xAPIC setup, ACPI MADT discovery, and legacy IRQ routing through IOAPIC.
use crate::{
    driver::{DeviceDescriptor, Driver, PlatformDevice},
    interrupts, vmm,
};
use core::arch::asm;
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};

const APIC_BASE_MSR: u32 = 0x1B;
const APIC_ENABLE: u64 = 1 << 11;
const X2APIC_ENABLE: u64 = 1 << 10;
const APIC_ADDRESS_MASK: u64 = 0x000F_FFFF_FFFF_F000;
const DIRECT_MAP_LIMIT: u64 = 1 << 30;
const MMIO_BASE: u64 = 0xFFFF_FFFF_C000_0000;
const LAPIC_VIRTUAL: u64 = MMIO_BASE;
const IOAPIC_VIRTUAL: u64 = MMIO_BASE + 0x1000;
const PAGE_SIZE: usize = 4096;
const IRQ_VECTOR_BASE: u8 = 0x30;
const SPURIOUS_VECTOR: u32 = 0xFF;
const MAX_IOAPICS: usize = 4;
const APIC_REDIRECTION_BASE: u32 = 0x10;
const APIC_SPURIOUS_REGISTER: usize = 0xF0;
const APIC_EOI_REGISTER: usize = 0xB0;
const APIC_ID_REGISTER: usize = 0x20;

static ENABLED: AtomicBool = AtomicBool::new(false);

pub struct XApicDriver;

pub static DRIVER: XApicDriver = XApicDriver;

impl Driver for XApicDriver {
    fn name(&self) -> &'static str {
        "xapic-ioapic"
    }

    fn matches(&self, device: &DeviceDescriptor) -> bool {
        matches!(device, DeviceDescriptor::Platform(PlatformDevice::XApic))
    }

    fn probe(&self, _device: &DeviceDescriptor) -> Result<(), &'static str> {
        init()
    }
}

#[derive(Clone, Copy)]
struct IoApic {
    address: u64,
    gsi_base: u32,
    redirection_count: u32,
}

impl IoApic {
    const EMPTY: Self = Self {
        address: 0,
        gsi_base: 0,
        redirection_count: 0,
    };
}

#[derive(Clone, Copy)]
struct InterruptOverride {
    gsi: u32,
    flags: u16,
    present: bool,
}

impl InterruptOverride {
    const EMPTY: Self = Self {
        gsi: 0,
        flags: 0,
        present: false,
    };
}

struct MadtInfo {
    lapic_address: u64,
    ioapics: [IoApic; MAX_IOAPICS],
    ioapic_count: usize,
    overrides: [InterruptOverride; 16],
}

pub fn init() -> Result<(), &'static str> {
    if core::arch::x86_64::__cpuid(1).edx & (1 << 9) == 0 {
        return Err("CPU tidak mendukung local APIC");
    }

    let mut madt = find_madt()?;
    let mut apic_base = read_msr(APIC_BASE_MSR);
    if madt.lapic_address == 0 {
        madt.lapic_address = apic_base & APIC_ADDRESS_MASK;
    }
    if madt.lapic_address >= (1 << 36) || madt.ioapic_count == 0 {
        return Err("alamat local APIC atau IOAPIC tidak valid");
    }

    for (index, ioapic) in madt.ioapics[..madt.ioapic_count].iter_mut().enumerate() {
        if ioapic.address == 0 || ioapic.address % PAGE_SIZE as u64 != 0 {
            return Err("alamat IOAPIC tidak valid");
        }
        vmm::map_mmio_range(
            IOAPIC_VIRTUAL + index as u64 * PAGE_SIZE as u64,
            ioapic.address,
            PAGE_SIZE,
        )?;
        // SAFETY: this IOAPIC's MADT address has been validated and mapped above.
        let version = unsafe { ioapic_read(index, 1) };
        ioapic.redirection_count = ((version >> 16) & 0xFF) + 1;
        if ioapic.redirection_count > 120 {
            return Err("jumlah pin IOAPIC di luar batas");
        }
    }

    vmm::map_mmio_range(LAPIC_VIRTUAL, madt.lapic_address, PAGE_SIZE)?;
    let registered_irqs = interrupts::registered_irq_mask();
    let routes = prepare_routes(&madt, registered_irqs)?;
    for (ioapic_index, ioapic) in madt.ioapics[..madt.ioapic_count].iter().enumerate() {
        for pin in 0..ioapic.redirection_count {
            // SAFETY: each IOAPIC was validated from MADT and its MMIO page is mapped.
            let low = unsafe { ioapic_read(ioapic_index, APIC_REDIRECTION_BASE + pin * 2) };
            if matches!((low >> 8) & 7, 2 | 4) {
                continue;
            }
            // SAFETY: each IOAPIC was validated from MADT and its MMIO page is mapped.
            unsafe {
                ioapic_write(
                    ioapic_index,
                    APIC_REDIRECTION_BASE + pin * 2,
                    low | (1 << 16),
                );
            }
        }
    }

    if apic_base & APIC_ENABLE != 0 {
        apic_base &= !APIC_ENABLE;
        write_msr(APIC_BASE_MSR, apic_base);
    }
    apic_base &= !(APIC_ADDRESS_MASK | X2APIC_ENABLE);
    apic_base |= madt.lapic_address | APIC_ENABLE;
    write_msr(APIC_BASE_MSR, apic_base);
    // SAFETY: the MADT local APIC page has been mapped at LAPIC_VIRTUAL.
    unsafe {
        lapic_write(0x80, 0);
        lapic_write(APIC_SPURIOUS_REGISTER, SPURIOUS_VECTOR | (1 << 8));
        for register in [0x320, 0x330, 0x340, 0x350, 0x360, 0x370] {
            lapic_write(register, 1 << 16);
        }
    }

    // SAFETY: the MADT local APIC page has been mapped and enabled above.
    let destination = unsafe { (lapic_read(APIC_ID_REGISTER) >> 24) & 0xFF };
    for (irq, route) in routes.into_iter().enumerate() {
        let Some((ioapic_index, pin, low)) = route else {
            continue;
        };
        // SAFETY: each route was range-checked against its IOAPIC's redirection count.
        unsafe {
            ioapic_write(
                ioapic_index,
                APIC_REDIRECTION_BASE + pin * 2 + 1,
                destination << 24,
            );
            ioapic_write(
                ioapic_index,
                APIC_REDIRECTION_BASE + pin * 2,
                low | u32::from(IRQ_VECTOR_BASE + irq as u8),
            );
        }
    }

    interrupts::mask_pic();
    ENABLED.store(true, Ordering::Release);
    Ok(())
}

pub fn is_enabled() -> bool {
    ENABLED.load(Ordering::Acquire)
}

pub fn end_of_interrupt() {
    // SAFETY: called only after the xAPIC was enabled and its MMIO page was mapped.
    unsafe { lapic_write(APIC_EOI_REGISTER, 0) };
}

fn prepare_routes(
    madt: &MadtInfo,
    registered_irqs: [bool; 16],
) -> Result<[Option<(usize, u32, u32)>; 16], &'static str> {
    let mut routes = [None; 16];
    for irq in 0..16 {
        if !registered_irqs[irq] {
            continue;
        }
        let override_entry = madt.overrides[irq];
        let (gsi, flags) = if override_entry.present {
            (override_entry.gsi, override_entry.flags)
        } else {
            (irq as u32, 0)
        };
        let (active_low, level_triggered) = decode_override_flags(flags)?;
        let Some((ioapic_index, ioapic)) = madt.ioapics[..madt.ioapic_count]
            .iter()
            .enumerate()
            .find(|(_, ioapic)| {
                gsi >= ioapic.gsi_base
                    && gsi < ioapic.gsi_base.saturating_add(ioapic.redirection_count)
            })
        else {
            return Err("GSI IRQ tidak dimiliki IOAPIC mana pun");
        };
        let pin = gsi - ioapic.gsi_base;
        let low = (u32::from(active_low) << 13) | (u32::from(level_triggered) << 15);
        routes[irq] = Some((ioapic_index, pin, low));
    }
    Ok(routes)
}

fn decode_override_flags(flags: u16) -> Result<(bool, bool), &'static str> {
    if flags & !0xF != 0 {
        return Err("flags interrupt override ACPI tidak valid");
    }
    let polarity = match flags & 0x3 {
        0 | 1 => false,
        3 => true,
        _ => return Err("polaritas interrupt override ACPI tidak valid"),
    };
    let trigger = match (flags >> 2) & 0x3 {
        0 | 1 => false,
        3 => true,
        _ => return Err("mode trigger interrupt override ACPI tidak valid"),
    };
    Ok((polarity, trigger))
}

fn find_madt() -> Result<MadtInfo, &'static str> {
    let rsdp = find_rsdp().ok_or("RSDP ACPI tidak ditemukan")?;
    // SAFETY: find_rsdp returns a checksummed RSDP in the mapped BIOS range.
    let revision = unsafe { read_u8(rsdp + 15) };
    let rsdt = unsafe { read_u32(rsdp + 16) as u64 };
    if revision >= 2 {
        // SAFETY: the extended length field is part of a validated extended RSDP.
        let length = unsafe { read_u32(rsdp + 20) as usize };
        if !(36..=4096).contains(&length) || !checksum_valid(rsdp, length) {
            return Err("checksum atau panjang RSDP ACPI tidak valid");
        }
    }
    let rsdt_length = validate_sdt(rsdt, b"RSDT")?;
    if rsdt_length < 36 {
        return Err("RSDT ACPI terlalu pendek");
    }
    let entries = (rsdt_length - 36) / 4;
    for index in 0..entries {
        // SAFETY: validate_sdt checked the RSDT length and checksum before iterating entries.
        let address = unsafe { read_u32(rsdt + 36 + index as u64 * 4) as u64 };
        if address == 0 || address >= DIRECT_MAP_LIMIT {
            continue;
        }
        // SAFETY: the candidate address is below the mapped direct-map limit.
        if unsafe { read_u32(address) } != u32::from_le_bytes(*b"APIC") {
            continue;
        }
        let length = validate_sdt(address, b"APIC")?;
        if length < 44 {
            return Err("MADT ACPI terlalu pendek");
        }
        return parse_madt(address, length);
    }
    Err("tabel MADT ACPI tidak ditemukan")
}

fn find_rsdp() -> Option<u64> {
    // SAFETY: the boot paging identity map covers the BIOS data area.
    let ebda_segment = unsafe { read_u16(0x40E) } as u64;
    let ebda = ebda_segment << 4;
    if (0x400..0xA0000).contains(&ebda) {
        if let Some(address) = scan_rsdp(ebda, (ebda + 1024).min(0xA0000)) {
            return Some(address);
        }
    }
    scan_rsdp(0xE0000, 0x100000)
}

fn scan_rsdp(start: u64, end: u64) -> Option<u64> {
    let mut address = start;
    while address + 20 <= end {
        // SAFETY: the search ranges are BIOS memory and the loop checks the 20-byte signature.
        if unsafe { read_u64(address) } == u64::from_le_bytes(*b"RSD PTR ")
            && checksum_valid(address, 20)
        {
            let revision = unsafe { read_u8(address + 15) };
            if revision < 2 {
                return Some(address);
            }
            if address
                .checked_add(36)
                .is_some_and(|rsdp_end| rsdp_end <= end)
            {
                // SAFETY: the extended length field lies inside the scanned BIOS range.
                let length = unsafe { read_u32(address + 20) as usize };
                if (36..=4096).contains(&length)
                    && address
                        .checked_add(length as u64)
                        .is_some_and(|last| last <= end)
                    && checksum_valid(address, length)
                {
                    return Some(address);
                }
            }
        }
        address += 16;
    }
    None
}

fn validate_sdt(address: u64, signature: &[u8; 4]) -> Result<usize, &'static str> {
    if address == 0 || address >= DIRECT_MAP_LIMIT || address + 36 > DIRECT_MAP_LIMIT {
        return Err("alamat tabel ACPI di luar direct map");
    }
    // SAFETY: the address range for the fixed table header was checked above.
    if unsafe { read_u32(address) } != u32::from_le_bytes(*signature) {
        return Err("signature tabel ACPI tidak cocok");
    }
    // SAFETY: the length field is inside the fixed header validated above.
    let length = unsafe { read_u32(address + 4) as usize };
    if !(36..=1024 * 1024).contains(&length)
        || address
            .checked_add(length as u64)
            .is_none_or(|end| end > DIRECT_MAP_LIMIT)
        || !checksum_valid(address, length)
    {
        return Err("panjang atau checksum tabel ACPI tidak valid");
    }
    Ok(length)
}

fn parse_madt(address: u64, length: usize) -> Result<MadtInfo, &'static str> {
    // SAFETY: validate_sdt checked the MADT signature, checksum, and full table bounds.
    let mut info = MadtInfo {
        lapic_address: unsafe { read_u32(address + 36) as u64 },
        ioapics: [IoApic::EMPTY; MAX_IOAPICS],
        ioapic_count: 0,
        overrides: [InterruptOverride::EMPTY; 16],
    };
    let mut offset = 44usize;
    while offset < length {
        if length - offset < 2 {
            return Err("entri MADT terpotong");
        }
        let entry = address + offset as u64;
        let entry_type = unsafe { read_u8(entry) };
        let entry_length = unsafe { read_u8(entry + 1) as usize };
        if entry_length < 2 || entry_length > length - offset {
            return Err("panjang entri MADT tidak valid");
        }
        match entry_type {
            1 if entry_length >= 12 => {
                if info.ioapic_count == MAX_IOAPICS {
                    return Err("jumlah IOAPIC melebihi batas");
                }
                info.ioapics[info.ioapic_count] = IoApic {
                    address: unsafe { read_u32(entry + 4) as u64 },
                    gsi_base: unsafe { read_u32(entry + 8) },
                    redirection_count: 0,
                };
                info.ioapic_count += 1;
            }
            2 if entry_length >= 10 => {
                let bus = unsafe { read_u8(entry + 2) };
                let source = unsafe { read_u8(entry + 3) };
                if bus == 0 && source < 16 {
                    info.overrides[source as usize] = InterruptOverride {
                        gsi: unsafe { read_u32(entry + 4) },
                        flags: unsafe { read_u16(entry + 8) },
                        present: true,
                    };
                }
            }
            5 if entry_length >= 12 => {
                info.lapic_address = unsafe { read_u64(entry + 4) };
            }
            _ => {}
        }
        offset += entry_length;
    }
    Ok(info)
}

fn checksum_valid(address: u64, length: usize) -> bool {
    if address
        .checked_add(length as u64)
        .is_none_or(|end| end > DIRECT_MAP_LIMIT)
    {
        return false;
    }
    let mut sum = 0u8;
    for offset in 0..length {
        // SAFETY: the complete range was checked to be in the mapped first GiB.
        sum = sum.wrapping_add(unsafe { read_u8(address + offset as u64) });
    }
    sum == 0
}

/// # Safety
/// `index` must refer to a mapped IOAPIC and `register` to a valid selector.
unsafe fn ioapic_read(index: usize, register: u32) -> u32 {
    let base = (IOAPIC_VIRTUAL + index as u64 * PAGE_SIZE as u64) as *mut u32;
    unsafe {
        ptr::write_volatile(base, register);
        ptr::read_volatile(base.add(4))
    }
}

/// # Safety
/// `index` must refer to a mapped IOAPIC and `register` to a valid selector.
unsafe fn ioapic_write(index: usize, register: u32, value: u32) {
    let base = (IOAPIC_VIRTUAL + index as u64 * PAGE_SIZE as u64) as *mut u32;
    unsafe {
        ptr::write_volatile(base, register);
        ptr::write_volatile(base.add(4), value);
    }
}

/// # Safety
/// The local APIC MMIO page must be mapped and `register` must be aligned.
unsafe fn lapic_read(register: usize) -> u32 {
    unsafe { ptr::read_volatile((LAPIC_VIRTUAL as *const u32).add(register / 4)) }
}

/// # Safety
/// The local APIC MMIO page must be mapped and `register` must be aligned.
unsafe fn lapic_write(register: usize, value: u32) {
    unsafe { ptr::write_volatile((LAPIC_VIRTUAL as *mut u32).add(register / 4), value) };
}

fn read_msr(msr: u32) -> u64 {
    let low: u32;
    let high: u32;
    // SAFETY: callers run in ring 0 and use the supported IA32_APIC_BASE MSR.
    unsafe {
        asm!(
            "rdmsr",
            in("ecx") msr,
            out("eax") low,
            out("edx") high,
            options(nostack, preserves_flags)
        );
    }
    (u64::from(high) << 32) | u64::from(low)
}

fn write_msr(msr: u32, value: u64) {
    // SAFETY: callers run in ring 0 after confirming local APIC support.
    unsafe {
        asm!(
            "wrmsr",
            in("ecx") msr,
            in("eax") value as u32,
            in("edx") (value >> 32) as u32,
            options(nostack, preserves_flags)
        );
    }
}

/// # Safety
/// `address` must be in mapped physical memory and readable for one byte.
unsafe fn read_u8(address: u64) -> u8 {
    unsafe { ptr::read_volatile(address as *const u8) }
}

/// # Safety
/// `address..address + 2` must be in mapped physical memory.
unsafe fn read_u16(address: u64) -> u16 {
    unsafe { ptr::read_unaligned(address as *const u16) }
}

/// # Safety
/// `address..address + 4` must be in mapped physical memory.
unsafe fn read_u32(address: u64) -> u32 {
    unsafe { ptr::read_unaligned(address as *const u32) }
}

/// # Safety
/// `address..address + 8` must be in mapped physical memory.
unsafe fn read_u64(address: u64) -> u64 {
    unsafe { ptr::read_unaligned(address as *const u64) }
}
