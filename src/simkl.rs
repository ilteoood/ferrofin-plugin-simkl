use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::bindings::ferrofin::plugin::host;
use crate::bindings::ferrofin::plugin::types::{HttpRequest, LogLevel};
use crate::config::{self, log, Auth, REFRESH_BEFORE_SECONDS};
use crate::util::{format_iso, now_epoch, percent_encode};

const BASE_URL: &str = "https://api.simkl.com";
const OAUTH2_KEY: &str = "868dc2dcf0ce6e5a2feca8c0b2f3fbfa92ea30d20ec7983036cb053196b2e136";
const APP_NAME: &str = "jellyfin-simkl";
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const JELLYFIN_VERSION: &str = "ferrofin";
const ACCOUNT_TTL_SECONDS: i64 = 600;
const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";

#[derive(Debug, Clone)]
pub struct ApiResponse {
    pub status: u16,
    pub body: String,
    pub retry_after: Option<u64>,
}

#[derive(Debug, Clone)]
pub enum ApiError {
    NotConnected,
    InvalidToken,
    Http { status: u16, message: String },
    Transport(String),
    RateLimited { retry_after: Option<u64> },
    Refused(String),
}

impl ApiError {
    pub fn message(&self) -> String {
        match self {
            ApiError::NotConnected => "Log in to Simkl first".to_owned(),
            ApiError::InvalidToken => "Login expired - log in again".to_owned(),
            ApiError::Http { status, message } => {
                if message.is_empty() {
                    format!("Simkl answered HTTP {status}")
                } else {
                    message.clone()
                }
            }
            ApiError::Transport(message) => {
                format!("Simkl did not answer (unreachable): {message}")
            }
            ApiError::RateLimited { .. } => {
                "Simkl is rate limiting requests, try again later".to_owned()
            }
            ApiError::Refused(message) => message.clone(),
        }
    }
}

fn build_url(path: &str, extra: &[(&str, &str)]) -> String {
    let mut params: Vec<(String, String)> = vec![
        ("client_id".to_owned(), OAUTH2_KEY.to_owned()),
        ("app-name".to_owned(), APP_NAME.to_owned()),
        ("app-version".to_owned(), APP_VERSION.to_owned()),
        ("jellyfin-version".to_owned(), JELLYFIN_VERSION.to_owned()),
    ];
    for (key, value) in extra {
        params.push(((*key).to_owned(), (*value).to_owned()));
    }
    let separator = if path.contains('?') { '&' } else { '?' };
    let query = params
        .into_iter()
        .map(|(key, value)| format!("{}={}", key, percent_encode(&value)))
        .collect::<Vec<_>>()
        .join("&");
    format!("{BASE_URL}{path}{separator}{query}")
}

pub fn send(
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<&Value>,
    extra: &[(&str, &str)],
) -> Result<ApiResponse, String> {
    let url = build_url(path, extra);
    let mut headers = vec![
        ("simkl-api-key".to_owned(), OAUTH2_KEY.to_owned()),
        ("User-Agent".to_owned(), format!("{APP_NAME}/{APP_VERSION}")),
        ("Content-Type".to_owned(), "application/json".to_owned()),
    ];
    if let Some(token) = token {
        headers.push(("Authorization".to_owned(), format!("Bearer {token}")));
    }
    let payload = match (method, body) {
        (_, Some(value)) => Some(serde_json::to_vec(value).map_err(|e| e.to_string())?),
        ("POST", None) => Some(Vec::new()),
        _ => None,
    };
    log(LogLevel::Debug, &format!("Simkl {method} {path}"));
    let response = host::http_fetch(&HttpRequest {
        method: method.to_owned(),
        url,
        headers,
        body: payload,
    })?;
    let retry_after = response
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("retry-after"))
        .and_then(|(_, value)| value.trim().parse::<u64>().ok());
    Ok(ApiResponse {
        status: response.status,
        body: String::from_utf8_lossy(&response.body).into_owned(),
        retry_after,
    })
}

fn body_json(response: &ApiResponse) -> Value {
    serde_json::from_str(&response.body).unwrap_or(Value::Null)
}

pub fn parse_error_field(value: &Value) -> Option<String> {
    match value.get("error")? {
        Value::String(message) if !message.is_empty() => Some(message.clone()),
        Value::Object(fields) => fields
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_owned),
        _ => None,
    }
}

fn oauth_error(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    value
        .get("error")
        .and_then(Value::as_str)
        .map(|code| code.trim().to_ascii_lowercase())
}

pub fn is_terminal_oauth_code(code: &str) -> bool {
    matches!(
        code,
        "expired_token"
            | "access_denied"
            | "invalid_grant"
            | "invalid_client"
            | "invalid_request"
            | "unsupported_grant_type"
    )
}

#[derive(Deserialize, Default)]
struct TokenResponse {
    access_token: Option<String>,
    refresh_token: Option<String>,
    expires_in: Option<i64>,
    scope: Option<String>,
}

fn refresh_auth_locked(user_id: &str, auth: &mut Auth) -> Result<(), ApiError> {
    if auth.refresh_token.is_empty() {
        forget_auth(user_id);
        return Err(ApiError::InvalidToken);
    }
    let response = send(
        "POST",
        "/oauth2/token",
        None,
        Some(&json!({
            "client_id": OAUTH2_KEY,
            "grant_type": "refresh_token",
            "refresh_token": auth.refresh_token,
        })),
        &[],
    )
    .map_err(ApiError::Transport)?;
    if response.status == 200 {
        let parsed: TokenResponse = serde_json::from_str(&response.body).unwrap_or_default();
        let access_token = parsed
            .access_token
            .filter(|token| !token.is_empty())
            .ok_or_else(|| {
                ApiError::Transport("Simkl did not return an access token".to_owned())
            })?;
        let old_token = auth.access_token.clone();
        auth.access_token = access_token;
        if let Some(refresh_token) = parsed.refresh_token.filter(|token| !token.is_empty()) {
            auth.refresh_token = refresh_token;
        }
        if let Some(scope) = parsed.scope.filter(|scope| !scope.is_empty()) {
            auth.scope = scope;
        }
        if let Ok(mut cache) = account_cache().lock() {
            cache.remove(&old_token);
        }
        auth.expires_at = Some(now_epoch() + parsed.expires_in.unwrap_or(604800));
        if let Err(error) = config::save_auth(user_id, auth) {
            log(
                LogLevel::Warn,
                &format!("Simkl could not persist the renewed login: {error}"),
            );
        }
        return Ok(());
    }
    if response.status == 429 {
        return Err(ApiError::RateLimited {
            retry_after: response.retry_after,
        });
    }
    if let Some(code) = oauth_error(&response.body) {
        if is_terminal_oauth_code(&code) {
            forget_auth(user_id);
            return Err(ApiError::InvalidToken);
        }
        return Err(ApiError::Transport(format!(
            "Simkl refused the renewal: {code}"
        )));
    }
    if response.status >= 500 {
        return Err(ApiError::Transport(format!(
            "Simkl answered HTTP {}",
            response.status
        )));
    }
    forget_auth(user_id);
    Err(ApiError::InvalidToken)
}

fn ensure_fresh(user_id: &str, auth: &mut Auth) -> Result<(), ApiError> {
    let needs_refresh = match auth.expires_at {
        Some(expires_at) => expires_at - REFRESH_BEFORE_SECONDS <= now_epoch(),
        None => !auth.refresh_token.is_empty(),
    };
    if !needs_refresh {
        return Ok(());
    }
    if auth.refresh_token.is_empty() {
        forget_auth(user_id);
        return Err(ApiError::InvalidToken);
    }
    refresh_auth_locked(user_id, auth)
}

pub fn authorized_request(
    user_id: &str,
    method: &str,
    path: &str,
    body: Option<&Value>,
    extra: &[(&str, &str)],
) -> Result<ApiResponse, ApiError> {
    let mut auth = config::load_auth(user_id).ok_or(ApiError::NotConnected)?;
    ensure_fresh(user_id, &mut auth)?;
    let response =
        send(method, path, Some(&auth.access_token), body, extra).map_err(ApiError::Transport)?;
    if response.status != 401 {
        return Ok(response);
    }
    refresh_auth_locked(user_id, &mut auth)?;
    let retried =
        send(method, path, Some(&auth.access_token), body, extra).map_err(ApiError::Transport)?;
    if retried.status == 401 {
        forget_auth(user_id);
        return Err(ApiError::InvalidToken);
    }
    Ok(retried)
}

pub fn device_start() -> Result<ApiResponse, String> {
    send(
        "POST",
        "/oauth2/device",
        None,
        Some(&json!({"client_id": OAUTH2_KEY, "scope": "media:read media:write"})),
        &[],
    )
}

pub fn device_token(device_code: &str) -> Result<ApiResponse, String> {
    send(
        "POST",
        "/oauth2/token",
        None,
        Some(&json!({
            "client_id": OAUTH2_KEY,
            "grant_type": DEVICE_GRANT,
            "device_code": device_code,
        })),
        &[],
    )
}

pub fn device_auth_from_body(body: &str) -> Option<Auth> {
    let parsed: TokenResponse = serde_json::from_str(body).ok()?;
    parsed.access_token.as_ref()?;
    Some(Auth {
        access_token: parsed.access_token.clone().unwrap_or_default(),
        refresh_token: parsed.refresh_token.clone().unwrap_or_default(),
        expires_at: Some(now_epoch() + parsed.expires_in.unwrap_or(604800)),
        scope: parsed.scope.clone().unwrap_or_default(),
    })
}

static ACCOUNT_CACHE: OnceLock<Mutex<HashMap<String, (Instant, Value)>>> = OnceLock::new();

fn account_cache() -> &'static Mutex<HashMap<String, (Instant, Value)>> {
    ACCOUNT_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn forget_auth(user_id: &str) {
    if let Some(auth) = config::load_auth(user_id) {
        if let Ok(mut cache) = account_cache().lock() {
            cache.remove(&auth.access_token);
        }
    }
    config::clear_auth(user_id).ok();
}

pub fn account(user_id: &str) -> Result<Value, ApiError> {
    let token = config::load_auth(user_id)
        .ok_or(ApiError::NotConnected)?
        .access_token;
    if let Ok(cache) = account_cache().lock() {
        if let Some((fetched, value)) = cache.get(&token) {
            if fetched.elapsed() < Duration::from_secs(ACCOUNT_TTL_SECONDS as u64) {
                return Ok(value.clone());
            }
        }
    }
    let response = authorized_request(user_id, "POST", "/users/settings", None, &[])?;
    if response.status != 200 {
        return Err(ApiError::Http {
            status: response.status,
            message: format!("Simkl answered HTTP {}", response.status),
        });
    }
    let value = body_json(&response);
    let name = value
        .pointer("/user/name")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let plan = value
        .pointer("/account/type")
        .and_then(Value::as_str)
        .or_else(|| value.get("plan").and_then(Value::as_str))
        .map(str::to_owned);
    let snapshot = json!({
        "connected": true,
        "name": name,
        "plan": plan,
        "legacy": false,
    });
    if let Ok(mut cache) = account_cache().lock() {
        cache.insert(token, (Instant::now(), snapshot.clone()));
    }
    Ok(snapshot)
}

fn expect_ok(response: ApiResponse) -> Result<Value, ApiError> {
    if response.status == 200 {
        return Ok(body_json(&response));
    }
    match response.status {
        429 => Err(ApiError::RateLimited {
            retry_after: response.retry_after,
        }),
        400 => Err(ApiError::Refused(
            "Simkl refused the import: this history is too large for one request".to_owned(),
        )),
        status => Err(ApiError::Http {
            status,
            message: if status >= 500 {
                "Simkl is temporarily unavailable, try again later".to_owned()
            } else {
                format!("Simkl answered HTTP {status}")
            },
        }),
    }
}

pub fn activities(user_id: &str) -> Result<Value, ApiError> {
    let response = authorized_request(user_id, "GET", "/sync/activities", None, &[])?;
    expect_ok(response)
}

pub fn all_items(user_id: &str, full: bool, date_from: Option<i64>) -> Result<Value, ApiError> {
    let mut path = String::from(
        "/sync/all-items?extended=full_anime_seasons&episode_watched_at=yes&episode_tvdb_id=yes&include_all_episodes=yes",
    );
    if !full {
        if let Some(since) = date_from {
            path.push_str(&format!(
                "&date_from={}",
                percent_encode(&format_iso(since - 60))
            ));
        }
    }
    log(
        LogLevel::Info,
        &format!(
            "Importing Simkl history ({})",
            if full { "full" } else { "incremental" }
        ),
    );
    let response = authorized_request(user_id, "GET", &path, None, &[])?;
    expect_ok(response)
}

#[derive(Clone, Debug)]
pub struct FileLookup {
    pub kind: String,
    pub movie: Option<Value>,
    pub show: Option<Value>,
    pub episode: Option<Value>,
}

pub fn search_file(user_id: &str, file: &str) -> Result<Option<FileLookup>, ApiError> {
    let response = authorized_request(
        user_id,
        "POST",
        "/search/file/",
        Some(&json!({"file": file})),
        &[],
    )?;
    if response.status == 429 {
        return Err(ApiError::RateLimited {
            retry_after: response.retry_after,
        });
    }
    if response.status != 200 {
        return Ok(None);
    }
    let value = body_json(&response);
    let kind = value
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if kind != "movie" && kind != "episode" {
        return Ok(None);
    }
    Ok(Some(FileLookup {
        kind,
        movie: value.get("movie").cloned(),
        show: value.get("show").cloned(),
        episode: value.get("episode").cloned(),
    }))
}

#[derive(Clone, Debug)]
pub enum ScrobbleOutcome {
    Success {
        action: Option<String>,
        rewatch_status: Option<String>,
    },
    ProRequired,
    AlreadyWatched,
    Unmatched,
    InvalidToken,
    RateLimited {
        retry_after: Option<u64>,
    },
    Refused(String),
    Transient(String),
}

fn is_transient_message(message: &str) -> bool {
    let lowered = message.to_ascii_lowercase();
    ["rate", "timeout", "try again", "temporar", "unavailable"]
        .iter()
        .any(|needle| lowered.contains(needle))
}

pub fn scrobble(
    user_id: &str,
    action: &str,
    request: &Value,
    allow_rewatch: bool,
) -> ScrobbleOutcome {
    let path = format!("/scrobble/{action}");
    let extra: &[(&str, &str)] = if action == "stop" && allow_rewatch {
        &[("allow_rewatch", "yes")]
    } else {
        &[]
    };
    let response = match authorized_request(user_id, "POST", &path, Some(request), extra) {
        Ok(response) => response,
        Err(ApiError::NotConnected | ApiError::InvalidToken) => {
            return ScrobbleOutcome::InvalidToken
        }
        Err(ApiError::RateLimited { retry_after }) => {
            return ScrobbleOutcome::RateLimited { retry_after }
        }
        Err(error) => return ScrobbleOutcome::Transient(error.message()),
    };
    match response.status {
        409 => return ScrobbleOutcome::AlreadyWatched,
        404 => return ScrobbleOutcome::Unmatched,
        429 => {
            return ScrobbleOutcome::RateLimited {
                retry_after: response.retry_after,
            }
        }
        400 => return ScrobbleOutcome::Refused("Simkl answered HTTP 400".to_owned()),
        200..=299 => {}
        500..=599 => {
            return ScrobbleOutcome::Transient(format!("Simkl answered HTTP {}", response.status))
        }
        status => {
            return ScrobbleOutcome::Refused(format!("Simkl answered HTTP {status}"));
        }
    }
    let trimmed = response.body.trim();
    if trimmed.is_empty() || trimmed == "null" {
        return ScrobbleOutcome::Transient("Simkl returned an empty response".to_owned());
    }
    let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
        return ScrobbleOutcome::Transient("Simkl returned an unreadable response".to_owned());
    };
    if let Some(message) = parse_error_field(&value) {
        if message == "pro_required" {
            return ScrobbleOutcome::ProRequired;
        }
        return if is_transient_message(&message) {
            ScrobbleOutcome::Transient(message)
        } else {
            ScrobbleOutcome::Refused(message)
        };
    }
    ScrobbleOutcome::Success {
        action: value
            .get("action")
            .and_then(Value::as_str)
            .map(str::to_owned),
        rewatch_status: value
            .get("rewatch_status")
            .and_then(Value::as_str)
            .map(str::to_owned),
    }
}

pub fn simkl_ids(provider_ids: &HashMap<String, String>) -> Option<Value> {
    let mut ids = Map::new();
    for (key, value) in provider_ids {
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        match key.to_ascii_lowercase().as_str() {
            "simkl" => {
                if let Ok(parsed) = value.parse::<i64>() {
                    ids.insert("simkl".to_owned(), json!(parsed));
                }
            }
            "anidb" => {
                if let Ok(parsed) = value.parse::<i64>() {
                    ids.insert("anidb".to_owned(), json!(parsed));
                }
            }
            "imdb" => {
                ids.insert("imdb".to_owned(), json!(value));
            }
            "tvdb" => {
                ids.insert("tvdb".to_owned(), json!(value));
            }
            "slug" => {
                ids.insert("slug".to_owned(), json!(value));
            }
            "netflix" => {
                ids.insert("netflix".to_owned(), json!(value));
            }
            "tmdb" => {
                ids.insert("tmdb".to_owned(), json!(value));
            }
            "myanimelist" => {
                ids.insert("mal".to_owned(), json!(value));
            }
            "anilist" => {
                ids.insert("anilist".to_owned(), json!(value));
            }
            _ => {}
        }
    }
    if ids.is_empty() {
        None
    } else {
        Some(Value::Object(ids))
    }
}

fn trimmed_id_object(ids: Option<Value>) -> Option<Value> {
    ids.filter(|value| {
        value
            .as_object()
            .map(|map| !map.is_empty())
            .unwrap_or(false)
    })
}

fn progress_value(progress: f32) -> f64 {
    let clamped = if progress.is_finite() {
        progress.clamp(0.0, 100.0)
    } else {
        0.0
    };
    (f64::from(clamped) * 100.0).round() / 100.0
}

fn insert_optional(object: &mut Map<String, Value>, key: &str, value: Option<Value>) {
    if let Some(value) = value {
        if !value.is_null() {
            object.insert(key.to_owned(), value);
        }
    }
}

#[derive(Clone, Debug)]
pub struct RequestContext {
    pub is_movie: bool,
    pub item_name: String,
    pub item_year: Option<i32>,
    pub item_provider_ids: HashMap<String, String>,
    pub series_name: Option<String>,
    pub series_year: Option<i32>,
    pub series_provider_ids: HashMap<String, String>,
    pub season: Option<i32>,
    pub number: Option<i32>,
}

pub fn build_scrobble_request(context: &RequestContext, progress: f32) -> Option<Value> {
    let mut root = Map::new();
    root.insert("progress".to_owned(), json!(progress_value(progress)));
    if context.is_movie {
        let mut movie = Map::new();
        movie.insert("title".to_owned(), json!(context.item_name));
        insert_optional(
            &mut movie,
            "year",
            context.item_year.map(|year| json!(year)),
        );
        insert_optional(
            &mut movie,
            "ids",
            trimmed_id_object(simkl_ids(&context.item_provider_ids)),
        );
        root.insert("movie".to_owned(), Value::Object(movie));
        return Some(Value::Object(root));
    }
    let (Some(season), Some(number)) = (context.season, context.number) else {
        return None;
    };
    let mut show = Map::new();
    show.insert(
        "title".to_owned(),
        json!(context
            .series_name
            .clone()
            .unwrap_or_else(|| context.item_name.clone())),
    );
    insert_optional(
        &mut show,
        "year",
        context
            .series_year
            .or(context.item_year)
            .map(|year| json!(year)),
    );
    insert_optional(
        &mut show,
        "ids",
        trimmed_id_object(simkl_ids(&context.series_provider_ids)),
    );
    let mut episode = Map::new();
    episode.insert("season".to_owned(), json!(season));
    episode.insert("number".to_owned(), json!(number));
    insert_optional(
        &mut episode,
        "ids",
        trimmed_id_object(simkl_ids(&context.item_provider_ids)),
    );
    root.insert("show".to_owned(), Value::Object(show));
    root.insert("episode".to_owned(), Value::Object(episode));
    Some(Value::Object(root))
}

pub fn request_from_lookup(lookup: &FileLookup, progress: f32) -> Option<Value> {
    let progress = json!(progress_value(progress));
    if lookup.kind == "movie" {
        let movie = lookup.movie.as_ref()?.as_object()?;
        let mut payload = Map::new();
        payload.insert("progress".to_owned(), progress);
        let mut body = Map::new();
        body.insert(
            "title".to_owned(),
            movie.get("title").cloned().unwrap_or(Value::Null),
        );
        insert_optional(&mut body, "year", movie.get("year").cloned());
        insert_optional(&mut body, "ids", movie.get("ids").cloned());
        payload.insert("movie".to_owned(), Value::Object(body));
        return Some(Value::Object(payload));
    }
    if lookup.kind == "episode" {
        let show = lookup.show.as_ref()?.as_object()?;
        let episode = lookup.episode.as_ref()?.as_object()?;
        let mut payload = Map::new();
        payload.insert("progress".to_owned(), progress);
        let mut show_body = Map::new();
        show_body.insert(
            "title".to_owned(),
            show.get("title").cloned().unwrap_or(Value::Null),
        );
        insert_optional(&mut show_body, "year", show.get("year").cloned());
        insert_optional(&mut show_body, "ids", show.get("ids").cloned());
        let mut episode_body = Map::new();
        insert_optional(&mut episode_body, "season", episode.get("season").cloned());
        insert_optional(&mut episode_body, "number", episode.get("episode").cloned());
        payload.insert("show".to_owned(), Value::Object(show_body));
        payload.insert("episode".to_owned(), Value::Object(episode_body));
        return Some(Value::Object(payload));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn simkl_ids_mapping() {
        let mapped = simkl_ids(&ids(&[
            ("Imdb", "tt123"),
            ("Tmdb", "456"),
            ("Simkl", "12"),
            ("MyAnimeList", "99"),
            ("Unknown", "x"),
        ]))
        .unwrap();
        assert_eq!(
            mapped,
            json!({"imdb": "tt123", "tmdb": "456", "simkl": 12, "mal": "99"})
        );
        assert!(simkl_ids(&ids(&[("Imdb", " ")])).is_none());
    }

    #[test]
    fn movie_request_shape() {
        let context = RequestContext {
            is_movie: true,
            item_name: "The Movie".to_owned(),
            item_year: Some(2020),
            item_provider_ids: ids(&[("Imdb", "tt1")]),
            series_name: None,
            series_year: None,
            series_provider_ids: HashMap::new(),
            season: None,
            number: None,
        };
        let request = build_scrobble_request(&context, 50.555).unwrap();
        assert_eq!(
            request,
            json!({
                "progress": 50.56,
                "movie": {"title": "The Movie", "year": 2020, "ids": {"imdb": "tt1"}}
            })
        );
    }

    #[test]
    fn episode_request_and_missing_coords() {
        let context = RequestContext {
            is_movie: false,
            item_name: "Pilot".to_owned(),
            item_year: None,
            item_provider_ids: HashMap::new(),
            series_name: Some("Show".to_owned()),
            series_year: Some(2019),
            series_provider_ids: ids(&[("Tvdb", "55")]),
            season: Some(1),
            number: Some(2),
        };
        let request = build_scrobble_request(&context, 0.0).unwrap();
        assert_eq!(
            request,
            json!({
                "progress": 0.0,
                "show": {"title": "Show", "year": 2019, "ids": {"tvdb": "55"}},
                "episode": {"season": 1, "number": 2}
            })
        );
        let mut missing = context;
        missing.number = None;
        assert!(build_scrobble_request(&missing, 0.0).is_none());
    }

    #[test]
    fn lookup_request_shape() {
        let lookup = FileLookup {
            kind: "episode".to_owned(),
            movie: None,
            show: Some(json!({"title": "Show", "year": 2019, "ids": {"tvdb": "55"}})),
            episode: Some(json!({"season": 1, "episode": 2})),
        };
        let request = request_from_lookup(&lookup, 100.0).unwrap();
        assert_eq!(
            request,
            json!({
                "progress": 100.0,
                "show": {"title": "Show", "year": 2019, "ids": {"tvdb": "55"}},
                "episode": {"season": 1, "number": 2}
            })
        );
    }
}
