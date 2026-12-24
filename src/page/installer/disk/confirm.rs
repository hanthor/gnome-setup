/* SPDX-License-Identifier: GPL-3.0-or-later */

use adw::prelude::*;

use formatx::formatx;
use gettextrs::gettext;

use crate::models::disk::Disk;

/// The dialog body, followed by whether the disk will be encrypted when the user had the choice.
fn with_encryption(body: String) -> String {
    if !crate::interfaces::encryption_optional() {
        return body;
    }
    let encryption = if crate::interfaces::encrypt_disk() {
        gettext("The disk will be encrypted, and you will need to save a recovery key.")
    } else {
        gettext("The disk will not be encrypted.")
    };
    format!("{body}\n\n{encryption}")
}

fn base_expected_dialog() -> adw::AlertDialog {
    let dialog = adw::AlertDialog::builder()
        .heading(gettext("Begin Installation?"))
        .body_use_markup(true)
        .default_response("confirm")
        .close_response("cancel")
        .build();

    dialog.add_response("cancel", &gettext("Cancel"));

    dialog
}

pub async fn nondestructive(parent: &impl IsA<gtk::Widget>) -> bool {
    let dialog = base_expected_dialog();

    // TRANSLATORS: This appears in a dialog immediately before performing a nondestructive installation,
    //              in other words either the disk is empty or we won't destroy any data
    dialog.set_body(&with_encryption(gettext("Once the installation begins, the changes to the selected disk are irreversible. Continue with installation?")));

    dialog.add_response("confirm", &gettext("Install"));
    dialog.set_response_appearance("confirm", adw::ResponseAppearance::Suggested);

    dialog.choose_future(parent).await == "confirm"
}

pub async fn expected_wipe(parent: &impl IsA<gtk::Widget>) -> bool {
    let dialog = base_expected_dialog();

    // TRANSLATORS: This appears in a dialog immediately before wiping the disk and installing the
    //              OS. The user explicitly chose to wipe the disk before this dialog appears.
    dialog.set_body(&with_encryption(gettext("Once the installation begins, the changes to the selected disk are irreversible. <b>Proceeding will fully erase all software, documents, and data from the disk.</b> Continue with installation?")));

    dialog.add_response("confirm", &gettext("Erase and Install"));
    dialog.set_response_appearance("confirm", adw::ResponseAppearance::Destructive);

    dialog.choose_future(parent).await == "confirm"
}

fn base_surprise_dialog() -> adw::AlertDialog {
    let dialog = adw::AlertDialog::builder()
        .body_use_markup(true)
        .default_response("cancel")
        .close_response("cancel")
        .build();

    dialog.add_response("cancel", &gettext("Cancel"));

    let confirm_text = gettext("Erase and Install");
    let mut countdown = 3;
    dialog.add_response("confirm", &format!("{confirm_text} ({countdown})"));
    dialog.set_response_appearance("confirm", adw::ResponseAppearance::Destructive);
    dialog.set_response_enabled("confirm", false);

    glib::timeout_add_local(
        std::time::Duration::new(1, 0),
        glib::clone!(
            #[strong]
            dialog,
            move || {
                countdown -= 1;
                if countdown > 0 {
                    dialog.set_response_label("confirm", &format!("{confirm_text} ({countdown})"));
                    glib::ControlFlow::Continue
                } else {
                    dialog.set_response_label("confirm", &confirm_text);
                    dialog.set_response_enabled("confirm", true);
                    glib::ControlFlow::Break
                }
            }
        ),
    );

    dialog
}

fn insufficient_wipe_body(disk: &Disk) -> String {
    // TRANSLATORS: This appears in a dialog immediately before wiping the disk and installing the
    //              OS if the selected disk has some free space but not enough. The user didn't
    //              actively choose to wipe the disk; this dialog is Setup informing the user that
    //              this is their only option given the current state of the disks
    let mut body = gettext("There is not enough free space on the selected disk to install the operating system to. <b>Proceeding will fully erase all software, documents, and data from the disk.</b> Continue with installation?");

    if disk.install_size() > 0 {
        let size = glib::format_size(disk.install_size() as u64);
        // TRANSLATORS: {size} is an amount of disk space, e.g. 9.2 GB
        let needed = gettext("Installing to free space needs at least {size} in one piece.");
        body.push_str("\n\n");
        body.push_str(&formatx!(needed, size = size).expect("Proper translated format string"));
    }

    body
}

fn insufficient_wipe_dialog_body(disk: &Disk) -> String {
    with_encryption(insufficient_wipe_body(disk))
}

pub async fn insufficient_wipe(parent: &impl IsA<gtk::Widget>, disk: &Disk) -> bool {
    let dialog = base_surprise_dialog();
    dialog.set_heading(Some(&gettext("Insufficient Free Space")));
    dialog.set_body(&insufficient_wipe_dialog_body(disk));
    dialog.choose_future(parent).await == "confirm"
}

pub async fn full_wipe(parent: &impl IsA<gtk::Widget>) -> bool {
    let dialog = base_surprise_dialog();
    dialog.set_heading(Some(&gettext("Disk is Full")));
    // TRANSLATORS: This appears in a dialog immediately before wiping the disk and installing the
    //              OS if the selected disk has no free space. The user didn't actively choose to
    //              wipe the disk; this dialog is Setup informing the user that this is their only
    //              option given the current state of the disks
    dialog.set_body(&with_encryption(gettext("The selected disk has no free space to install the operating system to. <b>Proceeding will fully erase all software, documents, and data from the disk.</b> Continue with installation?")));
    dialog.choose_future(parent).await == "confirm"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disk_needing(install_size: i64) -> Disk {
        glib::Object::builder()
            .property("node", "/dev/sda")
            .property("size", 68_700_000_000_i64)
            .property("install-size", install_size)
            .build()
    }

    #[test]
    fn insufficient_wipe_says_how_much_space_is_needed() {
        let disk = disk_needing(9_000_000_000);
        let needed = glib::format_size(9_000_000_000).to_string();
        assert!(insufficient_wipe_body(&disk).contains(&needed));

        // The size isn't always known
        disk.set_install_size(0);
        assert!(!insufficient_wipe_body(&disk).contains(&glib::format_size(0).to_string()));
    }

    #[test]
    fn insufficient_wipe_puts_the_encryption_note_after_the_needed_size() {
        // Only then is the note shown
        crate::interfaces::set_unencrypted_definitions(Some("/run/unencrypted.d".into()));

        let body = insufficient_wipe_dialog_body(&disk_needing(9_000_000_000));

        let needed = glib::format_size(9_000_000_000).to_string();
        let note = gettext("The disk will be encrypted, and you will need to save a recovery key.");
        let needed_at = body.find(&needed).expect("needed size");
        let note_at = body.find(&note).expect("encryption note");
        assert!(needed_at < note_at, "{body}");
    }
}
