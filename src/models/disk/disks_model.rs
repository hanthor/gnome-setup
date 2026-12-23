/* SPDX-License-Identifier: GPL-3.0-or-later */

use std::cell::RefCell;

use indexmap::IndexMap;
use log::error;

use gio::prelude::*;
use gio::subclass::prelude::*;

use gtk::gio;

use super::disk::Disk;

glib::wrapper! {
    pub struct DisksModel(ObjectSubclass<imp::DisksModel>)
        @implements gio::ListModel;
}

impl Default for DisksModel {
    fn default() -> Self {
        thread_local!(static ONCE: DisksModel = glib::Object::new());
        ONCE.with(|v| v.clone())
    }
}

mod imp {
    use super::*;

    #[derive(Debug, Default)]
    pub struct DisksModel {
        pub(super) disks: RefCell<IndexMap<String, Disk>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for DisksModel {
        const NAME: &'static str = "SetupDisksModel";
        type Type = super::DisksModel;
        type Interfaces = (gio::ListModel,);
    }

    impl ObjectImpl for DisksModel {
        fn constructed(&self) {
            self.parent_constructed();

            // Populate the list in the background
            glib::spawn_future_local(glib::clone!(
                #[weak(rename_to = this)]
                self,
                async move { this.populate().await }
            ));
        }
    }

    impl ListModelImpl for DisksModel {
        fn item_type(&self) -> glib::Type {
            Disk::static_type()
        }

        fn n_items(&self) -> u32 {
            self.disks.borrow().len() as u32
        }

        fn item(&self, position: u32) -> Option<glib::Object> {
            self.disks
                .borrow()
                .get_index(position as usize)
                .map(|(_node, disk)| disk.clone().upcast())
        }
    }

    impl DisksModel {
        pub(super) fn add(&self, disk: Disk) {
            // A node that is announced again replaces its row in place. Reporting
            // that as an insertion makes the list view one row longer than the model.
            let (index, replaced) = self.disks.borrow_mut().insert_full(disk.node(), disk);
            self.obj().items_changed(index as u32, replaced.is_some() as u32, 1)
        }

        pub(super) fn remove(&self, node: &str) {
            let Some((index, _, _)) = self.disks.borrow_mut().shift_remove_full(node) else {
                return;
            };
            self.obj().items_changed(index as u32, 1, 0)
        }

        async fn populate(&self) {
            let sysinstall = crate::interfaces::SysInstall::new();
            let result = sysinstall
                .candidate_devices(
                    glib::clone!(
                        #[weak(rename_to = this)]
                        self,
                        move |disk| this.add(disk)
                    ),
                    glib::clone!(
                        #[weak(rename_to = this)]
                        self,
                        move |node| this.remove(node)
                    ),
                )
                .await;
            if let Err(error) = result {
                error!("Failed to fetch candidate devices {error:?}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::cell::Cell;
    use std::rc::Rc;

    fn disk(node: &str) -> Disk {
        glib::Object::builder().property("node", node).build()
    }

    /// Counts rows the way a list view does: only from the `items-changed` signal.
    #[test]
    fn hotplug_adds_and_removes_exactly_one_row() {
        // The model spawns its (never polled) population task on the thread-default context
        glib::MainContext::new()
            .with_thread_default(|| {
                let model: DisksModel = glib::Object::new();
                let rows = Rc::new(Cell::new(0));
                model.connect_items_changed(glib::clone!(
                    #[strong]
                    rows,
                    move |_, _, removed, added| rows.set(rows.get() + added - removed)
                ));

                model.imp().add(disk("/dev/vda"));
                assert_eq!((rows.get(), model.n_items()), (1, 1));

                // udev announces a hot-plugged disk more than once
                model.imp().add(disk("/dev/sda"));
                model.imp().add(disk("/dev/sda"));
                assert_eq!((rows.get(), model.n_items()), (2, 2));

                model.imp().remove("/dev/sda");
                model.imp().remove("/dev/sda");
                assert_eq!((rows.get(), model.n_items()), (1, 1));
            })
            .unwrap();
    }
}
