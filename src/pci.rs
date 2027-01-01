//! PCI configuration-mechanism #1 enumeration for segment zero.
use crate::{
    port::{inl, outl},
    sync::IrqLock,
};

const CONFIG_ADDRESS: u16 = 0x0CF8;
const CONFIG_DATA: u16 = 0x0CFC;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PciDeviceInfo {
    pub abi_version: u16,
    pub struct_size: u16,
    pub vendor_id: u16,
    pub device_id: u16,
    pub class_code: u8,
    pub subclass: u8,
    pub programming_interface: u8,
    pub revision: u8,
    pub bus: u8,
    pub device: u8,
    pub function: u8,
    pub header_type: u8,
    pub interrupt_line: u8,
    pub interrupt_pin: u8,
    pub reserved: [u8; 6],
    pub bars: [u64; 6],
}

impl PciDeviceInfo {
    pub const EMPTY: Self = Self {
        abi_version: crate::driver::DRIVER_ABI_VERSION,
        struct_size: 72,
        vendor_id: 0,
        device_id: 0,
        class_code: 0,
        subclass: 0,
        programming_interface: 0,
        revision: 0,
        bus: 0,
        device: 0,
        function: 0,
        header_type: 0,
        interrupt_line: 0,
        interrupt_pin: 0,
        reserved: [0; 6],
        bars: [0; 6],
    };
}

const _: [(); 72] = [(); core::mem::size_of::<PciDeviceInfo>()];

static CONFIG_LOCK: IrqLock<()> = IrqLock::new(());

pub fn enumerate(mut visit: impl FnMut(&PciDeviceInfo)) {
    let mut buses = [0u8; 256];
    let mut visited = [false; 256];
    let (mut next, mut count) = (0usize, 1usize);
    buses[0] = 0;
    visited[0] = true;

    while next < count {
        let bus = buses[next];
        next += 1;
        for device in 0..32 {
            let vendor = read_u16(bus, device, 0, 0x00);
            if vendor == 0xFFFF {
                continue;
            }
            let header_type = read_u8(bus, device, 0, 0x0E);
            let functions = if header_type & 0x80 != 0 { 8 } else { 1 };
            for function in 0..functions {
                let vendor_id = read_u16(bus, device, function, 0x00);
                if vendor_id == 0xFFFF {
                    continue;
                }
                let device_id = read_u16(bus, device, function, 0x02);
                let class_info = read_u32(bus, device, function, 0x08);
                let function_header = read_u8(bus, device, function, 0x0E);
                let (bars, bar_count) = match function_header & 0x7F {
                    0 => ([0; 6], 6),
                    1 => ([0; 6], 2),
                    _ => ([0; 6], 0),
                };
                let bars = read_bars(bus, device, function, bars, bar_count);
                let info = PciDeviceInfo {
                    abi_version: crate::driver::DRIVER_ABI_VERSION,
                    struct_size: core::mem::size_of::<PciDeviceInfo>() as u16,
                    vendor_id,
                    device_id,
                    class_code: (class_info >> 24) as u8,
                    subclass: (class_info >> 16) as u8,
                    programming_interface: (class_info >> 8) as u8,
                    revision: class_info as u8,
                    bus,
                    device: device as u8,
                    function: function as u8,
                    header_type: function_header,
                    interrupt_line: read_u8(bus, device, function, 0x3C),
                    interrupt_pin: read_u8(bus, device, function, 0x3D),
                    reserved: [0; 6],
                    bars,
                };
                visit(&info);

                if info.class_code == 0x06 && info.subclass == 0x04 {
                    let secondary_bus = read_u8(bus, device, function, 0x19);
                    if secondary_bus != 0 && !visited[secondary_bus as usize] {
                        visited[secondary_bus as usize] = true;
                        buses[count] = secondary_bus;
                        count += 1;
                    }
                }
            }
        }
    }
}

pub fn enable_memory_and_bus_master(device: &PciDeviceInfo) {
    CONFIG_LOCK.with(|_| {
        let address = config_address(
            device.bus,
            device.device as usize,
            device.function as usize,
            4,
        );
        // SAFETY: PCI command access is serialized and targets this enumerated function.
        unsafe {
            outl(CONFIG_ADDRESS, address);
            let command = crate::port::inl(CONFIG_DATA) as u16;
            crate::port::outw(CONFIG_DATA, command | (1 << 1) | (1 << 2));
        }
    });
}

fn read_bars(
    bus: u8,
    device: usize,
    function: usize,
    mut bars: [u64; 6],
    bar_count: usize,
) -> [u64; 6] {
    let mut index = 0;
    while index < bar_count {
        let raw = read_u32(bus, device, function, 0x10 + index as u8 * 4);
        if raw == 0 || raw == u32::MAX {
            index += 1;
            continue;
        }
        if raw & 1 != 0 {
            bars[index] = (raw as u64 & !3) | 1;
            index += 1;
            continue;
        }

        let memory_type = (raw >> 1) & 3;
        if memory_type == 2 && index + 1 < bar_count {
            let high = read_u32(bus, device, function, 0x10 + (index as u8 + 1) * 4);
            bars[index] = ((high as u64) << 32) | (raw as u64 & !0xF);
            index += 2;
        } else {
            bars[index] = (raw as u64) & !0xF;
            index += 1;
        }
    }
    bars
}

fn read_u8(bus: u8, device: usize, function: usize, offset: u8) -> u8 {
    (read_u32(bus, device, function, offset & !3) >> ((offset & 3) * 8)) as u8
}

fn read_u16(bus: u8, device: usize, function: usize, offset: u8) -> u16 {
    (read_u32(bus, device, function, offset & !3) >> ((offset & 2) * 8)) as u16
}

fn read_u32(bus: u8, device: usize, function: usize, offset: u8) -> u32 {
    CONFIG_LOCK.with(|_| {
        let address = config_address(bus, device, function, offset);
        // SAFETY: PCI mechanism #1 accesses configuration registers at CF8/CFC.
        unsafe {
            outl(CONFIG_ADDRESS, address);
            inl(CONFIG_DATA)
        }
    })
}

fn config_address(bus: u8, device: usize, function: usize, offset: u8) -> u32 {
    0x8000_0000
        | ((bus as u32) << 16)
        | ((device as u32) << 11)
        | ((function as u32) << 8)
        | (u32::from(offset) & 0xFC)
}
