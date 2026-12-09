//! Minimal example plugin built against the stable ABI.
//!
//! Build it with `cargo build -p tamuco-plugin-example` and drop the resulting
//! library into the host's plugin directory. It contributes one settings
//! section and echoes server packets back as a notification.

use tamuco_plugin_sdk::{
    ABI_VERSION, Command, Manifest, PluginImpl, ServerEvent, SettingsRow, SettingsSection,
    export_plugin,
};

/// Example plugin state. The host constructs one instance before startup.
#[derive(Default)]
struct ExamplePlugin {
    events: u64,
}

impl PluginImpl for ExamplePlugin {
    fn manifest(&self) -> Manifest {
        Manifest {
            id: 0xE001,
            name: "example-echo".to_string(),
            api: ABI_VERSION,
            required: false,
            capabilities: vec!["ui.settings".to_string(), "messages.read".to_string()],
        }
    }

    fn on_startup(&mut self) -> Vec<Command> {
        vec![Command::Notify {
            text: "example-echo loaded".to_string(),
        }]
    }

    fn on_server_event(&mut self, event: &ServerEvent) -> Vec<Command> {
        self.events += 1;
        vec![Command::Notify {
            text: format!(
                "example-echo: {} events, {} bytes from plugin {}",
                self.events,
                event.payload.len(),
                event.plugin_id
            ),
        }]
    }

    fn settings_sections(&self) -> Vec<SettingsSection> {
        vec![SettingsSection {
            title: "example-echo".to_string(),
            rows: vec![
                SettingsRow::Text("Echoes server plugin packets.".to_string()),
                SettingsRow::Button {
                    label: "Ping".to_string(),
                    command: Command::Notify {
                        text: "example-echo: ping".to_string(),
                    },
                },
            ],
        }]
    }
}

export_plugin!(ExamplePlugin);
