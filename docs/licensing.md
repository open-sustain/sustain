# Licensing and third-party attribution

Sustain is licensed **GPL-3.0-or-later** (`[workspace.package].license` in
`Cargo.toml`; full text in [`LICENSE`](../LICENSE)). This document records how
Sustain meets the attribution and notice obligations of the third-party code
it ships, and why each component is handled the way it is.

## What ships, and what carries an obligation

A Sustain release is distributed as a Debian `.deb` and a Flatpak bundle. The
only third-party code compiled *into* the `sustain` binary is the Rust crate
graph, which is **statically linked**. Permissive licenses in that graph (MIT,
BSD, Apache-2.0, ISC, …) require their copyright notices and license text to
travel with the binary. Everything else Sustain depends on is either linked
dynamically or is Sustain's own first-party content.

### Statically linked Rust crates — `THIRD-PARTY-LICENSES.md`

The complete attribution inventory for the crate graph lives in
[`THIRD-PARTY-LICENSES.md`](../THIRD-PARTY-LICENSES.md) at the repository
root. It is **generated, not hand-maintained**, by
[`cargo about`](https://github.com/EmbarkStudios/cargo-about) from the locked
`Cargo.lock`, reading each crate's actual `LICENSE`/`NOTICE` files rather than
trusting its SPDX metadata string.

- Configuration: [`about.toml`](../about.toml) — pins the two Linux release
  targets (amd64, arm64), excludes the first-party `sustain-*` crates and
  test-only dependencies, and accepts exactly the license set that
  [`deny.toml`](../deny.toml) allows inbound. The two configs enforce the same
  policy from different angles: `deny.toml` gates the SPDX *expression*,
  `cargo about` gates the presence of real, reproducible license *text*.
  Its `[ring.clarify]` and `[rustls-webpki.clarify]` sections add the
  file-level ISC notices those two crates carry in source headers rather than
  in a license file, each pinned by checksum so an upstream change surfaces.
- Template: [`about.hbs`](../about.hbs) — renders the Markdown, and closes
  with the Rust standard library compiled into the binary: Apache-2.0 OR MIT,
  plus the Unicode-3.0 notice of its Unicode tables.
- Regenerate:

  ```sh
  cargo about generate --locked --fail about.hbs -o THIRD-PARTY-LICENSES.md
  ```

  `--fail` rejects any crate whose license text cannot be resolved from local
  sources; the harvest needs no network beyond fetching the crates themselves.

The file is generated with **cargo-about 0.9.0** (pinned in CI). Output is
byte-for-byte reproducible for a given `Cargo.lock`, so CI's `cargo-about` job
regenerates it and fails on any drift — a dependency change that alters the
attribution set must land with its regenerated inventory in the same change.

#### Where it is installed

| Artifact | Path |
| --- | --- |
| Debian `.deb` | `/usr/share/doc/sustain/THIRD-PARTY-LICENSES.md` (alongside `copyright`, from [`data/debian/copyright`](../data/debian/copyright), which points to it) |
| Flatpak | `/app/share/licenses/io.github.open_sustain.sustain/THIRD-PARTY-LICENSES.md` |

The release workflow's install-layout check asserts the Debian path exists, so
a packaging change that drops the file fails the release.

### Vendored Rust source — `crates/dsp` (`sustain-dsp`)

`crates/dsp` (`sustain-dsp`) is the one workspace crate that is **not**
first-party: it is a trimmed, vendored copy of `stratum-dsp`, licensed
**MIT OR Apache-2.0** (see `crates/dsp/PROVENANCE.md`, which pins the upstream
commit, and the retained `crates/dsp/LICENSE-MIT` / `crates/dsp/LICENSE-APACHE`).
It is statically linked into the binary like any other crate.

Because `cargo about` ignores every `publish = false` workspace crate
(`private = { ignore = true }`), and `sustain-dsp` must stay `publish = false`
like the rest of the workspace, it does **not** appear in
`THIRD-PARTY-LICENSES.md`, and cargo-about has no per-crate un-ignore. Its
notices are therefore retained in the source tree (`crates/dsp/LICENSE-MIT`,
`crates/dsp/LICENSE-APACHE`, `crates/dsp/PROVENANCE.md`) **and shipped
directly** by both binary packages:

| Artifact | Path |
| --- | --- |
| Debian `.deb` | `/usr/share/doc/sustain/sustain-dsp/LICENSE-MIT` and `…/LICENSE-APACHE` (cargo-deb assets in `crates/app/Cargo.toml`) |
| Flatpak | `/app/share/licenses/io.github.open_sustain.sustain/sustain-dsp/LICENSE-MIT` and `…/LICENSE-APACHE` |

The release workflow's `.deb`-contents check asserts both Debian paths, so a
packaging change that drops them fails the release — the same guard the
generated inventory has. Both licenses are GPL-3.0-or-later compatible.

### The documentation site — `docs/third-party-notices.txt`

The published documentation is built by mdBook, which places its own scripts
in the site (clipboard.js, highlight.js, elasticlunr, mark.js) alongside
Font Awesome icons. [`third-party-notices.txt`](third-party-notices.txt)
carries their notices and is published at the site root beside them. It
describes mdBook 0.5.4, the version `.github/workflows/pages.yml` pins:
re-check it when that pin moves.

## Non-Cargo components, and why they are not in the inventory

The `cargo about` inventory deliberately covers only the statically linked
crate graph. The remaining components Sustain ships or links are accounted for
here:

- **Dynamically linked platform stack — GTK 4, GStreamer, GLib, Cairo, Pango,
  and the rest of the GNOME runtime.** Sustain does **not** redistribute these.
  The Debian package declares them as dependencies and the distribution ships
  its own copies with their own copyright files; the Flatpak pulls them from
  the `org.gnome.Platform` runtime. Their notices therefore ship with those
  components, not with Sustain.
- **GStreamer plugin packages** (`gstreamer1.0-plugins-good`,
  `gstreamer1.0-plugins-bad`) are likewise runtime Debian dependencies, not
  bundled content.
- **Pioneer database interoperability constants** — the exporter generates
  every `export.pdb` page from typed first-party Rust code. Its fixed columns,
  browse-menu/table-18 rows, page-header values, and path-hash vectors are factual
  format information derived for interoperability, not embedded third-party
  binary content. See the footer disclaimer on the website and the in-code
  documentation in `crates/pioneer/src/pdb.rs` and
  `crates/pioneer/src/path_hash.rs`.
- **iPod catalogue interoperability constants** — the iPod writer generates
  every `iTunesDB` record from typed first-party Rust code. Its record layouts,
  field offsets, model-number table and the hash58 signing procedure are
  factual format information derived for interoperability, with libgpod as the
  reference; no libgpod source is copied, and the AES S-boxes are generated
  from FIPS 197. `crates/ipod/PROVENANCE.md` records each source and the
  libgpod-written known-answer fixture.
- **Sustain's own assets** — application icons, the `.desktop` entry and
  `crates/ui_gtk/src/app.css` — are first-party content under Sustain's
  GPL-3.0-or-later license. The AppStream metainfo is first-party too, but
  licensed CC0-1.0, as its SPDX header and `metadata_license` state: AppStream
  catalogues require metadata under a permissive license.

## Adding or updating a dependency

1. Make the dependency change and update `Cargo.lock` as usual.
2. Regenerate the inventory with the command above and commit the result.
3. If the new crate's license is not already in `about.toml`'s `accepted` set
   (and `deny.toml`'s `allow` set), confirm it is compatible with
   GPL-3.0-or-later before adding it to **both** lists.

CI enforces steps 2 and 3: the `cargo-about` job fails on a stale inventory,
and `cargo-deny` fails on a disallowed inbound license.
