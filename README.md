# Simkl for Ferrofin

A Ferrofin (Jellyfin-compatible) WASM plugin that scrobbles playback to
[Simkl](https://simkl.com) and imports Simkl watch history into the Ferrofin
library. Ported from
[jellyfin/jellyfin-plugin-simkl](https://github.com/jellyfin/jellyfin-plugin-simkl)
and built on the
[Ferrofin plugin template](https://github.com/mangoleaf/ferrofin-plugin-template).

## Features

- Per-user Simkl accounts connected with Simkl's OAuth2 device flow.
- Scrobbles playback start/progress/stop for movies, TV shows and anime, using
  provider IDs cached during library scans and filename lookup as a fallback.
- Reports progress at Simkl's intervals, saves position on early stop, and
  marks watched when playback stops past Simkl's completion threshold.
- Optional rewatch reporting for Simkl Pro accounts (`allow_rewatch`), with
  automatic fallback when Simkl answers `pro_required`.
- Imports Simkl watch history into Ferrofin's played state:
  - incremental by default (uses Simkl `/sync/activities` cursors and a
    `date_from` window),
  - full history on demand or on the first run,
  - resets state when a different Simkl account is connected,
  - matches movies/shows by title and year, episodes by season/episode
    (including TVDB coordinates for anime), and skips plan-to-watch entries.
- Configurable per-user settings: scrobble movies, scrobble shows, minimum
  runtime, rewatch, scheduled import and interval.
- Automatic imports run opportunistically when the plugin is woken by server
  events (`SessionStarted`, `AuthenticationSucceeded`, `LibraryChanged`,
  `TaskCompleted`), respecting each user's interval.
- Admin settings page with a user selector for managing every Ferrofin user's
  connection, preferences and import actions.
- Manual scrobble route for scripts/integrations:
  `POST /Plugins/{id}/web/scrobble/start?userId={id}&itemId={id}&progress={0-100}`
  (and the deprecated alias `/sync/playback` with progress `0`).

## Build and install

```sh
./build.sh
cp dist/*.wasm {ferrofin_data_dir}/plugins/
```

Restart Ferrofin, then enable **Simkl** under Dashboard → Plugins.

## Configuration

Open the plugin's settings page in the Ferrofin dashboard:

1. Pick the Ferrofin user.
2. Connect their Simkl account through the device-code flow.
3. Adjust scrobbling and import preferences and save.

The plugin's HTTP API lives under `/Plugins/{guid}/web/` and requires an admin
session or the matching user.

## Known differences from the Jellyfin plugin

Some upstream features depend on Jellyfin APIs that Ferrofin's WASM plugin
contract does not expose yet (see [`docs/ferrofin-host-gaps.md`](docs/ferrofin-host-gaps.md)):

- Imported watch dates are not written to Ferrofin items; plays are marked as
  watched without the original Simkl timestamp because `set-user-data` has no
  `playedAt`/last-played field.
- Mirroring manual played/unplayed toggles to Simkl history
  (`WatchedMarks`) is not implemented — there is no user-data-saved event with
  change reason exposed to plugins.
- External links to Simkl on item pages (`SimklExternalUrlProvider`) are not
  available; the contract has no external-URL contribution point.
- Explicit pause reporting is not sent; Ferrofin has no pause-specific event
  and Simkl is updated through start/progress/stop.
- The legacy PIN sign-in flow is not supported; only OAuth2 device login is
  offered.
- The relogin toast reminder for old tokens is not shown; expiry is surfaced
  in the account status instead.
- Automatic imports are event-driven rather than a native timer, because
  plugin tasks are not auto-scheduled by the host.
- Multi-episode files are matched by parsed coordinates rather than
  `IndexNumberEnd` metadata, which the plugin item summary does not include.

## Licensing

The plugin scaffolding follows the Ferrofin template's MIT license; the
vendored `wit/ferrofin-plugin.wit` contract is GPL-3.0-only.
