#![no_std]

extern crate alloc;

mod port;
mod sync;
#[macro_use]
mod console;
mod ahci;
mod apic;
mod block;
mod dma;
pub mod driver;
mod elf;
mod framebuffer;
mod gpt;
mod gui;
mod heap;
mod interrupts;
mod keyboard;
mod mouse;
mod myosfs;
pub mod pci;
mod pmm;
mod rtc;
mod scheduler;
mod shell;
mod syscall;
mod timer;
mod user;
mod vfs;
mod vmm;

#[unsafe(no_mangle)]
pub extern "C" fn kmain64(_magic: u64, mbi: u64) -> ! {
    console::init();
    println!("BOOT: MyOS (Rust)");
    interrupts::init();
    driver::register(&apic::DRIVER).expect("xAPIC driver registration failed");
    driver::register(&framebuffer::DRIVER).expect("framebuffer driver registration failed");
    driver::register(&timer::DRIVER).expect("PIT driver registration failed");
    driver::register(&keyboard::DRIVER).expect("PS/2 keyboard driver registration failed");
    driver::register(&mouse::DRIVER).expect("PS/2 mouse driver registration failed");
    driver::register(&ahci::DRIVER).expect("AHCI driver registration failed");
    // SAFETY: mbi berasal dari GRUB dan berada di area identity-map.
    if let Err(error) = unsafe { pmm::init(mbi as usize) } {
        panic!("PMM gagal diinisialisasi: {}", error);
    }
    driver::probe_platform(driver::PlatformDevice::XApic, |_, result| match result {
        Ok(()) => println!("Interrupt controller: xAPIC + IOAPIC"),
        Err(error) => println!("APIC nonaktif (PIC digunakan): {}", error),
    });
    println!(
        "NX page protection: {}",
        if vmm::enable_nx() {
            "available"
        } else {
            "unavailable"
        }
    );
    if let Err(error) = heap::init() {
        panic!("heap gagal diinisialisasi: {}", error);
    }
    // SAFETY: mbi is the valid Multiboot information pointer supplied by GRUB.
    unsafe { framebuffer::set_boot_info(mbi as usize) };
    driver::probe_platform(
        driver::PlatformDevice::Framebuffer,
        |_, result| match result {
            Ok(()) => {
                if let Some((width, height)) = framebuffer::dimensions() {
                    println!("Framebuffer: {}x{} RGB", width, height);
                }
            }
            Err(error) => println!("Framebuffer nonaktif: {}", error),
        },
    );
    for device in [
        driver::PlatformDevice::PitTimer,
        driver::PlatformDevice::Ps2Keyboard,
        driver::PlatformDevice::Ps2Mouse,
    ] {
        driver::probe_platform(device, |name, result| {
            if let Err(error) = result {
                println!("Driver {} nonaktif: {}", name, error);
            }
        });
    }
    driver::probe_registered(|name, device, result| match result {
        Ok(()) => println!(
            "Driver {} attached to {:04x}:{:04x}",
            name, device.vendor_id, device.device_id
        ),
        Err(error) => println!(
            "Driver {} failed on {:04x}:{:04x}: {}",
            name, device.vendor_id, device.device_id, error
        ),
    });
    if block::device().is_some() {
        match myosfs::mount_disk() {
            Ok(()) => println!("MyOSFS mounted from persistent AHCI storage."),
            Err(error) => println!("MyOSFS not mounted: {}.", error),
        }
    }
    interrupts::enable();
    shell::run()
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    interrupts::disable();
    println!("\nKERNEL PANIC: {}", info);
    interrupts::halt_forever()
}
