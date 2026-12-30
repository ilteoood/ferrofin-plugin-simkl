use serde_json::{json, Value};

use crate::bindings::{PluginRequest, PluginResponse};
use crate::config;
use crate::history;
use crate::oauth;
use crate::simkl::{self, ApiError};
use crate::util::{normalize_guid, parse_query};

const JSON_HEADERS: &[(&str, &str)] = &[("content-type", "application/json")];

pub fn handle_request(request: &PluginRequest) -> PluginResponse {
    let path = request.path.trim_end_matches('/');
    let query = parse_query(&request.query);
    let method = request.method.to_ascii_uppercase();
    let response = match (method.as_str(), path) {
        ("POST", "/oauth/device/start") => with_user(request, &query, |user| {
            json_response(200, oauth::start(user))
        }),
        ("POST", "/oauth/device/poll") => with_user(request, &query, |user| {
            json_response(200, oauth::poll(user))
        }),
        ("POST", "/oauth/device/cancel") => with_user(request, &query, |user| {
            oauth::cancel(user);
            json_response(200, json!({"ok": true}))
        }),
        ("GET", "/account") => with_user(request, &query, account),
        ("POST", "/logout") => with_user(request, &query, logout),
        ("GET", "/import/status") => with_user(request, &query, |user| {
            json_response(200, history::status(user))
        }),
        ("POST", "/import/run") => with_user(request, &query, |user| {
            let full = query_flag(&query, "full", true);
            let reset = query_flag(&query, "reset", false);
            json_response(200, history::run_manual(user, full, reset))
        }),
        ("POST", "/import/check") => with_user(request, &query, |user| {
            json_response(200, history::run_manual(user, false, false))
        }),
        ("POST", "/import/reset") => with_user(request, &query, |user| {
            json_response(200, history::run_manual(user, true, true))
        }),
        ("POST", "/scrobble/start") => with_user(request, &query, |user| {
            let Some(item_id) = query
                .get("itemId")
                .map(|value| value.trim())
                .filter(|value| !value.is_empty())
            else {
                return json_response(400, json!({"error": "itemId is required"}));
            };
            let progress = query
                .get("progress")
                .and_then(|value| value.parse::<f32>().ok())
                .unwrap_or(0.0)
                .clamp(0.0, 100.0);
            match crate::scrobble::manual_start(user, item_id, progress) {
                Ok(_) => json_response(200, json!({"ok": true})),
                Err(error) => json_response(502, json!({"error": error})),
            }
        }),
        ("POST", "/sync/playback") => with_user(request, &query, |user| {
            let Some(item_id) = query
                .get("itemId")
                .map(|value| value.trim())
                .filter(|value| !value.is_empty())
            else {
                return json_response(400, json!({"error": "itemId is required"}));
            };
            match crate::scrobble::manual_start(user, item_id, 0.0) {
                Ok(_) => json_response(200, json!({"ok": true})),
                Err(error) => json_response(502, json!({"error": error})),
            }
        }),
        _ => json_response(404, json!({"error": "not found"})),
    };
    response
}

fn with_user<F>(
    request: &PluginRequest,
    query: &std::collections::HashMap<String, String>,
    handler: F,
) -> PluginResponse
where
    F: FnOnce(&str) -> PluginResponse,
{
    let Some(user_id) = query
        .get("userId")
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
    else {
        return json_response(400, json!({"error": "userId is required"}));
    };
    if !is_authorized(request, user_id) {
        return json_response(403, json!({"error": "forbidden"}));
    }
    handler(user_id)
}

fn is_authorized(request: &PluginRequest, user_id: &str) -> bool {
    if request.is_admin {
        return true;
    }
    match request.user_id.as_deref() {
        Some(requester) => normalize_guid(requester) == normalize_guid(user_id),
        None => false,
    }
}

fn query_flag(query: &std::collections::HashMap<String, String>, key: &str, default: bool) -> bool {
    match query.get(key).map(|value| value.to_ascii_lowercase()) {
        Some(value) => matches!(value.as_str(), "1" | "true" | "yes" | "on"),
        None => default,
    }
}

fn account(user_id: &str) -> PluginResponse {
    if config::load_auth(user_id).is_none() {
        return json_response(200, json!({"connected": false}));
    }
    match simkl::account(user_id) {
        Ok(account) => json_response(
            200,
            json!({
                "connected": true,
                "name": account.get("name").cloned().unwrap_or(Value::Null),
                "plan": account.get("plan").cloned().unwrap_or(Value::Null),
                "legacy": false,
            }),
        ),
        Err(ApiError::NotConnected) => json_response(200, json!({"connected": false})),
        Err(ApiError::InvalidToken) => json_response(
            200,
            json!({
                "connected": false,
                "expired": true,
                "error": "Login expired - log in again",
            }),
        ),
        Err(error) => json_response(502, json!({"connected": false, "error": error.message()})),
    }
}

fn logout(user_id: &str) -> PluginResponse {
    oauth::cancel(user_id);
    match config::clear_auth(user_id) {
        Ok(()) => json_response(200, json!({"ok": true})),
        Err(error) => json_response(500, json!({"error": error})),
    }
}

fn json_response(status: u16, value: Value) -> PluginResponse {
    let body = serde_json::to_vec(&value).unwrap_or_else(|_| b"{}".to_vec());
    PluginResponse {
        status,
        headers: JSON_HEADERS
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect(),
        body,
    }
}
