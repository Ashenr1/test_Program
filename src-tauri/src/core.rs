//! Оркестратор игрового режима, автодетекта, применения правил и безопасного отката.

use crate::config::{self, AppConfig, GameEntry};
use crate::win_engine as we;
use crate::win_ffi;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

const MAX_LOGS: usize = 160;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunningGameStatus {
    pub pid: u32,
    pub priority_code: Option<u32>,
    pub priority_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSnapshot {
    pub active: bool,
    pub manual_mode: bool,
    pub active_game_name: String,
    pub active_game_exe: String,
    pub last_freed_mb: f64,
    pub last_temp_freed_mb: f64,
    pub autostart_enabled: bool,
    pub is_admin: bool,
    pub ram: we::RamStats,
    pub running_games: HashMap<String, RunningGameStatus>,
    pub config: AppConfig,
    pub logs: Vec<String>,
}

struct InnerState {
    config: AppConfig,
    active: bool,
    manual_mode: bool,
    active_game_name: String,
    active_game_exe: String,
    suppressed_exes: HashSet<String>,
    saved_priorities: HashMap<u32, u32>,
    eco_pids: HashSet<u32>,
    boosted_pids: HashSet<u32>,
    suspended_pids: HashSet<u32>,
    stopped_services: HashSet<String>,
    prev_power_guid: String,
    last_freed_mb: f64,
    last_temp_freed_mb: f64,
    logs: VecDeque<String>,
}

impl InnerState {
    fn log(&mut self, msg: impl Into<String>) {
        let line = format!("[{}] {}", win_ffi::local_time_hms(), msg.into());
        self.logs.push_front(line);
        while self.logs.len() > MAX_LOGS {
            self.logs.pop_back();
        }
    }
}

type NotifyFn = Arc<dyn Fn(String, String) + Send + Sync>;
type ChangeFn = Arc<dyn Fn() + Send + Sync>;

pub struct GameBoosterController {
    inner: Mutex<InnerState>,
    on_change: Mutex<Option<ChangeFn>>,
    on_notify: Mutex<Option<NotifyFn>>,
    on_hide_window: Mutex<Option<ChangeFn>>,
    stopped: Mutex<bool>,
}

impl GameBoosterController {
    pub fn new() -> Arc<Self> {
        let cfg = config::load_config();
        let ctrl = Arc::new(Self {
            inner: Mutex::new(InnerState {
                config: cfg,
                active: false,
                manual_mode: false,
                active_game_name: String::new(),
                active_game_exe: String::new(),
                suppressed_exes: HashSet::new(),
                saved_priorities: HashMap::new(),
                eco_pids: HashSet::new(),
                boosted_pids: HashSet::new(),
                suspended_pids: HashSet::new(),
                stopped_services: HashSet::new(),
                prev_power_guid: String::new(),
                last_freed_mb: 0.0,
                last_temp_freed_mb: 0.0,
                logs: VecDeque::new(),
            }),
            on_change: Mutex::new(None),
            on_notify: Mutex::new(None),
            on_hide_window: Mutex::new(None),
            stopped: Mutex::new(false),
        });
        ctrl.recover_previous_session();
        ctrl
    }

    pub fn set_callbacks(&self, on_change: ChangeFn, on_notify: NotifyFn) {
        *self.on_change.lock().unwrap() = Some(on_change);
        *self.on_notify.lock().unwrap() = Some(on_notify);
    }

    pub fn set_hide_window_callback(&self, on_hide_window: ChangeFn) {
        *self.on_hide_window.lock().unwrap() = Some(on_hide_window);
    }

    fn hide_window(&self) {
        let cb = self.on_hide_window.lock().unwrap().clone();
        if let Some(f) = cb {
            f();
        }
    }

    fn emit_change(&self) {
        let cb = self.on_change.lock().unwrap().clone();
        if let Some(f) = cb {
            f();
        }
    }

    fn notify(&self, title: &str, body: &str) {
        let show = self.inner.lock().unwrap().config.show_notifications;
        if !show {
            return;
        }
        let cb = self.on_notify.lock().unwrap().clone();
        if let Some(f) = cb {
            f(title.to_string(), body.to_string());
        }
    }

    fn recover_previous_session(&self) {
        let state = config::load_recovery_state();
        let mut resumed = 0usize;
        for pid in &state.suspended_pids {
            if we::pid_exists(*pid) && we::resume_process(*pid) {
                resumed += 1;
            }
        }
        let mut restarted = 0usize;
        for svc in &state.stopped_services {
            if we::start_windows_service(svc).is_ok() {
                restarted += 1;
            }
        }
        if !state.prev_power_guid.is_empty() {
            we::set_power_plan(&state.prev_power_guid);
        }
        config::clear_recovery_state();
        if resumed > 0 || restarted > 0 {
            self.inner.lock().unwrap().log(format!(
                "Восстановлено после прошлого сбоя: процессов={}, служб={}",
                resumed, restarted
            ));
        }
    }

    pub fn start_watchdog(self: &Arc<Self>) {
        self.inner.lock().unwrap().log("Мониторинг запущен (Rust engine)");
        let me = Arc::clone(self);
        thread::spawn(move || {
            while !*me.stopped.lock().unwrap() {
                let (interval, auto_detect) = {
                    let s = me.inner.lock().unwrap();
                    (s.config.poll_interval_sec.max(2), s.config.auto_detect)
                };

                // Clear suppressed games that are no longer running
                {
                    let has_sup = !me.inner.lock().unwrap().suppressed_exes.is_empty();
                    if has_sup {
                        let running: HashSet<String> = we::list_processes()
                            .into_iter()
                            .map(|p| p.name_lower)
                            .collect();
                        me.inner
                            .lock()
                            .unwrap()
                            .suppressed_exes
                            .retain(|e| running.contains(e));
                    }
                }

                if auto_detect {
                    let found = me.find_running_tracked_game();
                    let action = {
                        let s = me.inner.lock().unwrap();
                        if let Some(game) = found {
                            if !s.active && !s.suppressed_exes.contains(&game.exe) {
                                Some((true, game.name, game.exe))
                            } else if s.active {
                                Some((false, String::new(), String::new())) // reapply bg
                            } else {
                                None
                            }
                        } else if s.active && !s.manual_mode {
                            Some((false, "__STOP__".to_string(), String::new()))
                        } else if s.active {
                            Some((false, String::new(), String::new()))
                        } else {
                            None
                        }
                    };
                    if let Some((enable, name, exe)) = action {
                        if enable {
                            me.enable_game_mode(false, &name, &exe);
                        } else if name == "__STOP__" {
                            me.disable_game_mode(false, false);
                        } else {
                            me.apply_rules(false);
                        }
                    }
                } else {
                    let is_active = me.inner.lock().unwrap().active;
                    if is_active {
                        me.apply_rules(false);
                    }
                }

                thread::sleep(Duration::from_secs(interval));
            }
        });
    }

    pub fn stop(&self) {
        *self.stopped.lock().unwrap() = true;
        if self.inner.lock().unwrap().active {
            self.disable_game_mode(false, true);
        }
    }

    pub fn reload_config(&self, new_cfg: AppConfig) -> AppConfig {
        let normalized = config::normalize_config(new_cfg);
        let _ = config::save_config(&normalized);
        let is_active = {
            let mut s = self.inner.lock().unwrap();
            s.config = normalized.clone();
            s.active
        };
        if is_active {
            self.reconcile_live_rules();
        }
        self.emit_change();
        normalized
    }

    /// Немедленно откатывает снятые/изменённые правила и применяет новые прямо во время Игрового режима.
    fn reconcile_live_rules(&self) {
        let proc_names: HashMap<u32, String> = we::list_processes()
            .into_iter()
            .map(|p| (p.pid, p.name_lower))
            .collect();

        let (eco_set, susp_set, wl_set, games_map, cur_susp, cur_eco, cur_boost, saved_prio) = {
            let s = self.inner.lock().unwrap();
            if !s.active {
                return;
            }
            (
                s.config.background_rules.eco.iter().cloned().collect::<HashSet<_>>(),
                s.config.background_rules.suspend.iter().cloned().collect::<HashSet<_>>(),
                s.config.background_rules.whitelist.iter().cloned().collect::<HashSet<_>>(),
                s.config
                    .games
                    .iter()
                    .map(|g| (g.exe.to_lowercase(), g.clone()))
                    .collect::<HashMap<_, _>>(),
                s.suspended_pids.iter().copied().collect::<Vec<_>>(),
                s.eco_pids.iter().copied().collect::<Vec<_>>(),
                s.boosted_pids.iter().copied().collect::<Vec<_>>(),
                s.saved_priorities.clone(),
            )
        };

        let mut resumed_pids = Vec::new();
        let mut restored_eco_pids = Vec::new();
        let mut restored_game_pids = Vec::new();

        // 1. Размораживаем процессы, у которых снята «Пауза» или которые попали в белый список / игры
        for pid in cur_susp {
            let Some(name) = proc_names.get(&pid) else {
                resumed_pids.push(pid);
                continue;
            };
            let should_stay = susp_set.contains(name)
                && !wl_set.contains(name)
                && !games_map.contains_key(name);
            if !should_stay {
                if we::resume_process(pid) {
                    resumed_pids.push(pid);
                }
            }
        }

        // 2. Откатываем Eco у процессов, которые больше не в списке Eco (или переехали в whitelist / suspend / игры)
        for pid in cur_eco {
            let Some(name) = proc_names.get(&pid) else {
                restored_eco_pids.push(pid);
                continue;
            };
            let should_stay = eco_set.contains(name)
                && !susp_set.contains(name)
                && !wl_set.contains(name)
                && !games_map.contains_key(name);
            if !should_stay {
                let orig = saved_prio
                    .get(&pid)
                    .copied()
                    .unwrap_or(win_ffi::NORMAL_PRIORITY_CLASS);
                we::set_process_priority(pid, orig);
                we::set_eco_qos(pid, "default");
                restored_eco_pids.push(pid);
            }
        }

        // 3. Откатываем приоритет игр, если у игры поставили "none" или удалили её из списка
        for pid in cur_boost {
            let Some(name) = proc_names.get(&pid) else {
                restored_game_pids.push(pid);
                continue;
            };
            let target = games_map.get(name).and_then(Self::target_priority);
            match target {
                None => {
                    let orig = saved_prio
                        .get(&pid)
                        .copied()
                        .unwrap_or(win_ffi::NORMAL_PRIORITY_CLASS);
                    we::set_process_priority(pid, orig);
                    we::set_eco_qos(pid, "default");
                    restored_game_pids.push(pid);
                }
                Some(t) => {
                    we::set_process_priority(pid, t);
                    we::set_eco_qos(pid, "boost");
                }
            }
        }

        let live_resumed_cnt = resumed_pids.iter().filter(|p| proc_names.contains_key(p)).count();
        let live_restored_cnt = restored_eco_pids
            .iter()
            .chain(restored_game_pids.iter())
            .filter(|p| proc_names.contains_key(p))
            .count();

        {
            let mut s = self.inner.lock().unwrap();
            for pid in &resumed_pids {
                s.suspended_pids.remove(pid);
            }
            for pid in &restored_eco_pids {
                s.eco_pids.remove(pid);
                s.saved_priorities.remove(pid);
            }
            for pid in &restored_game_pids {
                s.boosted_pids.remove(pid);
                s.saved_priorities.remove(pid);
            }
        }

        // 4. Применяем новые/переключённые правила (включая newly-added Eco / Suspend / Boost)
        let (boosted, eco_c, susp_c, _) = self.apply_rules(false);

        if live_resumed_cnt > 0 || live_restored_cnt > 0 || boosted > 0 || eco_c > 0 || susp_c > 0 {
            self.inner.lock().unwrap().log(format!(
                "Правила обновлены на лету: разморожено={}, откачено={}, новых Eco={}, пауза={}, усилено={}",
                live_resumed_cnt, live_restored_cnt, eco_c, susp_c, boosted
            ));
        }

        let s = self.inner.lock().unwrap();
        let pids: Vec<u32> = s.suspended_pids.iter().copied().collect();
        let svcs: Vec<String> = s.stopped_services.iter().cloned().collect();
        let pg = s.prev_power_guid.clone();
        drop(s);
        if pids.is_empty() && svcs.is_empty() && pg.is_empty() {
            config::clear_recovery_state();
        } else {
            config::save_recovery_state(&pids, &pg, &svcs);
        }
    }

    pub fn log_message(&self, msg: impl Into<String>) {
        self.inner.lock().unwrap().log(msg);
        self.emit_change();
    }

    pub fn update_game_paths(&self, found: &HashMap<String, String>) {
        let mut changed = false;
        let mut s = self.inner.lock().unwrap();
        for g in &mut s.config.games {
            if let Some(p) = found.get(&g.exe) {
                if g.exe_path.as_deref() != Some(p.as_str()) {
                    g.exe_path = Some(p.clone());
                    changed = true;
                }
            }
        }
        if changed {
            let _ = config::save_config(&s.config);
        }
    }

    pub fn get_config(&self) -> AppConfig {
        self.inner.lock().unwrap().config.clone()
    }

    pub fn get_tray_status(&self) -> (we::RamStats, bool, String) {
        let s = self.inner.lock().unwrap();
        (we::get_ram_stats(), s.active, s.active_game_name.clone())
    }

    pub fn snapshot(&self) -> AppSnapshot {
        let running_games = self.get_running_games_status();
        let ram = we::get_ram_stats();
        let s = self.inner.lock().unwrap();
        AppSnapshot {
            active: s.active,
            manual_mode: s.manual_mode,
            active_game_name: s.active_game_name.clone(),
            active_game_exe: s.active_game_exe.clone(),
            last_freed_mb: s.last_freed_mb,
            last_temp_freed_mb: s.last_temp_freed_mb,
            autostart_enabled: we::is_autostart_enabled(),
            is_admin: we::is_elevated(),
            ram,
            running_games,
            config: s.config.clone(),
            logs: s.logs.iter().cloned().collect(),
        }
    }

    fn find_running_tracked_game(&self) -> Option<GameEntry> {
        let games: HashMap<String, GameEntry> = self
            .inner
            .lock()
            .unwrap()
            .config
            .games
            .iter()
            .map(|g| (g.exe.to_lowercase(), g.clone()))
            .collect();
        if games.is_empty() {
            return None;
        }
        for proc in we::list_processes() {
            if let Some(g) = games.get(&proc.name_lower) {
                return Some(g.clone());
            }
        }
        None
    }

    fn target_priority(game: &GameEntry) -> Option<u32> {
        match game.priority_mode.as_str() {
            "high" => Some(win_ffi::HIGH_PRIORITY_CLASS),
            "above_normal" => Some(win_ffi::ABOVE_NORMAL_PRIORITY_CLASS),
            _ => None,
        }
    }

    pub fn get_running_games_status(&self) -> HashMap<String, RunningGameStatus> {
        let exes: HashSet<String> = self
            .inner
            .lock()
            .unwrap()
            .config
            .games
            .iter()
            .map(|g| g.exe.to_lowercase())
            .collect();
        let mut status = HashMap::new();
        if exes.is_empty() {
            return status;
        }
        for proc in we::list_processes() {
            if exes.contains(&proc.name_lower) && !status.contains_key(&proc.name_lower) {
                let code = we::get_process_priority(proc.pid);
                let name = code
                    .map(|c| we::priority_name(c).to_string())
                    .unwrap_or_else(|| "Неизвестно".to_string());
                status.insert(
                    proc.name_lower,
                    RunningGameStatus {
                        pid: proc.pid,
                        priority_code: code,
                        priority_name: name,
                    },
                );
            }
        }
        status
    }

    fn apply_rules(&self, trim_ram: bool) -> (usize, usize, usize, f64) {
        let own = win_ffi::current_pid();
        let (eco_set, susp_set, wl_set, games_map) = {
            let s = self.inner.lock().unwrap();
            let eco: HashSet<String> = s.config.background_rules.eco.iter().cloned().collect();
            let susp: HashSet<String> = s.config.background_rules.suspend.iter().cloned().collect();
            let wl: HashSet<String> = s.config.background_rules.whitelist.iter().cloned().collect();
            let gm: HashMap<String, GameEntry> = s
                .config
                .games
                .iter()
                .map(|g| (g.exe.to_lowercase(), g.clone()))
                .collect();
            (eco, susp, wl, gm)
        };

        let mut boosted_cnt = 0usize;
        let mut eco_cnt = 0usize;
        let mut susp_cnt = 0usize;
        let mut freed_mb = 0.0_f64;

        for proc in we::list_processes() {
            if proc.pid == own || proc.pid <= 4 {
                continue;
            }
            if we::is_protected_system_proc(&proc.name_lower) || wl_set.contains(&proc.name_lower) {
                continue;
            }

            if let Some(game) = games_map.get(&proc.name_lower) {
                if let Some(target_prio) = Self::target_priority(game) {
                    let cur = we::get_process_priority(proc.pid);
                    let mut s = self.inner.lock().unwrap();
                    if !s.boosted_pids.contains(&proc.pid) {
                        if let Some(orig) = cur {
                            s.saved_priorities.entry(proc.pid).or_insert(orig);
                        }
                        if we::set_process_priority(proc.pid, target_prio) {
                            we::set_eco_qos(proc.pid, "boost");
                            s.boosted_pids.insert(proc.pid);
                            boosted_cnt += 1;
                        }
                    } else if cur != Some(target_prio) {
                        we::set_process_priority(proc.pid, target_prio);
                        we::set_eco_qos(proc.pid, "boost");
                    }
                }
                continue;
            }

            if susp_set.contains(&proc.name_lower) {
                let already = self.inner.lock().unwrap().suspended_pids.contains(&proc.pid);
                if !already {
                    if trim_ram {
                        freed_mb += we::trim_process_working_set(proc.pid);
                    }
                    if we::suspend_process(proc.pid) {
                        self.inner.lock().unwrap().suspended_pids.insert(proc.pid);
                        susp_cnt += 1;
                    }
                }
                continue;
            }

            if eco_set.contains(&proc.name_lower) {
                let already = self.inner.lock().unwrap().eco_pids.contains(&proc.pid);
                if !already {
                    if trim_ram {
                        freed_mb += we::trim_process_working_set(proc.pid);
                    }
                    let orig = we::get_process_priority(proc.pid);
                    we::set_process_priority(proc.pid, win_ffi::BELOW_NORMAL_PRIORITY_CLASS);
                    we::set_eco_qos(proc.pid, "eco");
                    let mut s = self.inner.lock().unwrap();
                    if let Some(o) = orig {
                        s.saved_priorities.entry(proc.pid).or_insert(o);
                    }
                    s.eco_pids.insert(proc.pid);
                    eco_cnt += 1;
                }
            }
        }

        {
            let s = self.inner.lock().unwrap();
            if !s.suspended_pids.is_empty() || !s.stopped_services.is_empty() || !s.prev_power_guid.is_empty() {
                let pids: Vec<u32> = s.suspended_pids.iter().copied().collect();
                let svcs: Vec<String> = s.stopped_services.iter().cloned().collect();
                config::save_recovery_state(&pids, &s.prev_power_guid, &svcs);
            }
        }

        let freed_round = (freed_mb * 10.0).round() / 10.0;
        (boosted_cnt, eco_cnt, susp_cnt, freed_round)
    }

    pub fn enable_game_mode(&self, manual: bool, game_name: &str, game_exe: &str) {
        let (
            target_plan,
            trim_ram,
            clean_temp,
            age_h,
            auto_hide,
            purge_standby,
            pause_wsearch,
            suspend_amd,
            suspend_search,
            suspend_store,
            pause_gaming_svcs,
            label,
        ) = {
            let mut s = self.inner.lock().unwrap();
            if s.active {
                return;
            }
            s.active = true;
            s.manual_mode = manual;
            let label = if !game_name.is_empty() {
                game_name.to_string()
            } else if manual {
                "Ручной режим".to_string()
            } else {
                game_exe.to_string()
            };
            s.active_game_name = label.clone();
            s.active_game_exe = game_exe.to_lowercase();
            (
                s.config.power_plan_on_game.clone(),
                s.config.trim_background_ram_on_enter,
                s.config.clean_temp_on_enter,
                s.config.temp_min_age_hours,
                s.config.auto_hide_on_game,
                s.config.purge_standby_on_game,
                s.config.pause_wsearch_on_game,
                s.config.suspend_amdrsserv_on_game,
                s.config.suspend_searchhost_on_game,
                s.config.suspend_winstore_on_game,
                s.config.pause_gamingservices_on_game,
                label,
            )
        };

        if !target_plan.is_empty() {
            let (_, cur_guid) = we::list_power_plans();
            if !cur_guid.is_empty() && cur_guid != target_plan && we::set_power_plan(&target_plan) {
                let mut s = self.inner.lock().unwrap();
                s.prev_power_guid = cur_guid;
                s.log("Схема питания переключена на игровой профиль");
            }
        }

        let (boosted, eco_c, susp_c, freed) = self.apply_rules(trim_ram);
        {
            let mut s = self.inner.lock().unwrap();
            s.last_freed_mb = freed;
        }

        // Опциональная заморозка системных/оверлейных процессов (с возвратом при выходе)
        let mut extra_targets: Vec<&str> = Vec::new();
        if suspend_amd {
            extra_targets.push("amdrsserv.exe");
        }
        if suspend_search {
            extra_targets.push("searchhost.exe");
        }
        if suspend_store {
            extra_targets.push("winstore.app.exe");
        }
        if !extra_targets.is_empty() {
            let procs = we::list_processes();
            let mut extra_pids = Vec::new();
            for p in procs {
                if extra_targets.contains(&p.name_lower.as_str()) {
                    let already = self.inner.lock().unwrap().suspended_pids.contains(&p.pid);
                    if !already {
                        if trim_ram {
                            we::trim_process_working_set(p.pid);
                        }
                        if we::suspend_process(p.pid) {
                            self.inner.lock().unwrap().suspended_pids.insert(p.pid);
                            extra_pids.push(p.name_lower);
                        }
                    }
                }
            }
            if !extra_pids.is_empty() {
                self.inner
                    .lock()
                    .unwrap()
                    .log(format!("Временно заморожено: {}", extra_pids.join(", ")));
            }
        }

        // Опциональная временная остановка служб Windows Search (WSearch) и Gaming Services
        let mut svc_targets: Vec<&str> = Vec::new();
        if pause_wsearch {
            svc_targets.push("WSearch");
        }
        if pause_gaming_svcs {
            svc_targets.push("GamingServices");
            svc_targets.push("GamingServicesNet");
        }
        for svc in svc_targets {
            if we::is_windows_service_running(svc) {
                match we::stop_windows_service(svc) {
                    Ok(()) => {
                        let mut s = self.inner.lock().unwrap();
                        s.stopped_services.insert(svc.to_string());
                        s.log(format!("Служба {} временно остановлена на время игры", svc));
                    }
                    Err(e) => {
                        self.inner.lock().unwrap().log(format!("{}: {}", svc, e));
                    }
                }
            }
        }

        // Сохраняем актуальное состояние аварийного восстановления
        {
            let s = self.inner.lock().unwrap();
            if !s.suspended_pids.is_empty() || !s.stopped_services.is_empty() || !s.prev_power_guid.is_empty() {
                let pids: Vec<u32> = s.suspended_pids.iter().copied().collect();
                let svcs: Vec<String> = s.stopped_services.iter().cloned().collect();
                config::save_recovery_state(&pids, &s.prev_power_guid, &svcs);
            }
        }

        // Опциональная очистка Standby List (кэша ОЗУ Windows)
        if purge_standby {
            match we::purge_standby_list() {
                Ok(mb) => {
                    self.inner
                        .lock()
                        .unwrap()
                        .log(format!("Очищен Standby List: ~{} МБ", mb));
                }
                Err(e) => {
                    self.inner
                        .lock()
                        .unwrap()
                        .log(format!("Standby List: {}", e));
                }
            }
        }

        if clean_temp {
            let (t_freed, t_files) = we::clean_temp_dir(age_h);
            let mut s = self.inner.lock().unwrap();
            s.last_temp_freed_mb = t_freed;
            if t_files > 0 {
                s.log(format!("Очищен %TEMP%: {} МБ ({} файлов)", t_freed, t_files));
            }
        }

        self.inner.lock().unwrap().log(format!(
            "Игровой режим ВКЛ ({}): игра={}, Eco={}, пауза={}, сжато ОЗУ={} МБ",
            label, boosted, eco_c, susp_c, freed
        ));
        self.notify(
            "Игровой режим активирован",
            &format!("{} • Освобождено {} МБ", label, freed),
        );
        self.emit_change();
        if !manual && auto_hide {
            self.hide_window();
        }
    }

    pub fn disable_game_mode(&self, manual_stop: bool, silent: bool) {
        let (susp, svcs, eco_boost, saved_prio, prev_guid, prev_label) = {
            let mut s = self.inner.lock().unwrap();
            if !s.active {
                return;
            }
            if manual_stop && !s.active_game_exe.is_empty() {
                let exe = s.active_game_exe.clone();
                s.suppressed_exes.insert(exe);
            }
            let susp: Vec<u32> = s.suspended_pids.drain().collect();
            let svcs: Vec<String> = s.stopped_services.drain().collect();
            let mut eb: HashSet<u32> = s.eco_pids.drain().collect();
            eb.extend(s.boosted_pids.drain());
            let sp = std::mem::take(&mut s.saved_priorities);
            let pg = std::mem::take(&mut s.prev_power_guid);
            let label = std::mem::take(&mut s.active_game_name);
            s.active = false;
            s.manual_mode = false;
            s.active_game_exe.clear();
            (susp, svcs, eb, sp, pg, label)
        };

        let mut resumed = 0usize;
        for pid in susp {
            if we::pid_exists(pid) && we::resume_process(pid) {
                resumed += 1;
            }
        }
        let mut restarted_svcs = 0usize;
        for svc in svcs {
            match we::start_windows_service(&svc) {
                Ok(()) => restarted_svcs += 1,
                Err(e) => self
                    .inner
                    .lock()
                    .unwrap()
                    .log(format!("Не удалось вернуть службу {}: {}", svc, e)),
            }
        }
        let mut restored = 0usize;
        for pid in eco_boost {
            if we::pid_exists(pid) {
                let orig = saved_prio
                    .get(&pid)
                    .copied()
                    .unwrap_or(win_ffi::NORMAL_PRIORITY_CLASS);
                we::set_process_priority(pid, orig);
                we::set_eco_qos(pid, "default");
                restored += 1;
            }
        }
        if !prev_guid.is_empty() {
            we::set_power_plan(&prev_guid);
        }
        config::clear_recovery_state();

        self.inner.lock().unwrap().log(format!(
            "Игровой режим ВЫКЛ ({}): восстановлено={}, разморожено={}, служб={}",
            prev_label, restored, resumed, restarted_svcs
        ));
        if !silent {
            self.notify(
                "Игровой режим выключен",
                &format!("Восстановлено процессов: {}", restored + resumed),
            );
        }
        self.emit_change();
    }

    pub fn toggle_game_mode(&self) {
        let is_active = self.inner.lock().unwrap().active;
        if is_active {
            self.disable_game_mode(true, false);
        } else if let Some(game) = self.find_running_tracked_game() {
            self.enable_game_mode(true, &game.name, &game.exe);
        } else {
            self.enable_game_mode(true, "Ручной режим", "");
        }
    }

    pub fn manual_trim_background_ram(&self) -> (f64, usize) {
        let (targets, whitelist, games) = {
            let s = self.inner.lock().unwrap();
            let mut t: HashSet<String> = s.config.background_rules.eco.iter().cloned().collect();
            t.extend(s.config.background_rules.suspend.iter().cloned());
            let wl: HashSet<String> = s.config.background_rules.whitelist.iter().cloned().collect();
            let gm: HashSet<String> = s.config.games.iter().map(|g| g.exe.to_lowercase()).collect();
            (t, wl, gm)
        };

        let mut freed = 0.0_f64;
        let mut touched = 0usize;
        for proc in we::list_processes() {
            if targets.contains(&proc.name_lower)
                && !whitelist.contains(&proc.name_lower)
                && !games.contains(&proc.name_lower)
                && !we::is_protected_system_proc(&proc.name_lower)
            {
                freed += we::trim_process_working_set(proc.pid);
                touched += 1;
            }
        }
        let freed = (freed * 10.0).round() / 10.0;
        {
            let mut s = self.inner.lock().unwrap();
            s.last_freed_mb = freed;
            s.log(format!(
                "Разовая очистка фоновой ОЗУ: {} МБ (процессов: {})",
                freed, touched
            ));
        }
        self.notify(
            "Фоновая память очищена",
            &format!("Освобождено {} МБ (процессов: {})", freed, touched),
        );
        self.emit_change();
        (freed, touched)
    }

    pub fn manual_clean_temp(&self) -> (f64, usize) {
        let (freed, files) = we::clean_temp_dir(0.0);
        {
            let mut s = self.inner.lock().unwrap();
            s.last_temp_freed_mb = freed;
            s.log(format!(
                "Очистка %TEMP%: освобождено {} МБ ({} файлов)",
                freed, files
            ));
        }
        self.notify(
            "Очистка %TEMP% завершена",
            &format!("Удалено файлов: {} • {} МБ", files, freed),
        );
        self.emit_change();
        (freed, files)
    }

    pub fn manual_clean_caches(&self, keys: &[String]) -> (f64, usize) {
        let (freed, items) = we::clean_selected_caches(keys);
        {
            let mut s = self.inner.lock().unwrap();
            s.last_temp_freed_mb = freed;
            s.log(format!(
                "Умная очистка кэшей ({}): {} МБ ({} объектов)",
                keys.join(", "),
                freed,
                items
            ));
        }
        self.notify("Очистка кэшей завершена", &format!("Освобождено {} МБ", freed));
        self.emit_change();
        (freed, items)
    }

    pub fn manual_purge_standby(&self) -> Result<f64, String> {
        match we::purge_standby_list() {
            Ok(freed_mb) => {
                self.inner
                    .lock()
                    .unwrap()
                    .log(format!("Очистка Standby List: освобождено ~{} МБ", freed_mb));
                self.notify(
                    "Standby List очищен",
                    &format!("Освобождено ~{} МБ кэша ОЗУ", freed_mb),
                );
                self.emit_change();
                Ok(freed_mb)
            }
            Err(err) => {
                self.inner
                    .lock()
                    .unwrap()
                    .log(format!("Ошибка очистки Standby List: {}", err));
                self.emit_change();
                Err(err)
            }
        }
    }
}
