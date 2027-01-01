//! Output ke VGA text mode dan serial COM1.
use crate::port::{inb, outb};
use crate::sync::IrqLock;
use core::fmt::{self, Write};

const COM1: u16 = 0x3F8;
const WIDTH: usize = 80;
const HEIGHT: usize = 25;
const VGA: *mut u16 = 0xB8000 as *mut u16;
const COLOR: u16 = 0x0A00;

struct Console {
    row: usize,
    col: usize,
}

static CONSOLE: IrqLock<Console> = IrqLock::new(Console { row: 0, col: 0 });

impl Console {
    fn cell(&mut self, row: usize, col: usize, value: u16) {
        // SAFETY: indeks selalu di dalam buffer 80x25.
        unsafe { VGA.add(row * WIDTH + col).write_volatile(value) }
    }

    fn clear(&mut self) {
        for row in 0..HEIGHT {
            for col in 0..WIDTH {
                self.cell(row, col, COLOR | b' ' as u16);
            }
        }
        self.row = 0;
        self.col = 0;
    }

    fn newline(&mut self) {
        self.col = 0;
        if self.row + 1 < HEIGHT {
            self.row += 1;
            return;
        }
        for i in 0..WIDTH * (HEIGHT - 1) {
            // SAFETY: sumber dan tujuan di dalam buffer VGA.
            unsafe {
                VGA.add(i)
                    .write_volatile(VGA.add(i + WIDTH).read_volatile())
            }
        }
        for col in 0..WIDTH {
            self.cell(HEIGHT - 1, col, COLOR | b' ' as u16);
        }
    }

    fn put(&mut self, byte: u8) {
        if byte == b'\n' {
            serial_put(b'\r');
        }
        serial_put(byte);
        match byte {
            b'\n' => self.newline(),
            8 => {
                if self.col > 0 {
                    self.col -= 1;
                    let (row, col) = (self.row, self.col);
                    self.cell(row, col, COLOR | b' ' as u16);
                    serial_put(b' ');
                    serial_put(8);
                }
            }
            _ => {
                let (row, col) = (self.row, self.col);
                self.cell(row, col, COLOR | byte as u16);
                self.col += 1;
                if self.col == WIDTH {
                    self.newline();
                }
            }
        }
    }
}

impl Write for Console {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        s.bytes().for_each(|b| self.put(b));
        Ok(())
    }
}

fn serial_put(byte: u8) {
    unsafe {
        while inb(COM1 + 5) & 0x20 == 0 {}
        outb(COM1, byte);
    }
}

pub fn serial_read() -> Option<u8> {
    unsafe { (inb(COM1 + 5) & 1 != 0).then(|| inb(COM1)) }
}

pub fn init() {
    unsafe {
        for (reg, value) in [
            (1, 0x00),
            (3, 0x80),
            (0, 0x03),
            (1, 0x00),
            (3, 0x03),
            (2, 0xC7),
            (4, 0x0B),
        ] {
            outb(COM1 + reg, value);
        }
    }
    clear();
}

pub fn clear() {
    CONSOLE.with(Console::clear);
}

pub fn print(args: fmt::Arguments) {
    CONSOLE.with(|c| {
        let _ = c.write_fmt(args);
    });
}

macro_rules! print {
    ($($arg:tt)*) => { $crate::console::print(format_args!($($arg)*)) };
}

macro_rules! println {
    () => { print!("\n") };
    ($($arg:tt)*) => { print!("{}\n", format_args!($($arg)*)) };
}
