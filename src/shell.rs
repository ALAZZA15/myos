//! Shell teks interaktif.
use crate::heap;
use crate::myosfs::MAX_FILE_SIZE;
use crate::{
    apic, block, console, dma, driver, gpt, interrupts, keyboard, myosfs, pci, pmm, timer, vfs,
};

pub fn run() -> ! {
    println!("Ketik 'help' untuk daftar perintah.");
    let mut buffer = [0u8; 128];
    loop {
        print!("MyOS> ");
        let line = keyboard::read_line(&mut buffer).trim();
        let (command, argument) = line.split_once(' ').unwrap_or((line, ""));
        match command {
            "" => {}
            "help" => {
                println!(
                    "help clear echo uptime ls cat write rm myosfs-status myosfs-format disk-list gui user-test user-fault-test user-isolation-test user-protection-test scheduler-test apic-status pci-list driver-probe dma-test pmm-status pmm-test heap-test ktest-bp reboot"
                )
            }
            "clear" => console::clear(),
            "echo" => println!("{}", argument),
            "uptime" => println!("Uptime: {} detik", timer::ticks() / timer::HZ),
            "ls" => vfs::list(|name, size| println!("{} ({} byte)", name, size)),
            "cat" => {
                let mut contents = [0u8; MAX_FILE_SIZE];
                match vfs::read(argument, &mut contents) {
                    Ok(size) => match core::str::from_utf8(&contents[..size]) {
                        Ok(text) => println!("{}", text),
                        Err(_) => println!("Berkas bukan teks UTF-8"),
                    },
                    Err(error) => println!("cat: {}", error),
                }
            }
            "write" => match argument.split_once(' ') {
                Some((name, contents)) => match vfs::write(name, contents.as_bytes()) {
                    Ok(()) => println!("{} tersimpan", name),
                    Err(error) => println!("write: {}", error),
                },
                None => println!("Pemakaian: write <nama> <teks>"),
            },
            "rm" => {
                if confirm("Hapus berkas secara permanen?") {
                    match vfs::delete(argument) {
                        Ok(()) => println!("{} dihapus", argument),
                        Err(error) => println!("rm: {}", error),
                    }
                } else {
                    println!("Penghapusan dibatalkan.");
                }
            }
            "myosfs-status" => {
                println!(
                    "Filesystem: {} ({})",
                    vfs::FILESYSTEM_NAME,
                    if myosfs::is_persistent() {
                        "persistent AHCI"
                    } else {
                        "RAM"
                    }
                );
            }
            "myosfs-format" => match block::device() {
                Some(device) => match gpt::find_myosfs(device) {
                    Ok(Some(partition)) => {
                        println!(
                            "Ini akan menghapus seluruh isi partisi MyOSFS LBA {}..{}.",
                            partition.first_lba, partition.last_lba
                        );
                        if confirm("Format partisi?") {
                            match myosfs::format_disk(partition) {
                                Ok(()) => println!("Filesystem MyOS berhasil diformat."),
                                Err(error) => println!("myosfs-format: {}", error),
                            }
                        } else {
                            println!("Format dibatalkan.");
                        }
                    }
                    Ok(None) => println!("Partisi GPT MyOSFS tidak ditemukan."),
                    Err(error) => println!("GPT error: {}", error),
                },
                None => println!("Tidak ada block device AHCI yang aktif."),
            },
            "disk-list" => match block::device() {
                Some(device) => {
                    println!(
                        "AHCI disk: {} sectors ({} MiB)",
                        device.sector_count(),
                        device.sector_count() * 512 / (1024 * 1024)
                    );
                    match gpt::enumerate(device, |partition| {
                        println!(
                            "Partition {}: LBA {}..{}{}",
                            partition.index,
                            partition.first_lba,
                            partition.last_lba,
                            if partition.type_guid == gpt::MYOSFS_TYPE_GUID {
                                " MyOSFS"
                            } else {
                                ""
                            }
                        );
                    }) {
                        Ok(count) => println!("GPT valid; {} partition(s).", count),
                        Err(error) => println!("GPT error: {}", error),
                    }
                }
                None => println!("Tidak ada block device AHCI yang aktif."),
            },
            "gui" => match crate::gui::run() {
                Ok(()) => println!("Kembali ke shell serial."),
                Err(error) => println!("GUI: {}", error),
            },
            "user-test" => match crate::user::run_test() {
                Ok(()) => {}
                Err(error) => println!("user-test: {}", error),
            },
            "user-fault-test" => match crate::user::run_fault_test() {
                Ok(()) => {}
                Err(error) => println!("user-fault-test: {}", error),
            },
            "user-isolation-test" => match crate::user::run_isolation_test() {
                Ok(()) => {}
                Err(error) => println!("user-isolation-test: {}", error),
            },
            "user-protection-test" => match crate::user::run_protection_test() {
                Ok(()) => {}
                Err(error) => println!("user-protection-test: {}", error),
            },
            "scheduler-test" => match crate::user::run_scheduler_test() {
                Ok(()) => {}
                Err(error) => println!("scheduler-test: {}", error),
            },
            "apic-status" => println!(
                "Interrupt controller: {}",
                if apic::is_enabled() {
                    "xAPIC + IOAPIC"
                } else {
                    "PIC 8259"
                }
            ),
            "pci-list" => {
                let mut count = 0;
                pci::enumerate(|device| {
                    count += 1;
                    println!(
                        "{:02x}:{:02x}.{} {:04x}:{:04x} class={:02x}:{:02x}:{:02x} irq={}",
                        device.bus,
                        device.device,
                        device.function,
                        device.vendor_id,
                        device.device_id,
                        device.class_code,
                        device.subclass,
                        device.programming_interface,
                        device.interrupt_line
                    );
                });
                println!("PCI devices: {}", count);
            }
            "driver-probe" => {
                let summary = driver::probe_registered(|name, device, result| match result {
                    Ok(()) => println!(
                        "driver {} attached to {:04x}:{:04x}",
                        name, device.vendor_id, device.device_id
                    ),
                    Err(error) => println!(
                        "driver {} failed on {:04x}:{:04x}: {}",
                        name, device.vendor_id, device.device_id, error
                    ),
                });
                println!(
                    "Drivers: {} registered, {} matched, {} started, {} failed",
                    driver::registered_count(),
                    summary.matched,
                    summary.started,
                    summary.failed
                );
            }
            "dma-test" => match dma::self_test() {
                Ok(()) => println!("DMA contiguous-buffer test passed."),
                Err(error) => println!("dma-test: {}", error),
            },
            "pmm-status" => {
                let (total, free) = pmm::stats();
                println!("PMM: {} frame, {} bebas", total, free);
            }
            "pmm-test" => {
                let free_before = pmm::stats().1;
                pmm::free_frame(0x1000);
                let reserved_unchanged = pmm::stats().1 == free_before;
                match pmm::alloc_frame() {
                    Some(frame) => {
                        let free_after_alloc = pmm::stats().1;
                        pmm::free_frame(frame);
                        let free_after = pmm::stats().1;
                        pmm::free_frame(frame);
                        let free_after_double_free = pmm::stats().1;
                        println!(
                            "alokasi {:#x}: {}",
                            frame,
                            if reserved_unchanged
                                && free_after_alloc + 1 == free_before
                                && free_after == free_before
                                && free_after_double_free == free_before
                            {
                                "berhasil"
                            } else {
                                "gagal"
                            }
                        );
                    }
                    None => println!("alokasi gagal"),
                }
            }
            "heap-test" => println!(
                "heap-test: {}",
                if heap::test() { "lulus" } else { "gagal" }
            ),
            // SAFETY: breakpoint ditangani isr_handler lalu dilanjutkan.
            "ktest-bp" => unsafe { core::arch::asm!("int3") },
            "reboot" => interrupts::reboot(),
            other => println!("Perintah tidak dikenal: {}", other),
        }
    }
}

fn confirm(prompt: &str) -> bool {
    let mut input = [0; 16];
    print!("{} Ketik YES untuk konfirmasi: ", prompt);
    keyboard::read_line(&mut input).trim() == "YES"
}
