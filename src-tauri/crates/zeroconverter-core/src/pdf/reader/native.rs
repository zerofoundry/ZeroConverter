//! Checked PDFium runtime and ABI for the pinned Windows x64 build, 153.0.7999.0.
use crate::app_error::AppError;
use libloading::os::windows::{Library, LOAD_LIBRARY_SEARCH_SYSTEM32};
use sha2::{Digest, Sha256};
use std::{
    ffi::c_void,
    fs::OpenOptions,
    io,
    os::windows::fs::OpenOptionsExt,
    path::{Component, Path, PathBuf, Prefix},
    sync::{Mutex, MutexGuard},
};

// The file as published in pypdfium2 5.13.0 (bblanchon/pdfium-binaries, no V8).
// scripts/fetch-pdfium.mjs stages the same bytes. Keep the two in step.
const HASH: &str = "fb898a1f5ace57805834f390407500bdb6ef93eff326a252ad334a8aae809d8e";
const DLL_BYTES: u64 = 7_260_672;
static ENGINE: Mutex<()> = Mutex::new(());
// Reject same-worker recursion instead of waiting for our own session to end.
thread_local! { static ACTIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

fn unavailable() -> AppError {
    AppError::Execute(
        "The PDF reader is missing or incompatible. Repair the installation and try again.".into(),
    )
}

fn runtime_path() -> Result<PathBuf, AppError> {
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os("ZC_PDFIUM_PATH") {
        return Ok(path.into());
    }
    Ok(std::env::current_exe()
        .map_err(|_| unavailable())?
        .with_file_name("pdfium.dll"))
}

fn local(path: &Path) -> bool {
    path.is_absolute()
        && matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
}

fn verified(path: &Path) -> Result<Library, AppError> {
    // Never fall back to a name, a relative path, PATH or the working directory.
    if !local(path) {
        return Err(unavailable());
    }
    let path = path.canonicalize().map_err(|_| unavailable())?;
    if !local(&path) {
        return Err(unavailable());
    }
    // Keep the verified file open for reading only through LoadLibraryExW.
    let mut file = OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&path)
        .map_err(|_| unavailable())?;
    if file.metadata().map_err(|_| unavailable())?.len() != DLL_BYTES {
        return Err(unavailable());
    }
    let mut hash = Sha256::new();
    let len = io::copy(&mut file, &mut hash).map_err(|_| unavailable())?;
    if len != DLL_BYTES || format!("{:x}", hash.finalize()) != HASH {
        return Err(unavailable());
    }
    // SAFETY: pinned hash, canonical absolute path, system dependencies only.
    unsafe { Library::load_with_flags(path, LOAD_LIBRARY_SEARCH_SYSTEM32) }
        .map_err(|_| unavailable())
}

/// Another job is using the engine right now.
pub(super) fn busy() -> bool {
    matches!(ENGINE.try_lock(), Err(std::sync::TryLockError::WouldBlock))
}

pub(super) fn available() -> bool {
    runtime_path().and_then(|path| verified(&path)).is_ok()
}

pub(in crate::pdf) type Handle = *mut c_void;

#[repr(C)]
pub(in crate::pdf) struct FileWrite {
    pub version: i32,
    pub write_block: unsafe extern "C" fn(*mut FileWrite, *const c_void, u32) -> i32,
}

#[repr(C)]
pub(in crate::pdf) struct Pause {
    pub version: i32,
    pub check: extern "C" fn(*mut Pause) -> i32,
    pub user: Handle,
}

// Hold both the DLL and the global lock until after FPDF_DestroyLibrary.
// The guard also prevents moving an initialized session to another worker.
macro_rules! bindings {
    ($($name:ident: fn($($ty:ty),*) $(-> $ret:ty)?),* $(,)?)=>{
        #[allow(non_snake_case)]
        pub(in crate::pdf) struct Api {
            $(pub(in crate::pdf) $name:unsafe extern "system" fn($($ty),*) $(-> $ret)?,)*
            _library: Library,
            _guard: MutexGuard<'static, ()>,
        }
        impl Api {
            pub(in crate::pdf) fn load()->Result<Self,AppError>{
                if ACTIVE.get() {
                    return Err(AppError::Execute("Finish the current PDF before opening another on this worker.".into()));
                }
                let guard=ENGINE.lock().map_err(|_|unavailable())?;
                let lib=verified(&runtime_path()?)?;
                // SAFETY: ABI matches the pinned runtime. Resolve every export before
                // initializing PDFium. The API owns the library for their lifetime.
                unsafe {
                    let api=Self{
                        $($name:*lib.get(stringify!($name).as_bytes()).map_err(|_|unavailable())?,)*
                        _library:lib,
                        _guard:guard,
                    };
                    (api.FPDF_InitLibrary)();
                    ACTIVE.set(true);
                    Ok(api)
                }
            }
        }
    }
}

bindings! {
    FPDF_InitLibrary:fn(),
    FPDF_DestroyLibrary:fn(),
    FPDF_LoadMemDocument64:fn(*const u8,usize,*const i8)->Handle,
    FPDF_GetLastError:fn()->u32,
    FPDF_GetPageCount:fn(Handle)->i32,
    FPDF_CloseDocument:fn(Handle),
    FPDF_LoadPage:fn(Handle,i32)->Handle,
    FPDF_GetPageWidthF:fn(Handle)->f32,
    FPDF_GetPageHeightF:fn(Handle)->f32,
    FPDF_ClosePage:fn(Handle),
    FPDFBitmap_CreateEx:fn(i32,i32,i32,*mut u8,i32)->Handle,
    FPDFBitmap_Destroy:fn(Handle),
    FPDF_RenderPageBitmap_Start:fn(Handle,Handle,i32,i32,i32,i32,i32,i32,*mut Pause)->i32,
    FPDF_RenderPage_Close:fn(Handle),
    FPDFText_LoadPage:fn(Handle)->Handle,
    FPDFText_ClosePage:fn(Handle),
    FPDFText_CountChars:fn(Handle)->i32,
    FPDFText_GetText:fn(Handle,i32,i32,*mut u16)->i32,
    FPDF_CreateNewDocument:fn()->Handle,
    FPDF_ImportPagesByIndex:fn(Handle,Handle,*const i32,u32,i32)->i32,
    FPDF_SaveAsCopy:fn(Handle,*mut FileWrite,u32)->i32,
}

impl Drop for Api {
    fn drop(&mut self) {
        // SAFETY: load only returns a fully initialized, exclusive instance.
        unsafe { (self.FPDF_DestroyLibrary)() }
        ACTIVE.set(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_search_paths_and_wrong_contents() {
        for path in [
            r"pdfium.dll",
            r".\lib\pdfium.dll",
            r"C:pdfium.dll",
            r"\\server\share\pdfium.dll",
        ] {
            assert!(!local(Path::new(path)));
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pdfium.dll");
        std::fs::File::create_new(&path)
            .unwrap()
            .set_len(DLL_BYTES)
            .unwrap();
        assert!(verified(&path).is_err());
    }
}
