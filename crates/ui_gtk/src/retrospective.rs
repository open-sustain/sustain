// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! A year's retrospective: how much the year was listened to, and its most
//! played songs, artists and albums, drawn from the whole listening
//! history — cleared entries included — in the Statistics page's style.

use gtk::prelude::*;
use sustain_app_runtime::{RETROSPECTIVE_RANKED, YearRetrospective};
use sustain_i18n::{gettext, ngettext, plural_count, tr_format};

use crate::chart::{self, ChartBar};
use crate::statistics::{CARD_SPACING, card_grid, figure_tiles, section};
use crate::status_bar::{duration_text, grouped};

const WINDOW_WIDTH: i32 = 760;
const WINDOW_HEIGHT: i32 = 720;
/// The top songs span the window, room for a title and its artist.
const SONG_LABEL_CHARS: i32 = 40;

/// Open `retrospective` in its own window over `parent`.
pub(crate) fn open_retrospective_window(parent: &gtk::Window, retrospective: &YearRetrospective) {
    let content = gtk::Box::new(gtk::Orientation::Vertical, CARD_SPACING);
    content.add_css_class("statistics-page");
    content.append(&figure_tiles([
        (
            grouped(retrospective.plays),
            ngettext(
                "play",
                "plays",
                plural_count(usize::try_from(retrospective.plays).unwrap_or(usize::MAX)),
            ),
        ),
        (
            duration_text(retrospective.listening_time.as_secs()),
            gettext("of listening"),
        ),
        (
            grouped(retrospective.songs as u64),
            ngettext(
                "different song",
                "different songs",
                plural_count(retrospective.songs),
            ),
        ),
        (
            grouped(retrospective.skips),
            ngettext(
                "skip",
                "skips",
                plural_count(usize::try_from(retrospective.skips).unwrap_or(usize::MAX)),
            ),
        ),
    ]));
    let ranked_caption = tr_format!(
        ngettext(
            "Top {count} by plays.",
            "Top {count} by plays.",
            plural_count(RETROSPECTIVE_RANKED)
        ),
        count = RETROSPECTIVE_RANKED
    );
    content.append(&ranking_section(
        &gettext("Top songs"),
        &ranked_caption,
        SONG_LABEL_CHARS,
        retrospective
            .top_songs
            .iter()
            .map(|song| (labelled_by(&song.title, song.artist.as_deref()), song.plays)),
    ));
    content.append(&card_grid(&[
        ranking_section(
            &gettext("Top artists"),
            &ranked_caption,
            chart::RANKED_LABEL_CHARS,
            retrospective
                .top_artists
                .iter()
                .map(|artist| (artist.name.clone(), artist.plays)),
        ),
        ranking_section(
            &gettext("Top albums"),
            &ranked_caption,
            chart::RANKED_LABEL_CHARS,
            retrospective.top_albums.iter().map(|album| {
                (
                    labelled_by(&album.title, album.artist.as_deref()),
                    album.plays,
                )
            }),
        ),
    ]));

    let scroller = gtk::ScrolledWindow::new();
    scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroller.set_child(Some(&content));
    let window = gtk::Window::builder()
        .title(tr_format!(
            gettext("{year} Retrospective"),
            year = retrospective.year
        ))
        .transient_for(parent)
        .default_width(WINDOW_WIDTH)
        .default_height(WINDOW_HEIGHT)
        .child(&scroller)
        .build();
    window.present();
}

/// A card ranking `ranked`, each a label and its plays, longest bar first,
/// its labels ellipsized past `label_chars`.
fn ranking_section(
    title: &str,
    caption: &str,
    label_chars: i32,
    ranked: impl Iterator<Item = (String, u64)>,
) -> gtk::Widget {
    let ranked: Vec<(String, u64)> = ranked.collect();
    let most = ranked.first().map_or(0, |(_, plays)| *plays);
    let bars: Vec<ChartBar> = ranked
        .into_iter()
        .map(|(label, plays)| ChartBar {
            label,
            fraction: if most == 0 {
                0.0
            } else {
                plays as f64 / most as f64
            },
            value: grouped(plays),
        })
        .collect();
    let content = (!bars.is_empty()).then(|| chart::ranked_bars(bars, label_chars));
    section(
        title,
        Some(caption),
        content,
        &gettext("Nothing played this year."),
    )
}

/// `name` by `by`, when known.
fn labelled_by(name: &str, by: Option<&str>) -> String {
    match by.filter(|by| !by.trim().is_empty()) {
        Some(by) => tr_format!(
            gettext("{name} \u{2014} {artist}"),
            name = name,
            artist = by
        ),
        None => name.to_owned(),
    }
}
