use std::ffi::c_void;
use std::ptr;

use anyhow::{Context, Result};
use libloading::Library;

const MIB: usize = 1024 * 1024;
const DESKTOP_RESERVE: usize = 768 * MIB;
const MODEL_STARTUP: usize = 512 * MIB;
type CudaContext = *mut c_void;

type CuPrimaryCtxRetainFn = unsafe extern "system" fn(*mut CudaContext, i32) -> i32;
type CuPrimaryCtxReleaseFn = unsafe extern "system" fn(i32) -> i32;
type CuCtxPushCurrentFn = unsafe extern "system" fn(CudaContext) -> i32;
type CuCtxPopCurrentFn = unsafe extern "system" fn(*mut CudaContext) -> i32;
type CuMemGetInfoFn = unsafe extern "system" fn(*mut usize, *mut usize) -> i32;

pub(super) struct CudaMemory {
    ordinal: i32,
    device: i32,
    hidden_size: usize,
    num_attention_heads: usize,
    retain: CuPrimaryCtxRetainFn,
    release: CuPrimaryCtxReleaseFn,
    push: CuCtxPushCurrentFn,
    pop: CuCtxPopCurrentFn,
    mem_info: CuMemGetInfoFn,
    _driver: Library,
}

impl CudaMemory {
    pub(super) fn new(
        ordinal: i32,
        hidden_size: usize,
        num_attention_heads: usize,
    ) -> Result<Self> {
        #[cfg(target_os = "linux")]
        let driver = unsafe { Library::new("libcuda.so.1") };
        #[cfg(target_os = "windows")]
        let driver = unsafe {
            use libloading::os::windows::{
                Library as WindowsLibrary, LOAD_LIBRARY_SEARCH_SYSTEM32,
            };
            WindowsLibrary::load_with_flags("nvcuda.dll", LOAD_LIBRARY_SEARCH_SYSTEM32)
                .map(Library::from)
        };
        let driver = driver.context("loading NVIDIA CUDA driver for VRAM checks")?;
        let mut device = 0;
        let (retain, release, push, pop, mem_info) = unsafe {
            let init = driver.get::<unsafe extern "system" fn(u32) -> i32>(b"cuInit")?;
            let get_device =
                driver.get::<unsafe extern "system" fn(*mut i32, i32) -> i32>(b"cuDeviceGet")?;
            check("cuInit", init(0))?;
            check("cuDeviceGet", get_device(&mut device, ordinal))?;
            let retain = *driver.get::<CuPrimaryCtxRetainFn>(b"cuDevicePrimaryCtxRetain")?;
            let release =
                *driver.get::<CuPrimaryCtxReleaseFn>(b"cuDevicePrimaryCtxRelease_v2")?;
            let push = *driver.get::<CuCtxPushCurrentFn>(b"cuCtxPushCurrent_v2")?;
            let pop = *driver.get::<CuCtxPopCurrentFn>(b"cuCtxPopCurrent_v2")?;
            let mem_info = *driver.get::<CuMemGetInfoFn>(b"cuMemGetInfo_v2")?;
            (retain, release, push, pop, mem_info)
        };
        let memory = Self {
            ordinal,
            device,
            hidden_size: hidden_size.max(1),
            num_attention_heads: num_attention_heads.max(1),
            retain,
            release,
            push,
            pop,
            mem_info,
            _driver: driver,
        };
        memory.ensure_free(DESKTOP_RESERVE + MODEL_STARTUP)?;
        Ok(memory)
    }

    pub(super) fn check_batch(&self, batch: usize, seq_len: usize) -> Result<()> {
        let attention =
            batch * seq_len * seq_len * self.num_attention_heads * 2 * size_of::<f32>();
        let activations = batch * seq_len * self.hidden_size * 8 * size_of::<f32>();
        self.ensure_free(DESKTOP_RESERVE + attention + activations)
    }

    fn ensure_free(&self, required: usize) -> Result<()> {
        let free = self.free_bytes().with_context(|| {
            format!("Could not check free VRAM on CUDA device {}. Free GPU memory and retry, or start MCP Nano with MCP_NANO_DEVICE=cpu.", self.ordinal)
        })?;
        check_budget(self.ordinal, free, required)
    }

    fn free_bytes(&self) -> Result<usize> {
        unsafe {
            let mut context = ptr::null_mut();
            check(
                "cuDevicePrimaryCtxRetain",
                (self.retain)(&mut context, self.device),
            )?;
            let mut free = 0;
            let mut total = 0;
            let result = check("cuCtxPushCurrent", (self.push)(context)).and_then(|()| {
                let info = check("cuMemGetInfo", (self.mem_info)(&mut free, &mut total));
                let popped = check("cuCtxPopCurrent", (self.pop)(&mut context));
                info.and(popped)
            });
            let released = check("cuDevicePrimaryCtxRelease", (self.release)(self.device));
            result.and(released)?;
            Ok(free)
        }
    }
}

fn check(operation: &str, status: i32) -> Result<()> {
    anyhow::ensure!(
        status == 0,
        "{operation} failed with CUDA driver error {status}"
    );
    Ok(())
}

fn check_budget(ordinal: i32, free: usize, required: usize) -> Result<()> {
    anyhow::ensure!(
        free >= required,
        "Not enough free VRAM on CUDA device {ordinal}: {} MiB available, about {} MiB needed. \
         Free GPU memory and retry, or start MCP Nano with MCP_NANO_DEVICE=cpu.",
        free / MIB,
        required.div_ceil(MIB)
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insufficient_vram_reports_selected_device_and_required_memory() {
        let message = check_budget(2, 128 * MIB, 256 * MIB)
            .unwrap_err()
            .to_string();
        assert!(message.contains("CUDA device 2: 128 MiB available, about 256 MiB needed"));
        assert!(check_budget(2, 256 * MIB, 256 * MIB).is_ok());
    }
}
