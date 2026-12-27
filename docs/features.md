# Sustain — Features

This document is the canonical reference for what Sustain currently does. It
covers shipped, user-visible behavior only — pending work, open product
questions, and known gaps are tracked in GitHub issues and are **not** listed
here.

Each feature is annotated with a parity tag:

- **iso-iTunes** — direct port of an iTunes 8–12 behavior, intended to feel
  identical to a returning iTunes user waking up from a 15 years coma.
- **iTunes-adjacent** — same idea as iTunes, refined or trimmed for Sustain.
- **Sustain-native** — no direct iTunes analogue; either Linux/GNOME-specific
  integration or a deliberate addition.

Sustain is the source of truth for everything it indexes. SQLite is canonical
once a track is imported; file tags are read only on first import and written
back as a courtesy when the user edits a field. Listening statistics (play
count, skip count, last played, last skipped) live in SQLite only and are
never written to file tags. See `AGENTS.md` for the full persistence policy.

---

## Library management

### Two library modes — *iso-iTunes*
A single tickbox in Settings chooses between:

- **Don't touch my files** *(default)* — Sustain indexes the configured
  library folder in place. Files are never moved, renamed, or copied. A
  readable folder is sufficient for indexing and playback, including
  read-only or hard-link-incompatible roots.
- **Keep my library organized** — Sustain owns the layout. New files are
  copied into `Artist/Album/NN Title.ext`; existing files are reorganized
  in the background. Before enabling the mode and before each managed
  mutation, Sustain behaviorally probes the selected root for the durable
  hard-link and recovery-journal primitives it needs.

Toggling the mode starts or cancels the background organization task. There
is no separate "Consolidate Library" button — turning the tickbox on *is*
the consolidate action.

SQLite remains authoritative in both modes. Courtesy tag mirroring is
published safely per audio file and retained for automatic retry when a
particular target filesystem or permission policy refuses the replacement.
On a filesystem that cannot exchange two names (exFAT, NTFS, network
shares) the tagged copy is renamed over the file. Sustain never falls back
to an in-place tag rewrite.

### Library folder picker — *iso-iTunes*
Settings exposes a folder chooser plus a manual "Scan Library" trigger.
The path is the only library root; tracks outside it are never indexed as
canonical locations under managed mode. A typed path is saved only by
Enter, Scan or the folder chooser, and only if it is a folder; while it is
being typed it changes nothing, so a half-typed path never turns
organization off or marks tracks missing. "Organize my library" works on
the saved folder, and can be used while the entry shows it. Saving a new
folder checks every track against it and reports how many were not found.
A check that could not finish, or reach every track, runs again as Sustain
next starts, and waits while the folder is unreachable or holds none of
the library's tracks, as the empty mountpoint of an unplugged drive would.
Tracks behind a link that leads nowhere are left as they were.

### Background scan — *iTunes-adjacent*
Scan runs off the GTK main thread. SQLite writes are batched and the
database runs in WAL mode. The status pill surfaces the spinner, a Cancel
button, and the final summary. Cancellation is cooperative and skips the
missing-files sweep so the un-walked portion of the library isn't
mis-reported as missing; so does a scan that could not read part of the
folder. Unchanged files on a rescan are detected cheaply via
`mtime + size` rather than re-parsed. A file whose size or mtime changed is
parsed again for its technical properties (duration, bitrate, size,
embedded-artwork presence); its library fields stay as SQLite holds them.
In **Keep my library organized** mode, a scan also repairs MP3 tags it
recognizes as malformed (an invalid timestamp or undecodable text) so other
applications can read them; in **Don't touch my files** mode it never
writes to a file.

Symbolic links in the library folder are followed, so music kept elsewhere
can be linked in. One file is one track, however many names reach it —
links and hard links alike: a file keeps the names the library already
holds it by, so no track changes path; a new file is added where it
actually is, or, if only links reach it, under the first of them. A link
counts only if its name has the same extension as the file it points to
(`song.mp3` to `take.mp3`); a link named otherwise is ignored, like any
file that is not audio, and a track whose link is later turned to a file
of another kind shows as missing. A second link to a folder already scanned, or a link
back to a parent folder, is skipped without counting as a read failure. A
link that leads nowhere does count as one, so tracks behind a link to an
unmounted drive are not reported missing. Edits and tag repairs to a
linked track write the file the link points to; the link itself stays.

### Drag-and-drop import — *iso-iTunes*
Dragging files or folders from Files (or any GNOME-compatible source) onto
the Music view imports them into the library. Folders are walked
recursively for supported audio formats. The drop zone shows an active
state while a drag is hovered.

Behavior follows the active library mode:

- **Keep my library organized** — files are copied into the managed
  `Artist/Album/NN Title.ext` layout, skipping any file byte-identical to
  one already in the library, so re-dropping an unchanged file doesn't
  ingest it twice. The comparison covers the whole file, tags included: a
  copy whose tags differ (for example, after editing the managed copy's
  metadata) is imported again.
- **Don't touch my files** — files are indexed in place. A file that
  lives outside the configured library folder is left out, since
  reference mode never moves or copies, unless the library folder links
  to it; it is then indexed under the linked name, as a scan would.

Dropped links are followed in both modes, under the same extension rule
as a scan; in **Keep my library organized** mode the file a link points to is
what gets copied in.

Drops while another library task (scan, import, or organize) is running
are rejected by the runtime rather than racing. Managed copies report
completed/total progress in the status pill. Cancelling keeps files that have
already finished copying and records those completed tracks in the library.

An import skips a file it cannot bring in (unreadable, tags it cannot read,
a copy that fails, outside the library folder in reference mode) and carries
on with the rest; only a failure of the library itself, such as its database
refusing a write, stops it. At the end, the status pill counts the files left
out and offers a **Details…** button, which opens a list of each one with
its folder and the reason, so they can be found and fixed. The list opens
only when asked for. *Sustain-native*

### Hard-link move primitive — *Sustain-native*
Managed-mode organization uses a same-filesystem metadata move: retain an
open source descriptor, resolve destination directories through retained
no-symlink directory handles, hard-link that exact file to the destination,
then unlink the source through a verified handoff. It refuses to
overwrite an existing destination and fails (rather than copy/deleting)
on cross-device moves. This is safe on ext4, XFS, Btrfs, and ZFS; it
fails clean on SMB/FUSE/exFAT and other filesystems that don't support
hard links. Sustain probes the selected root before managed mutations and
keeps the user's organized-mode preference intact if a later remount stops
satisfying the contract. The probe reduces avoidable failures but cannot
prove crash durability, so organized libraries should use normal local
Linux filesystems.

### Recovery journal — *Sustain-native*
Managed reorganization writes a small journal at the library root before
moving files, with hidden hard-link recovery handles for the exact files being
moved. On the next startup Sustain reconciles the journal so a
crash mid-batch can't desync SQLite from the filesystem. Reconciliation
runs unconditionally during library-service initialization, before any
tracks reach the UI, so before the first frame is drawn every move of an
interrupted batch is either completed or undone, according to how far it
got, and SQLite agrees with the files on disk.

### Supported audio formats — *iso-iTunes*
Scans and imports recognize MP3, FLAC, Ogg Vorbis (`.ogg`, `.oga`),
Opus, the MP4 family (`.m4a`, `.m4b`, `.mp4`), WAV (`.wav`), and AIFF
(`.aif`, `.aiff`, and AIFF-C `.aifc`). Files with other extensions are
skipped silently during library walks.

### Duplicate detection on managed import — *iTunes-adjacent*
When adding external files in managed mode, Sustain skips files whose
bytes are identical to a file already in the library (a whole-file hash,
with file size as a cheap pre-filter); nothing about the hash is stored.
A track's identity in the library is its relative path, not its content.
Plain in-place scans do **not** hash file contents.

### Path-affecting metadata edits — *iso-iTunes*
Editing artist, album artist, composer, album, title, track number, disc
number, disc total, or compilation status while managed mode is active
re-plans the managed path and moves the file accordingly. iTunes did the
same on its managed library. After an organized-mode move or deletion,
Sustain removes empty ancestor folders below the library root. It never
removes the root itself, follows symlinks out of the library, or removes a
folder that still contains sidecars, artwork, or hidden files.

### Missing files stay visible — *iso-iTunes*
When a file recorded in the library disappears from disk, the row stays
in the table with a warning marker. The row is not silently dropped on
the next rescan. Activating a missing row opens a **Locate Missing Track**
chooser. Picking a replacement preserves the existing library identity,
including playlist membership, rating, metadata, and listening statistics.
Reference mode accepts replacements inside the configured library folder;
managed mode copies external replacements into its canonical owned layout.

A folder that was moved or renamed takes all its tracks with it. Once one
of them is located, Sustain looks for the other missing tracks that were
under the old folder: those whose file sits at the same place under the new
one, and belongs to no other row, are counted, and Sustain offers to locate
them all at once (*Sustain-native*). Each keeps its row as if located by
hand. A file that was also renamed is not guessed at; its track is still
located one at a time.

Track identity is keyed to a file's path inside the library, so moving or
renaming a file outside Sustain — in a file manager, or with a tagger that
rewrites filenames — makes the next scan treat the new path as a new track
while the original row stays visible as missing, retaining its rating,
playlist membership, and listening statistics. To re-attach it, first remove
the extra row the scan added for the new path with **Remove from Library**,
which leaves the file on disk. Then use **Locate Missing Track** on the
missing row and pick the moved file. A file can belong to only one row, so
locating it while the extra row still holds it is refused. Anything recorded
on the extra row in the meantime goes with that row.

### Create a FLAC or MP3 version — *iso-iTunes*
The row context menu's **Create FLAC Version** (or **Create MP3 Version**)
converts the selected tracks into the format chosen in the **Encoding**
Settings tab: FLAC, MP3 256 kbps, or MP3 320 kbps. It is offered for
tracks whose file is present and not in that format already, so a WAV or
AIFF can be replaced by a FLAC. A FLAC version is 16-bit, like a CD: a
deeper source is dithered down to 16 bits at its own sample rate, and a
24-bit FLAC is offered a FLAC version for that reason. The original stays
in the library. The new
version is a new track that inherits everything the library knows of the
original: its metadata, rating, play and skip counts, the dates it was added
and last played, its synced lyrics and its artwork. It also takes the
original's place in every playlist that lists it. Delete the original
afterwards, or keep both and merge them later in **Duplicates**, where
merging adds their play counts together.

The new file goes next to the original in a library of files referenced in
place (`Song.wav` → `Song.flac`, or `Song 2.flac` when that name is taken),
and where the library files it in a managed one. Like a CD rip, each track
is encoded to an unpublished staging file, tagged and verified, then
published without overwriting anything and committed as its library row in
one step, so an interrupted conversion leaves neither a stray file nor a
half-made track. Progress shows in the status pill and can be cancelled
there; tracks converted before a cancellation or a failure stay converted.
MP3 versions carry no gapless-playback header.

### Replace low-bitrate audio from YouTube — *Sustain-native*
For a present track at or below 192 kbps, the row context menu exposes
**Retrieve… → Audio from YouTube**. Paste one YouTube video URL and Sustain
asks the separately-installed `yt-dlp` and FFmpeg tools for the best available
audio. Before publishing anything, Sustain rejects unsupported output,
material duration mismatches, unknown or junk-level bitrate, and downloads
worse than the current file. A successful swap preserves the track's SQLite
identity, editable metadata, rating, listening statistics, and playlist
membership; the previous file moves to the system trash only after the new
file and SQLite row are durable.

This optional integration is available in the Debian package when `yt-dlp`
and FFmpeg are installed. It is not available inside the current Flatpak
sandbox, which cannot execute host-installed tools.

---

## Views

Sustain has a single navigation surface: a sidebar to the left of the
main content. The sidebar's LIBRARY section lists **Music**,
**Artists**, **Duplicates**, **Statistics**, and **History**; the PLAYLISTS section lists every playlist, smart
playlist, and folder. Clicking any entry swaps the right-hand content.
There is no separate horizontal mode switcher.

### Music — *iso-iTunes*
The default entry under LIBRARY, and the landing page for a fresh
session. A dense, full-width track table with multi-select, inline
rating editing, column sorting, customizable columns, and a row
context menu.

### View As — *iTunes-adjacent*
Music shows the library, Artists the selected artist's tracks, and a
playlist, smart playlist or folder its tracks, as a list, a track table,
as albums, or as a carousel. **View as list**, **View as albums** and
**View as carousel** in the main menu choose between them;
`Ctrl+1` and `Ctrl+2` open Music as a list and as albums. Music and
Artists each remember their choice across launches, and the playlists
one choice they all share. Views that show no such set of tracks, such
as Duplicates, Statistics, History and devices, hide the menu items.

### Carousel — *iTunes-adjacent*
Sustain's take on the Cover Flow view of iTunes 8 to 10. Shown as a
carousel, Music, an artist or a playlist keeps its track table and
shows above it, behind a divider that resizes it, a strip of its albums'
covers: the centre one faces forward, standing out ahead of the others,
with its title and artist below it over the reflections, and the others
stand turned in two stacks either side, reflected on the floor. The strip follows the table's sort and search, a cover for
each run of consecutive rows from one album: an album the sort scatters
shows once per run, so stepping through the rows never moves the strip
by more than one cover. Clicking a cover, the
slider, the scroll wheel, and the arrow keys, Page Up, Page Down, Home
and End on the strip flip through the albums, each selecting its
album's first row in the table; selecting a row brings its album to the
centre. Double-clicking a cover flips to it and plays its whole album,
every row of it in the table; right-clicking a cover offers the album's
menu, as a tile of the Albums grid does. The stage follows the light or
dark appearance.

### Music as albums — *iTunes-adjacent*
Music shown as albums is a full-width album-cover grid. Tiles group by album title and album artist (the track artist when no
album artist is set; compilations without one share a bucket), so two
releases with the same title and artist share a tile, which shows the
first year any of its tracks carries. Clicking a tile opens its detail
panel below the row, whose Play and Shuffle buttons play the album in
isolation; a track there plays from that track. Clicking the open album's
tile again closes it, leaving the plain grid. Double-clicking a tile,
or pressing Enter on it, opens the album and plays it; right-clicking it
offers Play, Shuffle,
and, while a track plays, Play Next and Add to Queue for the whole
album, then **Album Info**, which opens Song Info for all its tracks to
edit them together. The search shows an album when
each of its words is in the album's title, artist or year, and when it
finds one of the album's songs, as it would in the list: searching a
song's title shows the album it is on.

### Selecting tracks in albums — *iTunes-adjacent*
The open album's tracks, and those of the Artists view's albums, can be
selected as a list's rows are: a click selects a track, Ctrl-click adds
or removes one, Shift-click selects the tracks from the last one clicked,
across both columns and, in the Artists view, across the artist's albums.
Up and Down move the selection to the track before or after, and extend
it with Shift. A selected track is faintly outlined in the colour of the
album's text rather than filled with the accent colour. Right-clicking a
selected track opens the track menu for the selection, and a track
outside it for that track alone; Song Info (`Ctrl+I`), Show in Folder,
Select All and Select None act on the selection. Escape, a click beside
the tracks, playing a track (a double-click leaves none selected), and
opening another album or artist select no track.

### Playlists as albums — *iTunes-adjacent*
A playlist, smart playlist or folder shown as albums keeps its header
and shows, below it, the same album-cover grid, grouping only the
tracks the list holds: an album appears with just the list's tracks
from it. The header's Play and Shuffle still play the list in its own
order. The search narrows the list's tracks as it does the table, by
any track field, and the grid groups the tracks that remain.

### Artists — *iso-iTunes*
The Artists entry under LIBRARY lists the library's artists on the left,
each beside the cover of their latest album, filed the way the Albums
grid files albums: compilations without an album artist come together
under Various Artists. The right side stays empty until an artist is
selected, then shows the artist's name, Play and Shuffle buttons and
what their albums hold, above each of their albums, oldest first: the
cover beside its title, year, Play and Shuffle buttons, and its tracks,
in one column, or in two when the window is wide enough for both. Each
album is tinted in its cover's colours, as the Albums view's open album
is. The albums scroll under the artist's frosted header, which sits below
the top bar, and the artists under the top bar. Dragging the line between the two
sides widens the artist list, whose width the next launch restores. A
track plays from that track on through the artist's albums.
Double-clicking an artist, or pressing Enter on it, plays their albums;
right-clicking it offers Play, Shuffle and, while a track plays, Play
Next and Add to Queue. Right-clicking an album's cover offers the album's
menu, Album Info included, as in the Albums grid. The search filters artists the way it filters
the Albums grid: searching an artist's name shows all their albums,
searching an album's title or year, or one of its songs, shows only
that album. Shown as a
list, the selected artist's page holds a track table of the songs of
those albums instead, in the albums' order, under the same header: it
shows the Music table's columns, and a song plays from there on through
the table's order. Settings can hide the entry.

### Duplicates — *iTunes-adjacent*
The Duplicates entry under LIBRARY runs a deferred, off-thread scan and
shows only candidate groups. Tracks are compared by main artist and
title, so copies tagged by different sources still meet. Matching ignores
case, diacritics, spacing and punctuation. It looks only at the first
credited artist, before a comma, "&", "feat.", "ft.", "vs." or "x", and
drops a leading "The". From the title it drops guest credits, a leftover
track number ("08-") and an "Original Mix", "Original Version" or
"Album Version" label; "Title - Remix" reads like "Title (Remix)". Other
remix and edit names still count, so an extended mix and a radio edit stay
apart. Loose matching still keeps apart two tracks whose durations differ
by more than 30%, or where only one is marked live (the word "live" in its
title or album). A **Strict matching** toggle also
requires the same album and a duration within two seconds; two tracks
that both lack a duration pass that check. Groups stay adjacent and
visually banded.

When both tracks of a candidate pair carry an analysed waveform, the scan
also compares their audio — *Sustain-native*. It aligns the two
loudness and band envelopes while allowing for encoder padding, trailing
silence and a slightly different clock. A pair whose audio is clearly
another performance, or another edit of the same recording (an extended
mix, a radio edit), is no longer suggested, even though artist and title
match. Pairs without waveforms (audio analysis off, tracks over fifteen
minutes) keep their tag-only suggestion. Verdicts are remembered across
scans until either track is analysed again.

Selecting two or more rows in Songs or Duplicates exposes **Consolidate
to single track**. Double-clicking a Duplicates row plays it normally,
so candidate versions can be compared by ear first. The dialog lays the
duplicates out as one column per track, headed by that track's identity
and path. Every survivor decision below is a self-labelling box — the
field name in bold over its value — that draws an accent border when it
holds the value that will be kept, so the window shows at a glance what
is preserved from what. The audio file (codec, bitrate, duration, size),
artwork, rating, and each editable metadata field are all selectable
this way. The audio file defaults to the highest quality (highest
bitrate, lossless breaking a tie) but stays overridable, so a 16-bit
FLAC can be kept over a larger 24-bit one; metadata fields default to a
cherry-pick of populated values, with the oldest populated year
preferred and the compilation flag taken from an original release when
one is in the group (a "not a compilation" value first, then an unset
flag, and "compilation" only when no copy says otherwise); the rating defaults to the highest available; and a per-column
"Track N" button takes every tag and the rating from one track at once.
Embedded artwork is previewed asynchronously and
presets the highest-resolution available image. Play count, skips, and
date added are not choices — counts are summed and the oldest date is
kept — so they appear as plain non-selectable cells; last-played and
last-skipped keep their most recent values. Playlist membership is
rewritten in place while preserving order and collapsing consecutive
repetitions introduced by the merge.

If any selected file is missing from disk — even one whose row was never
flagged because it was never played — the dialog refuses to open and
explains which track to restore or remove first, rather than stranding
the merge in a half-written state. Before deleting any duplicate
pathname, Sustain writes and verifies a staged survivor, keeps
hard-linked recovery copies, commits SQLite and playlist rewrites
atomically, and crosses the durable database barrier. An interrupted
merge is recovered before library hydration on the next launch. The view
is transient: it is never restored or scanned at startup, so it does not
affect cold-start time.

**Merge Verified Duplicates…** in the Duplicates header — *Sustain-native*
— offers the groups whose audio shows every pair of copies to be the
same recording. Groups that only the tags suggest are left for manual
review. A preview lists each group with the file it keeps (codec,
bitrate, duration, size and path), how many copies it removes, and the
value it keeps for every editable metadata field the copies disagree on;
the rating and artwork follow the stated rule (highest rating,
highest-resolution artwork) and are not itemised. Any group can be
unchecked, and one confirmation starts the batch. Each group merges
exactly like **Consolidate to single track** with its preset choices:
best audio, highest rating, highest-resolution artwork, cherry-picked
metadata, summed counts. Before each merge Sustain re-reads the tracks
and compares their current waveforms again. A group whose tracks were
edited, re-rated or replaced since the preview, or whose audio no longer
verifies, is left alone; a play in the meantime does not count as a
change. The batch runs in the background, one journaled merge at a time;
**Cancel** stops it before the next merge. The final notification
reports how many groups merged and how many tracks they removed, then
counts the groups left alone by reason (changed since the preview, no
longer verified, failed, cancelled).

### Statistics — *Sustain-native*
The Statistics entry under LIBRARY opens a single scrollable page of
whole-library diagnostic charts coloured from the system accent colour.
A row of headline figures opens it — tracks, total library duration,
size on disk, and total plays — its tiles reflowing onto fewer per line in a
narrow window. Large figures are shown whole with their thousands
grouped; the small fractional weights of multi-genre tracks keep a
tenth, so a real contribution never reads as zero:

- **Genre distribution** — a donut of the share of tracks per genre, each
  slice its own hue, rotated from the accent around the colour wheel (the largest dozen
  genres individually, the long tail folded into one *Other* bar;
  untagged tracks counted as *Unknown*). Slash-delimited tags such as
  `House/Deep` are split into equal fractional contributions so each
  component genre is represented without double-counting the track.
  Spellings that differ only in case (`Deep House`, `Deep house`) are one
  genre, shown under the spelling most tracks use.
- **Quality distribution** — a donut of the share of tracks per bitrate
  range (≤ 128, 129–255, 256–320, > 320 kbps), a hue per range, the best
  range in the accent's own hue.
- **Most played genres** — ranked bars of the top five by total play
  count, a hue per genre, using the same fractional genre split as the
  distribution chart.
- **Most liked genres** — ranked bars of the top five by total rating
  points across rated tracks, a hue per genre, so broad library support carries weight instead
  of letting marginal genres dominate; slash-delimited genres split rating
  points without lowering the per-genre average, and zero-star tracks are
  excluded per the rating-as-exclusion convention.
- **Release years** — track counts per release decade; a year before
  recorded sound (1860) is a mistyped tag and counts as *Unknown*.
- **Year added** — track counts per calendar year a track entered the
  library.

Both histograms stack each column by genre in the genre donut's own
colours — largest genre at the foot, the folded *Other* tail on top — so
how the library's genres shift across decades and years reads straight
off the chart; hovering a column lists its genres with their counts and
shares.

Every figure comes from SQLite (the authoritative library copy); no file
tags are re-read at view time. The page is computed lazily — only when it
is shown, and refreshed when it is on screen and the library changes — so
it never affects cold start.

### History — *iTunes-adjacent*
The last entry under LIBRARY lists every play, latest first, in a normal
song table whose first column, **Date Played**, tells when each one
happened. A song played five times is listed five times. Its rows play,
rate, edit and open their menu like any other track list's, and Play
starts the list from its top. The status pill sums the listed plays.

Sustain logs every play and every skip the moment it counts them —
when the play or skip count goes up — together with the song's title,
artists, album and duration as they were then. A song removed from the
library therefore stays in the history, shown with what was logged of
it; merging duplicates moves the merged copy's plays to the track that
remains. The log starts with the version that ships it: plays counted
before cannot be rebuilt. Skips are logged but not listed.

While History is shown, the main menu offers:

- **Clear History** hides the listed plays. They are not deleted:
  they stay in the log.
- **Purge History…** deletes the whole log, cleared plays included,
  after a confirmation.

### Playlists — *iso-iTunes*
Selecting any row under the PLAYLISTS section opens that playlist's
track table to the right of the sidebar, with a header strip
summarising the playlist.

### Playlist position column — *iTunes-adjacent*
In regular playlists (List view), the fixed leading **#** column displays
each song's one-based saved position in the playlist alongside the playing,
missing and skipped-when-shuffling indicators, sizing cleanly to the
playlist's length at the active song list size. Each song retains its saved slot when sorted
by another column or filtered by search; clicking **#** ascending returns to
manual play order and re-enables drag-and-drop reordering, while clicking it
again reverses the order and disables reordering. Smart playlists, folders
and non-playlist tables keep the compact icon-only leading column, and the
album **Track #** metadata column remains independent.

### Play from the sidebar — *iso-iTunes*
Double-clicking Music, Artists, a playlist, a smart playlist or
a folder in the sidebar, or pressing Enter on it, opens it and plays
what it shows from the start, in order: on Music as albums, the first
album; on
Artists, the selected artist, or else the first one. Right-clicking
a playlist, smart playlist or folder offers Play and Shuffle and, while a
track plays, Play Next and Add to Queue. They act on the whole entry in
its own order, whatever entry is open and whatever the search filters,
and a smart playlist's tracks are the ones its rules select at that
moment. Right-clicking Music or Artists offers **Play**, which
does what the double-click does, and **Shuffle**, which shuffles the
whole library, as Music lists it, from a random song without leaving the
entry that is open.

### Show sidebar — *Sustain-native*
**Show sidebar** in the main menu, or `Ctrl+Shift+L`, slides the sidebar
in and out; the menu shows it checked while the sidebar is shown.
Collapsed, Music occupies the full window width. The
collapsed state is persisted across launches. While the sidebar is collapsed there is no in-app switcher
for the LIBRARY entries — bring the sidebar back to change view (actions
such as **Show Album** still switch views). Dragging the divider resizes
the sidebar, and the width is kept across launches.

### Collapsible playlists section — *iTunes-adjacent*
The PLAYLISTS header is a disclosure row: it carries a caret (▾ open,
▸ folded) and the whole row is the toggle. Clicking it folds the
section, hiding its rows. With the header focused, **Left** folds it and
**Right** unfolds it. The fold state is persisted across launches. The
LIBRARY heading is static. Settings can hide the Artists,
Duplicates, Statistics and History entries.

### Sidebar counts — *Sustain-native*
Music and every playlist, smart playlist and folder show how many songs
they hold at the right of their row, as their view lists them: a folder
counts each song of its lists once. Artists shows how many artists the
Artists view lists. The counts follow the library as it changes.
Settings can turn them off.

### Selection persistence — *Sustain-native*
The sidebar's active row (Music, Artists, Statistics, or a specific
playlist), how Music is shown, its
collapsed state, and the fold state of the PLAYLISTS section are restored
on next launch. Transient views such as Duplicates,
History, and connected devices are deliberately not restored.

### Window size — *iso-iTunes*
The main window reopens at the size it had when it was closed, and maximized
if it was maximized; un-maximizing it returns to the last un-maximized size.

---

## Playlists

### Checked songs — *iso-iTunes*

Turn on **Show song checkboxes** in Settings → Views to show a checkbox
beside each song in Songs, Artists and playlists. All songs start checked.
Click a selected song’s checkbox to change the whole selection. The choice
follows the song throughout the library. Unchecked songs stay dimmed even
when you hide the checkboxes.

Automatic playback and shuffle skip unchecked songs. You can still play
one directly or add it to Up Next. For a session with a pause after each
song, turn repeat off, select the playlist’s songs and uncheck them, then
start each song by hand. The **Checked** smart playlist rule finds either
checked or unchecked songs.

### Regular playlists — *iso-iTunes*
Named, ordered, user-curated track lists. Duplicates are allowed. Tracks
can be reordered within a playlist by drag, individually removed via
context menu, and added from any view by drag or context-menu.
Deleting a playlist does not remove its tracks from the library.

### Duplicating playlists — *iso-iTunes*
Right-click a regular or smart playlist and choose **Duplicate** to create
an independent copy in the same folder. A regular copy keeps the song order.
A smart copy keeps the rules and updates as the library changes.

### Playlist folders — *iso-iTunes*
Playlists and folders can be nested inside folders. Sidebar drag-and-drop
moves entries between folders. Every sidebar playlist, smart playlist, and
folder has a right-click **Rename** (inline) and **Delete**, which asks
for confirmation; the `Delete` key on the selected row does the same.
Deleting a folder removes every playlist, smart playlist, and folder
inside it, while the tracks stay in the library. A single click
on the name of the **already-selected** row also renames it, as a click on
a selected song's cell edits it; a double-click still plays. A new
playlist or folder opens on its name, ready to type. The folders left
folded shut open folded at the next launch.

Selecting a folder lists the tracks of every playlist and smart playlist
nested in it, subfolders included, in sidebar order; a track held by
several of them appears once, where it first appears. The folder's Play
and Shuffle buttons play that list.

### Smart playlists — *iso-iTunes*
Rule-based saved queries with iTunes-style operators: `is`,
`contains`, `starts with`, `is in the last N days`, numeric comparisons,
rating comparisons, `is empty` / `is present` for text and numeric
tag fields, and a `File` field whose `is missing` / `is present`
operators match on whether the track's file was last found on disk.
Fields cover the usual tag/metadata set, Comments included, plus BPM
and Music Key for tempo- and harmony-aware rules. A Comments rule reads
every line of the comments. The boolean Lyrics field
matches tracks with non-blank plain lyrics; optional synced lines enrich
display but do not independently make a track match. Match mode is
`Match all` / `Match any`. An optional limit picks the top N by
`Most Often Played`, `Random`, etc. Smart playlists are re-evaluated
live on every query.

A shown smart playlist also keeps up with the clock: when a track leaves
an `is in the last N days` window (or enters an `is not in the last N
days` one) just because time passed, the view updates at that moment,
keeping the user's place in the table. The moment follows the wall clock,
so it holds across suspend. Setting the system clock, or changing the
local time zone that `is before` / `is after` read dates in, re-evaluates
the view at once. Only a smart playlist with such a date rule is
re-evaluated this way; a `Random` limit on it picks again each time.

Date rules `is before` / `is after` name a calendar day. A track's date
is read in the local time zone, the same way the library displays its
dates, and the rule compares the day it falls on: "Date Added is before
2024-01-01" matches tracks the library shows as added on December 31 or
earlier, and "is after 2024-01-01" those it shows as added on January 2
or later. When the local time zone changes while Sustain runs, the dates
the track tables show and the Statistics page's years follow it at once,
just as the rules do. An open dialog is left as it is by a zone change
alone.

### Default smart playlists — *iso-iTunes* / *Sustain-native*
A freshly created library is seeded with five iTunes-style starter
smart playlists — **Recently Added**, **Recently Played**,
**Top 25 Most Played**, **4+ Stars**, **Unplayed** — plus two
Sustain-native additions, **Missing Tags** and **Missing Files**.
Missing Tags is a match-any list of tracks lacking any of album, artist,
genre, or year, or that are still unrated, so it doubles as the working
queue for library backfill and consolidation. Missing Files lists the
tracks whose file the last access could not find on disk — the working
set for relocating or pruning broken links. All seven are seeded once at
library creation and not re-seeded afterwards, so the user is free to
delete or edit them.

### Smart playlist editor — *iso-iTunes*
A dedicated editor dialog mirrors the iTunes 11 layout: match mode at
the top, one row per rule with field/operator/value widgets, a limit
section, and OK/Cancel. Opening a smart playlist and saving it keeps
every rule and limit the user did not change exactly as stored, even a
value outside the range its control can show.

### Playlist header — *iTunes-adjacent*
The playlist view draws a header strip above the track table, sized by
its cover. The strip shows the selected
playlist's name as a heading next to Play and Shuffle buttons that match the
album-detail header's behaviour, with a muted second line summarising
the visible set as `N songs, X hours/minutes/days`. Search filtering
updates the summary so the count always matches what's drawn below.
An empty playlist, or one whose tracks the search filters out entirely,
keeps its header with a zero summary. A folder gets the same header over
the combined tracks of its nested lists.

A large cover leads the header, as far from the strip's top and bottom as
from its leading edge. By default it is the artwork of the album most
of the list's tracks come from, counting every track of the list whatever
the search shows, and only tracks that carry artwork; among albums with as
many tracks, the one met first in the list wins. Clicking the cover offers
**Choose Picture…**, which shows an image of the user's choosing instead,
kept in the library, and, once a picture is set, **Use Album Artwork**,
which returns to the album cover. Playlists, smart playlists and folders
each keep their own picture; deleting a list deletes its picture.

### Per-playlist analysis & online retrieval — *Sustain-native*
Right-clicking a playlist or smart playlist exposes two submenus —
**Analyze** (BPM / Key / Audio / All) and **Retrieve** (Lyrics /
Tags / Artwork / All) — that run the chosen capability against that
playlist's track set without waiting for the background sweep to
reach them. Useful for dedicated mix-set playlists destined for
Pioneer PDB export (the audio pass costs a lot of decode time on long
mixes, so most users keep the global audio-analysis toggle off and
trigger it per playlist) or for one-shot "fetch lyrics on this 'Sing me'
playlist" runs.

The two submenus gate their entries differently. **Analyze** entries
go insensitive when the matching global toggle is on — the background
sweep already covers those tracks and re-running a finished,
deterministic analysis is pointless. **Retrieve** is instead a *force*
path: its entries stay available regardless of the toggle and grey out
only while a retrieval run is actually in flight, so a manual retrieval
can re-contact tracks a previous pass left empty (a provider that had
nothing months ago may have it now). The scheduler's missing-only guard
still skips tracks that already carry the data, so a forced run only
touches the gaps and never overwrites. The **All** entry submits the
full mask; per-scheduler inflight dedup keeps a bundled request from
doing duplicate work. Folders don't expose the submenus: they don't
carry tracks of their own.

### Per-track analysis & online retrieval — *Sustain-native*
The same **Analyze** and **Retrieve** submenus appear on the track
context menu (Music view and the playlist track table), so the user can
target the currently-selected tracks instead of a whole playlist.
Naming, menu shape, and gating semantics match the per-playlist version
exactly — an individual Analyze capability greys out while its
background toggle is on (Analyze → All stays available), and Retrieve
greys out only while a run is in flight.

**Analyze** filters the input through the library store before
dispatching, so a re-run on tracks that already have the requested
analysis is a no-op; the user sees a distinct "All N tracks already
have X — nothing to queue." notification instead of "Queued N tracks",
so a no-op click is never silent. **Retrieve** skips that pre-filter on
purpose — it forces a fresh attempt and leans on the scheduler's
missing-only guard to skip tracks that already have the data — so it
always reports the queued run.

---

## Playback

### Transport controls — *iso-iTunes*
Previous, Play/Pause, and Next buttons live in the integrated top bar.
Spacebar toggles play/pause (focus-aware: it does not intercept while a
text entry has focus). `Ctrl+Left` and `Ctrl+Right` provide the matching
previous / next keyboard controls and likewise yield to text editing.

### Volume slider — *iso-iTunes*
A volume slider in the top bar persists its value to `settings.toml`,
debounced so a drag doesn't thrash the disk. The slider "magnetizes" to
100% above the 90% threshold so you cannot accidentally have rounding 
errors that would bother for audiophiles.

### Now Playing display — *iso-iTunes*
The center of the top bar shows the current track's artwork, title,
artist/album, elapsed and remaining time, and a seekable progress bar.
The artwork's dominant color tints the tile background. Overflowing
title and artist/album lines marquee-scroll, each at a slightly
different rate so the two never crawl in lockstep. When the track
carries lyrics, a small rounded vintage-LCD **Lyrics** chip sits inline
just after the title; while it is shown the title holds still and fades
out at its right edge instead of scrolling, so the chip stays pinned to
the title rather than chasing a moving target. Clicking on the artwork
opens a centered, round-cornered artwork overlay; clicking the
**Lyrics** chip opens that same overlay directly on a read-only lyrics
face. Inside the overlay the artwork and lyrics faces cross-fade into
each other when both are available, and the lyrics are set large,
light, and centered. Both overlay colours come from the artwork: the
dominant tone tints the surface and the artwork's secondary accent
colours the lyrics, so they read as part of the cover instead of flat
black-on-dark. The overlay has no close button:
clicking anywhere outside it (or pressing **Escape**) dismisses it,
while clicks inside flip between the artwork and lyrics faces. Optional
synced lyrics enrich the displayed text, while plain lyrics remain the
source of truth for whether the lyrics surface appears.

### Seek bar — *iso-iTunes*
Click or drag on the progress bar to seek. The clickable hit area
extends above the visual bar so the target isn't a one-pixel hairline.

### Now Playing waveform — *Sustain-native*
An opt-in View preference ("Show the waveform in Now Playing") replaces
the progress bar with the playing track's waveform once audio analysis
has measured it. The played bars use the cover's strongest colour,
adjusted for visibility in light and dark themes. Colours are grouped by
hue, so a small red motif on a white cover gives red. If the cover is
missing or its accent is nearly grey, the played bars use the desktop
accent. The remaining bars stay neutral grey. The waveform
seeks exactly like the progress bar, appears as soon as the track's
analysis lands, and falls back to the plain bar for tracks without one.
The bars follow loudness in decibels, every track's peak at full height,
spread over the track's own dynamic range: on a brickwalled master the
few decibels it still varies by fill the bar height, so its contour shows
instead of a near-flat line, and a dynamic one keeps its quiet passages
visible.

### Shuffle and repeat — *iso-iTunes*
Shuffle and repeat toggle buttons sit in the now-playing tile.
Shuffle cycles through Off → Pure → Enhanced (see *Enhanced Shuffle*
below) and the chosen mode is persisted across restarts. Repeat
cycles through Off → Repeat All → Repeat One, Repeat One drawn with
the single-song glyph; repeat state is session-only and not persisted.
Repeat One replays a track that ends by itself, while Next and Previous
still step through the list.

### Playback options of a track — *iso-iTunes*
The Options tab of Song Info holds three settings that follow a track
wherever it plays from:

- **Volume adjustment**: a slider from −100% to +100%, resting on None.
  The track plays that much quieter or louder than recorded, whatever the
  volume slider is set to: −100% is silent and +100% doubles the signal,
  which can clip a track mastered loud. A track left on None plays every
  sample as decoded. A change to the track that is playing is heard as
  soon as the dialog confirms it.
- **Start** and **Stop**: the track plays from the start time to the stop
  time, written as `1:30`, `1:30.5` or `1:02:03`. An empty field plays
  from the beginning, or to the end. The seek bar still reaches the whole
  track, and a seek past the stop time plays on to the end. A play is
  counted against the part that plays. Times changed while the track is
  playing apply from its next play.
- **Skip when shuffling**: Shuffle and Enhanced Shuffle pass over the track.
  It still plays in order with shuffle off, when started by hand, and from
  Up Next. The track tables mark such a track in their status column with
  a faint arrow hopping over a dot, whether shuffle is on or off; the
  missing-file warning and the playing track's speaker take that place
  first. *Sustain-native.*

They are kept in the library only and never written to the file's tags. A
FLAC or MP3 version made of a track takes its options.

### Enhanced Shuffle — *Sustain-native*
An "Enhanced" third state on the transport's shuffle button chooses each
next track as a *continuation* of the one playing now, rather than
jumping at random. It is a sequencer, not a recommender, and it does
no learning: in a hand-curated library every track is already liked,
so the only question worth answering is whether one track *follows*
another well — a largely objective, perceptual judgement.

Each candidate is scored against the currently-playing track by a
fixed, transparent perceptual metric — a masked weighted sum of
per-feature similarities. Metadata terms: genre (IDF-weighted, so a
shared rare genre counts for more than a shared ubiquitous one), tempo
(log-scaled with octave folding, so 90 and 180 BPM match), musical key
(circle-of-fifths proximity plus mode), release year (era of
creation), date added (era of discovery), grouping, composer,
duration, and artist identity. When the track has been through audio
analysis, six **acoustic continuity** terms join the sum: loudness
(integrated LUFS, the heaviest-weighted feature), onset density
(rhythmic busyness, separating a sparse 120-BPM ambient piece from a
busy 120-BPM drum-and-bass track), spectral brightness (dark↔bright
band-energy shape), tonalness (pitched↔noisy), low-band variation (the
"kick-drum check"), and dynamic range. A feature missing on either
side — including the acoustic ones on a not-yet-analysed track — is
masked out rather than guessed, and a coverage term keeps a
two-feature match from outscoring a ten-feature one.

Loudness is also a hard, **asymmetric guard**: a candidate whose
short-term loudness peak sits far above the playing track's is excluded
outright (going from a quiet master into a brickwalled one startles),
while the quieter direction — a natural breakdown — is tolerated much
further. The guard prunes before the candidate pool is formed, so no
Exploration setting can rescue a catastrophic loudness jump. Small
candidate-side nudges (a gentle rating prior) and penalties
(recency/fatigue, a same-artist-streak guard, an anti-album-walk-back)
shape the final score. The surviving candidates form a bounded pool
and one is softmax-sampled; both the pool width and the temperature
are driven by the user-facing **Exploration** preset (Focused /
Balanced / Adventurous). Picks are deterministic given identical
inputs, so the `SUSTAIN_LOG_SMART_SHUFFLE=1` debug trace — a full
per-feature decomposition of every pick — is reproducible after the
fact.

The genre IDF weights, the cached per-track acoustic features, and the
library-derived robust normalization ranges the acoustic terms need are
prepared in a small **index** recomputed on a background worker thread —
milliseconds of work, but genuinely library-dependent. The rebuild is
event-driven: it runs on the events that actually change the index — a
library scan completing, audio-analysis coverage growing, and app launch
— and the worker coalesces overlapping requests, so there is no cadence
to schedule and nothing to press. The Shuffle preferences tab reports
the index state and the analysis coverage the acoustic terms have to
work with; the index is persisted alongside the library database so it
survives restarts. There is no cold-start gate: Enhanced Shuffle works from
the first track, degrading gracefully on tracks with sparse metadata or
no audio analysis.

Enhanced Shuffle chooses from the list you started playing, including
albums, artists, regular and smart playlists, folders, search results,
Duplicates and History. Only Repeat All lets Enhanced Shuffle pick a
track already played in this queue. Explicit Up Next requests still
play first. Audio CDs use Pure shuffle because the disc tracks have
no library records.

### Play order follows the list — *iso-iTunes*
Double-clicking a track plays the list it sits in — Music, a playlist, a
smart playlist, search results, the Duplicates groups — from that track
on, in the order the list is sorted; the Play button starts the visible
list from its first track the same way. Re-sorting the list during
playback re-sorts what plays next. With shuffle on, the rolled order
stays put; once shuffle is turned off, playback follows the list's sort
again. Tracks that join the library or the playing playlist meanwhile
are queued after the rest.

### Up Next queue — *iTunes-adjacent*
A `Play Next` action inserts selected tracks at the head of the curated
Up Next region (play immediately after the current track). A separate
`Add to Queue` action appends to the bottom of that region. Curated
tracks always play before the source continuation, so adding a song
while playing the full library never buries it behind thousands of
implicit successors.

### Queue popover — *Sustain-native*
Right-clicking the transport **Next** button, or pressing it for half a
second, opens an autohiding
popover, its arrow on Next, its start edge a little before the start of
the transport controls, a third of the way to the window's edge. The popover is frosted glass, like the status pill: the
window shows through it blurred. The list shows every curated Up Next track,
followed by a peek at the next ten tracks from the source
continuation; the full library playthrough remains internal rather than
becoming a thousands-row browser. Each row is a two-line cell — title
over artist — with artwork or the neutral missing-artwork tile on the
left and striped backgrounds matching the library tables; the first row
is untinted, so the arrow flows into it. Double-clicking
any row starts that track within the existing queue. Any row reorders by
drag-and-drop: the moved track and every track above where it lands join
Up Next, so a continuation track dragged up leaves the continuation, and
the tracks it passes keep their places ahead of it. Every row is removed
by a cross that fades in on hover. Removing a track that comes from the
list being played skips it this time only: the list keeps it. Both edits
update the live queue immediately. While tracks are queued by hand, a
**Clear Queue** button under the list forgets them all at once: the current
track keeps playing and the list being played continues as if nothing had
been queued. Tracks added from elsewhere leave; tracks of that list moved up
by hand go back to their places in it.
Tracks dragged out of a track list are dropped on the **Next** button
itself, which lights up in the accent color under them: they join Up Next
as **Add to Queue** adds them, whether or not anything was queued by hand
before. A press outside the popover closes it, so the popover is not
where they are dropped.
The list scrolls inside the popover once
it runs past about a dozen tracks, and click-outside or **Escape** closes
it. Under Enhanced Shuffle the list shows curated tracks and any successors
already chosen on demand; when both are empty, the popover explains that
Enhanced Shuffle will choose the next track. Sustain opts for this
Next-anchored popover over a sidebar "Queue" item so the queue sits next
to the playback it controls without growing the LIBRARY section.

### Earlier tracks from Previous — *Sustain-native*
Right-clicking the transport **Previous** button, or pressing it for half
a second, lists the tracks before the current one, nearest first, twenty at
most: the tracks Previous goes back to, press after press. Clicking one
goes back to it in a single step, and the tracks after it play again from
there. The list is the queue in memory, not the History log: a track
skipped after a second is in it, and it works with History logging off. A
track that played twice is listed twice, each row its own place in the
queue. Nothing in it can be reordered or removed. It has the look of the
queue popover, title over artist, without the covers. The **Menu** key or
**Shift+F10** opens it, like the queue, while its button has the focus.

### Album-scoped play — *iTunes-adjacent*
Triggering Play or Shuffle Play from an album (header button, expanded
track double-click) scopes playback to that album only. Normal album Play
disables shuffle. Like every Shuffle button, Shuffle Play starts on a
random track and keeps Enhanced if selected, otherwise it uses Pure.

### MPRIS / media keys — *Sustain-native*
A D-Bus MPRIS2 service exposes playback controls to the desktop:
play/pause/next/prev media keys, the GNOME Now Playing widget, and any
MPRIS-aware lock screen all drive Sustain transparently. The service
uses the fixed bus name `org.mpris.MediaPlayer2.sustain`.

It also shares the playing track's cover, the position, and the volume,
and takes seeks and volume changes: a volume set from outside moves the
volume slider and is saved like one set there. With GSConnect (GNOME) or
KDE Connect paired to a phone, the KDE Connect app becomes a remote for
Sustain, with the cover, a seek bar and a volume slider.

In the Flatpak, this needs `xdg-dbus-proxy` 0.1.6 or newer on the host. On
Ubuntu 24.04 and the distributions built on it, and on Debian 12, the
service does not start unless Sustain is given direct access to the session
bus (see the
[install notes](https://github.com/open-sustain/sustain#install)).

### Pause when the audio output goes away — *iTunes-adjacent*
When the device Sustain plays to disappears — Bluetooth headphones
switched off or out of range — or another application's priority stream
claims it, the sound server asks players to pause, and Sustain does,
instead of carrying on through the laptop speakers. A notification says
why the music stopped. Playback does not restart on its own when the
device returns; press Play.

---

## Audio analysis

Sustain derives several signals from each track's audio content — BPM,
musical key, and a heavier full-decode "audio analysis" pass that
yields the waveforms and the perceptual acoustic features Enhanced Shuffle
uses — and stores them alongside the rest of the track's data in
SQLite. Analysis is paced and runs out of band of playback; freshly
imported tracks are picked up on the next sweep without any user
prompt.

### BPM detection — *Sustain-native*
A tempogram estimator over the track's beat envelope, octave-normalized
into a `[min, max]` band (default 76–155 BPM). The band is adjustable in
the Analysis preferences tab — two BPM fields let a user widen it for
very slow or very fast material or narrow it to bias the octave fold —
and it applies to every analysis run, background sweeps and manual
one-off runs alike. Detection reads a **centered** window of the track —
the middle two minutes — rather than the opening seconds, where intros
(especially in electronic music) are too sparse and tame to read a
steady tempo from. That estimate settles the tempo to the beat; the beat
tracker checks it against the kick, which catches a dotted or triplet
figure mistaken for the beat (house reported at two thirds of its tempo),
then measures it to the hundredth over the whole track (see *Beat grid*
below). The measured tempo becomes the track's BPM, replacing
one imported from a file tag or measured before — so the BPM always
matches the beat grid. A BPM the user typed in Song Info or the BPM cell
is theirs: analysis never replaces it, until they clear it. The
measured BPM stays in the library and is not written to the file. The BPM
column ships visible by default and feeds the `BPM` smart-playlist field
for tempo-aware rules.

Tempos are kept to the hundredth of a beat (`118.86`), the precision
Pioneer players beat-match with, and display without needless digits
(`128`, `124.5`). Tags, the Song Info dialog, and the BPM cell accept a
whole or decimal tempo up to 655 BPM; a zero or out-of-range tag value is
ignored at import, leaving the field for analysis. Edits mirror to the
file as precisely as its format allows: Vorbis comments (FLAC, Ogg) keep
the decimal, while ID3 `TBPM` (MP3, WAV, AIFF) and MP4 `tmpo` hold whole beats
and receive the nearest one — the library keeps the exact value either
way. Smart-playlist BPM rules compare whole beats.

Validation of the version 10 tempo estimator (June 2026, before the
beat tracker described below measured tempos to the hundredth), with the
default 76–155 BPM band and a +/-2 BPM tolerance: every private-reference
track whose labelled tempo falls inside the band landed within tolerance
(22/22). The all-core private set scored 84.6% overall because four
deliberately-kept labels sit at or below the 76 BPM floor; GiantSteps
Tempo scored 61.3%, largely because much of its fast 160–185 BPM material
is outside the shipped range and folds to half tempo. With the current
beat tracker, against Rekordbox's own analysis of 3,902 dance tracks,
88.1% of tempos match to within 0.05 BPM and 95.1% to the whole beat.

### Beat grid — *Sustain-native*
Tempo analysis also places a constant beat grid: every beat of the track
at the measured tempo, numbered 1–4 within its bar. The tracker combs the
track's onsets — the kick band and the full band — for the tempo and phase
that fit every beat of the track at once, so the grid does not drift over
a long track. The kick and the snare-and-voice band then tell the beat
from the off-beat, so a song whose kick is syncopated onto the off-beats
still gets its grid on the backbeat. A model learned from human and
rekordbox downbeats decides which beat starts the bar, from where the
timbre changes, where the longer view shifts, and where the music starts.
Grids are
stored in the library and exported to Pioneer drives. Long tracks (DJ
mixes, classical movements, podcasts) get no grid, since no single tempo
fits them. Tempo analysis sets the track's BPM to the grid's tempo
unless the user typed the BPM. If a typed BPM disagrees with the grid by
more than half a beat per minute, the grid is not
exported: an export shows no grid rather than one that contradicts the
track's tempo. Against Rekordbox on the same 3,902 dance tracks, 67% of
grids land within 20 ms of Rekordbox's beats across the whole track. The
rest mostly lock on the off-beat or a quarter beat away. Where the beats
agree, the bar starts on the same beat as Rekordbox's on 85% of 659
library tracks, against 75% before, scored with weights learned without
them.

### Musical key detection — *Sustain-native*
Estimates the song's tonal centre via chroma analysis over the whole
track (the centered two minutes of a track over 15 minutes), and stores
one of the 24 major/minor labels as the track's key when it has none. Sustain remembers where each key came
from: a key it measured is measured again when the detector improves,
while a key imported from the file's tags or typed in Song Info or a Key
cell is kept, until the user clears it. Unlike the BPM, a tagged key is
not replaced: a person or a dedicated tool set it, and may know better.
The measured key stays in the library and is not written to the file; a
key the user typed is mirrored to it. The Music Key column ships hidden
by default; surface it through the column selector. The same field is
exposed to smart-playlist rules for harmony-aware sets.

Keys read from file tags or typed into the Song Info dialog or a Key cell
are accepted in any common notation — `Am`, `Amin`, `A minor`, `G#m`,
`A♭m`, Camelot (`8A`) or Open Key (`1m`) — and stored as one canonical
spelling (`Am`, `F#m`, `Eb`, …), so the same key is never split across
spellings. A key tag that is not a key at all (free text, a URL) is
ignored at import, leaving the field empty for analysis to fill. Typed
text that is not a key is refused.

The product target is harmonic compatibility for Pioneer/Rekordbox-style
filtering rather than exact tonic+mode alone. The validation headline is
therefore **strict-compatible** key rate: exact key, a fifth away, or the
relative major/minor. The detector weighs the share each pitch class
takes of the track's chroma with key templates learned, as a logistic
regression over the 24 keys, from what Sustain's own front end measures in
3,486 human-labelled tracks. Scored on each public corpus with weights
learned from the others, the strict-compatible rate is 81.0% on 604
GiantSteps Key tracks, 74.7% on 1,159 GiantSteps MTG Key tracks and 76.8%
on 1,723 FMAK `fma_medium` clips. rekordbox is a reference rather than
ground truth, and the bar is to be at least as accurate as it is. On the
377 tracks of the maintainer's library whose files carry a key set by
another tool, Sustain's key is strict-compatible with the tag on 89.4% of
them and rekordbox's on 85.7%; Sustain also agrees with rekordbox
strictly on 85.8% of 2,500 library tracks.

### Audio analysis — *Sustain-native*
A single heavy decode pass produces, as byproducts of the one decode,
both a coarse preview waveform and a detailed colour waveform, plus the
perceptual acoustic features (integrated and short-term loudness,
loudness range, onset density, low/mid/high band-energy ratios, low-band
variation, and tonalness) that Enhanced Shuffle's continuity terms and
loudness guard consume — and, off the same decode, the track's BPM and
key. Loudness is measured as ITU-R BS.1770-4 and EBU R128 define it, the
way broadcast meters read it (FFmpeg's `ebur128` reads the same integrated
loudness for mono and stereo at 44.1 and 48 kHz, but weighs the rear pair
of a 7.1 layout as surround): each channel
K-weighted on its own and weighted by its position (surround channels
count for more, the LFE not at all), integrated over gated 400 ms blocks,
with short-term loudness over 3 s windows and the loudness range of EBU
Tech 3342. Exported colour waveforms compare the low, mid and high bands
on one scale, so a column's colour shows the balance between them. The
pass scales to track length: a normal-length track is measured
whole, while a **long** track (over 15 minutes — classical movements, DJ
mixes, podcasts) has its acoustics measured over a centered 8-minute
sample and skips the waveform entirely, keeping the working set bounded
instead of decoding a multi-hour file into memory. Both waveforms feed
Pioneer exports. They live in a waveform cache beside the artwork cache,
out of the library database, and a track whose waveform the cache lost
is simply analysed again. The acoustic features are stored per track
and cached into the Enhanced Shuffle index. Because they all come from one
decode, a single toggle governs the whole pass.

### Background analysis scheduler — *Sustain-native*
The Analysis tab in Settings exposes three toggles — BPM / Key /
Audio — that gate which capabilities the background sweep requests.
Because the Audio pass yields BPM and key off the same decode, turning
it on forces the BPM and Key toggles on and locks them. Turning Audio
off stops all three background capabilities together, so cancelling the
heavy pass cannot accidentally start BPM and Key queues. With any toggle
on, a paced multi-worker pool walks `tracks_needing_analysis` and runs
only the capabilities due per track: an enabled capability is due until
the track has an attempt recorded at the current analyzer version, and
the Audio pass is also due again when the waveform cache has lost the
track's waveform. A value read from a file tag does not make a
capability less due. What a run may replace is the field's own rule:
the measured BPM replaces an imported one but never a typed one, and a
measured key fills an empty key or replaces an earlier measurement but
leaves an imported or typed key alone. Worker count and CPU/IO priority follow the Background resource
usage slider in the same tab; on Intel hybrid CPUs the polite presets
(Innocuous, Balanced) additionally pin their workers to the efficiency
cores, keeping background analysis off the performance cores playback
and the UI want — a no-op on non-hybrid machines.

The same pool also drains an explicit queue populated by the
per-playlist and per-track **Analyze** submenus, so a one-off
capability can run on a chosen set even with the global toggle off.
Progress and final outcome surface through the status pill's
notification lane.

On battery the background sweep pauses: the tracks being analysed
finish, and the rest wait for mains power, when the sweep resumes on
its own. When tracks start waiting, the status pill says "Analysis
paused on battery." for a moment. An Analyze run asked for from a
playlist or a track still goes ahead. **Analyze on battery**, in
Preferences › Analysis, lets the sweep run on battery too. Sustain
learns the power source from UPower, as the desktop's battery
indicator does; without UPower it analyses as on mains power.

---

## Track metadata

### Song Info dialog — *iso-iTunes*
iTunes's Get Info, under a name that says what it shows. A multi-tab editor (Details, Artwork, Lyrics, Options, Sorting, File). The Details tab
edits title, artist, album, album artist, composer, grouping, genre,
year, track number/total, disc number/total, compilation flag, BPM,
key, and comments, plus the 5-star rating and a play-count reset button.
Each tab's own action sits in the dialog's bottom bar, beside Previous
and Next, while the tab is shown: `Retrieve Tags` on Details, `Retrieve
Artwork` on Artwork, `Retrieve Lyrics` on Lyrics, `Show in Folder` on File.
`Retrieve Tags` looks the track up online, as the form shows it, and fills
in the title, artist, album, genre, year, track and disc numbers that are
still empty: a field with a value keeps it, as with the background tag
retrieval. What it fills is written on OK, like a typed edit, and Cancel
leaves the track as it was.
The Genre field autocompletes against the genres already in the library
(type to filter, Down/Up to highlight, Enter or click to accept) so a
track is tagged with an existing spelling rather than a near-duplicate
that would splinter listening stats and smart-playlist membership.
A genre the library already spells several ways is offered once, under
the spelling most tracks use.
The File tab shows the file kind, duration, size on disk, bit rate,
sample rate, bit depth (of a lossless file), channels, modification date,
and location. The location is
written in full, over as many lines as it takes, and **Show in Folder**
opens its folder in the file manager.
The Artwork tab shows the embedded cover (or a missing-art placeholder)
with add, paste, and remove actions. Paste (also `Ctrl+V` on that tab)
takes an image copied from another application, or an image file copied
in a file manager. `Retrieve Artwork` looks the cover up online, whether
or not the track already has one, and shows what it finds in place of the
cover before anything is replaced: `Use This Cover` takes it as the new
cover, written on OK like a chosen or pasted image, and `Discard` brings
back what the tab showed. A cover neither taken nor discarded is not
written. The Lyrics tab edits the plain lyrics text: changing
or clearing it saves like any other field and is mirrored to the file's
lyrics tag. `Retrieve Lyrics` looks the plain lyrics up online and shows
them in place of the text, written on OK like a typed edit; it retrieves
plain lyrics only, not synced ones. Either Retrieve fills nothing when
the form is edited while it looks. (Now Playing's lyrics face only displays them.) The Options
tab holds how the track plays (see *Playback options of a track*). The Sorting
tab holds the names the track is sorted by in place of its title, artist,
album, album artist and composer. A field holds an override only: left
empty, it shows in grey the name the track sorts by otherwise (the name
itself, or Sustain's own leading-article value), and emptying a field
removes the override while the name it shows stays. A sort name is
mirrored to the file's standard sort tag like any other field.

Opening Song Info on a track is `Ctrl+I` or the row context menu.
Previous/Next buttons walk the displayed track order without closing the
dialog, committing edits before navigation. `Ctrl+[` and `Ctrl+]` trigger
the same actions.

With multiple tracks selected, the same entry points open a conservative
batch editor. Every editable metadata field is opt-in: unchecked fields
preserve each track's existing value, while a checked blank deliberately
clears that field across the selection. Its Genre field offers the
library's genres the same way. An image chosen with `Add Artwork…` becomes
the cover of every selected track on OK — the editor says how many files it
rewrites — and nothing is asked about artwork when the editor opens; each
track keeps its own cover otherwise. Two playback options are offered the
same opt-in way: Volume adjustment, typed as a percentage from -100 to 100,
and Skip when shuffling. Lyrics, ratings,
start and stop times, and listening statistics remain outside the batch
editor.

### Inline rating — *iso-iTunes*
The Rating column in the table accepts clicks directly: click a star to
set 1–5, click the current rating to clear.

### Inline cell editing — *iso-iTunes*
In the Songs table and in the Playlists view (both regular and smart
playlists), a single click on an editable cell of the
**already-selected** row opens an inline editor seeded with that field's
current value. A click on an unselected row just selects it (a second,
deliberate click then edits), and a double-click still plays — the edit
never starts on the first press of a double-click. Editable columns are
Track Name, Artist, Album, Genre, Comments, Year, BPM, Key, and Track #; other
columns (Bitrate, Type, Duration, Plays, dates, …) ignore the click, and
Rating keeps its own star widget. **Enter** commits, **Escape** cancels,
and **Tab** / **Shift+Tab** commit and move to the next / previous
editable cell in the row; clicking away commits. Committing with Enter
or cancelling with Escape leaves keyboard focus on the row, so the arrow
keys carry on through the table. The Genre editor offers the library's
genres as you type, as in Song Info: Down/Up highlight one, and Enter
accepts it, then a second Enter commits. Edits travel the same
`UpdateMetadata` write path as the Song Info dialog, so SQLite stays
authoritative and the file tag is mirrored. When an edit in a smart
playlist changes whether the track still matches the playlist's rules,
the view reflows to add or drop it; the drag-to-reorder handle on a
regular playlist's leading column is independent of the edit gesture.

### Tag mirroring — *iso-iTunes*
When the user edits metadata in Sustain, the change is written to the
file's native tag format as a courtesy to other tools:

- MP3 / WAV / AIFF — ID3 (including POPM for ratings)
- Ogg / FLAC — Vorbis comments
- MP4 / M4A — MP4 atoms

Listening statistics (play count, skip count, last played, last skipped)
are **never** written to file tags. They live exclusively in SQLite.

Sustain edits the format's own tag and rewrites only the items of the
fields that changed. Everything else stays as the file holds it:
- comment keys it does not use, such as a FLAC `CUESHEET` or a `MOOD`;
- a field's second value, such as a second `ARTIST`;
- the order of the items;
- frames other tools own.

A write that would change nothing leaves the file untouched. A write
does not land over a file another tool changed after Sustain read it:
the file keeps the other tool's change, and Sustain retries its write
later against the file as it now is. (Only a change made in the very
instant Sustain swaps its copy in cannot be noticed: Linux has no way to
replace a file only if it is unchanged.) A file
without the format's own tag (an MP3 holding only ID3v1, a FLAC holding
only ID3v2) gets one on its first edit, holding every value Sustain read
from the other tag, which stays as it was. Items that several
applications share follow one owner rule each:

- **Comments (ID3)**: the `COMM` frames with no description. A described
  comment such as iTunes' `iTunNORM` is never touched.
- **Lyrics (ID3)**: the `USLT` frames with no description. Sustain shows
  the first of them, or a described frame such as a translation when the
  file holds no other. An edit rewrites the first undescribed frame (or
  adds one) and a clear removes the undescribed frames; described lyrics
  are never touched.
- **Album artist (ID3)**: `TPE2`, or a `TXXX:ALBUMARTIST` /
  `TXXX:ALBUM ARTIST` frame some taggers write instead. An edit writes
  `TPE2` and removes those aliases, so no stale value lingers.
- **Rating (ID3)**: the first `POPM` frame, read and written in its
  owner's scale (Picard's 51 per star, or the Windows Media Player steps
  every other owner uses). Only that frame's rating byte changes, so its
  owner and `play_counter` stay. Clearing the rating sets the byte to 0
  ("unknown") while the frame holds a counter or another owner's frame
  follows; otherwise the frame is removed. A file without one gets a
  `MusicBee` frame. Other owners' frames are left exactly as they were.
- **Rating (Vorbis)**: the first `RATING` or `RATING:<owner>` comment
  Sustain can read. A whole number is a percentage (20 per star); a
  decimal is a fraction of five stars. Sustain keeps that comment's key
  and its scale. A file without one gets a plain `RATING` percentage.
- **Rating (MP4)**: the `rate` atom.
- **Track and disc numbers (Vorbis)**: `TRACKNUMBER` and `TRACKTOTAL`
  (`DISCNUMBER`, `DISCTOTAL`) are separate comments, and an edit rewrites
  only the one that changed. A number holding its total (`3/12`) holds
  both, so rewriting either splits it into the two comments.
- **Date (Vorbis)**: a `DATE` comment, before a `YEAR` one. A year edit
  keeps the date's month and day (a 29 February moved to a year without
  one keeps only its month).
- **Cover (ID3, Vorbis)**: every front-cover picture; other pictures stay.
  Sustain shows the first front cover that decodes, or else the first
  picture that does. Setting the cover leaves one front cover; clearing it
  removes every front cover, even one that does not decode.
- **Cover (MP4)**: MP4 images carry no type, so every `covr` image (across
  every `covr` atom) is a candidate cover and Sustain shows the first.
  Setting the cover replaces that image and keeps the others byte for
  byte. Clearing it removes every image, because any image left behind
  would show up as the cover again.

A value is written as the format holds it:
- ID3 `TBPM` and MP4 `tmpo` hold whole beats, so a tempo is rounded.
- An ID3 genre typed as an ID3v1 number (`17`) reads back as its name
  (`Rock`).
- ID3 text ends at a NUL character, where ID3v2.4 separates values.
- A value the format cannot hold at all clears the field instead: an MP4
  track or disc number past 65535, a number of 0 in ID3 or MP4, or a year
  outside 0–9999.

Duplicate consolidation and YouTube replacement verify a rewritten file
against exactly those values. The other tags in a file are left exactly
as they were: an MP3's ID3v1 and APE tags, a WAV's RIFF INFO list, and an
AIFF's native text chunks.

### Background metadata retrieval — *iTunes-adjacent*
The Online tab in Settings exposes three independent toggles —
Artwork / Tags / Lyrics — that gate which capabilities a paced
background worker requests for tracks missing the matching data.
Providers:

- **Artwork** — MusicBrainz + Cover Art Archive lookup, matched on
  the track's tags. When Cover Art Archive has
  no cover, or no match is found, the album is looked up on Deezer,
  then on the iTunes Search API, by album artist and album title;
  a cover is taken only from a result whose artist and title are the
  album's, so a same-named album by someone else is never embedded.
- **Tags** — MusicBrainz fills missing title, artist, album, year,
  genre, and (for a track with an album) track number, track total, and
  disc number from a matched release. Album artist is not filled.
- **Lyrics** — LRClib lookup, preferring synced LRC when available
  and falling back to plain text.

The worker is intentionally conservative: capabilities are
missing-only (a track that already has artwork, a populated field,
or both plain and synced lyrics is not contacted), every completed
attempt — a match, no match, or a failure — is stamped so the next
sweep does not re-fetch the same track, and per-host rate limits hold
network use polite even on a fresh library. A track that already has
plain lyrics can still be looked up for its timed lines. A provider's
"too many requests" answer is the exception: it stops the run for the
provider's cool-down and leaves the interrupted capability unstamped,
so the track is tried again once the cool-down has passed.

Each capability also has a manual entry point. Now Playing offers an
immediate artwork lookup for a track without a cover — once its file is
known to have none, not while its cover is still loading or when it could
not be read — and the per-playlist and
per-track **Retrieve** submenus run the chosen capability against a
target set independent of the global toggles. Unlike the background
sweep, a manual retrieval ignores the per-track attempt stamp, so it
re-contacts tracks a previous pass left empty — but it still respects
the "missing-only" rule (a track that already has the data is skipped)
and never overwrites an existing value.

### Artwork cache — *Sustain-native*
Embedded artwork is cached in SQLite, one image per display size and
source fingerprint, each generated the first time a surface asks for that
size. Now Playing, the Albums grid, and Song Info all draw from the same
cache; editing or clearing artwork invalidates it so every surface
refreshes.

---

## Ratings and listening statistics

All four counters below survive restarts, never depend on file tags
existing, and feed both the table and the smart-playlist rule engine.

### 5-star rating — *iso-iTunes*
Editable inline in the table and in Song Info. Persists to SQLite *and*
to the file's native rating frame. In Song Info the stars also take the
keyboard: Left/Right, Up/Down or `+`/`-` step the rating, `0`–`5` set
it, End gives five stars, and Home, Backspace or Delete clear it. Screen
readers present the stars as a slider valued from unrated to five stars.

### Play count — *iTunes-adjacent*
Incremented once per playback when the track has actually been heard
for half its duration, or for 10 minutes on a track longer than 20
minutes (paused time does not count; this threshold is Sustain's own).
Reset button exists in Song Info. SQLite-only.

### Skip count — *iTunes-adjacent*
Incremented when the user presses Next before the track has reached
the play threshold; reaching the end, Previous, or picking another
track does not count as a skip. Column is hidden by default; surface it through the column
selector. SQLite-only.

### Last played — *iso-iTunes*
Timestamp of the most recent threshold-crossing playback. SQLite-only.

### Last skipped — *iso-iTunes*
Timestamp of the most recent pre-threshold skip (iTunes' Skip Date,
which the iTunes import carries over). Column hidden by default.
SQLite-only; smart-playlist rules can use it.

### Date added — *Sustain-native*
When the track joined the library. It is set as the track is imported,
and it can be given by hand, to put a rebuilt library back in the order
it was collected in: the Details tab of Song Info has a **Date added**
field above the comments, which shows the date the track has in grey. A
date typed there, as `31/12/2005` or `31/12/2005 18:30`, takes its place
on OK; an empty field leaves the date as it is. The same field edits
every selected track at once when Song Info opens on several.
SQLite-only; the Date Added column sorts by it and smart-playlist rules
can use it.

---

## Search, sort, and columns

### Search bar — *iso-iTunes*
Top-bar search filters the active view in real time across title,
artist, album, album artist, composer, genre, and file path. Every word
typed must be found, each in any of those fields, so `massive mezzanine`
finds an artist's album. Search is case- and accent-insensitive and
whitespace-normalized; a stroked letter or a ligature matches its plain
spelling too, so `royksopp` finds `Røyksopp` and `coeur` finds `Cœur`. The current search string is persisted across
restarts.

### Column sorting — *iso-iTunes*
Click a column header in the Music or playlist track table to sort by it;
click again to reverse direction. The chosen sort column and direction are
remembered across restarts, per view: the Music library and each smart
playlist keep their own, while regular playlists default to their manual
play order. Albums view is grid-based and does not sort by columns.
Text sorts without regard to case, and an accented letter files with its
base letter: `Édith Piaf` sits under E, beside `Edith`, and `Røyksopp`
under Ro, in the track table and in the Albums grid alike.

### Sort-order metadata — *iso-iTunes*
Sustain reads title, artist, album, album artist, and composer sort-order
tags at first import and stores them in SQLite so display names can remain
unchanged while sorting by their intended keys. When a file lacks a sort
field, Sustain generates leading-English-article values such as
`The Beatles` -> `Beatles (The)`. The Library preference for honoring sort
tags is enabled by default; disabling it makes text columns sort by the
display fields only, and the lists re-file the moment the switch flips. The Albums grid files each album the same way, by
artist and then title, so `The Beatles` sits under B there too. Song Info's Sorting tab edits the
five sort names. Full metadata mirrors write the
stored sort fields to every format's standard sort tags, including Vorbis
`COMPOSERSORT`.

### Column customization — *iso-iTunes*
Column visibility, order, and width are user-customizable via the
column header menu and the resize handles. Double-clicking a column's
divider fits the column to its widest value and its heading, up to a
limit, without sorting by it. Layout is persisted in
SQLite. Skips, Last Skipped, Music Key, Lyrics, Bit Depth, and Comments
ship hidden by default. Bit Depth shows the sample width of a lossless
file, such as **24-bit**, and is empty for a lossy one. The Comments
column shows a track's comments on one line, its line breaks as spaces.
The sortable Lyrics column displays **Yes** or **No** according to whether
the track has non-blank plain lyrics.

### Context-sensitive search scope — *iso-iTunes*
The search bar filters whatever is currently visible: full library in
Music as a list, the active playlist in a playlist view, album-level
fields and the albums' songs in Music as albums.

---

## Window, chrome, and theming

### Integrated top bar — *iTunes-adjacent*
Sustain replaces the standard GTK title bar with a single top strip
that holds the transport buttons, volume slider, now-playing tile, and
search. The bar is intentionally taller than default GTK chrome so the
controls are large enough to use without zooming. It floats over the top
of the content as frosted glass, like the status pill (*Sustain-native*):
Albums, Statistics and the sidebar scroll under it blurred; the tables,
whose column headers stay at their top, start below it. The sidebar
scrolls as one column, its Library rows with its playlists, as the
iTunes source list did. The search field on it is translucent too.

### Window frame — *Sustain-native*
GTK draws the window's frame: the desktop's own shadow, resize edges and
rounded corners, which square off when the window is maximized, tiled or
fullscreen. Sustain gives every window GNOME's 15 px corners.

### Main menu — *Sustain-native*
A menu button beside the window controls holds **View as list**,
**View as albums** and **View as carousel** where the view offers
them, **Show sidebar**, checked while shown, **Mini player**, then
**Settings**,
**Keyboard shortcuts**, **Help** and **About Sustain**, each with its
shortcut where it has one.

### Mini player — *iso-iTunes*
**Mini player** in the main menu, or `Ctrl+Shift+M`, swaps the main window
for a small borderless one holding only what is playing: its cover on the
left; beside it Shuffle, Previous, Play/Pause, Next and Repeat; the
title, with its Lyrics chip, and the artist and album, a little larger
than in the top bar; the elapsed and remaining times either side of the
artist line; and the waveform along the bottom, taller than in the top
bar, to seek in. With nothing loaded it shows the controls alone, beside Sustain's icon. It is
dragged
by any empty spot. The button in its top-right corner, a double-click on
it, or `Ctrl+Shift+M` again brings the full window back. Closing either
window quits Sustain.

### Status pill and notifications — *iTunes-adjacent*
A rounded pill floating above the bottom of the content, right of the
sidebar, shows a summary, centred: the tracks, play
duration, and size on disk of the set being shown: the library under the
current search in Songs and Albums, the selected artist's tracks in
Artists (every listed artist's while none is selected), the selected
playlist (as filtered) in Playlists, and the tracks of the candidate groups
in Duplicates. On Artists the pill centres on the selected artist's side of
the view, right of the artist list. Statistics and Sync show no summary,
since they say what they count themselves; the pill appears there only
while a notification is up. A
notification takes the summary's place while it is up, and gives it back
when it goes. Every background-task update, command outcome, and async
tag-write result flows through it via `NotificationCenter`, which owns
its auto-dismiss and animation; producers never poke a status widget
directly. An outcome stays up while the pointer is over it, and one that
offers more, such as an import's list of files it left out, carries a
button for it.

The pill (*Sustain-native*) is as wide as its text and fades away while
it shows the summary and the pointer comes close, so the row under it can
be clicked or edited; a notification stays put. It floats over the content
as frosted glass, the content scrolling under it blurred.

### Background task cancellation — *Sustain-native*
While any background task (scan, import, organize) is running, the
status pill shows a Cancel button next to its spinner. Cancellation is
cooperative — the current file finishes and the worker exits cleanly.

### Light and dark appearance — *Sustain-native*
Light and dark are GTK's own appearances, first-class and identical in
quality. **Appearance**, in the Views tab of Settings, chooses
between them: **Follow System**, the default, draws Sustain as the
desktop's style asks and follows it when it changes; **Light** and
**Dark** keep that appearance whatever the desktop's style. A choice
applies at once. GTK before 4.20 does not see the desktop's style, so
there Follow System draws what the desktop's GTK configuration asks for,
light unless it prefers GTK's dark theme.

### List sizes — *iTunes-adjacent*
Two choices in the Views tab of Settings set how large the lists draw
their rows, each **Small**, **Medium** or **Large**. **Song list size**
covers the song tables: Music, the playlists, Duplicates, History and
the tracks of an audio CD. It starts at Small, the dense list. **Sidebar
size** covers the sidebar and the names in the Artists list, and starts
at Medium. A larger size enlarges
the text a little and the room around it more, so a list gets easier to
read and to hit without the text taking over. A choice applies at once
and is remembered. The track lists inside an album, in Albums and
Artists, keep their own layout.

### System accent color — *Sustain-native*
GNOME's accent color is honored for selection highlights, buttons, and
focus rings. Changing the system accent updates Sustain immediately.

### Interface language — *iso-iTunes*
Sustain speaks the desktop's language. The interface, notifications,
dialogs, the desktop entry, and the AppStream description are translated
into French, German, Spanish, European Portuguese, Italian, Dutch, and
Korean, and fall back to English for any other locale. There is no
in-app language picker: the standard locale
environment (`LANGUAGE`, `LC_ALL`, `LC_MESSAGES`, `LANG`) decides.
Counts follow each language's plural rules, and large numbers use its
thousands separator.

---

## Track context menu — *iso-iTunes*

Right-clicking a track (or selection) in the Music view or a playlist
view exposes the following actions, separated into visually distinct
groups. Rows backed by keyboard shortcuts show the registered shortcut
at the right edge of the menu. The menu follows iTunes; its Analyze and
Retrieve submenus are *Sustain-native* (see *Per-track analysis & online
retrieval*):

- **Add to Playlist** — submenu listing every regular playlist, each
  labelled with its folder path (`Folder / Playlist`)
- **Show in Playlist** — *iTunes-adjacent*; for a single library track
  (in Music, Albums, Artists, Duplicates, History or Playlists), submenu
  listing every regular playlist and deterministically-evaluated smart
  playlist containing that song, formatted as `Folder / Playlist` and
  excluding the playlist currently being viewed as well as Random-limited
  smart playlists and folders. Hidden when multiple tracks are selected or
  no other playlist matches. Choosing a destination expands only its
  ancestor folders in the sidebar, switches Playlists to List view, selects
  and focuses the song (clearing search only if the active query hides it)
  and leaves playback untouched.
- **Play Next** — insert at head of the Up Next queue
- **Add to Queue** — append to the tail of the Up Next queue
- **Song Info** — open the multi-tab editor (`Ctrl+I`)
- **Show Album** — show Music as albums, reveal the album
- **Look Up on Discogs** — *Sustain-native*; for a single track, open
  a Discogs search for its artist and album (its title when it has no
  album) in the web browser, to find the release's artwork, label or year
- **Copy** — copy the audio file itself
- **Show in folder** — open the system file manager at the file's
  location (`Ctrl+R`)
- **Analyze** — submenu (BPM / Key / Audio / All) running the
  chosen analysis pass on the selected tracks; per-capability items
  are insensitive when the matching global toggle is on, All stays
  available
- **Retrieve** — submenu (Lyrics / Tags / Artwork / All, plus Audio from
  YouTube for a low-bitrate track) running the chosen online retrieval
  on the selected tracks; insensitive only while a retrieval run is in
  flight, whatever the background toggles
- **Remove from Playlist** — in a regular playlist's view; removes
  from that playlist only, leaves the track in the library
- **Remove from library** — delete the library record only, leave the
  file on disk
- **Move to Trash** — delete the library record and send the file to
  the system trash. On Linux, Sustain publishes regular audio files directly
  into the Freedesktop desktop trash through retained directory and file
  handles before deleting the library record.

---

## Settings

Open it from **Settings** in the main menu, or with `Ctrl+,`.
**About Sustain** in the same menu opens it on its About pane.

The Settings window currently exposes:

- Library folder picker (with validation)
- Managed-mode tickbox
- Manual library scan trigger
- Analysis tab: BPM / Key / Audio background toggles
- Online tab: Artwork / Tags / Lyrics background toggles
- Views tab: the light or dark appearance, and show/hide the sidebar's
  Duplicates and Statistics rows (both on by default), applied live

Settings persist to `~/.config/sustain/settings.toml`.

### Background resource usage slider — *Sustain-native*

A three-stop slider in the Analysis tab — Innocuous / Balanced /
Aggressive — controls how many worker threads the background analysis
pool spawns and at what nice + ionice priority they run. The default
is Balanced (≈ half the available cores, mid-low priority). A caption
beneath the slider previews the worker count for the current
selection on this machine. Moving the slider tears down the running
pool and respawns it under the new preset; in-flight tracks finish
naturally before the swap. Settings live in the
`[background_jobs]` section of `settings.toml`.

On the maintainer's Ryzen AI Max+ 395 (16 cores), Aggressive analyses
about **4 tracks per second** (300 tracks in 75 s), so a 10,000-track
library is analysed in roughly 42 minutes.

### Library-backup guidance — *Sustain-native*

The About tab names the folder that holds Sustain's SQLite library
database — the source of truth for ratings, play counts, playlists, and
every metadata edit that never reached the audio files — and tells the
user to back it up alongside their music. The path shown is the one
resolved at runtime, so it stays correct under the `--database` /
`--local-scope` developer flags, and the label is selectable for easy
copying.

---

## Command-line maintenance

### Agent command line — *Sustain-native*

`sustain agent` lets an AI agent change the library for the user: retitle
tracks, unify genres, fill in fields, set ratings and listening statistics,
embed covers, merge duplicates, add files, replace the audio of tracks
with better copies, and create playlist folders and playlists, which also
brings a library over from iTunes or Rhythmbox.
`sustain agent --help` gives the agent the rules first: it reads the
database directly, read-only, and changes the library only through the
commands, never by writing to the database or the files.

Each change goes through the same commands as the window: the database
changes first, the file tags follow (listening statistics, the date added,
the checked state and the playback options stay in the database), and a
managed library moves its files. Every `edit` line says what the agent read
of each field it changes; a track changed since is refused, a field already
as asked is done, so a file runs again safely. A dry run prints what would
change. Each `edit` run saves the lines that undo it beside the database.
A merge deletes the files of the tracks it removes, as the merge dialog
does. `add` adds files and folders as Add to Library does, and prints
the new tracks' ids. `replace-audio` copies a new file into the library in place of a
track's audio: the track keeps its tags, cover, rating, statistics and
playlists, a managed library gives the new file the old one's place, and
the old file goes to the trash. The commands that change the library refuse to run while Sustain is
open on it; `sustain agent close` quits it, as its Quit menu item does,
and waits until it has exited. Every command prints one JSON object and
exits with a status that tells done, refused, Sustain open, and partly
done apart. See [Cleaning up the library with an AI agent](agent-cli.md).

### Force tag backfill — *Sustain-native*

`sustain --force-backfill` rewrites every present library track's
editable metadata fields and rating from SQLite to the audio file's
native tags, streams per-track progress to stderr, and exits without
launching the UI. It is intended for advanced maintenance cases such as
manually editing Sustain's database track tags or bulk-importing
external library history into SQLite. Listening statistics remain
SQLite-only and are never written to file tags.

Two exceptions follow the per-edit mirror rules. BPM is written only
when `bpm_set_by_user` is set and the key only when its `key_origin` is
typed (`1`); imported and measured values stay library-only, so a database
edit meant to reach the files must also record that provenance. A track
whose row is marked missing is skipped, even if its file has returned
since the last scan; rescan first to clear the mark.

---

## Keyboard shortcuts — *iso-iTunes*

Global shortcuts are wired as GTK application actions and listed in the
in-app shortcuts overlay (`Ctrl+?`). Shortcuts that overlap text editing
yield while a text entry has focus.

| Shortcut         | Action                                           |
| ---------------- | ------------------------------------------------ |
| `Space`          | Play / pause toggle                              |
| `Ctrl+Left`      | Previous track                                   |
| `Ctrl+Right`     | Next track                                       |
| `Ctrl+Space`     | Shuffle play: the visible list, shuffled         |
| `Ctrl+Shift+S`   | Change the shuffle mode                          |
| `Ctrl+Shift+R`   | Change the repeat mode                           |
| `Ctrl+Up`        | Volume up                                        |
| `Ctrl+Down`      | Volume down                                      |
| `Ctrl+L`         | Jump to the currently playing track              |
| `Ctrl+N`         | New playlist                                     |
| `Ctrl+Alt+N`     | New smart playlist (opens editor)                |
| `Ctrl+F`         | Focus the search bar (select-all)                |
| `Ctrl+A`         | Select all tracks in the visible list            |
| `Ctrl+Shift+A`   | Select none                                      |
| `Ctrl+I`         | Song Info on the current selection               |
| `Ctrl+R`         | Reveal the selected track in Files               |
| `Delete`         | Move the selected tracks to the Trash            |
| `Backspace`      | Remove the selected tracks from the playlist, or from the library |
| `Ctrl+1`         | Music as a list                                  |
| `Ctrl+2`         | Music as albums                                  |
| `Ctrl+3`         | Artists                                          |
| `Ctrl+Shift+L`   | Show or hide the sidebar                         |
| `Ctrl+Shift+M`   | Switch between the mini player and the full window |
| `Ctrl+,`         | Settings                                         |
| `F1`             | Help (opens the documentation)                   |
| `Ctrl+?`         | Keyboard shortcuts overlay                       |
| `Ctrl+W`         | Close window                                     |
| `Ctrl+Q`         | Quit Sustain                                     |

`Ctrl+Space` shuffles what the visible view lists: the track list, the
selected artist on Artists, and the whole library on Albums.
`Ctrl+Shift+S` and `Ctrl+Shift+R` step through the modes as a click on
the Shuffle and Repeat controls does. `Ctrl+Up` and `Ctrl+Down` move the
volume by 5 %.

`Delete` and `Backspace` act on the selection of the focused track list
and ask for the same confirmation as the menu entries they stand for:
`Delete` is **Move to Trash**; `Backspace` is **Remove from Playlist**
in a regular playlist and **Remove from Library** everywhere else. A
rating or an inline edit with keyboard focus keeps both keys.

Inside Song Info, `Ctrl+[` and `Ctrl+]` navigate to the previous / next
track in the active list while committing pending edits.

System media keys (Play, Pause, Next, Previous) are routed through
MPRIS and work globally without focus.

---

## Device sync — *Sustain-native*

A **DEVICES** section in the sidebar lists connected USB sticks, SD cards,
classic iPods, and Android phones (over MTP). Selecting one opens its sync panel in the main content
column. Its header shows the device's icon, name and mount point, switches its
on-drive format, and shows what that format adds: the analysis coverage of a
Pioneer export, or the files-per-folder cap of one folder per playlist. Under
it, two tick-lists share the width: playlists and smart playlists on the
left, artists on the right, scrolling under the header. A ticked entry ends
with the number of tracks it sends. An artist the library spells
several ways (`Daft Punk`, `DAFT PUNK`) is listed once and sends the tracks of
every spelling. The footer holds the disk-occupation meter, a **Sync entire
library** tick, **Forget device** and **Sync**. The tick (*iTunes-adjacent*)
sends every library track as well. Unlike iTunes' "Entire music library",
which also sent every playlist, the ticked playlists and artists still
choose the playlists the device gets. The tick is offered for every format
except one folder per playlist, which has no place for a track outside a
playlist. Mounted USB devices also get a
sidebar eject control that delegates to the desktop's normal eject/unmount
machinery. The same GUI-driven workflow iTunes used for iPod sync, generalised
to any removable drive or phone.

Sustain owns the sync state. A device is recognised across sessions by a
generated `.sustain-device-id` marker written at its root (with the filesystem
volume id as a fallback if the marker is deleted), so the panel reopens with the
playlists and artists you ticked for that device pre-filled. The marker is only
written on first sync — Sustain never touches a device until you ask it to.
**Forget device** in the panel discards that saved configuration — ticked
playlists and artists, layout, and the sync history — without touching
the files on the device.

Re-syncing is **incremental**. Per device, Sustain keeps a manifest of what it
wrote there (track → on-device path + content fingerprint), resolves the ticked
playlists and artists, and the whole library when the tick asks for it, to a
track set (smart playlists, artist selections and the library are
re-evaluated every sync), diffs it
against the manifest and what is actually on the drive, and copies only what
changed. The panel's meter shows the space the selection takes on the device
and warns when it will not fit; removing tracks no longer selected requires
ticking an explicit confirmation, and a folder that removal leaves empty goes with its last file,
so the device stops listing an artist or a playlist with nothing in it. The same
confirmation removes the `.m3u8` of a playlist that was unticked or renamed:
Sustain records each playlist file it writes and only ever removes one it
recorded, never a playlist file it did not write.
Progress and the outcome flow through the status pill's notification
lane, and while the sync runs the device's sidebar row carries the same turning
sync badge as an Audio CD being ripped.

A long sync **resumes where it stopped**. Sustain records each file in the
device's manifest as soon as it is on the drive, so a sync that ends early,
whether cancelled, cut short by a full or unplugged drive, interrupted by quitting
Sustain, or killed by a crash, does not copy those files again the next time.
After a power cut, only the files copied in its last moments may be sent again.

A disk-occupation meter in the panel's footer shows how much of the drive the
selection will occupy, **stacked by genre**: the largest genres each get a colour
derived from the system accent, everything past the top eight folds into a single
grey "other" segment, and hovering a segment pops up its genre and size. The meter
turns red when the selection would not fit.

Four on-drive formats, chosen per device:

- **Playlists as `.m3u8`** — one deduplicated `Music/Artist/Album/NN Title.ext`
  tree plus one UTF-8 `.m3u8` per selected playlist, smart playlist, or artist.
  For phones and players that read playlists. On an Android target each `.m3u8`
  is written inside `Music/` with its entries relative to that folder, where the
  common Android players resolve them.
- **One folder per playlist** — a folder per selected playlist, smart playlist,
  or artist with real audio copies (a track in three selected sources is copied
  three times), no `.m3u`. Names are capped at 32 characters and per-track
  positions stay stable across syncs so adding tracks does not reshuffle the
  folder. An optional per-folder file cap (64 / 128 / 256 / 512, off by default)
  splits oversized playlists into numbered subfolders. For folder-navigating car
  stereos.
- **Rekordbox®** — a full Rekordbox export that Pioneer CDJ/XDJ
  hardware (and Rekordbox itself) reads directly off the USB, not just copied
  audio. Sustain writes Pioneer's on-device database
  (`PIONEER/rekordbox/export.pdb`) plus per-track ANLZ analysis files
  (`ANLZ0000.DAT` / `.EXT`) under `PIONEER/USBANLZ/`. Tracks whose paths
  hash to the same analysis directory get their own numbered pair
  (`ANLZ0001`, `ANLZ0002`, …) as Rekordbox does, so no track shows another
  track's waveform or grid. A track's pair is rewritten whenever its analysis
  changes, even when the audio file itself is unchanged, and left untouched
  otherwise; removing a track deletes only its own pair. Each track carries its
  BPM to the hundredth of a beat, musical key, its beat grid, both monochrome and colour
  waveforms (the small browse preview and the full detailed overview), star
  rating, genre, year, disc number, composer and comment — all from Sustain's
  own analysis pipeline and library, not re-read from the files. A track
  with no key, genre, artist or album is exported with that field unset,
  never with a placeholder value. The panel shows how many tracks in the
  selection are missing BPM / key / waveform analysis or will reach the player
  without a beat grid, each as an outlined badge in the header: its icon and a
  tick, in the accent colour when complete, or its icon and the number of tracks
  missing it, in grey; hovering a badge says which it is. It offers to run
  analysis before export. A grid is
  left off a track whose library BPM no longer agrees with it (a BPM typed
  to another metrical level), so the player never shows a grid that
  contradicts the track's tempo. Each track's embedded cover art is rendered to the 80×80 and
  240×240 JPEG thumbnails the XDJ shows in its browse and now-playing screens,
  written under `PIONEER/Artwork/00001/` and linked from the database;
  identical covers (an album's shared art) are stored once. A drive that
  carries no player display settings gets rekordbox's defaults with the
  waveform colour set to RGB, so players show the colour waveforms rather
  than their BLUE monochrome default; settings already on the drive —
  changed on a player or written by rekordbox — are never overwritten. This is the full
  set of analysis data Pioneer gear normally only receives from Rekordbox
  itself — to the maintainer's knowledge, no other Linux application produces
  it. Grids and detailed waveforms are placed on the player's timeline: for
  MP3s, Pioneer players also play the encoder delay that other decoders
  drop. Sustain reads that delay from the file's LAME/Xing header and moves
  the beats and waveform by it, so the grid sits on the beats the player
  plays. Only formats Pioneer players can play are exported: MP3, AAC/ALAC
  (M4A), FLAC, WAV and AIFF. Tracks in any other format (Opus, Ogg Vorbis…)
  are left off the drive, and the sync summary says how many. (Hot cues and
  memory cues are not written.) Sustain only ever writes over an export it
  wrote itself: if the drive holds a database Sustain did not write — one
  rekordbox exported, or Sustain's own after a player recorded history in it —
  the Sync button is greyed out with a note explaining why, and nothing on
  the drive is touched until the user removes its `PIONEER` folder; the
  panel checks again when the user returns to Sustain's window. Artwork
  files Sustain did not write are likewise never deleted. A sync cut short —
  even by a crash — still leaves its own export recognised as Sustain's.
- **iPod (beta)** — *iTunes-adjacent* — the library a classic iPod's stock
  firmware reads, written the way iTunes wrote it: audio under
  `iPod_Control/Music/`, the `iTunesDB` catalogue with its browse indexes
  and letter-jump tables, so Artists, Albums, Songs, Genres and the selected
  playlists appear in the iPod's own menus, and album covers in every size
  the model shows. Offered only for a drive whose root holds an
  `iPod_Control` folder, which Sustain discovers as an iPod (with its own
  sidebar icon); such a drive starts on this format, and can use the two
  others instead (Rockbox reads `.m3u8` playlists). Models: iPod 1G–5G,
  iPod mini, iPod nano 1G–4G, and every iPod classic; the classic and nano
  3G/4G libraries are signed with the device's serial number as their
  firmware requires. Only formats the iPod plays go: MP3, AAC/ALAC (M4A),
  WAV and AIFF up to 48 kHz; the sync summary counts the rest. Each track's
  file is named after its library id, so a tag edit rewrites only the
  catalogue, and play counts or ratings recorded on the iPod are discarded
  when a new catalogue is written (they would otherwise land on the wrong
  tracks). Sustain only writes over a library it wrote itself, or over an
  empty one — a freshly restored iPod. The Sync button is greyed out, with
  a note saying what to do, for an iPod formatted for Mac (restore it with
  iTunes for Windows), one mounted read-only, an unsupported model, a
  classic whose serial number cannot be read, and an iPod holding an
  iTunes or Finder library. Labelled beta until it has been checked on real
  hardware of two model families; no family has been yet.

Android phones are reached over **MTP** through the desktop's GVfs backend — the
same path the file manager uses, so no special drivers or root access are needed.
The Debian package recommends `gvfs-backends`, which provides that backend; the
Flatpak talks to the host's GVfs.
A connected phone appears in **DEVICES** alongside removable drives and syncs into
its primary storage (`/sdcard`), defaulting to the `Playlists as .m3u8` format so
audio lands under `/sdcard/Music/Artist/Album/` and each playlist resolves where
Android players look for it. Because MTP cannot rename, files are published in
place; an interrupted copy is caught by the size/fingerprint diff and re-sent on
the next sync. Reconnects are recognised by the same `.sustain-device-id` marker,
with the phone's MTP serial as the fallback. Android's media index can take a
moment to notice freshly copied files, so a player may need a manual library
rescan to see a new sync.

---

## CD import — *iso-iTunes*

Insert an audio CD and it appears as a transient **Audio CD** row in the sidebar's
**DEVICES** section (only while a readable audio disc is present — empty optical
drives are not shown). Selecting it opens a dedicated CD-import page: the release
artwork on the left, the release identity in the middle, and **Encoding Settings**,
**Eject**, and **Import CD** buttons on the right, above a full track table built
exactly like the main Songs table — proper column headers and the same striped
rows, continuing into the empty area below the last track. Each track carries an
import tick (every track ticked by default; there is no select-all), the track
number, an editable title and artist, and its duration. Editing is the same
interaction as the library table — click a cell of the already-selected row to
rename it inline — so a disc MusicBrainz could not identify can be named by hand,
and the typed value wins over the looked-up one. A leading status column shows
each track's rip progress: empty while pending, an animated spinner on the track
currently being ripped, and a green tick once it is imported. While the rip runs,
the sidebar's Audio CD row carries a turning sync badge on green, so the import
stays visible from any view. The same "Import CD" workflow iTunes used, driven
from Sustain's own library model.

The disc is identified by a **MusicBrainz Disc ID** computed from its table of
contents (via libdiscid) — a single disc-id lookup, not per-track title guessing.
When exactly one release matches it is used automatically; when several pressings
match, a release selector appears with the most likely one preselected (a regular
album over a compilation, then the earliest pressing), which the user can change
before importing; when
nothing matches, or there is no network, a valid `Audio CD` / `Unknown Artist` /
`Track NN` fallback is rendered so an offline import still works. The chosen
release's front cover is fetched once from the Cover Art Archive, shown in the
header, and embedded in every imported track. Discovery and the lookup run off
the UI thread and never block the main loop; the first probe happens only after
startup so cold start is unaffected.

Encoding is configured in the **Encoding** Settings tab. The **Encoding
format**, shared with **Create FLAC/MP3 Version**, offers three profiles — **FLAC** (16-bit, which holds a CD without loss; the default), **MP3 256
kbps**, and **MP3 320 kbps**. A second **CD read accuracy** control trades speed
against error correction: **Fast** (raw read at full drive speed), **Balanced**
(`cdparanoia` jitter correction — fragment + overlap — at full speed, the
default), and **Paranoid** (adds scratch detection / repair with the drive capped
to 1× for scratched or archival discs). Both are captured when an import starts, so changing them affects
only later imports. Extraction uses GStreamer's `cdparanoiasrc` at the chosen
accuracy; each track is encoded to an unpublished staging file beneath the
library, tagged and given its cover through Sustain's normal tag writer, read back
to capture its real duration / bitrate / sample rate, then published with the
no-overwrite managed-library move and committed as a durable library row. CD
imports always create owned files inside the library folder, even when the library
is otherwise in "reference files in place" mode, because an optical track has no
durable path to reference.

Completed tracks survive cancellation, ejection, a later-track failure, and a
crash: each track's publish/row transition is journaled, so a restart
deterministically finishes or rolls back an interrupted one, and an existing
library file is never overwritten. Per-track progress is shown inline in the
track table's status column as the rip advances; the overall progress,
cancellation, and the success / partial / failure outcome all additionally flow
through the status pill's notification lane; library playback continues
uninterrupted during a rip.

### Audio CD playback — *iso-iTunes*

Double-click a track on the CD-import page to play the disc from it, straight
from the drive, without importing it. The whole disc is queued in track order,
so it plays on through the transport, Now Playing, the queue, MPRIS and the
media keys exactly like a library list; shuffle and repeat apply as usual, with
Enhanced Shuffle playing a disc as pure shuffle. The playing track shows the
speaker in the page's status column. Disc tracks carry the names the page
shows — the chosen MusicBrainz release, the fallback `Track NN`, or the user's
inline renames, updated live while the disc plays — and the duration read from
the disc. A disc track is not a library track: it keeps no play count, skip
count or rating, and Now Playing shows no artwork for it. The drive serves one
reader at a time: importing the disc stops its playback, a disc being imported
cannot be played, and ejecting the disc (or the disc leaving the drive) stops
it and takes its tracks out of the queue.

---

## Single-instance enforcement — *iso-iTunes*

A second Sustain process targeting the same library database is
refused on startup. The first instance's window is raised and focused
instead; if what holds the library has no window (a `--force-backfill`
run), the launch exits with "the library is busy". The lock is held on a
sidecar `.lock` file beside where the database really is, so a database
given by a link is locked as the file it leads to, and a build pointed
at another database gets its own lock. The folder holding the settings
file is locked too, so two instances on different libraries cannot
share one settings file and save it over each other: one Sustain runs
per settings folder. The GTK application ID
(`io.github.open_sustain.sustain`) and the MPRIS bus name are fixed, so
two builds running against different databases at once still share
those desktop names.

Before anything is locked or opened, every location is placed where it
really is, and Sustain refuses to start, naming the paths, when they
would write over one another: a settings file named as the database,
its journal, its lock or its pending-artwork folder, a database or
settings file inside the cache folder, a database or settings file with
several hard links or named as a folder (ending in `/`, `.` or `..`), or
a link to nothing. A settings file given by a link is saved where the
link leads, so the link stays a link.

---

## Key locations

By default Sustain follows the XDG base directories:

- Config: `$XDG_CONFIG_HOME/sustain/settings.toml` (`~/.config/sustain/settings.toml`)
- Database: `$XDG_DATA_HOME/sustain/library.sqlite` (`~/.local/share/sustain/library.sqlite`)
- Lock file: the database path with `.lock` appended
- Pending artwork tag writes: the database path with `-tag-outbox` appended
- Files that undo `sustain agent edit` runs: the database path with
  `-agent-undo` appended
- Cache (artwork, waveforms): `$XDG_CACHE_HOME/sustain` (`~/.cache/sustain`)

Developer flags isolate an instance from those locations (`sustain --help`):
`--config <path>` and `--database <path>` pin one file each, and
`--local-scope` (alias `--dev`) keeps `sustain.toml`, `sustain.sqlite`,
and `sustain.cache/` in the working directory. As soon as any of them is
given, Sustain never falls back to the XDG locations: unpinned slots
sit beside the named file, or in the working directory under
`--local-scope`. `--profile` prints startup performance landmarks to
stderr.

---

## Features to come

Checkout the [issues backlog on github](https://github.com/open-sustain/sustain/issues)
