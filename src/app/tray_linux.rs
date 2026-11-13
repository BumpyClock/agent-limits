use anyhow::{Context as _, Result};
use gpui::{App, AppContext, Bounds, point, px, size};
use ksni::blocking::TrayMethods;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::sync::Arc;
use x11rb::{
    connection::Connection,
    protocol::xproto::{ConnectionExt, InputFocus},
};

use super::TrayController;

#[derive(Clone, Copy)]
enum Event {
    Activate(i32, i32),
    Settings,
    Refresh,
    Quit,
}

struct LinuxTray {
    events: smol::channel::Sender<Event>,
    icon: Vec<ksni::Icon>,
}

impl LinuxTray {
    fn send(&self, event: Event) {
        if let Err(error) = self.events.try_send(event) {
            log::error!("Linux tray event delivery failed: {error}");
        }
    }
}

impl ksni::Tray for LinuxTray {
    fn id(&self) -> String {
        "agent-stats-tray".into()
    }

    fn title(&self) -> String {
        crate::app::APP_TITLE.into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.icon.clone()
    }

    fn activate(&mut self, x: i32, y: i32) {
        self.send(Event::Activate(x, y));
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        [
            ("Refresh", Event::Refresh),
            ("Settings…", Event::Settings),
            ("Quit", Event::Quit),
        ]
        .into_iter()
        .map(|(label, event)| {
            ksni::menu::StandardItem {
                label: label.into(),
                activate: Box::new(move |tray: &mut Self| tray.send(event)),
                ..Default::default()
            }
            .into()
        })
        .collect()
    }
}

fn start(events: smol::channel::Sender<Event>) -> Result<ksni::blocking::Handle<LinuxTray>> {
    let image = image::load_from_memory(include_bytes!("../../assets/icon.png"))
        .context("decode Linux tray icon")?
        .resize(32, 32, image::imageops::FilterType::Lanczos3)
        .to_rgba8();
    let argb = image
        .pixels()
        .flat_map(|pixel| {
            let [red, green, blue, alpha] = pixel.0;
            [alpha, red, green, blue]
        })
        .collect();
    LinuxTray {
        events,
        icon: vec![ksni::Icon {
            width: image.width() as i32,
            height: image.height() as i32,
            data: argb,
        }],
    }
    .spawn()
    .context("register Linux StatusNotifierItem")
}

pub(super) fn init(cx: &mut App) {
    let (sender, receiver) = smol::channel::unbounded();
    let start_task = cx.background_executor().spawn(async move {
        let handle = start(sender)?;
        let connection = if std::env::var_os("WAYLAND_DISPLAY").is_none() {
            Some(Arc::new(
                x11rb::connect(None).context("connect X11 popover focus")?.0,
            ))
        } else {
            None
        };
        Ok::<_, anyhow::Error>((handle, connection))
    });
    let task = cx.spawn(async move |cx| {
        let (_handle, connection) = match start_task.await {
            Ok(handle) => handle,
            Err(error) => {
                log::error!("Linux tray initialization failed: {error:#}");
                return;
            }
        };
        while let Ok(event) = receiver.recv().await {
            cx.update(|cx| match event {
                Event::Activate(x, y) => {
                    log::info!("Linux tray activation at ({x}, {y})");
                    // SNI has no scale or icon rectangle. Only use a point on a known
                    // unscaled X11 display; Wayland does not promise global positioning.
                    let position = point(px(x as f32), px(y as f32));
                    let unscaled = cx.windows().first().copied().and_then(|handle| {
                        cx.update_window(handle, |_, window, _| window.scale_factor())
                            .ok()
                    }) == Some(1.0);
                    let reliable = unscaled
                        && std::env::var_os("WAYLAND_DISPLAY").is_none()
                        && (x, y) != (0, 0)
                        && (x, y) != (-1, -1)
                        && cx
                            .displays()
                            .iter()
                            .any(|display| display.bounds().contains(&position));
                    if reliable {
                        crate::app::toggle_preview_window_at(
                            Bounds::new(position, size(px(0.0), px(0.0))),
                            cx,
                        );
                    } else {
                        crate::app::toggle_preview_window(cx);
                    }
                    if let Some(connection) = connection.as_ref()
                        && let Some(handle) = crate::app::find_window_by_mode(
                            cx,
                            crate::app::types::AppViewMode::Preview,
                        )
                    {
                        let connection = connection.clone();
                        if let Err(error) = cx.update_window(handle, |_, window, _| {
                            // Override-redirect popups bypass the window manager, so
                            // _NET_ACTIVE_WINDOW cannot give them keyboard focus.
                            window.on_next_frame(move |window, _| {
                                let result = (|| -> Result<()> {
                                    let identifier = match window.window_handle()?.as_raw() {
                                        RawWindowHandle::Xcb(handle) => handle.window.get(),
                                        RawWindowHandle::Xlib(handle) => handle.window as u32,
                                        _ => return Ok(()),
                                    };
                                    connection
                                        .set_input_focus(
                                            InputFocus::PARENT,
                                            identifier,
                                            x11rb::CURRENT_TIME,
                                        )?
                                        .check()?;
                                    connection.flush()?;
                                    Ok(())
                                })();
                                if let Err(error) = result {
                                    log::error!("Linux popover keyboard focus failed: {error:#}");
                                }
                            });
                        }) {
                            log::error!("Linux popover window unavailable: {error:#}");
                        }
                    }
                }
                Event::Settings => crate::app::open_or_create_settings_window(cx),
                Event::Refresh => cx.dispatch_action(&crate::app::Refresh),
                Event::Quit => cx.quit(),
            });
        }
    });
    cx.set_global(TrayController {
        _linux_task: Some(task),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use ksni::Tray;

    #[test]
    fn ordinary_activation_delivers_coordinates_without_a_menu() {
        let (sender, receiver) = smol::channel::unbounded();
        let mut tray = LinuxTray {
            events: sender,
            icon: Vec::new(),
        };
        tray.activate(120, 30);
        assert!(matches!(receiver.try_recv(), Ok(Event::Activate(120, 30))));
        tray.activate(-1, -1);
        assert!(matches!(receiver.try_recv(), Ok(Event::Activate(-1, -1))));
    }
}
