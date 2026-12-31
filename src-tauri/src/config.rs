use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

const MAX_LOG_BYTES: u64 = 512 * 1024; // 512 KB

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GameEntry {
    pub exe: String,
    pub name: String,
    #[serde(default = "default_priority_mode")]
    pub priority_mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exe_path: Option<String>,
}

fn default_priority_mode() -> String {
    "above_normal".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackgroundRules {
    #[serde(default)]
    pub eco: Vec<String>,
    #[serde(default)]
    pub suspend: Vec<String>,
    #[serde(default)]
    pub whitelist: Vec<String>,
}

impl Default for BackgroundRules {
    fn default() -> Self {
        Self {
            eco: vec![
                "chrome.exe",
                "msedge.exe",
                "browser.exe",
                "yandexmusic.exe",
                "яндекс музыка.exe",
                "steamwebhelper.exe",
                "epicgameslauncher.exe",
                "battle.net.exe",
                "qbittorrent.exe",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
            suspend: Vec::new(),
            whitelist: vec![
                "discord.exe",
                "winws.exe",
                "winws2.exe",
                "tgwsproxy.exe",
                "tgwsproxy_windows.exe",
                "dnstraywidget.exe",
                "zerotier_desktop_ui.exe",
                "audiodg.exe",
                "explorer.exe",
                "dwm.exe",
                "antigravity ide.exe",
                "agy.exe",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetworkTarget {
    pub id: String,
    pub label: String,
    pub host: String,
    #[serde(default = "default_port_443")]
    pub port: u16,
    #[serde(default)]
    pub kind: String, // "dns" | "game" | "custom"
}

fn default_port_443() -> u16 {
    443
}

pub fn default_network_targets() -> Vec<NetworkTarget> {
    vec![
        NetworkTarget {
            id: "cloudflare".into(),
            label: "Cloudflare".into(),
            host: "1.1.1.1".into(),
            port: 443,
            kind: "dns".into(),
        },
        NetworkTarget {
            id: "google".into(),
            label: "Google DNS".into(),
            host: "8.8.8.8".into(),
            port: 443,
            kind: "dns".into(),
        },
        NetworkTarget {
            id: "steam".into(),
            label: "Steam / Valve".into(),
            host: "store.steampowered.com".into(),
            port: 443,
            kind: "game".into(),
        },
        NetworkTarget {
            id: "steamcommunity".into(),
            label: "Steam Community".into(),
            host: "steamcommunity.com".into(),
            port: 443,
            kind: "game".into(),
        },
    ]
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ToolsConfig {
    #[serde(default)]
    pub zapret_path: String,
    #[serde(default)]
    pub tgws_path: String,
    #[serde(default)]
    pub tgws_watchdog: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default = "default_true")]
    pub auto_detect: bool,
    #[serde(default = "default_poll")]
    pub poll_interval_sec: u64,
    #[serde(default = "default_hotkey")]
    pub hotkey: String,
    #[serde(default = "default_true")]
    pub trim_background_ram_on_enter: bool,
    #[serde(default)]
    pub clean_temp_on_enter: bool,
    #[serde(default = "default_temp_age")]
    pub temp_min_age_hours: f64,
    #[serde(default)]
    pub power_plan_on_game: String,
    #[serde(default = "default_true")]
    pub show_notifications: bool,
    #[serde(default = "default_true")]
    pub auto_hide_on_game: bool,
    #[serde(default)]
    pub purge_standby_on_game: bool,
    #[serde(default)]
    pub pause_wsearch_on_game: bool,
    #[serde(default)]
    pub suspend_amdrsserv_on_game: bool,
    #[serde(default)]
    pub suspend_searchhost_on_game: bool,
    #[serde(default)]
    pub suspend_winstore_on_game: bool,
    #[serde(default)]
    pub pause_gamingservices_on_game: bool,
    #[serde(default = "default_ping_target")]
    pub ping_target: Vec<serde_json::Value>,
    #[serde(default)]
    pub atlas_target: Vec<serde_json::Value>,
    #[serde(default = "default_network_targets")]
    pub network_targets: Vec<NetworkTarget>,
    #[serde(default)]
    pub tools: ToolsConfig,
    #[serde(default = "default_games")]
    pub games: Vec<GameEntry>,
    #[serde(default)]
    pub background_rules: BackgroundRules,
}

fn default_true() -> bool {
    true
}
fn default_poll() -> u64 {
    3
}
fn default_hotkey() -> String {
    "Ctrl+Alt+G".to_string()
}
fn default_temp_age() -> f64 {
    24.0
}
fn default_ping_target() -> Vec<serde_json::Value> {
    vec![serde_json::json!("1.1.1.1"), serde_json::json!(443)]
}
fn default_games() -> Vec<GameEntry> {
    vec![
        GameEntry {
            exe: "dota2.exe".into(),
            name: "Dota 2".into(),
            priority_mode: "above_normal".into(),
            exe_path: None,
        },
        GameEntry {
            exe: "cs2.exe".into(),
            name: "Counter-Strike 2".into(),
            priority_mode: "none".into(),
            exe_path: None,
        },
        GameEntry {
            exe: "witcher3.exe".into(),
            name: "The Witcher 3".into(),
            priority_mode: "above_normal".into(),
            exe_path: None,
        },
        GameEntry {
            exe: "cyberpunk2077.exe".into(),
            name: "Cyberpunk 2077".into(),
            priority_mode: "above_normal".into(),
            exe_path: None,
        },
        GameEntry {
            exe: "gta5.exe".into(),
            name: "GTA V".into(),
            priority_mode: "above_normal".into(),
            exe_path: None,
        },
        GameEntry {
            exe: "eldenring.exe".into(),
            name: "Elden Ring".into(),
            priority_mode: "above_normal".into(),
            exe_path: None,
        },
        GameEntry {
            exe: "r5apex.exe".into(),
            name: "Apex Legends".into(),
            priority_mode: "none".into(),
            exe_path: None,
        },
    ]
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            auto_detect: true,
            poll_interval_sec: 3,
            hotkey: default_hotkey(),
            trim_background_ram_on_enter: true,
            clean_temp_on_enter: false,
            temp_min_age_hours: 24.0,
            power_plan_on_game: String::new(),
            show_notifications: true,
            auto_hide_on_game: true,
            purge_standby_on_game: false,
            pause_wsearch_on_game: false,
            suspend_amdrsserv_on_game: false,
            suspend_searchhost_on_game: false,
            suspend_winstore_on_game: false,
            pause_gamingservices_on_game: false,
            ping_target: default_ping_target(),
            atlas_target: Vec::new(),
            network_targets: default_network_targets(),
            tools: ToolsConfig::default(),
            games: default_games(),
            background_rules: BackgroundRules::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SuspendedProcessEntry {
    pub pid: u32,
    #[serde(default)]
    pub exe: String,
    #[serde(default)]
    pub create_time: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RecoveryState {
    #[serde(default)]
    pub boot_epoch_sec: u64,
    #[serde(default)]
    pub suspended_entries: Vec<SuspendedProcessEntry>,
    /// Legacy field kept only for backward-compatible deserialization (never blindly resumed).
    #[serde(default)]
    pub suspended_pids: Vec<u32>,
    #[serde(default)]
    pub prev_power_guid: String,
    #[serde(default)]
    pub stopped_services: Vec<String>,
}

pub fn base_dir() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            // In `cargo run` / `tauri dev`, exe lives in src-tauri/target/{debug,release}.
            // Check if config.json exists two/three levels up for dev convenience.
            if dir.join("config.json").exists() {
                return dir.to_path_buf();
            }
            if let Some(p1) = dir.parent() {
                if let Some(p2) = p1.parent() {
                    if let Some(p3) = p2.parent() {
                        if p3.join("config.json").exists() {
                            return p3.to_path_buf();
                        }
                    }
                }
            }
            return dir.to_path_buf();
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

pub fn config_path() -> PathBuf {
    base_dir().join("config.json")
}

pub fn recovery_path() -> PathBuf {
    base_dir().join("recovery_state.json")
}

pub fn log_path() -> PathBuf {
    base_dir().join("app.log")
}

fn log_old_path() -> PathBuf {
    base_dir().join("app.log.old")
}

fn atomic_write_string(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp_name = format!(
        "{}.tmp",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("data")
    );
    let tmp_path = path.with_file_name(tmp_name);
    {
        let mut f = File::create(&tmp_path).map_err(|e| e.to_string())?;
        f.write_all(content.as_bytes()).map_err(|e| e.to_string())?;
        let _ = f.sync_all();
    }
    if let Err(e) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(path);
        fs::rename(&tmp_path, path).map_err(|_| {
            let _ = fs::remove_file(&tmp_path);
            e.to_string()
        })?;
    }
    Ok(())
}

pub fn append_log_line(line: &str) {
    let path = log_path();
    if let Ok(meta) = fs::metadata(&path) {
        if meta.len() >= MAX_LOG_BYTES {
            let old = log_old_path();
            let _ = fs::remove_file(&old);
            let _ = fs::rename(&path, &old);
        }
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{}", line);
    }
}

pub fn load_recent_logs(max_lines: usize) -> Vec<String> {
    let path = log_path();
    let Ok(content) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    let mut lines: Vec<String> = content
        .lines()
        .map(|l| l.trim_end().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    if lines.len() > max_lines {
        lines = lines.split_off(lines.len() - max_lines);
    }
    lines.reverse(); // newest first
    lines
}

pub fn normalize_config(mut cfg: AppConfig) -> AppConfig {
    let norm_list = |items: Vec<String>| -> Vec<String> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for s in items {
            let l = s.trim().to_lowercase();
            if !l.is_empty() && seen.insert(l.clone()) {
                out.push(l);
            }
        }
        out
    };

    cfg.background_rules.eco = norm_list(cfg.background_rules.eco);
    cfg.background_rules.suspend = norm_list(cfg.background_rules.suspend);
    cfg.background_rules.whitelist = norm_list(cfg.background_rules.whitelist);

    let mut seen_games = HashSet::new();
    let mut clean_games = Vec::new();
    for g in cfg.games {
        let exe = g.exe.trim().to_lowercase();
        if exe.is_empty() || !seen_games.insert(exe.clone()) {
            continue;
        }
        let pm = match g.priority_mode.as_str() {
            "above_normal" | "high" | "none" => g.priority_mode,
            _ => "above_normal".to_string(),
        };
        let name = if g.name.trim().is_empty() {
            exe.clone()
        } else {
            g.name.trim().to_string()
        };
        let exe_path = g
            .exe_path
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty());
        clean_games.push(GameEntry {
            exe,
            name,
            priority_mode: pm,
            exe_path,
        });
    }
    if cfg.network_targets.is_empty() {
        cfg.network_targets = default_network_targets();
    } else {
        cfg.network_targets = cfg
            .network_targets
            .into_iter()
            .filter_map(|mut t| {
                t.host = t.host.trim().to_string();
                if t.host.is_empty() {
                    return None;
                }
                if t.port == 0 {
                    t.port = 443;
                }
                if t.label.trim().is_empty() {
                    t.label = t.host.clone();
                } else {
                    t.label = t.label.trim().to_string();
                }
                if t.id.trim().is_empty() {
                    t.id = format!("{}:{}", t.host, t.port);
                }
                if t.kind.trim().is_empty() {
                    t.kind = "custom".to_string();
                }
                Some(t)
            })
            .collect();
        if cfg.network_targets.is_empty() {
            cfg.network_targets = default_network_targets();
        }
    }
    cfg.games = clean_games;
    cfg.poll_interval_sec = cfg.poll_interval_sec.max(2);
    if cfg.hotkey.trim().is_empty() {
        cfg.hotkey = default_hotkey();
    }
    cfg
}

pub fn load_config() -> AppConfig {
    let path = config_path();
    if !path.exists() {
        let cfg = AppConfig::default();
        let _ = save_config(&cfg);
        return cfg;
    }
    let raw = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(_) => {
            let cfg = AppConfig::default();
            let _ = save_config(&cfg);
            return cfg;
        }
    };
    let parsed: AppConfig = match serde_json::from_str(&raw) {
        Ok(c) => c,
        Err(_) => {
            let cfg = AppConfig::default();
            let _ = save_config(&cfg);
            return cfg;
        }
    };
    normalize_config(parsed)
}

pub fn save_config(cfg: &AppConfig) -> Result<(), String> {
    let path = config_path();
    let json = serde_json::to_string_pretty(cfg).map_err(|e| e.to_string())?;
    atomic_write_string(&path, &json)
}

pub fn save_recovery_state(
    boot_epoch_sec: u64,
    suspended_entries: &[SuspendedProcessEntry],
    prev_power_guid: &str,
    stopped_services: &[String],
) {
    let state = RecoveryState {
        boot_epoch_sec,
        suspended_entries: suspended_entries.to_vec(),
        suspended_pids: Vec::new(),
        prev_power_guid: prev_power_guid.to_string(),
        stopped_services: stopped_services.to_vec(),
    };
    if let Ok(json) = serde_json::to_string_pretty(&state) {
        let _ = atomic_write_string(&recovery_path(), &json);
    }
}

pub fn load_recovery_state() -> RecoveryState {
    let path = recovery_path();
    if !path.exists() {
        return RecoveryState::default();
    }
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn clear_recovery_state() {
    let path = recovery_path();
    if path.exists() {
        let _ = fs::remove_file(path);
    }
}
