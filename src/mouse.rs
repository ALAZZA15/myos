//! Mouse PS/2 3-byte packet melalui IRQ12.
use crate::{
    driver::{DeviceDescriptor, Driver, PlatformDevice},
    framebuffer,
    port::{inb, outb},
};
use core::sync::atomic::{AtomicI32, AtomicU8, Ordering};

const DATA_PORT: u16 = 0x60;
const STATUS_PORT: u16 = 0x64;
const WAIT_LIMIT: usize = 1_000_000;

static PACKET: [AtomicU8; 3] = [const { AtomicU8::new(0) }; 3];
static PACKET_INDEX: AtomicU8 = AtomicU8::new(0);
static X: AtomicI32 = AtomicI32::new(0);
static Y: AtomicI32 = AtomicI32::new(0);
static MAX_X: AtomicI32 = AtomicI32::new(1023);
static MAX_Y: AtomicI32 = AtomicI32::new(767);
static BUTTONS: AtomicU8 = AtomicU8::new(0);

pub struct Ps2MouseDriver;

pub static DRIVER: Ps2MouseDriver = Ps2MouseDriver;

impl Driver for Ps2MouseDriver {
    fn name(&self) -> &'static str {
        "ps2-mouse"
    }

    fn matches(&self, device: &DeviceDescriptor) -> bool {
        matches!(device, DeviceDescriptor::Platform(PlatformDevice::Ps2Mouse))
    }

    fn probe(&self, _device: &DeviceDescriptor) -> Result<(), &'static str> {
        init()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MouseState {
    pub x: i32,
    pub y: i32,
    pub buttons: u8,
}

pub fn init() -> Result<(), &'static str> {
    let (width, height) = framebuffer::dimensions().unwrap_or((1024, 768));
    let max_x = width.saturating_sub(1).min(i32::MAX as usize) as i32;
    let max_y = height.saturating_sub(1).min(i32::MAX as usize) as i32;
    MAX_X.store(max_x, Ordering::Relaxed);
    MAX_Y.store(max_y, Ordering::Relaxed);
    X.store(max_x / 2, Ordering::Relaxed);
    Y.store(max_y / 2, Ordering::Relaxed);

    controller_command(0xA8)?;
    controller_command(0x20)?;
    let mut command_byte = wait_output()?;
    command_byte = (command_byte | 0x02) & !0x20;
    controller_command(0x60)?;
    controller_data(command_byte)?;
    mouse_command(0xF6)?;
    mouse_command(0xF4)?;
    Ok(())
}

pub fn state() -> MouseState {
    MouseState {
        x: X.load(Ordering::Acquire),
        y: Y.load(Ordering::Acquire),
        buttons: BUTTONS.load(Ordering::Acquire),
    }
}

pub fn on_irq() {
    // SAFETY: this handler runs for IRQ12 and reads the PS/2 controller ports.
    let status = unsafe { inb(STATUS_PORT) };
    if status & 0x20 == 0 {
        return;
    }
    let byte = unsafe { inb(DATA_PORT) };
    let index = PACKET_INDEX.load(Ordering::Relaxed) as usize;
    if index == 0 && byte & 0x08 == 0 {
        return;
    }
    PACKET[index].store(byte, Ordering::Relaxed);
    if index < 2 {
        PACKET_INDEX.store((index + 1) as u8, Ordering::Relaxed);
        return;
    }
    PACKET_INDEX.store(0, Ordering::Relaxed);

    let flags = PACKET[0].load(Ordering::Relaxed);
    if flags & 0xC0 != 0 {
        return;
    }
    let delta_x = PACKET[1].load(Ordering::Relaxed) as i8 as i32;
    let delta_y = PACKET[2].load(Ordering::Relaxed) as i8 as i32;
    let max_x = MAX_X.load(Ordering::Relaxed);
    let max_y = MAX_Y.load(Ordering::Relaxed);
    let next_x = (X.load(Ordering::Relaxed) + delta_x).clamp(0, max_x);
    let next_y = (Y.load(Ordering::Relaxed) - delta_y).clamp(0, max_y);
    X.store(next_x, Ordering::Release);
    Y.store(next_y, Ordering::Release);
    BUTTONS.store(flags & 0x07, Ordering::Release);
}

fn mouse_command(command: u8) -> Result<(), &'static str> {
    controller_command(0xD4)?;
    controller_data(command)?;
    match wait_output()? {
        0xFA => Ok(()),
        _ => Err("mouse PS/2 tidak mengakui perintah"),
    }
}

fn controller_command(command: u8) -> Result<(), &'static str> {
    wait_input_empty()?;
    // SAFETY: ring 0 writes a command to the PS/2 controller status port.
    unsafe { outb(STATUS_PORT, command) };
    Ok(())
}

fn controller_data(data: u8) -> Result<(), &'static str> {
    wait_input_empty()?;
    // SAFETY: ring 0 writes data to the PS/2 controller data port.
    unsafe { outb(DATA_PORT, data) };
    Ok(())
}

fn wait_input_empty() -> Result<(), &'static str> {
    for _ in 0..WAIT_LIMIT {
        // SAFETY: ring 0 polls the PS/2 controller status port.
        if unsafe { inb(STATUS_PORT) } & 0x02 == 0 {
            return Ok(());
        }
        core::hint::spin_loop();
    }
    Err("controller PS/2 tidak siap menerima data")
}

fn wait_output() -> Result<u8, &'static str> {
    for _ in 0..WAIT_LIMIT {
        // SAFETY: ring 0 polls the PS/2 controller status port.
        if unsafe { inb(STATUS_PORT) } & 0x01 != 0 {
            // SAFETY: the status port indicates a byte is ready in the data port.
            return Ok(unsafe { inb(DATA_PORT) });
        }
        core::hint::spin_loop();
    }
    Err("controller PS/2 tidak mengirim balasan")
}
