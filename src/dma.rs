//! Page-aligned, physically contiguous memory for device DMA.
use crate::pmm::{self, FRAME_SIZE};
use core::ptr;

pub struct DmaBuffer {
    physical_address: u64,
    size: usize,
    frame_count: usize,
}

impl DmaBuffer {
    pub fn allocate(size: usize, address_limit: u64) -> Result<Self, &'static str> {
        if size == 0 {
            return Err("ukuran buffer DMA tidak boleh nol");
        }
        let rounded_size = size
            .checked_add(FRAME_SIZE as usize - 1)
            .ok_or("ukuran buffer DMA overflow")?
            / FRAME_SIZE as usize
            * FRAME_SIZE as usize;
        let frame_count = rounded_size / FRAME_SIZE as usize;
        let physical_address = pmm::alloc_contiguous_frames(frame_count, address_limit)
            .ok_or("frame DMA kontigu tidak tersedia")?;
        // SAFETY: the PMM allocation is contiguous, identity-mapped, and exclusively owned.
        unsafe { ptr::write_bytes(physical_address as *mut u8, 0, rounded_size) };
        Ok(Self {
            physical_address,
            size,
            frame_count,
        })
    }

    pub fn physical_address(&self) -> u64 {
        self.physical_address
    }

    pub fn len(&self) -> usize {
        self.size
    }

    /// The caller must ensure no device is accessing the buffer while the slice is borrowed.
    pub unsafe fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: ownership of the allocation is held by this buffer; device synchronization
        // is the caller's responsibility as stated above.
        unsafe { core::slice::from_raw_parts_mut(self.physical_address as *mut u8, self.size) }
    }
}

pub fn self_test() -> Result<(), &'static str> {
    let free_before = pmm::stats().1;
    {
        let mut buffer = DmaBuffer::allocate(5000, 1 << 30)?;
        let end = buffer
            .physical_address()
            .checked_add(buffer.len() as u64)
            .ok_or("rentang buffer DMA overflow")?;
        if buffer.physical_address() % FRAME_SIZE != 0 || end > 1 << 30 {
            return Err("buffer DMA tidak memenuhi batas alamat");
        }
        // SAFETY: the test has not submitted this buffer to a device.
        unsafe { buffer.as_mut_slice()[0] = 0xA5 };
    }
    if pmm::stats().1 != free_before {
        return Err("frame DMA tidak dikembalikan ke PMM");
    }
    Ok(())
}

impl Drop for DmaBuffer {
    fn drop(&mut self) {
        if let Err(error) = pmm::free_contiguous_frames(self.physical_address, self.frame_count) {
            panic!("DMA buffer release failed: {}", error);
        }
    }
}
