//! Signposts for Instruments: intervals around key handling and panel
//! drawing, so the time a keystroke takes can be measured on device:
//!
//!   xcrun xctrace record --template 'Time Profiler' --all-processes
//!
//! They appear under Points of Interest. They carry names only, never typed
//! text, and cost one check while nothing is recording them.

use std::ffi::{CString, c_char, c_void};
use std::sync::OnceLock;

// <os/signpost.h>: os_signpost_type_t and OS_SIGNPOST_ID_EXCLUSIVE.
const INTERVAL_BEGIN: u8 = 0x01;
const INTERVAL_END: u8 = 0x02;
const ID_EXCLUSIVE: u64 = 0xEEEE_B0B5_B2B2_EEEE;

// What the os_signpost macros expand to (libsystem_trace, part of libSystem).
unsafe extern "C" {
    /// The Mach-O header of this image, defined by the linker; the log
    /// stores the name and format as offsets from it.
    static __dso_handle: u8;
    fn os_log_create(subsystem: *const c_char, category: *const c_char) -> *mut c_void;
    fn os_signpost_enabled(log: *mut c_void) -> bool;
    fn _os_signpost_emit_with_name_impl(
        dso: *const c_void,
        log: *mut c_void,
        kind: u8,
        id: u64,
        name: *const c_char,
        format: *const c_char,
        buf: *mut u8,
        size: u32,
    );
}

// Names and the (empty) format live where the C macros put them, so the
// log and Instruments can read them back from the binary.
#[unsafe(link_section = "__TEXT,__oslogstring,cstring_literals")]
static KEY: [u8; 4] = *b"key\0";
#[unsafe(link_section = "__TEXT,__oslogstring,cstring_literals")]
static SESSION: [u8; 8] = *b"session\0";
#[unsafe(link_section = "__TEXT,__oslogstring,cstring_literals")]
static DRAW: [u8; 5] = *b"draw\0";
#[unsafe(link_section = "__TEXT,__oslogstring,cstring_literals")]
static EMPTY: [u8; 1] = *b"\0";

/// What an interval measures.
#[derive(Clone, Copy)]
pub(crate) enum Name {
    /// One `handleEvent:client:` call, start to end.
    Key,
    /// The session's handling of one key (conversion, prediction).
    Session,
    /// One `drawRect:` of the candidate panel.
    Draw,
}

impl Name {
    fn as_ptr(self) -> *const c_char {
        match self {
            Name::Key => KEY.as_ptr().cast(),
            Name::Session => SESSION.as_ptr().cast(),
            Name::Draw => DRAW.as_ptr().cast(),
        }
    }
}

/// An os_log_t: an immutable, thread-safe object that lives for the process.
struct Log(*mut c_void);
// SAFETY: os_log_t objects may be used from any thread.
unsafe impl Send for Log {}
// SAFETY: as above.
unsafe impl Sync for Log {}

fn log() -> Option<&'static Log> {
    static LOG: OnceLock<Option<Log>> = OnceLock::new();
    LOG.get_or_init(|| {
        let subsystem = CString::new(crate::variant::current().bundle_id.as_str()).ok()?;
        // SAFETY: both are NUL-terminated strings; os_log_create copies them.
        let log = unsafe { os_log_create(subsystem.as_ptr(), c"PointsOfInterest".as_ptr()) };
        (!log.is_null()).then_some(Log(log))
    })
    .as_ref()
}

fn emit(log: &Log, kind: u8, name: Name) {
    // The argument buffer of an empty format: summary byte and argument count.
    let mut buf = [0u8; 2];
    // SAFETY: the log is valid for the process; the name and format are
    // NUL-terminated statics in this image; buf holds the encoded (empty)
    // argument list and its length is given.
    unsafe {
        _os_signpost_emit_with_name_impl(
            (&raw const __dso_handle).cast(),
            log.0,
            kind,
            ID_EXCLUSIVE,
            name.as_ptr(),
            EMPTY.as_ptr().cast(),
            buf.as_mut_ptr(),
            buf.len() as u32,
        );
    }
}

/// An open interval; it ends when dropped.
pub(crate) struct Interval {
    log: &'static Log,
    name: Name,
}

impl Drop for Interval {
    fn drop(&mut self) {
        emit(self.log, INTERVAL_END, self.name);
    }
}

/// Begins an interval when a tool is recording signposts; otherwise `None`.
pub(crate) fn interval(name: Name) -> Option<Interval> {
    let log = log()?;
    // SAFETY: the log is valid for the process.
    if !unsafe { os_signpost_enabled(log.0) } {
        return None;
    }
    emit(log, INTERVAL_BEGIN, name);
    Some(Interval { log, name })
}
