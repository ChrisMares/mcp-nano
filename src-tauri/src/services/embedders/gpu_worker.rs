use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use serde::{de::DeserializeOwned, Serialize};

use super::dense::DenseModel;
use super::reranker::RerankerModel;
use super::InferenceDevice;

const WORKER_FLAG: &str = "--gpu-inference-worker";
const WORKER_STARTUP_TIMEOUT: Duration = Duration::from_secs(90);
const WORKER_INFERENCE_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug)]
pub(crate) struct GpuInferenceError(String);

impl std::fmt::Display for GpuInferenceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for GpuInferenceError {}

pub(super) enum ModelBackend<T> {
    Local(T),
    Gpu(Box<GpuBackend<T>>),
}

pub(super) struct GpuBackend<T> {
    worker: Mutex<Option<GpuWorker>>,
    directory: PathBuf,
    fallback: OnceLock<(T, String)>,
    on_change: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl<T> ModelBackend<T> {
    pub(super) fn gpu(
        executable: Option<&Path>,
        model_dir: &Path,
        role: &str,
        device: InferenceDevice,
    ) -> Result<Self> {
        let exe = match executable {
            Some(path) => path.to_path_buf(),
            None => std::env::current_exe().context("locating MCP Nano executable")?,
        };
        let provider = match device {
            InferenceDevice::Cuda
                if cfg!(all(
                    feature = "cuda",
                    any(target_os = "linux", target_os = "windows")
                )) =>
            {
                "cuda"
            }
            InferenceDevice::DirectMl if cfg!(all(feature = "directml", target_os = "windows")) => {
                "directml"
            }
            InferenceDevice::Cuda | InferenceDevice::DirectMl => {
                anyhow::bail!(
                    "This build does not include the {} execution provider",
                    device.label()
                )
            }
            InferenceDevice::Cpu => anyhow::bail!("CPU inference does not use a GPU worker"),
        };
        let mut command = Command::new(exe);
        command.args([WORKER_FLAG, role, provider]).arg(model_dir);
        let mut worker = GpuWorker::start(&mut command)?;
        worker
            .receive_timeout::<()>(WORKER_STARTUP_TIMEOUT)?
            .map_err(|message| anyhow!(message))?;
        Ok(Self::Gpu(Box::new(GpuBackend {
            worker: Mutex::new(Some(worker)),
            directory: model_dir.to_owned(),
            fallback: OnceLock::new(),
            on_change: None,
        })))
    }

    pub(super) fn enable_fallback(&mut self, notify: Arc<dyn Fn() + Send + Sync>) {
        if let Self::Gpu(gpu) = self {
            gpu.on_change = Some(notify);
        }
    }

    pub(super) fn reason(&self) -> Option<&str> {
        match self {
            Self::Gpu(gpu) => gpu.fallback.get().map(|(_, reason)| reason.as_str()),
            Self::Local(_) => None,
        }
    }

    pub(super) fn infer<R: DeserializeOwned>(
        &self,
        request: impl Serialize,
        load: impl FnOnce(&Path, InferenceDevice) -> Result<T>,
        run: impl FnOnce(&T) -> Result<R>,
    ) -> Result<R> {
        let GpuBackend {
            worker,
            directory,
            fallback,
            on_change,
        } = match self {
            Self::Local(model) => return run(model),
            Self::Gpu(gpu) => gpu.as_ref(),
        };
        let mut guard = worker
            .lock()
            .map_err(|_| GpuInferenceError("GPU worker unavailable. Restart MCP Nano.".into()))?;
        let mut did_switch = false;
        if fallback.get().is_none() {
            let error = match GpuWorker::infer(&mut guard, request) {
                Ok(result) => return Ok(result),
                Err(error) => error,
            };
            guard.take();
            tracing::warn!(
                "GPU inference failed for {}: {error:#}; retrying on CPU",
                directory.display()
            );
            let detail = error.to_string().to_ascii_lowercase();
            let reason = if ["vram", "gpu memory", "out of memory"]
                .iter()
                .any(|s| detail.contains(s))
            {
                "There wasn’t enough free GPU memory."
            } else {
                "GPU inference stopped responding or failed."
            };
            let cpu =
                load(directory, InferenceDevice::Cpu).map_err(|e| fallback_error(reason, e))?;
            fallback.get_or_init(|| (cpu, format!("{reason} Using CPU until restart.")));
            did_switch = true;
        }
        drop(guard);
        if did_switch {
            if let Some(notify) = on_change {
                notify();
            }
        }
        let (cpu, reason) = fallback.get().context("missing CPU fallback")?;
        run(cpu).map_err(|e| fallback_error(reason, e))
    }
}

fn fallback_error(reason: &str, error: anyhow::Error) -> anyhow::Error {
    tracing::error!("CPU fallback failed: {error:#}");
    GpuInferenceError(format!(
        "{reason} CPU inference also failed. Free memory and restart MCP Nano, then retry."
    ))
    .into()
}

pub(super) struct GpuWorker {
    child: Child,
    input: BufWriter<ChildStdin>,
    lines_rx: Receiver<io::Result<String>>,
}

impl GpuWorker {
    fn start(command: &mut Command) -> Result<Self> {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("starting the GPU inference worker")?;
        let input = BufWriter::new(child.stdin.take().expect("piped stdin"));
        let stdout = child.stdout.take().expect("piped stdout");
        let (tx, rx) = mpsc::channel::<io::Result<String>>();
        let spawn_res = std::thread::Builder::new()
            .name("gpu-worker-stdout".into())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                loop {
                    let mut line = String::new();
                    match reader.read_line(&mut line) {
                        Ok(0) => break,
                        Ok(_) => {
                            if tx.send(Ok(line)).is_err() {
                                break;
                            }
                        }
                        Err(e) => {
                            let _ = tx.send(Err(e));
                            break;
                        }
                    }
                }
            });
        if let Err(e) = spawn_res {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e).context("spawning GPU worker reader thread");
        }
        Ok(Self {
            child,
            input,
            lines_rx: rx,
        })
    }

    fn receive_timeout<R: DeserializeOwned>(
        &mut self,
        timeout: Duration,
    ) -> Result<std::result::Result<R, String>> {
        match self.lines_rx.recv_timeout(timeout) {
            Ok(Ok(line)) => serde_json::from_str(&line).context("reading GPU worker response"),
            Ok(Err(e)) => Err(e).context("reading from GPU worker stdout"),
            Err(RecvTimeoutError::Timeout) => {
                anyhow::bail!(
                    "GPU worker timed out after {}s without responding",
                    timeout.as_secs()
                );
            }
            Err(RecvTimeoutError::Disconnected) => {
                for _ in 0..20 {
                    if let Ok(Some(status)) = self.child.try_wait() {
                        anyhow::bail!("GPU worker exited ({status})");
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                let _ = self.child.kill();
                let status = self
                    .child
                    .wait()
                    .context("waiting for GPU worker to exit")?;
                anyhow::bail!("GPU worker closed stdout and was killed ({status})");
            }
        }
    }

    pub(super) fn infer<R: DeserializeOwned>(
        guard: &mut Option<Self>,
        request: impl Serialize,
    ) -> Result<R> {
        let stopped = || {
            let message = "The GPU inference worker stopped. Restart MCP Nano to retry, \
                           or start it with MCP_NANO_DEVICE=cpu.";
            GpuInferenceError(message.to_string())
        };
        let worker = guard.as_mut().ok_or_else(stopped)?;
        let response = send(&mut worker.input, request)
            .and_then(|()| worker.receive_timeout::<R>(WORKER_INFERENCE_TIMEOUT));
        match response {
            Ok(result) => result.map_err(|message| GpuInferenceError(message).into()),
            Err(error) => {
                tracing::error!(
                    "Lost GPU inference worker (pid {}): {error:#}",
                    worker.child.id()
                );
                guard.take();
                Err(stopped().into())
            }
        }
    }
}

impl Drop for GpuWorker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn send(writer: &mut impl Write, value: impl Serialize) -> Result<()> {
    serde_json::to_writer(&mut *writer, &value)?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    Ok(())
}

fn serve<M, Q, R>(model: Result<M>, infer: impl Fn(&M, Q) -> Result<R>) -> Result<()>
where
    Q: DeserializeOwned,
    R: Serialize,
{
    let mut output = io::BufWriter::new(io::stdout().lock());
    send(
        &mut output,
        model.as_ref().map(|_| ()).map_err(|e| format!("{e:#}")),
    )?;
    let Ok(model) = model else {
        return Ok(());
    };
    for line in io::stdin().lock().lines() {
        let request = serde_json::from_str(&line?)?;
        let reply = infer(&model, request).map_err(|e| format!("{e:#}"));
        send(&mut output, reply)?;
    }
    Ok(())
}

pub fn run_gpu_worker_if_requested() -> Option<i32> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(WORKER_FLAG.as_ref()) {
        return None;
    }
    let result = (|| {
        let role = args.next().context("missing GPU worker role")?;
        let device = match args.next().as_deref().and_then(|s| s.to_str()) {
            Some("cuda") => InferenceDevice::Cuda,
            Some("directml") => InferenceDevice::DirectMl,
            _ => anyhow::bail!("invalid GPU worker provider"),
        };
        let model_dir = args.next().context("missing GPU worker model directory")?;
        let model_dir = Path::new(&model_dir);
        match role.to_str() {
            Some("dense") => serve(
                DenseModel::load(model_dir, device),
                |model, (texts, batch_size): (Vec<String>, usize)| model.encode(&texts, batch_size),
            ),
            Some("reranker") => serve(
                RerankerModel::load(model_dir, device),
                |model, (query, documents, batch_size): (String, Vec<String>, usize)| {
                    model.rerank(&query, &documents, batch_size)
                },
            ),
            _ => anyhow::bail!("invalid GPU worker role"),
        }
    })();
    Some(match result {
        Ok(()) => 0,
        Err(error) => {
            let _ = writeln!(io::stderr(), "GPU inference worker: {error:#}");
            1
        }
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn failed_cpu_load_is_fatal_for_ingestion_and_does_not_report_a_switch() {
        let backend = ModelBackend::Gpu(Box::new(GpuBackend {
            worker: Mutex::new(None),
            directory: PathBuf::new(),
            fallback: OnceLock::new(),
            on_change: Some(Arc::new(|| panic!("CPU was not loaded"))),
        }));
        let error = backend
            .infer((), |_, _| anyhow::bail!("load failure"), |_: &()| Ok(()))
            .unwrap_err();
        assert!(error.is::<GpuInferenceError>());
        assert!(error.to_string().contains("CPU inference also failed"));
        assert!(backend.reason().is_none());
    }

    #[test]
    fn concurrent_requests_retry_once_and_share_cpu_after_gpu_failure() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        for script in [
            r#"read -r request; printf '%s\n' '{"Err":"Not enough free VRAM"}'"#,
            "read -r request; kill -KILL $$",
        ] {
            let changes = Arc::new(AtomicUsize::new(0));
            let count = changes.clone();
            let loads = AtomicUsize::new(0);
            let backend = ModelBackend::Gpu(Box::new(GpuBackend {
                worker: Mutex::new(Some(
                    GpuWorker::start(Command::new("/bin/sh").args(["-c", script])).unwrap(),
                )),
                directory: PathBuf::new(),
                fallback: OnceLock::new(),
                on_change: Some(Arc::new(move || {
                    count.fetch_add(1, Ordering::SeqCst);
                })),
            }));
            std::thread::scope(|scope| {
                for n in 0..8 {
                    let backend = &backend;
                    let loads = &loads;
                    scope.spawn(move || {
                        let value = backend
                            .infer(
                                n,
                                |_, device| {
                                    assert_eq!(device, InferenceDevice::Cpu);
                                    loads.fetch_add(1, Ordering::SeqCst);
                                    Ok(10)
                                },
                                |cpu| Ok(cpu + n),
                            )
                            .unwrap();
                        assert_eq!(value, 10 + n);
                    });
                }
            });
            assert_eq!(changes.load(Ordering::SeqCst), 1);
            assert_eq!(loads.load(Ordering::SeqCst), 1);
            assert!(backend.reason().unwrap().contains("CPU"));
        }
    }

    #[test]
    fn inference_error_allows_retry_but_worker_death_fails_safely() {
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            r#"read -r request
               printf '%s\n' '{"Err":"Not enough free VRAM"}'
               read -r request
               printf '%s\n' '{"Ok":[42]}'
               read -r request
               kill -KILL $$"#,
        ]);
        let mut worker = Some(GpuWorker::start(&mut command).unwrap());

        let memory_error = GpuWorker::infer::<Vec<i32>>(&mut worker, ()).unwrap_err();
        assert!(memory_error.is::<GpuInferenceError>());
        assert_eq!(memory_error.to_string(), "Not enough free VRAM");
        assert_eq!(GpuWorker::infer::<Vec<i32>>(&mut worker, ()).unwrap(), [42]);

        let crash_error = GpuWorker::infer::<Vec<i32>>(&mut worker, ()).unwrap_err();
        assert!(crash_error.is::<GpuInferenceError>());
        assert!(crash_error
            .to_string()
            .contains("GPU inference worker stopped"));
        assert!(worker.is_none());
    }
}
