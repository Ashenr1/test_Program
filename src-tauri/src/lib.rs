mod config;
mod core;
mod win_engine;
mod win_ffi;

use config::AppConfig;
use core::{AppSnapshot, GameBoosterController};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use tauri::image::Image;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_notification::NotificationExt;
use win_engine::{self as we, CacheTarget, GlobalHotkeyHandle, GroupedProcess, PowerPlan};

const TRAY_ID: &str = "main_tray";

struct AppState {
    controller: Arc<GameBoosterController>,
    hotkey: Mutex<Option<GlobalHotkeyHandle>>,
    last_tray_sig: Mutex<String>,
    autotest_cancel: Arc<AtomicBool>,
    autotest_running: Arc<AtomicBool>,
}

#[derive(Serialize)]
struct TelemetryPayload {
    cpu: u32,
    gpu: Option<u32>,
    ram: we::RamStats,
    ram_hw: we::RamHardwareInfo,
    ping_host: String,
    ping_ms: Option<u32>,
    atlas: we::AtlasPingInfo,
}

#[derive(Serialize)]
struct CleanResult {
    freed_mb: f64,
    count: usize,
}

#[derive(Serialize)]
struct StandbyResult {
    ok: bool,
    freed_mb: f64,
    message: String,
}

#[derive(Serialize)]
struct PowerPlansResponse {
    plans: Vec<PowerPlan>,
    active_guid: String,
}

#[derive(Serialize)]
struct NetworkProbeItem {
    id: String,
    label: String,
    host: String,
    port: u16,
    kind: String,
    ping_ms: Option<u32>,
}

#[derive(Serialize)]
struct NetworkProbeResponse {
    items: Vec<NetworkProbeItem>,
    atlas: we::AtlasPingInfo,
}

#[derive(Serialize)]
struct FlushDnsResponse {
    ok: bool,
    message: String,
}

#[derive(Serialize)]
struct ToolActionResponse {
    ok: bool,
    message: String,
}

fn open_or_focus_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
        return;
    }

    let _ = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
        .title("Приоритет Играм v2")
        .inner_size(1120.0, 740.0)
        .min_inner_size(920.0, 620.0)
        .center()
        .decorations(false)
        .resizable(true)
        .transparent(false)
        .build();
}

fn build_tray_menu(app: &AppHandle, ctrl: &GameBoosterController) -> tauri::Result<Menu<tauri::Wry>> {
    let (_, active, game_name) = ctrl.get_tray_status();
    let cfg = ctrl.get_config();
    let mode_label = if active {
        format!("⏹ Выключить Игровой режим ({})", game_name)
    } else {
        "▶ Включить Игровой режим".to_string()
    };

    let mi_open = MenuItem::with_id(app, "open", "📊 Открыть панель управления", true, None::<&str>)?;
    let mi_toggle = MenuItem::with_id(app, "toggle_mode", mode_label, true, None::<&str>)?;
    let mi_trim = MenuItem::with_id(app, "trim_ram", "🧹 Освободить фоновую RAM", true, None::<&str>)?;
    let mi_temp = MenuItem::with_id(app, "clean_temp", "🗑 Очистить %TEMP%", true, None::<&str>)?;
    let sep1 = PredefinedMenuItem::separator(app)?;
    let mi_auto = CheckMenuItem::with_id(
        app,
        "toggle_auto",
        "🤖 Автодетект игр",
        true,
        cfg.auto_detect,
        None::<&str>,
    )?;
    let mi_start = CheckMenuItem::with_id(
        app,
        "toggle_autostart",
        "🚀 Автозапуск с Windows",
        true,
        we::is_autostart_enabled(),
        None::<&str>,
    )?;
    let sep2 = PredefinedMenuItem::separator(app)?;
    let mi_quit = MenuItem::with_id(app, "quit", "❌ Выход", true, None::<&str>)?;

    Menu::with_items(
        app,
        &[&mi_open, &mi_toggle, &mi_trim, &mi_temp, &sep1, &mi_auto, &mi_start, &sep2, &mi_quit],
    )
}

fn update_tray(app: &AppHandle, state: &AppState) {
    let (ram, active, game_name) = state.controller.get_tray_status();
    let sig = format!("{:.1}|{}|{}|{}", ram.available_gb, ram.percent, active, game_name);
    {
        let mut last = state.last_tray_sig.lock().unwrap();
        if *last == sig {
            return;
        }
        *last = sig;
    }

    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let (rgba, w, h) = we::render_tray_icon_rgba(ram.available_gb, ram.percent, active);
        let _ = tray.set_icon(Some(Image::new_owned(rgba, w, h)));
        let mode_str = if active {
            format!("ИГРОВОЙ ({})", game_name)
        } else {
            "Обычный".to_string()
        };
        let tip = format!(
            "Приоритет Играм v2 | {} | Свободно ОЗУ: {:.1}/{:.1} ГБ",
            mode_str, ram.available_gb, ram.total_gb
        );
        let _ = tray.set_tooltip(Some(tip));
        if let Ok(menu) = build_tray_menu(app, &state.controller) {
            let _ = tray.set_menu(Some(menu));
        }
    }
}

fn bind_hotkey(app: AppHandle, state: &AppState, hotkey: &str) -> Option<String> {
    let mut slot = state.hotkey.lock().unwrap();
    if let Some(old) = slot.take() {
        old.stop();
    }
    let handle = app.clone();
    let handle_err = app.clone();
    let err_slot = Arc::new(Mutex::new(None::<String>));
    let err_slot_cb = err_slot.clone();
    *slot = GlobalHotkeyHandle::start(
        hotkey,
        move || {
            let st = handle.state::<AppState>();
            st.controller.toggle_game_mode();
        },
        move |err_msg| {
            *err_slot_cb.lock().unwrap() = Some(err_msg.clone());
            let st = handle_err.state::<AppState>();
            st.controller.log_message(&err_msg);
            let _ = handle_err
                .notification()
                .builder()
                .title("Ошибка горячей клавиши")
                .body(err_msg)
                .show();
        },
    );
    let err = err_slot.lock().unwrap().clone();
    state.controller.set_hotkey_error(err.clone());
    err
}

// ─── Tauri IPC Commands ──────────────────────────────────────────────────────

#[tauri::command]
async fn get_snapshot(state: State<'_, AppState>) -> Result<AppSnapshot, String> {
    let ctrl = state.controller.clone();
    tauri::async_runtime::spawn_blocking(move || ctrl.snapshot())
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn get_telemetry(state: State<'_, AppState>) -> Result<TelemetryPayload, String> {
    let cfg = state.controller.get_config();
    tauri::async_runtime::spawn_blocking(move || {
        let cpu = we::get_cpu_percent();
        let gpu = we::get_gpu_3d_percent();
        let ram = we::get_ram_stats();
        let ram_hw = we::get_ram_hardware_info();
        let ping_host = cfg
            .ping_target
            .first()
            .and_then(|v| v.as_str())
            .unwrap_or("1.1.1.1")
            .to_string();
        let ping_port = cfg
            .ping_target
            .get(1)
            .and_then(|v| v.as_u64())
            .unwrap_or(443) as u16;
        let ping_ms = we::measure_tcp_ping(&ping_host, ping_port, 1500);
        let atlas = we::get_atlas_ping(&cfg.atlas_target);
        TelemetryPayload {
            cpu,
            gpu,
            ram,
            ram_hw,
            ping_host,
            ping_ms,
            atlas,
        }
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn toggle_game_mode(state: State<'_, AppState>) -> Result<(), String> {
    let ctrl = state.controller.clone();
    tauri::async_runtime::spawn_blocking(move || ctrl.toggle_game_mode())
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn trim_background_ram(state: State<'_, AppState>) -> Result<CleanResult, String> {
    let ctrl = state.controller.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let (freed_mb, count) = ctrl.manual_trim_background_ram();
        CleanResult { freed_mb, count }
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn clean_temp(state: State<'_, AppState>) -> Result<CleanResult, String> {
    let ctrl = state.controller.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let (freed_mb, count) = ctrl.manual_clean_temp();
        CleanResult { freed_mb, count }
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn purge_standby_list(state: State<'_, AppState>) -> Result<StandbyResult, String> {
    let ctrl = state.controller.clone();
    tauri::async_runtime::spawn_blocking(move || match ctrl.manual_purge_standby() {
        Ok(freed_mb) => StandbyResult {
            ok: true,
            freed_mb,
            message: format!("Освобождено ~{} МБ кэша ОЗУ", freed_mb),
        },
        Err(err) => StandbyResult {
            ok: false,
            freed_mb: 0.0,
            message: err,
        },
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn get_cache_targets() -> Result<Vec<CacheTarget>, String> {
    tauri::async_runtime::spawn_blocking(we::get_cache_targets)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn clean_selected_caches(
    state: State<'_, AppState>,
    keys: Vec<String>,
) -> Result<CleanResult, String> {
    let ctrl = state.controller.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let (freed_mb, count) = ctrl.manual_clean_caches(&keys);
        CleanResult { freed_mb, count }
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn get_grouped_processes() -> Result<Vec<GroupedProcess>, String> {
    tauri::async_runtime::spawn_blocking(we::get_grouped_processes)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn probe_network(state: State<'_, AppState>) -> Result<NetworkProbeResponse, String> {
    let cfg = state.controller.get_config();
    tauri::async_runtime::spawn_blocking(move || {
        let mut handles = Vec::with_capacity(cfg.network_targets.len());
        for t in cfg.network_targets {
            handles.push(thread::spawn(move || {
                let ping_ms = we::measure_tcp_ping(&t.host, t.port, 1500);
                NetworkProbeItem {
                    id: t.id,
                    label: t.label,
                    host: t.host,
                    port: t.port,
                    kind: t.kind,
                    ping_ms,
                }
            }));
        }
        let atlas_target = cfg.atlas_target;
        let atlas_handle = thread::spawn(move || we::get_atlas_ping(&atlas_target));

        let items: Vec<NetworkProbeItem> = handles
            .into_iter()
            .filter_map(|h| h.join().ok())
            .collect();
        let atlas = atlas_handle.join().unwrap_or(we::AtlasPingInfo {
            running: false,
            connected: false,
            host: String::new(),
            ping_ms: None,
        });
        NetworkProbeResponse { items, atlas }
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn flush_dns(state: State<'_, AppState>) -> Result<FlushDnsResponse, String> {
    let ctrl = state.controller.clone();
    tauri::async_runtime::spawn_blocking(move || match we::flush_dns_cache() {
        Ok(msg) => {
            ctrl.log_message("Сброшен DNS-кэш Windows (ipconfig /flushdns)");
            FlushDnsResponse {
                ok: true,
                message: msg,
            }
        }
        Err(err) => {
            ctrl.log_message(format!("Ошибка сброса DNS-кэша: {}", err));
            FlushDnsResponse {
                ok: false,
                message: err,
            }
        }
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn get_tools_status(
    state: State<'_, AppState>,
    force_probe: Option<bool>,
) -> Result<we::ToolsStatus, String> {
    let cfg = state.controller.get_config();
    let ctrl = state.controller.clone();
    let force = force_probe.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || {
        let status = we::get_tools_status(
            &cfg.background_rules.whitelist,
            &cfg.tools.zapret_path,
            &cfg.tools.tgws_path,
            force,
        );
        // Автоподхват путей к запущенным Zapret (только .bat, не голый winws*.exe!) и TG WS Proxy
        let mut updated = cfg.clone();
        let mut changed = false;
        let z_missing = updated.tools.zapret_path.is_empty()
            || !std::path::Path::new(&updated.tools.zapret_path).exists();
        if z_missing {
            if let Some(best_bat) = status
                .zapret_strategies
                .iter()
                .find(|p| {
                    std::path::Path::new(p)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(|n| n.eq_ignore_ascii_case("general.bat"))
                        .unwrap_or(false)
                })
                .or_else(|| status.zapret_strategies.first())
            {
                updated.tools.zapret_path = best_bat.clone();
                changed = true;
            }
        }
        if (updated.tools.tgws_path.is_empty()
            || !std::path::Path::new(&updated.tools.tgws_path).exists())
            && !status.tgws.exe_path.is_empty()
        {
            updated.tools.tgws_path = status.tgws.exe_path.clone();
            changed = true;
        }
        if changed {
            ctrl.reload_config(updated);
        }
        status
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn pick_tool_file(app: AppHandle, title: String) -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let picked = app
            .dialog()
            .file()
            .set_title(title)
            .add_filter("Запуск (EXE / BAT / CMD)", &["exe", "bat", "cmd", "lnk"])
            .blocking_pick_file();
        picked.map(|p| p.to_string())
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn launch_tool(
    state: State<'_, AppState>,
    tool: String,
    path: String,
) -> Result<ToolActionResponse, String> {
    let ctrl = state.controller.clone();
    tauri::async_runtime::spawn_blocking(move || match we::launch_external_tool(&path) {
        Ok(msg) => {
            let label = if tool == "zapret" { "Zapret" } else { "TG WS Proxy" };
            ctrl.log_message(format!("Запущен {}: {}", label, path));
            ToolActionResponse {
                ok: true,
                message: msg,
            }
        }
        Err(err) => ToolActionResponse {
            ok: false,
            message: err,
        },
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn stop_tool(state: State<'_, AppState>, tool: String) -> Result<ToolActionResponse, String> {
    let ctrl = state.controller.clone();
    if tool == "tgws" {
        // При ручной остановке выключаем watchdog, чтобы он не перезапустил прокси обратно
        let mut cfg = ctrl.get_config();
        if cfg.tools.tgws_watchdog {
            cfg.tools.tgws_watchdog = false;
            ctrl.reload_config(cfg);
        }
    }
    tauri::async_runtime::spawn_blocking(move || match we::stop_external_tool(&tool) {
        Ok(msg) => {
            let label = if tool == "zapret" { "Zapret" } else { "TG WS Proxy" };
            ctrl.log_message(format!("Остановка {}: {}", label, msg));
            ToolActionResponse {
                ok: true,
                message: msg,
            }
        }
        Err(err) => ToolActionResponse {
            ok: false,
            message: err,
        },
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn restart_tool(
    state: State<'_, AppState>,
    tool: String,
    path: String,
) -> Result<ToolActionResponse, String> {
    let ctrl = state.controller.clone();
    tauri::async_runtime::spawn_blocking(move || match we::restart_external_tool(&tool, &path) {
        Ok(msg) => {
            let label = if tool == "zapret" { "Zapret" } else { "TG WS Proxy" };
            ctrl.log_message(format!("Перезапущен {}: {}", label, path));
            ToolActionResponse {
                ok: true,
                message: msg,
            }
        }
        Err(err) => ToolActionResponse {
            ok: false,
            message: err,
        },
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn repair_tools_network(
    state: State<'_, AppState>,
    zapret_path: String,
) -> Result<ToolActionResponse, String> {
    let ctrl = state.controller.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut parts: Vec<String> = Vec::new();
        match we::flush_dns_cache() {
            Ok(_) => parts.push("DNS сброшен".to_string()),
            Err(e) => parts.push(format!("DNS: {}", e)),
        }
        let z_path = zapret_path.trim();
        if !z_path.is_empty() && std::path::Path::new(z_path).exists() && !we::is_raw_winws_exe(z_path) {
            match we::restart_external_tool("zapret", z_path) {
                Ok(_) => {
                    parts.push("Zapret перезапущен".to_string());
                    thread::sleep(Duration::from_millis(1200));
                }
                Err(e) => parts.push(format!("Zapret: {}", e)),
            }
        } else if we::is_raw_winws_exe(z_path) {
            parts.push("Zapret: выберите .bat-стратегию".to_string());
        }
        let cfg = ctrl.get_config();
        let status = we::get_tools_status(
            &cfg.background_rules.whitelist,
            &cfg.tools.zapret_path,
            &cfg.tools.tgws_path,
            true,
        );
        parts.push(format!(
            "YouTube: {}",
            if status.youtube_check.ok { "OK" } else { &status.youtube_check.detail }
        ));
        parts.push(format!(
            "Discord: {}",
            if status.discord_check.ok { "OK" } else { &status.discord_check.detail }
        ));
        let summary = parts.join(" • ");
        ctrl.log_message(format!("Починка сети: {}", summary));
        ToolActionResponse {
            ok: status.youtube_check.ok || status.discord_check.ok,
            message: summary,
        }
    })
    .await
    .map_err(|e| e.to_string())
}

#[derive(Serialize)]
struct AutotestResponse {
    ok: bool,
    message: String,
    chosen_path: Option<String>,
    results: Vec<we::StrategyTestResult>,
}

#[tauri::command]
async fn autotest_zapret(
    state: State<'_, AppState>,
    zapret_path: String,
) -> Result<AutotestResponse, String> {
    if state.autotest_running.swap(true, Ordering::SeqCst) {
        return Ok(AutotestResponse {
            ok: false,
            message: "Автоподбор уже выполняется".to_string(),
            chosen_path: None,
            results: Vec::new(),
        });
    }
    state.autotest_cancel.store(false, Ordering::SeqCst);
    let cancel = state.autotest_cancel.clone();
    let running = state.autotest_running.clone();
    let ctrl = state.controller.clone();
    let res = tauri::async_runtime::spawn_blocking(move || {
        let out = we::autotest_zapret_strategies(&zapret_path, &cancel);
        running.store(false, Ordering::SeqCst);
        out
    })
    .await
    .map_err(|e| {
        state.autotest_running.store(false, Ordering::SeqCst);
        e.to_string()
    })?;

    match res {
        Ok((chosen, results)) => {
            let msg = if let Some(ref p) = chosen {
                let mut cfg = ctrl.get_config();
                cfg.tools.zapret_path = p.clone();
                ctrl.reload_config(cfg);
                let name = std::path::Path::new(p)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(p);
                let m = format!("Выбрана лучшая стратегия: {}", name);
                ctrl.log_message(format!("Автоподбор Zapret: {}", m));
                m
            } else {
                let m = "Ни одна стратегия не прошла HTTPS-проверку".to_string();
                ctrl.log_message(format!("Автоподбор Zapret: {}", m));
                m
            };
            Ok(AutotestResponse {
                ok: chosen.is_some(),
                message: msg,
                chosen_path: chosen,
                results,
            })
        }
        Err(err) => Ok(AutotestResponse {
            ok: false,
            message: err,
            chosen_path: None,
            results: Vec::new(),
        }),
    }
}

#[tauri::command]
fn stop_autotest(state: State<'_, AppState>) {
    state.autotest_cancel.store(true, Ordering::SeqCst);
}

#[tauri::command]
fn open_list_file(path: String) -> Result<(), String> {
    we::open_text_file(&path)
}

#[tauri::command]
fn open_tool_folder(path: String) -> Result<(), String> {
    we::open_in_explorer(&path)
}

#[tauri::command]
fn list_power_plans() -> PowerPlansResponse {
    let (plans, active_guid) = we::list_power_plans();
    PowerPlansResponse { plans, active_guid }
}

#[tauri::command]
async fn save_config(
    app: AppHandle,
    state: State<'_, AppState>,
    cfg: AppConfig,
) -> Result<AppSnapshot, String> {
    let ctrl = state.controller.clone();
    let old_hk = ctrl.get_config().hotkey;
    let saved_hk = cfg.hotkey.clone();
    let mut snap = tauri::async_runtime::spawn_blocking(move || {
        let _ = ctrl.reload_config(cfg);
        ctrl.snapshot()
    })
    .await
    .map_err(|e| e.to_string())?;
    if saved_hk.trim() != old_hk && !saved_hk.trim().is_empty() {
        snap.hotkey_error = bind_hotkey(app, &state, &snap.config.hotkey);
    }
    Ok(snap)
}

#[tauri::command]
fn set_autostart(state: State<'_, AppState>, enabled: bool) -> bool {
    let _ = we::set_autostart(enabled);
    let actual = we::is_autostart_enabled_cached();
    state.controller.log_message(if actual {
        "Автозапуск с Windows включён"
    } else {
        "Автозапуск с Windows выключен"
    });
    actual
}

#[tauri::command]
async fn load_game_icons(state: State<'_, AppState>) -> Result<HashMap<String, String>, String> {
    let ctrl = state.controller.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let cfg = ctrl.get_config();
        let exes: Vec<String> = cfg.games.iter().map(|g| g.exe.clone()).collect();
        let known: HashMap<String, String> = cfg
            .games
            .iter()
            .filter_map(|g| g.exe_path.as_ref().map(|p| (g.exe.clone(), p.clone())))
            .collect();
        let found = we::find_game_exe_paths(&exes, &known);
        if !found.is_empty() {
            ctrl.update_game_paths(&found);
        }
        let mut icons = HashMap::new();
        for g in &cfg.games {
            if let Some(p) = found.get(&g.exe).or_else(|| known.get(&g.exe)) {
                if let Some(url) = we::extract_exe_icon_data_url(p) {
                    icons.insert(g.exe.clone(), url);
                }
            }
        }
        icons
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn pick_exe_file(app: AppHandle) -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let picked = app
            .dialog()
            .file()
            .set_title("Выберите исполняемый файл игры")
            .add_filter("Исполняемые файлы", &["exe"])
            .blocking_pick_file();
        picked.map(|p| p.to_string())
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
fn hide_to_tray(app: AppHandle) {
    // Уничтожаем окно, чтобы WebView2 полностью освободил ОЗУ на время игры
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.destroy();
    }
}

#[tauri::command]
fn quit_app(app: AppHandle, state: State<'_, AppState>) {
    state.controller.stop();
    if let Some(hk) = state.hotkey.lock().unwrap().take() {
        hk.stop();
    }
    app.exit(0);
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let _single_instance = match win_ffi::SingleInstanceGuard::acquire(
        "Global\\GamePriorityBooster_V2_SingleInstance_Mutex",
    ) {
        Some(g) => g,
        None => return,
    };

    let controller = GameBoosterController::new();
    let app_state = AppState {
        controller: controller.clone(),
        hotkey: Mutex::new(None),
        last_tray_sig: Mutex::new(String::new()),
        autotest_cancel: Arc::new(AtomicBool::new(false)),
        autotest_running: Arc::new(AtomicBool::new(false)),
    };

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .manage(app_state)
        .invoke_handler(tauri::generate_handler![
            get_snapshot,
            get_telemetry,
            toggle_game_mode,
            trim_background_ram,
            clean_temp,
            purge_standby_list,
            get_cache_targets,
            clean_selected_caches,
            get_grouped_processes,
            probe_network,
            flush_dns,
            get_tools_status,
            pick_tool_file,
            launch_tool,
            stop_tool,
            restart_tool,
            repair_tools_network,
            autotest_zapret,
            stop_autotest,
            open_list_file,
            open_tool_folder,
            list_power_plans,
            save_config,
            set_autostart,
            load_game_icons,
            pick_exe_file,
            hide_to_tray,
            quit_app,
        ])
        .setup(move |app| {
            let handle = app.handle().clone();

            // Register controller callbacks
            let h_change = handle.clone();
            let h_notify = handle.clone();
            let h_hide = handle.clone();
            controller.set_callbacks(
                Arc::new(move || {
                    let st = h_change.state::<AppState>();
                    update_tray(&h_change, &st);
                    let snap = st.controller.snapshot();
                    let _ = h_change.emit("state-changed", snap);
                }),
                Arc::new(move |title, body| {
                    let _ = h_notify
                        .notification()
                        .builder()
                        .title(title)
                        .body(body)
                        .show();
                }),
            );
            controller.set_hide_window_callback(Arc::new(move || {
                let h_main = h_hide.clone();
                let _ = h_hide.run_on_main_thread(move || {
                    if let Some(win) = h_main.get_webview_window("main") {
                        let _ = win.destroy();
                        let st = h_main.state::<AppState>();
                        st.controller.log_message("Окно выгружено в трей для экономии ОЗУ");
                    }
                });
            }));

            // Initial tray icon & menu
            let (ram, active, _) = controller.get_tray_status();
            let (rgba, w, h) = we::render_tray_icon_rgba(ram.available_gb, ram.percent, active);
            let menu = build_tray_menu(&handle, &controller)?;

            let _tray = TrayIconBuilder::with_id(TRAY_ID)
                .icon(Image::new_owned(rgba, w, h))
                .tooltip("Приоритет Играм v2")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| {
                    let st = app.state::<AppState>();
                    match event.id().as_ref() {
                        "open" => open_or_focus_window(app),
                        "toggle_mode" => {
                            let ctrl = st.controller.clone();
                            thread::spawn(move || ctrl.toggle_game_mode());
                        }
                        "trim_ram" => {
                            let ctrl = st.controller.clone();
                            thread::spawn(move || {
                                ctrl.manual_trim_background_ram();
                            });
                        }
                        "clean_temp" => {
                            let ctrl = st.controller.clone();
                            thread::spawn(move || {
                                ctrl.manual_clean_temp();
                            });
                        }
                        "toggle_auto" => {
                            let mut cfg = st.controller.get_config();
                            cfg.auto_detect = !cfg.auto_detect;
                            st.controller.reload_config(cfg);
                        }
                        "toggle_autostart" => {
                            let next = !we::is_autostart_enabled();
                            we::set_autostart(next);
                            *st.last_tray_sig.lock().unwrap() = String::new();
                            update_tray(app, &st);
                        }
                        "quit" => {
                            st.controller.stop();
                            if let Some(hk) = st.hotkey.lock().unwrap().take() {
                                hk.stop();
                            }
                            app.exit(0);
                        }
                        _ => {}
                    }
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        open_or_focus_window(tray.app_handle());
                    }
                })
                .build(app)?;

            // Start hotkey & watchdog & warm autostart cache in background
            thread::spawn(|| {
                we::refresh_autostart_cache();
            });
            let hk = controller.get_config().hotkey;
            bind_hotkey(handle.clone(), &handle.state::<AppState>(), &hk);
            controller.start_watchdog();

            // Periodic tray & autostart cache refresher
            let h_tick = handle.clone();
            thread::spawn(move || {
                let mut ticks: u32 = 0;
                loop {
                    thread::sleep(Duration::from_millis(2500));
                    ticks = ticks.wrapping_add(1);
                    if ticks % 24 == 0 {
                        we::refresh_autostart_cache();
                    }
                    let st = h_tick.state::<AppState>();
                    update_tray(&h_tick, &st);
                }
            });

            // Open window on launch unless --minimized is passed
            let start_min = std::env::args().any(|a| a == "--minimized" || a == "--tray");
            if !start_min {
                open_or_focus_window(&handle);
            }

            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("Ошибка сборки Приоритет Играм v2")
        .run(|app, event| match event {
            tauri::RunEvent::ExitRequested { api, code, .. } => {
                if code.is_none() {
                    api.prevent_exit();
                } else {
                    let st = app.state::<AppState>();
                    st.controller.stop();
                    let hk = st.hotkey.lock().unwrap().take();
                    if let Some(hk) = hk {
                        hk.stop();
                    }
                }
            }
            tauri::RunEvent::Exit => {
                let st = app.state::<AppState>();
                st.controller.stop();
                let hk = st.hotkey.lock().unwrap().take();
                if let Some(hk) = hk {
                    hk.stop();
                }
            }
            _ => {}
        });
}
