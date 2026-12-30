//! The item in the tray of the Windows taskbar, through tray-icon: the
//! app's icon, and its menu on a right-click. A left click opens the panel
//! by the item.

use std::sync::{Arc, Mutex};

use futures::channel::mpsc::UnboundedSender;
use gpui::{App, Bounds, DisplayId, Task, point, px, size};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton, MouseButtonState, Rect, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows_sys::Win32::Foundation::POINT;
use windows_sys::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromPoint};
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

use rbw_desktop_core::APP_NAME;

use super::Event;
use crate::autotype::Target;
use crate::panel::Anchor;

/// A left click on the item, with where the item is, in the pixels of the
/// whole desktop.
pub struct Click(Rect);

pub struct Item {
    _icon: TrayIcon,
    lock: MenuItem,
    lock_all: MenuItem,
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
        let auto_type = MenuItem::with_id("auto-type", "Auto-Type Password…", true, None);
        let lock = MenuItem::with_id("lock", "Lock", false, None);
        let lock_all = MenuItem::with_id("lock-all", "Lock All", false, None);
        let quit = MenuItem::with_id("quit", format!("Quit {APP_NAME}"), true, None);
        let menu = Menu::new();
        menu.append_items(&[
            &open,
            &auto_type,
            &lock,
            &lock_all,
            &PredefinedMenuItem::separator(),
            &quit,
        ])
        .map_err(|error| error.to_string())?;
        // The handlers can be set once: showing the item again keeps them,
        // and the channel they send to.
        let clicks = events.clone();
        // tray-icon reports the button release just before its menu takes
        // focus. Only a choice from this menu can consume that snapshot.
        let snapshot = Arc::new(Mutex::new(None));
        let capture = snapshot.clone();
        TrayIconEvent::set_event_handler(Some(move |event| {
            if let TrayIconEvent::Click {
                button,
                button_state: MouseButtonState::Up,
                rect,
                ..
            } = event
            {
                let target = if button == MouseButton::Right {
                    Target::capture()
                } else {
                    None
                };
                if let Ok(mut slot) = capture.lock() {
                    *slot = target;
                }
                if button == MouseButton::Left {
                    clicks.unbounded_send(Event::Toggle(Click(rect))).ok();
                }
            }
        }));
        MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
            let target = snapshot.lock().ok().and_then(|mut slot| slot.take());
            let event = match event.id().as_ref() {
                "auto-type" => Event::AutoType(target),
                "open-vault" => Event::OpenVault,
                "lock" => Event::Lock,
                "lock-all" => Event::LockAll,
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
        Ok(Self {
            _icon: icon,
            lock,
            lock_all,
        })
    }

    pub fn shown(&self) -> bool {
        true
    }

    pub fn set_lock_state(&mut self, can_lock: bool, can_lock_all: bool, _: &mut App) {
        self.lock.set_enabled(can_lock);
        self.lock_all.set_enabled(can_lock_all);
    }

    pub fn anchor(&self, click: Click, _: &mut App) -> Anchor {
        place(click.0).unwrap_or(Anchor::Centered)
    }
}

/// The item as GPUI places windows on its display: in that display's
/// points, which are its pixels over its scale.
fn place(rect: Rect) -> Option<Anchor> {
    let (x, y) = (rect.position.x, rect.position.y);
    let centre = POINT {
        x: (x + f64::from(rect.size.width) / 2.) as i32,
        y: (y + f64::from(rect.size.height) / 2.) as i32,
    };
    // SAFETY: both only read their arguments, and write the two numbers
    let monitor = unsafe { MonitorFromPoint(centre, MONITOR_DEFAULTTONEAREST) };
    let (mut dpi, mut dpi_y) = (0, 0);
    if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y) } != 0 {
        return None;
    }
    let scale = dpi as f32 / 96.;
    Some(Anchor::Tray {
        item: Bounds::new(
            point(px(x as f32 / scale), px(y as f32 / scale)),
            size(
                px(rect.size.width as f32 / scale),
                px(rect.size.height as f32 / scale),
            ),
        ),
        // GPUI's displays are the monitors' handles
        display: DisplayId::new(monitor as usize as u64),
    })
}
