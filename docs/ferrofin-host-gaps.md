# Ferrofin host contract gaps

The Jellyfin Simkl plugin relies on a few server extension points that the
current `ferrofin:plugin@0.5.0` contract does not provide. This file records
them as a proposal for future Ferrofin releases.

## Played timestamp on user data

`set-user-data` accepts only `played`, `favorite` and
`playback-position-ticks`. The Simkl importer can supply the real watch date
for each imported entry; add an optional `last-played-date` (UTC timestamp) to
`UserDataUpdate` so imports preserve history dates.

## User-data change events with a reason

Upstream mirrors manual "mark played"/"mark unplayed" actions back to Simkl
history. Add a domain event (for example `UserDataSaved`) carrying the item,
user, old/new played state and the save reason so a plugin can distinguish
manual toggles from plugin-driven changes.

## Item external URLs

Upstream contributes a Simkl link to the item details page. Add an export such
as `external-urls(item) -> list<external-url>` with a display name and URL.

## Pause event and toast/notification channel

- Emit a `PlaybackPause` event (or expose pause state on progress events) so
  plugins can report pause accurately instead of inferring it from progress.
- Provide a per-user notification/toast mechanism (or web-transform hook) so
  plugins can nudge users to reconnect an expiring account.

## Plugin task scheduling

`tasks()` advertises tasks, but the host does not schedule them automatically.
Either let a `TaskDescriptor` declare a default interval/cron (run by the
host's task scheduler) or expose a timer/`run-task` callback. Until then the
plugin piggybacks periodic imports on server events.

## Episode numbering metadata on item summaries

`ItemSummary` has no `IndexNumber`, `IndexNumberEnd` or parent-index fields.
Plugins must parse episode coordinates from file paths and cannot see
multi-episode ranges. Add optional index fields to the summary.

## Filename content for provider lookup

`ItemSummary.path` is present, so filename fallback works today, but item
details such as `OriginalTitle` or provider-specific original names are not;
adding an original-title field would improve Simkl matching.

## Legacy PIN authentication

The legacy Simkl PIN flow is obsolete upstream and intentionally not ported;
no host change is needed. Only OAuth2 device login is supported.
