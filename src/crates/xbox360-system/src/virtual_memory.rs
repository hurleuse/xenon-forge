//! An allocator over committed virtual memory of the current process.
//!
//! Blocks come from `NtAllocateVirtualMemory` instead of the kernel pool,
//! so a buffer larger than the pool can hold is still served. Every block
//! is whole pages:
//!
//! ```ignore
//! let layout = core::alloc::Layout::from_size_align(0x10_0000, 1).unwrap();
//! let block = xbox360::virtual_memory::VirtualAllocator.allocate_zeroed(layout)?;
//! ```

use core::alloc::AllocError;
use core::alloc::Allocator;
use core::alloc::Layout;
use core::ptr::NonNull;

use xbox360_sys::xboxkrnl;
use xbox360_sys::xboxkrnl::AllocationType;
use xbox360_sys::xboxkrnl::MemoryRegion;
use xbox360_sys::xboxkrnl::PageProtection;

/// Alignment of every block: the base of an allocation is the start of a
/// page, and pages are at least 4 KiB.
pub const VIRTUAL_ALIGNMENT: usize = 0x1000;

/// `Allocator` over read-write pages that `NtAllocateVirtualMemory`
/// reserves and commits in one call, released with `NtFreeVirtualMemory`.
/// Requests for an alignment above [`VIRTUAL_ALIGNMENT`] fail.
#[derive(Debug, Clone, Copy, Default)]
pub struct VirtualAllocator;

// SAFETY: committed pages stay valid until released, any copy releases a
// block (the release names only its base), and zero-sized requests get a
// dangling pointer that deallocate does not free.
unsafe impl Allocator for VirtualAllocator {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        if layout.size() == 0 {
            return Ok(NonNull::slice_from_raw_parts(layout.dangling_ptr(), 0));
        }
        if layout.align() > VIRTUAL_ALIGNMENT {
            return Err(AllocError);
        }
        let size = u32::try_from(layout.size()).map_err(|_| AllocError)?;

        let mut base = 0u32;
        let mut committed = size;
        // SAFETY: `base` and `committed` are live locals the kernel updates.
        let status = unsafe {
            xboxkrnl::NtAllocateVirtualMemory(
                &mut base,
                &mut committed,
                AllocationType::RESERVE | AllocationType::COMMIT,
                PageProtection::READWRITE,
                MemoryRegion::CurrentProcess,
            )
        };
        if !status.is_success() {
            return Err(AllocError);
        }
        let block = NonNull::new(core::ptr::with_exposed_provenance_mut::<u8>(base as usize))
            .ok_or(AllocError)?;
        if committed < size {
            // SAFETY: the kernel just allocated `block`, which nothing uses.
            unsafe { release(block) };
            return Err(AllocError);
        }

        Ok(NonNull::slice_from_raw_parts(block, committed as usize))
    }

    /// Freshly committed pages read as zero, so no bytes are written.
    fn allocate_zeroed(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        self.allocate(layout)
    }

    unsafe fn deallocate(&self, pointer: NonNull<u8>, layout: Layout) {
        if layout.size() != 0 {
            // SAFETY: the caller passes a block that allocate returned,
            // once; nonzero sizes came from the kernel.
            unsafe { release(pointer) };
        }
    }
}

/// Release the whole allocation that starts at `base`.
///
/// # Safety
///
/// `base` is the base of a live allocation of `NtAllocateVirtualMemory`
/// that nothing uses after this.
unsafe fn release(base: NonNull<u8>) {
    let mut base = base.as_ptr().expose_provenance() as u32;
    // Size 0 with `RELEASE` frees the whole allocation.
    let mut size = 0u32;
    // SAFETY: as the caller ensures; `base` and `size` are live locals.
    unsafe { xboxkrnl::NtFreeVirtualMemory(&mut base, &mut size, AllocationType::RELEASE, 0) };
}
