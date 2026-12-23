/* SPDX-License-Identifier: GPL-3.0-or-later */

use gio::prelude::*;
use gtk::gio;

const SCHEMA_ID: &str = "org.gnome.desktop.input-sources";

/// Switches the running session to the XKB layout `id` (`layout` or `layout+variant`).
///
/// localed only configures the installed system and new sessions. The running GNOME Shell follows
/// GSettings instead.
pub fn set_session_keyboard(id: &str) {
    // Creating `gio::Settings` for a missing schema aborts the process
    let has_schema = gio::SettingsSchemaSource::default()
        .is_some_and(|source| source.lookup(SCHEMA_ID, true).is_some());
    if !has_schema {
        log::error!("Failed to set session keyboard: schema {SCHEMA_ID} is not installed");
        return;
    }

    if let Err(e) = set_sources(&gio::Settings::new(SCHEMA_ID), id) {
        log::error!("Failed to set session keyboard: {e}");
    }

    // Make sure the write is out before the user can type on the next page or quit Setup
    gio::Settings::sync();
}

fn set_sources(settings: &gio::Settings, id: &str) -> Result<(), glib::BoolError> {
    // The chosen layout has to be the only source: GNOME Shell keeps the most recently used one
    // active for as long as it's in the list.
    settings.set_value("sources", &vec![("xkb", id)].to_variant())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sources(settings: &gio::Settings) -> Vec<(String, String)> {
        settings.value("sources").get().unwrap()
    }

    #[test]
    fn chosen_keyboard_replaces_the_session_layout() {
        let backend = gio::functions::memory_settings_backend_new();
        let settings = gio::Settings::with_backend(SCHEMA_ID, &backend);
        settings.set_value("sources", &vec![("xkb", "us")].to_variant()).unwrap();

        set_sources(&settings, "de").unwrap();
        assert_eq!(sources(&settings), [("xkb".to_owned(), "de".to_owned())]);

        // Going back and choosing another layout must not keep the previous one active
        set_sources(&settings, "de+nodeadkeys").unwrap();
        assert_eq!(
            sources(&settings),
            [("xkb".to_owned(), "de+nodeadkeys".to_owned())]
        );
    }
}
