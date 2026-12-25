mod accelerator;
mod error;
mod model;

pub use error::{KeymapCoreError, KeymapCoreErrorCode, KeymapCoreResult};
use rusqlite::Connection;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};

use model::{ShortcutCommandDefinition, SHORTCUT_COMMANDS};

const SHORTCUTS_SETTING_KEY: &str = "shortcutBindingsV1";

fn map_db_read_error(error: crate::db::DbError) -> KeymapCoreError {
    KeymapCoreError::new(KeymapCoreErrorCode::DbReadFailed, error.to_string())
}

fn map_db_write_error(error: crate::db::DbError) -> KeymapCoreError {
    KeymapCoreError::new(KeymapCoreErrorCode::DbWriteFailed, error.to_string())
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShortcutBinding {
    pub command_id: String,
    pub label: String,
    pub context: String,
    pub default_accelerator: String,
    pub accelerator: String,
}

fn find_definition(command_id: &str) -> Option<&'static ShortcutCommandDefinition> {
    SHORTCUT_COMMANDS.iter().find(|def| def.id == command_id)
}

fn build_bindings(overrides: &HashMap<String, String>) -> KeymapCoreResult<Vec<ShortcutBinding>> {
    let mut used: HashMap<String, (String, String)> = HashMap::new();
    let mut out = Vec::with_capacity(SHORTCUT_COMMANDS.len());

    for def in SHORTCUT_COMMANDS {
        let default_accelerator = accelerator::canonicalize_accelerator(def.default_accelerator)
            .map_err(|error| {
                KeymapCoreError::from_external_message(format!(
                    "invalid default shortcut for {}: {error}",
                    def.id
                ))
            })?;
        let accelerator = if let Some(override_accel) = overrides.get(def.id) {
            accelerator::canonicalize_accelerator(override_accel).map_err(|error| {
                KeymapCoreError::from_external_message(format!(
                    "invalid shortcut for {}: {error}",
                    def.id
                ))
            })?
        } else {
            default_accelerator.clone()
        };

        let used_key = format!(
            "{}::{}",
            def.context.to_ascii_lowercase(),
            accelerator.to_ascii_lowercase()
        );
        if let Some((existing_id, existing_label)) = used.get(&used_key) {
            if existing_id != def.id {
                return Err(KeymapCoreError::from_external_message(format!(
                    "Shortcut '{accelerator}' is already used by '{existing_label}'"
                )));
            }
        }
        used.insert(used_key, (def.id.to_string(), def.label.to_string()));

        out.push(ShortcutBinding {
            command_id: def.id.to_string(),
            label: def.label.to_string(),
            context: def.context.to_string(),
            default_accelerator,
            accelerator,
        });
    }

    Ok(out)
}

fn load_overrides(conn: &Connection) -> KeymapCoreResult<HashMap<String, String>> {
    let raw =
        crate::db::get_setting_string(conn, SHORTCUTS_SETTING_KEY).map_err(map_db_read_error)?;
    let Some(raw) = raw else {
        return Ok(HashMap::new());
    };

    let parsed: HashMap<String, String> = serde_json::from_str(&raw).map_err(|error| {
        KeymapCoreError::from_external_message(format!(
            "failed to parse shortcut settings: {error}"
        ))
    })?;

    let mut out = HashMap::new();
    for (command_id, accelerator) in parsed {
        if find_definition(&command_id).is_none() {
            continue;
        }
        // An older version may have accepted what is not allowed any more.
        match accelerator::canonicalize_accelerator(&accelerator) {
            Ok(canonical) => {
                out.insert(command_id, canonical);
            }
            Err(error) => {
                tracing::warn!(%command_id, %error, "stored shortcut is replaced by its default")
            }
        }
    }
    while let Some(command_id) = conflicting_override(&out) {
        tracing::warn!(%command_id, "stored shortcut is in use elsewhere and replaced by its default");
        out.remove(&command_id);
    }
    Ok(out)
}

/// The first stored shortcut that shares its keys with another command. That happens
/// when a command falls back to a default that was given to another one.
fn conflicting_override(overrides: &HashMap<String, String>) -> Option<String> {
    let mut used: HashMap<(&str, &str), &str> = HashMap::new();
    for def in &SHORTCUT_COMMANDS {
        let stored = overrides.get(def.id);
        let accelerator = stored.map_or(def.default_accelerator, String::as_str);
        if let Some(other) = used.insert((def.context, accelerator), def.id) {
            // Defaults differ from each other, so at least one of the two was stored.
            let displaced = if stored.is_some() { def.id } else { other };
            return Some(displaced.to_string());
        }
    }
    None
}

fn save_overrides(conn: &Connection, overrides: &HashMap<String, String>) -> KeymapCoreResult<()> {
    let mut stable: BTreeMap<&str, &str> = BTreeMap::new();
    for (command_id, accelerator) in overrides {
        stable.insert(command_id.as_str(), accelerator.as_str());
    }
    let payload = serde_json::to_string(&stable).map_err(|error| {
        KeymapCoreError::from_external_message(format!(
            "failed to serialize shortcut settings: {error}"
        ))
    })?;
    crate::db::set_setting_string(conn, SHORTCUTS_SETTING_KEY, &payload).map_err(map_db_write_error)
}

fn load_overrides_or_default(conn: &Connection) -> HashMap<String, String> {
    load_overrides(conn).unwrap_or_default()
}

pub fn load_shortcuts(conn: &Connection) -> KeymapCoreResult<Vec<ShortcutBinding>> {
    let overrides = load_overrides_or_default(conn);
    let bindings = build_bindings(&overrides)?;
    Ok(bindings)
}

pub fn set_shortcut_binding(
    conn: &Connection,
    command_id: &str,
    accelerator: &str,
) -> KeymapCoreResult<Vec<ShortcutBinding>> {
    if find_definition(command_id).is_none() {
        return Err(KeymapCoreError::from_external_message(format!(
            "unknown shortcut command '{command_id}'"
        )));
    }

    let canonical = accelerator::canonicalize_accelerator(accelerator)?;
    let mut overrides = load_overrides_or_default(conn);
    overrides.insert(command_id.to_string(), canonical);

    let bindings = build_bindings(&overrides)?;
    save_overrides(conn, &overrides)?;
    Ok(bindings)
}

pub fn reset_shortcut_binding(
    conn: &Connection,
    command_id: &str,
) -> KeymapCoreResult<Vec<ShortcutBinding>> {
    if find_definition(command_id).is_none() {
        return Err(KeymapCoreError::from_external_message(format!(
            "unknown shortcut command '{command_id}'"
        )));
    }

    let mut overrides = load_overrides_or_default(conn);
    overrides.remove(command_id);
    let bindings = build_bindings(&overrides)?;
    save_overrides(conn, &overrides)?;
    Ok(bindings)
}

pub fn reset_all_shortcuts(conn: &Connection) -> KeymapCoreResult<Vec<ShortcutBinding>> {
    let overrides = HashMap::new();
    let bindings = build_bindings(&overrides)?;
    save_overrides(conn, &overrides)?;
    Ok(bindings)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored(bindings: &str) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL)")
            .unwrap();
        crate::db::set_setting_string(&conn, SHORTCUTS_SETTING_KEY, bindings).unwrap();
        conn
    }

    fn accelerator_of<'a>(bindings: &'a [ShortcutBinding], command_id: &str) -> &'a str {
        let binding = bindings.iter().find(|b| b.command_id == command_id);
        &binding.unwrap().accelerator
    }

    #[test]
    fn a_stored_binding_that_is_no_longer_allowed_falls_back_alone() {
        let conn = stored(r#"{"delete_to_wastebasket":"Tab","search":"Ctrl+K"}"#);
        let bindings = load_shortcuts(&conn).unwrap();
        assert_eq!(accelerator_of(&bindings, "delete_to_wastebasket"), "Delete");
        assert_eq!(accelerator_of(&bindings, "search"), "Ctrl+K");
    }

    #[test]
    fn a_default_that_returns_displaces_the_command_that_had_taken_it() {
        let conn = stored(
            r#"{"delete_to_wastebasket":"Enter","rename":"Delete","refresh":"Ctrl+R","search":"Ctrl+K"}"#,
        );
        let bindings = load_shortcuts(&conn).unwrap();
        for (command_id, accelerator) in [
            ("delete_to_wastebasket", "Delete"),
            ("rename", "Ctrl+R"),
            ("refresh", "F5"),
            ("search", "Ctrl+K"),
        ] {
            assert_eq!(accelerator_of(&bindings, command_id), accelerator);
        }
        // Changing another shortcut still works, and stores what is in use now.
        let bindings = set_shortcut_binding(&conn, "copy", "Ctrl+Insert").unwrap();
        assert_eq!(accelerator_of(&bindings, "copy"), "Ctrl+Insert");
        let kept = crate::db::get_setting_string(&conn, SHORTCUTS_SETTING_KEY).unwrap();
        assert_eq!(
            kept.as_deref(),
            Some(r#"{"copy":"Ctrl+Insert","search":"Ctrl+K"}"#)
        );
    }

    #[test]
    fn a_bare_navigation_key_is_refused_for_a_new_binding() {
        let conn = stored("{}");
        for key in ["Tab", "Enter", "Space", "ArrowDown", "Shift+Home"] {
            let error = set_shortcut_binding(&conn, "delete_to_wastebasket", key).unwrap_err();
            assert_eq!(error.code(), KeymapCoreErrorCode::InvalidAccelerator);
        }
        let bindings = load_shortcuts(&conn).unwrap();
        assert_eq!(accelerator_of(&bindings, "delete_to_wastebasket"), "Delete");
    }

    #[test]
    fn default_shortcuts_are_valid_and_differ() {
        assert_eq!(conflicting_override(&HashMap::new()), None);
        for def in SHORTCUT_COMMANDS {
            let canonical = accelerator::canonicalize_accelerator(def.default_accelerator);
            assert_eq!(canonical.unwrap(), def.default_accelerator);
        }
    }
}
