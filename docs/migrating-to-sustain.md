# Migrating to Sustain

Sustain does not bundle importers for iTunes, Apple Music, Rhythmbox, or any
other player. You migrate by pointing Sustain at the audio files on disk,
then having an AI agent, or a script of your own, bring over what the scan
cannot recover from the other player's export, through
[`sustain agent`](agent-cli.md).

This document is the contract that import must respect.

## What the scan does

When Sustain scans the library folder and finds a file it has no row for, it
reads the file with `lofty` and populates a new SQLite `tracks` row from the
file's embedded tags and audio properties. Tags are only initial values:
once a row exists, a rescan refreshes technical properties (duration,
bitrate, size, artwork presence) but never replaces the row's metadata,
rating, or history with what the file's tags say. SQLite is the durable
store.

Audio formats supported: MP3, WAV, AIFF (ID3v2), FLAC, Ogg Vorbis, Opus
(Vorbis comments), MP4 / M4A (MP4 atoms). Other formats are skipped.

Fields populated from file tags:

- `title`, `artist`, `album`, `album_artist`, `composer`, `grouping`, `genre`
- `track_number`, `track_total`, `disc_number`, `disc_total`
- `year`, `compilation`, `bpm_hundredths` (the tempo × 100), `musical_key`,
  `comments`, `lyrics`
- `rating` (0–5 stars). It is read from the first ID3 `POPM` frame, in
  its owner's scale, or from the first Vorbis `RATING` or
  `RATING:<owner>` comment, as a percentage or a fraction of five stars,
  or from an MP4 `rate` atom. A rating byte of 0 means unrated.
  `FMPS_RATING` is not read.
- artwork (embedded `CoverFront` picture, or the first picture if none is
  flagged as cover)

Fields populated from audio properties:

- `duration_seconds`, `bitrate_kbps`, `sample_rate_hz`, `channels`

Fields populated from filesystem / scan context:

- `relative_path` (relative to the configured library folder)
- `file_size_bytes`, `file_modified_at_unix`
- `date_added_at_unix` — **set to the scan time, not the original add date**

## What the scan does not recover

These columns exist in the `tracks` table but cannot be reconstructed from
the audio files alone. They default to `0` or `NULL` on a fresh scan:

- `play_count`
- `skip_count`
- `last_played_at_unix`
- `last_skipped_at_unix`
- `date_added_at_unix` — see note above; the scan stamps this to "now", so
  the original add date from the source library is lost unless backfilled

Sidecar artwork files (`folder.jpg`, `cover.png`, etc.) are **not** read.
Only embedded artwork is picked up. If your source library stores artwork
externally, embed it into the tags before the scan or backfill it
afterwards.

## Bringing over the rest

Quit Sustain once the scan is done: the commands that change the library
refuse to run while it is open. Then read Sustain's database, read-only, at:

```
$XDG_DATA_HOME/sustain/library.sqlite
```

(falls back to `~/.local/share/sustain/library.sqlite` if `XDG_DATA_HOME`
is unset; `sustain agent --help` prints the path in use)

```
sqlite3 "file:$HOME/.local/share/sustain/library.sqlite?mode=ro"
```

Never write to the database, and never rewrite the audio files' tags: change
the library only with `sustain agent`, which keeps the database, the file
tags and the files' places together, and checks every change against what
was read. A file's tags are read only when Sustain first adds it, so tags
written by another tool afterwards change nothing in Sustain.

For each track present in both your source library and Sustain's database,
match by `relative_path`. `relative_path` is a BLOB holding the path's raw
bytes (Linux file names need not be UTF-8), so bind it as bytes — in Python,
`os.fsencode(path)` — never as text: a TEXT value never equals a BLOB in
SQLite, so a text-bound lookup matches no row, even for a plain ASCII path.
A source that does not record the same relative paths needs a matcher that
reports ambiguous candidates instead of taking the first one (see the
source-specific guides).

Then write one `sustain agent edit` line per matched track, naming each
field as its column is named, with what you read of it in `expect` and its
new value in `set`:

```
{"id":42,"expect":{"play_count":0,"date_added_at_unix":1765000000},"set":{"play_count":31,"date_added_at_unix":1262304000}}
```

Run the lines with `--dry-run` first, then for real. A large library can be
split over several files; running a file again finds the lines it already
applied done. The fields to bring over:

- `play_count` — total plays from the source
- `skip_count` — total skips from the source (iTunes has this; Rhythmbox does
  not)
- `last_played_at_unix` — Unix epoch seconds, nullable
- `last_skipped_at_unix` — Unix epoch seconds, nullable
- `date_added_at_unix` — Unix epoch seconds; the original add date from the
  source library

These stay in the database: Sustain never writes listening statistics or
the date added to file tags.

Ratings are already picked up by the scan if they live in the file tags. If
your source library stores ratings only in its own database (Rhythmbox does
this; iTunes optionally writes POPM to tags but the library XML is the
canonical store), set `rating` (integer 0–5, 0 meaning unrated) on the
tracks Sustain holds unrated. As for a rating given in Sustain's window,
Sustain also writes it to the file's tags, as a courtesy to other
applications.

A tempo (`bpm_hundredths`) or key (`musical_key`) set this way counts as
typed by the user: analysis never replaces it, and Sustain writes it to the
file's tags. Set one only when the user chose it in the source library;
leave the values the scan read from the files' tags alone, so analysis may
refine them.

## Merging history onto existing rows

When overlaying external history onto a Sustain row, apply per-field rules
rather than blanket-overwriting, and `set` the result:

- `date_added_at_unix` — **min** (oldest wins; recovers the original add date
  that the scan stamped to "now").
- `play_count` — two totals cannot tell how far two histories overlap, so
  choose a rule from what you know and record it: `max(sustain, external)`
  when one history contains the other (for example, Sustain's plays were
  all made after it imported the external count); `sustain + external`
  only when the two histories provably do not overlap. When the overlap is
  unknown, keep Sustain's value and decide by hand; no formula on the
  totals alone is right in general.
- `skip_count` — **max**.
- `last_played_at_unix`, `last_skipped_at_unix` — **max** (most recent wins).
- A field that is absent in the external source must leave Sustain's value
  untouched: leave it out of the line. Do not write `0` or `null` over
  existing data.

## Source-specific guides

Field-by-field specs for individual source libraries:

- [Migrating from Rhythmbox](migrating-from-rhythmbox.md)
- [Migrating from iTunes / Apple Music](migrating-from-itunes.md)

## Playlists

Create playlist folders and playlists with `sustain agent playlist`, last,
once the tracks are matched. A folder line holds what goes in it, folders
and playlists, each playlist with its tracks in order:

```
{"folder":"Decades","items":[{"playlist":"80s","tracks":[12,7,301]},{"folder":"90s","items":[]}]}
{"playlist":"Running","tracks":[44,45]}
```

The output gives the id of each new folder and playlist. Running a file
again creates its items again, so run each once. Smart playlists from other
players don't have a clean mapping to Sustain's rules and are best left to
be recreated by the user inside Sustain: report them.

## Schema reference

The schema is built by the ordered migrations in
`crates/library_store/src/migrations.rs`: the `CREATE TABLE` baseline in
`crates/library_store/src/schema.rs` plus every later migration (several
add, rename, or drop `tracks` columns). Inspect the database you read —
`PRAGMA table_info(tracks);` — rather than relying on documentation or on
the baseline alone. `sustain agent schema` lists every field `edit` sets,
with what it takes.

Relevant tables to read:

- `tracks` — one row per audio file
- `track_playback_options` — a track's volume adjustment, start and stop
  times and "skip when shuffling", for the tracks that have any
- `playlists`, `playlist_entries`, `playlist_folders` — regular playlists
  and their hierarchy
- `smart_playlists`, `smart_playlist_rules` — smart playlists (rule-based
  saved queries)

## Pre-release caveat

Sustain is pre-release, but SQLite schema versioning is active. An import
written today against the current schema may need to be adjusted when the
schema changes between development versions. SQLite changes advance
`PRAGMA user_version` through ordered migrations that preserve existing
libraries; applied migrations are never flattened or rewritten.
