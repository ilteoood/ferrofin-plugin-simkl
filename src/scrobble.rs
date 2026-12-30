use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use serde_json::Value;

use crate::bindings::ferrofin::plugin::host;
use crate::bindings::ferrofin::plugin::types::{ItemQuery, ItemSummary, LogLevel};
use crate::config::{self, log, PluginConfig, UserConfig};
use crate::simkl::{self, FileLookup, RequestContext, ScrobbleOutcome};
use crate::util::{now_epoch, parse_episode_coords};

const TICKS_PER_SECOND: i64 = 10_000_000;
const REFRESH_SECONDS: i64 = 600;
const SEEK_THRESHOLD_SECONDS: i64 = 30;
const SEEK_HOLD_SECONDS: i64 = 3;
const MIN_ATTEMPT_SECONDS: i64 = 1;
const STOP_ATTEMPTS: u32 = 3;

#[derive(Clone, Debug)]
struct PlaybackEvent {
    session_id: String,
    user_id: String,
    item_id: String,
    position_ticks: Option<i64>,
    is_automated: bool,
}

impl PlaybackEvent {
    fn parse(json: &str) -> Option<Self> {
        let value: Value = serde_json::from_str(json).ok()?;
        let user_id = string_field(&value, "UserId")?;
        let item_id = value
            .get("ItemId")
            .and_then(Value::as_str)
            .or_else(|| value.pointer("/Item/Id").and_then(Value::as_str))
            .map(str::to_owned)?;
        let session_id = value
            .get("SessionId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{user_id}:{item_id}"));
        Some(Self {
            session_id,
            user_id,
            item_id,
            position_ticks: ticks_field(&value, "PositionTicks"),
            is_automated: value
                .get("IsAutomated")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    }
}

fn string_field(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn ticks_field(value: &Value, key: &str) -> Option<i64> {
    value.get(key).and_then(|field| {
        field.as_i64().or_else(|| {
            field
                .as_str()
                .and_then(|text| text.trim().parse::<i64>().ok())
        })
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    NotStarted,
    Started,
    Stopped,
}

#[derive(Clone)]
enum Resolution {
    Context(RequestContext),
    Lookup(FileLookup),
}

#[derive(Clone)]
struct Tracker {
    item_id: String,
    phase: Phase,
    resolution: Option<Resolution>,
    last_percentage: Option<f32>,
    last_sent_percentage: Option<f32>,
    last_sent_position_ticks: Option<i64>,
    last_sent_epoch: Option<i64>,
    last_position_ticks: Option<i64>,
    last_event_epoch: Option<i64>,
    last_attempt_epoch: Option<i64>,
    seek_pending_until: Option<i64>,
    seek_pending_percentage: Option<f32>,
}

impl Tracker {
    fn new(item_id: &str) -> Self {
        Self {
            item_id: item_id.to_owned(),
            phase: Phase::NotStarted,
            resolution: None,
            last_percentage: None,
            last_sent_percentage: None,
            last_sent_position_ticks: None,
            last_sent_epoch: None,
            last_position_ticks: None,
            last_event_epoch: None,
            last_attempt_epoch: None,
            seek_pending_until: None,
            seek_pending_percentage: None,
        }
    }

    fn reset_for(&mut self, item_id: &str) {
        *self = Self::new(item_id);
    }
}

static TRACKERS: OnceLock<Mutex<HashMap<String, Tracker>>> = OnceLock::new();

fn trackers() -> &'static Mutex<HashMap<String, Tracker>> {
    TRACKERS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn mark_sent(
    session_id: &str,
    item_id: &str,
    progress: f32,
    position_ticks: Option<i64>,
    now: i64,
    started: bool,
) {
    update_tracker(session_id, item_id, |tracker| {
        if started {
            tracker.phase = Phase::Started;
        }
        tracker.last_sent_percentage = Some(progress);
        tracker.last_sent_position_ticks = position_ticks;
        tracker.last_sent_epoch = Some(now);
    });
}

fn read_tracker(session_id: &str) -> Option<Tracker> {
    trackers().lock().ok()?.get(session_id).cloned()
}

fn update_tracker<F: FnOnce(&mut Tracker)>(session_id: &str, item_id: &str, apply: F) -> Tracker {
    let Ok(mut map) = trackers().lock() else {
        return Tracker::new(item_id);
    };
    let entry = map
        .entry(session_id.to_owned())
        .or_insert_with(|| Tracker::new(item_id));
    apply(entry);
    entry.clone()
}

pub fn on_event(event_name: &str, event_json: &str) {
    let Some(event) = PlaybackEvent::parse(event_json) else {
        log(
            LogLevel::Debug,
            &format!("Simkl ignored unreadable {event_name} payload"),
        );
        return;
    };
    match event_name {
        "PlaybackStart" => handle_start(&event),
        "PlaybackProgress" => handle_progress(&event),
        "PlaybackStopped" => {
            handle_stop(&event);
            if let Ok(mut map) = trackers().lock() {
                map.remove(&event.session_id);
            }
        }
        _ => {}
    }
}

fn prepare(user_id: &str, item_id: &str) -> Option<(ItemSummary, UserConfig)> {
    config::load_auth(user_id)?;
    let user_config = PluginConfig::load()
        .user(user_id)
        .cloned()
        .unwrap_or_default();
    let item = find_item(user_id, item_id)?;
    let enabled = match item.kind.as_str() {
        "Movie" => user_config.scrobble_movies,
        "Episode" => user_config.scrobble_shows,
        _ => false,
    };
    if !enabled {
        return None;
    }
    let runtime_ticks = item.run_time_ticks?;
    let minimum_ticks = i64::from(user_config.min_length) * 60 * TICKS_PER_SECOND;
    if runtime_ticks < minimum_ticks {
        return None;
    }
    Some((item, user_config))
}

fn find_item(user_id: &str, item_id: &str) -> Option<ItemSummary> {
    let items = host::query_items(&ItemQuery {
        kinds: Vec::new(),
        parent_id: None,
        search_term: None,
        limit: Some(1),
        user_id: Some(user_id.to_owned()),
        is_played: None,
        is_favorite: None,
        is_resumable: None,
        genres: Vec::new(),
        sort_by: None,
        sort_descending: false,
        ids: vec![item_id.to_owned()],
    })
    .ok()?;
    items.into_iter().next()
}

fn find_series(user_id: &str, series_id: &str) -> Option<ItemSummary> {
    let items = host::query_items(&ItemQuery {
        kinds: vec!["Series".to_owned()],
        parent_id: None,
        search_term: None,
        limit: Some(1),
        user_id: Some(user_id.to_owned()),
        is_played: None,
        is_favorite: None,
        is_resumable: None,
        genres: Vec::new(),
        sort_by: None,
        sort_descending: false,
        ids: vec![series_id.to_owned()],
    })
    .ok()?;
    items.into_iter().next()
}

fn percentage(position_ticks: Option<i64>, runtime_ticks: i64) -> Option<f32> {
    if runtime_ticks <= 0 {
        return None;
    }
    let position = position_ticks?;
    if position < 0 {
        return None;
    }
    Some(((position as f64 / runtime_ticks as f64) * 100.0).clamp(0.0, 100.0) as f32)
}

fn context_from_item(user_id: &str, item: &ItemSummary) -> Option<RequestContext> {
    let stored_ids = config::load_ids(&item.id);
    if item.kind == "Movie" {
        return Some(RequestContext {
            is_movie: true,
            item_name: item.name.clone(),
            item_year: item.production_year,
            item_provider_ids: stored_ids,
            series_name: None,
            series_year: None,
            series_provider_ids: HashMap::new(),
            season: None,
            number: None,
        });
    }
    if item.kind != "Episode" {
        return None;
    }
    let source = item.path.clone().unwrap_or_else(|| item.name.clone());
    let (season, number) = parse_episode_coords(&source)?;
    let series = item
        .parent_id
        .as_deref()
        .and_then(|series_id| find_series(user_id, series_id));
    let series_provider_ids = series
        .as_ref()
        .map(|entry| config::load_ids(&entry.id))
        .unwrap_or_default();
    Some(RequestContext {
        is_movie: false,
        item_name: item.name.clone(),
        item_year: item.production_year,
        item_provider_ids: stored_ids,
        series_name: Some(
            series
                .as_ref()
                .map(|entry| entry.name.clone())
                .unwrap_or_else(|| item.name.clone()),
        ),
        series_year: series.as_ref().and_then(|entry| entry.production_year),
        series_provider_ids,
        season: Some(season),
        number: Some(number),
    })
}

fn resolve(user_id: &str, item: &ItemSummary) -> Option<Resolution> {
    if let Some(file_name) = item.path.as_deref().map(crate::util::file_name) {
        match simkl::search_file(user_id, file_name) {
            Ok(Some(lookup)) => return Some(Resolution::Lookup(lookup)),
            Ok(None) => {}
            Err(error) => log(
                LogLevel::Debug,
                &format!(
                    "Simkl filename lookup failed for {}: {}",
                    item.name,
                    error.message()
                ),
            ),
        }
    }
    context_from_item(user_id, item).map(Resolution::Context)
}

fn payload_for(resolution: &Resolution, progress: f32) -> Option<Value> {
    match resolution {
        Resolution::Lookup(lookup) => simkl::request_from_lookup(lookup, progress),
        Resolution::Context(context) => simkl::build_scrobble_request(context, progress),
    }
}

fn handle_start(event: &PlaybackEvent) {
    let Some((item, _user_config)) = prepare(&event.user_id, &event.item_id) else {
        return;
    };
    let runtime_ticks = item.run_time_ticks.unwrap_or_default();
    let progress = percentage(event.position_ticks, runtime_ticks).unwrap_or(0.0);
    let resolution = resolve(&event.user_id, &item);
    let Some(resolution) = resolution else {
        log(
            LogLevel::Debug,
            &format!("Simkl could not identify {}", item.name),
        );
        return;
    };
    let Some(payload) = payload_for(&resolution, progress) else {
        log(
            LogLevel::Debug,
            &format!(
                "Simkl cannot scrobble {} without episode numbers",
                item.name
            ),
        );
        return;
    };
    let now = now_epoch();
    update_tracker(&event.session_id, &event.item_id, |tracker| {
        tracker.reset_for(&event.item_id);
        tracker.resolution = Some(resolution);
        tracker.last_percentage = Some(progress);
        tracker.last_attempt_epoch = Some(now);
    });
    let outcome = simkl::scrobble(&event.user_id, "start", &payload, false);
    apply_start_outcome(event, &item, progress, outcome);
}

fn apply_start_outcome(
    event: &PlaybackEvent,
    item: &ItemSummary,
    progress: f32,
    outcome: ScrobbleOutcome,
) {
    let now = now_epoch();
    match outcome {
        ScrobbleOutcome::Success { .. } => {
            mark_sent(
                &event.session_id,
                &event.item_id,
                progress,
                event.position_ticks,
                now,
                true,
            );
        }
        ScrobbleOutcome::InvalidToken => log(LogLevel::Warn, "Simkl login expired during playback"),
        ScrobbleOutcome::RateLimited { .. } => log(LogLevel::Debug, "Simkl rate limited start"),
        other => log(
            LogLevel::Debug,
            &format!("Simkl start for {}: {}", item.name, outcome_label(&other)),
        ),
    }
}

fn handle_progress(event: &PlaybackEvent) {
    if event.is_automated {
        return;
    }
    let Some((item, _user_config)) = prepare(&event.user_id, &event.item_id) else {
        return;
    };
    let runtime_ticks = item.run_time_ticks.unwrap_or_default();
    let Some(progress) = percentage(event.position_ticks, runtime_ticks) else {
        return;
    };
    let now = now_epoch();
    let tracker = update_tracker(&event.session_id, &event.item_id, |tracker| {
        if tracker.item_id != event.item_id {
            tracker.reset_for(&event.item_id);
        }
        if tracker.phase == Phase::Stopped {
            let _ = (progress, now);
            return;
        }
        let mut hold = tracker.seek_pending_until.unwrap_or(0);
        if let (Some(previous), Some(last_position)) =
            (tracker.last_event_epoch, tracker.last_position_ticks)
        {
            let elapsed = (now - previous).max(0);
            let jumped = event.position_ticks.unwrap_or(last_position) - last_position;
            let jump_seconds = jumped.abs() / TICKS_PER_SECOND;
            if jump_seconds > elapsed + SEEK_THRESHOLD_SECONDS {
                hold = now + SEEK_HOLD_SECONDS;
            }
        }
        tracker.last_position_ticks = event.position_ticks;
        tracker.last_event_epoch = Some(now);
        if hold > now {
            tracker.seek_pending_until = Some(hold);
            tracker.seek_pending_percentage = Some(progress);
            return;
        }
        tracker.seek_pending_until = None;
        let effective_progress = tracker.seek_pending_percentage.take().unwrap_or(progress);
        tracker.last_percentage = Some(effective_progress);
    });
    if tracker.phase == Phase::Stopped || tracker.seek_pending_until.is_some() {
        return;
    }
    let progress = tracker.last_percentage.unwrap_or(progress);
    if let Some(last_attempt) = tracker.last_attempt_epoch {
        if now - last_attempt < MIN_ATTEMPT_SECONDS {
            return;
        }
    }
    let needs_refresh = match (
        tracker.last_sent_epoch,
        tracker.last_sent_position_ticks,
        event.position_ticks,
    ) {
        (Some(last_sent), Some(last_position), Some(position)) => {
            now - last_sent >= REFRESH_SECONDS
                || (position - last_position).abs() > SEEK_THRESHOLD_SECONDS * TICKS_PER_SECOND
        }
        _ => tracker.phase == Phase::NotStarted,
    };
    if !needs_refresh {
        return;
    }
    let resolution = match tracker.resolution.clone() {
        Some(resolution) => Some(resolution),
        None => resolve(&event.user_id, &item),
    };
    let Some(resolution) = resolution else {
        return;
    };
    let Some(payload) = payload_for(&resolution, progress) else {
        return;
    };
    update_tracker(&event.session_id, &event.item_id, |tracker| {
        tracker.resolution = Some(resolution.clone());
        tracker.last_attempt_epoch = Some(now);
    });
    let outcome = simkl::scrobble(&event.user_id, "start", &payload, false);
    match outcome {
        ScrobbleOutcome::Success { .. } => {
            mark_sent(
                &event.session_id,
                &event.item_id,
                progress,
                event.position_ticks,
                now,
                true,
            );
        }
        ScrobbleOutcome::InvalidToken => log(LogLevel::Warn, "Simkl login expired during playback"),
        _ => {}
    }
}

fn handle_stop(event: &PlaybackEvent) {
    let Some((item, user_config)) = prepare(&event.user_id, &event.item_id) else {
        return;
    };
    let runtime_ticks = item.run_time_ticks.unwrap_or_default();
    let tracker = read_tracker(&event.session_id);
    let progress = percentage(event.position_ticks, runtime_ticks)
        .or_else(|| tracker.as_ref().and_then(|entry| entry.last_percentage));
    let Some(progress) = progress else {
        return;
    };
    let now = now_epoch();
    let resolution = tracker
        .as_ref()
        .filter(|entry| entry.item_id == event.item_id)
        .and_then(|entry| entry.resolution.clone())
        .or_else(|| resolve(&event.user_id, &item));
    let Some(resolution) = resolution else {
        return;
    };
    let Some(payload) = payload_for(&resolution, progress) else {
        return;
    };
    let rewatch_blocked = PluginConfig::is_rewatch_blocked(&event.user_id);
    let allow_rewatch = user_config.allow_rewatch && !rewatch_blocked;
    let outcome = send_stop(&event.user_id, &payload, allow_rewatch);
    let outcome = match outcome {
        ScrobbleOutcome::ProRequired => {
            PluginConfig::block_rewatch(&event.user_id);
            if allow_rewatch {
                send_stop(&event.user_id, &payload, false)
            } else {
                ScrobbleOutcome::ProRequired
            }
        }
        ScrobbleOutcome::Unmatched => {
            fallback_stop(event, &item, progress, allow_rewatch, &outcome)
        }
        ScrobbleOutcome::Transient(_) => retry_stop(&event.user_id, &payload, allow_rewatch),
        other => other,
    };
    let finished = !matches!(
        outcome,
        ScrobbleOutcome::Unmatched | ScrobbleOutcome::Transient(_)
    );
    update_tracker(&event.session_id, &event.item_id, |tracker| {
        if tracker.item_id != event.item_id {
            tracker.reset_for(&event.item_id);
        }
        tracker.resolution = Some(resolution.clone());
        tracker.last_percentage = Some(progress);
        if finished {
            tracker.phase = Phase::Stopped;
        }
    });
    match outcome {
        ScrobbleOutcome::Success {
            action,
            rewatch_status,
        } => {
            if let Some(status) = rewatch_status {
                log(
                    LogLevel::Debug,
                    &format!(
                        "Simkl stop for {}: {} ({status})",
                        item.name,
                        action.as_deref().unwrap_or_default()
                    ),
                );
            }
            if let Some(action) = action {
                log(
                    LogLevel::Info,
                    &format!(
                        "Simkl reported {} for {} at {:.0}%",
                        action, item.name, progress
                    ),
                );
            }
            mark_sent(
                &event.session_id,
                &event.item_id,
                progress,
                event.position_ticks,
                now,
                false,
            );
        }
        ScrobbleOutcome::AlreadyWatched => log(
            LogLevel::Info,
            &format!("Simkl says {} was already watched", item.name),
        ),
        ScrobbleOutcome::Unmatched => log(
            LogLevel::Warn,
            &format!("Simkl could not match {} at {:.0}%", item.name, progress),
        ),
        ScrobbleOutcome::InvalidToken => log(LogLevel::Warn, "Simkl login expired during playback"),
        ScrobbleOutcome::RateLimited { retry_after } => log(
            LogLevel::Warn,
            &format!(
                "Simkl rate limited stop for {} (retry after {:?})",
                item.name, retry_after
            ),
        ),
        ScrobbleOutcome::ProRequired => log(
            LogLevel::Info,
            &format!("Simkl requires Pro to record rewatches of {}", item.name),
        ),
        ScrobbleOutcome::Refused(message) | ScrobbleOutcome::Transient(message) => log(
            LogLevel::Warn,
            &format!("Simkl refused stop for {}: {message}", item.name),
        ),
    }
}

fn send_stop(user_id: &str, payload: &Value, allow_rewatch: bool) -> ScrobbleOutcome {
    simkl::scrobble(user_id, "stop", payload, allow_rewatch)
}

fn retry_stop(user_id: &str, payload: &Value, allow_rewatch: bool) -> ScrobbleOutcome {
    let mut outcome = send_stop(user_id, payload, allow_rewatch);
    for _ in 1..STOP_ATTEMPTS {
        if !matches!(outcome, ScrobbleOutcome::Transient(_)) {
            break;
        }
        outcome = send_stop(user_id, payload, allow_rewatch);
    }
    outcome
}

fn fallback_stop(
    event: &PlaybackEvent,
    item: &ItemSummary,
    progress: f32,
    allow_rewatch: bool,
    original: &ScrobbleOutcome,
) -> ScrobbleOutcome {
    let Some(file_name) = item.path.as_deref().map(crate::util::file_name) else {
        return original.clone();
    };
    match simkl::search_file(&event.user_id, file_name) {
        Ok(Some(lookup)) => {
            let Some(payload) = simkl::request_from_lookup(&lookup, progress) else {
                return original.clone();
            };
            send_stop(&event.user_id, &payload, allow_rewatch)
        }
        _ => original.clone(),
    }
}

pub fn manual_start(user_id: &str, item_id: &str, progress: f32) -> Result<String, String> {
    config::load_auth(user_id).ok_or_else(|| "Log in to Simkl first".to_owned())?;
    let item = find_item(user_id, item_id).ok_or_else(|| "Item not found".to_owned())?;
    let context = context_from_item(user_id, &item)
        .ok_or_else(|| "Only a movie or an episode can be scrobbled.".to_owned())?;
    let payload = simkl::build_scrobble_request(&context, progress)
        .ok_or_else(|| "Only a movie or an episode can be scrobbled.".to_owned())?;
    let allow_rewatch = PluginConfig::load()
        .user(user_id)
        .map(|config| config.allow_rewatch)
        .unwrap_or(false);
    let outcome = simkl::scrobble(user_id, "start", &payload, allow_rewatch);
    match outcome {
        ScrobbleOutcome::Success { .. } => Ok("ok".to_owned()),
        other => Err(outcome_label(&other)),
    }
}

fn outcome_label(outcome: &ScrobbleOutcome) -> String {
    match outcome {
        ScrobbleOutcome::Success { .. } => "ok".to_owned(),
        ScrobbleOutcome::ProRequired => "pro required".to_owned(),
        ScrobbleOutcome::AlreadyWatched => "already watched".to_owned(),
        ScrobbleOutcome::Unmatched => "unmatched".to_owned(),
        ScrobbleOutcome::InvalidToken => "login expired".to_owned(),
        ScrobbleOutcome::RateLimited { .. } => "rate limited".to_owned(),
        ScrobbleOutcome::Refused(message) | ScrobbleOutcome::Transient(message) => message.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_parses_playback_payload() {
        let event = PlaybackEvent::parse(
            r#"{"SessionId":"s1","UserId":"u1","ItemId":"i1","PositionTicks":123,"IsAutomated":false}"#,
        )
        .unwrap();
        assert_eq!(event.session_id, "s1");
        assert_eq!(event.user_id, "u1");
        assert_eq!(event.item_id, "i1");
        assert_eq!(event.position_ticks, Some(123));
        assert!(!event.is_automated);
    }

    #[test]
    fn percentage_is_clamped() {
        assert_eq!(percentage(Some(0), 100), Some(0.0));
        assert_eq!(percentage(Some(50), 100), Some(50.0));
        assert_eq!(percentage(Some(150), 100), Some(100.0));
        assert_eq!(percentage(None, 100), None);
        assert_eq!(percentage(Some(10), 0), None);
    }
}
