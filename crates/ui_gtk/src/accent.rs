// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::cell::RefCell;

use gtk::prelude::*;
use gtk::{gdk, gio};

const INTERFACE_SCHEMA: &str = "org.gnome.desktop.interface";
const ACCENT_COLOR_KEY: &str = "accent-color";

thread_local! {
    static ACCENT_WATCH: RefCell<Option<AccentWatch>> = const { RefCell::new(None) };
}

struct AccentWatch {
    _settings: gio::Settings,
    _provider: gtk::CssProvider,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct AccentPalette {
    background: &'static str,
    foreground: &'static str,
}

/// The palette used when the desktop publishes no accent color: the GTK
/// theme's own selection colors, so a theme whose selection is not blue
/// keeps its look while Sustain's custom surfaces still follow it.
const THEME_SELECTION: AccentPalette = AccentPalette {
    background: "@theme_selected_bg_color",
    foreground: "@theme_selected_fg_color",
};

pub(crate) fn install_accent_css() {
    let Some(display) = gdk::Display::default() else {
        return;
    };
    let settings = accent_settings();

    let provider = gtk::CssProvider::new();
    gtk::style_context_add_provider_for_display(
        &display,
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1,
    );
    provider.load_from_string(&accent_css(palette_for(settings.as_ref())));

    let Some(settings) = settings else {
        return;
    };
    let provider_for_settings = provider.clone();
    settings.connect_changed(Some(ACCENT_COLOR_KEY), move |settings, _key| {
        provider_for_settings.load_from_string(&accent_css(palette_for(Some(settings))));
    });

    ACCENT_WATCH.with(|watch| {
        watch.replace(Some(AccentWatch {
            _settings: settings,
            _provider: provider,
        }));
    });
}

/// The palette for the desktop's accent setting, or the theme's own
/// selection colors when the desktop publishes none.
fn palette_for(settings: Option<&gio::Settings>) -> AccentPalette {
    settings.map_or(THEME_SELECTION, |settings| {
        accent_palette(&settings.string(ACCENT_COLOR_KEY))
    })
}

fn accent_settings() -> Option<gio::Settings> {
    accent_settings_from(
        &gio::SettingsSchemaSource::default()?,
        gio::SettingsBackend::NONE,
    )
}

/// The interface settings holding the accent color, if `schema_source` has
/// them. The `accent-color` key arrived in gsettings-desktop-schemas 47;
/// reading it from an older interface schema aborts the process, so a
/// schema without it counts as absent. `backend` is the desktop's default
/// one when `None`.
fn accent_settings_from(
    schema_source: &gio::SettingsSchemaSource,
    backend: Option<&gio::SettingsBackend>,
) -> Option<gio::Settings> {
    let schema = schema_source
        .lookup(INTERFACE_SCHEMA, true)
        .filter(|schema| schema.has_key(ACCENT_COLOR_KEY))?;
    Some(gio::Settings::new_full(&schema, backend, None))
}

fn accent_palette(accent_name: &str) -> AccentPalette {
    match accent_name {
        "teal" => AccentPalette {
            background: "#2190a4",
            foreground: "#ffffff",
        },
        "green" => AccentPalette {
            background: "#3a944a",
            foreground: "#ffffff",
        },
        "yellow" => AccentPalette {
            background: "#c88800",
            foreground: "#000000",
        },
        "orange" => AccentPalette {
            background: "#ed5b00",
            foreground: "#ffffff",
        },
        "red" => AccentPalette {
            background: "#e62d42",
            foreground: "#ffffff",
        },
        "pink" => AccentPalette {
            background: "#d56199",
            foreground: "#ffffff",
        },
        "purple" => AccentPalette {
            background: "#9141ac",
            foreground: "#ffffff",
        },
        "slate" => AccentPalette {
            background: "#6f8396",
            foreground: "#ffffff",
        },
        _ => AccentPalette {
            background: "#3584e4",
            foreground: "#ffffff",
        },
    }
}

fn accent_css(palette: AccentPalette) -> String {
    format!(
        r#"
        .now-playing-side-icon-active {{
            color: {background};
            opacity: 1;
        }}

        .track-table-status-playing {{
            color: {background};
        }}

        columnview.track-table listview row:selected {{
            background-color: {background};
            background-image: none;
        }}

        columnview.track-table listview row:selected .track-table-cell {{
            color: {foreground};
        }}

        columnview.track-table listview row:selected .track-table-status-playing {{
            color: {foreground};
        }}

        button.suggested-action:not(:disabled) {{
            background-color: {background};
            background-image: none;
            color: {foreground};
        }}

        button.suggested-action:not(:disabled):hover {{
            background-color: shade({background}, 1.10);
            background-image: none;
            color: {foreground};
        }}

        button.suggested-action:not(:disabled):active,
        button.suggested-action:not(:disabled):checked {{
            background-color: shade({background}, 0.90);
            background-image: none;
            color: {foreground};
        }}

        /* A notification's buttons, flat, in the accent. */
        button.flat.task-status-button {{
            color: {background};
        }}

        button.flat.task-status-button:hover {{
            background-color: alpha({background}, 0.12);
        }}

        button.flat.task-status-button:active {{
            background-color: alpha({background}, 0.2);
        }}

        /* A segmented switch (app.css): the checked choice, in the accent. */
        .segmented-switch > button:checked {{
            background-color: {background};
            background-image: none;
            color: {foreground};
        }}

        /* Sidebar selection. Two row populations need the accent fill:
           standalone rows under Library/Devices carry `.playlist-sidebar-row`
           and get `.selected` toggled in code; playlist rows live inside a
           `gtk::ListView` whose `row:selected` pseudoclass is managed by GTK.
           Painting both with the same accent keeps the sections visually
           uniform and matches the track table's selection colour. A
           playlist row paints its frame, not the list row, so both take
           the frame's rounded pill. */
        .playlist-sidebar-row.selected {{
            background-color: {background};
            color: {foreground};
        }}

        .playlist-sidebar-row.selected .playlist-sidebar-icon,
        .playlist-sidebar-row.selected label {{
            color: {foreground};
        }}

        listview.playlist-sidebar-list > row:selected > .playlist-sidebar-row {{
            background-color: {background};
            color: {foreground};
        }}

        listview.playlist-sidebar-list > row:selected .playlist-sidebar-icon,
        listview.playlist-sidebar-list > row:selected label {{
            color: {foreground};
        }}

        /* The Artists view's artist list selects like the sidebar. */
        listview.artist-list > row:selected {{
            background-color: {background};
            color: {foreground};
        }}

        listview.artist-list > row:selected label,
        listview.artist-list > row:selected .artist-thumbnail {{
            color: {foreground};
        }}

        /* A playlist or artist popover is parented below its anchor row, so
           the broad selected-row label rules above also reach into the menu.
           Restore theme foreground inside the popover: selected-row contrast
           belongs to the row, not to the separate popover surface. */
        .playlist-sidebar-row.selected popover,
        .playlist-sidebar-row.selected popover label,
        listview.playlist-sidebar-list > row:selected popover,
        listview.playlist-sidebar-list > row:selected popover label,
        listview.artist-list > row:selected popover,
        listview.artist-list > row:selected popover label {{
            color: @theme_fg_color;
        }}

        .playlist-sidebar-row:drop(active) {{
            background-color: transparent;
            background-image: none;
        }}

        .playlist-sidebar-row.sidebar-drop-above {{
            box-shadow: inset 0 2px 0 0 {background};
        }}

        .playlist-sidebar-row.sidebar-drop-below {{
            box-shadow: inset 0 -2px 0 0 {background};
        }}

        .playlist-sidebar-row.sidebar-drop-into {{
            background-color: transparent;
            background-image: none;
            box-shadow: inset 0 0 0 2px {background};
        }}

        .library-drop-indicator.library-drop-active {{
            box-shadow: inset 0 0 0 2px {background};
        }}
        "#,
        background = palette.background,
        foreground = palette.foreground,
    )
}

#[cfg(test)]
mod tests {
    use gtk::gio;

    use super::{AccentPalette, accent_css, accent_palette, accent_settings_from, palette_for};

    /// A schema source holding only an interface schema with `keys`, as an
    /// installed gsettings-desktop-schemas of some version would.
    fn interface_schema_source(
        name: &str,
        keys: &str,
    ) -> (std::path::PathBuf, gio::SettingsSchemaSource) {
        let directory = std::env::temp_dir().join(format!(
            "sustain_accent_schema_{}_{name}",
            std::process::id()
        ));
        std::fs::create_dir_all(&directory).expect("create schema directory");
        std::fs::write(
            directory.join("org.gnome.desktop.interface.gschema.xml"),
            format!(
                r#"<schemalist><schema id="org.gnome.desktop.interface" path="/org/gnome/desktop/interface/">{keys}</schema></schemalist>"#
            ),
        )
        .expect("write schema");
        let status = std::process::Command::new("glib-compile-schemas")
            .arg(&directory)
            .status()
            .expect("run glib-compile-schemas");
        assert!(status.success(), "glib-compile-schemas failed");
        let source = gio::SettingsSchemaSource::from_directory(&directory, None, false)
            .expect("load compiled schemas");
        (directory, source)
    }

    #[test]
    fn an_interface_schema_older_than_accent_colors_counts_as_absent() {
        let color_scheme =
            r#"<key name="color-scheme" type="s"><default>'default'</default></key>"#;
        let (older, older_source) = interface_schema_source("older", color_scheme);
        let (current, current_source) = interface_schema_source(
            "current",
            &format!(
                r#"{color_scheme}<key name="accent-color" type="s"><default>'blue'</default></key>"#
            ),
        );

        // In memory: a test reads no desktop settings, and builds no
        // dconf backend off the GTK thread (#384).
        let backend = gio::memory_settings_backend_new();
        assert!(accent_settings_from(&older_source, Some(&backend)).is_none());
        assert!(accent_settings_from(&current_source, Some(&backend)).is_some());
        std::fs::remove_dir_all(older).expect("remove schema directory");
        std::fs::remove_dir_all(current).expect("remove schema directory");
    }

    #[test]
    fn without_a_desktop_accent_the_theme_selection_colors_are_used() {
        let css = accent_css(palette_for(None));

        assert!(css.contains("background-color: @theme_selected_bg_color;"));
        assert!(css.contains("color: @theme_selected_fg_color;"));
        assert!(!css.contains('#'), "no hard-coded color: {css}");
    }

    #[test]
    fn accent_palette_uses_gnome_green() {
        assert_eq!(
            accent_palette("green"),
            AccentPalette {
                background: "#3a944a",
                foreground: "#ffffff",
            }
        );
    }

    #[test]
    fn accent_palette_falls_back_to_gnome_blue() {
        assert_eq!(
            accent_palette("unknown"),
            AccentPalette {
                background: "#3584e4",
                foreground: "#ffffff",
            }
        );
    }

    #[test]
    fn accent_css_styles_active_icon_and_selected_table_cells() {
        let css = accent_css(accent_palette("green"));

        assert!(css.contains(".now-playing-side-icon-active"));
        assert!(css.contains("row:selected .track-table-cell"));
        assert!(css.contains(".track-table-status-playing"));
        assert!(css.contains("#3a944a"));
    }

    #[test]
    fn accent_css_paints_sidebar_selection() {
        let css = accent_css(accent_palette("green"));

        assert!(css.contains(".playlist-sidebar-row.selected"));
        assert!(
            css.contains("listview.playlist-sidebar-list > row:selected > .playlist-sidebar-row")
        );
        assert!(css.contains("#3a944a"));
        assert!(css.contains("#ffffff"));
    }

    #[test]
    fn accent_css_restores_theme_text_inside_selected_row_popovers() {
        let css = accent_css(accent_palette("green"));

        assert!(css.contains("listview.playlist-sidebar-list > row:selected popover label"));
        assert!(css.contains("listview.artist-list > row:selected popover label"));
        assert!(css.contains("color: @theme_fg_color"));
    }

    #[test]
    fn accent_css_paints_suggested_action_buttons() {
        let css = accent_css(accent_palette("green"));

        assert!(css.contains("button.suggested-action:not(:disabled)"));
        assert!(css.contains("button.suggested-action:not(:disabled):hover"));
        assert!(css.contains("button.suggested-action:not(:disabled):active"));
        assert!(css.contains("#3a944a"));
    }
}
