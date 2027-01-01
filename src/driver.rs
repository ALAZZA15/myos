//! Shared kernel driver interface and stable Ring 3 discovery ABI.
use crate::{pci, sync::IrqLock};

pub const DRIVER_ABI_VERSION: u16 = 1;
pub const SYS_DRIVER_PCI_ENUMERATE: u64 = 6;
pub const MAX_USER_PCI_DEVICES: usize = 64;
const MAX_DRIVERS: usize = 16;

#[derive(Clone, Copy)]
pub enum PlatformDevice {
    XApic,
    Framebuffer,
    PitTimer,
    Ps2Keyboard,
    Ps2Mouse,
}

#[derive(Clone, Copy)]
pub enum DeviceDescriptor {
    Platform(PlatformDevice),
    Pci(pci::PciDeviceInfo),
}

pub trait Driver: Sync {
    fn name(&self) -> &'static str;
    fn matches(&self, device: &DeviceDescriptor) -> bool;
    fn probe(&self, device: &DeviceDescriptor) -> Result<(), &'static str>;
    fn shutdown(&self, _device: &DeviceDescriptor) -> Result<(), &'static str> {
        Ok(())
    }
}

#[derive(Clone, Copy, Default)]
pub struct ProbeSummary {
    pub matched: usize,
    pub started: usize,
    pub failed: usize,
}

static DRIVERS: IrqLock<[Option<&'static dyn Driver>; MAX_DRIVERS]> =
    IrqLock::new([None; MAX_DRIVERS]);

pub fn register(driver: &'static dyn Driver) -> Result<(), &'static str> {
    DRIVERS.with(|drivers| {
        if drivers.iter().flatten().any(|registered| {
            core::ptr::eq(
                *registered as *const dyn Driver,
                driver as *const dyn Driver,
            )
        }) {
            return Err("driver sudah terdaftar");
        }
        let Some(slot) = drivers.iter_mut().find(|slot| slot.is_none()) else {
            return Err("registry driver penuh");
        };
        *slot = Some(driver);
        Ok(())
    })
}

pub fn registered_count() -> usize {
    DRIVERS.with(|drivers| drivers.iter().flatten().count())
}

pub fn probe_platform(
    device: PlatformDevice,
    mut report: impl FnMut(&'static str, Result<(), &'static str>),
) -> ProbeSummary {
    let drivers = DRIVERS.with(|drivers| *drivers);
    let descriptor = DeviceDescriptor::Platform(device);
    let mut summary = ProbeSummary::default();
    for driver in drivers.iter().flatten() {
        if driver.matches(&descriptor) {
            summary.matched += 1;
            let result = driver.probe(&descriptor);
            if result.is_ok() {
                summary.started += 1;
            } else {
                summary.failed += 1;
            }
            report(driver.name(), result);
        }
    }
    summary
}

pub fn probe_registered(
    mut report: impl FnMut(&'static str, &pci::PciDeviceInfo, Result<(), &'static str>),
) -> ProbeSummary {
    let drivers = DRIVERS.with(|drivers| *drivers);
    let mut summary = ProbeSummary::default();
    pci::enumerate(|device| {
        let descriptor = DeviceDescriptor::Pci(*device);
        for driver in drivers.iter().flatten() {
            if driver.matches(&descriptor) {
                summary.matched += 1;
                let result = driver.probe(&descriptor);
                if result.is_ok() {
                    summary.started += 1;
                } else {
                    summary.failed += 1;
                }
                report(driver.name(), device, result);
            }
        }
    });
    summary
}
