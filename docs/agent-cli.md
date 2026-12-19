# Cleaning up the library with an AI agent

Sustain has a command line made for AI agents, such as Claude Code or Codex:
`sustain agent`. Through it, an agent you ask can tidy the library for you:
rename titles, unify genre spellings, fill in missing fields, merge
duplicates, embed covers it found, add music, swap in better copies of your
songs, or bring over play counts and playlists from another player.

The agent decides what to change. Sustain checks each change and makes it
the way an edit made in its window is made: the library database changes
first, the file's tags follow, and in a library Sustain keeps organized the
file moves to its new place.

## Getting started

Ask the agent to run `sustain agent --help` before anything else. That text
tells the agent what it needs to know:

- where the library database, the library folder and the settings are;
- that it reads the database directly, read-only, which is safe while
  Sustain is open;
- that it must never write to the database itself, nor edit, move or delete
  the audio files: Sustain reads a file's tags only once, when it adds the
  file, so a tag edited by another tool changes nothing in Sustain;
- the commands, their input, and what their output and exit status say.

Then say what you want, for example:

- "In my Sustain library, find the genres that are spellings of the same
  genre and show me the groups before you unify them."
- "Rename the titles written `Track Name - Extended Mix` to
  `Track Name (Extended Mix)`."
- "Find the albums that have no cover, look for their covers, and embed
  them."
- "Merge the duplicates in my library, keeping the best-quality file of
  each."
- "Find my MP3s under 192 kbps, buy lossless copies of them, and swap them
  in." Each track keeps its tags, cover, rating, plays and playlists.

## How the library stays safe

- **Sustain must be closed.** The commands that change the library refuse
  to run while Sustain is open on it, and say so. The agent then asks you to
  quit Sustain, or, if you agree, quits it for you with `sustain agent
  close`, which stops the music.
- **Every change says what the agent read.** Each line of an edit names the
  value the agent saw. If the track has changed since, the line is refused
  and nothing of it is applied.
- **A dry run comes first.** With `--dry-run`, a command checks everything
  and prints what it would change, without changing anything.
- **Edits can be undone.** Each run of `edit` that changes something saves
  the lines that undo it, in a folder beside the database
  (`library.sqlite-agent-undo`), and prints that file's name. Running it as
  an edit puts back what the run changed.
- **A merge cannot be undone.** Merging duplicates deletes the files of the
  tracks that leave the library, as Sustain's merge dialog does. Covers
  embedded or removed are not undone either.
- **A replaced file goes to the trash.** `replace-audio` copies the new file
  into the library and moves the old one to the trash, where you can still
  find it. Sustain checks only that the new file is audio, so the dry run
  shows the length and bitrate of both, for the agent to compare.

Play and skip counts, last played and skipped dates, date added, the checked
state and the playback options stay in the database, as they do when you
change them in Sustain. Every other field an agent changes is written to the
file's tags too.

## The commands

| Command | What it does |
|---------|--------------|
| `sustain agent add` | Adds audio files or folders to the library, as Add to Library does. |
| `sustain agent edit` | Changes track fields, from one JSON line per track. |
| `sustain agent artwork` | Embeds an image as the cover of tracks, or removes their cover. |
| `sustain agent merge` | Merges duplicate tracks into one. |
| `sustain agent replace-audio` | Replaces the audio of tracks with better copies, keeping the tracks. |
| `sustain agent playlist` | Creates playlist folders and playlists, and adds tracks to playlists. |
| `sustain agent close` | Quits the Sustain open on the library and waits until it has exited. |
| `sustain agent schema` | Lists every field and every input, as JSON. |

Options that choose another library go before `agent`, as for Sustain
itself: `sustain --database ~/test/library.sqlite agent edit --dry-run`.

## Importing from iTunes or another player

An agent can bring a library over from iTunes, Apple Music or Rhythmbox:

1. Bring the music files into Sustain: point it at their folder and let it
   scan them, then quit it, or have the agent add them with `add`.
2. Have the agent read the other player's export (iTunes' `Library.xml`,
   Rhythmbox's `rhythmdb.xml`) and match each of its tracks to a track of
   Sustain's database, by path. It should report every track it cannot
   match to exactly one, rather than guess.
3. Have it write the values to bring over as `edit` lines, each with what
   it read in Sustain's database, run them with `--dry-run`, then for real.
   A large library can go in several files: running a file again finds its
   applied lines already done.
4. Last, have it create the playlists with `playlist`, from the tracks it
   matched.

[Migrating to Sustain](migrating-to-sustain.md) has the rules for each
field, and the guides for [iTunes](migrating-from-itunes.md) and
[Rhythmbox](migrating-from-rhythmbox.md) say where each value is in their
exports.

## With the Flatpak

Run the commands through Flatpak:
`flatpak run io.github.open_sustain.sustain agent --help`. The database is
then in `~/.var/app/io.github.open_sustain.sustain/data/sustain/`, as the
help says. An image given to `artwork`, or a file or folder given to `add`
or `replace-audio`, must be under your home folder, where the Flatpak can
read it.
