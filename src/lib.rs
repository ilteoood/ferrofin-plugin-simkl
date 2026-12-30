//! Simkl scrobbling and watch-history import for Ferrofin.

// WIT's generated ABI functions flatten records into many arguments.
// Keep this allowance scoped to bindings so plugin code still gets the lint.
#[allow(clippy::too_many_arguments)]
mod bindings {
    wit_bindgen::generate!({
        // The vendored contract in this repo. Don't change this path.
        path: "wit",
        world: "plugin",
    });
}
mod api;
mod config;
mod history;
mod oauth;
mod page;
mod scrobble;
mod simkl;
mod util;

use bindings::*;

// The host functions you may call. This is the ENTIRE set — no filesystem,
// no sockets, nothing else exists inside the sandbox.
// `generate!` hoists the record types the world uses (PluginDescriptor,
// TaskDescriptor, ItemSummary, MetadataResult, …) to the bindings module;
// `use bindings::*` imports them here. The rest (HttpRequest, ItemQuery,
// MediaSegment) live under `ferrofin::plugin::types` — import them where you
// use them.

/// Your plugin. Hold any in-memory state on this type's statics (a plugin
/// instance lives for the whole server run). Nothing here is persisted;
/// durable state belongs in the host — your config JSON, or the library.
struct Plugin;

impl Guest for Plugin {
    /// Your plugin's identity. Called once at load. All values come from
    /// `[package.metadata.ferrofin]` in Cargo.toml (via build.rs) — edit them
    /// THERE, so the manifest generator and the runtime can never disagree.
    fn descriptor() -> PluginDescriptor {
        PluginDescriptor {
            id: env!("FERROFIN_PLUGIN_GUID").to_owned(),
            name: env!("FERROFIN_PLUGIN_NAME").to_owned(),
            // The crate version from Cargo.toml — bump it there to release.
            version: env!("CARGO_PKG_VERSION").to_owned(),
            description: env!("FERROFIN_PLUGIN_DESCRIPTION").to_owned(),
        }
    }

    /// The configuration JSON written on first install. The admin edits it in
    /// the dashboard (through your settings page below); you read it back
    /// with `host::get_config()`. Return `{}` if your plugin needs no
    /// configuration.
    fn default_config() -> String {
        r#"{"userConfigs":[]}"#.to_owned()
    }

    /// Dashboard page for account login, scrobbling preferences and history import.
    fn config_pages() -> Vec<ConfigPage> {
        let id = env!("FERROFIN_PLUGIN_GUID");
        let html = page::config_page(id, env!("FERROFIN_PLUGIN_NAME"));
        vec![ConfigPage {
            name: "simkl-config".to_owned(),
            content: html.into_bytes(),
            enable_in_main_menu: false,
        }]
    }

    /// Your plugin's public-egress allowlist — single-sourced from the
    /// `egress = [...]` array in Cargo.toml (visible to anyone auditing
    /// your repo) and ENFORCED by the server: http_fetch to any host not
    /// listed is refused before DNS. Empty = no internet access.
    fn declared_egress() -> Vec<String> {
        env!("FERROFIN_PLUGIN_EGRESS")
            .split(',')
            .filter(|e| !e.is_empty())
            .map(str::to_owned)
            .collect()
    }

    /// Your identity as a NAMED metadata provider (shown in the
    /// dashboard's library fetcher lists). `None` unless your plugin
    /// contributes metadata via `metadata_lookup`.
    fn provider_info() -> Option<ProviderDescriptor> {
        None
    }

    /// The item kinds your plugin ANALYZES ("Movie", "Episode", "Audio",
    /// ...). Return them and the server offers each new matching item to
    /// `scan_media` (once per item, host-tracked) — pull decoded data with
    /// `host::media_info` / `host::extract_audio` / `host::extract_frames`
    /// (the host decodes, your plugin analyzes) and persist results via
    /// `write_media_segments` / `set_state`. Empty = not an analyzer.
    fn scan_targets() -> Vec<String> {
        Vec::new()
    }

    /// Analyzes one offered library item. Never called unless
    /// `scan_targets()` is non-empty. Errors are logged and count toward
    /// your plugin's failure breaker — they never fail the library scan.
    fn scan_media(_item: ItemSummary) -> Result<(), String> {
        Ok(())
    }

    /// Web-file transformations: literal search/replace patches the server
    /// applies to served jellyfin-web files while your plugin is enabled —
    /// how a plugin injects client-side hooks (script tags, function
    /// wrappers). TRUST NOTE: this is JS injection into EVERY user's
    /// browser; most plugins should return an empty vec. `path_pattern` is
    /// an exact path or a Rust regex, not a glob (see `web-transform` in the
    /// WIT).
    fn web_transforms() -> Vec<WebTransform> {
        Vec::new()
    }

    /// Your plugin's own URL space: the server routes
    /// `ANY /Plugins/{your-guid}/web/*` here. Reachable WITHOUT
    /// authentication (assets load via plain <script src> tags) — the
    /// caller's resolved identity is in `request.user_id` /
    /// `request.is_admin` / `request.is_authenticated` (a disabled or
    /// out-of-schedule user arrives as anonymous); gate sensitive
    /// paths yourself. A plugin that serves no routes returns 404. The host
    /// drops some response headers and adds its own (see `plugin-response`
    /// in the WIT).
    fn handle_request(request: PluginRequest) -> PluginResponse {
        api::handle_request(&request)
    }

    /// The background tasks your plugin offers. They appear in the dashboard's
    /// "Scheduled Tasks" page and can be run on demand or on a schedule.
    /// Return an empty vec if your plugin has no tasks.
    fn tasks() -> Vec<TaskDescriptor> {
        vec![TaskDescriptor {
            id: "import-history".to_owned(),
            name: "Import Simkl watch history".to_owned(),
            description: "Marks items watched in Jellyfin from each configured Simkl account."
                .to_owned(),
            category: env!("FERROFIN_PLUGIN_NAME").to_owned(),
        }]
    }

    /// Runs one of the tasks you advertised in `tasks()`. Return `Err(..)` to
    /// have the run recorded as failed (the string is logged).
    fn run_task(task_id: String) -> Result<(), String> {
        match task_id.as_str() {
            "import-history" => {
                history::run_scheduled();
                Ok(())
            }
            other => Err(format!("unknown task `{other}`")),
        }
    }

    /// Called for each server event while your plugin is enabled
    /// (`LibraryChanged`, `PlaybackStart`, `PlaybackStopped`, `SessionStarted`,
    /// `TaskCompleted`, …). `event_json` is the event's payload. Most plugins
    /// ignore most events — keep this fast; a slow handler makes the host drop
    /// events for you. Do nothing here if you don't need events.
    fn on_event(event_name: String, event_json: String) {
        match event_name.as_str() {
            "PlaybackStart" | "PlaybackProgress" | "PlaybackStopped" => {
                scrobble::on_event(&event_name, &event_json);
            }
            "SessionStarted" | "AuthenticationSucceeded" | "LibraryChanged" => {
                history::run_for_event(&event_name, &event_json);
            }
            _ => {}
        }
    }

    /// Remote-artwork candidates for an item still missing artwork after the
    /// built-in providers ran. Empty unless your plugin is an artwork source.
    fn remote_images(_item: ItemSummary) -> Result<Vec<ImageCandidate>, String> {
        // Not an artwork provider.
        Ok(vec![])
    }

    /// Offers metadata for one library item when the scanner refreshes it, as
    /// one of the item kind's remote providers, at your plugin's rank in the
    /// library's metadata-fetcher order (the admin ranks you there only when
    /// `provider_info` returns `Some`; otherwise you run like a provider left
    /// out of the order). Return `Ok(None)` unless your plugin is a metadata
    /// source — that is the common case, and the default here. Local
    /// metadata (NFO, embedded tags) comes first; among the remote providers
    /// the first to supply a field wins it, later ones fill only what is
    /// still empty (studios and tags union), and fields the user locked are
    /// never touched. An `Err` counts as a provider failure: the next scan
    /// asks again.
    fn metadata_lookup(
        item: ItemSummary,
        provider_ids: Vec<(String, String)>,
    ) -> Result<Option<MetadataResult>, String> {
        let ids = provider_ids
            .into_iter()
            .filter(|(key, value)| !key.trim().is_empty() && !value.trim().is_empty())
            .collect();
        config::save_ids(&item.id, &ids)?;
        Ok(None)
    }
}

// Wires `Plugin` up as the component's exports. Keep this as the last line.
bindings::export!(Plugin with_types_in bindings);
