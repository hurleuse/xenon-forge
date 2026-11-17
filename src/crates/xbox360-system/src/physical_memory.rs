//! An allocator over physically contiguous memory, for buffers that a
//! device or the hypervisor reads by physical address.
//!
//! ```ignore
//! use xbox360::physical_memory::PhysicalAllocator;
//! use xbox360::sys::xboxkrnl::{MemoryRegion, PageProtection};
//!
//! // Write-combined pages that the GPU reaches (the low 512 MiB).
//! let gpu = PhysicalAllocator::new(MemoryRegion::Title, PageProtection::READWRITE | PageProtection::WRITECOMBINE)
//!     .with_address_range(0, 0x1fff_ffff);
//! let mut vertices = Vec::with_capacity_in(1024, gpu);
//! ```

use core::alloc::AllocError;
use core::alloc::Allocator;
use core::alloc::Layout;
use core::ptr::NonNull;

use xbox360_sys::xboxkrnl;
use xbox360_sys::xboxkrnl::MemoryRegion;
use xbox360_sys::xboxkrnl::PageProtection;

/// `Allocator` over `MmAllocatePhysicalMemoryEx` and
/// `MmFreePhysicalMemory`. Every block is whole pages of the size that
/// the protection selects (4 KiB, or 64 KiB with
/// [`PageProtection::LARGE_PAGES`], or 16 MiB with
/// [`PageProtection::PAGES_16MB`]) and is aligned to one page.
///
/// Requests fail when the protection is anything but
/// [`PageProtection::READWRITE`] with caching and page size bits, when the
/// address range does not consist of whole pages, and for an alignment
/// above the page size: the kernel aligns the physical page, and the
/// virtual address keeps only the page alignment.
#[derive(Debug, Clone, Copy)]
pub struct PhysicalAllocator {
    region: MemoryRegion,
    protection: PageProtection,
    lowest: u32,
    highest: u32,
}

impl PhysicalAllocator {
    /// Pages of `region` with `protection` anywhere in physical memory.
    pub const fn new(region: MemoryRegion, protection: PageProtection) -> Self {
        Self {
            region,
            protection,
            lowest: 0,
            highest: u32::MAX,
        }
    }

    /// Only pages whose physical addresses lie in `lowest..=highest`, which
    /// starts and ends on page boundaries.
    pub const fn with_address_range(self, lowest: u32, highest: u32) -> Self {
        Self {
            lowest,
            highest,
            ..self
        }
    }

    pub const fn region(&self) -> MemoryRegion {
        self.region
    }

    pub const fn protection(&self) -> PageProtection {
        self.protection
    }

    /// Bytes per page of the protection's page size.
    pub const fn page_size(&self) -> usize {
        if self.protection.contains(PageProtection::PAGES_16MB) {
            0x100_0000
        } else if self.protection.contains(PageProtection::LARGE_PAGES) {
            0x1_0000
        } else {
            0x1000
        }
    }

    /// Whether blocks are writable memory and the range is whole pages.
    fn is_valid(&self) -> bool {
        const MODIFIERS: PageProtection = PageProtection::NOCACHE
            .union(PageProtection::WRITECOMBINE)
            .union(PageProtection::LARGE_PAGES)
            .union(PageProtection::PAGES_16MB);

        let page = self.page_size() as u32;
        // The end of the range past u32::MAX wraps to 0, a page boundary.
        let end = self.highest.wrapping_add(1);

        self.protection.difference(MODIFIERS) == PageProtection::READWRITE
            && self.lowest <= self.highest
            && self.lowest.is_multiple_of(page)
            && end.is_multiple_of(page)
    }
}

// SAFETY: blocks stay valid until freed, any copy with the same region
// frees a block (the free names only the region and the address), and
// zero-sized requests get a dangling pointer that deallocate does not free.
unsafe impl Allocator for PhysicalAllocator {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        if layout.size() == 0 {
            return Ok(NonNull::slice_from_raw_parts(layout.dangling_ptr(), 0));
        }
        let page = self.page_size();
        if layout.align() > page || !self.is_valid() {
            return Err(AllocError);
        }
        let size = layout
            .size()
            .checked_next_multiple_of(page)
            .ok_or(AllocError)?;
        let (Ok(request), Ok(alignment)) = (u32::try_from(size), u32::try_from(page)) else {
            return Err(AllocError);
        };

        // SAFETY: the call takes no pointers; failure returns 0.
        let address = unsafe {
            xboxkrnl::MmAllocatePhysicalMemoryEx(
                self.region,
                request,
                self.protection,
                self.lowest,
                self.highest,
                alignment,
            )
        };
        let block = NonNull::new(core::ptr::with_exposed_provenance_mut::<u8>(
            address as usize,
        ))
        .ok_or(AllocError)?;

        Ok(NonNull::slice_from_raw_parts(block, size))
    }

    unsafe fn deallocate(&self, pointer: NonNull<u8>, layout: Layout) {
        if layout.size() != 0 {
            let address = pointer.as_ptr().expose_provenance() as u32;
            // SAFETY: the caller passes a block that allocate returned in
            // this region, once.
            unsafe { xboxkrnl::MmFreePhysicalMemory(self.region, address) };
        }
    }
}
