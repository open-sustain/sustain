// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! Draws Sustain with GTK's light or dark appearance, or as the desktop
//! asks.

use gtk::glib;
use gtk::prelude::*;
use sustain_app_runtime::Appearance;

/// GTK's setting for the light or dark appearance, since GTK 4.20. GTK
/// fills it with the desktop's style; a value the application sets
/// overrides that, and resetting the setting hands it back to the
/// desktop.
const INTERFACE_COLOR_SCHEME: &str = "gtk-interface-color-scheme";

/// GTK's preference for its dark theme, the only light/dark setting of
/// GTK before 4.20. A desktop asks for dark there through GTK's own
/// configuration (`settings.ini`, XSettings), which fills it.
const PREFER_DARK_THEME: &str = "gtk-application-prefer-dark-theme";

/// Applies `appearance` to every Sustain window, now and on every later
/// change of the desktop's style.
///
/// GTK 4.18 has no interface color scheme and does not see the desktop's
/// style: there Light and Dark set GTK's dark-theme preference, and
/// Follow System leaves it to the desktop's GTK configuration (#448).
/// The color scheme is looked up by name because Sustain builds against
/// GTK 4.18.
pub(crate) fn apply_appearance(appearance: Appearance) {
    let Some(settings) = gtk::Settings::default() else {
        return;
    };
    match settings.find_property(INTERFACE_COLOR_SCHEME) {
        Some(color_scheme) => apply_color_scheme(&settings, &color_scheme, appearance),
        None => apply_prefer_dark_theme(&settings, appearance),
    }
}

fn apply_prefer_dark_theme(settings: &gtk::Settings, appearance: Appearance) {
    match appearance {
        Appearance::FollowSystem => settings.reset_property(PREFER_DARK_THEME),
        Appearance::Light => settings.set_gtk_application_prefer_dark_theme(false),
        Appearance::Dark => settings.set_gtk_application_prefer_dark_theme(true),
    }
}

fn apply_color_scheme(
    settings: &gtk::Settings,
    color_scheme: &glib::ParamSpec,
    appearance: Appearance,
) {
    let nick = match appearance {
        Appearance::FollowSystem => {
            settings.reset_property(INTERFACE_COLOR_SCHEME);
            return;
        }
        Appearance::Light => "light",
        Appearance::Dark => "dark",
    };
    let value = glib::EnumClass::with_type(color_scheme.value_type())
        .and_then(|scheme| scheme.to_value_by_nick(nick));
    if let Some(value) = value {
        settings.set_property_from_value(INTERFACE_COLOR_SCHEME, &value);
    }
}

#[cfg(test)]
mod tests {
    use gtk::prelude::*;
    use sustain_app_runtime::Appearance;

    use super::apply_appearance;
    use crate::test_support::with_gtk;

    /// The label's text colour: dark on the light appearance, light on
    /// the dark one.
    fn text_is_light(label: &gtk::Label) -> bool {
        let context = gtk::glib::MainContext::default();
        while context.iteration(false) {}
        label.color().red() > 0.5
    }

    #[test]
    fn the_appearance_draws_light_or_dark_and_follow_system_hands_it_back() {
        with_gtk(|| {
            let window = gtk::Window::new();
            let label = gtk::Label::new(Some("Sustain"));
            window.set_child(Some(&label));
            window.present();
            let desktop = text_is_light(&label);

            apply_appearance(Appearance::Dark);
            assert!(text_is_light(&label), "Dark draws light text");
            apply_appearance(Appearance::Light);
            assert!(!text_is_light(&label), "Light draws dark text");
            apply_appearance(Appearance::FollowSystem);
            assert_eq!(text_is_light(&label), desktop, "back to the desktop's");

            window.destroy();
        });
    }
}
