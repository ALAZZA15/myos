//! Syscall ABI untuk aplikasi Ring 3.
use crate::{driver, myosfs::MAX_FILE_SIZE, pci, vfs, vmm};
use core::slice;
use core::sync::atomic::{AtomicI64, Ordering};

const SYS_EXIT: u64 = 0;
const SYS_WRITE: u64 = 1;
const SYS_FS_WRITE: u64 = 2;
const SYS_FS_READ: u64 = 3;
const SYS_FS_DELETE: u64 = 4;
const SYS_FS_LIST: u64 = 5;
const SYS_DRIVER_PCI_ENUMERATE: u64 = driver::SYS_DRIVER_PCI_ENUMERATE;
const MAX_IO_SIZE: usize = MAX_FILE_SIZE;
const MAX_NAME_SIZE: usize = 32;

#[repr(C)]
struct SyscallFrame {
    r15: u64,
    r14: u64,
    r13: u64,
    r12: u64,
    r11: u64,
    r10: u64,
    r9: u64,
    r8: u64,
    rbp: u64,
    rdi: u64,
    rsi: u64,
    rdx: u64,
    rcx: u64,
    rbx: u64,
    rax: u64,
    rip: u64,
    cs: u64,
    rflags: u64,
    rsp: u64,
    ss: u64,
}

#[unsafe(no_mangle)]
static mut USER_KERNEL_RSP: u64 = 0;
#[unsafe(no_mangle)]
static mut USER_KERNEL_RFLAGS: u64 = 0;

static EXIT_STATUS: AtomicI64 = AtomicI64::new(0);
static LAST_USER_EXCEPTION: AtomicI64 = AtomicI64::new(-1);

unsafe extern "C" {
    pub fn enter_user_mode(entry: u64, stack: u64);
    pub fn enter_scheduled_user_mode(entry: u64, stack: u64);
}

pub fn reset_exit_status() {
    EXIT_STATUS.store(0, Ordering::Release);
    LAST_USER_EXCEPTION.store(-1, Ordering::Release);
}

pub fn exit_status() -> i64 {
    EXIT_STATUS.load(Ordering::Acquire)
}

pub fn abort_user(exception: u64) {
    EXIT_STATUS.store(-1, Ordering::Release);
    LAST_USER_EXCEPTION.store(exception as i64, Ordering::Release);
}

pub fn last_user_exception() -> i64 {
    LAST_USER_EXCEPTION.load(Ordering::Acquire)
}

#[unsafe(no_mangle)]
extern "C" fn syscall_dispatch(frame: *mut SyscallFrame) -> u64 {
    let Some(frame) = (unsafe { frame.as_mut() }) else {
        return 0;
    };

    match frame.rax {
        SYS_EXIT => {
            if crate::scheduler::is_active() {
                crate::scheduler::exit_current(frame.rdi as i64);
                return 2;
            }
            EXIT_STATUS.store(frame.rdi as i64, Ordering::Release);
            1
        }
        SYS_WRITE => {
            frame.rax = syscall_write(frame);
            0
        }
        SYS_FS_WRITE => {
            frame.rax = syscall_fs_write(frame);
            0
        }
        SYS_FS_READ => {
            frame.rax = syscall_fs_read(frame);
            0
        }
        SYS_FS_DELETE => {
            frame.rax = syscall_fs_delete(frame);
            0
        }
        SYS_FS_LIST => {
            frame.rax = syscall_fs_list(frame);
            0
        }
        SYS_DRIVER_PCI_ENUMERATE => {
            frame.rax = syscall_driver_pci_enumerate(frame);
            0
        }
        _ => {
            frame.rax = errno(38);
            0
        }
    }
}

fn syscall_driver_pci_enumerate(frame: &SyscallFrame) -> u64 {
    let Ok(capacity) = usize::try_from(frame.rsi) else {
        return errno(22);
    };
    let Ok(offset) = usize::try_from(frame.rdx) else {
        return errno(22);
    };
    if capacity > driver::MAX_USER_PCI_DEVICES {
        return errno(22);
    }

    let mut devices = [pci::PciDeviceInfo::EMPTY; driver::MAX_USER_PCI_DEVICES];
    let mut count = 0;
    let mut device_index = 0;
    pci::enumerate(|device| {
        if device_index >= offset && count < capacity {
            devices[count] = *device;
            count += 1;
        }
        device_index += 1;
    });
    let byte_length = count * core::mem::size_of::<pci::PciDeviceInfo>();
    // SAFETY: PciDeviceInfo has an explicit, fully initialized 72-byte C layout.
    let bytes = unsafe { slice::from_raw_parts(devices.as_ptr().cast::<u8>(), byte_length) };
    if vmm::copy_to_user(frame.rdi, bytes).is_err() {
        return errno(14);
    }
    count as u64
}

fn syscall_write(frame: &SyscallFrame) -> u64 {
    if frame.rdi != 1 {
        return errno(9);
    }
    let Ok(length) = usize::try_from(frame.rdx) else {
        return errno(22);
    };
    if length > MAX_IO_SIZE {
        return errno(22);
    }

    let mut buffer = [0; MAX_IO_SIZE];
    if vmm::copy_from_user(frame.rsi, &mut buffer[..length]).is_err() {
        return errno(14);
    }
    let Ok(text) = core::str::from_utf8(&buffer[..length]) else {
        return errno(84);
    };
    print!("{}", text);
    length as u64
}

fn syscall_fs_write(frame: &SyscallFrame) -> u64 {
    let Ok(path_length) = usize::try_from(frame.rsi) else {
        return errno(22);
    };
    let Ok(data_length) = usize::try_from(frame.rcx) else {
        return errno(22);
    };
    if path_length == 0 || path_length > MAX_NAME_SIZE || data_length > MAX_FILE_SIZE {
        return errno(22);
    }

    let mut path_buffer = [0; MAX_NAME_SIZE];
    let path = match copy_path(frame.rdi, path_length, &mut path_buffer) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let mut contents = [0; MAX_FILE_SIZE];
    if vmm::copy_from_user(frame.rdx, &mut contents[..data_length]).is_err() {
        return errno(14);
    }
    match vfs::write(path, &contents[..data_length]) {
        Ok(()) => 0,
        Err(error) => fs_errno(error),
    }
}

fn syscall_fs_read(frame: &SyscallFrame) -> u64 {
    let Ok(path_length) = usize::try_from(frame.rsi) else {
        return errno(22);
    };
    let Ok(capacity) = usize::try_from(frame.rcx) else {
        return errno(22);
    };
    if path_length == 0 || path_length > MAX_NAME_SIZE || capacity > MAX_FILE_SIZE {
        return errno(22);
    }

    let mut path_buffer = [0; MAX_NAME_SIZE];
    let path = match copy_path(frame.rdi, path_length, &mut path_buffer) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let mut contents = [0; MAX_FILE_SIZE];
    let length = match vfs::read(path, &mut contents) {
        Ok(length) => length,
        Err(error) => return fs_errno(error),
    };
    if length > capacity {
        return errno(28);
    }
    if vmm::copy_to_user(frame.rdx, &contents[..length]).is_err() {
        return errno(14);
    }
    length as u64
}

fn syscall_fs_delete(frame: &SyscallFrame) -> u64 {
    let Ok(path_length) = usize::try_from(frame.rsi) else {
        return errno(22);
    };
    if path_length == 0 || path_length > MAX_NAME_SIZE {
        return errno(22);
    }
    let mut path_buffer = [0; MAX_NAME_SIZE];
    let _path = match copy_path(frame.rdi, path_length, &mut path_buffer) {
        Ok(path) => path,
        Err(error) => return error,
    };
    errno(1)
}

fn syscall_fs_list(frame: &SyscallFrame) -> u64 {
    let Ok(capacity) = usize::try_from(frame.rsi) else {
        return errno(22);
    };
    let mut listing = [0; (MAX_NAME_SIZE + 1) * crate::myosfs::MAX_FILES];
    let mut length = 0;
    vfs::list(|name, _| {
        if length + name.len() + 1 <= listing.len() {
            listing[length..length + name.len()].copy_from_slice(name.as_bytes());
            length += name.len();
            listing[length] = b'\n';
            length += 1;
        }
    });
    if length > capacity {
        return errno(28);
    }
    if vmm::copy_to_user(frame.rdi, &listing[..length]).is_err() {
        return errno(14);
    }
    length as u64
}

fn copy_path<'a>(
    address: u64,
    length: usize,
    buffer: &'a mut [u8; MAX_NAME_SIZE],
) -> Result<&'a str, u64> {
    if vmm::copy_from_user(address, &mut buffer[..length]).is_err() {
        return Err(errno(14));
    }
    core::str::from_utf8(&buffer[..length]).map_err(|_| errno(22))
}

fn fs_errno(error: vfs::FsError) -> u64 {
    match error {
        vfs::FsError::InvalidPath => errno(22),
        vfs::FsError::NotFound => errno(2),
        vfs::FsError::FileTooLarge => errno(27),
        vfs::FsError::NoSpace => errno(28),
        vfs::FsError::BufferTooSmall => errno(28),
        vfs::FsError::IoError => errno(5),
    }
}

const fn errno(code: i64) -> u64 {
    (-code) as u64
}
