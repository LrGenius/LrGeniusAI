//! Heavy computation inside a request handler.

use tokio::runtime::{Handle, RuntimeFlavor};

/// Runs `f`, which keeps a core busy for a while, without holding up the other
/// requests waiting on this thread: the runtime hands them to another one.
///
/// Unlike `spawn_blocking` it can borrow, so a model call on a decoded photo
/// needs no copy. A single-threaded runtime (the tests) just runs it.
pub fn heavy<R>(f: impl FnOnce() -> R) -> R {
    match Handle::try_current().map(|h| h.runtime_flavor()) {
        Ok(RuntimeFlavor::MultiThread) => tokio::task::block_in_place(f),
        _ => f(),
    }
}
