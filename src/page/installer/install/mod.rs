/* SPDX-License-Identifier: GPL-3.0-or-later */

use crate::page::base::{BasePage, BasePageExt, BasePageImpl};
use adw::prelude::*;
use adw::subclass::prelude::*;
use formatx::formatx;
use gettextrs::gettext;
use gtk::glib;
use log::error;
use std::cell::{Cell, RefCell};

use crate::interfaces::InstallError;
use crate::models::disk::{Disk, DiskStatus, InstallPhase};
use crate::osinfo;

glib::wrapper! {
    pub struct InstallPage(ObjectSubclass<imp::InstallPage>)
        @extends gtk::Widget, adw::NavigationPage, BasePage,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

// https://github.com/gtk-rs/gtk-rs-core/issues/658
impl Default for InstallPage {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl InstallPage {
    pub fn new(disk: &Disk, wipe: bool) -> Self {
        let page: Self = glib::Object::builder().property("disk", disk).build();

        glib::spawn_future_local(glib::clone!(
            #[weak]
            page,
            async move {
                page.install(wipe).await;
            }
        ));

        page
    }

    pub async fn install(&self, wipe: bool) {
        let Some(disk) = self.disk() else {
            return;
        };

        let handle1 = disk.connect_install_phase_notify(glib::clone!(
            #[weak(rename_to = obj)]
            self,
            move |_| {
                obj.imp().update_install_progress();
            }
        ));

        let handle2 = disk.connect_install_progress_notify(glib::clone!(
            #[weak(rename_to = obj)]
            self,
            move |_| {
                obj.imp().update_install_progress();
            }
        ));

        let result = disk.install(wipe).await;

        disk.disconnect(handle1);
        disk.disconnect(handle2);

        if let Err(error) = result {
            error!("Failed to install: {error}");
            self.imp().show_failure(&disk, wipe, &error);
            return;
        }

        self.go_next();
    }
}

/// Whether to wipe the disk when trying again after a failed installation, or `None` when that
/// can't work without asking the user first.
fn retry_wipe(wiped: bool, disk_written: bool, status: DiskStatus) -> Option<bool> {
    if !disk_written {
        // Nothing changed, so do the same again
        Some(wiped)
    } else if wiped || status == DiskStatus::Empty {
        // There is nothing on the disk but the failed installation
        Some(true)
    } else {
        // The failed installation takes up the free space, next to the data the user keeps
        None
    }
}

/// Describes a failed installation to the user, as markup. `step` is what it was doing.
fn failure_description(step: &str, error: &InstallError, can_retry: bool) -> String {
    let mut lines = Vec::new();
    if !step.is_empty() {
        let step = glib::markup_escape_text(step);
        // TRANSLATORS: {step} is the step of the installation that failed, e.g. "Wiping disk"
        lines.push(formatx!(gettext("Failed step: {step}"), step = step).unwrap());
    }
    lines.push(glib::markup_escape_text(&error.to_string()).into());
    if error.empty_password_left {
        lines.push(gettext(
            "<b>The encrypted disk may still unlock with an empty passphrase.</b> Erase it before you use it.",
        ));
    }
    if !can_retry {
        lines.push(gettext(
            "The disk contains an incomplete installation. To try again, go back and choose how to use the disk.",
        ));
    }
    lines.push(
        // TRANSLATORS: {command} is a command to run in a terminal
        formatx!(
            gettext("The full log is available with {command}"),
            command = "<tt>journalctl -b</tt>"
        )
        .unwrap(),
    );
    lines.join("\n\n")
}

mod imp {
    use super::*;

    #[derive(Debug, Default, gtk::CompositeTemplate, glib::Properties)]
    #[template(file = "src/page/installer/install/install_page.blp")]
    #[properties(wrapper_type = super::InstallPage)]
    pub struct InstallPage {
        #[template_child]
        info: TemplateChild<adw::StatusPage>,

        #[template_child]
        progress: TemplateChild<gtk::ProgressBar>,
        #[template_child]
        status: TemplateChild<gtk::Label>,

        #[template_child]
        progress_box: TemplateChild<gtk::Box>,
        #[template_child]
        failure_box: TemplateChild<gtk::Box>,
        #[template_child]
        retry_btn: TemplateChild<gtk::Button>,

        #[property(get, set)]
        disk: RefCell<Option<Disk>>,
        /// Whether to wipe the disk when trying again
        retry_wipe: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for InstallPage {
        const NAME: &'static str = "SetupInstallPage";
        type Type = super::InstallPage;
        type ParentType = BasePage;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
            klass.bind_template_callbacks();
            osinfo::OsInfoCallbacks::bind_template_callbacks(klass);
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    #[glib::derived_properties]
    impl ObjectImpl for InstallPage {
        fn constructed(&self) {
            self.parent_constructed();

            osinfo::bind_logo(self.info.get(), "icon-name");
        }
    }

    #[gtk::template_callbacks]
    impl InstallPage {
        pub fn show_failure(&self, disk: &Disk, wiped: bool, error: &InstallError) {
            let retry_wipe = retry_wipe(wiped, error.disk_written, disk.status());
            self.retry_wipe.set(retry_wipe.unwrap_or_default());
            self.retry_btn.set_visible(retry_wipe.is_some());

            // The user can go back from here, and has to be asked before wiping the disk then
            if error.disk_written && disk.status() == DiskStatus::Empty {
                disk.set_status(DiskStatus::DataDetected);
            }

            let title = gettext("Installation Failed");
            self.obj().set_title(&title);
            self.info.set_title(&title);
            self.info.set_description(Some(&failure_description(
                &self.status.label(),
                error,
                retry_wipe.is_some(),
            )));

            // This also stops the spinner
            self.progress_box.set_visible(false);
            self.failure_box.set_visible(true);
            self.obj().set_can_pop(true);
        }

        #[cfg(test)]
        pub fn retry_wipe(&self) -> bool {
            self.retry_wipe.get()
        }

        /// The window isn't deletable during the installation, which disables `window.close`
        #[template_callback]
        fn close(&self) {
            if let Some(window) = self.obj().root().and_downcast::<gtk::Window>() {
                window.close();
            }
        }

        /// Replace this page with one that installs to the same disk again
        #[template_callback]
        fn retry(&self) {
            let obj = self.obj();
            let disk = obj.disk().expect("Only an installation to a disk can fail");
            let nav = obj
                .ancestor(adw::NavigationView::static_type())
                .and_downcast::<adw::NavigationView>()
                .unwrap();

            let mut stack: Vec<adw::NavigationPage> =
                nav.navigation_stack().iter().map(|page| page.unwrap()).collect();
            stack.pop();
            stack.push(super::InstallPage::new(&disk, self.retry_wipe.get()).upcast());
            nav.replace(&stack);
        }

        pub fn update_install_progress(&self) {
            let Some(disk) = self.obj().disk() else {
                return;
            };

            match disk.install_phase() {
                InstallPhase::None => {}
                InstallPhase::WarmUp => {
                    self.status.set_label(&gettext("Getting Warmed Up..."));
                    self.progress.set_fraction(0.0);
                }
                InstallPhase::Minimizing => {
                    self.status.set_label(&gettext("Minimizing"));
                    self.progress.set_fraction(0.0);
                }
                InstallPhase::Placing => {
                    self.status.set_label(&gettext("Placing"));
                    self.progress.set_fraction(0.0);
                }
                InstallPhase::WipingDisk => {
                    self.status.set_label(&gettext("Wiping disk"));
                    self.progress.set_fraction(0.0);
                }
                InstallPhase::WipingPartition => {
                    self.status.set_label(&gettext("Wiping Partition"));
                    self.progress.set_fraction(0.0);
                }
                InstallPhase::CopyingPartition => {
                    // SysInstall gives us progress only when copying partititon
                    let percent = disk.install_progress();
                    self.status.set_label(
                        &formatx!(gettext("Copying Partition ({percent}%)"), percent = percent)
                            .unwrap(),
                    );
                    self.progress.set_fraction(percent as f64 / 100.0);
                }
                InstallPhase::FormattingPartition => {
                    self.status.set_label(&gettext("Formatting Partition"));
                    self.progress.set_fraction(1.0);
                }
                InstallPhase::AdjustingPartition => {
                    self.status.set_label(&gettext("Adjusting Partition"));
                    self.progress.set_fraction(1.0);
                }
                InstallPhase::WritingTable => {
                    self.status.set_label(&gettext("Writing Partition Table"));
                    self.progress.set_fraction(1.0);
                }
                InstallPhase::InstallBootloader => {
                    self.status.set_label(&gettext("Installing Bootloader"));
                    self.progress.set_fraction(1.0);
                }
                InstallPhase::Finished => {
                    self.status.set_label(&gettext("Finished"));
                    self.progress.set_fraction(1.0);
                }
            }
        }
    }

    impl WidgetImpl for InstallPage {}
    impl NavigationPageImpl for InstallPage {}
    impl BasePageImpl for InstallPage {}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error(empty_password_left: bool) -> InstallError {
        InstallError {
            source: anyhow::anyhow!("a <b> & c failed"),
            disk_written: true,
            empty_password_left,
        }
    }

    fn description(step: &str, error: &InstallError, can_retry: bool) -> String {
        let markup = failure_description(step, error, can_retry);
        let (_, text, _) = gtk::pango::parse_markup(&markup, '\0').unwrap();
        text.into()
    }

    #[test]
    fn retrying_never_wipes_data_the_user_keeps() {
        use DiskStatus::*;

        assert_eq!(retry_wipe(false, false, Empty), Some(false));
        assert_eq!(retry_wipe(false, false, DataDetected), Some(false));
        assert_eq!(retry_wipe(true, false, DataDetected), Some(true));

        assert_eq!(retry_wipe(true, true, DataDetected), Some(true));
        assert_eq!(retry_wipe(false, true, Empty), Some(true));
        assert_eq!(retry_wipe(false, true, DataDetected), None);
    }

    #[test]
    fn a_failure_names_the_step_the_error_and_the_log() {
        let text = description("Installing Bootloader", &error(false), true);
        assert!(text.contains("Installing Bootloader"), "{text}");
        assert!(text.contains("a <b> & c failed"), "{text}");
        assert!(text.contains("journalctl"), "{text}");
        assert!(!text.contains("empty passphrase"), "{text}");
        assert!(!text.contains("go back"), "{text}");
    }

    #[test]
    fn a_failure_warns_about_what_it_left_on_the_disk() {
        let text = description("", &error(true), false);
        assert!(text.contains("empty passphrase"), "{text}");
        assert!(text.contains("go back"), "{text}");
    }

    /// Shows an `InstallPage` the way the installer does, on top of another page.
    ///
    /// The disk doesn't exist, so the installation fails before it writes anything.
    fn install_window(wipe: bool) -> (adw::Window, adw::NavigationView) {
        adw::init().unwrap();
        BasePage::ensure_type();

        let disk: Disk = glib::Object::builder()
            .property("node", "/dev/gnome-setup-test")
            .property("status", DiskStatus::Empty)
            .build();
        let nav = adw::NavigationView::new();
        let window = adw::Window::builder().content(&nav).build();
        nav.push(&adw::NavigationPage::new(&gtk::Label::new(None), "Disk"));
        nav.push(&InstallPage::new(&disk, wipe));
        window.present();
        (window, nav)
    }

    fn install_page(nav: &adw::NavigationView) -> InstallPage {
        nav.visible_page().and_downcast().unwrap()
    }

    fn wait_until(what: &str, condition: impl Fn() -> bool) {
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
    fn shown<T: IsA<gtk::Widget>>(page: &impl IsA<gtk::Widget>) -> Vec<T> {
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

    fn button(page: &InstallPage, label: &str) -> Option<gtk::Button> {
        shown::<gtk::Button>(page)
            .into_iter()
            .find(|button| button.label().is_some_and(|l| l == label) && button.is_sensitive())
    }

    fn is_installing(page: &InstallPage) -> bool {
        shown::<gtk::Spinner>(page).iter().any(|spinner| spinner.is_spinning())
    }

    fn wait_for_failure(page: &InstallPage) {
        wait_until("the installation fails", || {
            button(page, "_Close").is_some()
        });
    }

    #[gtk::test]
    fn a_failure_stops_the_spinner_and_offers_a_way_out() {
        let (window, nav) = install_window(false);
        let page = install_page(&nav);
        wait_until("the installation is shown", || is_installing(&page));
        assert!(button(&page, "_Close").is_none());
        assert!(button(&page, "_Retry").is_none());
        assert!(!page.can_pop());

        wait_for_failure(&page);
        assert!(!is_installing(&page));
        assert!(button(&page, "_Retry").is_some());
        assert!(page.can_pop());
        let info: adw::StatusPage = shown(&page).remove(0);
        assert_eq!(info.title(), "Installation Failed");
        assert!(info.description().unwrap().contains("journalctl"));

        window.destroy();
    }

    #[gtk::test]
    fn close_closes_the_window() {
        let (window, nav) = install_window(false);
        let page = install_page(&nav);
        wait_for_failure(&page);
        // The reason why the button can't use the `window.close` action
        assert!(!window.is_deletable());

        button(&page, "_Close").unwrap().emit_clicked();
        wait_until("the window closes", || !window.is_visible());
    }

    #[gtk::test]
    fn retry_starts_a_new_installation_in_place() {
        for wipe in [false, true] {
            let (window, nav) = install_window(wipe);
            let failed = install_page(&nav);
            wait_for_failure(&failed);

            button(&failed, "_Retry").unwrap().emit_clicked();
            let retried = install_page(&nav);
            assert_ne!(retried, failed);
            assert_eq!(retried.disk(), failed.disk());
            assert_eq!(nav.navigation_stack().n_items(), 2);
            wait_until("the new installation is shown", || is_installing(&retried));

            // It really runs, so it fails like the first one, and wipes only if that did
            wait_for_failure(&retried);
            assert_eq!(retried.imp().retry_wipe(), wipe);

            window.destroy();
        }
    }

    #[gtk::test]
    fn retry_wipes_what_the_failed_installation_wrote() {
        let (window, nav) = install_window(false);
        let failed = install_page(&nav);
        wait_for_failure(&failed);

        let disk = failed.disk().unwrap();
        failed.imp().show_failure(&disk, false, &error(false));
        // Going back asks before wiping it again
        assert_eq!(disk.status(), DiskStatus::DataDetected);

        button(&failed, "_Retry").unwrap().emit_clicked();
        let retried = install_page(&nav);
        assert_ne!(retried, failed);
        wait_for_failure(&retried);
        assert!(retried.imp().retry_wipe());

        window.destroy();
    }

    #[gtk::test]
    fn there_is_no_retry_next_to_data_the_user_keeps() {
        let (window, nav) = install_window(false);
        let page = install_page(&nav);
        wait_for_failure(&page);

        let disk = page.disk().unwrap();
        disk.set_status(DiskStatus::DataDetected);
        page.imp().show_failure(&disk, false, &error(false));
        assert!(button(&page, "_Retry").is_none());
        assert!(button(&page, "_Close").is_some());
        assert!(page.can_pop());

        window.destroy();
    }
}
