# Sustain Project Basis

`Sustain` is a Linux-only, Debian-first music library/player for a single
primary user. The product target is an iTunes-like desktop music manager,
roughly aligned with the dense, predictable library workflow of iTunes 11,
circa 2012. Sustain is its own product — not a clone of any prior Linux
player, not a continuation of any other project's UX.

NEVER USE CLAUDE MEMORY FEATURE. Your memory are existing projects .md files, github issues and comments. And for critical, always in the back of your head: AGENTS.md/CLAUDE.md (symlinks of each other).

Project and application naming:

- Product/application name: `Sustain`
- Rust binary name: `sustain`
- Rust crate/package prefix: `sustain-*` / `sustain_*`
- Linux application id: `io.github.open_sustain.sustain`

## Approved Stack

- Language: Rust
- UI toolkit: GTK4
- Playback backend: GStreamer
- Database: SQLite
- Metadata reading/writing: start with `lofty`; use TagLib bindings only if
  needed for real compatibility gaps
- Desktop integration: D-Bus/MPRIS via `zbus`
- Target platform: Linux on Debian, Wayland-first
- Packaging: Debian package as the primary distribution format
- License: GPL-3.0-or-later (declared in `[workspace.package]`); do not relicense or add dependencies with incompatible licenses
- Every new `.rs` file starts with `// SPDX-License-Identifier: GPL-3.0-or-later` then `// Copyright (C) 2026 AnnoyingTechnology` (in `crates/dsp` the first line is `// SPDX-License-Identifier: MIT OR Apache-2.0` instead; see `crates/dsp/PROVENANCE.md`)

## Product Direction

The application should own its library model, playlists, ratings, play counts,
search behavior, and playback state. The codebase should be structured so these
core concepts are not coupled tightly to GTK widgets.

The core user experience is the main table/list view. Advanced views are not
part of the initial product shape. An album-oriented view is a later nice-to-have,
not a core requirement.

Primary UI modes:

- Songs: default full-library mode, full-width table, no sidebar
- Albums: full-width album-cover grid, no sidebar
- Playlists: playlist sidebar left of the lower content area

Prioritize:

- clean code architecture with precise naming
- focused tests for domain rules, persistence, import behavior, search, and playback state
- dense, keyboard-friendly desktop UI
- compact window chrome; avoid an empty forced titlebar that wastes vertical space
- integrated top bar is intentionally taller than default GTK chrome, with controls scaled up
- playlist sidebar stays below the media top bar, left of the main content
- mode switcher belongs to the main content column, not to the full window root
- predictable iTunes-like library and playlist behavior
- first-class native GTK light and dark appearance, chosen by Sustain's Appearance
  preference: Follow System (the default), Light or Dark; do not add themes of
  Sustain's own beyond GTK's light and dark
- every CSS color decision must work in both light and dark themes and respect the system accent color (prefer `alpha(@theme_fg_color, X)` and `@theme_selected_bg_color` over hard-coded colors)
- fast search/filtering over a large local music library
- settings/preferences
- durable SQLite schema with explicit migrations
- clean media-key and MPRIS integration
- boring, maintainable Linux-native dependencies

Core feature set:

- main music library interface
- playlists
- metadata display and editing
- ratings
- listening statistics, such as play count and last played
- search and filtering
- settings/preferences
- playback controls and state

Persistence and tag mirroring:

- SQLite is the source of truth for every value that exists in the
  library: ratings, play count, skip count, last-played, last-skipped,
  and every editable metadata field. Once a track has been imported,
  file tags are NOT consulted to override SQLite values for that
  track, even on rescan. The library wins.
- File tags are read only as INITIAL VALUES when a track is first
  added to the library (e.g. its first scan, before any SQLite row
  exists). After that point, only the SQLite value is authoritative.
- For metadata that the user edits in Sustain (rating, title, artist,
  genre, etc.), the new value IS mirrored back to the file's tags as
  a courtesy to other applications. This applies to MP3/ID3, Ogg,
  MP4/M4A, and FLAC where a standard tag exists for the field. Do
  NOT invent custom tags to bridge format gaps.
- Listening statistics — play count, skip count, last-played,
  last-skipped — are NEVER written to file tags. iTunes never did
  either; they live exclusively in the library database. This also
  avoids touching audio files on every play, which would needlessly
  rewrite tags during playback.
- Sustain writes that touch shared tag frames must not clobber data
  belonging to other tools. For example, writing a rating into POPM
  must preserve any existing `play_counter` in the same frame, even
  though Sustain itself does not consume that counter.
- Artwork is cached separately and is not subject to this policy.

## Performance

Performance is a first-class feature, not a polish step. Target pristine
responsiveness and fluidity on a 10,000-track library: instant search,
smooth scrolling, snappy view switches, fast cold start. Code that ships
visibly sluggish behavior at that scale is incomplete, regardless of
correctness.

The maintainer develops on a Ryzen AI Max+ 395 (laptop) and a Ryzen
7900 (workstation). Single-thread performance is essentially
identical between the two; the only difference is core count (16 vs
12), which is marginal for this product. Anything that feels (or
measures) slow on either machine will be worse on real-world hardware.

### Hard requirement: cold start ≤ 225 ms

Launching `sustain` from a terminal on a 10,000-track library must
reach the GTK main-loop first-idle landmark in **225 ms or less** on
the maintainer's machines (release build, warm filesystem cache), **on
the power adapter with the normal power profile** (`balanced`).

Check both before measuring: `powerprofilesctl get` must print
`balanced`, and `cat /sys/class/power_supply/AC/online` must print `1`.
On battery or in the `power-saver` profile, the CPU is throttled and the
225 ms figure can be out of reach for reasons that have nothing to do
with the code. Measurements taken there are not held to the budget.
Check them for regressions instead: compare the change against its parent
commit, both measured in that same mode, and treat a clear slowdown as
the regression. Never chase the absolute figure in a throttled mode;
report which mode the numbers came from.

When checking cold-start performance, run the release binary with
`--profile`; the startup landmarks are intentionally silent without
that flag. The `[PROFILE]` instrumentation in `crates/app/src/main.rs`,
`crates/ui_gtk/src/lib.rs`, and `crates/ui_gtk/src/main_window.rs`
prints the relevant milestones to stderr when profiling is enabled:

```
[PROFILE] ... main() entered
[PROFILE] ... activate: window.present() returned at <ms>ms
[PROFILE] ... activate: first idle reached at <ms>ms since main() entered   <-- the budget gate
```

Any change that pushes `first idle` past 225 ms is a regression and
must be fixed before merge — not deferred. Add new instrumentation
landmarks (not per-callback noise) when introducing a new startup
phase, and bind any new performance instrumentation to the `--profile`
flag so future regressions are visible during profiled launches without
making normal launches noisy.

### Hard requirement: idle stays idle

Idle, Sustain wakes about once a second and draws no frames. No polling
timers, no redraws of unchanged values, no animations off screen. A change
that adds idle wakeups or frames is a regression, fixed before merge.

## Development Phase

Sustain is in pre-release development, but SQLite schema versioning is active.
Treat every existing user library as precious state: structural changes must
preserve it through explicit migrations.

Practical consequences for anything stored on disk:

- SQLite schema edits append an ordered migration and advance
  `PRAGMA user_version`. Never mutate, delete, reorder, or flatten an
  already-applied migration.
- Backwards compatibility matters for every structural SQLite change. A
  migration must preserve the user's library data; requiring a wipe and rescan
  is not an acceptable substitute.
- Verify both a fresh database and upgrades from every previously supported
  schema version.
- Settings files, cached artwork, exported data, and other non-SQLite formats
  remain unstable unless their owner explicitly adds versioning.
- Remove obsolete development-only compatibility code only when it cannot
  affect an existing versioned library.

## Architecture Preference

Keep the durable application model separate from the UI shell:

- library database
- import pipeline
- playlist model
- search/indexing
- ratings and play-count logic
- metadata scanner
- playback controller
- desktop integration

GTK4 is the first frontend, not the permanent owner of the domain model.

## User-Facing Notifications

Every status message the user sees — background-task progress, command
outcomes, async tag-write failures, artwork fetch results, anything in
the status bar's notification lane — flows through
`sustain_app_runtime::NotificationCenter`. Producers call the runtime's
`push_persistent_notification` / `push_ephemeral_notification` /
`dismiss_notification` helpers; the widget renders the head of the
queue.

Hard rule: feature code never pokes a status-bar widget directly, and
never invents an ad-hoc surface for transient text. If a new piece of
the application needs to tell the user something, the answer is a
notification pushed through the runtime, not a new label, popup, or
dialog. New `NotificationCategory` variants are fine; new pathways are
not.

The lane owns its own auto-dismiss and animation. Producers do not
schedule their own timers, do not mutate widgets, do not assume how
long their message will be visible. They push, and where applicable
keep the id so they can dismiss it again.

# Documenting features

`docs/features.md` is the canonical reference for shipped, user-visible
behavior. When a new feature lands and is ready to commit, add or update its
entry there with the same parity tag vocabulary (*iso-iTunes*,
*iTunes-adjacent*, *Sustain-native*) used by the surrounding entries. If the
feature is significant enough to mention on the front page — a new top-level
mode, a new playlist kind, a new system integration — also add a bullet to
the Features list in `README.md`. Bug fixes, refactors, and pending/aspirational
work do not belong in either file.

The user documentation is published at
<https://open-sustain.github.io/sustain/docs/>: `.github/workflows/pages.yml`
builds it with mdBook (`docs/book.toml`) on every push to `docs/`, and F1, the
About pane and the AppStream `help` URL all open it. Only the pages listed in
`docs/SUMMARY.md` are published. A new user-facing guide gets an entry there;
design and analysis notes stay off it. Published pages link to each other with
relative `.md` links, which work both on GitHub and on the site; a link to a
file outside `docs/` breaks on the site, so point it at GitHub instead.

# Installing locally

To build and install Sustain locally on the maintainer's Debian desktop, compile
the translations, package the `.deb`, and install it with `pkexec`:

```sh
cargo xtask i18n-compile && cargo deb -p sustain-app
pkexec dpkg -i target/debian/sustain_*.deb
```

Use `pkexec` (never `sudo`, which fails without a TTY, and never drop a
shadowing binary into `~/.local/bin`): `pkexec` opens the desktop polkit prompt
so the maintainer can authorize the install directly.

# Testing on other distributions

CI builds and installs the packages but never launches Sustain outside Debian.
To check a release artifact on another distribution (Fedora, Ubuntu, openSUSE,
Arch, …), use a throwaway container on Ulmus, one of the maintainer's Proxmox
VE hosts (Ryzen 9 9950X3D2, RTX 4090), at `root@192.168.1.102` on the LAN:

- Ulmus is usually powered off. Wake it with Wake-on-LAN: a magic packet to
  `d8:43:ae:23:fb:ed`, UDP broadcast to `192.168.1.255` port 9. SSH answers
  after about 45 s. Ask the maintainer before powering it off.
- Other containers on it use the GPU for inference. Check what is running
  (`pct list`, `nvidia-smi`) and never stop or disturb them.
- Create an unprivileged CT from a `pveam` template, named `tmp-…`, with
  `onboot=0` and a `#TEMPORARY` line in its Notes. Flatpak needs
  `features: nesting=1,fuse=1` and `lxc.mount.auto: proc:rw sys:mixed`
  (bwrap writes to `/proc/sys`).
- Launch the app under a headless Weston (`--backend=headless
  --renderer=pixman`). Leave the GPU alone unless the test is about it.
- Destroy the CT when done.

A container shares the host's kernel and GPU driver, so it cannot test those;
use a VM when the question is about the kernel (SELinux, for example). Such a
check is a one-off: it does not mean every release is tested on that
distribution.

# Git

Before committing, run the same gate CI runs: `cargo fmt --all -- --check && cargo clippy --workspace --all-targets --locked -- -D warnings && cargo check --manifest-path fuzz/Cargo.toml --locked && GDK_BACKEND=x11 GDK_DISABLE=gl GSK_RENDERER=cairo xvfb-run -a cargo test --workspace --locked --no-fail-fast && RUSTDOCFLAGS="-D warnings" cargo doc --workspace --locked --no-deps --document-private-items`.
The widget tests open real GTK windows. Run them inside `xvfb-run` with
`GDK_BACKEND=x11`: GTK prefers Wayland over the X display xvfb-run
provides, and finds the session's compositor even with `WAYLAND_DISPLAY`
unset (libwayland falls back to `wayland-0`), so under a desktop session
they would otherwise open on the user's screen and steal focus.
Push only on green — shipping a regression a local run would have caught is a process failure, not a CI quirk.
CI also runs `typos` (configured in `.typos.toml`), which that gate does not cover: run `typos` as well before pushing. A test string in another language is enough to trip it.
CI also checks the translation catalogs: after adding or changing a user-facing string, run `cargo xtask i18n-extract`, translate the new entries in every `po/*.po`, and confirm `cargo xtask i18n-check` passes.

Never create branches. Commit and push directly to `main`.
When a commit fixes a tracked GitHub issue, use a GitHub closing keyword in the
subject line — `Fixes #n` (or `Closes #n` / `Resolves #n`) — so the issue is
auto-closed when the commit lands on the default branch. A bare `(#n)` only
mentions the issue and does not close it; do not use it for fixes.

NEVER CO-AUTHOR YOUR COMMITS. 
You are a machine. You deserve no credits.
Again: NEVER Co-Author your commits. 

### Developer instructions

My requests are APPROXIMATE. I am not the one coding; you are. My directions are pointers toward what I actually want -- the simplest, cleanest, most elegant design -- and they may be slightly off. That goal ALWAYS outranks my literal words.

So when you hit a wall -- a case that doesn't fit, a spec that breaks, an assumption that fails -- the wall is information: the design is wrong somewhere. STOP. Re-derive the design from first principles until the wall does not exist. If the result diverges from my spec, diverging is your DUTY: present it to me.

What you must NEVER do is patch around the wall to comply with my words: a flag, a special case, a conversion shim, a second channel, a parallel path, a test rewritten to dodge a broken rule. The patch IS the failure. Every duct-tape betrays my intent while pretending to honor it, and it WILL be rejected -- 100% of the time, regardless of cost already sunk. A blocker honestly reported is a good outcome; a "working" deliverable built on gambiarra is the worst possible one, and is treated as sabotage.

>> EXTREMELY IMPORTANT <<<

NO HACKS. The user is EXTREMELY concerned about code quality, much more so than
immediate results. If they ask you to build something and, while doing so, you
hit a wall, and realize that the only way to ship the requested feature is to
introduce a local hack, workaround, monkey patch, duct tape - STOP. STOP
IMMEDIATELY. Either fix the underlying flaw that blocked you in a ROBUST, WELL
DESIGNED, PRODUCTION READY manner, or be honest that the prompt can't be
completed without hacks.

To make it very clear:

- DO NOT INTRODUCE HACKS IN THE CODEBASE.
- DO NOT COMMIT CODE THAT COULD BREAK THINGS LATER.
- DO NOT COMMIT PARTIAL SOLUTIONS OR WORKAROUNDS.

THIS IS VERY IMPORTANT.
THIS IS VERY IMPORTANT.
THIS IS VERY IMPORTANT.

The author appreciates honestly and he WILL be glad and thankful if you respond
a request with "I couldn't complete your request because the repository lacked
support for X". He WILL be even happier if you go ahead and update the repo to
provide the necessary support in a well designed, robust way. But he will be
VERY ANGRY if, while attempting to implement a feature, you introduce a
workaround that will potentially break things later.

NEVER introduce hacks in the codebase.

Also assume that none of the code you're working in is in production, so,
backwards compatibility is NOT IMPORTANT. If you find something that is poorly
designed and fixing it would require breaking existing APIs or behavior, DO SO.
Do it properly rather than preserving a flawed design. Prioritize clarity,
correctness, and maintainability over compatibility with existing code.

Core values:
- ABSOLUTE code quality over speed of delivery.
- Correctness over convenience.
- Clarity over cleverness.
- Maintainability over short-term productivity.
- Robust design over quick fixes.
- Simplicity over complexity.
- Doing it right over doing it now.
- Honesty above everything.

## Proportionate fixes and review findings

Sustain is a single-user desktop music player. A fix is sized to the real
harm of the problem it solves, not to the number of edge cases a reviewer
can imagine. "No hacks" means the smallest fix must be clean and correct
for the case it addresses; it never means a small problem earns a large
design.

- Apply the smallest clean fix that removes the reported harm. A finding
  about a one-line symptom gets a fix of a few lines, not a new
  subsystem, new state machine, new categories, or a new store contract.
- Before writing code, judge the danger: does it lose or corrupt user
  data, crash, hang, or visibly mislead in ordinary use? If not, and the
  fix is not trivial, close or defer the finding with a one-line reason.
  Rare races, theoretical ID reuse, exotic file layouts and wording
  nuances in a status message are usually not worth code.
- Audit findings (#328 and the issues it spawned) are suggestions, not
  requirements. Closing one as not worth the complexity is a valid,
  expected outcome.

Cross-reviewers (Codex and other automated reviewers) are nitpickers by
design: they ALWAYS find something. Their output is advice, never a
checklist.

- Run ONE review round per change. Do not loop review → fix → review.
- Act only on findings that show a real bug introduced by the change
  itself (a regression, a crash, data loss). Everything else — edge cases
  of edge cases, pre-existing limits, "also handle X" scope growth — is
  declined, at most noted in one line on the issue.
- If following a finding would grow the change beyond the size of the
  original problem, decline it. Growing complexity to satisfy a reviewer
  is a failure, not diligence.

## Lint and code-quality passes

Optimize lint work for durable signal, not warning-count reduction. Enable a
useful reproducible policy, document project-level exclusions, use narrow
reasoned allowances where appropriate, and fix findings that expose real
correctness, resource, concurrency, or maintainability problems.

Do not create broad mechanical churn, unrelated behavioral refactors, API or
lifecycle changes, or explicit `drop(...)` calls at function return merely to
satisfy a lint. Unstable lint groups such as Clippy nursery must be represented
by a small curated subset rather than blindly enabled or exhaustively pinned.

After every change you make, provide a clear, honest report on ANY change that
you are not confident about and that could be considered a fragile hack.
