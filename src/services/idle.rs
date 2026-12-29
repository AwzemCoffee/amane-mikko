use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use crate::changes;
use crate::services::worker;

static SUPPORTED: AtomicBool = AtomicBool::new(false);
static TIMERS_DIRTY: AtomicBool = AtomicBool::new(false);
static TIMERS: Mutex<Vec<IdleTimer>> = Mutex::new(Vec::new());
type IdleHandler = Arc<dyn Fn(IdleEvent) + Send + Sync>;
static HANDLER: Mutex<Option<IdleHandler>> = Mutex::new(None);

/// A compositor-tracked user-inactivity timer (`ext-idle-notify-v1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct IdleTimer {
    /// Caller-chosen identifier echoed back in [`IdleEvent`].
    pub id: u32,
    /// Inactivity duration in milliseconds before the compositor emits `Idle`.
    pub timeout_ms: u32,
}

/// Notification emitted by `ext-idle-notify-v1` when an [`IdleTimer`] trips or user activity resumes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IdleEvent {
    Idle(u32),
    Resumed(u32),
}

/// Wayland `ext-idle-notify-v1` idle notification controller.
///
/// Timers are registered on the compositor seat using `get_idle_notification`,
/// which automatically respects Wayland idle inhibitors (e.g. fullscreen video).
pub struct Idle;

impl Idle {
    /// Returns `true` if the compositor advertised `ext_idle_notifier_v1`.
    pub fn supported() -> bool {
        SUPPORTED.load(Ordering::Relaxed)
    }

    /// Registers the handler invoked when any configured [`IdleTimer`] idles or resumes.
    /// Callbacks run on Amane's shared background worker thread so they never stall rendering.
    pub fn on_event(handler: impl Fn(IdleEvent) + Send + Sync + 'static) {
        let mut slot = HANDLER.lock().unwrap_or_else(PoisonError::into_inner);
        *slot = Some(Arc::new(handler));
    }

    /// Replaces the active set of idle timers (timers with `timeout_ms == 0` are ignored).
    /// Safe to call before `App::run()` or dynamically at runtime when configuration changes.
    pub fn set_timers(timers: Vec<IdleTimer>) {
        let filtered: Vec<IdleTimer> = timers.into_iter().filter(|t| t.timeout_ms > 0).collect();
        let mut slot = TIMERS.lock().unwrap_or_else(PoisonError::into_inner);
        if *slot == filtered {
            return;
        }
        *slot = filtered;
        drop(slot);
        TIMERS_DIRTY.store(true, Ordering::Release);
        changes::mark_all();
    }

    pub(crate) fn set_supported(supported: bool) {
        SUPPORTED.store(supported, Ordering::Relaxed);
    }

    pub(crate) fn take_timers_if_dirty() -> Option<Vec<IdleTimer>> {
        if !TIMERS_DIRTY.swap(false, Ordering::AcqRel) {
            return None;
        }
        Some(Self::current_timers())
    }

    pub(crate) fn current_timers() -> Vec<IdleTimer> {
        TIMERS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn emit(event: IdleEvent) {
        let handler = HANDLER
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(handler) = handler {
            worker::run(move || handler(event));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    #[test]
    fn set_timers_filters_zero_and_marks_dirty_only_on_change() {
        Idle::set_timers(vec![]);
        let _ = Idle::take_timers_if_dirty();

        Idle::set_timers(vec![
            IdleTimer {
                id: 1,
                timeout_ms: 0,
            },
            IdleTimer {
                id: 2,
                timeout_ms: 60_000,
            },
        ]);

        let taken = Idle::take_timers_if_dirty().expect("dirty after update");
        assert_eq!(
            taken,
            vec![IdleTimer {
                id: 2,
                timeout_ms: 60_000,
            }]
        );
        assert!(Idle::take_timers_if_dirty().is_none());

        // Setting the exact same timer list is a no-op.
        Idle::set_timers(vec![IdleTimer {
            id: 2,
            timeout_ms: 60_000,
        }]);
        assert!(Idle::take_timers_if_dirty().is_none());

        Idle::set_timers(vec![]);
        let _ = Idle::take_timers_if_dirty();
    }

    #[test]
    fn emit_delivers_events_to_registered_handler() {
        let (tx, rx) = mpsc::channel();
        Idle::on_event(move |ev| {
            let _ = tx.send(ev);
        });

        Idle::emit(IdleEvent::Idle(1));
        Idle::emit(IdleEvent::Resumed(1));

        assert_eq!(rx.recv().unwrap(), IdleEvent::Idle(1));
        assert_eq!(rx.recv().unwrap(), IdleEvent::Resumed(1));
    }
}
