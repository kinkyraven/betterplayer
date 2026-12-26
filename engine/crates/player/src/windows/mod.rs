pub mod controllers;
pub mod dlss;
pub mod dlss5;
pub mod egl;
pub mod framegen;
pub mod fruc;
pub mod portals;
pub mod probe;
mod share;
pub mod shared;
pub mod vr;

use std::path::PathBuf;
use std::sync::OnceLock;

use libloading::Library;
use libloading::os::windows::{LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, Library as WinLibrary};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::LibraryLoader::{GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW, GetModuleHandleExW};
use windows::core::PCWSTR;

use crate::enhance::EnhanceCapabilities;

pub fn module_dir() -> Option<PathBuf> {
    unsafe {
        let mut module = HMODULE::default();
        let flags = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
        GetModuleHandleExW(flags, PCWSTR(module_dir as *const () as *const u16), &mut module).ok()?;
        let mut buf = [0u16; 1024];
        let len = GetModuleFileNameW(Some(module), &mut buf) as usize;
        if len == 0 {
            return None;
        }
        let path = String::from_utf16_lossy(&buf[..len]);
        let path = match path.strip_prefix(r"\\?\UNC\") {
            Some(rest) => format!(r"\\{rest}"),
            None => path.strip_prefix(r"\\?\").map(str::to_owned).unwrap_or(path),
        };
        PathBuf::from(path).parent().map(PathBuf::from)
    }
}

pub fn load_dll(name: &str) -> Result<Library, String> {
    let mut errors = Vec::new();
    if let Some(path) = module_dir().map(|d| d.join(name)) {
        if path.exists() {
            match unsafe { WinLibrary::load_with_flags(&path, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS) } {
                Ok(lib) => return Ok(lib.into()),
                Err(e) => errors.push(format!("{}: {}", path.display(), describe(&e))),
            }
        } else {
            errors.push(format!("{}: not there", path.display()));
        }
    }
    match unsafe { Library::new(name) } {
        Ok(lib) => Ok(lib),
        Err(e) => {
            errors.push(format!("{name} on the search path: {}", describe(&e)));
            Err(errors.join("; "))
        }
    }
}

fn describe(e: &libloading::Error) -> String {
    match std::error::Error::source(e) {
        Some(cause) => format!("{e} ({cause})"),
        None => e.to_string(),
    }
}

fn frame_gen(gpu: &str) -> Result<(), String> {
    static PROBE: OnceLock<Result<(), String>> = OnceLock::new();
    PROBE
        .get_or_init(|| {
            fruc::available().map_err(|e| {
                let missing: Vec<&str> = [fruc::DLL, fruc::CUDA_DLL].into_iter().filter(|name| !module_dir().is_some_and(|d| d.join(name).exists())).collect();
                if missing.is_empty() { e } else { format!("{} not found next to the engine", missing.join(" and ")) }
            })?;
            if gpu.contains("RTX") { Ok(()) } else { fruc::probe() }
        })
        .clone()
}

pub fn capabilities() -> EnhanceCapabilities {
    let gpu = match probe::gpu() {
        Ok(g) => g,
        Err(e) => return EnhanceCapabilities::none(&e),
    };
    if !gpu.nvidia {
        return EnhanceCapabilities { gpu: Some(gpu.name.clone()), ..EnhanceCapabilities::none("needs an NVIDIA RTX card") };
    }
    if gpu.driver > 0.0 && gpu.driver < probe::VSR_MIN_DRIVER {
        let reason = format!("NVIDIA driver {:.2} is below {:.2}", gpu.driver, probe::VSR_MIN_DRIVER);
        return EnhanceCapabilities { gpu: Some(gpu.name.clone()), ..EnhanceCapabilities::none(&reason) };
    }
    let frame_gen_reason = frame_gen(&gpu.name).err();
    let dlss_reason = dlss5::available().err();
    EnhanceCapabilities {
        vsr: true,
        frame_gen: frame_gen_reason.is_none(),
        dlss: dlss_reason.is_none(),
        vsr_reason: None,
        frame_gen_reason,
        dlss_reason,
        gpu: Some(gpu.name),
        ..EnhanceCapabilities::none("")
    }
}
