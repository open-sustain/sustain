<h1>
  <img src=".github/assets/logo.svg" alt="" height="48" align="left" />
  Sustain
</h1>


![Sustain's Music library in light mode](.github/assets/screenshot-light-songs.png)

![Sustain's Carousel view in dark mode](.github/assets/screenshot-dark-carousel.png)

![Sustain's Albums view in light mode](.github/assets/screenshot-light-albums.png)

![Sustain's Artists view in dark mode](.github/assets/screenshot-dark-artists.png)

<p align="center">
  <img src=".github/assets/screenshot-dark-consolidate.png" alt="Sustain interface screenshot duplicates consolidation" width="49%" />
  <img src=".github/assets/screenshot-light-sync-pioneer-rekordbox.png" alt="Sustain interface screenshot device sync with Pioneer Rekordbox export" width="49%" />
</p>

<p align="center">
  <img src=".github/assets/screenshot-light-up-next.png" alt="Sustain's Up Next popover, opened by right-clicking Next" width="32%" />
  <img src=".github/assets/screenshot-light-song-info.png" alt="Sustain's Song Info dialog, Details tab" width="32%" />
  <img src=".github/assets/screenshot-light-song-info-file.png" alt="Sustain's Song Info dialog, File tab" width="32%" />
</p>

<p align="center">
  <img src=".github/assets/screenshot-light-mini-player.png" alt="Sustain's mini player: the cover, the transport controls, and the waveform to seek in" width="528" />
</p>

<p align="center">
  <img src=".github/assets/settings-library.png" alt="Sustain interface screenshot settings library" width="32%" />
  <img src=".github/assets/settings-encoding.png" alt="Sustain interface screenshot settings encoding" width="32%" />
  <img src=".github/assets/settings-analysis.png" alt="Sustain interface screenshot settings analysis" width="32%" />
  <img src=".github/assets/settings-online.png" alt="Sustain interface screenshot settings online" width="32%" />
  <img src=".github/assets/settings-shuffle.png" alt="Sustain interface screenshot settings shuffle" width="32%" />
  <img src=".github/assets/settings-views.png" alt="Sustain interface screenshot settings views" width="32%" />
  <img src=".github/assets/settings-about.png" alt="Sustain interface screenshot settings about" width="32%" />
</p>

Sustain (`open-sustain/sustain`) is a Linux music player heavily inspired by old iTunes builds.

> I was an Apple fanboy during the iTunes golden era (2005-2015).
> Each new release was a treat and what I still miss years after switching to Linux.
> Advent of solid LLM agents in late 2025 allowed me to get a spiritual successor rolling.

This player is not pixel-perfect iTunes taxidermy for a few reasons :
- each versions brought and took away good things, I'm cherry picking what I believe to be tasteful,
- captivity has been converted into freedom, especially sync, which isn't iPod-bound
- features for local-first music lovers have been added.

This player is not designed by commity. 
It's autoritarian*, as I believe was the case for most good Apple products.

The interface respects both light and dark modes natively. It leverages GNOME's core features to strike the right balance of bespoke visual components without abusing GTK or fighting the desktop environment. For instance, it uses your native system icons and accent colors out of the box.

The library management has two modes, similar to what iTunes did :
- "Don't touch my files" (default), which only scans a designated library folder. In this mode, your audio files can only be "enhanced" by populating more ID.3 tags. They are never moved or re-organized.
- "Keep my library organized", which arranges and sorts the files cleanly by Artist and Album in the designated library folder. 

Managed-library organization can depend on hard links to move files without
copying file contents and without overwriting existing files. This is suitable
for normal local Linux filesystems such as ext4, XFS, Btrfs, and ZFS, but it can
fail on filesystems or mounts that do not support hard links, such as some SMB,
FUSE, FAT/exFAT, or restricted network shares. Sustain permits those locations
for "Don't touch my files" indexing and playback, but refuses to enable or run
organized-library mutations there. Metadata edits still mirror tags back to
individual files: where a filesystem cannot exchange two names, as on exFAT,
NTFS or a network share, the tagged copy is renamed over the file instead.
Where a filesystem or permission policy refuses even that, SQLite remains
authoritative and Sustain retains the pending mirror for retry. A behavioral preflight catches incompatible organized roots,
but no probe can prove crash durability: use a normal local Linux filesystem
for "Keep my library organized".

`*` _If you have ideas I'm open to discussion. A consolidated Sustain is probably preferable over a fork with marginal changes._

## Stack

* Language: Rust (for speed, safety, and keeping the codebase maintainable)
* UI: GTK4 (integrated natively with GNOME)
* Audio Engine: GStreamer
* Database: SQLite

No Electron, no web wrappers. It’s built to be fast, lightweight, and play nice with pretty much any Linux distro.

## Features

See the [documentation](https://open-sustain.github.io/sustain/docs/) for the full reference.

- Library management with two modes: "Don't touch my files" or "Keep my library organized" (*iso-iTunes*)
- Sidebar-driven navigation: LIBRARY (Music, Artists, Duplicates, Statistics, History) and PLAYLISTS, with a collapsible left column (*Sustain-native*)
- Dense, keyboard-friendly track tables, and View As to show Music, an artist or a playlist as a list, as albums or as a carousel (*iso-iTunes*)
- Playlists, smart playlists, and playlist folders (*iso-iTunes*)
- 5-star ratings, play count, skip count, last played, last skipped (*iso-iTunes*), counted with Sustain's own play and skip thresholds (*iTunes-adjacent*)
- Up Next queue with `Play Next` and `Add to Queue` (*iso-iTunes*), surfaced as a right-click Next-button popover with two-line artwork rows, drag-to-reorder, evict, and a bounded continuation peek (*Sustain-native*); a right-click on Previous lists the tracks before the current one, to go back to any of them (*Sustain-native*)
- Real-time search, sortable and customizable columns (*iso-iTunes*)
- Library-wide Statistics screen: genre and bitrate distributions with slash-delimited genre splitting, most-played and most-liked genres, release-year and year-added histograms (*Sustain-native*)
- Listening history of every play, with dates, that outlives removed tracks (*iTunes-adjacent*)
- Deferred duplicate detection and journaled consolidation with independent audio, metadata, and artwork choices (*iTunes-adjacent*)
- Waveform-verified duplicate detection that tells recordings and edits apart, with a previewed batch merge of verified copies (*Sustain-native*)
- Optional low-bitrate track replacement from a pasted YouTube URL via installed `yt-dlp` and FFmpeg tools in Debian installs (*Sustain-native*)
- Background BPM, beat-grid, and musical-key detection, with a tempo/harmony-aware smart-playlist rule engine (*Sustain-native*)
- Background backfill of missing artwork, tags, and lyrics via MusicBrainz, Cover Art Archive, Deezer, the iTunes Search API, and LRClib (*iTunes-adjacent*)
- Enhanced Shuffle that picks each next track as a continuation of the one playing: a local, transparent perceptual match, no cloud, no learning (*Sustain-native*)
- Sync playlists, smart playlists, and artists to USB sticks, SD cards, and Android phones over MTP, incrementally, as a deduplicated `.m3u8` tree or one folder per selected source (*Sustain-native*)
- Sync to a classic iPod (beta): the iPod's own menus list the synced artists, albums, songs and playlists, with album covers, on every iPod classic, iPod nano up to the 4th generation, iPod mini, and iPod 1G–5G (*iTunes-adjacent*)
- **CDJ/XDJ-ready Rekordbox export**: writes the full Pioneer feature set to the drive (BPM, key, beat grids, waveforms and artwork) so the hardware reads it natively; the only Linux music app I know of that does this, not just copies files (*Sustain-native*)
- Play and rip audio CDs: play a disc straight from the drive, or rip it into the library with MusicBrainz Disc ID lookup, embedded cover art, and FLAC / MP3 256 / MP3 320 encoding (*iso-iTunes*)
- Create a FLAC or MP3 version of any track, inheriting its ratings, statistics and playlist places (*iso-iTunes*)
- Mini player: a small borderless window with the cover, the transport, and the waveform to seek in (*iso-iTunes*)
- A command line for AI agents, `sustain agent`, to clean up the library, merge duplicates, embed covers, or bring over play counts and playlists from iTunes: every edit checked against what the agent read, previewed by a dry run, and undoable (*Sustain-native*)
- MPRIS integration: media keys, the desktop's media controls, and the lock screen drive playback, and GSConnect or KDE Connect turn a phone into a remote, with the cover, seeking and volume (*Sustain-native*)
- Native light / dark appearance, following the system or chosen in Settings, and system accent color (*Sustain-native*)
- Localized in French, German, Spanish, Portuguese, Italian, Dutch, and Korean, following the desktop's language (*iso-iTunes*)

## Install

The links below download the latest [release](https://github.com/open-sustain/sustain/releases).

**Debian / Ubuntu (amd64 or arm64)**: the same `.deb` is built against Debian trixie's GTK 4.18 and is verified to install cleanly on Ubuntu 25.10 and Ubuntu 26.04 LTS. Download [`sustain_amd64.deb`](https://github.com/open-sustain/sustain/releases/latest/download/sustain_amd64.deb) (Intel or AMD processor) or [`sustain_arm64.deb`](https://github.com/open-sustain/sustain/releases/latest/download/sustain_arm64.deb) (ARM processor), then:

```sh
sudo apt install ./sustain_amd64.deb
```

**Any other Linux distribution (Fedora, openSUSE, Elementary, Zorin, Mint, …)**: download the Flatpak bundle, [`sustain.flatpak`](https://github.com/open-sustain/sustain/releases/latest/download/sustain.flatpak) (Intel or AMD processor). It runs against the `org.gnome.Platform//51` runtime and brings its own GTK 4 / GStreamer stack.

```sh
flatpak install --user ./sustain.flatpak
flatpak run io.github.open_sustain.sustain
```

**Media keys on older distributions.** Some distributions ship an `xdg-dbus-proxy` older than 0.1.6: Ubuntu 24.04 and the distributions built on it (Linux Mint 22, elementary OS 8, Zorin OS 18), and Debian 12. There, the Flatpak cannot register its MPRIS service, so media keys, the desktop's media controls and the lock-screen player do not see Sustain. Everything else works. To enable them, give Sustain direct access to the session bus, then restart it:

```sh
flatpak override --user --socket=session-bus io.github.open_sustain.sustain
```

This lifts the sandbox's session-bus filtering for Sustain only. To undo it, run `flatpak override --user --nosocket=session-bus io.github.open_sustain.sustain`. See [#412](https://github.com/open-sustain/sustain/issues/412).

A Flathub submission is not possible: Flathub does not accept applications written or documented with AI assistance.

## Support

Sustain is free and stays free. Donations fund the time I put into it:
[donate via PayPal](https://www.paypal.com/donate/?hosted_button_id=SPGJ7FP7JXH88).

<table>
  <tr>
    <td width="128" align="center">
      <a href="https://github.com/open-glister/glister"><img src=".github/assets/glister.svg" alt="Glister" width="88" /></a>
    </td>
    <td>
      <h3>Glister, for your photos</h3>
      If you enjoy Sustain and want a photo library to go with it, I also maintain
      <a href="https://github.com/open-glister/glister">Glister</a>: a photo and video
      library for Linux, made with the same care for speed and for your files.
    </td>
  </tr>
</table>

## Key locations

- Config: `~/.config/sustain/settings.toml`
- Database: `~/.local/share/sustain/library.sqlite`

## Development

```sh
sudo apt install libgtk-4-dev libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev libdiscid-dev libclang-dev

cargo run -p sustain-app
cargo test --workspace
cargo clippy --workspace --all-targets
```

### Running against a throwaway library

By default, whether installed or run via `cargo run`, Sustain reads and writes the
real user locations above. To work on a branch without touching the
installed instance's library, settings, or artwork cache, isolate the
dev instance with CLI flags (after `--`):

```sh
# Keep config, database, and cache in the current directory
# (sustain.toml, sustain.sqlite, sustain.cache/):
cargo run -p sustain-app -- --local-scope

# Or point at explicit files (both accept absolute or relative paths):
cargo run -p sustain-app -- --config /tmp/dev.toml --database /tmp/dev.sqlite
```

`--local-scope` (alias `--dev`) is the recommended way to run against
anything other than the installed user's real library. Explicit
`--config` / `--database` win over `--local-scope`, and whenever any of
these flags is present Sustain never falls back to the XDG locations, so
the instance is fully self-contained. The resolved paths are printed at
startup. The single-instance lock keys off the database itself, so a
dev instance never writes the installed library. Both register the
same desktop application ID, though, so only one of them runs at a
time: launching the other prints that another Sustain is running with a
different library and exits.


### A note on the AI development

It’s easy to look at this and write it off as "just another AI app."

But directing this project took weeks of full-time work, even with the best LLM agents available. Even without writing a single line of code, crafting a mature, high-quality app still takes serious human expertise.

A huge amount of time went into the engineering details: anticipating race conditions, resolving conflicting features, optimizing performance, and making sure the code quality doesn't degrade. It still requires doing the research, choosing between different technical approaches, ensuring the app is a good citizen with online services, making sure it’s gentle on the user's hardware, testing features, and maintaining strict visual consistency.

### Why Linux only

Sustain won't ship for macOS or Windows. Doing it right would mean a native rewrite per platform (proper AppKit/Win32, not GTK bolted onto a foreign desktop) plus replacing all the wiring that just isn't there or isn't clean off Linux. That's most of the invisible work that built Sustain, all over again.

It's also not where I want to be. Windows is a dying OS, and the direction Apple has taken for years isn't something I can condone.

Seeing where Apple Music is today, there's probably room for a deshitified iTunes on macOS, and some users over there would likely appreciate it. Just not from me.

## Acknowledgements

Sustain exists because an enormous amount of work was freely shared before it.
It builds on Rust, GTK, GStreamer, SQLite, lofty, Symphonia, and many other
open-source projects. Its DSP core began as a trimmed, adapted subset of
[stratum-dsp](https://github.com/HLLMR/stratum-dsp), with the exact provenance
and Sustain-authored additions documented in
[`crates/dsp/PROVENANCE.md`](crates/dsp/PROVENANCE.md). The complete dependency
and licensing record is documented in
[`docs/licensing.md`](docs/licensing.md) and
[`THIRD-PARTY-LICENSES.md`](THIRD-PARTY-LICENSES.md).

The Pioneer/Rekordbox exporter deserves a specific acknowledgement. Although
Sustain has its own writer, its implementation directly benefited from
[Deep Symmetry's analysis of the PDB and ANLZ formats](https://djl-analysis.deepsymmetry.org/rekordbox-export-analysis/),
the Kaitai format specifications and research collected in
[`crate-digger`](https://github.com/Deep-Symmetry/crate-digger), and the Rust
format model, parser, and serialization work in
[`rekordcrate`](https://github.com/Holzhaus/rekordcrate).

I filled the remaining hardware-specific gaps by testing directly against my
XDJ, including reverse-engineering the ANLZ directory hash required to make
generated waveforms appear on the hardware.

Without all these people choosing to document, publish, and share their work,
large parts of Sustain would either have taken vastly more effort or simply
would not exist. I am immensely grateful to everyone whose work made mine
possible.


## No Apple intellectual property

This project was written from scratch in Rust, against GTK4 and GStreamer. No Apple source code was read, decompiled, disassembled, or reverse-engineered in the making of Sustain. No Apple binaries, icons, fonts, artwork, sound effects, or localized strings are bundled or redistributed here. The visual and behavioral inspiration comes entirely from my memory and taste as a long-time iTunes user. Sustain is not affiliated with, endorsed by, or connected to Apple Inc. in any way. "iTunes" and "Apple Music" are trademarks of Apple Inc., referenced here only descriptively.
