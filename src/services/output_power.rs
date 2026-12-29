use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

use crate::changes;

static SUPPORTED: AtomicBool = AtomicBool::new(false);
static PENDING_MODE: Mutex<Option<bool>> = Mutex::new(None);

/// Wayland `wlr-output-power-management-v1` display power (DPMS) controller.
pub struct OutputPower;

impl OutputPower {
    /// Returns `true` if the compositor advertised `zwlr_output_power_manager_v1`.
    pub fn supported() -> bool {
        SUPPORTED.load(Ordering::Relaxed)
    }

    /// Requests all compositor outputs to power on (`true`) or power off / blank (`false`).
    /// No-ops gracefully when the compositor does not support `wlr-output-power-management-v1`.
    pub fn set_all(on: bool) {
        let mut slot = PENDING_MODE.lock().unwrap_or_else(PoisonError::into_inner);
        *slot = Some(on);
        drop(slot);
        changes::mark_all();
    }

    pub(crate) fn set_supported(supported: bool) {
        SUPPORTED.store(supported, Ordering::Relaxed);
    }

    pub(crate) fn take_request() -> Option<bool> {
        let mut slot = PENDING_MODE.lock().unwrap_or_else(PoisonError::into_inner);
        slot.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_all_coalesces_to_latest_requested_state() {
        let _ = OutputPower::take_request();

        OutputPower::set_all(false);
        OutputPower::set_all(true);
        assert_eq!(OutputPower::take_request(), Some(true));
        assert_eq!(OutputPower::take_request(), None);
    }
}
