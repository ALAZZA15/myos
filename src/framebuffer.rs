//! Framebuffer RGB 32-bit yang disediakan GRUB melalui Multiboot 1.
use crate::{
    driver::{DeviceDescriptor, Driver, PlatformDevice},
    heap,
    sync::IrqLock,
    vmm,
};
use core::alloc::Layout;
use core::sync::atomic::{AtomicUsize, Ordering};

const PAGE_SIZE: u64 = 4096;
const FRAMEBUFFER_VIRTUAL_BASE: u64 = 0xFFFF_A000_0000_0000;
const MAX_FRAMEBUFFER_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Copy)]
struct ColorField {
    position: u8,
    size: u8,
}

pub struct Framebuffer {
    pixels: usize,
    backbuffer: usize,
    width: usize,
    height: usize,
    pitch: usize,
    red: ColorField,
    green: ColorField,
    blue: ColorField,
}

impl Framebuffer {
    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    pub fn fill(&mut self, color: (u8, u8, u8)) {
        self.fill_rect(0, 0, self.width, self.height, color);
    }

    pub fn fill_rect(
        &mut self,
        x: usize,
        y: usize,
        width: usize,
        height: usize,
        color: (u8, u8, u8),
    ) {
        let end_x = x.saturating_add(width).min(self.width);
        let end_y = y.saturating_add(height).min(self.height);
        let start_x = x.min(self.width);
        let start_y = y.min(self.height);
        let pixel = self.encode(color);
        for row in start_y..end_y {
            let row_start = row * self.width;
            for column in start_x..end_x {
                // SAFETY: clipped coordinates index the backbuffer allocated for width * height.
                unsafe { ((self.backbuffer as *mut u32).add(row_start + column)).write(pixel) };
            }
        }
    }

    pub fn invert_pixel(&mut self, x: usize, y: usize) {
        if x >= self.width || y >= self.height {
            return;
        }
        let index = y * self.width + x;
        // SAFETY: coordinates are inside the backbuffer dimensions.
        unsafe {
            let pixel = (self.backbuffer as *mut u32).add(index);
            pixel.write(pixel.read() ^ 0x00FF_FFFF);
        }
    }

    pub fn blit_rgb24_scaled(
        &mut self,
        x: usize,
        y: usize,
        width: usize,
        height: usize,
        source_width: usize,
        source_height: usize,
        rgb: &[u8],
    ) -> Result<(), &'static str> {
        let source_pixels = source_width
            .checked_mul(source_height)
            .and_then(|count| count.checked_mul(3))
            .ok_or("ukuran wallpaper overflow")?;
        if source_width == 0 || source_height == 0 || rgb.len() != source_pixels {
            return Err("data wallpaper RGB tidak valid");
        }

        let end_x = x.saturating_add(width).min(self.width);
        let end_y = y.saturating_add(height).min(self.height);
        for target_y in y.min(self.height)..end_y {
            let source_y = (target_y - y) * source_height / height.max(1);
            for target_x in x.min(self.width)..end_x {
                let source_x = (target_x - x) * source_width / width.max(1);
                let offset = (source_y * source_width + source_x) * 3;
                let color = (rgb[offset], rgb[offset + 1], rgb[offset + 2]);
                let index = target_y * self.width + target_x;
                // SAFETY: clipped target coordinates index the allocated backbuffer.
                unsafe {
                    ((self.backbuffer as *mut u32).add(index)).write(self.encode(color));
                }
            }
        }
        Ok(())
    }

    pub fn blit_rgba32_scaled(
        &mut self,
        x: usize,
        y: usize,
        width: usize,
        height: usize,
        source_width: usize,
        source_height: usize,
        rgba: &[u8],
    ) -> Result<(), &'static str> {
        let source_pixels = source_width
            .checked_mul(source_height)
            .and_then(|count| count.checked_mul(4))
            .ok_or("ukuran sprite overflow")?;
        if source_width == 0 || source_height == 0 || rgba.len() != source_pixels {
            return Err("data sprite RGBA tidak valid");
        }

        let end_x = x.saturating_add(width).min(self.width);
        let end_y = y.saturating_add(height).min(self.height);
        for target_y in y.min(self.height)..end_y {
            let source_y = (target_y - y) * source_height / height.max(1);
            for target_x in x.min(self.width)..end_x {
                let source_x = (target_x - x) * source_width / width.max(1);
                let offset = (source_y * source_width + source_x) * 4;
                let alpha = u32::from(rgba[offset + 3]);
                if alpha == 0 {
                    continue;
                }

                let index = target_y * self.width + target_x;
                // SAFETY: clipped target coordinates index the allocated backbuffer.
                unsafe {
                    let pixel = (self.backbuffer as *mut u32).add(index);
                    let background = pixel.read();
                    let blend = |source: u8, field: ColorField| {
                        let max = (1u32 << field.size) - 1;
                        let background = ((background >> field.position) & max) * 255 / max;
                        ((u32::from(source) * alpha + background * (255 - alpha)) / 255) as u8
                    };
                    let color = (
                        blend(rgba[offset], self.red),
                        blend(rgba[offset + 1], self.green),
                        blend(rgba[offset + 2], self.blue),
                    );
                    pixel.write(self.encode(color));
                }
            }
        }
        Ok(())
    }

    fn present(&self) {
        for row in 0..self.height {
            let source = row * self.width;
            let target = row * (self.pitch / 4);
            for column in 0..self.width {
                // SAFETY: source is in the allocated backbuffer; target is inside the mapped
                // framebuffer and uses its validated pitch and dimensions.
                unsafe {
                    let pixel = ((self.backbuffer as *const u32).add(source + column)).read();
                    ((self.pixels as *mut u32).add(target + column)).write_volatile(pixel);
                }
            }
        }
    }

    pub fn draw_text(&mut self, x: usize, y: usize, text: &str, color: (u8, u8, u8)) {
        self.draw_text_scaled(x, y, text, color, 1);
    }

    pub fn draw_text_scaled(
        &mut self,
        mut x: usize,
        y: usize,
        text: &str,
        color: (u8, u8, u8),
        scale: usize,
    ) {
        if scale == 0 {
            return;
        }
        for character in text.bytes() {
            let rows = glyph(character.to_ascii_uppercase());
            for (row, bits) in rows.iter().enumerate() {
                for column in 0..5 {
                    if bits & (1 << (4 - column)) != 0 {
                        self.fill_rect(
                            x.saturating_add(column * scale),
                            y.saturating_add(row * scale),
                            scale,
                            scale,
                            color,
                        );
                    }
                }
            }
            x = x.saturating_add(6 * scale);
        }
    }

    fn encode(&self, color: (u8, u8, u8)) -> u32 {
        component(color.0, self.red)
            | component(color.1, self.green)
            | component(color.2, self.blue)
    }
}

static FRAMEBUFFER: IrqLock<Option<Framebuffer>> = IrqLock::new(None);
static BOOT_INFO: AtomicUsize = AtomicUsize::new(0);

pub struct GrubFramebufferDriver;

pub static DRIVER: GrubFramebufferDriver = GrubFramebufferDriver;

impl Driver for GrubFramebufferDriver {
    fn name(&self) -> &'static str {
        "grub-framebuffer"
    }

    fn matches(&self, device: &DeviceDescriptor) -> bool {
        matches!(
            device,
            DeviceDescriptor::Platform(PlatformDevice::Framebuffer)
        )
    }

    fn probe(&self, device: &DeviceDescriptor) -> Result<(), &'static str> {
        let DeviceDescriptor::Platform(PlatformDevice::Framebuffer) = device else {
            return Err("descriptor framebuffer tidak valid");
        };
        let mbi = BOOT_INFO.load(Ordering::Acquire);
        if mbi == 0 {
            return Err("Multiboot info framebuffer belum tersedia");
        }
        // SAFETY: the kernel passes the valid Multiboot information pointer from GRUB.
        unsafe { init(mbi) }
    }
}

/// # Safety
/// `mbi` must be the valid Multiboot information pointer supplied by GRUB.
pub unsafe fn set_boot_info(mbi: usize) {
    BOOT_INFO.store(mbi, Ordering::Release);
}

/// # Safety
/// `mbi` harus menunjuk struktur Multiboot 1 valid yang dapat diakses.
pub unsafe fn init(mbi: usize) -> Result<(), &'static str> {
    let flags = unsafe { read_u32(mbi, 0) };
    if flags & (1 << 12) == 0 {
        return Err("GRUB tidak menyediakan framebuffer");
    }

    let physical_address = unsafe { read_u64(mbi, 88) };
    let pitch = unsafe { read_u32(mbi, 96) as usize };
    let width = unsafe { read_u32(mbi, 100) as usize };
    let height = unsafe { read_u32(mbi, 104) as usize };
    let bits_per_pixel = unsafe { read_u8(mbi, 108) };
    let kind = unsafe { read_u8(mbi, 109) };
    if bits_per_pixel != 32 || kind != 1 || width == 0 || height == 0 || pitch % 4 != 0 {
        return Err("hanya framebuffer RGB 32-bit yang didukung");
    }

    let mut red = ColorField {
        position: unsafe { read_u8(mbi, 110) },
        size: unsafe { read_u8(mbi, 111) },
    };
    let mut green = ColorField {
        position: unsafe { read_u8(mbi, 112) },
        size: unsafe { read_u8(mbi, 113) },
    };
    let mut blue = ColorField {
        position: unsafe { read_u8(mbi, 114) },
        size: unsafe { read_u8(mbi, 115) },
    };
    // Some GRUB modes omit the low channel's mask size; infer only its unclaimed gap.
    if red.size == 0 && red.position < green.position && red.position < blue.position {
        let next_channel = green.position.min(blue.position);
        let inferred_size = next_channel - red.position;
        if inferred_size <= 8 {
            red.size = inferred_size;
        }
    }
    // QEMU's GRUB mode reports its BGR byte layout as RGB; normalize that common mode
    // to the byte order used by the framebuffer memory mapping.
    if (red.position, green.position, blue.position) == (0, 16, 8)
        && (red.size, green.size, blue.size) == (8, 8, 8)
    {
        red.position = 16;
        green.position = 8;
        blue.position = 0;
    }
    if !valid_field(red) || !valid_field(green) || !valid_field(blue) {
        return Err("layout warna framebuffer tidak valid");
    }

    let Some(minimum_pitch) = width.checked_mul(4) else {
        return Err("lebar framebuffer overflow");
    };
    if pitch < minimum_pitch {
        return Err("pitch framebuffer lebih kecil dari lebar layar");
    }
    let Some(framebuffer_bytes) = pitch.checked_mul(height) else {
        return Err("ukuran framebuffer overflow");
    };
    if framebuffer_bytes > MAX_FRAMEBUFFER_BYTES {
        return Err("framebuffer melebihi batas 64 MiB");
    }

    let physical_base = physical_address & !(PAGE_SIZE - 1);
    let offset = (physical_address - physical_base) as usize;
    let Some(mapped_bytes) = offset
        .checked_add(framebuffer_bytes)
        .and_then(|bytes| bytes.checked_add(PAGE_SIZE as usize - 1))
        .map(|bytes| bytes & !(PAGE_SIZE as usize - 1))
    else {
        return Err("rentang framebuffer overflow");
    };
    vmm::map_mmio_range(FRAMEBUFFER_VIRTUAL_BASE, physical_base, mapped_bytes)?;

    let pixel_count = width
        .checked_mul(height)
        .ok_or("ukuran backbuffer overflow")?;
    let layout = Layout::array::<u32>(pixel_count).map_err(|_| "ukuran backbuffer tidak valid")?;
    let backbuffer = heap::allocate(layout).ok_or("heap tidak cukup untuk backbuffer")?;
    // SAFETY: allocation is valid for pixel_count u32 values and remains owned by the
    // framebuffer for its lifetime.
    unsafe {
        backbuffer
            .as_ptr()
            .cast::<u32>()
            .write_bytes(0, pixel_count)
    };

    FRAMEBUFFER.with(|framebuffer| {
        *framebuffer = Some(Framebuffer {
            pixels: (FRAMEBUFFER_VIRTUAL_BASE as usize) + offset,
            backbuffer: backbuffer.as_ptr() as usize,
            width,
            height,
            pitch,
            red,
            green,
            blue,
        });
    });
    Ok(())
}

pub fn with<R>(f: impl FnOnce(&mut Framebuffer) -> R) -> Option<R> {
    FRAMEBUFFER.with(|framebuffer| {
        framebuffer.as_mut().map(|screen| {
            let result = f(screen);
            screen.present();
            result
        })
    })
}

pub fn dimensions() -> Option<(usize, usize)> {
    FRAMEBUFFER.with(|framebuffer| framebuffer.as_ref().map(|fb| (fb.width, fb.height)))
}

fn valid_field(field: ColorField) -> bool {
    field.size != 0 && field.size <= 8 && field.position as u16 + field.size as u16 <= 32
}

fn component(value: u8, field: ColorField) -> u32 {
    let max = (1u32 << field.size) - 1;
    ((u32::from(value) * max / 255) & max) << field.position
}

unsafe fn read_u8(base: usize, offset: usize) -> u8 {
    // SAFETY: caller guarantees a valid Multiboot information structure.
    unsafe { ((base + offset) as *const u8).read_unaligned() }
}

unsafe fn read_u32(base: usize, offset: usize) -> u32 {
    // SAFETY: caller guarantees a valid Multiboot information structure.
    unsafe { ((base + offset) as *const u32).read_unaligned() }
}

unsafe fn read_u64(base: usize, offset: usize) -> u64 {
    // SAFETY: caller guarantees a valid Multiboot information structure.
    unsafe { ((base + offset) as *const u64).read_unaligned() }
}

fn glyph(character: u8) -> [u8; 7] {
    match character {
        b'A' => [
            0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        b'B' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110,
        ],
        b'C' => [
            0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110,
        ],
        b'D' => [
            0b11110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11110,
        ],
        b'E' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111,
        ],
        b'F' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        b'G' => [
            0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01110,
        ],
        b'H' => [
            0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        b'I' => [
            0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b11111,
        ],
        b'J' => [
            0b00111, 0b00010, 0b00010, 0b00010, 0b10010, 0b10010, 0b01100,
        ],
        b'K' => [
            0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001,
        ],
        b'L' => [
            0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111,
        ],
        b'M' => [
            0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001,
        ],
        b'N' => [
            0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001,
        ],
        b'O' => [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        b'P' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        b'Q' => [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101,
        ],
        b'R' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001,
        ],
        b'S' => [
            0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        b'T' => [
            0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        b'U' => [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        b'V' => [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100,
        ],
        b'W' => [
            0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b10101, 0b01010,
        ],
        b'X' => [
            0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001,
        ],
        b'Y' => [
            0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        b'Z' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111,
        ],
        b'0' => [
            0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110,
        ],
        b'1' => [
            0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        b'2' => [
            0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b01000, 0b11111,
        ],
        b'3' => [
            0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        b'4' => [
            0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
        ],
        b'5' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b00001, 0b00001, 0b11110,
        ],
        b'6' => [
            0b01110, 0b10000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110,
        ],
        b'7' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
        ],
        b'8' => [
            0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
        ],
        b'9' => [
            0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00001, 0b01110,
        ],
        b' ' => [0; 7],
        b'-' => [0, 0, 0, 0b11111, 0, 0, 0],
        b':' => [0, 0b00100, 0b00100, 0, 0b00100, 0b00100, 0],
        b'.' => [0, 0, 0, 0, 0, 0b01100, 0b01100],
        b'/' => [
            0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000,
        ],
        b'%' => [
            0b11001, 0b11010, 0b00100, 0b01000, 0b10110, 0b00110, 0b00000,
        ],
        b'>' => [
            0b10000, 0b01000, 0b00100, 0b00010, 0b00100, 0b01000, 0b10000,
        ],
        b'<' => [
            0b00001, 0b00010, 0b00100, 0b01000, 0b00100, 0b00010, 0b00001,
        ],
        b'_' => [0, 0, 0, 0, 0, 0, 0b11111],
        b'?' => [0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0, 0b00100],
        b'!' => [0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0, 0b00100],
        b'=' => [0, 0b11111, 0, 0b11111, 0, 0, 0],
        b'+' => [0, 0b00100, 0b00100, 0b11111, 0b00100, 0b00100, 0],
        _ => [0; 7],
    }
}
