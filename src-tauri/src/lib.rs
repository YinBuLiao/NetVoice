pub mod audio;
pub mod config;
pub mod engine;
pub mod network;

use crate::config::{BoostMode, LatencyPreset, Role};
use crate::engine::{NetVoiceEngine, TelemetrySnapshot};
use crate::network::discovery::PeerInfo;
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Emitter, Manager, State, WindowEvent};

struct AppState {
    engine: Arc<NetVoiceEngine>,
}

#[tauri::command]
fn get_snapshot(state: State<'_, AppState>) -> TelemetrySnapshot {
    state.engine.tick_and_snapshot()
}

#[tauri::command]
fn set_role(state: State<'_, AppState>, role: Role) -> Result<TelemetrySnapshot, String> {
    state.engine.set_role(role)?;
    Ok(state.engine.tick_and_snapshot())
}

#[tauri::command]
fn set_device_name(state: State<'_, AppState>, name: String) -> Result<TelemetrySnapshot, String> {
    state.engine.set_device_name(name)?;
    Ok(state.engine.tick_and_snapshot())
}

#[tauri::command]
fn connect_peer(state: State<'_, AppState>, peer_id: String) -> Result<TelemetrySnapshot, String> {
    state.engine.connect_to_peer(&peer_id)?;
    Ok(state.engine.tick_and_snapshot())
}

#[tauri::command]
fn stop_streaming(state: State<'_, AppState>) -> TelemetrySnapshot {
    state.engine.stop_streaming_by_user();
    state.engine.tick_and_snapshot()
}

#[tauri::command]
fn toggle_receiver(state: State<'_, AppState>) -> Result<TelemetrySnapshot, String> {
    state.engine.toggle_receiver()?;
    Ok(state.engine.tick_and_snapshot())
}

#[tauri::command]
fn set_volume(state: State<'_, AppState>, volume: f32) {
    state.engine.set_volume(volume);
}

#[tauri::command]
fn set_boost_mode(state: State<'_, AppState>, mode: BoostMode) -> TelemetrySnapshot {
    state.engine.set_boost_mode(mode);
    state.engine.tick_and_snapshot()
}

#[tauri::command]
fn set_muted(state: State<'_, AppState>, muted: bool) -> TelemetrySnapshot {
    state.engine.set_muted(muted);
    state.engine.tick_and_snapshot()
}

#[tauri::command]
fn set_latency_preset(
    state: State<'_, AppState>,
    preset: LatencyPreset,
) -> Result<TelemetrySnapshot, String> {
    state.engine.set_latency_preset(preset)?;
    Ok(state.engine.tick_and_snapshot())
}

#[tauri::command]
fn set_input_device(
    state: State<'_, AppState>,
    device_id: String,
) -> Result<TelemetrySnapshot, String> {
    state.engine.set_input_device(device_id)?;
    Ok(state.engine.tick_and_snapshot())
}

#[tauri::command]
fn set_output_device(
    state: State<'_, AppState>,
    device_id: String,
) -> Result<TelemetrySnapshot, String> {
    state.engine.set_output_device(device_id)?;
    Ok(state.engine.tick_and_snapshot())
}

#[tauri::command]
fn refresh_devices(state: State<'_, AppState>) -> TelemetrySnapshot {
    state.engine.refresh_devices();
    state.engine.tick_and_snapshot()
}

#[tauri::command]
fn set_auto_connect(state: State<'_, AppState>, enabled: bool) -> TelemetrySnapshot {
    state.engine.set_auto_connect(enabled);
    state.engine.tick_and_snapshot()
}

#[tauri::command]
fn set_theme(state: State<'_, AppState>, theme: String) -> TelemetrySnapshot {
    state.engine.set_theme(theme);
    state.engine.tick_and_snapshot()
}

#[tauri::command]
fn add_manual_peer(state: State<'_, AppState>, ip: String) -> Result<PeerInfo, String> {
    state.engine.add_manual_peer(ip)
}

#[tauri::command]
fn remove_manual_peer(state: State<'_, AppState>, peer_id: String) -> TelemetrySnapshot {
    state.engine.remove_manual_peer(&peer_id);
    state.engine.tick_and_snapshot()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let engine = NetVoiceEngine::new();
    let engine_for_telemetry = engine.clone();
    let engine_for_exit = engine.clone();

    tauri::Builder::default()
        .manage(AppState { engine })
        .setup(move |app| {
            // Setup native system tray / menu bar icon
            let show_i = MenuItem::with_id(app, "show", "打开 NetVoice", true, None::<&str>)?;
            let quit_i = MenuItem::with_id(app, "quit", "退出 NetVoice", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show_i, &quit_i])?;

            let mut tray_builder = TrayIconBuilder::new()
                .menu(&menu)
                .tooltip("NetVoice — 局域网低延迟音频")
                .on_menu_event(move |app, event| match event.id.as_ref() {
                    "show" => {
                        if let Some(w) = app.get_webview_window("main") {
                            let _ = w.show();
                            let _ = w.unminimize();
                            let _ = w.set_focus();
                        }
                    }
                    "quit" => {
                        engine_for_exit.shutdown();
                        app.exit(0);
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        let app = tray.app_handle();
                        if let Some(w) = app.get_webview_window("main") {
                            let _ = w.show();
                            let _ = w.unminimize();
                            let _ = w.set_focus();
                        }
                    }
                });

            if let Some(icon) = app.default_window_icon().cloned() {
                tray_builder = tray_builder.icon(icon);
            }
            let _ = tray_builder.build(app);

            // Push live telemetry (audio levels, peers, RTT, buffer) to UI at 20Hz
            let handle = app.handle().clone();
            thread::Builder::new()
                .name("netvoice-telemetry".into())
                .spawn(move || loop {
                    let snap = engine_for_telemetry.tick_and_snapshot();
                    let _ = handle.emit("telemetry", &snap);
                    thread::sleep(Duration::from_millis(50));
                })
                .ok();

            Ok(())
        })
        .on_window_event(|window, event| {
            // Keep audio running in background when user closes the window; click tray/dock to reopen
            if let WindowEvent::CloseRequested { api, .. } = event {
                let _ = window.hide();
                api.prevent_close();
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_snapshot,
            set_role,
            set_device_name,
            connect_peer,
            stop_streaming,
            toggle_receiver,
            set_volume,
            set_boost_mode,
            set_muted,
            set_latency_preset,
            set_input_device,
            set_output_device,
            refresh_devices,
            set_auto_connect,
            set_theme,
            add_manual_peer,
            remove_manual_peer
        ])
        .run(tauri::generate_context!())
        .expect("error while running NetVoice Tauri application");
}
