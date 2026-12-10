//! Test plugin for the plugin host. Shows a page with:
//! - the state of the entity chosen in settings (allowed),
//! - the result of reading another entity it has no permission for (refused),
//! - a toggle for the entity (allowed service call),
//! - buttons for a forbidden service call, a notification, a crash and a hang.

use std::cell::RefCell;

wit_bindgen::generate!({
    path: "../../wit",
    world: "plugin",
});

use exports::ha_desktop::plugin::guest::Guest;
use ha_desktop::plugin::host;
use ha_desktop::plugin::types::{
    Button, Error, Event, LogLevel, Page, PluginInfo, SettingField, SettingKind, Toggle, UiAction, Widget,
};

#[derive(Default)]
struct Plugin {
    entity: String,
    forbidden: String,
    last: Vec<String>,
}

thread_local! {
    static STATE: RefCell<Plugin> = RefCell::new(Plugin::default());
}

fn describe_error(e: &Error) -> String {
    match e {
        Error::PermissionDenied(m) => format!("refused: {m}"),
        Error::NotFound => "not found".into(),
        Error::NotConnected => "Home Assistant is not connected".into(),
        Error::Failed(m) => format!("failed: {m}"),
    }
}

impl Plugin {
    fn note(&mut self, text: String) {
        host::log(LogLevel::Info, &text);
        self.last.insert(0, text);
        self.last.truncate(5);
    }

    fn render(&self) {
        let mut widgets = vec![Widget::Heading("Rust test plugin".into())];
        let (state, is_on) = if self.entity.is_empty() {
            ("choose an entity in the plugin's settings".to_string(), false)
        } else {
            match host::get_state(&self.entity) {
                Ok(s) => (s.state.clone(), s.state == "on"),
                Err(e) => (describe_error(&e), false),
            }
        };
        widgets.push(Widget::Value((format!("Allowed: {}", self.entity), state)));
        let forbidden = match host::get_state(&self.forbidden) {
            Ok(s) => format!("read {} (this should not happen)", s.state),
            Err(e) => describe_error(&e),
        };
        widgets.push(Widget::Value((format!("Not allowed: {}", self.forbidden), forbidden)));
        widgets.push(Widget::Toggle(Toggle {
            id: "toggle".into(),
            label: format!("Toggle {}", self.entity),
            on: is_on,
            enabled: !self.entity.is_empty(),
        }));
        for (id, label) in [
            ("forbidden-call", "Try to unlock the forbidden entity"),
            ("notify", "Show a notification"),
            ("crash", "Crash this plugin"),
            ("hang", "Hang this plugin"),
        ] {
            widgets.push(Widget::Button(Button { id: id.into(), label: label.into(), enabled: true }));
        }
        if !self.last.is_empty() {
            widgets.push(Widget::Note("Recent:".into()));
            widgets.push(Widget::List(self.last.clone()));
        }
        let page = Page { id: "main".into(), title: "Rust test plugin".into(), widgets };
        if let Err(e) = host::set_page(&page) {
            host::log(LogLevel::Error, &format!("set-page: {}", describe_error(&e)));
        }
    }
}

struct Component;

impl Guest for Component {
    fn describe() -> PluginInfo {
        PluginInfo {
            settings: vec![
                SettingField {
                    key: "entity".into(),
                    label: "Entity to show and toggle".into(),
                    kind: SettingKind::Entity(vec!["light".into(), "switch".into(), "input_boolean".into()]),
                    default_value: String::new(),
                },
                SettingField {
                    key: "forbidden".into(),
                    label: "Entity the plugin is not allowed to touch".into(),
                    kind: SettingKind::Text,
                    default_value: "lock.front_door".into(),
                },
            ],
        }
    }

    fn init(settings: Vec<(String, String)>) -> Result<(), String> {
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            for (k, v) in settings {
                match k.as_str() {
                    "entity" => s.entity = v,
                    "forbidden" => s.forbidden = v,
                    _ => {}
                }
            }
            if s.forbidden.is_empty() {
                s.forbidden = "lock.front_door".into();
            }
            s.render();
        });
        Ok(())
    }

    fn on_event(event: Event) {
        STATE.with(|s| {
            let s = s.borrow();
            match &event {
                // Entity states are only available once HA is connected.
                Event::Connection(true) => s.render(),
                Event::StateChanged(st) if st.entity_id == s.entity => s.render(),
                _ => {}
            }
        });
    }

    fn on_ui_action(action: UiAction) {
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            match action {
                UiAction::Toggled((_, id, _)) if id == "toggle" => {
                    let r = host::call_service("homeassistant", "toggle", Some(&s.entity), "{}");
                    let text = match r {
                        Ok(()) => format!("toggled {}", s.entity),
                        Err(e) => describe_error(&e),
                    };
                    s.note(text);
                }
                UiAction::Pressed((_, id)) => match id.as_str() {
                    "forbidden-call" => {
                        let r = host::call_service("lock", "unlock", Some(&s.forbidden), "{}");
                        let text = match r {
                            Ok(()) => "unlocked (this should not happen)".to_string(),
                            Err(e) => describe_error(&e),
                        };
                        s.note(text);
                    }
                    "notify" => {
                        let r = host::show_notification("Rust test plugin", "Hello from a sandboxed plugin.");
                        let text = match r {
                            Ok(()) => "notification shown".to_string(),
                            Err(e) => describe_error(&e),
                        };
                        s.note(text);
                    }
                    "crash" => panic!("crash requested from the page"),
                    "hang" => {
                        #[allow(clippy::empty_loop)]
                        loop {}
                    }
                    _ => {}
                },
                _ => {}
            }
            s.render();
        });
    }

    fn shutdown() {}
}

export!(Component);
