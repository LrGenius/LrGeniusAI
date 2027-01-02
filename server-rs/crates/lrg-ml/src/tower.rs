//! The lazily-loaded, idle-unloadable ort session holder every ONNX family in
//! this crate sits on, and the one place a session is built.
//!
//! Device selection mirrors `config.TORCH_DEVICE`: CoreML on macOS (opt-in, see
//! [`build_session`]), CPU elsewhere (Windows is deliberately CPU-only to avoid
//! VRAM contention with local CUDA LLMs).

use std::path::Path;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Mutex, TryLockError};
use std::time::{SystemTime, UNIX_EPOCH};

use ort::session::Session;

use crate::mapped_weights::Compute;

/// How long any ONNX model of this crate may sit unused before the idle sweep
/// drops it.
///
/// Short, because Lightroom needs the memory: the towers keep up to a gigabyte
/// each of their model file mapped, and loading one again takes about a second.
/// It only has to outlast the gap between two photos of a run, and a user
/// reading search results.
pub(crate) const IDLE_UNLOAD_SECONDS: i64 = 2 * 60;

/// What [`Tower::with`] reports when, after a successful build, there is still
/// nothing loaded: a caller maps it onto its own error type.
#[derive(Debug)]
pub(crate) struct NotLoaded;

/// One lazily-loaded, independently idle-unloaded tower.
///
/// The image and text towers each hold one of these. They used to share a
/// single `Option<Loaded>` that owned both sessions behind one mutex and one
/// idle clock, so anything that touched either tower built both: an
/// embeddings-only run paid for the text tower it never calls, and a semantic
/// search paid for the image tower. Nothing about either tower's cost changes
/// here — only which of them a call makes resident.
pub(crate) struct Tower<T> {
    /// Which model family this tower belongs to ("SigLIP2", "aesthetic"), for
    /// the log lines only.
    family: &'static str,
    loaded: Mutex<Option<T>>,
    /// This tower's own clock. A shared one meant image work refreshing the
    /// text tower's idle timer, so a tower nothing ever called could not be
    /// dropped while the other one was busy.
    last_used_unix: AtomicI64,
    load_error: Mutex<Option<String>>,
}

impl<T> Tower<T> {
    pub(crate) fn new(family: &'static str) -> Self {
        Tower {
            family,
            loaded: Mutex::new(None),
            last_used_unix: AtomicI64::new(0),
            load_error: Mutex::new(None),
        }
    }

    /// Runs `f` against this tower's loaded value, building it first when it is
    /// not there yet.
    ///
    /// `name` reaches the failure log and is only for the human reading it: a
    /// load that fails on a background path has to say which tower it was.
    /// `build` fails with an ort error, `f` with the caller's own error type
    /// `E`, so (for SigLIP2) the tokenizer's error reaches the caller unchanged.
    pub(crate) fn with<R, E: From<ort::Error> + From<NotLoaded>>(
        &self,
        name: &str,
        build: impl FnOnce() -> ort::Result<T>,
        f: impl FnOnce(&mut T) -> Result<R, E>,
    ) -> Result<R, E> {
        let mut guard = self.loaded.lock().unwrap();
        if guard.is_none() {
            let started = std::time::Instant::now();
            match build() {
                Ok(value) => {
                    log::debug!(
                        "Loaded the {} {name} tower in {:?}",
                        self.family,
                        started.elapsed()
                    );
                    *guard = Some(value);
                    *self.load_error.lock().unwrap() = None;
                }
                Err(e) => {
                    log::warn!("Could not load the {} {name} tower: {e}", self.family);
                    *self.load_error.lock().unwrap() = Some(e.to_string());
                    return Err(e.into());
                }
            }
        }
        self.last_used_unix.store(now_unix(), Ordering::Relaxed);
        let loaded = guard.as_mut().ok_or(NotLoaded)?;
        let result = f(loaded);
        // Idle counts from the end of the work: a long batch of texts would
        // otherwise be idle the moment it is done.
        self.last_used_unix.store(now_unix(), Ordering::Relaxed);
        result
    }

    /// Drops this tower's session(s). Safe to call when nothing is loaded.
    ///
    /// The reason is a parameter because this is reached two ways — the
    /// `/unload` route and the idle sweep — and the log line used to say
    /// "due to inactivity" for both. A real `/unload` from the plugin then
    /// looked like an idle timeout in the log, which is the kind of small lie
    /// that costs an hour the next time someone reads it.
    pub(crate) fn unload_with_reason(&self, name: &str, reason: &str) {
        if take(&mut self.loaded.lock().unwrap()) {
            log::debug!("Unloading {} {name} tower ({reason})", self.family);
        }
    }

    pub(crate) fn unload_if_idle(&self, name: &str) {
        if take_if_idle(&self.loaded, &self.last_used_unix) {
            log::debug!("Unloading {} {name} tower (idle)", self.family);
        }
    }

    pub(crate) fn status(&self) -> (&'static str, Option<String>) {
        status_of(&self.loaded, &self.load_error)
    }
}

/// Drops the model in `slot` and gives its memory back to the operating system;
/// true when there was one.
///
/// Dropping alone does not do that. The C library keeps what onnxruntime
/// allocated for reuse after it is freed: on Linux, before the large models'
/// weights were mapped, 1.0 of the text tower's 1.7 GB and nearly all of the
/// image tower's 0.9 GB stayed with the process until this asked for them. Windows needs no such
/// call, its heap returns large blocks as they are freed.
pub(crate) fn take<T>(slot: &mut Option<T>) -> bool {
    let Some(model) = slot.take() else {
        return false;
    };
    drop(model);
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        extern "C" {
            fn malloc_trim(pad: usize) -> std::ffi::c_int;
        }
        // SAFETY: glibc's own function, callable at any time from any thread.
        unsafe { malloc_trim(0) };
    }
    #[cfg(target_os = "macos")]
    {
        extern "C" {
            fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
        }
        // SAFETY: part of macOS's malloc, thread-safe; a null zone means all
        // of them and a goal of 0 as much as possible.
        unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) };
    }
    true
}

/// Drops what `loaded` holds when it has not been used for
/// [`IDLE_UNLOAD_SECONDS`]; true when something was dropped. Never waits: a
/// model whose lock is taken is loading or working, so it is not idle.
pub(crate) fn take_if_idle<T>(loaded: &Mutex<Option<T>>, last_used_unix: &AtomicI64) -> bool {
    let Ok(mut guard) = loaded.try_lock() else {
        return false;
    };
    // Read under the lock, so a use that just ended counts.
    let last = last_used_unix.load(Ordering::Relaxed);
    last != 0 && now_unix() - last >= IDLE_UNLOAD_SECONDS && take(&mut guard)
}

/// What `/health` says about a model. Never waits: the lock is held for as
/// long as the model loads or works, and a health check that hangs for that
/// long reads as a dead backend. A model that is busy counts as loaded.
pub(crate) fn status_of<T>(
    loaded: &Mutex<Option<T>>,
    load_error: &Mutex<Option<String>>,
) -> (&'static str, Option<String>) {
    match loaded.try_lock() {
        Ok(guard) if guard.is_some() => ("loaded", None),
        Err(TryLockError::WouldBlock) => ("loaded", None),
        _ => match load_error.lock().unwrap().clone() {
            Some(err) => ("failed", Some(err)),
            None => ("not_loaded", None),
        },
    }
}

pub(crate) fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// EP selection is env-gated rather than automatic-on-macOS for now:
/// spike S2 found CoreML's MLProgram format needs a *static*-batch export
/// to hit its good numbers (123ms/img vs MPS's 141ms) and to avoid
/// crashing — the dynamic-batch graphs used here/in CI don't qualify yet.
/// M9's model export pipeline will ship per-purpose static exports and
/// this can default to CoreML on macOS at that point.
///
/// Optimization level pinned per [`crate::OPTIMIZATION_LEVEL`] — onnxruntime
/// segfaults loading `siglip2_text.onnx` at its own `ORT_ENABLE_ALL` default,
/// and triples the image tower's resident memory. Without `LRG_ML_EP` the
/// session is CPU-only: see [`crate::session_builder`] for why that has to be
/// said to onnxruntime explicitly.
pub(crate) fn build_session(path: &Path) -> ort::Result<Session> {
    build_session_with(path, Compute::AsExported)
}

/// [`build_session`], choosing how the graph computes.
pub(crate) fn build_session_with(path: &Path, compute: Compute) -> ort::Result<Session> {
    let mut builder = crate::session_builder()?;
    #[cfg(target_os = "macos")]
    if std::env::var("LRG_ML_EP").as_deref() == Ok("coreml") {
        use ort::ep::coreml::{ComputeUnits, ModelFormat};
        use ort::ep::CoreML;
        builder = builder.with_execution_providers([CoreML::default()
            .with_model_format(ModelFormat::MLProgram)
            .with_compute_units(ComputeUnits::All)
            .with_model_cache_dir(std::env::temp_dir().join("lrg-coreml-cache").display())
            .build()])?;
    }
    // The CPU EP's default arena only ever grows (never returns memory to
    // the OS) — confirmed via per-photo RSS logging showing this same
    // pattern on lrg-ml::faces's sessions. CoreML falls back to CPU for
    // unsupported ops, so this matters on macOS too, not just the
    // CPU-only platforms. See build_cpu_session for the full writeup.
    builder = builder
        .with_execution_providers([ort::ep::CPU::default().with_arena_allocator(false).build()])?;
    // KleidiAI is left enabled: it is worth ~4x on this tower and no longer
    // leaks on onnxruntime 1.28. See `crate::DISABLE_KLEIDIAI`.
    crate::mapped_weights::commit(crate::apply_kleidiai_policy(builder)?, path, compute)
}

/// A CPU-only session, for the graphs that gain nothing from CoreML or do not
/// qualify for it (a dynamic batch axis, see [`build_session`]).
///
/// Disables ONNX Runtime's CPU arena allocator. The arena's default
/// extend strategy only ever grows (each `Session::run` can mint a new,
/// larger chunk instead of reusing freed ones) and never returns memory
/// to the OS — a well-documented onnxruntime behavior, confirmed here by
/// per-photo RSS logging showing a ~30-40MB step on every single
/// `detect_faces` call that never comes back down. Falling back to plain
/// malloc/free per allocation is slower per call but keeps steady-state
/// memory bounded, which matters far more for a long indexing run.
///
/// The detector is convolution-heavy, so it used to be the single largest source
/// of memory growth during indexing via onnxruntime's leaking KleidiAI
/// kernels. That leak is gone as of onnxruntime 1.28 and these sessions run
/// with KleidiAI enabled again — see [`crate::DISABLE_KLEIDIAI`] for the
/// measurements and the `LRG_DISABLE_KLEIDIAI` escape hatch.
///
/// Optimization level pinned per [`crate::OPTIMIZATION_LEVEL`], as in
/// [`build_session`].
///
/// Reads the file the plain way: these models are small.
pub(crate) fn build_cpu_session(path: &Path) -> ort::Result<Session> {
    cpu_session_builder()?.commit_from_file(path)
}

/// [`build_cpu_session`] for a large model, with its weights mapped.
pub(crate) fn build_cpu_session_with(path: &Path, compute: Compute) -> ort::Result<Session> {
    crate::mapped_weights::commit(cpu_session_builder()?, path, compute)
}

fn cpu_session_builder() -> ort::Result<ort::session::builder::SessionBuilder> {
    let builder = crate::session_builder()?
        .with_execution_providers([ort::ep::CPU::default().with_arena_allocator(false).build()])?;
    crate::apply_kleidiai_policy(builder)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_unused_model_is_dropped() {
        let loaded = Mutex::new(Some(()));
        let long_ago = now_unix() - IDLE_UNLOAD_SECONDS;
        let last_used = AtomicI64::new(now_unix());
        assert!(!take_if_idle(&loaded, &last_used), "just used");

        last_used.store(long_ago, Ordering::Relaxed);
        let working = loaded.lock().unwrap();
        assert!(!take_if_idle(&loaded, &last_used), "working");
        drop(working);

        assert!(take_if_idle(&loaded, &last_used));
        assert!(loaded.lock().unwrap().is_none());
        assert!(!take_if_idle(&loaded, &last_used), "nothing left to drop");
    }
}
