use core::ffi::c_void;
use core::fmt;
use core::ptr;
use std::alloc::{Layout, alloc, dealloc};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use termoth_vt_sys::{GhosttyAllocator, GhosttyAllocatorVtable};

struct TrackedAllocatorState {
    live_bytes: AtomicUsize,
}

static TRACKED_VTABLE: GhosttyAllocatorVtable = GhosttyAllocatorVtable {
    alloc: Some(tracked_alloc),
    resize: None,
    remap: None,
    free: Some(tracked_free),
    reserved: [ptr::null_mut(); 4],
};

/// Custom `GhosttyAllocator` backed by Rust's global allocator with atomic byte tracking.
///
/// Both the allocator descriptor and its state live at stable heap addresses so
/// moving the owning [`crate::GhosttyPane`] never invalidates pointers stored by
/// `libghostty-vt`.
pub(crate) struct TrackedAllocator {
    state: *mut TrackedAllocatorState,
    raw: *mut GhosttyAllocator,
}

// SAFETY: `TrackedAllocatorState` only contains atomics and `raw` points to an
// immutable `GhosttyAllocator` descriptor owned exclusively by this struct.
unsafe impl Send for TrackedAllocator {}

impl TrackedAllocator {
    pub(crate) fn new() -> Self {
        let state = Box::into_raw(Box::new(TrackedAllocatorState {
            live_bytes: AtomicUsize::new(0),
        }));
        let raw = Box::into_raw(Box::new(GhosttyAllocator {
            ctx: state.cast::<c_void>(),
            vtable: &raw const TRACKED_VTABLE,
        }));
        Self { state, raw }
    }

    /// Stable `*const GhosttyAllocator` valid until `TrackedAllocator` is dropped.
    #[inline]
    pub(crate) fn as_ptr(&self) -> *const GhosttyAllocator {
        self.raw.cast_const()
    }

    /// Current live bytes allocated through this allocator.
    #[inline]
    pub(crate) fn live_bytes(&self) -> usize {
        // SAFETY: `self.state` is alive for the entire lifetime of `self`.
        unsafe { (*self.state).live_bytes.load(Ordering::Acquire) }
    }
}

impl fmt::Debug for TrackedAllocator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TrackedAllocator")
            .field("live_bytes", &self.live_bytes())
            .finish()
    }
}

impl Drop for TrackedAllocator {
    fn drop(&mut self) {
        // SAFETY: All `libghostty-vt` handles using this allocator are declared
        // before it in owning structs and dropped prior to reaching this Drop.
        unsafe {
            drop(Box::from_raw(self.raw));
            drop(Box::from_raw(self.state));
        }
    }
}

fn alignment_from_log2(alignment_log2: u8) -> Option<usize> {
    if u32::from(alignment_log2) >= usize::BITS {
        return None;
    }
    1usize.checked_shl(u32::from(alignment_log2))
}

unsafe extern "C" fn tracked_alloc(
    ctx: *mut c_void,
    len: usize,
    alignment_log2: u8,
    _ret_addr: usize,
) -> *mut c_void {
    let result = catch_unwind(AssertUnwindSafe(|| {
        let Some(align) = alignment_from_log2(alignment_log2) else {
            return ptr::null_mut();
        };
        if len == 0 {
            // Non-null aligned dangling pointer per Zig's `std.mem.Allocator` convention.
            return ptr::without_provenance_mut(align);
        }
        let Ok(layout) = Layout::from_size_align(len, align) else {
            return ptr::null_mut();
        };
        // SAFETY: `len > 0` and `layout` passed `Layout::from_size_align`.
        let ptr = unsafe { alloc(layout) };
        if ptr.is_null() {
            return ptr::null_mut();
        }
        if !ctx.is_null() {
            // SAFETY: `ctx` is a valid `*mut TrackedAllocatorState` for the allocator's lifetime.
            let state = unsafe { &*ctx.cast::<TrackedAllocatorState>() };
            let _ = state.live_bytes.fetch_add(len, Ordering::AcqRel);
        }
        ptr.cast::<c_void>()
    }));
    result.unwrap_or(ptr::null_mut())
}

unsafe extern "C" fn tracked_free(
    ctx: *mut c_void,
    memory: *mut c_void,
    memory_len: usize,
    alignment_log2: u8,
    _ret_addr: usize,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if memory.is_null() || memory_len == 0 {
            return;
        }
        let Some(align) = alignment_from_log2(alignment_log2) else {
            return;
        };
        let Ok(layout) = Layout::from_size_align(memory_len, align) else {
            return;
        };
        // SAFETY: `memory` was allocated by `tracked_alloc` with the same `memory_len` and `align`.
        unsafe { dealloc(memory.cast::<u8>(), layout) };
        if !ctx.is_null() {
            // SAFETY: `ctx` is a valid `*mut TrackedAllocatorState` for the allocator's lifetime.
            let state = unsafe { &*ctx.cast::<TrackedAllocatorState>() };
            let mut cur = state.live_bytes.load(Ordering::Acquire);
            while let Err(next) = state.live_bytes.compare_exchange_weak(
                cur,
                cur.saturating_sub(memory_len),
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                cur = next;
            }
        }
    }));
}
