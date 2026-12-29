use wayland_client::{Connection, Dispatch, QueueHandle, protocol::wl_output::WlOutput};
use wayland_protocols_wlr::output_power_management::v1::client::{
    zwlr_output_power_manager_v1::{Event as PowerManagerEvent, ZwlrOutputPowerManagerV1},
    zwlr_output_power_v1::{Event as PowerEvent, Mode, ZwlrOutputPowerV1},
};

use crate::OutputPower;

use super::WaylandState;

pub struct OutputPowerBinding {
    output: WlOutput,
    power: ZwlrOutputPowerV1,
}

impl Dispatch<ZwlrOutputPowerManagerV1, ()> for WaylandState {
    fn event(
        _: &mut Self,
        _: &ZwlrOutputPowerManagerV1,
        _: PowerManagerEvent,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrOutputPowerV1, ()> for WaylandState {
    fn event(
        state: &mut Self,
        proxy: &ZwlrOutputPowerV1,
        event: PowerEvent,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, PowerEvent::Failed) {
            state.output_powers.retain(|binding| {
                if &binding.power == proxy {
                    binding.power.destroy();
                    false
                } else {
                    true
                }
            });
        }
    }
}

impl WaylandState {
    pub fn bind_output_power(&mut self, output: &WlOutput) {
        let Some(manager) = &self.output_power_manager else {
            return;
        };

        if self
            .output_powers
            .iter()
            .any(|binding| &binding.output == output)
        {
            return;
        }

        let power = manager.get_output_power(output, &self.qh, ());
        self.output_powers.push(OutputPowerBinding {
            output: output.clone(),
            power,
        });
    }

    pub fn unbind_output_power(&mut self, output: &WlOutput) {
        self.output_powers.retain(|binding| {
            if &binding.output == output {
                binding.power.destroy();
                false
            } else {
                true
            }
        });
    }

    pub fn apply_output_power_if_asked(&mut self) {
        let Some(on) = OutputPower::take_request() else {
            return;
        };

        if self.output_powers.is_empty() {
            return;
        }

        let mode = if on { Mode::On } else { Mode::Off };
        for binding in &self.output_powers {
            binding.power.set_mode(mode);
        }

        let _ = self.connection.flush();
    }
}
