//! The item in the Windows notification area, through tray-icon: a left
//! click opens the panel, a right-click its menu with Open Vault, Quick
//! Search, Fill into previous window, Lock and Quit.

use futures::channel::mpsc::UnboundedSender;
use gpui::{App, DevicePixels, SvgSize, Task, size};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use rbw_desktop_core::APP_NAME;

use super::Event;
use crate::panel::Anchor;

/// The icon's size in pixels, for the notification area at up to 200%.
const ICON_PIXELS: i32 = 32;

/// A left click on the item.
pub struct Click;

pub struct Item {
    _icon: TrayIcon,
    lock: MenuItem,
}

impl Item {
    pub fn new(
        events: UnboundedSender<Event>,
        icon: &'static [u8],
        cx: &mut App,
    ) -> Task<Result<Self, String>> {
        Task::ready(Self::create(events, icon, cx))
    }

    fn create(events: UnboundedSender<Event>, svg: &[u8], cx: &App) -> Result<Self, String> {
        let image = icon(svg, cx).ok_or("the icon can't be drawn")?;
        let open = MenuItem::with_id("open-vault", "Open Vault", true, None);
        let search = MenuItem::with_id("quick-search", "Quick Search", true, None);
        let fill = MenuItem::with_id("auto-type", "Fill into previous window", true, None);
        let lock = MenuItem::with_id("lock", "Lock", false, None);
        let quit = MenuItem::with_id("quit", format!("Quit {APP_NAME}"), true, None);
        let menu = Menu::new();
        menu.append_items(&[
            &open,
            &search,
            &fill,
            &lock,
            &PredefinedMenuItem::separator(),
            &quit,
        ])
        .map_err(|error| error.to_string())?;
        let clicks = events.clone();
        TrayIconEvent::set_event_handler(Some(move |event| match event {
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } => {
                clicks.unbounded_send(Event::Toggle(Click)).ok();
            }
            // The menu opens on a right-click: the window in front is
            // still the one to fill, before the menu takes the focus.
            TrayIconEvent::Click {
                button: MouseButton::Right,
                button_state: MouseButtonState::Down,
                ..
            } => crate::autotype::remember_foreground(),
            _ => {}
        }));
        MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
            let event = match event.id().as_ref() {
                "open-vault" => Event::OpenVault,
                "quick-search" => Event::QuickSearch,
                "auto-type" => Event::AutoType,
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
        Anchor::Centered
    }
}

/// The key icon, white for the dark taskbar.
fn icon(svg: &[u8], cx: &App) -> Option<tray_icon::Icon> {
    let renderer = cx.svg_renderer();
    let parsed = renderer.parse_svg(svg).ok()?;
    let pixels = size(DevicePixels(ICON_PIXELS), DevicePixels(ICON_PIXELS));
    let image = renderer
        .render_parsed(&parsed, SvgSize::Size(pixels))
        .ok()?;
    let rgba = image
        .as_bytes(0)?
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|pixel| [255, 255, 255, pixel[3]])
        .collect();
    tray_icon::Icon::from_rgba(rgba, ICON_PIXELS as u32, ICON_PIXELS as u32).ok()
}
