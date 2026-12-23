/* SPDX-License-Identifier: GPL-3.0-or-later */

mod qr_code;

use adw::subclass::prelude::*;

use gettextrs::gettext;
use gtk::glib;
use gtk::prelude::*;
use log::warn;

use crate::osinfo::OsInfoCallbacks;
use crate::page::base::{BasePage, BasePageExt, BasePageImpl};

glib::wrapper! {
    pub struct RecoveryKeyPage(ObjectSubclass<imp::RecoveryKeyPage>)
        @extends gtk::Widget, adw::NavigationPage, BasePage,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl RecoveryKeyPage {
    pub fn new() -> Self {
        glib::Object::new()
    }
}

mod imp {
    use super::*;

    use crate::interfaces::CryptEnroll;
    use adw::prelude::AdwDialogExt;
    use std::cell::OnceCell;

    #[derive(Debug, Default, gtk::CompositeTemplate)]
    #[template(file = "src/page/recovery_key/recovery_key_page.blp")]
    pub struct RecoveryKeyPage {
        #[template_child]
        recovery_key_label: TemplateChild<gtk::Label>,
        #[template_child]
        error_label: TemplateChild<gtk::Label>,
        #[template_child]
        retry_btn: TemplateChild<gtk::Button>,
        #[template_child]
        confirm_btn: TemplateChild<gtk::CheckButton>,
        #[template_child]
        qr_code_dialog_btn: TemplateChild<gtk::Button>,
        #[template_child]
        qr_code_dialog: TemplateChild<adw::Dialog>,
        #[template_child]
        qr_code_picture: TemplateChild<gtk::Picture>,
        recovery_key: OnceCell<String>,
        interface: OnceCell<CryptEnroll>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for RecoveryKeyPage {
        const NAME: &'static str = "SetupRecoveryKeyPage";
        type Type = super::RecoveryKeyPage;
        type ParentType = BasePage;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
            klass.bind_template_callbacks();

            qr_code::QRCodePaintable::static_type();
            OsInfoCallbacks::bind_template_callbacks(klass);
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for RecoveryKeyPage {
        fn constructed(&self) {
            self.parent_constructed();
            glib::spawn_future_local(glib::clone!(
                #[weak(rename_to = this)]
                self,
                async move {
                    this.set_recovery_key().await;
                }
            ));
        }
    }
    impl WidgetImpl for RecoveryKeyPage {}
    impl NavigationPageImpl for RecoveryKeyPage {}
    impl BasePageImpl for RecoveryKeyPage {}

    #[gtk::template_callbacks]
    impl RecoveryKeyPage {
        fn interface(&self) -> &CryptEnroll {
            self.interface.get_or_init(CryptEnroll::new)
        }

        /// Replace the real service. Has to be called before the main loop runs.
        #[cfg(test)]
        pub fn set_interface(&self, interface: CryptEnroll) {
            self.interface.set(interface).unwrap();
        }

        async fn set_recovery_key(&self) {
            let recovery_key = match self.interface().make_recovery_key().await {
                Ok(recovery_key) => recovery_key,
                Err(error) => {
                    warn!("Unable to create recovery key via systemd-cryptenroll: {error}");
                    self.show_error(
                        &gettext("Could not generate a recovery key. Setup cannot continue."),
                        &error,
                    );
                    self.retry_btn.set_visible(true);
                    return;
                }
            };

            self.recovery_key_label.set_label(&recovery_key);
            self.recovery_key.set(recovery_key).unwrap();
            self.qr_code_dialog_btn.set_sensitive(true);
            self.confirm_btn.set_sensitive(true);
        }

        /// The empty password is only wiped once the recovery key is enrolled
        fn show_error(&self, message: &str, error: &anyhow::Error) {
            let warning = gettext("The encrypted disk may still unlock with an empty passphrase.");
            self.error_label.set_label(&format!("{message} {warning}\n\n{error}"));
            self.error_label.set_visible(true);
        }

        #[template_callback]
        async fn retry(&self) {
            self.retry_btn.set_visible(false);
            self.error_label.set_visible(false);
            self.set_recovery_key().await;
        }

        #[template_callback]
        fn show_qr_code_dialog(&self) {
            let color = self.obj().color();
            let paintable = qr_code::QRCodePaintable::new(
                // The dialog is never created when we don't have a recovery key
                self.recovery_key.get().unwrap(),
                color,
            );
            self.qr_code_picture.set_paintable(Some(&paintable));
            self.qr_code_dialog.present(Some(&*self.obj()));
        }

        #[template_callback]
        fn close_qr_code_dialog(&self) {
            self.qr_code_dialog.close();
        }

        #[template_callback]
        async fn on_done(&self) {
            let Some(recovery_key) = self.recovery_key.get() else {
                return;
            };
            // Unsetting it disables the done button. A second click that is already on its way must
            // not enroll again.
            if !self.confirm_btn.is_active() {
                return;
            }
            self.confirm_btn.set_sensitive(false);
            self.confirm_btn.set_active(false);
            self.error_label.set_visible(false);

            // FIXME: Get the node we need to set the recovery key dynamically
            let node = "/dev/disk/by-label/root";
            match self.interface().enroll_recovery_key(node, recovery_key).await {
                Ok(()) => self.obj().go_next(),
                Err(error) => {
                    warn!("Unable to enroll recovery key via systemd-cryptenroll: {error}");
                    self.show_error(
                        &gettext("The recovery key could not be set up. Keep your backup and do not restart yet."),
                        &error,
                    );
                    self.confirm_btn.set_sensitive(true);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::io::Write;
    use std::os::unix::net::UnixStream;
    use std::path::PathBuf;
    use std::thread::JoinHandle;

    use crate::interfaces::fake_server::fake_service;
    use crate::interfaces::CryptEnroll;
    use crate::page::test_widgets::{button, shown, wait_until};
    use crate::page::DonePage;
    use crate::window::Window;

    const KEY: &str = r#"{"parameters":{"recoveryKey":"dehg-gntv"}}"#;
    const SLOT: &str = r#"{"parameters":{"slot":1,"type":"password"}}"#;
    const ENROLLED: &str =
        r#"{"parameters":{"slot":2,"wipedSlots":[1],"recoveryKey":"dehg-gntv"}}"#;
    const EIO: &str = r#"{"error":"io.systemd.System","parameters":{"errnoName":"EIO"}}"#;

    struct Fixture {
        window: Window,
        page: RecoveryKeyPage,
        socket: PathBuf,
        server: JoinHandle<Vec<String>>,
    }

    impl Fixture {
        /// Shows the page in Setup's window, with only the done page after it.
        fn new(name: &str, connections: &'static [&'static [&'static [&'static str]]]) -> Self {
            adw::init().unwrap();
            let socket = std::env::temp_dir().join(format!(
                "gnome-setup-cryptenroll-{}-{name}",
                std::process::id()
            ));
            let server = fake_service(&socket, connections);

            let page = RecoveryKeyPage::new();
            page.imp().set_interface(CryptEnroll::with_socket(&socket));

            let window: Window = glib::Object::new();
            window.imp().pages.replace(vec!["installer-done".into()]);
            window.imp().pushed_pages.take();
            window.imp().nav.replace(&[page.clone().upcast()]);
            window.present();
            Self {
                window,
                page,
                socket,
                server,
            }
        }

        fn shows(&self, text: &str) -> bool {
            shown::<gtk::Label>(&self.page).iter().any(|label| label.label().contains(text))
        }

        fn confirm_btn(&self) -> gtk::CheckButton {
            shown(&self.page).remove(0)
        }

        fn confirm_and_click_done(&self) {
            wait_until("the key can be confirmed", || {
                self.confirm_btn().is_sensitive()
            });
            self.confirm_btn().set_active(true);
            button(&self.page, "_Done").unwrap().emit_clicked();
        }

        fn is_done(&self) -> bool {
            self.window.imp().nav.visible_page().is_some_and(|page| page.is::<DonePage>())
        }

        /// Returns the calls the service received.
        fn finish(self) -> Vec<String> {
            self.window.destroy();
            std::fs::remove_file(&self.socket).unwrap();
            self.server.join().unwrap()
        }
    }

    #[gtk::test]
    fn a_failed_key_generation_is_shown_and_can_be_retried() {
        let test = Fixture::new("generate", &[&[&[EIO]], &[&[KEY]]]);
        wait_until("the error is shown", || test.shows("EIO"));
        assert!(test.shows("empty passphrase"));
        // There is nothing to back up or to enroll
        assert!(!test.confirm_btn().is_sensitive());
        assert!(button(&test.page, "_Done").is_none());

        button(&test.page, "_Retry").unwrap().emit_clicked();
        wait_until("the key is shown", || test.shows("dehg-gntv"));
        assert!(!test.shows("EIO"));
        assert!(button(&test.page, "_Retry").is_none());
        assert!(test.confirm_btn().is_sensitive());

        test.finish();
    }

    #[gtk::test]
    fn a_failed_enrollment_is_shown_and_can_be_retried() {
        let test = Fixture::new(
            "enroll",
            &[&[&[KEY]], &[&[SLOT], &[EIO]], &[&[SLOT], &[ENROLLED]]],
        );
        test.confirm_and_click_done();
        wait_until("the error is shown", || test.shows("EIO"));
        assert!(test.shows("empty passphrase"));
        assert!(!test.is_done());

        test.confirm_and_click_done();
        wait_until("the done page is shown", || test.is_done());

        // Both times with the key that the user backed up
        let calls = test.finish();
        let enrolled: Vec<_> = calls.iter().filter(|call| call.contains(".Enroll\"")).collect();
        assert_eq!(enrolled.len(), 2, "{calls:?}");
        assert!(
            enrolled.iter().all(|call| call.contains("dehg-gntv")),
            "{calls:?}"
        );
    }

    #[gtk::test]
    fn a_second_click_does_not_enroll_again() {
        let test = Fixture::new("click", &[&[&[KEY]], &[&[SLOT], &[ENROLLED]], &[&[]]]);
        wait_until("the key can be confirmed", || {
            test.confirm_btn().is_sensitive()
        });
        test.confirm_btn().set_active(true);
        let done_btn = button(&test.page, "_Done").unwrap();
        done_btn.emit_clicked();
        done_btn.emit_clicked();
        wait_until("the done page is shown", || test.is_done());

        // The next connection is this one, and not one of the second click
        let mut connection = UnixStream::connect(&test.socket).unwrap();
        connection.write_all(b"next\0").unwrap();
        let calls = test.finish();
        assert_eq!(calls.last().unwrap(), "next", "{calls:?}");
    }
}
