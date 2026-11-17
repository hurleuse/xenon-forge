//! Physically contiguous memory that the GPU reads or writes.

use core::alloc::Allocator;
use core::alloc::Layout;
use core::ptr::NonNull;

use xbox360_sys::xboxkrnl::MemoryRegion;
use xbox360_sys::xboxkrnl::MmGetPhysicalAddress;
use xbox360_sys::xboxkrnl::PageProtection;
use xbox360_system::physical_memory::PhysicalAllocator;

/// GPU (physical) address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GpuAddress(pub u32);

/// CPU caching of a [`PhysicalBuffer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Caching {
    /// Stores merge in the write-combining buffers; for memory the CPU only
    /// writes in order.
    WriteCombined,
    /// Every access reaches memory; for memory the GPU writes and the CPU
    /// polls.
    Uncached,
}

impl Caching {
    /// Title pages with this caching that the GPU addresses: the low
    /// 512 MiB.
    pub const fn allocator(self) -> PhysicalAllocator {
        let caching = match self {
            Self::WriteCombined => PageProtection::WRITECOMBINE,
            Self::Uncached => PageProtection::NOCACHE,
        };

        PhysicalAllocator::new(MemoryRegion::Title, PageProtection::READWRITE.union(caching))
            .with_address_range(0, 0x1fff_ffff)
    }
}

/// Owned physically contiguous allocation in the title region.
pub struct PhysicalBuffer {
    virtual_address: NonNull<u32>,
    physical: GpuAddress,
    layout: Layout,
    allocator: PhysicalAllocator,
}

impl PhysicalBuffer {
    const PAGE_BYTES: usize = 0x1000;

    /// Allocate `bytes` (a nonzero multiple of 4 KB) aligned to 4 KB, or
    /// `None`.
    pub fn new(bytes: u32, caching: Caching) -> Option<Self> {
        if bytes == 0 {
            return None;
        }
        let layout = Layout::from_size_align(bytes as usize, Self::PAGE_BYTES).ok()?;
        let allocator = caching.allocator();
        let virtual_address = allocator.allocate(layout).ok()?.cast::<u32>();
        // SAFETY: the address is mapped.
        let physical = GpuAddress(unsafe { MmGetPhysicalAddress(virtual_address.as_ptr() as u32) });

        Some(Self { virtual_address, physical, layout, allocator })
    }

    pub fn physical(&self) -> GpuAddress {
        self.physical
    }

    /// Virtual address of byte `offset`.
    pub fn virtual_address(&self, offset: u32) -> u32 {
        self.virtual_address.as_ptr() as u32 + offset
    }

    pub fn words(&mut self) -> &mut [u32] {
        // SAFETY: the allocation is `layout.size()` long, 4 KB aligned and
        // owned by `self`.
        unsafe { core::slice::from_raw_parts_mut(self.virtual_address.as_ptr(), self.layout.size() / 4) }
    }

    /// Volatile read of the word at byte `offset`, for memory the GPU writes.
    pub fn read_word(&self, offset: u32) -> u32 {
        debug_assert!((offset as usize) < self.layout.size());
        // SAFETY: in bounds and aligned.
        unsafe { self.virtual_address.as_ptr().add((offset / 4) as usize).read_volatile() }
    }
}

impl Drop for PhysicalBuffer {
    fn drop(&mut self) {
        // SAFETY: `new` allocated the block from `allocator` with this
        // layout; the owner stops the GPU from using it first.
        unsafe { self.allocator.deallocate(self.virtual_address.cast(), self.layout) };
    }
}
