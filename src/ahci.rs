//! Polling AHCI SATA driver for one 512-byte sector at a time.
use crate::{
    block::{self, BlockDevice, SECTOR_SIZE},
    dma::DmaBuffer,
    driver::{DeviceDescriptor, Driver},
    pci::{self, PciDeviceInfo},
    sync::IrqLock,
    vmm,
};
use core::sync::atomic::{Ordering, fence};

const HBA_VIRTUAL_BASE: u64 = 0xFFFF_FF00_0000_0000;
const HBA_MAPPING_SIZE: usize = 0x2000;
const HBA_GHC: usize = 0x04;
const HBA_PI: usize = 0x0C;
const PORT_BASE: usize = 0x100;
const PORT_STRIDE: usize = 0x80;
const PORT_IS: usize = 0x10;
const PORT_IE: usize = 0x14;
const PORT_CMD: usize = 0x18;
const PORT_TFD: usize = 0x20;
const PORT_SSTS: usize = 0x28;
const PORT_SERR: usize = 0x30;
const PORT_CI: usize = 0x38;
const COMMAND_LIST_SIZE: usize = 1024;
const RECEIVED_FIS_SIZE: usize = 256;
const COMMAND_TABLE_SIZE: usize = 256;
const POLL_LIMIT: usize = 10_000_000;
const ATA_IDENTIFY: u8 = 0xEC;
const ATA_READ_DMA_EXT: u8 = 0x25;
const ATA_WRITE_DMA_EXT: u8 = 0x35;
const PORT_TFES: u32 = 1 << 30;

pub struct AhciDriver;

pub static DRIVER: AhciDriver = AhciDriver;

struct Controller {
    mmio: u64,
    port: usize,
    sector_count: u64,
    command_list: DmaBuffer,
    _received_fis: DmaBuffer,
    command_table: DmaBuffer,
    transfer: DmaBuffer,
}

static CONTROLLER: IrqLock<Option<Controller>> = IrqLock::new(None);

impl Driver for AhciDriver {
    fn name(&self) -> &'static str {
        "ahci-sata"
    }

    fn matches(&self, device: &DeviceDescriptor) -> bool {
        matches!(
            device,
            DeviceDescriptor::Pci(info)
                if info.class_code == 0x01
                    && info.subclass == 0x06
                    && info.programming_interface == 0x01
        )
    }

    fn probe(&self, device: &DeviceDescriptor) -> Result<(), &'static str> {
        let DeviceDescriptor::Pci(info) = device else {
            return Err("AHCI membutuhkan perangkat PCI");
        };
        if CONTROLLER.with(|controller| controller.is_some()) {
            return Ok(());
        }
        let controller = initialize(info)?;
        CONTROLLER.with(|slot| *slot = Some(controller));
        block::register(&DRIVER)?;
        Ok(())
    }
}

impl BlockDevice for AhciDriver {
    fn sector_count(&self) -> u64 {
        CONTROLLER.with(|controller| {
            controller
                .as_ref()
                .map(|device| device.sector_count)
                .unwrap_or(0)
        })
    }

    fn read_sector(&self, lba: u64, output: &mut [u8; SECTOR_SIZE]) -> Result<(), &'static str> {
        CONTROLLER.with(|controller| {
            let device = controller
                .as_mut()
                .ok_or("controller AHCI belum diinisialisasi")?;
            device.read_sector(lba, output)
        })
    }

    fn write_sector(&self, lba: u64, input: &[u8; SECTOR_SIZE]) -> Result<(), &'static str> {
        CONTROLLER.with(|controller| {
            let device = controller
                .as_mut()
                .ok_or("controller AHCI belum diinisialisasi")?;
            device.write_sector(lba, input)
        })
    }
}

fn initialize(info: &PciDeviceInfo) -> Result<Controller, &'static str> {
    let physical_base = info.bars[5] & !0xF;
    if physical_base == 0 {
        return Err("BAR5 AHCI kosong");
    }
    pci::enable_memory_and_bus_master(info);
    let mmio = controller_virtual_base(info);
    vmm::map_mmio_range(mmio, physical_base, HBA_MAPPING_SIZE)?;

    let ghc = mmio_read(mmio, HBA_GHC);
    mmio_write(mmio, HBA_GHC, ghc | (1 << 31) | 1);
    wait_register(mmio, HBA_GHC, 1, false)?;
    mmio_write(mmio, HBA_GHC, mmio_read(mmio, HBA_GHC) | (1 << 31));

    let implemented = mmio_read(mmio, HBA_PI);
    let mut selected_port = None;
    for port in 0..32 {
        if implemented & (1 << port) == 0 {
            continue;
        }
        let base = port_base(port);
        let status = mmio_read(mmio, base + PORT_SSTS);
        if status & 0xF == 3 && (status >> 8) & 0xF == 1 {
            selected_port = Some(port);
            break;
        }
    }
    let port = selected_port.ok_or("tidak ada disk SATA aktif pada controller AHCI")?;
    let port_registers = port_base(port);
    stop_engine(mmio, port_registers)?;

    let mut command_list = DmaBuffer::allocate(COMMAND_LIST_SIZE, 1 << 30)?;
    let mut received_fis = DmaBuffer::allocate(RECEIVED_FIS_SIZE, 1 << 30)?;
    let command_table = DmaBuffer::allocate(COMMAND_TABLE_SIZE, 1 << 30)?;
    let transfer = DmaBuffer::allocate(SECTOR_SIZE, 1 << 30)?;
    // SAFETY: these buffers are exclusively owned and the engine is stopped.
    unsafe {
        command_list.as_mut_slice().fill(0);
        received_fis.as_mut_slice().fill(0);
    }
    mmio_write(mmio, port_registers, command_list.physical_address() as u32);
    mmio_write(
        mmio,
        port_registers + 4,
        (command_list.physical_address() >> 32) as u32,
    );
    mmio_write(
        mmio,
        port_registers + 8,
        received_fis.physical_address() as u32,
    );
    mmio_write(
        mmio,
        port_registers + 12,
        (received_fis.physical_address() >> 32) as u32,
    );
    mmio_write(mmio, port_registers + PORT_IS, u32::MAX);
    mmio_write(mmio, port_registers + PORT_SERR, u32::MAX);
    mmio_write(mmio, port_registers + PORT_IE, 0);
    let command = mmio_read(mmio, port_registers + PORT_CMD);
    mmio_write(mmio, port_registers + PORT_CMD, command | (1 << 4));
    wait_register(mmio, port_registers + PORT_CMD, 1 << 14, true)?;
    mmio_write(
        mmio,
        port_registers + PORT_CMD,
        mmio_read(mmio, port_registers + PORT_CMD) | 1,
    );

    let mut controller = Controller {
        mmio,
        port,
        sector_count: 0,
        command_list,
        _received_fis: received_fis,
        command_table,
        transfer,
    };
    controller.execute(ATA_IDENTIFY, 0, false)?;
    let identify = unsafe { controller.transfer.as_mut_slice() };
    let lba48 = u64::from_le_bytes(identify[200..208].try_into().unwrap());
    let lba28 = u32::from(u16::from_le_bytes([identify[120], identify[121]]))
        | (u32::from(u16::from_le_bytes([identify[122], identify[123]])) << 16);
    controller.sector_count = if lba48 != 0 { lba48 } else { u64::from(lba28) };
    if controller.sector_count == 0 {
        return Err("disk AHCI tidak melaporkan kapasitas LBA");
    }
    Ok(controller)
}

impl Controller {
    fn read_sector(
        &mut self,
        lba: u64,
        output: &mut [u8; SECTOR_SIZE],
    ) -> Result<(), &'static str> {
        self.check_lba(lba)?;
        self.execute(ATA_READ_DMA_EXT, lba, false)?;
        fence(Ordering::Acquire);
        // SAFETY: the AHCI command completed, so the device no longer writes the buffer.
        output.copy_from_slice(unsafe { &self.transfer.as_mut_slice()[..SECTOR_SIZE] });
        Ok(())
    }

    fn write_sector(&mut self, lba: u64, input: &[u8; SECTOR_SIZE]) -> Result<(), &'static str> {
        self.check_lba(lba)?;
        // SAFETY: the previous command completed before this transfer buffer is reused.
        unsafe { self.transfer.as_mut_slice()[..SECTOR_SIZE].copy_from_slice(input) };
        fence(Ordering::Release);
        self.execute(ATA_WRITE_DMA_EXT, lba, true)
    }

    fn check_lba(&self, lba: u64) -> Result<(), &'static str> {
        if lba >= self.sector_count {
            return Err("LBA berada di luar kapasitas disk");
        }
        Ok(())
    }

    fn execute(&mut self, command: u8, lba: u64, write: bool) -> Result<(), &'static str> {
        let port = port_base(self.port);
        wait_port_ready(self.mmio, port)?;
        // SAFETY: this driver serializes the single command slot and no command is active.
        unsafe {
            let list = self.command_list.as_mut_slice();
            list[..COMMAND_LIST_SIZE].fill(0);
            write_u32(list, 0, 5 | (u32::from(write) << 6) | (1 << 16));
            write_u32(list, 8, self.command_table.physical_address() as u32);
            write_u32(
                list,
                12,
                (self.command_table.physical_address() >> 32) as u32,
            );

            let table = self.command_table.as_mut_slice();
            table[..COMMAND_TABLE_SIZE].fill(0);
            table[0] = 0x27;
            table[1] = 1 << 7;
            table[2] = command;
            if command != ATA_IDENTIFY {
                table[4] = lba as u8;
                table[5] = (lba >> 8) as u8;
                table[6] = (lba >> 16) as u8;
                table[7] = 1 << 6;
                table[8] = (lba >> 24) as u8;
                table[9] = (lba >> 32) as u8;
                table[10] = (lba >> 40) as u8;
                table[12] = 1;
            }
            let prdt = 128;
            write_u32(table, prdt, self.transfer.physical_address() as u32);
            write_u32(
                table,
                prdt + 4,
                (self.transfer.physical_address() >> 32) as u32,
            );
            write_u32(table, prdt + 12, (SECTOR_SIZE as u32 - 1) | (1 << 31));
        }

        mmio_write(self.mmio, port + PORT_IS, u32::MAX);
        fence(Ordering::Release);
        mmio_write(self.mmio, port + PORT_CI, 1);
        for _ in 0..POLL_LIMIT {
            let command_issue = mmio_read(self.mmio, port + PORT_CI);
            let interrupt_status = mmio_read(self.mmio, port + PORT_IS);
            if interrupt_status & PORT_TFES != 0 {
                return Err("perintah AHCI gagal (task-file error)");
            }
            if command_issue & 1 == 0 {
                fence(Ordering::Acquire);
                return Ok(());
            }
            core::hint::spin_loop();
        }
        Err("timeout saat menunggu perintah AHCI")
    }
}

fn stop_engine(mmio: u64, port: usize) -> Result<(), &'static str> {
    let command = mmio_read(mmio, port + PORT_CMD);
    mmio_write(mmio, port + PORT_CMD, command & !1);
    wait_register(mmio, port + PORT_CMD, 1 << 15, false)?;
    let command = mmio_read(mmio, port + PORT_CMD);
    mmio_write(mmio, port + PORT_CMD, command & !(1 << 4));
    wait_register(mmio, port + PORT_CMD, 1 << 14, false)
}

fn wait_port_ready(mmio: u64, port: usize) -> Result<(), &'static str> {
    for _ in 0..POLL_LIMIT {
        if mmio_read(mmio, port + PORT_TFD) & 0x88 == 0 {
            return Ok(());
        }
        core::hint::spin_loop();
    }
    Err("timeout menunggu port AHCI siap")
}

fn wait_register(mmio: u64, offset: usize, mask: u32, set: bool) -> Result<(), &'static str> {
    for _ in 0..POLL_LIMIT {
        if (mmio_read(mmio, offset) & mask != 0) == set {
            return Ok(());
        }
        core::hint::spin_loop();
    }
    Err("timeout menunggu register AHCI")
}

fn port_base(port: usize) -> usize {
    PORT_BASE + port * PORT_STRIDE
}

fn controller_virtual_base(info: &PciDeviceInfo) -> u64 {
    HBA_VIRTUAL_BASE
        + (u64::from(info.bus) << 24)
        + (u64::from(info.device) << 16)
        + (u64::from(info.function) << 13)
}

fn mmio_read(base: u64, offset: usize) -> u32 {
    // SAFETY: callers only access registers in the validated MMIO mapping.
    unsafe { ((base + offset as u64) as *const u32).read_volatile() }
}

fn mmio_write(base: u64, offset: usize, value: u32) {
    // SAFETY: callers only write documented registers in the validated MMIO mapping.
    unsafe { ((base + offset as u64) as *mut u32).write_volatile(value) };
}

fn write_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}
