//! Keyboard PS/2 (scan code set 1) dengan fallback input serial.
use crate::{
    driver::{DeviceDescriptor, Driver, PlatformDevice},
    port::{inb, outb},
};
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};

const SIZE: usize = 256;
static QUEUE: [AtomicU8; SIZE] = [const { AtomicU8::new(0) }; SIZE];
static HEAD: AtomicUsize = AtomicUsize::new(0);
static TAIL: AtomicUsize = AtomicUsize::new(0);
static SHIFT: AtomicBool = AtomicBool::new(false);
static CAPS: AtomicBool = AtomicBool::new(false);
static EXTENDED: AtomicBool = AtomicBool::new(false);

pub struct Ps2KeyboardDriver;

pub static DRIVER: Ps2KeyboardDriver = Ps2KeyboardDriver;

impl Driver for Ps2KeyboardDriver {
    fn name(&self) -> &'static str {
        "ps2-keyboard"
    }

    fn matches(&self, device: &DeviceDescriptor) -> bool {
        matches!(
            device,
            DeviceDescriptor::Platform(PlatformDevice::Ps2Keyboard)
        )
    }

    fn probe(&self, _device: &DeviceDescriptor) -> Result<(), &'static str> {
        init();
        Ok(())
    }
}

// Indeks = scan code 0x00..0x39.
const NORMAL: &[u8; 58] =
    b"\0\x1b1234567890-=\x08\tqwertyuiop[]\n\0asdfghjkl;'`\0\\zxcvbnm,./\0*\0 ";
const SHIFTED: &[u8; 58] =
    b"\0\x1b!@#$%^&*()_+\x08\tQWERTYUIOP{}\n\0ASDFGHJKL:\"~\0|ZXCVBNM<>?\0*\0 ";

pub fn init() {
    // SAFETY: ring 0 drains the PS/2 controller's documented status/data ports.
    unsafe {
        while inb(0x64) & 1 != 0 {
            inb(0x60);
        }
        outb(0x80, 0);
    }
}

pub fn on_irq() {
    // SAFETY: this handler runs for IRQ1 and reads the PS/2 keyboard data port.
    let code = unsafe { inb(0x60) };
    if code == 0xE0 {
        EXTENDED.store(true, Ordering::Relaxed);
        return;
    }
    if EXTENDED.swap(false, Ordering::Relaxed) {
        return;
    }
    match code {
        0x2A | 0x36 => SHIFT.store(true, Ordering::Relaxed),
        0xAA | 0xB6 => SHIFT.store(false, Ordering::Relaxed),
        0x3A => {
            CAPS.fetch_xor(true, Ordering::Relaxed);
        }
        _ => {
            let shift = SHIFT.load(Ordering::Relaxed);
            let table = if shift { SHIFTED } else { NORMAL };
            let Some(&c) = table.get(code as usize) else {
                return;
            };
            let flip = c.is_ascii_alphabetic() && CAPS.load(Ordering::Relaxed);
            let c = if flip { c ^ 0x20 } else { c };
            if c != 0 {
                push(c);
            }
        }
    }
}

fn push(c: u8) {
    let head = HEAD.load(Ordering::Relaxed);
    let next = (head + 1) % SIZE;
    if next != TAIL.load(Ordering::Acquire) {
        QUEUE[head].store(c, Ordering::Relaxed);
        HEAD.store(next, Ordering::Release);
    }
}

fn pop() -> Option<u8> {
    let tail = TAIL.load(Ordering::Relaxed);
    if tail == HEAD.load(Ordering::Acquire) {
        return None;
    }
    let c = QUEUE[tail].load(Ordering::Relaxed);
    TAIL.store((tail + 1) % SIZE, Ordering::Release);
    Some(c)
}

pub fn read_char() -> u8 {
    loop {
        if let Some(character) = try_read_char() {
            return character;
        }
        crate::interrupts::wait();
    }
}

pub fn try_read_char() -> Option<u8> {
    pop().or_else(|| {
        crate::console::serial_read().map(|character| match character {
            b'\r' => b'\n',
            0x7F => 8,
            other => other,
        })
    })
}

pub fn read_line(buffer: &mut [u8]) -> &str {
    let mut len = 0;
    loop {
        match read_char() {
            b'\n' => break,
            8 if len > 0 => {
                len -= 1;
                print!("\x08");
            }
            c @ 0x20..=0x7E if len < buffer.len() => {
                buffer[len] = c;
                len += 1;
                print!("{}", c as char);
            }
            _ => {}
        }
    }
    println!();
    core::str::from_utf8(&buffer[..len]).unwrap_or("")
}
