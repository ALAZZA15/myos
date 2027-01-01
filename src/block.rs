//! Minimal synchronous block-device interface for sector-addressed storage.
use crate::sync::IrqLock;

pub const SECTOR_SIZE: usize = 512;

pub trait BlockDevice: Sync {
    fn sector_count(&self) -> u64;
    fn read_sector(&self, lba: u64, output: &mut [u8; SECTOR_SIZE]) -> Result<(), &'static str>;
    fn write_sector(&self, lba: u64, input: &[u8; SECTOR_SIZE]) -> Result<(), &'static str>;
}

static DEVICE: IrqLock<Option<&'static dyn BlockDevice>> = IrqLock::new(None);

pub fn register(device: &'static dyn BlockDevice) -> Result<(), &'static str> {
    DEVICE.with(|current| {
        if current.is_some() {
            return Err("block device sudah terdaftar");
        }
        *current = Some(device);
        Ok(())
    })
}

pub fn device() -> Option<&'static dyn BlockDevice> {
    DEVICE.with(|device| *device)
}
