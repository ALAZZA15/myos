//! Physical memory manager berbasis bitmap (bit 1 = terpakai).
use crate::sync::IrqLock;

pub const FRAME_SIZE: u64 = 4096;
const DIRECT_MAP_LIMIT: u64 = 1 << 30;
const MAX_FRAMES: usize = (DIRECT_MAP_LIMIT / FRAME_SIZE) as usize;
const BITMAP_WORDS: usize = MAX_FRAMES / 64;

struct Pmm {
    bitmap: [u64; BITMAP_WORDS],
    allocated: [u64; BITMAP_WORDS],
    total: usize,
    free: usize,
}

static PMM: IrqLock<Pmm> = IrqLock::new(Pmm {
    bitmap: [u64::MAX; BITMAP_WORDS],
    allocated: [0; BITMAP_WORDS],
    total: 0,
    free: 0,
});

impl Pmm {
    fn set_used(&mut self, frame: usize, used: bool) {
        let (word, mask) = (frame / 64, 1u64 << (frame % 64));
        let was_used = self.bitmap[word] & mask != 0;
        if used && !was_used {
            self.bitmap[word] |= mask;
            self.free -= 1;
        } else if !used && was_used {
            self.bitmap[word] &= !mask;
            self.free += 1;
        }
    }

    fn set_allocated(&mut self, frame: usize, allocated: bool) {
        let (word, mask) = (frame / 64, 1u64 << (frame % 64));
        if allocated {
            self.allocated[word] |= mask;
        } else {
            self.allocated[word] &= !mask;
        }
    }
}

unsafe extern "C" {
    static _kernel_phys_end: u8;
}

/// # Safety
/// `mbi` harus menunjuk struktur Multiboot 1 valid yang dapat diakses.
pub unsafe fn init(mbi: usize) -> Result<(), &'static str> {
    let field = |offset: usize| unsafe { ((mbi + offset) as *const u32).read_unaligned() };
    let flags = field(0);
    if flags & 0x40 == 0 {
        return Err("memory map Multiboot tidak tersedia");
    }

    let (length, start) = (field(44) as usize, field(48) as usize);
    let Some(map_end) = start.checked_add(length) else {
        return Err("rentang memory map overflow");
    };
    if start as u64 >= DIRECT_MAP_LIMIT || map_end as u64 > DIRECT_MAP_LIMIT {
        return Err("memory map berada di luar identity map 1 GiB");
    }

    let kernel_end = &raw const _kernel_phys_end as u64;
    PMM.with(|pmm| {
        pmm.bitmap.fill(u64::MAX);
        pmm.allocated.fill(0);
        pmm.total = 0;
        pmm.free = 0;

        let mut at = start;
        while at < map_end {
            if map_end - at < 4 {
                return Err("entri memory map terpotong");
            }
            // SAFETY: header entri berada di dalam rentang memory map yang tervalidasi.
            let entry_size = unsafe { (at as *const u32).read_unaligned() as usize };
            let Some(entry_end) = at.checked_add(4).and_then(|v| v.checked_add(entry_size)) else {
                return Err("ukuran entri memory map overflow");
            };
            if entry_size < 20 || entry_end > map_end {
                return Err("entri memory map tidak valid");
            }

            // SAFETY: entry_size minimal 20 dan seluruh entri sudah terbukti berada di rentang.
            let (base, bytes, kind) = unsafe {
                (
                    ((at + 4) as *const u64).read_unaligned(),
                    ((at + 12) as *const u64).read_unaligned(),
                    ((at + 20) as *const u32).read_unaligned(),
                )
            };
            let Some(range_end) = base.checked_add(bytes) else {
                return Err("rentang fisik memory map overflow");
            };
            if kind == 1 {
                let first = base.div_ceil(FRAME_SIZE).min(MAX_FRAMES as u64) as usize;
                let last = (range_end / FRAME_SIZE).min(MAX_FRAMES as u64) as usize;
                for frame in first..last {
                    pmm.set_used(frame, false);
                }
                pmm.total = pmm.total.max(last);
            }
            at = entry_end;
        }

        // Boot paging hanya menyediakan akses langsung ke 1 GiB pertama.
        let reserved_end = kernel_end.max(0x10_0000).min(DIRECT_MAP_LIMIT);
        for frame in 0..reserved_end.div_ceil(FRAME_SIZE) as usize {
            pmm.set_used(frame, true);
        }
        for (from, to) in [
            (mbi as u64, mbi as u64 + 116),
            (start as u64, map_end as u64),
        ] {
            let first = (from / FRAME_SIZE) as usize;
            let last = to.div_ceil(FRAME_SIZE).min(MAX_FRAMES as u64) as usize;
            for frame in first..last {
                pmm.set_used(frame, true);
            }
        }
        Ok(())
    })
}

pub fn alloc_frame() -> Option<u64> {
    PMM.with(|pmm| {
        let word_count = pmm.total.div_ceil(64);
        let word = pmm.bitmap[..word_count]
            .iter()
            .position(|&value| value != u64::MAX)?;
        let frame = word * 64 + pmm.bitmap[word].trailing_ones() as usize;
        if frame >= pmm.total {
            return None;
        }
        pmm.set_used(frame, true);
        pmm.set_allocated(frame, true);
        Some(frame as u64 * FRAME_SIZE)
    })
}

pub fn alloc_contiguous_frames(count: usize, address_limit: u64) -> Option<u64> {
    if count == 0 {
        return None;
    }
    let max_frame = (address_limit.min(DIRECT_MAP_LIMIT) / FRAME_SIZE) as usize;
    PMM.with(|pmm| {
        let end = pmm.total.min(max_frame);
        if count > end {
            return None;
        }
        let mut run_start = 0;
        let mut run_length = 0;
        for frame in 0..end {
            let (word, mask) = (frame / 64, 1u64 << (frame % 64));
            if pmm.bitmap[word] & mask == 0 {
                if run_length == 0 {
                    run_start = frame;
                }
                run_length += 1;
                if run_length == count {
                    for allocated_frame in run_start..run_start + count {
                        pmm.set_used(allocated_frame, true);
                        pmm.set_allocated(allocated_frame, true);
                    }
                    return Some(run_start as u64 * FRAME_SIZE);
                }
            } else {
                run_length = 0;
            }
        }
        None
    })
}

pub fn free_contiguous_frames(start: u64, count: usize) -> Result<(), &'static str> {
    if count == 0 || start == 0 || start % FRAME_SIZE != 0 {
        return Err("rentang frame DMA tidak valid");
    }
    let first = usize::try_from(start / FRAME_SIZE).map_err(|_| "alamat frame tidak valid")?;
    let Some(end) = first.checked_add(count) else {
        return Err("rentang frame DMA overflow");
    };
    PMM.with(|pmm| {
        if end > pmm.total
            || (first..end).any(|frame| pmm.allocated[frame / 64] & (1u64 << (frame % 64)) == 0)
        {
            return Err("rentang frame bukan alokasi PMM");
        }
        for frame in first..end {
            pmm.set_allocated(frame, false);
            pmm.set_used(frame, false);
        }
        Ok(())
    })
}

pub fn free_frame(address: u64) {
    if address == 0 || address % FRAME_SIZE != 0 {
        return;
    }
    let frame = (address / FRAME_SIZE) as usize;
    PMM.with(|pmm| {
        if frame < pmm.total && pmm.allocated[frame / 64] & (1 << (frame % 64)) != 0 {
            pmm.set_allocated(frame, false);
            pmm.set_used(frame, false);
        }
    });
}

/// (batas frame terkelola, frame bebas)
pub fn stats() -> (usize, usize) {
    PMM.with(|pmm| (pmm.total, pmm.free))
}
