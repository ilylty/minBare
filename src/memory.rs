use linked_list_allocator::LockedHeap;
use bootloader::bootinfo::{MemoryMap, MemoryRegionType};
use x86_64::structures::paging::{FrameAllocator, PhysFrame, Size4KiB};
use x86_64::PhysAddr;
use crate::klog;
use crate::serial_println;
use alloc::vec::Vec;
use alloc::vec;

#[global_allocator]
static ALLOCATOR: LockedHeap = LockedHeap::empty();

const HEAP_SIZE: usize = 256 * 1024;

static mut HEAP_MEMORY: [u8; HEAP_SIZE] = [0u8; HEAP_SIZE];

static mut PHYSICAL_ALLOCATOR: Option<BitmapAllocator> = None;

pub static mut PHYS_MEM_OFFSET: u64 = 0;

pub fn init(memory_map: &MemoryMap, phys_offset: u64) {
    unsafe { PHYS_MEM_OFFSET = phys_offset; }
    init_heap();
    unsafe {
        PHYSICAL_ALLOCATOR = Some(BitmapAllocator::new(memory_map));
    }
    test_alloc();
    print_memory_info();
}

fn init_heap() {
    unsafe {
        ALLOCATOR.lock().init(HEAP_MEMORY.as_mut_ptr(), HEAP_SIZE);
    }
}

fn test_alloc() {
    use alloc::boxed::Box;
    let x = Box::new(42u64);
    assert_eq!(*x, 42);
}

fn print_memory_info() {
    let allocator = unsafe { PHYSICAL_ALLOCATOR.as_ref().unwrap() };
    let total = allocator.total_frames * 4096;
    let used = allocator.used_frames * 4096;
    serial_println!("[OK] Physical memory: {} KB total, {} KB used",
        total / 1024, used / 1024);
}

pub fn get_frame_allocator() -> &'static mut BitmapAllocator {
    unsafe { PHYSICAL_ALLOCATOR.as_mut().unwrap() }
}

pub struct BitmapAllocator {
    bitmap: Vec<u8>,
    pub total_frames: usize,
    pub used_frames: usize,
}

impl BitmapAllocator {
    fn new(memory_map: &MemoryMap) -> Self {
        klog!(crate::log::CAT_MEM, " BitmapAllocator::new");
        let last_addr = memory_map.iter()
            .filter(|r| r.region_type == MemoryRegionType::Usable)
            .map(|r| r.range.end_addr())
            .max()
            .unwrap_or(0);

        let total_frames = (last_addr as usize) / 4096;
        let bitmap_size = (total_frames + 7) / 8;
        let mut bitmap = vec![0xFFu8; bitmap_size];

        for region in memory_map.iter() {
            if region.region_type == MemoryRegionType::Usable {
                let start_frame = (region.range.start_addr() as usize) / 4096;
                let end_frame = (region.range.end_addr() as usize) / 4096;
                for frame in start_frame..end_frame {
                    let byte = frame / 8;
                    let bit = frame % 8;
                    if byte < bitmap_size {
                        bitmap[byte] &= !(1 << bit);
                    }
                }
            }
        }

        BitmapAllocator {
            bitmap,
            total_frames,
            used_frames: 0,
        }
    }

    pub fn allocate(&mut self) -> Option<PhysFrame> {
        for frame_idx in 0..self.total_frames {
            let byte = frame_idx / 8;
            let bit = frame_idx % 8;
            if byte < self.bitmap.len() && (self.bitmap[byte] & (1 << bit)) == 0 {
                self.bitmap[byte] |= 1 << bit;
                self.used_frames += 1;
                return Some(PhysFrame::containing_address(
                    PhysAddr::new((frame_idx * 4096) as u64)
                ));
            }
        }
        None
    }

    pub fn allocate_contiguous(&mut self, count: usize) -> Option<PhysFrame> {
        if count == 0 {
            return None;
        }
        let mut run_start = 0usize;
        let mut run_len = 0usize;
        for frame_idx in 0..self.total_frames {
            let byte = frame_idx / 8;
            let bit = frame_idx % 8;
            let free = byte < self.bitmap.len() && (self.bitmap[byte] & (1 << bit)) == 0;
            if free {
                if run_len == 0 {
                    run_start = frame_idx;
                }
                run_len += 1;
                if run_len == count {
                    for idx in run_start..run_start + count {
                        let b = idx / 8;
                        let bit = idx % 8;
                        self.bitmap[b] |= 1 << bit;
                    }
                    self.used_frames += count;
                    return Some(PhysFrame::containing_address(
                        PhysAddr::new((run_start * 4096) as u64)
                    ));
                }
            } else {
                run_len = 0;
            }
        }
        None
    }

    pub fn deallocate(&mut self, frame: PhysFrame) {
        let addr = frame.start_address().as_u64() as usize;
        let frame_idx = addr / 4096;
        let byte = frame_idx / 8;
        let bit = frame_idx % 8;
        self.bitmap[byte] &= !(1 << bit);
        self.used_frames -= 1;
    }
}

unsafe impl FrameAllocator<Size4KiB> for BitmapAllocator {
    fn allocate_frame(&mut self) -> Option<PhysFrame<Size4KiB>> {
        self.allocate()
    }
}

pub fn virt_to_phys(addr: u64) -> u64 {
    let offset = unsafe { PHYS_MEM_OFFSET };
    if addr >= offset {
        addr - offset
    } else {
        addr
    }
}

pub fn phys_to_virt(addr: u64) -> u64 {
    unsafe { PHYS_MEM_OFFSET + addr }
}

pub fn allocate_contiguous_frames(count: usize) -> Option<PhysFrame> {
    get_frame_allocator().allocate_contiguous(count)
}
