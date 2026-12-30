use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use serde_json::{json, Value};

use crate::config::{self, log};
use crate::simkl::{self, parse_error_field};
use crate::util::{normalize_guid, now_epoch};

const MAX_TRANSIENT_FAILURES: u32 = 12;
const DEFAULT_EXPIRES_IN: i64 = 900;
const DEFAULT_INTERVAL: u64 = 5;

#[derive(Clone, Debug)]
struct PendingLogin {
    device_code: String,
    user_code: String,
    verification_uri: String,
    verification_uri_complete: Option<String>,
    expires_at: i64,
    interval: u64,
    failures: u32,
}

static PENDING: OnceLock<Mutex<HashMap<String, PendingLogin>>> = OnceLock::new();

fn pending_store() -> &'static Mutex<HashMap<String, PendingLogin>> {
    PENDING.get_or_init(|| Mutex::new(HashMap::new()))
}

fn key(user_id: &str) -> String {
    normalize_guid(user_id)
}

fn pending_json(pending: &PendingLogin) -> Value {
    let remaining = (pending.expires_at - now_epoch()).max(0);
    json!({
        "status": "pending",
        "userCode": pending.user_code,
        "verificationUri": pending.verification_uri,
        "verificationUriComplete": pending.verification_uri_complete,
        "expiresIn": remaining,
        "intervalSeconds": pending.interval,
    })
}

fn message_json(status: &str, message: &str) -> Value {
    json!({"status": status, "message": message})
}

fn remove_pending(user_id: &str) -> Option<PendingLogin> {
    pending_store()
        .lock()
        .ok()
        .and_then(|mut store| store.remove(&key(user_id)))
}

pub fn start(user_id: &str) -> Value {
    let user_key = key(user_id);
    if let Ok(mut store) = pending_store().lock() {
        store.retain(|_, pending| pending.expires_at > now_epoch());
        if let Some(existing) = store.get(&user_key) {
            return pending_json(existing);
        }
    }
    let response = match simkl::device_start() {
        Ok(response) => response,
        Err(error) => {
            return message_json(
                "error",
                &format!("Simkl did not answer (unreachable): {error}"),
            )
        }
    };
    if response.status == 429 {
        return message_json("error", "Simkl is rate limiting requests, try again later");
    }
    if response.status != 200 {
        let detail = serde_json::from_str::<Value>(&response.body)
            .ok()
            .and_then(|value| parse_error_field(&value));
        let message = match detail {
            Some(detail) => format!("Simkl refused the login: {detail}"),
            None => format!("Simkl answered HTTP {}", response.status),
        };
        return message_json("error", &message);
    }
    let value: Value = match serde_json::from_str(&response.body) {
        Ok(value) => value,
        Err(_) => return message_json("error", "Simkl returned an unreadable response."),
    };
    let Some(device_code) = value.get("device_code").and_then(Value::as_str) else {
        return message_json("error", "Simkl did not return a login code.");
    };
    let user_code = value
        .get("user_code")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let verification_uri = value
        .get("verification_uri")
        .and_then(Value::as_str)
        .unwrap_or("https://simkl.com/pin")
        .to_owned();
    let verification_uri_complete = value
        .get("verification_uri_complete")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let expires_in = value
        .get("expires_in")
        .and_then(Value::as_i64)
        .unwrap_or(DEFAULT_EXPIRES_IN);
    let interval = value
        .get("interval")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_INTERVAL)
        .max(DEFAULT_INTERVAL);
    let pending = PendingLogin {
        device_code: device_code.to_owned(),
        user_code,
        verification_uri,
        verification_uri_complete,
        expires_at: now_epoch() + expires_in,
        interval,
        failures: 0,
    };
    let snapshot = pending_json(&pending);
    if let Ok(mut store) = pending_store().lock() {
        store.insert(user_key, pending);
    }
    snapshot
}

pub fn poll(user_id: &str) -> Value {
    let user_key = key(user_id);
    let Some(pending) = pending_store()
        .lock()
        .ok()
        .and_then(|store| store.get(&user_key).cloned())
    else {
        return message_json("expired", "No login is in progress. Start a new one.");
    };
    if pending.expires_at <= now_epoch() {
        remove_pending(user_id);
        return message_json("expired", "The code expired. Start over.");
    }
    let response = match simkl::device_token(&pending.device_code) {
        Ok(response) => response,
        Err(_) => return transient_failure(user_id, &pending, None),
    };
    if response.status == 200 {
        if let Some(auth) = simkl::device_auth_from_body(&response.body) {
            if let Err(error) = config::save_auth(user_id, &auth) {
                log(
                    crate::bindings::ferrofin::plugin::types::LogLevel::Error,
                    &format!("Simkl could not store the login: {error}"),
                );
                remove_pending(user_id);
                return message_json("error", "The login could not be saved. Try again.");
            }
            remove_pending(user_id);
            return json!({"status": "connected"});
        }
        return transient_failure(user_id, &pending, None);
    }
    let error_code = serde_json::from_str::<Value>(&response.body)
        .ok()
        .and_then(|value| {
            value
                .get("error")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .map(|code| code.trim().to_ascii_lowercase());
    match error_code.as_deref() {
        Some("authorization_pending") => {
            update_pending(user_id, |entry| entry.failures = 0);
            pending_store()
                .lock()
                .ok()
                .and_then(|store| store.get(&user_key).cloned())
                .map_or_else(
                    || message_json("expired", "The code expired. Start over."),
                    |entry| pending_json(&entry),
                )
        }
        Some("slow_down") => {
            update_pending(user_id, |entry| {
                entry.failures = 0;
                entry.interval += 5;
            });
            pending_store()
                .lock()
                .ok()
                .and_then(|store| store.get(&user_key).cloned())
                .map_or_else(
                    || message_json("expired", "The code expired. Start over."),
                    |entry| pending_json(&entry),
                )
        }
        Some("expired_token") => {
            remove_pending(user_id);
            message_json("expired", "The code expired. Start over.")
        }
        Some(code) => {
            remove_pending(user_id);
            if code == "access_denied" {
                message_json("error", "The Simkl login was denied.")
            } else {
                message_json("error", &format!("Simkl refused the login: {code}"))
            }
        }
        None => transient_failure(
            user_id,
            &pending,
            if response.status >= 500 {
                None
            } else {
                Some(format!("Simkl answered HTTP {}", response.status))
            },
        ),
    }
}

fn update_pending(user_id: &str, update: impl FnOnce(&mut PendingLogin)) {
    if let Ok(mut store) = pending_store().lock() {
        if let Some(entry) = store.get_mut(&key(user_id)) {
            update(entry);
        }
    }
}

fn transient_failure(user_id: &str, pending: &PendingLogin, detail: Option<String>) -> Value {
    let failures = pending.failures + 1;
    if failures >= MAX_TRANSIENT_FAILURES {
        remove_pending(user_id);
        return message_json("error", "Simkl could not be reached. Please try again.");
    }
    update_pending(user_id, |entry| entry.failures = failures);
    log(
        crate::bindings::ferrofin::plugin::types::LogLevel::Warn,
        &format!(
            "Simkl device login attempt failed ({failures}/{MAX_TRANSIENT_FAILURES}){}",
            detail.map_or_else(String::new, |detail| format!(": {detail}"))
        ),
    );
    pending_store()
        .lock()
        .ok()
        .and_then(|store| store.get(&key(user_id)).cloned())
        .map_or_else(
            || message_json("expired", "The code expired. Start over."),
            |entry| pending_json(&entry),
        )
}

pub fn cancel(user_id: &str) -> Value {
    remove_pending(user_id);
    json!({"status": "cancelled", "message": "Login cancelled."})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_json_reports_remaining_time() {
        let pending = PendingLogin {
            device_code: "d".to_owned(),
            user_code: "ABCD".to_owned(),
            verification_uri: "https://simkl.com/pin".to_owned(),
            verification_uri_complete: None,
            expires_at: now_epoch() + 60,
            interval: 5,
            failures: 0,
        };
        let value = pending_json(&pending);
        assert_eq!(value["status"], "pending");
        assert_eq!(value["userCode"], "ABCD");
        assert_eq!(value["intervalSeconds"], 5);
        assert!(value["expiresIn"].as_i64().unwrap() > 0);
    }
}
