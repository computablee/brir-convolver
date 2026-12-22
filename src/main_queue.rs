//! Small wrappers around Grand Central Dispatch.

use dispatch2::{DispatchQoS, DispatchQueue, DispatchTime, GlobalQueueIdentifier};
use std::time::Duration;

/// Run on the main thread, after whatever it is doing now.
pub fn on_main(f: impl FnOnce() + Send + 'static) {
    DispatchQueue::main().exec_async(f);
}

/// Run on the main thread after `seconds`. A time that can't be waited for (negative, or not a number) is now.
pub fn on_main_after(seconds: f64, f: impl FnOnce() + Send + 'static) {
    let wait = Duration::try_from_secs_f64(seconds).unwrap_or_default();
    let when = DispatchTime::try_from(wait).unwrap_or(DispatchTime::NOW);
    let _ = DispatchQueue::main().after(when, f);
}

/// Run on a background thread at user-initiated priority.
pub fn in_background(f: impl FnOnce() + Send + 'static) {
    let id = GlobalQueueIdentifier::QualityOfService(DispatchQoS::UserInitiated);
    DispatchQueue::global_queue(id).exec_async(f);
}
