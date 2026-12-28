//! Float output for JIT code. It is in Rust, unlike the other print helpers, so
//! that a float has the same text as on the other engines.

use adesh_runtime::ShownFloat;
use std::fmt::Display;
use std::io::Write;

fn show(value: impl Display, end: &str) {
    let mut out = std::io::stdout();
    let _ = write!(out, "{value}{end}");
    let _ = out.flush();
}

pub extern "C" fn print_f64(value: f64) {
    show(ShownFloat(value), "");
}

pub extern "C" fn print_f64_nl(value: f64) {
    show(ShownFloat(value), "\n");
}

pub extern "C" fn print_f32(value: f32) {
    show(ShownFloat(value), "");
}

pub extern "C" fn print_f32_nl(value: f32) {
    show(ShownFloat(value), "\n");
}

/// Append a float to a file.
///
/// # Safety
/// `path` is null or a NUL-terminated string.
pub unsafe extern "C" fn file_write_f64(path: *const u8, value: f64) {
    if path.is_null() {
        return;
    }
    // SAFETY: the caller passes a NUL-terminated string.
    let path = unsafe { std::ffi::CStr::from_ptr(path.cast()) };
    let Ok(path) = path.to_str() else { return };
    let file = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(path);
    if let Ok(mut file) = file {
        let _ = write!(file, "{}", ShownFloat(value));
    }
}
