//! C ABI helpers the shipped `Path.adesh` class library calls by bare name.

use crate::{RuntimeValue, aot_store_value};

fn store_str(value: String) -> u64 {
    aot_store_value(RuntimeValue::String(value))
}

#[unsafe(no_mangle)]
pub extern "C" fn path_sep() -> u64 {
    crate::ffi_guard(|| store_str(std::path::MAIN_SEPARATOR.to_string()))
}

#[unsafe(no_mangle)]
pub extern "C" fn path_is_windows() -> u64 {
    crate::ffi_guard(|| aot_store_value(RuntimeValue::Bool(cfg!(windows))))
}

#[unsafe(no_mangle)]
pub extern "C" fn path_current() -> u64 {
    crate::ffi_guard(|| {
        let cwd = std::env::current_dir()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        store_str(cwd)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn path_home() -> u64 {
    crate::ffi_guard(|| {
        let home = std::env::var("USERPROFILE")
            .or_else(|_| std::env::var("HOME"))
            .unwrap_or_else(|_| {
                if cfg!(windows) {
                    r"C:\Users\Default".to_string()
                } else {
                    "/home/user".to_string()
                }
            });
        store_str(home)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn path_temp() -> u64 {
    crate::ffi_guard(|| store_str(std::env::temp_dir().to_string_lossy().into_owned()))
}

#[unsafe(no_mangle)]
pub extern "C" fn path_executable() -> u64 {
    crate::ffi_guard(|| {
        let exe = std::env::current_exe()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        store_str(exe)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn path_canonicalize(path: u64) -> u64 {
    crate::ffi_guard(|| {
        let raw = crate::stream_io::arg_to_string(path);
        let resolved = std::fs::canonicalize(&raw)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or(raw);
        store_str(resolved)
    })
}
