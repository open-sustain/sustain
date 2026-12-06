// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! Native chart widgets, drawn with Cairo on `GtkDrawingArea` so they
//! track the system accent and the light/dark theme without baked-in
//! colours. GTK ships no chart widget; like GNOME's own apps, Sustain
//! draws its own.
//!
//! Three primitives cover the Statistics page:
//! - [`donut`] for part-of-a-whole breakdowns (genre, bitrate), each
//!   slice its own hue and a legend beside the ring;
//! - [`ranked_bars`] for top-N rankings (most played, most liked): one
//!   horizontal bar per entry, each its own hue, label left, value right;
//! - [`stacked_columns`] for histograms over an ordered axis (release
//!   decade, year added), each column stacked from per-category
//!   segments in the same tones as a matching donut.
//!
//! Categories are told apart with [`categorical_color`], the accent
//! rotated around the hue wheel — the palette the device-sync occupation
//! meter shares.
//!
//! Every canvas reads its accent from `area.color()`, which the CSS
//! `color` property sets to `@theme_selected_bg_color`; nothing here
//! hard-codes a colour.

use std::f64::consts::PI;

use gtk::gdk;
use gtk::prelude::*;

/// CSS class that sources the live system accent for a Cairo canvas: it
/// sets `color: @theme_selected_bg_color`, which the draw funcs read via
/// `area.color()`. Carried by the donut ring and its legend swatches.
const CHART_ACCENT_CLASS: &str = "statistics-chart";

/// Corner radius of a bar's free end, in pixels: the top of a histogram
/// column, the right end of a ranked bar. The end standing on the axis stays
/// square, so the bars read as grown from a common baseline.
const BAR_FILL_RADIUS: f64 = 5.0;

/// Height of a ranked bar, in pixels.
const RANKED_BAR_HEIGHT: i32 = 14;

/// Diameter of a donut ring, in pixels.
const DONUT_DIAMETER: i32 = 260;

/// Inner radius as a fraction of the outer radius — the ring thickness.
const DONUT_RING_RATIO: f64 = 0.58;

/// Angular gap between adjacent donut slices, in radians, so the slices
/// read as distinct wedges rather than one continuous band.
const DONUT_SLICE_GAP: f64 = 0.018;

/// Edge of a legend swatch, in pixels.
const SWATCH_SIZE: i32 = 12;

/// Drawn height of the tallest histogram column, in pixels.
const COLUMN_HEIGHT: i32 = 120;

/// A category colour: the live `accent` rotated `hue_offset` degrees
/// around the wheel, with saturation and lightness clamped to a vivid,
/// legible band so every hue stays distinct and never washes out or goes
/// black in either theme. Shared by the donut palette and the device-sync
/// occupation meter.
pub(crate) fn categorical_color(accent: gdk::RGBA, hue_offset: f64) -> (f64, f64, f64) {
    let (h, s, l) = rgb_to_hsl(
        accent.red() as f64,
        accent.green() as f64,
        accent.blue() as f64,
    );
    hsl_to_rgb(
        (h + hue_offset).rem_euclid(360.0),
        (s + 0.08).clamp(0.6, 1.0),
        l.clamp(0.45, 0.62),
    )
}

/// A theme-neutral grey for the aggregated "other" / untagged tail of a
/// categorical palette.
pub(crate) const MUTED_GREY: (f64, f64, f64) = (0.6, 0.6, 0.6);

/// RGB (each `0.0..=1.0`) to HSL with hue in degrees `0.0..360.0`.
pub(crate) fn rgb_to_hsl(r: f64, g: f64, b: f64) -> (f64, f64, f64) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    let delta = max - min;
    if delta <= f64::EPSILON {
        return (0.0, 0.0, l);
    }
    let s = delta / (1.0 - (2.0 * l - 1.0).abs());
    let h = if max == r {
        60.0 * (((g - b) / delta).rem_euclid(6.0))
    } else if max == g {
        60.0 * ((b - r) / delta + 2.0)
    } else {
        60.0 * ((r - g) / delta + 4.0)
    };
    (h.rem_euclid(360.0), s, l)
}

/// Inverse of [`rgb_to_hsl`]; `h` in degrees, `s`/`l` in `0.0..=1.0`.
pub(crate) fn hsl_to_rgb(h: f64, s: f64, l: f64) -> (f64, f64, f64) {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let h_prime = h / 60.0;
    let x = c * (1.0 - (h_prime.rem_euclid(2.0) - 1.0).abs());
    let (r1, g1, b1) = match h_prime as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    (r1 + m, g1 + m, b1 + m)
}

/// One slice of a [`donut`]: a category label, its fraction of the whole,
/// a value string shown in the legend, and its tone.
pub(crate) struct DonutSlice {
    pub label: String,
    pub fraction: f64,
    pub value: String,
    pub tone: ChartTone,
}

/// How a chart mark — a donut slice, a bar — is coloured.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ChartTone {
    /// A category: the accent rotated this many degrees around the hue
    /// wheel; see [`categorical_color`].
    Category(f64),
    /// The neutral grey of a folded "other" remainder.
    Muted,
}

impl ChartTone {
    /// The tone of the category at `rank` among `count`: hues spread
    /// evenly around the wheel, the first one the accent's own.
    pub(crate) fn category(rank: usize, count: usize) -> Self {
        Self::Category(360.0 * rank as f64 / count.max(1) as f64)
    }

    /// Set `cr`'s source to this tone, resolved from the live `accent`.
    fn set_source(self, cr: &gtk::cairo::Context, accent: gdk::RGBA) {
        match self {
            Self::Category(hue_offset) => {
                let (r, g, b) = categorical_color(accent, hue_offset);
                cr.set_source_rgb(r, g, b);
            }
            Self::Muted => {
                let (r, g, b) = MUTED_GREY;
                cr.set_source_rgb(r, g, b);
            }
        }
    }
}

/// A donut chart: a ring of wedges with an optional centred
/// total, paired with a legend listing each slice's swatch, label, and
/// value. The ring and the matching swatch resolve the same colour from
/// the live accent at draw time, so the legend always agrees with the
/// ring across theme and accent changes.
pub(crate) fn donut(slices: Vec<DonutSlice>, center: Option<String>) -> gtk::Widget {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 18);
    row.set_halign(gtk::Align::Center);
    row.set_valign(gtk::Align::Center);
    row.set_hexpand(true);

    let ring = gtk::DrawingArea::new();
    ring.add_css_class(CHART_ACCENT_CLASS);
    ring.set_content_width(DONUT_DIAMETER);
    ring.set_content_height(DONUT_DIAMETER);
    // Centre the ring against the legend: when the legend is taller than
    // the ring (e.g. the long genre list), Start would pin the ring to the
    // top of the row instead of vertically centring it like the other,
    // shorter-legend donuts.
    ring.set_valign(gtk::Align::Center);
    let wedges: Vec<(f64, ChartTone)> = slices
        .iter()
        .map(|slice| (slice.fraction, slice.tone))
        .collect();
    ring.set_draw_func(move |area, cr, width, height| {
        let w = width as f64;
        let h = height as f64;
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let accent = area.color();
        let cx = w / 2.0;
        let cy = h / 2.0;
        let outer = (w.min(h) / 2.0) - 4.0;
        let inner = outer * DONUT_RING_RATIO;
        if outer <= 0.0 {
            return;
        }
        let mut start = -PI / 2.0;
        for (fraction, tone) in &wedges {
            let sweep = fraction.clamp(0.0, 1.0) * 2.0 * PI;
            if sweep <= 0.0 {
                continue;
            }
            let end = start + sweep;
            // Inset by a gap only when the wedge is wide enough to keep a
            // visible body afterwards; hair-thin wedges stay full width.
            let (a0, a1) = if sweep > DONUT_SLICE_GAP * 2.0 {
                (start + DONUT_SLICE_GAP / 2.0, end - DONUT_SLICE_GAP / 2.0)
            } else {
                (start, end)
            };
            cr.new_sub_path();
            cr.arc(cx, cy, outer, a0, a1);
            cr.arc_negative(cx, cy, inner, a1, a0);
            cr.close_path();
            tone.set_source(cr, accent);
            let _ = cr.fill();
            start = end;
        }
    });

    if let Some(center) = center {
        let overlay = gtk::Overlay::new();
        overlay.set_child(Some(&ring));
        overlay.set_valign(gtk::Align::Center);
        let total = gtk::Label::new(Some(&center));
        total.add_css_class("statistics-donut-total");
        total.set_halign(gtk::Align::Center);
        total.set_valign(gtk::Align::Center);
        total.set_justify(gtk::Justification::Center);
        total.set_can_target(false);
        overlay.add_overlay(&total);
        row.append(&overlay);
    } else {
        row.append(&ring);
    }

    let legend = gtk::Grid::new();
    legend.set_column_spacing(8);
    legend.set_row_spacing(4);
    legend.set_valign(gtk::Align::Center);
    for (index, slice) in slices.iter().enumerate() {
        let line = index as i32;

        legend.attach(&swatch(slice.tone), 0, line, 1, 1);

        let label = gtk::Label::new(Some(&slice.label));
        label.add_css_class("statistics-legend-label");
        label.set_xalign(0.0);
        label.set_halign(gtk::Align::Start);
        label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        label.set_max_width_chars(22);
        legend.attach(&label, 1, line, 1, 1);

        let value = gtk::Label::new(Some(&slice.value));
        value.add_css_class("statistics-legend-value");
        value.set_xalign(1.0);
        value.set_halign(gtk::Align::End);
        legend.attach(&value, 2, line, 1, 1);
    }
    row.append(&legend);

    row.upcast()
}

/// A small legend swatch: a filled disc in the same colour its donut
/// wedge resolves to.
fn swatch(tone: ChartTone) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.add_css_class(CHART_ACCENT_CLASS);
    area.set_content_width(SWATCH_SIZE);
    area.set_content_height(SWATCH_SIZE);
    area.set_valign(gtk::Align::Center);
    area.set_draw_func(move |area, cr, width, height| {
        let w = width as f64;
        let h = height as f64;
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        tone.set_source(cr, area.color());
        cr.arc(w / 2.0, h / 2.0, (w.min(h) / 2.0) - 1.0, 0.0, 2.0 * PI);
        let _ = cr.fill();
    });
    area
}

/// One bar of [`ranked_bars`]: its label, its length as a fraction of the
/// longest bar, and the value printed beside it.
pub(crate) struct ChartBar {
    pub label: String,
    pub fraction: f64,
    pub value: String,
}

/// One column of a [`stacked_columns`] histogram: its axis label, the
/// value printed over it, a tooltip detailing it, and its segments from
/// the baseline up.
pub(crate) struct ChartColumn {
    pub label: String,
    pub value: String,
    pub tooltip: String,
    pub segments: Vec<ColumnSegment>,
}

/// One segment of a [`ChartColumn`]: its height as a fraction of the
/// tallest column, and its tone. A column is as tall as its segments
/// together.
pub(crate) struct ColumnSegment {
    pub fraction: f64,
    pub tone: ChartTone,
}

/// A histogram over an ordered axis, each column stacked from its
/// segments. Each column is one cell of a homogeneous grid — its value
/// over the column, the axis label below — so the columns line up exactly
/// without any per-pixel alignment.
pub(crate) fn stacked_columns(columns: Vec<ChartColumn>) -> gtk::Widget {
    let grid = gtk::Grid::new();
    grid.set_column_homogeneous(true);
    grid.set_column_spacing(6);
    grid.set_row_spacing(4);
    grid.set_hexpand(true);

    for (index, column) in columns.into_iter().enumerate() {
        let col = index as i32;

        // The value rides just above its column, both at the foot of the
        // row, so the columns share a baseline whatever their height.
        let stack = gtk::Box::new(gtk::Orientation::Vertical, 2);
        stack.set_valign(gtk::Align::End);
        stack.set_tooltip_text(Some(&column.tooltip));
        let value = gtk::Label::new(Some(&column.value));
        value.add_css_class("statistics-bar-value");
        value.set_halign(gtk::Align::Center);
        stack.append(&value);
        stack.append(&column_canvas(column.segments));
        grid.attach(&stack, col, 0, 1, 1);

        let label = gtk::Label::new(Some(&column.label));
        label.add_css_class("statistics-axis-label");
        label.set_halign(gtk::Align::Center);
        label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        label.set_max_width_chars(8);
        grid.attach(&label, col, 1, 1, 1);
    }

    grid.upcast()
}

/// How many characters a ranking in a half-width card shows of a label.
pub(crate) const RANKED_LABEL_CHARS: i32 = 16;

/// A ranking: one row per entry, its label, a horizontal bar as long as
/// its share of the longest, and its value right-aligned. Each entry is
/// a category and takes its own hue. A label longer than `label_chars`
/// is ellipsized.
pub(crate) fn ranked_bars(bars: Vec<ChartBar>, label_chars: i32) -> gtk::Widget {
    let grid = gtk::Grid::new();
    grid.set_column_spacing(12);
    grid.set_row_spacing(10);
    grid.set_hexpand(true);
    grid.set_valign(gtk::Align::Center);

    let count = bars.len();
    for (index, bar) in bars.iter().enumerate() {
        let row = index as i32;

        let label = gtk::Label::new(Some(&bar.label));
        label.add_css_class("statistics-legend-label");
        label.set_xalign(0.0);
        label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        label.set_max_width_chars(label_chars);
        grid.attach(&label, 0, row, 1, 1);

        let canvas = ranked_bar_canvas(bar.fraction, ChartTone::category(index, count));
        canvas.set_hexpand(true);
        canvas.set_valign(gtk::Align::Center);
        grid.attach(&canvas, 1, row, 1, 1);

        let value = gtk::Label::new(Some(&bar.value));
        value.add_css_class("statistics-legend-value");
        value.set_xalign(1.0);
        grid.attach(&value, 2, row, 1, 1);
    }

    grid.upcast()
}

/// A histogram column [`COLUMN_HEIGHT`] tall at full scale, its segments
/// stacked from the baseline up. The top is rounded, the foot square, so
/// the columns read as grown from a common baseline.
fn column_canvas(segments: Vec<ColumnSegment>) -> gtk::DrawingArea {
    let total: f64 = segments
        .iter()
        .map(|segment| segment.fraction.max(0.0))
        .sum();
    let area = gtk::DrawingArea::new();
    area.add_css_class("statistics-vbar");
    area.set_content_height((total.min(1.0) * f64::from(COLUMN_HEIGHT)).round() as i32);
    area.set_hexpand(true);
    area.set_draw_func(move |area, cr, width, height| {
        let w = width as f64;
        let h = height as f64;
        if w <= 0.0 || h <= 0.0 || total <= 0.0 {
            return;
        }
        let accent = area.color();
        let radius = BAR_FILL_RADIUS.min(w / 2.0).min(h / 2.0);
        cr.new_sub_path();
        cr.move_to(0.0, h);
        cr.arc(radius, radius, radius, PI, 1.5 * PI);
        cr.arc(w - radius, radius, radius, 1.5 * PI, 2.0 * PI);
        cr.line_to(w, h);
        cr.close_path();
        cr.clip();
        // Segment edges snap to whole pixels so adjacent segments meet
        // without an antialiased seam between them.
        let mut stacked = 0.0;
        let mut bottom = h;
        for segment in &segments {
            stacked += segment.fraction.max(0.0);
            let top = h - (h * stacked / total).round();
            if top < bottom {
                cr.rectangle(0.0, top, w, bottom - top);
                segment.tone.set_source(cr, accent);
                let _ = cr.fill();
                bottom = top;
            }
        }
    });
    area
}

/// A ranked bar in `tone`, [`RANKED_BAR_HEIGHT`] tall, filling `fraction`
/// of its width. Its right end is rounded, its left end square.
fn ranked_bar_canvas(fraction: f64, tone: ChartTone) -> gtk::DrawingArea {
    let fraction = fraction.clamp(0.0, 1.0);
    let area = gtk::DrawingArea::new();
    area.add_css_class("statistics-vbar");
    area.set_content_height(RANKED_BAR_HEIGHT);
    area.set_draw_func(move |area, cr, width, height| {
        let w = width as f64 * fraction;
        let h = height as f64;
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        tone.set_source(cr, area.color());
        let radius = BAR_FILL_RADIUS.min(w / 2.0).min(h / 2.0);
        cr.new_sub_path();
        cr.move_to(0.0, 0.0);
        cr.arc(w - radius, radius, radius, 1.5 * PI, 2.0 * PI);
        cr.arc(w - radius, h - radius, radius, 0.0, 0.5 * PI);
        cr.line_to(0.0, h);
        cr.close_path();
        let _ = cr.fill();
    });
    area
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hsl_round_trips() {
        for &(r, g, b) in &[
            (0.2, 0.5, 0.8),
            (0.9, 0.1, 0.3),
            (0.5, 0.5, 0.5),
            (0.0, 0.0, 0.0),
            (1.0, 1.0, 1.0),
        ] {
            let (h, s, l) = rgb_to_hsl(r, g, b);
            let (r2, g2, b2) = hsl_to_rgb(h, s, l);
            assert!((r - r2).abs() < 1e-9, "r: {r} != {r2}");
            assert!((g - g2).abs() < 1e-9, "g: {g} != {g2}");
            assert!((b - b2).abs() < 1e-9, "b: {b} != {b2}");
        }
    }

    #[test]
    fn categories_spread_evenly_around_the_wheel() {
        assert_eq!(ChartTone::category(0, 1), ChartTone::Category(0.0));
        assert_eq!(ChartTone::category(0, 4), ChartTone::Category(0.0));
        assert_eq!(ChartTone::category(1, 4), ChartTone::Category(90.0));
        assert_eq!(ChartTone::category(3, 4), ChartTone::Category(270.0));
    }

    #[test]
    fn categorical_color_stays_in_gamut() {
        let accent = gdk::RGBA::new(0.2, 0.5, 0.9, 1.0);
        for step in 0..8 {
            let (r, g, b) = categorical_color(accent, step as f64 * 45.0);
            for channel in [r, g, b] {
                assert!(
                    (0.0..=1.0).contains(&channel),
                    "channel out of range: {channel}"
                );
            }
        }
    }
}

/// Widget smoke test: builds each primitive with sample data, maps them,
/// and spins the loop, proving the widget machinery and CSS classes hold
/// together without a panic.
#[cfg(test)]
mod widget_smoke {
    use super::*;

    #[test]
    fn primitives_build_and_map() {
        crate::test_support::with_gtk(|| {
            let donut = donut(
                vec![
                    DonutSlice {
                        label: "House".to_owned(),
                        fraction: 0.5,
                        value: "50 (50%)".to_owned(),
                        tone: ChartTone::category(0, 2),
                    },
                    DonutSlice {
                        label: "Techno".to_owned(),
                        fraction: 0.3,
                        value: "30 (30%)".to_owned(),
                        tone: ChartTone::category(1, 2),
                    },
                    DonutSlice {
                        label: "Other (3 genres)".to_owned(),
                        fraction: 0.2,
                        value: "20 (20%)".to_owned(),
                        tone: ChartTone::Muted,
                    },
                ],
                Some("100\ntracks".to_owned()),
            );
            let sample_bars = || {
                vec![
                    ChartBar {
                        label: "1990s".to_owned(),
                        fraction: 1.0,
                        value: "40".to_owned(),
                    },
                    ChartBar {
                        label: "2000s".to_owned(),
                        fraction: 0.5,
                        value: "20".to_owned(),
                    },
                ]
            };
            let sample_columns = vec![
                ChartColumn {
                    label: "1990s".to_owned(),
                    value: "40".to_owned(),
                    tooltip: "House: 30\nOther: 10".to_owned(),
                    segments: vec![
                        ColumnSegment {
                            fraction: 0.75,
                            tone: ChartTone::category(0, 2),
                        },
                        ColumnSegment {
                            fraction: 0.25,
                            tone: ChartTone::Muted,
                        },
                    ],
                },
                ChartColumn {
                    label: "2000s".to_owned(),
                    value: "20".to_owned(),
                    tooltip: "Techno: 20".to_owned(),
                    segments: vec![ColumnSegment {
                        fraction: 0.5,
                        tone: ChartTone::category(1, 2),
                    }],
                },
            ];
            let column = gtk::Box::new(gtk::Orientation::Vertical, 8);
            column.append(&donut);
            column.append(&stacked_columns(sample_columns));
            column.append(&ranked_bars(sample_bars(), RANKED_LABEL_CHARS));

            let window = gtk::Window::new();
            window.set_default_size(420, 480);
            window.set_child(Some(&column));
            window.set_visible(true);

            let ctx = gtk::glib::MainContext::default();
            let mut spins = 0;
            while ctx.iteration(false) && spins < 200 {
                spins += 1;
            }

            window.set_child(None::<&gtk::Widget>);
            window.destroy();
        });
    }
}
