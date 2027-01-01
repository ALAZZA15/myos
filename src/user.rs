//! Ring 3 process tests loaded from an embedded ELF image.
use crate::{elf, syscall, vmm};
use core::slice;

const PAGE_SIZE: usize = 4096;
const USER_CODE: u64 = 0x4000_0000;
const USER_STACK: u64 = USER_CODE + PAGE_SIZE as u64;
const USER_STACK_TOP: u64 = USER_STACK + PAGE_SIZE as u64;
const KERNEL_READ_PROBE: [u8; 12] = [
    0x48, 0xB8, 0x00, 0x00, 0x00, 0x80, 0xFF, 0xFF, 0xFF, 0xFF, 0x8B, 0x00,
];

unsafe extern "C" {
    static initrd_user_elf_start: u8;
    static initrd_user_elf_end: u8;
    static initrd_scheduler_elf_start: u8;
    static initrd_scheduler_elf_end: u8;
    static initrd_worker_elf_start: u8;
    static initrd_worker_elf_end: u8;
    static initrd_fault_elf_start: u8;
    static initrd_fault_elf_end: u8;
}

pub fn run_test() -> Result<(), &'static str> {
    let image = embedded_user_elf()?;
    if elf::load(b"not an ELF image").is_ok() {
        return Err("ELF loader accepted a malformed image");
    }

    let address_space = vmm::create_address_space()?;
    let kernel_root = vmm::activate_address_space(&address_space);
    let loaded = match elf::load(image) {
        Ok(loaded) => loaded,
        Err(error) => {
            vmm::restore_address_space(kernel_root);
            vmm::destroy_address_space(address_space)?;
            return Err(error);
        }
    };
    syscall::reset_exit_status();
    // SAFETY: the loader validated ELF mappings; the address space has a user stack.
    unsafe { syscall::enter_user_mode(loaded.entry, loaded.stack_pointer) };
    let status = syscall::exit_status();
    vmm::restore_address_space(kernel_root);
    vmm::destroy_address_space(address_space)?;
    if status != 0 {
        return Err("ELF userspace smoke test returned a failure status");
    }
    println!("ELF64 Ring 3 loader and syscall test passed.");
    Ok(())
}

pub fn run_fault_test() -> Result<(), &'static str> {
    let status = run_image(&[0x0F, 0x0B])?;
    if status != -1 || syscall::last_user_exception() != 6 {
        return Err("faulting Ring 3 process was not terminated");
    }
    println!("Ring 3 exception recovery passed.");
    Ok(())
}

pub fn run_protection_test() -> Result<(), &'static str> {
    let status = run_image(&KERNEL_READ_PROBE)?;
    if status != -1 || syscall::last_user_exception() != 14 {
        return Err("Ring 3 accessed supervisor memory");
    }
    println!("Ring 3 supervisor-memory protection passed.");
    Ok(())
}

pub fn run_isolation_test() -> Result<(), &'static str> {
    let first = vmm::create_address_space()?;
    let kernel_root = vmm::activate_address_space(&first);
    let first_setup = (|| {
        vmm::map_user_range(USER_CODE, PAGE_SIZE, true, false)?;
        vmm::copy_to_user(USER_CODE, &[0xA5])
    })();
    vmm::restore_address_space(kernel_root);
    if let Err(error) = first_setup {
        vmm::destroy_address_space(first)?;
        return Err(error);
    }

    let second = match vmm::create_address_space() {
        Ok(second) => second,
        Err(error) => {
            vmm::destroy_address_space(first)?;
            return Err(error);
        }
    };
    let kernel_root = vmm::activate_address_space(&second);
    let second_setup = (|| {
        let mut value = [0];
        let isolated = vmm::copy_from_user(USER_CODE, &mut value).is_err();
        vmm::map_user_range(USER_CODE, PAGE_SIZE, true, false)?;
        vmm::copy_from_user(USER_CODE, &mut value)?;
        Ok(isolated && value[0] == 0)
    })();
    vmm::restore_address_space(kernel_root);
    vmm::destroy_address_space(second)?;
    vmm::destroy_address_space(first)?;
    if !second_setup? {
        return Err("userspace address space tidak terisolasi");
    }
    println!("Userspace address-space isolation passed.");
    Ok(())
}

fn run_image(image: &[u8]) -> Result<i64, &'static str> {
    if image.is_empty() || image.len() > PAGE_SIZE {
        return Err("image userspace melebihi satu halaman");
    }
    println!("Starting Ring 3 process...");
    let address_space = vmm::create_address_space()?;
    let kernel_root = vmm::activate_address_space(&address_space);
    let setup = (|| {
        vmm::map_user_range(USER_CODE, PAGE_SIZE, true, true)?;
        vmm::map_user_range(USER_STACK, PAGE_SIZE, true, false)?;
        vmm::copy_to_user(USER_CODE, image)?;
        vmm::protect_user_page(USER_CODE, false, true)
    })();
    if let Err(error) = setup {
        vmm::restore_address_space(kernel_root);
        vmm::destroy_address_space(address_space)?;
        return Err(error);
    }

    syscall::reset_exit_status();
    // SAFETY: GDT/TSS and the validated user code and stack mappings are initialized.
    unsafe { syscall::enter_user_mode(USER_CODE, USER_STACK_TOP) };

    let status = syscall::exit_status();
    vmm::restore_address_space(kernel_root);
    vmm::destroy_address_space(address_space)?;
    Ok(status)
}

fn embedded_user_elf() -> Result<&'static [u8], &'static str> {
    let start = core::ptr::addr_of!(initrd_user_elf_start);
    let end = core::ptr::addr_of!(initrd_user_elf_end);
    let image_size = (end as usize)
        .checked_sub(start as usize)
        .ok_or("rentang initrd ELF tidak valid")?;
    if image_size == 0 {
        return Err("initrd ELF kosong");
    }

    // SAFETY: linker symbols bracket the read-only ELF bytes embedded by initrd.asm.
    Ok(unsafe { slice::from_raw_parts(start, image_size) })
}

pub fn run_scheduler_test() -> Result<(), &'static str> {
    let image = embedded_scheduler_elf()?;
    crate::scheduler::run_preemption_test(image)
}

pub fn builtin_process_image(name: &str) -> Result<Option<&'static [u8]>, &'static str> {
    match name {
        "worker" | "worker.elf" => Ok(Some(embedded_worker_elf()?)),
        "fault" | "fault.elf" => Ok(Some(embedded_fault_elf()?)),
        _ => Ok(None),
    }
}

fn embedded_scheduler_elf() -> Result<&'static [u8], &'static str> {
    let start = core::ptr::addr_of!(initrd_scheduler_elf_start);
    let end = core::ptr::addr_of!(initrd_scheduler_elf_end);
    let image_size = (end as usize)
        .checked_sub(start as usize)
        .ok_or("rentang initrd ELF scheduler tidak valid")?;
    if image_size == 0 {
        return Err("initrd ELF scheduler kosong");
    }
    // SAFETY: linker symbols bracket the read-only scheduler ELF embedded by initrd.asm.
    Ok(unsafe { slice::from_raw_parts(start, image_size) })
}

fn embedded_worker_elf() -> Result<&'static [u8], &'static str> {
    let start = core::ptr::addr_of!(initrd_worker_elf_start);
    let end = core::ptr::addr_of!(initrd_worker_elf_end);
    let image_size = (end as usize)
        .checked_sub(start as usize)
        .ok_or("rentang initrd worker ELF tidak valid")?;
    if image_size == 0 {
        return Err("initrd worker ELF kosong");
    }
    // SAFETY: linker symbols bracket the read-only worker ELF embedded by initrd.asm.
    Ok(unsafe { slice::from_raw_parts(start, image_size) })
}

fn embedded_fault_elf() -> Result<&'static [u8], &'static str> {
    let start = core::ptr::addr_of!(initrd_fault_elf_start);
    let end = core::ptr::addr_of!(initrd_fault_elf_end);
    let image_size = (end as usize)
        .checked_sub(start as usize)
        .ok_or("rentang initrd fault ELF tidak valid")?;
    if image_size == 0 {
        return Err("initrd fault ELF kosong");
    }
    // SAFETY: linker symbols bracket the read-only fault-test ELF embedded by initrd.asm.
    Ok(unsafe { slice::from_raw_parts(start, image_size) })
}
