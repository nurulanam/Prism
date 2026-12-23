//! Type-keyed application state shared by the app and its commands.

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

type StateMap = HashMap<TypeId, Arc<dyn Any + Send + Sync>>;

/// Type-keyed state store shared by the app and its commands.
///
/// Cloning is cheap (a shared handle), so a handler closure can hold the same
/// store the app does and read it with [`Manager::state`] from any thread.
#[derive(Clone, Default)]
pub struct Manager {
    state: Arc<Mutex<StateMap>>,
}

impl Manager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Store a value, replacing any previous value of the same type.
    ///
    /// A replacement is logged, as the crate logs its other problems: managing
    /// one type twice usually means the earlier value was meant to be kept
    /// and is now unreachable.
    pub fn add_state<T: Send + Sync + 'static>(&self, value: T) {
        if self
            .lock()
            .insert(TypeId::of::<T>(), Arc::new(value))
            .is_some()
        {
            eprintln!(
                "rattlekit: state of type `{}` managed again, replacing the earlier value",
                std::any::type_name::<T>()
            );
        }
    }

    /// The state of type `T`, or `None` when nothing of that type was added.
    ///
    /// The map lock is released before this returns, so holding the result
    /// while calling back into the manager cannot deadlock.
    pub fn try_state<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.lock()
            .get(&TypeId::of::<T>())?
            .clone()
            .downcast::<T>()
            .ok()
    }

    /// State by type. Panics when nothing of that type was added.
    ///
    /// The panicking shortcut for [`try_state`](Self::try_state): prefer that
    /// one when the type may legitimately be absent.
    pub fn state<T: Send + Sync + 'static>(&self) -> Arc<T> {
        self.try_state()
            .unwrap_or_else(|| panic!("state of type `{}` not managed", std::any::type_name::<T>()))
    }

    /// Run `f` with the state of type `T`. `None` when nothing of that type
    /// was added. No lock is held while `f` runs.
    pub fn try_state_with<T: Send + Sync + 'static, R>(
        &self,
        f: impl FnOnce(&T) -> R,
    ) -> Option<R> {
        self.try_state::<T>().map(|value| f(&value))
    }

    // A poisoned lock only means some other thread panicked mid-insert; the
    // map itself is still consistent, so recover instead of failing the worker.
    fn lock(&self) -> std::sync::MutexGuard<'_, StateMap> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Counter(u32);

    #[test]
    fn state_roundtrip_and_missing() {
        let m = Manager::new();
        m.add_state(Counter(7));
        m.add_state("name");
        assert_eq!(m.state::<Counter>().0, 7);
        assert_eq!(*m.state::<&str>(), "name");
        // Re-inserting replaces the previous value of the same type.
        m.add_state(Counter(9));
        assert_eq!(m.state::<Counter>().0, 9);
        assert_eq!(m.try_state_with::<Counter, _>(|c| c.0), Some(9));
        assert_eq!(m.try_state_with::<u64, _>(|v| *v), None);

        let missing = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = m.state::<u64>();
        }));
        let msg = *missing.unwrap_err().downcast::<String>().unwrap();
        assert!(msg.contains("u64"), "{msg}");
    }

    #[test]
    fn nested_state_reads_do_not_deadlock() {
        let m = Manager::new();
        m.add_state(Counter(3));
        let first = m.state::<Counter>();
        let second = m.state::<Counter>();
        assert_eq!(first.0 + second.0, 6);
        drop((first, second));
        let nested =
            m.try_state_with::<Counter, _>(|c| m.try_state::<Counter>().map(|o| c.0 + o.0));
        assert_eq!(nested, Some(Some(6)));
    }

    #[test]
    fn state_is_shared_across_threads() {
        let m = std::sync::Arc::new(Manager::new());
        m.add_state(Counter(1));
        let other = std::sync::Arc::clone(&m);
        let seen = std::thread::spawn(move || other.try_state_with::<Counter, _>(|c| c.0)).join();
        assert_eq!(seen.unwrap(), Some(1));
    }
}
