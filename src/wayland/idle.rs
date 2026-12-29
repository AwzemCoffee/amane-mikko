use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::ext::idle_notify::v1::client::{
    ext_idle_notification_v1::{Event as IdleNotificationEvent, ExtIdleNotificationV1},
    ext_idle_notifier_v1::{Event as IdleNotifierEvent, ExtIdleNotifierV1},
};

use crate::{Idle, IdleEvent, IdleTimer};

use super::WaylandState;

impl Dispatch<ExtIdleNotifierV1, ()> for WaylandState {
    fn event(
        _: &mut Self,
        _: &ExtIdleNotifierV1,
        _: IdleNotifierEvent,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtIdleNotificationV1, u32> for WaylandState {
    fn event(
        _: &mut Self,
        _: &ExtIdleNotificationV1,
        event: IdleNotificationEvent,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            IdleNotificationEvent::Idled => Idle::emit(IdleEvent::Idle(*id)),
            IdleNotificationEvent::Resumed => Idle::emit(IdleEvent::Resumed(*id)),
            _ => {}
        }
    }
}

impl WaylandState {
    pub fn sync_idle_timers_if_dirty(&mut self) {
        if let Some(timers) = Idle::take_timers_if_dirty() {
            self.apply_idle_timers(&timers);
        }
    }

    pub fn sync_idle_timers(&mut self) {
        let timers = Idle::take_timers_if_dirty().unwrap_or_else(Idle::current_timers);
        self.apply_idle_timers(&timers);
    }

    pub fn clear_idle_notifications(&mut self) {
        for notification in self.idle_notifications.drain(..) {
            notification.destroy();
        }
    }

    fn apply_idle_timers(&mut self, timers: &[IdleTimer]) {
        self.clear_idle_notifications();

        let Some(notifier) = &self.idle_notifier else {
            return;
        };

        let Some(seat) = self.seat.seats().next() else {
            return;
        };

        for timer in timers {
            if timer.timeout_ms == 0 {
                continue;
            }
            let notification =
                notifier.get_idle_notification(timer.timeout_ms, &seat, &self.qh, timer.id);
            self.idle_notifications.push(notification);
        }

        let _ = self.connection.flush();
    }
}
