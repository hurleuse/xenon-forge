//! An allocator over the kernel pool.
//!
//! Titles that use the standard library already allocate through std's
//! system allocator. `no_std` code that uses `alloc` installs
//! [`PoolAllocator`]:
//!
//! ```ignore
//! #[global_allocator]
//! static ALLOCATOR: xbox360::pool::PoolAllocator =
//!     xbox360::pool::PoolAllocator::new(xbox360::pool::PoolTag::new(*b"Titl"));
//! ```
//!
//! [`PoolAllocator`] is also an [`Allocator`], so one collection can take
//! its blocks from the pool under a tag of its own, with or without a
//! global allocator:
//!
//! ```ignore
//! let tag = xbox360::pool::PoolTag::new(*b"Snd ");
//! let mut samples = Vec::with_capacity_in(4096, xbox360::pool::PoolAllocator::new(tag));
//! ```

use core::alloc::AllocError;
use core::alloc::Allocator;
use core::alloc::GlobalAlloc;
use core::alloc::Layout;
use core::ptr::NonNull;

use xbox360_sys::xboxkrnl;

pub use xbox360_sys::xboxkrnl::PoolTag;

/// Alignment of every pool block. Larger alignments are served by
/// allocating more and aligning inside the block.
pub const POOL_ALIGNMENT: usize = 8;

/// `GlobalAlloc` and `Allocator` over `ExAllocatePoolWithTag` and
/// `ExFreePool`.
#[derive(Debug, Clone, Copy)]
pub struct PoolAllocator {
    tag: PoolTag,
}

impl PoolAllocator {
    pub const fn new(tag: PoolTag) -> Self {
        Self { tag }
    }

    pub const fn tag(&self) -> PoolTag {
        self.tag
    }
}

// SAFETY: pool blocks are unique until freed, and dealloc receives the
// layout that alloc did.
unsafe impl GlobalAlloc for PoolAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        allocate(layout, self.tag)
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: the caller passes a block that alloc returned for
        // `layout`, once.
        unsafe { free(pointer, layout) };
    }
}

// SAFETY: blocks stay valid until deallocated, copies of a PoolAllocator
// free each other's blocks (ExFreePool takes no tag), and zero-sized
// requests get a dangling pointer that deallocate does not free.
unsafe impl Allocator for PoolAllocator {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        if layout.size() == 0 {
            return Ok(NonNull::slice_from_raw_parts(layout.dangling_ptr(), 0));
        }
        let block = NonNull::new(allocate(layout, self.tag)).ok_or(AllocError)?;
        Ok(NonNull::slice_from_raw_parts(block, layout.size()))
    }

    unsafe fn deallocate(&self, pointer: NonNull<u8>, layout: Layout) {
        if layout.size() != 0 {
            // SAFETY: the caller passes a block that allocate returned for
            // `layout`, once; nonzero sizes came from the pool.
            unsafe { free(pointer.as_ptr(), layout) };
        }
    }
}

/// Allocate a block for `layout` with a nonzero size. Null on failure.
///
/// A block for an alignment above POOL_ALIGNMENT has its pool address in
/// the word below the address returned.
fn allocate(layout: Layout, tag: PoolTag) -> *mut u8 {
    if layout.align() <= POOL_ALIGNMENT {
        return allocate_pool(layout.size(), tag);
    }

    let Some(request) = layout.size().checked_add(layout.align()) else {
        return core::ptr::null_mut();
    };

    let base = allocate_pool(request, tag);
    if base.is_null() {
        return base;
    }

    // `base` is a multiple of POOL_ALIGNMENT and the alignment is
    // larger, so the aligned address is at least POOL_ALIGNMENT bytes
    // past `base` and the block holds `size` bytes after it.
    let aligned = (base as usize + layout.align()) & !(layout.align() - 1);
    let offset = aligned - base as usize;

    // SAFETY: `aligned` lies within the block, at least one word past
    // its start.
    unsafe {
        let user = base.add(offset);
        user.cast::<usize>().sub(1).write(base as usize);
        user
    }
}

/// Free a block that [`allocate`] returned for `layout`.
///
/// # Safety
///
/// `pointer` came from `allocate(layout, _)` and is freed once.
unsafe fn free(pointer: *mut u8, layout: Layout) {
    let base = if layout.align() <= POOL_ALIGNMENT {
        pointer as usize
    } else {
        // SAFETY: allocate stored the pool address in the word below.
        unsafe { pointer.cast::<usize>().sub(1).read() }
    };

    // SAFETY: `base` is the pool address that allocate obtained for this
    // block.
    unsafe { xboxkrnl::ExFreePool(base as u32) };
}

/// Allocate `size` bytes of pool. Null on failure.
fn allocate_pool(size: usize, tag: PoolTag) -> *mut u8 {
    // SAFETY: the call takes no pointers; failure returns 0, which is null.
    // usize is 32 bits on this target.
    unsafe { xboxkrnl::ExAllocatePoolWithTag(size as u32, tag) as usize as *mut u8 }
}
