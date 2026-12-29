use super::ipc::{self, BackendStateChanged, DesktopOpened, TrayActionError, WatcherNudge};
use crate::application::{Application, ListPeersResponse, PeerState, StateTopic};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tauri::{
    AppHandle, Manager, Wry,
    menu::{Menu, MenuItem},
    tray::TrayIconBuilder,
};
use tauri_specta::Event;

const TRAY_ID: &str = "flint";

fn show(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

#[derive(Clone)]
struct TrayController {
    pause_remote: MenuItem<Wry>,
    end_remote: MenuItem<Wry>,
    inbound_state: Arc<Mutex<Option<PeerState>>>,
}

impl TrayController {
    fn sync(&self, app: &AppHandle, peers: Option<&ListPeersResponse>) {
        let active_inbound = peers
            .and_then(|p| p.inbound.as_ref())
            .filter(|session| session.state() != PeerState::Ended);
        *self.inbound_state.lock().unwrap() = active_inbound.map(crate::application::PeerSessionInfo::state);

        let tooltip = if let Some(inbound) = active_inbound {
            let paused = inbound.state() == PeerState::Paused;
            let _ = self.pause_remote.set_text(if paused {
                "Resume remote assistance"
            } else {
                "Pause remote assistance"
            });
            let _ = self.pause_remote.set_enabled(true);
            let _ = self.end_remote.set_enabled(true);
            let label = if inbound.name.is_empty() {
                inbound.peer_id.as_str()
            } else {
                inbound.name.as_str()
            };
            if paused {
                format!("Flint — Remote assistance paused ({label})")
            } else {
                format!("Flint — Assisted by {label}")
            }
        } else {
            let _ = self.pause_remote.set_text("Pause remote assistance");
            let _ = self.pause_remote.set_enabled(false);
            let _ = self.end_remote.set_enabled(false);
            if peers.is_some_and(|p| p.pending_inbound.is_some()) {
                "Flint — Remote invite awaiting approval".to_string()
            } else if peers.is_some_and(|p| p.outbound.iter().any(|s| s.state() != PeerState::Ended)) {
                "Flint — Remote assistance active".to_string()
            } else {
                "Flint".to_string()
            }
        };

        if let Some(tray) = app.tray_by_id(TRAY_ID) {
            let _ = tray.set_tooltip(Some(tooltip));
        }
    }

    fn is_paused(&self) -> Option<bool> {
        self.inbound_state
            .lock()
            .unwrap()
            .map(|state| state == PeerState::Paused)
    }
}

fn report_tray_error(app: &AppHandle, action: &str, message: String) {
    eprintln!("tray {action} failed: {message}");
    let _ = TrayActionError {
        action: action.to_string(),
        message,
    }
    .emit(app);
    show(app);
}

fn spawn_backend_watcher(app: AppHandle, tray: TrayController, nudge: Arc<tokio::sync::Notify>) {
    tauri::async_runtime::spawn(async move {
        loop {
            let state = app.state::<Application>();
            if let Ok(mut sub) = state.subscribe_state().await {
                while let Some(event) = sub.next().await {
                    let topics: Vec<StateTopic> = event
                        .topics
                        .into_iter()
                        .filter_map(|raw| StateTopic::try_from(raw).ok())
                        .collect();
                    let touches_peers =
                        topics.is_empty() || topics.contains(&StateTopic::All) || topics.contains(&StateTopic::Peers);
                    if touches_peers {
                        let peers = state.list_peers().await.ok();
                        tray.sync(&app, peers.as_ref());
                    }
                    let _ = BackendStateChanged {
                        revision: event.revision,
                        running: true,
                        topics,
                    }
                    .emit(&app);
                }
                tray.sync(&app, None);
                let _ = BackendStateChanged {
                    revision: 0,
                    running: false,
                    topics: vec![StateTopic::All],
                }
                .emit(&app);
            }
            tokio::select! {
                _ = nudge.notified() => {}
                _ = tokio::time::sleep(Duration::from_secs(1)) => {}
            }
        }
    });
}

pub(crate) fn run(application: Application) -> anyhow::Result<()> {
    let mut context = tauri::generate_context!();
    // Each isolated product test has its own GUI instance and keeps its WebView data in the test root.
    #[cfg(feature = "test-runtime")]
    {
        use std::hash::{Hash, Hasher};

        let info = application.info();
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        info.state_dir.hash(&mut hasher);
        let config = context.config_mut();
        config.identifier = format!("dev.flint.test.{:016x}", hasher.finish());
        config.app.app_directories_override = Some(tauri::utils::config::AppDirectoriesOverride::Root(
            info.state_dir.join("desktop"),
        ));
    }
    // Keep window icons sharp regardless of the frame order inside the ICO.
    context.set_default_window_icon(Some(tauri::include_image!("icons/icon.png")));
    let bindings = ipc::bindings();
    let watcher_nudge = WatcherNudge::default();
    let nudge_handle = watcher_nudge.handle();

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            show(app);
            let _ = DesktopOpened.emit(app);
        }))
        .plugin(tauri_plugin_decoration::init())
        .manage(application)
        .manage(watcher_nudge)
        .invoke_handler(bindings.invoke_handler())
        .setup(move |app| {
            bindings.mount_events(app);
            let open = MenuItem::with_id(app, "open", "Open flint", true, None::<&str>)?;
            let pause_remote = MenuItem::with_id(app, "pause-remote", "Pause remote assistance", false, None::<&str>)?;
            let end_remote = MenuItem::with_id(app, "end-remote", "End remote assistance", false, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Quit desktop", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open, &pause_remote, &end_remote, &quit])?;
            let tray_controller = TrayController {
                pause_remote,
                end_remote,
                inbound_state: Arc::new(Mutex::new(None)),
            };
            let tray_for_events = tray_controller.clone();
            TrayIconBuilder::with_id(TRAY_ID)
                .icon(tauri::include_image!("icons/32x32.png"))
                .tooltip("Flint")
                .menu(&menu)
                .on_menu_event(move |app, event| match event.id.as_ref() {
                    "open" => show(app),
                    "pause-remote" => {
                        let handle = app.clone();
                        let tray = tray_for_events.clone();
                        tauri::async_runtime::spawn(async move {
                            let state = handle.state::<Application>();
                            let currently_paused = match tray.is_paused() {
                                Some(paused) => paused,
                                None => match state.list_peers().await {
                                    Ok(peers) => peers.inbound.is_some_and(|s| s.state() == PeerState::Paused),
                                    Err(err) => {
                                        report_tray_error(&handle, "Toggle remote assistance", err.message);
                                        tray.sync(&handle, None);
                                        return;
                                    }
                                },
                            };
                            let action = if currently_paused {
                                "Resume remote assistance"
                            } else {
                                "Pause remote assistance"
                            };
                            if let Err(err) = state.set_inbound_assist_paused(!currently_paused).await {
                                report_tray_error(&handle, action, err.message);
                                let peers = state.list_peers().await.ok();
                                tray.sync(&handle, peers.as_ref());
                            }
                        });
                    }
                    "end-remote" => {
                        let handle = app.clone();
                        let tray = tray_for_events.clone();
                        tauri::async_runtime::spawn(async move {
                            let state = handle.state::<Application>();
                            if let Err(err) = state.leave_inbound_assist().await {
                                report_tray_error(&handle, "End remote assistance", err.message);
                                let peers = state.list_peers().await.ok();
                                tray.sync(&handle, peers.as_ref());
                            }
                        });
                    }
                    "quit" => app.exit(0),
                    _ => {}
                })
                .build(app)?;
            spawn_backend_watcher(app.handle().clone(), tray_controller, nudge_handle);
            show(app.handle());
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .build(context)?;
    app.run(|_, _| {});
    Ok(())
}
