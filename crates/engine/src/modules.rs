//! Registry of built-in modules. In phase 0 modules have no behaviour yet: only their
//! on/off state is kept, so the module manager can be built and tested.

use std::collections::BTreeMap;

use ipc::ModuleInfo;

pub struct BuiltinModule {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub enabled_by_default: bool,
}

pub const BUILTIN: &[BuiltinModule] = &[
    BuiltinModule {
        id: "notifications",
        name: "Notifications",
        description: "Shows notifications sent from Home Assistant.",
        enabled_by_default: true,
    },
    BuiltinModule {
        id: "ha-ui",
        name: "Home Assistant UI",
        description: "Shows the Home Assistant frontend in the main window.",
        enabled_by_default: true,
    },
];

pub fn is_known(id: &str) -> bool {
    BUILTIN.iter().any(|m| m.id == id)
}

pub fn infos(enabled: &BTreeMap<String, bool>) -> Vec<ModuleInfo> {
    BUILTIN
        .iter()
        .map(|m| ModuleInfo {
            id: m.id.to_string(),
            name: m.name.to_string(),
            description: m.description.to_string(),
            enabled: enabled.get(m.id).copied().unwrap_or(m.enabled_by_default),
            details: BTreeMap::new(),
        })
        .collect()
}
