//! Type-indexed synchronous `EventBus` with Paper/Bukkit-style priorities and cancellation.

use std::any::{Any, TypeId};
use std::collections::HashMap;

/// Listener execution order matching Paper / Bukkit `EventPriority`.
///
/// Listeners run from `Lowest` to `Highest`, followed by `Monitor` (read-only observation).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(u8)]
pub enum EventPriority {
    Lowest = 0,
    Low = 1,
    #[default]
    Normal = 2,
    High = 3,
    Highest = 4,
    Monitor = 5,
}

/// Marker trait implemented by all dispatchable events.
pub trait Event: Any + Send + Sync {
    /// Returns whether this event has been cancelled (non-cancellable events always return `false`).
    fn is_cancelled(&self) -> bool {
        false
    }
}

/// Trait for events whose default server action can be prevented by listeners.
pub trait Cancellable: Event {
    fn cancelled(&self) -> bool;
    fn set_cancelled(&mut self, cancelled: bool);
}

type ErasedHandler = Box<dyn Fn(&mut dyn Any) + Send + Sync>;

struct RegisteredListener {
    priority: EventPriority,
    ignore_cancelled: bool,
    handler: ErasedHandler,
}

/// Zero-reflection, type-indexed synchronous event bus owned by `ServerLevel`.
#[derive(Default)]
pub struct EventBus {
    listeners: HashMap<TypeId, Vec<RegisteredListener>>,
}

impl EventBus {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a listener for event type `E` at `priority`.
    /// When `ignore_cancelled` is `true`, the listener is skipped if a prior listener cancelled the event.
    pub fn register<E, F>(&mut self, priority: EventPriority, ignore_cancelled: bool, handler: F)
    where
        E: Event + 'static,
        F: Fn(&mut E) + Send + Sync + 'static,
    {
        let entry = self.listeners.entry(TypeId::of::<E>()).or_default();
        entry.push(RegisteredListener {
            priority,
            ignore_cancelled,
            handler: Box::new(move |any_event| {
                if let Some(ev) = any_event.downcast_mut::<E>() {
                    handler(ev);
                }
            }),
        });
        // Preserve registration order within the same priority
        entry.sort_by_key(|l| l.priority);
    }

    /// Shorthand for registering a listener at `EventPriority::Normal` with `ignore_cancelled = false`.
    pub fn on<E, F>(&mut self, handler: F)
    where
        E: Event + 'static,
        F: Fn(&mut E) + Send + Sync + 'static,
    {
        self.register(EventPriority::Normal, false, handler);
    }

    /// Dispatches `event` synchronously to all listeners registered for `E` in priority order.
    pub fn dispatch<E: Event + 'static>(&self, event: &mut E) {
        let Some(list) = self.listeners.get(&TypeId::of::<E>()) else {
            return;
        };
        for listener in list {
            if listener.ignore_cancelled && event.is_cancelled() {
                continue;
            }
            (listener.handler)(event);
        }
    }

    /// Returns the number of registered listeners for event type `E`.
    pub fn listener_count<E: Event + 'static>(&self) -> usize {
        self.listeners.get(&TypeId::of::<E>()).map_or(0, Vec::len)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    struct TestEvent {
        value: i32,
        cancelled: bool,
    }

    impl Event for TestEvent {
        fn is_cancelled(&self) -> bool {
            self.cancelled
        }
    }

    impl Cancellable for TestEvent {
        fn cancelled(&self) -> bool {
            self.cancelled
        }
        fn set_cancelled(&mut self, cancelled: bool) {
            self.cancelled = cancelled;
        }
    }

    #[test]
    fn dispatches_in_priority_order_and_respects_ignore_cancelled() {
        let mut bus = EventBus::new();
        let log = Arc::new(Mutex::new(Vec::new()));

        let l1 = Arc::clone(&log);
        bus.register::<TestEvent, _>(EventPriority::High, true, move |e| {
            l1.lock().unwrap().push("high-ignored");
            e.value += 100;
        });

        let l2 = Arc::clone(&log);
        bus.register::<TestEvent, _>(EventPriority::Lowest, false, move |e| {
            l2.lock().unwrap().push("lowest");
            e.value += 1;
        });

        let l3 = Arc::clone(&log);
        bus.register::<TestEvent, _>(EventPriority::Normal, false, move |e| {
            l3.lock().unwrap().push("normal-cancel");
            e.set_cancelled(true);
        });

        let l4 = Arc::clone(&log);
        bus.register::<TestEvent, _>(EventPriority::Monitor, false, move |e| {
            l4.lock().unwrap().push("monitor");
            assert!(e.cancelled());
        });

        let mut ev = TestEvent {
            value: 0,
            cancelled: false,
        };
        bus.dispatch(&mut ev);

        assert!(ev.cancelled());
        assert_eq!(ev.value, 1);
        assert_eq!(
            *log.lock().unwrap(),
            vec!["lowest", "normal-cancel", "monitor"]
        );
    }
}
