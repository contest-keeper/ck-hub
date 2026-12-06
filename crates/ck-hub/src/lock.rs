//! Locking that survives a panic elsewhere.

use std::sync::{Mutex, MutexGuard, PoisonError};

/// `lock()` that goes on after another thread panicked while holding the lock. The data these
/// locks guard (counters, caches, maps) stays usable, and with one Hub replica a poisoned lock that
/// panicked every later request would only end with a restart.
pub(crate) trait Locked<T> {
    fn locked(&self) -> MutexGuard<'_, T>;
}

impl<T> Locked<T> for Mutex<T> {
    fn locked(&self) -> MutexGuard<'_, T> {
        self.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lock_poisoned_by_a_panic_can_still_be_taken() {
        let mutex = std::sync::Arc::new(Mutex::new(1));
        let other = std::sync::Arc::clone(&mutex);
        let _ = std::thread::spawn(move || {
            let _held = other.lock().expect("first lock");
            panic!("poison the lock");
        })
        .join();
        assert!(mutex.lock().is_err(), "the lock is poisoned");
        *mutex.locked() += 1;
        assert_eq!(*mutex.locked(), 2);
    }
}
