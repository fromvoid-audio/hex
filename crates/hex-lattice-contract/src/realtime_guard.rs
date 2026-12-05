//! Zero-dependency thread-local guard identifying active real-time audio
//! callback scopes across workspace and excluded FFI boundaries (`#15196`).
//!
//! Real-time audio hosts (`hex-audio`) enter [`enter_realtime_callback`] around
//! every CPAL and headless callback render/process scope. Excluded native ABI
//! boundaries (`third_party/hex-device-abi`) query [`is_in_realtime_callback`]
//! during instance/module `Drop` so accidental real-time drops record a
//! violation in [`realtime_drop_violations`] and suppress blocking `destroy` /
//! `dlclose` calls on the audio thread.

use std::cell::Cell;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicU64, Ordering};

thread_local! {
    static REALTIME_CALLBACK_DEPTH: Cell<u32> = const { Cell::new(0) };
}

static REALTIME_DROP_VIOLATIONS: AtomicU64 = AtomicU64::new(0);

/// RAII scope marking the current thread as executing a real-time audio callback.
///
/// Nestable and `!Send`: dropping the guard always decrements the current
/// thread's callback depth, including during stack unwinding.
pub struct RealtimeCallbackGuard {
    _not_send: PhantomData<*mut ()>,
}

/// Enter a real-time audio callback scope on the current thread. Nestable.
#[inline]
pub fn enter_realtime_callback() -> RealtimeCallbackGuard {
    REALTIME_CALLBACK_DEPTH.with(|depth| depth.set(depth.get().saturating_add(1)));
    RealtimeCallbackGuard {
        _not_send: PhantomData,
    }
}

impl Drop for RealtimeCallbackGuard {
    #[inline]
    fn drop(&mut self) {
        REALTIME_CALLBACK_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

/// Returns `true` if the current thread is inside [`enter_realtime_callback`].
#[inline]
pub fn is_in_realtime_callback() -> bool {
    REALTIME_CALLBACK_DEPTH.with(|depth| depth.get() > 0)
}

/// Monotonic count of native instance/module drops observed inside an active
/// [`enter_realtime_callback`] scope instead of on control.
#[inline]
pub fn realtime_drop_violations() -> u64 {
    REALTIME_DROP_VIOLATIONS.load(Ordering::Relaxed)
}

/// Record one native instance/module drop observed on a real-time audio thread.
#[inline]
pub fn record_realtime_drop_violation() {
    REALTIME_DROP_VIOLATIONS.fetch_add(1, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_is_nestable_and_restores_on_drop_and_unwind() {
        assert!(!is_in_realtime_callback());
        {
            let _outer = enter_realtime_callback();
            assert!(is_in_realtime_callback());
            {
                let _inner = enter_realtime_callback();
                assert!(is_in_realtime_callback());
            }
            assert!(is_in_realtime_callback());
        }
        assert!(!is_in_realtime_callback());

        let result = std::panic::catch_unwind(|| {
            let _guard = enter_realtime_callback();
            assert!(is_in_realtime_callback());
            panic!("intentional unwind inside realtime guard");
        });
        assert!(result.is_err());
        assert!(
            !is_in_realtime_callback(),
            "guard depth must unwind cleanly on panic"
        );
    }

    #[test]
    fn guard_is_thread_local_and_records_violations() {
        let before = realtime_drop_violations();
        let _guard = enter_realtime_callback();
        assert!(is_in_realtime_callback());
        let other_thread_in_cb = std::thread::spawn(is_in_realtime_callback)
            .join()
            .expect("join thread");
        assert!(
            !other_thread_in_cb,
            "realtime callback depth must be strictly thread-local"
        );
        record_realtime_drop_violation();
        assert_eq!(realtime_drop_violations(), before + 1);
    }
}
