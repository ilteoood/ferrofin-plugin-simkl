use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::bindings::ferrofin::plugin::host;
use crate::bindings::ferrofin::plugin::types::LogLevel;
use crate::util::normalize_guid;

pub const REFRESH_BEFORE_SECONDS: i64 = 24 * 60 * 60;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PluginConfig {
    pub user_configs: Vec<UserConfig>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct UserConfig {
    pub id: String,
    pub scrobble_movies: bool,
    pub scrobble_shows: bool,
    pub allow_rewatch: bool,
    pub min_length: u32,
    pub auto_import: bool,
    pub auto_import_hours: u32,
}

impl Default for UserConfig {
    fn default() -> Self {
        Self {
            id: String::new(),
            scrobble_movies: true,
            scrobble_shows: true,
            allow_rewatch: false,
            min_length: 5,
            auto_import: true,
            auto_import_hours: 24,
        }
    }
}

impl PluginConfig {
    pub fn load() -> Self {
        serde_json::from_str(&host::get_config()).unwrap_or_default()
    }

    pub fn is_rewatch_blocked(user_id: &str) -> bool {
        host::get_state(&rewatch_blocked_key(user_id)).is_some()
    }

    pub fn block_rewatch(user_id: &str) {
        host::set_state(&rewatch_blocked_key(user_id), Some(b"1")).ok();
    }

    pub fn user(&self, user_id: &str) -> Option<&UserConfig> {
        let target = normalize_guid(user_id);
        self.user_configs
            .iter()
            .find(|entry| normalize_guid(&entry.id) == target)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Auth {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: Option<i64>,
    pub scope: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ImportState {
    pub last_import_at: Option<i64>,
    pub last_import_summary: Option<String>,
    pub full_import_at: Option<i64>,
    pub synced_at_simkl: String,
    pub last_auto_run_at: Option<i64>,
    pub cursor_shows: String,
    pub cursor_anime: String,
    pub cursor_movies: String,
    pub cursor_account: String,
}

pub fn log(level: LogLevel, message: &str) {
    host::log(level, message);
}

pub fn auth_key(user_id: &str) -> String {
    format!("simkl:auth:{}", normalize_guid(user_id))
}

pub fn import_key(user_id: &str) -> String {
    format!("simkl:import:{}", normalize_guid(user_id))
}

pub fn rewatch_blocked_key(user_id: &str) -> String {
    format!("simkl:rewatch-blocked:{}", normalize_guid(user_id))
}
pub fn item_ids_key(item_id: &str) -> String {
    format!("simkl:ids:{}", normalize_guid(item_id))
}

pub fn load_auth(user_id: &str) -> Option<Auth> {
    let bytes = host::get_state(&auth_key(user_id))?;
    let auth: Auth = serde_json::from_slice(&bytes).ok()?;
    if auth.access_token.is_empty() {
        None
    } else {
        Some(auth)
    }
}

pub fn save_auth(user_id: &str, auth: &Auth) -> Result<(), String> {
    let bytes = serde_json::to_vec(auth).map_err(|e| e.to_string())?;
    host::set_state(&auth_key(user_id), Some(&bytes))
}

pub fn clear_auth(user_id: &str) -> Result<(), String> {
    host::set_state(&auth_key(user_id), None)
}

pub fn load_import_state(user_id: &str) -> ImportState {
    host::get_state(&import_key(user_id))
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub fn save_import_state(user_id: &str, state: &ImportState) -> Result<(), String> {
    let bytes = serde_json::to_vec(state).map_err(|e| e.to_string())?;
    host::set_state(&import_key(user_id), Some(&bytes))
}

pub fn load_ids(item_id: &str) -> HashMap<String, String> {
    host::get_state(&item_ids_key(item_id))
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub fn save_ids(item_id: &str, ids: &HashMap<String, String>) -> Result<(), String> {
    if ids.is_empty() {
        return host::set_state(&item_ids_key(item_id), None);
    }
    let bytes = serde_json::to_vec(ids).map_err(|error| error.to_string())?;
    host::set_state(&item_ids_key(item_id), Some(&bytes))
}

pub fn is_oauth2_token(token: &str) -> bool {
    token.starts_with("simkl_at_")
}

pub fn account_anchor(auth: &Auth) -> String {
    let token = if is_oauth2_token(&auth.access_token) && !auth.refresh_token.is_empty() {
        &auth.refresh_token
    } else {
        &auth.access_token
    };
    crate::util::fnv1a_hex(token)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_defaults_and_merge() {
        let config: PluginConfig =
            serde_json::from_str(r#"{"userConfigs":[{"id":"abc"}]}"#).unwrap();
        assert_eq!(config.user_configs.len(), 1);
        let user = &config.user_configs[0];
        assert!(user.scrobble_movies);
        assert!(user.scrobble_shows);
        assert_eq!(user.min_length, 5);
        assert_eq!(user.auto_import_hours, 24);

        let config = PluginConfig {
            user_configs: vec![UserConfig {
                id: "CD932F1FECA1455C9DD9BBCAE53BE6A8".to_owned(),
                min_length: 10,
                ..UserConfig::default()
            }],
        };
        assert_eq!(
            config
                .user("cd932f1f-eca1-455c-9dd9-bbcae53be6a8")
                .map(|u| u.min_length),
            Some(10)
        );
    }
}
