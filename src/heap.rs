//! Heap kernel dengan allocator free-list yang dapat dipakai ulang.
use crate::{sync::IrqLock, vmm};
use core::alloc::{GlobalAlloc, Layout};
use core::mem::{align_of, size_of};
use core::ptr::{self, NonNull};

const HEAP_START: u64 = 0xFFFF_9000_0000_0000;
const HEAP_SIZE: usize = 16 * 1024 * 1024;

#[repr(C)]
struct FreeNode {
    size: usize,
    next: Option<NonNull<FreeNode>>,
}

struct AllocationHeader {
    start: usize,
    size: usize,
}

struct FreeListAllocator {
    head: Option<NonNull<FreeNode>>,
    initialized: bool,
}

// SAFETY: heap hanya diakses secara eksklusif melalui IrqLock.
unsafe impl Send for FreeListAllocator {}

impl FreeListAllocator {
    const fn new() -> Self {
        Self {
            head: None,
            initialized: false,
        }
    }

    unsafe fn init(&mut self, start: usize, size: usize) -> Result<(), &'static str> {
        if self.initialized || size < size_of::<FreeNode>() {
            return Err("heap sudah diinisialisasi atau terlalu kecil");
        }
        if start % align_of::<FreeNode>() != 0 {
            return Err("alamat awal heap tidak sejajar");
        }
        let Some(node) = NonNull::new(start as *mut FreeNode) else {
            return Err("alamat heap null");
        };
        // SAFETY: rentang sudah dipetakan dan cukup besar untuk FreeNode.
        unsafe {
            node.as_ptr().write(FreeNode { size, next: None });
        }
        self.head = Some(node);
        self.initialized = true;
        Ok(())
    }

    fn allocate(&mut self, layout: Layout) -> Option<NonNull<u8>> {
        if !self.initialized || layout.size() == 0 {
            return None;
        }
        let alignment = layout
            .align()
            .max(align_of::<AllocationHeader>())
            .max(align_of::<FreeNode>());
        let mut previous: Option<NonNull<FreeNode>> = None;
        let mut current = self.head;

        while let Some(node_ptr) = current {
            // SAFETY: node ini berada di heap dan dikelola oleh free list.
            let node = unsafe { node_ptr.as_ref() };
            let start = node_ptr.as_ptr() as usize;
            let Some(user_start) = start
                .checked_add(size_of::<AllocationHeader>())
                .and_then(|value| align_up(value, alignment))
            else {
                return None;
            };
            let Some(requested_end) = user_start.checked_add(layout.size()) else {
                return None;
            };
            let Some(mut used_size) = align_up(requested_end - start, align_of::<FreeNode>())
            else {
                return None;
            };
            if used_size > node.size {
                previous = current;
                current = node.next;
                continue;
            }

            let mut remainder = node.size - used_size;
            if remainder != 0 && remainder < size_of::<FreeNode>() {
                used_size = node.size;
                remainder = 0;
            }
            let next = node.next;
            if remainder == 0 {
                if let Some(previous) = previous {
                    // SAFETY: `previous` masih menjadi node free list.
                    unsafe { previous.as_ptr().as_mut().unwrap().next = next };
                } else {
                    self.head = next;
                }
            } else {
                let remainder_start = start + used_size;
                let remainder_node = NonNull::new(remainder_start as *mut FreeNode)?;
                // SAFETY: sisa blok cukup untuk node dan berada di dalam heap.
                unsafe {
                    remainder_node.as_ptr().write(FreeNode {
                        size: remainder,
                        next,
                    });
                }
                if let Some(previous) = previous {
                    // SAFETY: `previous` masih menjadi node free list.
                    unsafe { previous.as_ptr().as_mut().unwrap().next = Some(remainder_node) };
                } else {
                    self.head = Some(remainder_node);
                }
            }

            let user = user_start as *mut u8;
            let header = (user as *mut AllocationHeader).wrapping_sub(1);
            // SAFETY: metadata berada di awal blok yang dialokasikan.
            unsafe {
                header.write(AllocationHeader {
                    start,
                    size: used_size,
                })
            };
            return NonNull::new(user);
        }
        None
    }

    fn free_bytes(&self) -> usize {
        let mut free = 0usize;
        let mut current = self.head;
        while let Some(node) = current {
            // SAFETY: every free-list node points into the initialized kernel heap.
            let entry = unsafe { node.as_ref() };
            free = free.saturating_add(entry.size);
            current = entry.next;
        }
        free
    }

    unsafe fn deallocate(&mut self, pointer: NonNull<u8>) {
        let header_ptr = (pointer.as_ptr() as *mut AllocationHeader).wrapping_sub(1);
        // SAFETY: pemanggil GlobalAlloc wajib memberikan pointer hasil allocate.
        let header = unsafe { header_ptr.read() };
        let start = header.start;
        let size = header.size;
        let Some(node) = NonNull::new(start as *mut FreeNode) else {
            return;
        };

        let mut previous: Option<NonNull<FreeNode>> = None;
        let mut current = self.head;
        while let Some(current_node) = current {
            if current_node.as_ptr() as usize >= start {
                break;
            }
            previous = current;
            // SAFETY: node berada di free list.
            current = unsafe { current_node.as_ref().next };
        }

        // SAFETY: blok yang dibebaskan tidak lagi dipakai dan cukup besar untuk FreeNode.
        unsafe {
            node.as_ptr().write(FreeNode {
                size,
                next: current,
            })
        };
        if let Some(next) = current {
            if start + size == next.as_ptr() as usize {
                // SAFETY: `node` dan `next` adalah blok bebas yang berdampingan.
                unsafe {
                    let next_ref = next.as_ref();
                    node.as_ptr().as_mut().unwrap().size += next_ref.size;
                    node.as_ptr().as_mut().unwrap().next = next_ref.next;
                }
            }
        }

        if let Some(previous) = previous {
            // SAFETY: `previous` berada sebelum blok yang dibebaskan.
            let previous_ref = unsafe { previous.as_ptr().as_mut().unwrap() };
            if previous.as_ptr() as usize + previous_ref.size == start {
                // SAFETY: dua blok bebas berdampingan dan tidak tumpang tindih.
                unsafe {
                    previous_ref.size += node.as_ref().size;
                    previous_ref.next = node.as_ref().next;
                }
            } else {
                previous_ref.next = Some(node);
            }
        } else {
            self.head = Some(node);
        }
    }
}

pub struct KernelAllocator {
    free_list: IrqLock<FreeListAllocator>,
}

impl KernelAllocator {
    pub const fn new() -> Self {
        Self {
            free_list: IrqLock::new(FreeListAllocator::new()),
        }
    }

    fn allocate(&self, layout: Layout) -> Option<NonNull<u8>> {
        self.free_list.with(|allocator| allocator.allocate(layout))
    }

    unsafe fn deallocate(&self, pointer: NonNull<u8>) {
        self.free_list.with(|allocator| {
            // SAFETY: caller menjamin pointer berasal dari allocator ini.
            unsafe { allocator.deallocate(pointer) };
        });
    }

    fn init(&self, start: usize, size: usize) -> Result<(), &'static str> {
        self.free_list.with(|allocator| {
            // SAFETY: pemanggil sudah memetakan seluruh rentang heap.
            unsafe { allocator.init(start, size) }
        })
    }
}

// SAFETY: allocator melindungi free list dengan IrqLock dan memvalidasi layout.
unsafe impl GlobalAlloc for KernelAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        self.allocate(layout)
            .map_or(ptr::null_mut(), NonNull::as_ptr)
    }

    unsafe fn dealloc(&self, pointer: *mut u8, _layout: Layout) {
        let Some(pointer) = NonNull::new(pointer) else {
            return;
        };
        // SAFETY: GlobalAlloc caller wajib membebaskan pointer dari allocator ini.
        unsafe { self.deallocate(pointer) };
    }
}

#[global_allocator]
static ALLOCATOR: KernelAllocator = KernelAllocator::new();

pub fn init() -> Result<(), &'static str> {
    vmm::map_range(HEAP_START, HEAP_SIZE)?;
    ALLOCATOR.init(HEAP_START as usize, HEAP_SIZE)
}

pub fn allocate(layout: Layout) -> Option<NonNull<u8>> {
    ALLOCATOR.allocate(layout)
}

/// # Safety
/// `pointer` harus berasal dari `allocate` dan belum pernah dibebaskan.
pub unsafe fn deallocate(pointer: NonNull<u8>) {
    // SAFETY: persyaratan fungsi diteruskan ke allocator.
    unsafe { ALLOCATOR.deallocate(pointer) };
}

pub fn stats() -> (usize, usize) {
    (
        HEAP_SIZE,
        ALLOCATOR.free_list.with(|allocator| allocator.free_bytes()),
    )
}

pub fn test() -> bool {
    let Ok(layout) = Layout::from_size_align(128, 64) else {
        return false;
    };
    let Some(block) = allocate(layout) else {
        return false;
    };
    let address = block.as_ptr() as usize;
    let aligned = address % layout.align() == 0;
    let mapped = vmm::translate(address as u64).is_some();
    let identity_mapped = vmm::translate(0x12345) == Some(0x12345);
    // SAFETY: blok valid dengan ukuran sesuai layout.
    unsafe {
        block.as_ptr().write_bytes(0xA5, layout.size());
        deallocate(block);
    }
    let Some(reused) = allocate(layout) else {
        return false;
    };
    let reusable = reused.as_ptr() as usize % layout.align() == 0;
    // SAFETY: blok valid dan belum dibebaskan.
    unsafe { deallocate(reused) };
    aligned && mapped && identity_mapped && reusable
}

fn align_up(value: usize, alignment: usize) -> Option<usize> {
    value
        .checked_add(alignment - 1)
        .map(|value| value & !(alignment - 1))
}
