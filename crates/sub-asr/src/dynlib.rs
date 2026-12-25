//! Minimal cross-platform dynamic library loader.
//! On Windows uses `LoadLibraryW`/`GetProcAddress`/`FreeLibrary` via `windows` crate
//! to avoid `raw-dylib` / `dlltool` requirements on `x86_64-pc-windows-gnu`.

use std::path::Path;

#[cfg(windows)]
mod inner {
    use std::ffi::{CString, OsStr};
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use windows::core::{PCSTR, PCWSTR};
    use windows::Win32::Foundation::{FreeLibrary, HMODULE};
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

    pub struct DynLib(HMODULE);

    unsafe impl Send for DynLib {}
    unsafe impl Sync for DynLib {}

    impl DynLib {
        pub fn open(path: &Path) -> Result<Self, String> {
            let wide: Vec<u16> = OsStr::new(path)
                .encode_wide()
                .chain(Some(0))
                .collect();
            let handle = unsafe { LoadLibraryW(PCWSTR(wide.as_ptr())) }
                .map_err(|e| format!("LoadLibraryW({}) failed: {}", path.display(), e))?;
            if handle.is_invalid() {
                return Err(format!("LoadLibraryW({}) returned invalid handle", path.display()));
            }
            Ok(Self(handle))
        }

        /// # Safety
        /// Caller must specify the exact C function pointer signature matching `symbol`.
        pub unsafe fn get_symbol<T: Copy>(&self, symbol_with_nul: &[u8]) -> Result<T, String> {
            debug_assert!(symbol_with_nul.ends_with(&[0]));
            let name = PCSTR(symbol_with_nul.as_ptr());
            let proc = GetProcAddress(self.0, name).ok_or_else(|| {
                let s = CString::from_vec_with_nul(symbol_with_nul.to_vec())
                    .map(|c| c.to_string_lossy().into_owned())
                    .unwrap_or_else(|_| "?".to_string());
                format!("GetProcAddress({}) failed", s)
            })?;
            // Size check to prevent catastrophic mismatch.
            debug_assert_eq!(std::mem::size_of::<T>(), std::mem::size_of::<usize>());
            Ok(std::mem::transmute_copy::<usize, T>(&(proc as usize)))
        }
    }

    impl Drop for DynLib {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = FreeLibrary(self.0);
                }
            }
        }
    }
}

#[cfg(not(windows))]
mod inner {
    use libloading::Library;
    use std::path::Path;

    pub struct DynLib(Library);

    impl DynLib {
        pub fn open(path: &Path) -> Result<Self, String> {
            let lib = unsafe { Library::new(path) }
                .map_err(|e| format!("failed to load {}: {}", path.display(), e))?;
            Ok(Self(lib))
        }

        pub unsafe fn get_symbol<T: Copy>(&self, symbol_with_nul: &[u8]) -> Result<T, String> {
            let sym = self
                .0
                .get::<T>(symbol_with_nul)
                .map_err(|e| format!("missing symbol: {}", e))?;
            Ok(*sym)
        }
    }
}

pub use inner::DynLib;

pub fn open_dynlib(path: &Path) -> Result<DynLib, String> {
    DynLib::open(path)
}
