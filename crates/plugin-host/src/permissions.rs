//! Permissions a plugin asks for in its manifest, and the checks the host makes on every call.
//!
//! Grammar (one permission per string):
//! - `ha.read:<patterns>`: read these entities. Patterns are comma-separated: an entity id
//!   (`light.office`), a glob with `*` (`switch.*`), or `$<setting>` for the entity chosen in that
//!   plugin setting.
//! - `ha.call:<domain>.<service>[@<patterns>]`: call this service, only on these targets. Without
//!   `@`, the service may only be called without a target.
//! - `ha.events:state_changed`: receive state changes of entities it may read.
//! - `notify.show`: ask the notifications plugin to show a notification.
//! - `notify.receive`: receive notifications for this desktop (the notifications plugin).
//! - `notify.display`: show notifications as toasts or in the popup (the notifications plugin).
//! - `ui.pages`, `ui.tray`.
//!
//! Logging and plugin storage are always allowed.

use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq)]
pub enum Permission {
    Read(Vec<Pattern>),
    Call { service: String, targets: Vec<Pattern> },
    StateEvents,
    NotifyShow,
    NotifyReceive,
    NotifyDisplay,
    UiPages,
    UiTray,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Pattern {
    Exact(String),
    /// `prefix*suffix`, one `*` at most.
    Glob(String, String),
    /// The value of a plugin setting.
    Setting(String),
}

impl Pattern {
    fn parse(s: &str) -> Result<Pattern, String> {
        let s = s.trim();
        if let Some(key) = s.strip_prefix('$') {
            if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                return Err(format!("invalid setting reference {s:?}"));
            }
            return Ok(Pattern::Setting(key.to_string()));
        }
        let valid = !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "._*".contains(c));
        if !valid || s.matches('*').count() > 1 {
            return Err(format!("invalid entity pattern {s:?}"));
        }
        Ok(match s.split_once('*') {
            Some((a, b)) => Pattern::Glob(a.to_string(), b.to_string()),
            None => Pattern::Exact(s.to_string()),
        })
    }

    fn matches(&self, entity: &str, settings: &BTreeMap<String, String>) -> bool {
        match self {
            Pattern::Exact(e) => e == entity,
            Pattern::Glob(a, b) => entity.len() >= a.len() + b.len() && entity.starts_with(a) && entity.ends_with(b),
            Pattern::Setting(k) => settings.get(k).is_some_and(|v| !v.is_empty() && v == entity),
        }
    }

    fn describe(&self) -> String {
        match self {
            Pattern::Exact(e) => e.clone(),
            Pattern::Glob(a, b) if a.ends_with('.') && b.is_empty() => format!("all {} entities", a.trim_end_matches('.')),
            Pattern::Glob(a, b) => format!("{a}*{b}"),
            Pattern::Setting(k) => format!("the entity you choose in the \"{k}\" setting"),
        }
    }
}

fn parse_patterns(s: &str) -> Result<Vec<Pattern>, String> {
    s.split(',').map(Pattern::parse).collect()
}

impl Permission {
    pub fn parse(raw: &str) -> Result<Permission, String> {
        let raw = raw.trim();
        let (kind, arg) = raw.split_once(':').unwrap_or((raw, ""));
        match kind {
            "ha.read" => Ok(Permission::Read(parse_patterns(arg)?)),
            "ha.call" => {
                let (service, targets) = match arg.split_once('@') {
                    Some((s, t)) => (s, parse_patterns(t)?),
                    None => (arg, Vec::new()),
                };
                let ok = service.split_once('.').is_some_and(|(d, s)| {
                    let id = |x: &str| !x.is_empty() && x.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
                    id(d) && id(s)
                });
                if !ok {
                    return Err(format!("invalid service {service:?}"));
                }
                Ok(Permission::Call { service: service.to_string(), targets })
            }
            "ha.events" if arg == "state_changed" => Ok(Permission::StateEvents),
            "notify.show" if arg.is_empty() => Ok(Permission::NotifyShow),
            "notify.receive" if arg.is_empty() => Ok(Permission::NotifyReceive),
            "notify.display" if arg.is_empty() => Ok(Permission::NotifyDisplay),
            "ui.pages" if arg.is_empty() => Ok(Permission::UiPages),
            "ui.tray" if arg.is_empty() => Ok(Permission::UiTray),
            _ => Err(format!("unknown permission {raw:?}")),
        }
    }

    /// Plain words for the approval prompt and the plugin manager.
    pub fn describe(&self) -> String {
        let list = |p: &[Pattern]| p.iter().map(Pattern::describe).collect::<Vec<_>>().join(", ");
        match self {
            Permission::Read(p) => format!("Read the state of {}", list(p)),
            Permission::Call { service, targets } if targets.is_empty() => format!("Run the {service} action"),
            Permission::Call { service, targets } => format!("Run the {service} action on {}", list(targets)),
            Permission::StateEvents => "Be told when entities it can read change".into(),
            Permission::NotifyShow => "Show notifications".into(),
            Permission::NotifyReceive => "Receive the notifications Home Assistant sends to this desktop".into(),
            Permission::NotifyDisplay => "Show notification popups and Windows notifications".into(),
            Permission::UiPages => "Add pages to the HA Desktop window".into(),
            Permission::UiTray => "Add items to the tray menu".into(),
        }
    }
}

/// The permissions a plugin was granted, and its settings (for `$setting` patterns).
#[derive(Debug, Clone, Default)]
pub struct Grants {
    perms: Vec<Permission>,
}

impl Grants {
    /// Parses granted permission strings. Unknown ones are an error: the manifest is invalid.
    pub fn new(raw: &[String]) -> Result<Grants, String> {
        Ok(Grants { perms: raw.iter().map(|r| Permission::parse(r)).collect::<Result<_, _>>()? })
    }

    pub fn may_read(&self, entity: &str, settings: &BTreeMap<String, String>) -> bool {
        self.perms.iter().any(|p| matches!(p, Permission::Read(pats) if pats.iter().any(|x| x.matches(entity, settings))))
    }

    pub fn may_call(&self, service: &str, target: Option<&str>, settings: &BTreeMap<String, String>) -> bool {
        self.perms.iter().any(|p| match p {
            Permission::Call { service: s, targets } if s == service => match target {
                None => true,
                Some(t) => targets.iter().any(|x| x.matches(t, settings)),
            },
            _ => false,
        })
    }

    pub fn has(&self, wanted: &Permission) -> bool {
        self.perms.iter().any(|p| p == wanted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(entity: &str) -> BTreeMap<String, String> {
        BTreeMap::from([("entity".to_string(), entity.to_string())])
    }

    #[test]
    fn read_patterns() {
        let g = Grants::new(&["ha.read:light.office, switch.*,$entity".into()]).unwrap();
        let s = settings("input_boolean.test_doorbell");
        assert!(g.may_read("light.office", &s));
        assert!(g.may_read("switch.kettle", &s));
        assert!(g.may_read("input_boolean.test_doorbell", &s));
        assert!(!g.may_read("light.kitchen", &s));
        assert!(!g.may_read("lock.front_door", &s));
        // An empty setting allows nothing.
        assert!(!g.may_read("", &settings("")));
    }

    #[test]
    fn call_targets() {
        let g = Grants::new(&["ha.call:homeassistant.toggle@$entity".into(), "ha.call:scene.turn_on".into()]).unwrap();
        let s = settings("light.office");
        assert!(g.may_call("homeassistant.toggle", Some("light.office"), &s));
        assert!(!g.may_call("homeassistant.toggle", Some("lock.front_door"), &s));
        assert!(!g.may_call("lock.unlock", Some("light.office"), &s));
        assert!(g.may_call("scene.turn_on", None, &s));
        assert!(!g.may_call("scene.turn_on", Some("scene.movie"), &s));
    }

    #[test]
    fn parse_errors_and_words() {
        assert!(Permission::parse("ha.read:").is_err());
        assert!(Permission::parse("ha.call:toggle").is_err());
        assert!(Permission::parse("fs.read:/etc").is_err());
        assert!(Permission::parse("ha.read:light.*.*").is_err());
        assert_eq!(
            Permission::parse("ha.read:$entity").unwrap().describe(),
            "Read the state of the entity you choose in the \"entity\" setting"
        );
        assert_eq!(Permission::parse("ha.read:switch.*").unwrap().describe(), "Read the state of all switch entities");
    }
}
