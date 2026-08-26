//! Native application menu bar (macOS) via `muda`.
//!
//! On macOS this installs a real menu bar at the top of the screen with an
//! "Options" menu; menu clicks are pushed onto a queue and drained by the app
//! each frame. On other platforms it's a no-op (the in-window Options button is
//! used there instead).

/// An action triggered from the native menu.
#[derive(Clone, Copy)]
pub enum MenuAction {
    LibraryManagement,
    Theme,
    Equalizer,
    Rescan,
    ToggleQueue,
    ClearQueue,
    ToggleDogMode,
}

#[cfg(target_os = "macos")]
mod imp {
    use super::MenuAction;
    use muda::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu};
    use std::sync::{Arc, Mutex};

    pub struct NativeMenu {
        _menu: Menu,
        id_library: MenuId,
        id_theme: MenuId,
        id_eq: MenuId,
        id_rescan: MenuId,
        id_toggle: MenuId,
        id_clear: MenuId,
        id_dog: MenuId,
        show_queue_item: CheckMenuItem,
        dog_item: CheckMenuItem,
        queue: Arc<Mutex<Vec<MenuId>>>,
    }

    impl NativeMenu {
        pub fn new(ctx: &egui::Context, show_queue: bool, dog_mode: bool) -> Option<Self> {
            let menu = Menu::new();

            // Application menu (first submenu becomes the app menu on macOS).
            let app = Submenu::new("Crescendo", true);
            app.append_items(&[
                &PredefinedMenuItem::about(Some("About Crescendo"), None),
                &PredefinedMenuItem::separator(),
                &PredefinedMenuItem::hide(None),
                &PredefinedMenuItem::hide_others(None),
                &PredefinedMenuItem::separator(),
                &PredefinedMenuItem::quit(None),
            ])
            .ok()?;

            // Standard Edit menu so the search field gets cut/copy/paste + shortcuts.
            let edit = Submenu::new("Edit", true);
            edit.append_items(&[
                &PredefinedMenuItem::undo(None),
                &PredefinedMenuItem::redo(None),
                &PredefinedMenuItem::separator(),
                &PredefinedMenuItem::cut(None),
                &PredefinedMenuItem::copy(None),
                &PredefinedMenuItem::paste(None),
                &PredefinedMenuItem::select_all(None),
            ])
            .ok()?;

            // Options menu — mirrors the in-window Options button.
            let library = MenuItem::new("Library Management…", true, None);
            let theme = MenuItem::new("Theme…", true, None);
            let eq = MenuItem::new("Equalizer…", true, None);
            let rescan = MenuItem::new("Rescan Library", true, None);
            let show_queue_item = CheckMenuItem::new("Show Queue", true, show_queue, None);
            let clear = MenuItem::new("Clear Queue", true, None);
            let dog_item = CheckMenuItem::new("🐾 Dog Mode", true, dog_mode, None);
            let options = Submenu::new("Options", true);
            options
                .append_items(&[
                    &library,
                    &theme,
                    &eq,
                    &rescan,
                    &PredefinedMenuItem::separator(),
                    &show_queue_item,
                    &clear,
                    &PredefinedMenuItem::separator(),
                    &dog_item,
                ])
                .ok()?;

            menu.append_items(&[&app, &edit, &options]).ok()?;
            menu.init_for_nsapp();

            // Route menu events through a queue + repaint so egui reacts promptly.
            let queue: Arc<Mutex<Vec<MenuId>>> = Arc::new(Mutex::new(Vec::new()));
            let q = queue.clone();
            let ctx = ctx.clone();
            MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
                if let Ok(mut v) = q.lock() {
                    v.push(event.id);
                }
                ctx.request_repaint();
            }));

            Some(Self {
                id_library: library.id().clone(),
                id_theme: theme.id().clone(),
                id_eq: eq.id().clone(),
                id_rescan: rescan.id().clone(),
                id_toggle: show_queue_item.id().clone(),
                id_clear: clear.id().clone(),
                id_dog: dog_item.id().clone(),
                show_queue_item,
                dog_item,
                queue,
                _menu: menu,
            })
        }

        pub fn poll(&self) -> Vec<MenuAction> {
            let ids: Vec<MenuId> = self
                .queue
                .lock()
                .map(|mut v| std::mem::take(&mut *v))
                .unwrap_or_default();
            ids.into_iter()
                .filter_map(|id| {
                    if id == self.id_library {
                        Some(MenuAction::LibraryManagement)
                    } else if id == self.id_theme {
                        Some(MenuAction::Theme)
                    } else if id == self.id_eq {
                        Some(MenuAction::Equalizer)
                    } else if id == self.id_rescan {
                        Some(MenuAction::Rescan)
                    } else if id == self.id_toggle {
                        Some(MenuAction::ToggleQueue)
                    } else if id == self.id_clear {
                        Some(MenuAction::ClearQueue)
                    } else if id == self.id_dog {
                        Some(MenuAction::ToggleDogMode)
                    } else {
                        None
                    }
                })
                .collect()
        }

        pub fn sync(&self, show_queue: bool, dog_mode: bool) {
            if self.show_queue_item.is_checked() != show_queue {
                self.show_queue_item.set_checked(show_queue);
            }
            if self.dog_item.is_checked() != dog_mode {
                self.dog_item.set_checked(dog_mode);
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use super::MenuAction;

    pub struct NativeMenu;

    impl NativeMenu {
        pub fn new(_ctx: &egui::Context, _show_queue: bool, _dog_mode: bool) -> Option<Self> {
            None
        }
        pub fn poll(&self) -> Vec<MenuAction> {
            Vec::new()
        }
        pub fn sync(&self, _show_queue: bool, _dog_mode: bool) {}
    }
}

pub use imp::NativeMenu;
