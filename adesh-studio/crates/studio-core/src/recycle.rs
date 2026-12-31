use crate::{StudioError, StudioResult};
use std::path::Path;

#[cfg(windows)]
pub fn recycle(path: &Path) -> StudioResult<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::{core::HSTRING, Win32::{System::Com::*, UI::Shell::*}};
    fn shell(path: &Path) -> windows::core::Result<()> {
        // SAFETY: This worker initializes its own apartment, owns all COM objects,
        // and drops them before uninitializing. Shell receives an owned UTF-16 path.
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
            struct Apartment;
            impl Drop for Apartment {
                fn drop(&mut self) {
                    // SAFETY: Paired with the successful CoInitializeEx above.
                    unsafe { CoUninitialize(); }
                }
            }
            let _apartment = Apartment;
            let operation: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER)?;
            operation.SetOperationFlags(FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT | FOF_NO_CONNECTED_ELEMENTS | FOFX_RECYCLEONDELETE | FOFX_EARLYFAILURE)?;
            // Shell parsing does not accept the verbatim prefix returned by canonicalize.
            let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
            if wide.starts_with(&[92, 92, 63, 92, 85, 78, 67, 92]) { wide.splice(..8, [92, 92]); }
            else if wide.starts_with(&[92, 92, 63, 92]) { wide.drain(..4); }
            let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from_wide(&wide), None)?;
            operation.DeleteItem(&item, None)?;
            operation.PerformOperations()?;
            if operation.GetAnyOperationsAborted()?.as_bool() { return Err(windows::core::Error::from_hresult(windows::core::HRESULT(0x80004004u32 as i32))); }
            Ok(())
        }
    }
    let path = path.to_path_buf();
    std::thread::spawn(move || shell(&path).map_err(|error| StudioError::new("recycle_failed", format!("Windows could not move this entry to the Recycle Bin (0x{:08X}). Refresh Explorer before retrying.", error.code().0 as u32))))
        .join().map_err(|_| StudioError::new("recycle_failed", "The Recycle Bin operation was interrupted."))?
}

#[cfg(not(windows))]
pub fn recycle(_path: &Path) -> StudioResult<()> {
    Err(StudioError::new("unsupported_capability", "Recycle Bin deletion is currently available on Windows only. No files were removed."))
}
