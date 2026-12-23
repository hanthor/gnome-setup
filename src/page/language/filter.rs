/* SPDX-License-Identifier: GPL-3.0-or-later */

use gtk::prelude::*;
use gtk::subclass::prelude::*;

use std::cell::RefCell;

use crate::models::language::{tokenize_and_casefold, Language};

glib::wrapper! {
    pub struct LanguageFilter(ObjectSubclass<imp::LanguageFilter>)
        @extends gtk::Filter;
}

// https://github.com/gtk-rs/gtk-rs-core/issues/658
impl Default for LanguageFilter {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl LanguageFilter {
    pub fn set_query(&self, query: &str) {
        let prepared = tokenize_and_casefold(query);
        let change = {
            let old = &self.imp().query.borrow().0;
            #[allow(clippy::if_same_then_else)]
            if query.is_empty() {
                gtk::FilterChange::LessStrict
            } else if old.is_empty() {
                gtk::FilterChange::MoreStrict
            } else if query.starts_with(old) {
                gtk::FilterChange::MoreStrict
            } else if old.starts_with(query) {
                gtk::FilterChange::LessStrict
            } else {
                gtk::FilterChange::Different
            }
        };
        self.imp().query.replace((query.into(), prepared));
        self.changed(change);
    }
}

mod imp {
    use super::*;

    #[derive(Debug, Default)]
    pub struct LanguageFilter {
        pub(super) query: RefCell<(String, glib::StrV)>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for LanguageFilter {
        const NAME: &'static str = "SetupLanguageFilter";
        type Type = super::LanguageFilter;
        type ParentType = gtk::Filter;
    }

    impl ObjectImpl for LanguageFilter {}

    impl FilterImpl for LanguageFilter {
        fn strictness(&self) -> gtk::FilterMatch {
            if self.query.borrow().0.is_empty() {
                gtk::FilterMatch::All
            } else {
                gtk::FilterMatch::Some
            }
        }

        fn match_(&self, item: &glib::Object) -> bool {
            let query = &self.query.borrow().1;
            if query.is_empty() {
                return true;
            }

            let lang = item.downcast_ref::<Language>().unwrap();
            let lang_tokens = lang.search_tokens();

            // Like g_str_match_string, we only match if each query token is the prefix
            // of one of the language's search tokens
            'outer: for query_tok in query.iter() {
                for lang_tok in lang_tokens.iter() {
                    if lang_tok.starts_with(query_tok.as_str()) {
                        continue 'outer;
                    }
                }
                return false;
            }
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::cell::Cell;
    use std::rc::Rc;

    /// Runs `set_query` with each query in turn and returns the `FilterChange`
    /// the filter reported for the last one.
    fn last_change(queries: &[&str]) -> gtk::FilterChange {
        let filter = LanguageFilter::default();
        let change = Rc::new(Cell::new(None));
        filter.connect_changed({
            let change = change.clone();
            move |_, c| change.set(Some(c))
        });
        for query in queries {
            filter.set_query(query);
        }
        change.get().expect("set_query should emit `changed`")
    }

    #[gtk::test]
    fn first_query_is_more_strict() {
        assert_eq!(last_change(&["fr"]), gtk::FilterChange::MoreStrict);
    }

    #[gtk::test]
    fn extending_the_query_is_more_strict() {
        assert_eq!(last_change(&["fr", "fre"]), gtk::FilterChange::MoreStrict);
    }

    #[gtk::test]
    fn shortening_the_query_is_less_strict() {
        assert_eq!(last_change(&["fre", "fr"]), gtk::FilterChange::LessStrict);
    }

    #[gtk::test]
    fn clearing_the_query_is_less_strict() {
        assert_eq!(last_change(&["fre", ""]), gtk::FilterChange::LessStrict);
    }

    #[gtk::test]
    fn unrelated_query_is_different() {
        assert_eq!(last_change(&["fre", "deu"]), gtk::FilterChange::Different);
    }

    #[gtk::test]
    fn strictness_follows_query() {
        let filter = LanguageFilter::default();
        assert_eq!(filter.strictness(), gtk::FilterMatch::All);

        filter.set_query("fr");
        assert_eq!(filter.strictness(), gtk::FilterMatch::Some);

        filter.set_query("");
        assert_eq!(filter.strictness(), gtk::FilterMatch::All);
    }
}
