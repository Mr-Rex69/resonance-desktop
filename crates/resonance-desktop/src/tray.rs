use std::sync::mpsc::{self, Receiver};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    Show,
    ToggleMini,
    ToggleNowPlaying,
    ToggleDiscord,
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrayState {
    pub now_playing: bool,
    pub discord: bool,
    pub mini_mode: bool,
}

pub struct TrayHandle {
    rx: Receiver<TrayAction>,
    #[cfg(target_os = "linux")]
    inner: Option<linux::LinuxTray>,
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    inner: Option<desktop::DesktopTray>,
}

impl TrayHandle {
    pub fn try_new(initial: TrayState, wake: impl Fn() + Send + Sync + 'static) -> Self {
        let (tx, rx) = mpsc::channel();
        let wake = std::sync::Arc::new(wake);
        #[cfg(target_os = "linux")]
        let inner = linux::LinuxTray::spawn(initial, tx, wake);
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        let inner = desktop::DesktopTray::spawn(initial, tx, wake);
        Self { rx, inner }
    }

    pub fn try_recv(&self) -> Option<TrayAction> {
        self.rx.try_recv().ok()
    }

    pub fn update(&mut self, state: TrayState) {
        if let Some(ref mut inner) = self.inner {
            inner.update(state);
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::sync::{Arc, mpsc::Sender};

    use ksni::blocking::TrayMethods;
    use ksni::{Icon, MenuItem, Tray, menu::CheckmarkItem, menu::StandardItem};

    use super::{TrayAction, TrayState};
    use crate::icon::generate_rgba_icon;

    struct ResonanceTray {
        state: TrayState,
        tx: Sender<TrayAction>,
        wake: Arc<dyn Fn() + Send + Sync>,
    }

    impl Tray for ResonanceTray {
        fn id(&self) -> String {
            "resonance-desktop".to_string()
        }

        fn title(&self) -> String {
            "Resonance".to_string()
        }

        fn icon_pixmap(&self) -> Vec<Icon> {
            let size = 32;
            let rgba = generate_rgba_icon(size);
            // StatusNotifierItem expects ARGB32 network byte order.
            let mut argb = Vec::with_capacity(rgba.len());
            for chunk in rgba.chunks_exact(4) {
                argb.push(chunk[3]);
                argb.push(chunk[0]);
                argb.push(chunk[1]);
                argb.push(chunk[2]);
            }
            vec![Icon {
                width: size as i32,
                height: size as i32,
                data: argb,
            }]
        }

        fn activate(&mut self, _x: i32, _y: i32) {
            let _ = self.tx.send(TrayAction::Show);
            (self.wake)();
        }

        fn menu(&self) -> Vec<MenuItem<Self>> {
            vec![
                StandardItem {
                    label: "Show Resonance".to_string(),
                    activate: Box::new(|this: &mut Self| {
                        let _ = this.tx.send(TrayAction::Show);
                        (this.wake)();
                    }),
                    ..Default::default()
                }
                .into(),
                CheckmarkItem {
                    label: "Mini-player".to_string(),
                    checked: self.state.mini_mode,
                    activate: Box::new(|this: &mut Self| {
                        let _ = this.tx.send(TrayAction::ToggleMini);
                        (this.wake)();
                    }),
                    ..Default::default()
                }
                .into(),
                MenuItem::Separator,
                CheckmarkItem {
                    label: "Website Now Playing".to_string(),
                    checked: self.state.now_playing,
                    activate: Box::new(|this: &mut Self| {
                        let _ = this.tx.send(TrayAction::ToggleNowPlaying);
                        (this.wake)();
                    }),
                    ..Default::default()
                }
                .into(),
                CheckmarkItem {
                    label: "Discord Rich Presence".to_string(),
                    checked: self.state.discord,
                    activate: Box::new(|this: &mut Self| {
                        let _ = this.tx.send(TrayAction::ToggleDiscord);
                        (this.wake)();
                    }),
                    ..Default::default()
                }
                .into(),
                MenuItem::Separator,
                StandardItem {
                    label: "Quit".to_string(),
                    activate: Box::new(|this: &mut Self| {
                        let _ = this.tx.send(TrayAction::Quit);
                        (this.wake)();
                    }),
                    ..Default::default()
                }
                .into(),
            ]
        }
    }

    pub struct LinuxTray {
        handle: ksni::blocking::Handle<ResonanceTray>,
        last_state: TrayState,
    }

    impl LinuxTray {
        pub fn spawn(
            initial: TrayState,
            tx: Sender<TrayAction>,
            wake: Arc<dyn Fn() + Send + Sync>,
        ) -> Option<Self> {
            let tray = ResonanceTray {
                state: initial,
                tx,
                wake,
            };
            match tray.disable_dbus_name(false).spawn() {
                Ok(handle) => Some(Self {
                    handle,
                    last_state: initial,
                }),
                Err(err) => {
                    log::warn!("System tray unavailable: {err}");
                    None
                }
            }
        }

        pub fn update(&mut self, state: TrayState) {
            if self.last_state != state {
                self.last_state = state;
                self.handle.update(|tray| {
                    tray.state = state;
                });
            }
        }
    }
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
mod desktop {
    use std::sync::{Arc, mpsc::Sender};

    use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

    use super::{TrayAction, TrayState};
    use crate::icon::generate_rgba_icon;

    pub struct DesktopTray {
        _tray: TrayIcon,
        mini_item: CheckMenuItem,
        np_item: CheckMenuItem,
        dc_item: CheckMenuItem,
        last_state: TrayState,
    }

    impl DesktopTray {
        pub fn spawn(
            initial: TrayState,
            tx: Sender<TrayAction>,
            wake: Arc<dyn Fn() + Send + Sync>,
        ) -> Option<Self> {
            let show_item = MenuItem::new("Show Resonance", true, None);
            let mini_item = CheckMenuItem::new("Mini-player", true, initial.mini_mode, None);
            let np_item =
                CheckMenuItem::new("Website Now Playing", true, initial.now_playing, None);
            let dc_item =
                CheckMenuItem::new("Discord Rich Presence", true, initial.discord, None);
            let quit_item = MenuItem::new("Quit", true, None);

            let menu = Menu::new();
            let _ = menu.append(&show_item);
            let _ = menu.append(&mini_item);
            let _ = menu.append(&PredefinedMenuItem::separator());
            let _ = menu.append(&np_item);
            let _ = menu.append(&dc_item);
            let _ = menu.append(&PredefinedMenuItem::separator());
            let _ = menu.append(&quit_item);

            let show_id = show_item.id().clone();
            let mini_id = mini_item.id().clone();
            let np_id = np_item.id().clone();
            let dc_id = dc_item.id().clone();
            let quit_id = quit_item.id().clone();

            let icon = Icon::from_rgba(generate_rgba_icon(32), 32, 32).ok()?;
            let tray = TrayIconBuilder::new()
                .with_tooltip("Resonance")
                .with_icon(icon)
                .with_menu(Box::new(menu))
                .build()
                .ok()?;

            let tx_ev = tx;
            MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
                let action = if event.id == show_id {
                    Some(TrayAction::Show)
                } else if event.id == mini_id {
                    Some(TrayAction::ToggleMini)
                } else if event.id == np_id {
                    Some(TrayAction::ToggleNowPlaying)
                } else if event.id == dc_id {
                    Some(TrayAction::ToggleDiscord)
                } else if event.id == quit_id {
                    Some(TrayAction::Quit)
                } else {
                    None
                };
                if let Some(a) = action {
                    let _ = tx_ev.send(a);
                    (wake)();
                }
            }));

            Some(Self {
                _tray: tray,
                mini_item,
                np_item,
                dc_item,
                last_state: initial,
            })
        }

        pub fn update(&mut self, state: TrayState) {
            if self.last_state != state {
                self.last_state = state;
                self.mini_item.set_checked(state.mini_mode);
                self.np_item.set_checked(state.now_playing);
                self.dc_item.set_checked(state.discord);
            }
        }
    }
}
