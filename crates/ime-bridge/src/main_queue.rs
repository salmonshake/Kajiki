//! Runs a closure on the main thread through libdispatch's main queue.
//! (`dispatch_get_main_queue()` is a macro for `&_dispatch_main_q`.)

use std::ffi::c_void;

#[repr(C)]
struct DispatchQueue {
    _private: [u8; 0],
}

#[link(name = "System", kind = "dylib")]
unsafe extern "C" {
    static _dispatch_main_q: DispatchQueue;
    fn dispatch_async_f(queue: *const DispatchQueue, context: *mut c_void, work: extern "C" fn(*mut c_void));
}

extern "C" fn trampoline(context: *mut c_void) {
    // SAFETY: `context` is the Box leaked in `run_on_main` and is reclaimed
    // exactly once, here.
    let job: Box<Box<dyn FnOnce() + Send>> = unsafe { Box::from_raw(context.cast()) };
    job();
}

/// Queues `job` to run on the main thread (the IMK run loop) and returns.
pub fn run_on_main(job: impl FnOnce() + Send + 'static) {
    let job: Box<Box<dyn FnOnce() + Send>> = Box::new(Box::new(job));
    // SAFETY: `_dispatch_main_q` is the process's main queue; ownership of the
    // boxed job passes to `trampoline`.
    unsafe {
        dispatch_async_f(&raw const _dispatch_main_q, Box::into_raw(job).cast(), trampoline);
    }
}
