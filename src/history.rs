use serde_json::{json, Value};

use crate::bindings::ferrofin::plugin::host;
use crate::bindings::ferrofin::plugin::types::{ItemQuery, ItemSummary, UserDataUpdate};
use crate::config::{self, log, ImportState, PluginConfig};
use crate::simkl::{self, ApiError};
use crate::util::{normalize_title, now_epoch, parse_episode_coords, parse_iso};

const LIBRARY_LIMIT: u32 = 1000;

pub fn status(user_id: &str) -> Value {
    let state = config::load_import_state(user_id);
    json!({
        "running": false,
        "message": state.last_import_summary,
        "error": Value::Null,
        "lastImportAt": state.last_import_at,
        "lastAutoRunAt": state.last_auto_run_at,
        "fullImportAt": state.full_import_at,
    })
}

pub fn run_manual(user_id: &str, full: bool, reset: bool) -> Value {
    match run(user_id, full, reset, false) {
        Ok(state) => json!({
            "running": false,
            "message": state.last_import_summary,
            "error": Value::Null,
            "lastImportAt": state.last_import_at,
            "lastAutoRunAt": state.last_auto_run_at,
            "fullImportAt": state.full_import_at,
        }),
        Err(error) => json!({
            "running": false,
            "message": Value::Null,
            "error": error,
            "lastImportAt": config::load_import_state(user_id).last_import_at,
        }),
    }
}

fn run(
    user_id: &str,
    force_full: bool,
    reset: bool,
    scheduled: bool,
) -> Result<ImportState, String> {
    let Some(auth) = config::load_auth(user_id) else {
        return Err("Log in to Simkl first".to_owned());
    };
    let account_anchor = config::account_anchor(&auth);
    let mut state = if reset {
        ImportState::default()
    } else {
        config::load_import_state(user_id)
    };
    if reset || (!state.cursor_account.is_empty() && state.cursor_account != account_anchor) {
        state.full_import_at = None;
        state.synced_at_simkl.clear();
        state.cursor_shows.clear();
        state.cursor_anime.clear();
        state.cursor_movies.clear();
    }
    let started = now_epoch();
    state.last_import_at = Some(started);
    if scheduled {
        state.last_auto_run_at = Some(started);
    }
    state.cursor_account = account_anchor;
    config::save_import_state(user_id, &state)?;

    let full = force_full || state.full_import_at.is_none();
    let activities = match simkl::activities(user_id) {
        Ok(activities) => activities,
        Err(error) => {
            let message = import_error(&error);
            state.last_import_summary = Some(message.clone());
            config::save_import_state(user_id, &state)?;
            return Err(message);
        }
    };
    let changed = changed_types(&state, &activities, full);
    if !full && changed.is_empty() {
        state.last_import_summary = Some("Nothing new on Simkl since the last import.".to_owned());
        config::save_import_state(user_id, &state)?;
        return Ok(state);
    }

    let date_from = if full || state.synced_at_simkl.is_empty() {
        None
    } else {
        parse_iso(&state.synced_at_simkl)
    };
    let response = match simkl::all_items(user_id, full, date_from) {
        Ok(response) => response,
        Err(error) => {
            let message = import_error(&error);
            state.last_import_summary = Some(message.clone());
            config::save_import_state(user_id, &state)?;
            return Err(message);
        }
    };

    let summary = apply_history(user_id, &response)?;
    state.last_import_summary = Some(summary);
    for (name, activity_key) in ACTIVITY_BUCKETS {
        if !full && !changed.contains(&name) {
            continue;
        }
        let Some(latest) = activity_latest(&activities, activity_key) else {
            continue;
        };
        let current = state_cursor(&state, name);
        if full || current.is_empty() || latest.as_str() > current {
            let replacement = latest;
            match name {
                "shows" => state.cursor_shows = replacement,
                "anime" => state.cursor_anime = replacement,
                "movies" => state.cursor_movies = replacement,
                _ => {}
            }
        }
    }
    if full {
        state.full_import_at = Some(started);
    }
    state.synced_at_simkl = activities
        .get("all")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    config::save_import_state(user_id, &state)?;
    Ok(state)
}

const ACTIVITY_BUCKETS: [(&str, &str); 3] = [
    ("shows", "tv_shows"),
    ("anime", "anime"),
    ("movies", "movies"),
];

fn state_cursor<'a>(state: &'a ImportState, name: &str) -> &'a str {
    match name {
        "shows" => &state.cursor_shows,
        "anime" => &state.cursor_anime,
        "movies" => &state.cursor_movies,
        _ => "",
    }
}

fn activity_latest(activities: &Value, key: &str) -> Option<String> {
    let bucket = activities.get(key)?;
    let mut latest: Option<&str> = None;
    for field in ["watching", "hold", "completed", "dropped", "notinteresting"] {
        if let Some(value) = bucket.get(field).and_then(Value::as_str) {
            if !value.is_empty() && latest.is_none_or(|current| value > current) {
                latest = Some(value);
            }
        }
    }
    latest.map(str::to_owned)
}

fn changed_types(state: &ImportState, activities: &Value, full: bool) -> Vec<&'static str> {
    if full {
        return ACTIVITY_BUCKETS.iter().map(|(name, _)| *name).collect();
    }
    let mut changed = Vec::new();
    for (name, key) in ACTIVITY_BUCKETS {
        let Some(latest) = activity_latest(activities, key) else {
            continue;
        };
        let current = state_cursor(state, name);
        if current.is_empty() || latest.as_str() > current {
            changed.push(name);
        }
    }
    changed
}

fn import_error(error: &ApiError) -> String {
    match error {
        ApiError::RateLimited { .. } => {
            "Simkl is rate limiting requests, try again later".to_owned()
        }
        other => format!("Import failed: {}", other.message()),
    }
}

struct Stats {
    movies_marked: u32,
    episodes_marked: u32,
    already_played: u32,
    movies_missing: u32,
    shows_missing: u32,
    episodes_missing: u32,
}

fn apply_history(user_id: &str, response: &Value) -> Result<String, String> {
    let movies = library_items(user_id, "Movie", None)?;
    let series = library_items(user_id, "Series", None)?;
    let mut stats = Stats {
        movies_marked: 0,
        episodes_marked: 0,
        already_played: 0,
        movies_missing: 0,
        shows_missing: 0,
        episodes_missing: 0,
    };
    let mut marked = std::collections::HashSet::new();

    for bucket in ["shows", "anime", "movies"] {
        let Some(entries) = response.get(bucket).and_then(Value::as_array) else {
            continue;
        };
        let is_movies_bucket = bucket == "movies";
        for entry in entries {
            let status = normalized_status(entry.get("status"));
            if status == "plantowatch" {
                continue;
            }
            let anime_movie = !is_movies_bucket
                && entry
                    .get("anime_type")
                    .and_then(Value::as_str)
                    .map(|value| value.eq_ignore_ascii_case("movie"))
                    .unwrap_or(false);
            if is_movies_bucket || anime_movie {
                if status != "completed" {
                    continue;
                }
                apply_movie(user_id, entry, &movies, &mut stats, &mut marked);
            } else {
                apply_show(user_id, entry, &series, &mut stats, &mut marked)?;
            }
        }
    }

    Ok(format!(
        "Marked {} movies and {} episodes as played. {} already played. Not in your Jellyfin library: {} movies, {} shows, {} episodes.",
        stats.movies_marked,
        stats.episodes_marked,
        stats.already_played,
        stats.movies_missing,
        stats.shows_missing,
        stats.episodes_missing
    ))
}

fn apply_movie(
    user_id: &str,
    entry: &Value,
    movies: &[ItemSummary],
    stats: &mut Stats,
    marked: &mut std::collections::HashSet<String>,
) {
    let media = entry
        .get("movie")
        .filter(|value| value.is_object())
        .or_else(|| entry.get("show").filter(|value| value.is_object()));
    let Some(media) = media else {
        stats.movies_missing += 1;
        return;
    };
    let title = media
        .get("title")
        .and_then(Value::as_str)
        .map(normalize_title)
        .unwrap_or_default();
    let year = media
        .get("year")
        .and_then(Value::as_i64)
        .map(|value| value as i32);
    let Some(movie) = find_by_title_year(movies, &title, year) else {
        stats.movies_missing += 1;
        return;
    };
    if mark_played(user_id, &movie, marked, stats) {
        stats.movies_marked += 1;
    }
}

fn apply_show(
    user_id: &str,
    entry: &Value,
    series_list: &[ItemSummary],
    stats: &mut Stats,
    marked: &mut std::collections::HashSet<String>,
) -> Result<(), String> {
    let Some(show) = entry.get("show").filter(|value| value.is_object()) else {
        stats.shows_missing += 1;
        return Ok(());
    };
    let title = show
        .get("title")
        .and_then(Value::as_str)
        .map(normalize_title)
        .unwrap_or_default();
    let year = show
        .get("year")
        .and_then(Value::as_i64)
        .map(|value| value as i32);
    let Some(series) = find_by_title_year(series_list, &title, year) else {
        stats.shows_missing += 1;
        return Ok(());
    };
    let episodes = match series_episodes(user_id, &series.id) {
        Ok(items) => items,
        Err(error) => {
            log(
                crate::bindings::ferrofin::plugin::types::LogLevel::Warn,
                &format!("Could not read episodes of {}: {error}", series.name),
            );
            return Ok(());
        }
    };
    let mut coords: std::collections::HashMap<(i32, i32), ItemSummary> =
        std::collections::HashMap::new();
    for episode in &episodes {
        let source = episode
            .path
            .as_deref()
            .map(str::to_owned)
            .unwrap_or_else(|| episode.name.clone());
        if let Some((season, number)) = parse_episode_coords(&source) {
            coords
                .entry((season, number))
                .or_insert_with(|| episode.clone());
        }
    }
    let mut matched_any = false;
    let Some(seasons) = entry.get("seasons").and_then(Value::as_array) else {
        return Ok(());
    };
    let anime = entry
        .get("anime_type")
        .and_then(Value::as_str)
        .map(|value| !value.eq_ignore_ascii_case("movie"))
        .unwrap_or(false);
    for season in seasons {
        let season_number = season.get("number").and_then(Value::as_i64).unwrap_or(0) as i32;
        let Some(episodes) = season.get("episodes").and_then(Value::as_array) else {
            continue;
        };
        for episode in episodes {
            let (season_coord, number_coord) = tvdb_coords(entry, episode, season_number, anime);
            let id = coords
                .get(&(season_coord, number_coord))
                .or_else(|| coords.get(&(season_number, episode_number(episode))))
                .cloned();
            if let Some(id) = id {
                matched_any = true;
                if mark_played(user_id, &id, marked, stats) {
                    stats.episodes_marked += 1;
                }
            } else {
                stats.episodes_missing += 1;
            }
        }
    }
    if !matched_any && coords.is_empty() {
        stats.shows_missing += 1;
    }
    Ok(())
}

fn series_episodes(user_id: &str, series_id: &str) -> Result<Vec<ItemSummary>, String> {
    let mut episodes = Vec::new();
    for season in library_items(user_id, "Season", Some(series_id))? {
        episodes.extend(library_items(user_id, "Episode", Some(&season.id))?);
    }
    Ok(episodes)
}

fn episode_number(episode: &Value) -> i32 {
    episode.get("number").and_then(Value::as_i64).unwrap_or(0) as i32
}

fn tvdb_coords(entry: &Value, episode: &Value, season_number: i32, anime: bool) -> (i32, i32) {
    if !anime {
        return (season_number, episode_number(episode));
    }
    let tvdb = episode.get("tvdb");
    let tvdb_season = tvdb
        .and_then(|value| value.get("season"))
        .and_then(value_as_i32);
    let tvdb_episode = tvdb
        .and_then(|value| value.get("episode"))
        .and_then(value_as_i32);
    if let (Some(s), Some(e)) = (tvdb_season, tvdb_episode) {
        if s >= 0 && e > 0 {
            return (s, e);
        }
    }
    if season_number == 0 {
        return (0, episode_number(episode));
    }
    let mapped = entry.get("mapped_tvdb_seasons").and_then(Value::as_array);
    if let Some(mapped) = mapped {
        if mapped.len() == 1 {
            if let Some(first) = mapped[0].as_i64() {
                if first > 0 {
                    return (first as i32, episode_number(episode));
                }
            }
        }
    }
    (1, episode_number(episode))
}

fn value_as_i32(value: &Value) -> Option<i32> {
    value.as_i64().map(|number| number as i32).or_else(|| {
        value
            .as_str()
            .and_then(|text| text.trim().parse::<i32>().ok())
    })
}

fn mark_played(
    user_id: &str,
    item: &ItemSummary,
    marked: &mut std::collections::HashSet<String>,
    stats: &mut Stats,
) -> bool {
    if !marked.insert(item.id.clone()) {
        return false;
    }
    if item.played == Some(true) {
        stats.already_played += 1;
        return false;
    }
    let update = UserDataUpdate {
        played: Some(true),
        favorite: None,
        playback_position_ticks: None,
    };
    match host::set_user_data(user_id, &item.id, update) {
        Ok(()) => true,
        Err(error) => {
            log(
                crate::bindings::ferrofin::plugin::types::LogLevel::Warn,
                &format!("Could not mark item {} as played: {error}", item.id),
            );
            false
        }
    }
}

fn find_by_title_year(
    items: &[ItemSummary],
    title: &str,
    year: Option<i32>,
) -> Option<ItemSummary> {
    if title.is_empty() {
        return None;
    }
    let mut title_matches = items
        .iter()
        .filter(|item| normalize_title(&item.name) == title);
    if let Some(year) = year {
        return title_matches
            .clone()
            .find(|item| item.production_year == Some(year))
            .or_else(|| title_matches.next())
            .cloned();
    }
    title_matches.next().cloned()
}

fn normalized_status(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}

fn library_items(
    user_id: &str,
    kind: &str,
    parent_id: Option<&str>,
) -> Result<Vec<ItemSummary>, String> {
    host::query_items(&ItemQuery {
        kinds: vec![kind.to_owned()],
        parent_id: parent_id.map(str::to_owned),
        search_term: None,
        limit: Some(LIBRARY_LIMIT),
        user_id: Some(user_id.to_owned()),
        is_played: None,
        is_favorite: None,
        is_resumable: None,
        genres: Vec::new(),
        sort_by: None,
        sort_descending: false,
        ids: Vec::new(),
    })
}

pub fn run_scheduled() {
    let plugin_config = PluginConfig::load();
    for user in plugin_config.user_configs.iter().filter(|user| {
        user.auto_import && !user.id.is_empty() && config::load_auth(&user.id).is_some()
    }) {
        run_if_due(&user.id, i64::from(user.auto_import_hours.max(1)));
    }
}

pub fn run_for_event(event_name: &str, event_json: &str) {
    if !matches!(event_name, "SessionStarted" | "AuthenticationSucceeded") {
        run_scheduled();
        return;
    }
    let Some(user_id) = event_user_id(event_json) else {
        return;
    };
    let plugin_config = PluginConfig::load();
    let config = plugin_config.user(&user_id).cloned().unwrap_or_default();
    if config.auto_import && config::load_auth(&user_id).is_some() {
        run_if_due(&user_id, i64::from(config.auto_import_hours.max(1)));
    }
}

fn event_user_id(event_json: &str) -> Option<String> {
    let value: Value = serde_json::from_str(event_json).ok()?;
    value
        .get("UserId")
        .or_else(|| value.get("userId"))
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn run_if_due(user_id: &str, auto_import_hours: i64) {
    let state = config::load_import_state(user_id);
    let interval_seconds = auto_import_hours.max(1) * 3600;
    if let Some(last_auto) = state.last_auto_run_at {
        if now_epoch() - last_auto < interval_seconds - 300 {
            return;
        }
    }
    let full = state.full_import_at.is_none();
    match run(user_id, full, false, true) {
        Ok(state) => log(
            crate::bindings::ferrofin::plugin::types::LogLevel::Info,
            &format!(
                "Simkl automatic import for {}: {}",
                user_id,
                state.last_import_summary.unwrap_or_default()
            ),
        ),
        Err(error) => log(
            crate::bindings::ferrofin::plugin::types::LogLevel::Warn,
            &format!("Simkl automatic import for {} failed: {error}", user_id),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tvdb_coordinates_prefer_tvdb_block() {
        let entry = json!({});
        let episode = json!({"number": 5, "tvdb": {"season": 1, "episode": 9}});
        assert_eq!(tvdb_coords(&entry, &episode, 2, true), (1, 9));
    }

    #[test]
    fn tvdb_coordinates_keep_season_zero() {
        let entry = json!({});
        let episode = json!({"number": 3, "tvdb": {"season": 0, "episode": 3}});
        assert_eq!(tvdb_coords(&entry, &episode, 0, true), (0, 3));
    }

    #[test]
    fn title_matching_prefers_year() {
        let items = vec![
            ItemSummary {
                id: "a".to_owned(),
                name: "Dune".to_owned(),
                kind: "Movie".to_owned(),
                path: None,
                parent_id: None,
                run_time_ticks: None,
                genres: Vec::new(),
                premiere_date: None,
                date_created: None,
                community_rating: None,
                production_year: Some(1984),
                is_folder: false,
                played: Some(false),
                is_favorite: None,
                playback_position_ticks: None,
            },
            ItemSummary {
                id: "b".to_owned(),
                name: "Dune".to_owned(),
                kind: "Movie".to_owned(),
                path: None,
                parent_id: None,
                run_time_ticks: None,
                genres: Vec::new(),
                premiere_date: None,
                date_created: None,
                community_rating: None,
                production_year: Some(2021),
                is_folder: false,
                played: Some(false),
                is_favorite: None,
                playback_position_ticks: None,
            },
        ];
        assert_eq!(
            find_by_title_year(&items, "dune", Some(2021)).unwrap().id,
            "b"
        );
    }
    #[test]
    fn event_user_id_reads_session_payload() {
        assert_eq!(event_user_id(r#"{"UserId":"u1"}"#).as_deref(), Some("u1"));
        assert_eq!(event_user_id(r#"{"userId":"u2"}"#).as_deref(), Some("u2"));
        assert_eq!(event_user_id("{}"), None);
    }
    #[test]
    fn activity_cursors_follow_latest_bucket() {
        let state = ImportState::default();
        let activities = json!({
            "tv_shows": {"watching": "2026-01-01T00:00:00Z", "completed": "2026-02-01T00:00:00Z"},
            "anime": {"completed": null},
            "movies": {"watching": "2025-12-01T00:00:00Z"}
        });
        let changed = changed_types(&state, &activities, false);
        assert_eq!(changed, vec!["shows", "movies"]);
        assert_eq!(
            activity_latest(&activities, "tv_shows").as_deref(),
            Some("2026-02-01T00:00:00Z")
        );
        assert_eq!(activity_latest(&activities, "anime"), None);
    }
}
