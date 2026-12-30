use serde_json::{json, Value};

use crate::bindings::ferrofin::plugin::host;
use crate::bindings::ferrofin::plugin::types::{ItemQuery, ItemSummary, UserDataUpdate};
use crate::config::{self, log, ImportState, PluginConfig};
use crate::simkl::{self, ApiError};
use crate::util::{normalize_title, now_epoch, parse_episode_coords};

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

fn run(user_id: &str, full: bool, reset: bool, scheduled: bool) -> Result<ImportState, String> {
    if config::load_auth(user_id).is_none() {
        return Err("Log in to Simkl first".to_owned());
    }
    let mut state = if reset {
        ImportState::default()
    } else {
        config::load_import_state(user_id)
    };
    let started = now_epoch();
    state.last_import_at = Some(started);
    if scheduled {
        state.last_auto_run_at = Some(started);
    }
    config::save_import_state(user_id, &state)?;

    let date_from = if full { None } else { state.synced_at };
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
    if full {
        state.full_import_at = Some(started);
    }
    state.synced_at = Some(started);
    state.cursor_account = config::load_auth(user_id)
        .map(|auth| crate::util::fnv1a_hex(&auth.access_token))
        .unwrap_or_default();
    config::save_import_state(user_id, &state)?;
    Ok(state)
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
    mark_played(user_id, &movie, marked, stats);
    stats.movies_marked += 1;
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
    let episodes = match library_items(user_id, "Episode", Some(&series.id)) {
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
                mark_played(user_id, &id, marked, stats);
                stats.episodes_marked += 1;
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
) {
    if !marked.insert(item.id.clone()) {
        return;
    }
    if item.played == Some(true) {
        stats.already_played += 1;
        return;
    }
    let update = UserDataUpdate {
        played: Some(true),
        favorite: None,
        playback_position_ticks: None,
    };
    match host::set_user_data(user_id, &item.id, update) {
        Ok(()) => {}
        Err(error) => {
            log(
                crate::bindings::ferrofin::plugin::types::LogLevel::Warn,
                &format!("Could not mark item {} as played: {error}", item.id),
            );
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
        let state = config::load_import_state(&user.id);
        let interval_seconds = i64::from(user.auto_import_hours.max(1)) * 3600;
        if let Some(last_auto) = state.last_auto_run_at {
            if now_epoch() - last_auto < interval_seconds - 300 {
                continue;
            }
        }
        let full = state.full_import_at.is_none();
        match run(&user.id, full, false, true) {
            Ok(state) => log(
                crate::bindings::ferrofin::plugin::types::LogLevel::Info,
                &format!(
                    "Simkl automatic import for {}: {}",
                    user.id,
                    state.last_import_summary.unwrap_or_default()
                ),
            ),
            Err(error) => log(
                crate::bindings::ferrofin::plugin::types::LogLevel::Warn,
                &format!("Simkl automatic import for {} failed: {error}", user.id),
            ),
        }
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
}
