//! Giving freed memory back to the operating system.
//!
//! The app's allocator is mimalloc (`main.rs`), on every platform. With the system
//! allocators, a closed document's freed text and layout stayed in the process: the
//! macOS allocator cached the freed regions (`malloc_zone_pressure_relief` returned 0
//! bytes on macOS 27), so after a few open/close cycles closing every tab freed
//! nothing (see docs/json-memory.md, "Closing files"). mimalloc purges freed pages
//! by itself shortly after they are freed; `release_free_memory` asks it to do so now.

/// Return free allocator pages to the system. Cheap when there is little to return.
pub fn release_free_memory() {
    // SAFETY: a plain call into the global allocator; `force` also collects pages
    // freed by other threads.
    unsafe { libmimalloc_sys::mi_collect(true) };
}
