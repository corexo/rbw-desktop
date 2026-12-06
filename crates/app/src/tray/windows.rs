//! The item in the tray of the Windows taskbar, through tray-icon: the
//! app's icon, and its menu on a right-click. A left click opens the panel
//! in the tray's corner of the screen.

use futures::channel::mpsc::UnboundedSender;
use gpui::{App, Task};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use rbw_desktop_core::APP_NAME;

use super::Event;
use crate::panel::Anchor;

/// A left click on the item.
pub struct Click;

pub struct Item {
    _icon: TrayIcon,
    lock: MenuItem,
}

impl Item {
    pub fn new(
        events: UnboundedSender<Event>,
        _: &'static [u8],
        _: &mut App,
    ) -> Task<Result<Self, String>> {
        Task::ready(Self::create(events))
    }

    fn create(events: UnboundedSender<Event>) -> Result<Self, String> {
        // the icon build.rs puts in the .exe: the key alone, in one
        // colour, would not show on both a dark and a light taskbar
        let image = tray_icon::Icon::from_resource(1, None).map_err(|error| error.to_string())?;
        let open = MenuItem::with_id("open-vault", "Open Vault", true, None);
        let lock = MenuItem::with_id("lock", "Lock", false, None);
        let quit = MenuItem::with_id("quit", format!("Quit {APP_NAME}"), true, None);
        let menu = Menu::new();
        menu.append_items(&[&open, &lock, &PredefinedMenuItem::separator(), &quit])
            .map_err(|error| error.to_string())?;
        // The handlers can be set once: showing the item again keeps them,
        // and the channel they send to.
        let clicks = events.clone();
        TrayIconEvent::set_event_handler(Some(move |event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                clicks.unbounded_send(Event::Toggle(Click)).ok();
            }
        }));
        MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
            let event = match event.id().as_ref() {
                "open-vault" => Event::OpenVault,
                "lock" => Event::Lock,
                "quit" => Event::Quit,
                _ => return,
            };
            events.unbounded_send(event).ok();
        }));
        let icon = TrayIconBuilder::new()
            .with_icon(image)
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_tooltip(APP_NAME)
            .build()
            .map_err(|error| error.to_string())?;
        Ok(Self { _icon: icon, lock })
    }

    pub fn shown(&self) -> bool {
        true
    }

    pub fn set_can_lock(&mut self, can_lock: bool, _: &mut App) {
        self.lock.set_enabled(can_lock);
    }

    pub fn anchor(&self, _: Click, _: &mut App) -> Anchor {
        Anchor::Tray
    }
}
