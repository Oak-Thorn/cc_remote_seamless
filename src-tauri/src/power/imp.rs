//! macOS IOKit power-assertion FFI.
//!
//! Declared by hand rather than pulling in an IOKit crate: this is two functions
//! and one constant, and the app already links IOKit transitively through Tauri's
//! macOS dependencies.

use std::ffi::c_void;

pub(super) type AssertionId = u32;

// CFStringRef / CFAllocatorRef, opaque here.
type CFStringRef = *const c_void;
type CFAllocatorRef = *const c_void;

const K_IOPM_ASSERTION_LEVEL_ON: u32 = 255;
const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const K_IO_RETURN_SUCCESS: i32 = 0;

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOPMAssertionCreateWithName(
        assertion_type: CFStringRef,
        assertion_level: u32,
        assertion_name: CFStringRef,
        assertion_id: *mut AssertionId,
    ) -> i32;
    fn IOPMAssertionRelease(assertion_id: AssertionId) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFStringCreateWithBytes(
        alloc: CFAllocatorRef,
        bytes: *const u8,
        num_bytes: isize,
        encoding: u32,
        is_external_representation: bool,
    ) -> CFStringRef;
    fn CFRelease(cf: *const c_void);
}

/// Owned CFString that releases itself, so early returns cannot leak it.
struct CFString(CFStringRef);

impl CFString {
    fn new(s: &str) -> Option<Self> {
        // SAFETY: `s` outlives the call, and CFStringCreateWithBytes copies the
        // bytes rather than borrowing them.
        let raw = unsafe {
            CFStringCreateWithBytes(
                std::ptr::null(),
                s.as_ptr(),
                s.len() as isize,
                K_CF_STRING_ENCODING_UTF8,
                false,
            )
        };
        if raw.is_null() {
            None
        } else {
            Some(Self(raw))
        }
    }
}

impl Drop for CFString {
    fn drop(&mut self) {
        // SAFETY: self.0 is non-null (checked in new) and owned by us.
        unsafe { CFRelease(self.0) }
    }
}

/// Hold off idle system sleep until the returned id is released.
pub(super) fn create(name: &str) -> Result<AssertionId, String> {
    // The assertion type is identified by this exact string constant.
    let assertion_type =
        CFString::new("PreventUserIdleSystemSleep").ok_or("CFString alloc failed (type)")?;
    let assertion_name = CFString::new(name).ok_or("CFString alloc failed (name)")?;

    let mut id: AssertionId = 0;
    // SAFETY: both CFStrings are valid for the duration of the call, and `id` is
    // a live out-param.
    let result = unsafe {
        IOPMAssertionCreateWithName(
            assertion_type.0,
            K_IOPM_ASSERTION_LEVEL_ON,
            assertion_name.0,
            &mut id,
        )
    };

    if result != K_IO_RETURN_SUCCESS {
        return Err(format!("IOPMAssertionCreateWithName failed: {:#x}", result));
    }
    Ok(id)
}

pub(super) fn release(id: AssertionId) {
    // SAFETY: `id` came from a successful create and is released exactly once —
    // the caller takes it out of the Option before calling.
    let result = unsafe { IOPMAssertionRelease(id) };
    if result != K_IO_RETURN_SUCCESS {
        tracing::warn!("IOPMAssertionRelease failed: {:#x}", result);
    }
}
