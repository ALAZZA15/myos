//! PIT 8254.
use crate::driver::{DeviceDescriptor, Driver, PlatformDevice};
use crate::port::outb;
use core::sync::atomic::{AtomicU64, Ordering};

pub const HZ: u64 = 100;
static TICKS: AtomicU64 = AtomicU64::new(0);

pub struct PitDriver;

pub static DRIVER: PitDriver = PitDriver;

impl Driver for PitDriver {
    fn name(&self) -> &'static str {
        "pit-timer"
    }

    fn matches(&self, device: &DeviceDescriptor) -> bool {
        matches!(device, DeviceDescriptor::Platform(PlatformDevice::PitTimer))
    }

    fn probe(&self, _device: &DeviceDescriptor) -> Result<(), &'static str> {
        init();
        Ok(())
    }
}

pub fn init() {
    let divisor = (1_193_182 / HZ) as u16;
    // SAFETY: ring 0 programs the PIT through its documented command/data ports.
    unsafe {
        outb(0x43, 0x36);
        outb(0x40, divisor as u8);
        outb(0x40, (divisor >> 8) as u8);
    }
}

pub fn tick() {
    TICKS.fetch_add(1, Ordering::Relaxed);
}

pub fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed)
}
