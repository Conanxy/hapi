mod hub;
mod memory;
mod runner;

use hub::{Feed, Hub, Messages, Sessions};
use runner::{session_url, Runner, Snapshot, StopOutcome};
use std::sync::{Arc, Mutex};
use tauri::{
    ipc::Channel,
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Manager, State, WindowEvent,
};

struct Panel {
    runner: Runner,
    hub: Hub,
    feed: Mutex<Option<(String, tauri::async_runtime::JoinHandle<()>)>>,
}

#[tauri::command]
async fn runner_snapshot(state: State<'_, Arc<Panel>>) -> Result<Snapshot, ()> {
    Ok(state.runner.snapshot().await)
}

#[tauri::command]
async fn runner_stop_session(
    state: State<'_, Arc<Panel>>,
    session_id: String,
) -> Result<StopOutcome, String> {
    state.runner.stop_session(&session_id).await
}

#[tauri::command]
async fn runner_service(state: State<'_, Arc<Panel>>, start: bool) -> Result<(), String> {
    state.runner.service(start).await
}

#[tauri::command]
async fn runner_log(state: State<'_, Arc<Panel>>) -> Result<String, String> {
    state.runner.log_tail().await
}

#[tauri::command]
async fn hub_sessions(
    state: State<'_, Arc<Panel>>,
    session_ids: Vec<String>,
) -> Result<Sessions, String> {
    state.hub.sessions(&state.runner, &session_ids).await
}

#[tauri::command]
async fn hub_messages(
    state: State<'_, Arc<Panel>>,
    session_id: String,
    before: Option<(u64, u64, u64)>,
) -> Result<Messages, String> {
    state.hub.messages(&state.runner, &session_id, before).await
}

#[tauri::command]
async fn open_hub_session(state: State<'_, Arc<Panel>>, session_id: String) -> Result<(), String> {
    let url = session_url(Hub::base_url(&state.runner).await?, &session_id)?;
    open::that_detached(url.as_str()).map_err(|_| "无法在浏览器中打开 HAPI".into())
}

#[tauri::command]
fn watch_hub(
    state: State<'_, Arc<Panel>>,
    key: String,
    session_id: String,
    channel: Channel<Feed>,
) {
    let panel = Arc::clone(state.inner());
    let mut active = state.feed.lock().unwrap();
    if let Some((_, previous)) = active.take() {
        previous.abort();
    }
    let task = tauri::async_runtime::spawn(async move {
        panel
            .hub
            .subscribe(&panel.runner, &session_id, channel)
            .await;
    });
    *active = Some((key, task));
}

#[tauri::command]
fn unwatch_hub(state: State<'_, Arc<Panel>>, key: String) {
    let mut active = state.feed.lock().unwrap();
    if active.as_ref().is_some_and(|(id, _)| *id == key) {
        if let Some((_, task)) = active.take() {
            task.abort();
        }
    }
}

fn show_panel(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

fn main() {
    tauri::Builder::default()
        .setup(|app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);
            app.manage(Arc::new(Panel {
                runner: Runner::new(app.path().app_config_dir()?.join("runner.json"))?,
                hub: Hub::new()?,
                feed: Default::default(),
            }));
            let show = MenuItem::with_id(app, "panel", "打开 Runner 面板", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "退出面板", true, Some("Cmd+Q"))?;
            let menu = Menu::with_items(app, &[&show, &quit])?;
            TrayIconBuilder::with_id("runner-panel")
                .icon_templated(tauri::image::Image::from_bytes(include_bytes!(
                    "../icons/tray.png"
                ))?)
                .tooltip("HAPI Runner")
                .show_menu_on_left_click(false)
                .menu(&menu)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "panel" => show_panel(app),
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if matches!(
                        event,
                        TrayIconEvent::Click {
                            button: MouseButton::Left,
                            button_state: MouseButtonState::Up,
                            ..
                        }
                    ) {
                        show_panel(tray.app_handle());
                    }
                })
                .build(app)?;
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .invoke_handler(tauri::generate_handler![
            runner_snapshot,
            runner_stop_session,
            runner_service,
            runner_log,
            hub_sessions,
            hub_messages,
            open_hub_session,
            watch_hub,
            unwatch_hub,
        ])
        .run(tauri::generate_context!())
        .expect("could not launch HAPI Runner Panel");
}
