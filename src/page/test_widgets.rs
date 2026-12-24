/* SPDX-License-Identifier: GPL-3.0-or-later */

//! Helpers for tests that show pages in a real window.

use gtk::glib;
use gtk::prelude::*;

pub fn wait_until(what: &str, condition: impl Fn() -> bool) {
    let context = glib::MainContext::default();
    let start = std::time::Instant::now();
    while !condition() {
        assert!(start.elapsed().as_secs() < 5, "Timeout: {what}");
        if !context.iteration(false) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}

/// All mapped, that is actually shown, widgets of type `T` on `page`.
pub fn shown<T: IsA<gtk::Widget>>(page: &impl IsA<gtk::Widget>) -> Vec<T> {
    let mut found = Vec::new();
    let mut child = page.first_child();
    while let Some(widget) = child {
        found.extend(shown(&widget));
        child = widget.next_sibling();
        if widget.is_mapped() {
            found.extend(widget.downcast::<T>());
        }
    }
    found
}

pub fn button(page: &impl IsA<gtk::Widget>, label: &str) -> Option<gtk::Button> {
    shown::<gtk::Button>(page)
        .into_iter()
        .find(|button| button.label().is_some_and(|l| l == label) && button.is_sensitive())
}
