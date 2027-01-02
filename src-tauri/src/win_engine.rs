//! Системный движок Windows на прямых Win32 API:
//! - Приоритеты процессов и EcoQoS (Efficiency Mode)
//! - Безопасная заморозка/разморозка (NtSuspendProcess / NtResumeProcess)
//! - Сжатие Working Set фоновых процессов (EmptyWorkingSet)
//! - Управление схемами питания (powercfg)
//! - Телеметрия: RAM, SMBIOS частота ОЗУ, CPU, GPU 3D (PDH), TCP пинг, Atlas пинг
//! - Умная очистка кэшей (%TEMP%, Steam htmlcache, AMD shader, D3DSCache, Корзина)
//! - Поиск .exe игр (запущенные, Epic manifests, Steam libraries)
//! - Извлечение иконок из .exe в PNG data URL
//! - Динамическая генерация иконки для системного трея
//! - Автозапуск (HKCU Run) и глобальные горячие клавиши (RegisterHotKey)

use crate::win_ffi::{
    self, BITMAPINFO, BITMAPINFOHEADER, FILETIME, HBITMAP, HDC, HICON, HKEY,
    MEMORYSTATUSEX, MIB_TCPROW_OWNER_PID, MSG, PDH_FMT_COUNTERVALUE, PDH_HCOUNTER, PDH_HQUERY,
    PROCESSENTRY32W, PROCESS_MEMORY_COUNTERS, PROCESS_POWER_THROTTLING_STATE, RECT,
    SHQUERYRBINFO,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::fs;
use std::mem::{size_of, zeroed};
use std::net::{TcpStream, ToSocketAddrs};
use std::os::windows::fs::MetadataExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub const PROTECTED_SYSTEM_PROCS: &[&str] = &[
    "system",
    "system idle process",
    "idle",
    "registry",
    "smss.exe",
    "csrss.exe",
    "wininit.exe",
    "services.exe",
    "lsass.exe",
    "winlogon.exe",
    "svchost.exe",
    "dwm.exe",
    "fontdrvhost.exe",
    "sihost.exe",
    "taskhostw.exe",
    "explorer.exe",
    "audiodg.exe",
    "msmpeng.exe",
    "nissrv.exe",
    "securityhealthservice.exe",
    "spoolsv.exe",
    "ctfmon.exe",
    "conhost.exe",
    "runtimebroker.exe",
    "startmenuexperiencehost.exe",
    "shellexperiencehost.exe",
    "searchhost.exe",
    "textinputhost.exe",
    "vgc.exe",
    "vgtray.exe",
    "faceitservice.exe",
    "easyanticheat.exe",
    "easyanticheat_eos.exe",
    "beservice.exe",
];

pub fn is_protected_system_proc(name_lower: &str) -> bool {
    PROTECTED_SYSTEM_PROCS.contains(&name_lower)
}

pub fn priority_name(code: u32) -> &'static str {
    match code {
        win_ffi::IDLE_PRIORITY_CLASS => "Idle",
        win_ffi::BELOW_NORMAL_PRIORITY_CLASS => "Ниже среднего",
        win_ffi::NORMAL_PRIORITY_CLASS => "Обычный",
        win_ffi::ABOVE_NORMAL_PRIORITY_CLASS => "Выше среднего",
        win_ffi::HIGH_PRIORITY_CLASS => "Высокий",
        _ => "Неизвестно",
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RamStats {
    pub total_gb: f64,
    pub available_gb: f64,
    pub used_gb: f64,
    pub percent: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RamHardwareInfo {
    pub speed_mhz: u32,
    pub ddr_type: String,
    pub modules: usize,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PowerPlan {
    pub guid: String,
    pub name: String,
    pub active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupedProcess {
    pub exe: String,
    pub display_name: String,
    pub pids: Vec<u32>,
    pub ram_mb: f64,
    #[serde(default)]
    pub exe_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AtlasPingInfo {
    pub running: bool,
    pub connected: bool,
    pub host: String,
    pub ping_ms: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheTarget {
    pub key: String,
    pub title: String,
    pub desc: String,
    pub size_mb: f64,
    pub paths: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct RawProcessInfo {
    pub pid: u32,
    pub name: String,
    pub name_lower: String,
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

pub fn get_ram_stats() -> RamStats {
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        dwMemoryLoad: 0,
        ullTotalPhys: 0,
        ullAvailPhys: 0,
        ullTotalPageFile: 0,
        ullAvailPageFile: 0,
        ullTotalVirtual: 0,
        ullAvailVirtual: 0,
        ullAvailExtendedVirtual: 0,
    };
    unsafe {
        win_ffi::GlobalMemoryStatusEx(&mut status);
    }
    let gb = (1024.0_f64).powi(3);
    let total = status.ullTotalPhys as f64 / gb;
    let avail = status.ullAvailPhys as f64 / gb;
    let used = (total - avail).max(0.0);
    let pct = if total > 0.0 {
        ((used / total) * 100.0).round().clamp(0.0, 100.0) as u32
    } else {
        status.dwMemoryLoad
    };
    RamStats {
        total_gb: round1(total),
        available_gb: round1(avail),
        used_gb: round1(used),
        percent: pct,
    }
}

/// Читает частоту и тип модулей ОЗУ напрямую из SMBIOS Type 17 (без COM/WMI).
pub fn get_ram_hardware_info() -> RamHardwareInfo {
    static CACHE: OnceLock<RamHardwareInfo> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let mut info = read_smbios_ram_info();
            if info.speed_mhz == 0 {
                info.label = "—".to_string();
            }
            info
        })
        .clone()
}

fn read_smbios_ram_info() -> RamHardwareInfo {
    let empty = RamHardwareInfo {
        speed_mhz: 0,
        ddr_type: String::new(),
        modules: 0,
        label: "—".to_string(),
    };
    let size = unsafe {
        win_ffi::GetSystemFirmwareTable(win_ffi::RSMB_PROVIDER, 0, ptr::null_mut(), 0)
    };
    if size < 8 {
        return empty;
    }
    let mut buf = vec![0u8; size as usize];
    let written = unsafe {
        win_ffi::GetSystemFirmwareTable(
            win_ffi::RSMB_PROVIDER,
            0,
            buf.as_mut_ptr() as *mut c_void,
            size,
        )
    };
    if written < 8 {
        return empty;
    }
    let table_len = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]) as usize;
    let data = &buf[8..buf.len().min(8 + table_len)];

    let mut pos = 0usize;
    let mut speeds: Vec<u32> = Vec::new();
    let mut ddr_type = String::new();

    while pos + 4 <= data.len() {
        let stype = data[pos];
        let slen = data[pos + 1] as usize;
        if slen < 4 || pos + slen > data.len() {
            break;
        }
        if stype == 127 {
            break;
        }
        if stype == 17 && slen >= 0x17 {
            let dev_size = u16::from_le_bytes([data[pos + 0x0C], data[pos + 0x0D]]);
            if dev_size != 0 && dev_size != 0xFFFF {
                let speed = u16::from_le_bytes([data[pos + 0x15], data[pos + 0x16]]) as u32;
                let cfg_speed = if slen >= 0x22 {
                    u16::from_le_bytes([data[pos + 0x20], data[pos + 0x21]]) as u32
                } else {
                    0
                };
                let eff = if cfg_speed > 0 && cfg_speed < 20000 {
                    cfg_speed
                } else if speed > 0 && speed < 20000 {
                    speed
                } else {
                    0
                };
                if eff > 0 {
                    speeds.push(eff);
                }
                if ddr_type.is_empty() {
                    ddr_type = match data[pos + 0x12] {
                        20 => "DDR",
                        21 => "DDR2",
                        24 => "DDR3",
                        26 => "DDR4",
                        34 => "DDR5",
                        _ => "",
                    }
                    .to_string();
                }
            }
        }
        // Skip string section (double NUL)
        let mut next = pos + slen;
        while next + 1 < data.len() {
            if data[next] == 0 && data[next + 1] == 0 {
                next += 2;
                break;
            }
            next += 1;
        }
        pos = next;
    }

    let speed_mhz = speeds.iter().copied().max().unwrap_or(0);
    let label = if speed_mhz > 0 && !ddr_type.is_empty() {
        format!("{} {} МГц", ddr_type, speed_mhz)
    } else if speed_mhz > 0 {
        format!("{} МГц", speed_mhz)
    } else {
        "—".to_string()
    };

    RamHardwareInfo {
        speed_mhz,
        ddr_type,
        modules: speeds.len(),
        label,
    }
}

pub fn get_cpu_percent() -> u32 {
    static PREV: Mutex<Option<(u64, u64, u64)>> = Mutex::new(None);
    let read = || -> (u64, u64, u64) {
        let mut idle = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        unsafe { win_ffi::GetSystemTimes(&mut idle, &mut kernel, &mut user) };
        (idle.to_u64(), kernel.to_u64(), user.to_u64())
    };

    let mut guard = PREV.lock().unwrap();
    let prev = match *guard {
        Some(p) => p,
        None => {
            let p = read();
            thread::sleep(Duration::from_millis(180));
            p
        }
    };
    let cur = read();
    *guard = Some(cur);

    let d_idle = cur.0.saturating_sub(prev.0);
    let d_kernel = cur.1.saturating_sub(prev.1);
    let d_user = cur.2.saturating_sub(prev.2);
    let total = d_kernel.saturating_add(d_user);
    if total == 0 {
        return 0;
    }
    let busy = total.saturating_sub(d_idle);
    ((busy as f64 / total as f64) * 100.0).round().clamp(0.0, 100.0) as u32
}

struct GpuPdhState {
    query: PDH_HQUERY,
    counters: Vec<PDH_HCOUNTER>,
    built_at: Instant,
    primed: bool,
}

unsafe impl Send for GpuPdhState {}

impl Drop for GpuPdhState {
    fn drop(&mut self) {
        if !self.query.is_null() {
            unsafe {
                win_ffi::PdhCloseQuery(self.query);
            }
        }
    }
}

unsafe fn build_gpu_pdh_state() -> Option<GpuPdhState> {
    let wildcard = win_ffi::to_wide(r"\GPU Engine(*engtype_3D)\Utilization Percentage");
    let mut needed: u32 = 0;
    win_ffi::PdhExpandWildCardPathW(ptr::null(), wildcard.as_ptr(), ptr::null_mut(), &mut needed, 0);
    if needed < 2 {
        return None;
    }
    let mut buf = vec![0u16; needed as usize];
    let st = win_ffi::PdhExpandWildCardPathW(
        ptr::null(),
        wildcard.as_ptr(),
        buf.as_mut_ptr(),
        &mut needed,
        0,
    );
    if st != 0 {
        return None;
    }

    let mut query: PDH_HQUERY = ptr::null_mut();
    if win_ffi::PdhOpenQueryW(ptr::null(), 0, &mut query) != 0 || query.is_null() {
        return None;
    }

    let mut counters: Vec<PDH_HCOUNTER> = Vec::new();
    let mut start = 0usize;
    while start < buf.len() && buf[start] != 0 {
        let end = buf[start..]
            .iter()
            .position(|&c| c == 0)
            .map(|p| start + p)
            .unwrap_or(buf.len());
        if end > start {
            let mut path = buf[start..end].to_vec();
            path.push(0);
            let mut counter: PDH_HCOUNTER = ptr::null_mut();
            if win_ffi::PdhAddEnglishCounterW(query, path.as_ptr(), 0, &mut counter) == 0
                && !counter.is_null()
            {
                counters.push(counter);
            }
        }
        start = end + 1;
    }

    if counters.is_empty() {
        win_ffi::PdhCloseQuery(query);
        return None;
    }

    win_ffi::PdhCollectQueryData(query);
    Some(GpuPdhState {
        query,
        counters,
        built_at: Instant::now(),
        primed: false,
    })
}

pub fn get_gpu_3d_percent() -> Option<u32> {
    static STATE: Mutex<Option<GpuPdhState>> = Mutex::new(None);
    let mut guard = STATE.lock().unwrap();

    unsafe {
        let needs_rebuild = match guard.as_ref() {
            None => true,
            Some(s) => s.built_at.elapsed() >= Duration::from_secs(30),
        };
        if needs_rebuild {
            *guard = build_gpu_pdh_state();
        }
        let st = guard.as_mut()?;

        if !st.primed {
            thread::sleep(Duration::from_millis(120));
            st.primed = true;
        }

        if win_ffi::PdhCollectQueryData(st.query) != 0 {
            *guard = None;
            return None;
        }

        let mut total = 0.0_f64;
        let mut valid = 0usize;
        for &c in &st.counters {
            let mut ctype: u32 = 0;
            let mut val: PDH_FMT_COUNTERVALUE = zeroed();
            if win_ffi::PdhGetFormattedCounterValue(c, win_ffi::PDH_FMT_DOUBLE, &mut ctype, &mut val) == 0 {
                let d = val.value.doubleValue;
                if d.is_finite() && d >= 0.0 {
                    total += d;
                    valid += 1;
                }
            }
        }
        if valid == 0 {
            *guard = None;
            return None;
        }
        Some(total.round().clamp(0.0, 100.0) as u32)
    }
}

pub fn list_processes() -> Vec<RawProcessInfo> {
    let mut out = Vec::new();
    unsafe {
        let snap = win_ffi::CreateToolhelp32Snapshot(win_ffi::TH32CS_SNAPPROCESS, 0);
        if snap == win_ffi::INVALID_HANDLE_VALUE || snap.is_null() {
            return out;
        }
        let mut pe: PROCESSENTRY32W = zeroed();
        pe.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        if win_ffi::Process32FirstW(snap, &mut pe) != 0 {
            loop {
                let name = win_ffi::from_wide_nul(&pe.szExeFile);
                let name_lower = name.to_lowercase();
                if !name.is_empty() {
                    out.push(RawProcessInfo {
                        pid: pe.th32ProcessID,
                        name,
                        name_lower,
                    });
                }
                if win_ffi::Process32NextW(snap, &mut pe) == 0 {
                    break;
                }
            }
        }
        win_ffi::CloseHandle(snap);
    }
    out
}

pub fn pid_exists(pid: u32) -> bool {
    if pid <= 4 {
        return false;
    }
    unsafe {
        let h = win_ffi::OpenProcess(win_ffi::PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return false;
        }
        let mut exit_code: u32 = 0;
        let ok = win_ffi::GetExitCodeProcess(h, &mut exit_code);
        win_ffi::CloseHandle(h);
        ok != 0 && exit_code == 259 // STILL_ACTIVE
    }
}

pub fn get_process_creation_time(pid: u32) -> Option<u64> {
    if pid <= 4 {
        return None;
    }
    unsafe {
        let h = win_ffi::OpenProcess(win_ffi::PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut create = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        let ok = win_ffi::GetProcessTimes(h, &mut create, &mut exit, &mut kernel, &mut user);
        win_ffi::CloseHandle(h);
        if ok != 0 {
            Some(create.to_u64())
        } else {
            None
        }
    }
}

pub fn approx_boot_epoch_sec() -> u64 {
    let now_sec = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let uptime_sec = unsafe { win_ffi::GetTickCount64() } / 1000;
    now_sec.saturating_sub(uptime_sec)
}

fn get_process_rss_mb(pid: u32) -> f64 {
    unsafe {
        let h = win_ffi::OpenProcess(
            win_ffi::PROCESS_QUERY_LIMITED_INFORMATION | win_ffi::PROCESS_QUERY_INFORMATION,
            0,
            pid,
        );
        let h = if h.is_null() {
            win_ffi::OpenProcess(win_ffi::PROCESS_QUERY_LIMITED_INFORMATION, 0, pid)
        } else {
            h
        };
        if h.is_null() {
            return 0.0;
        }
        let mut pmc = PROCESS_MEMORY_COUNTERS {
            cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            ..Default::default()
        };
        let ok = win_ffi::GetProcessMemoryInfo(h, &mut pmc, pmc.cb);
        win_ffi::CloseHandle(h);
        if ok != 0 {
            pmc.WorkingSetSize as f64 / (1024.0 * 1024.0)
        } else {
            0.0
        }
    }
}

fn get_process_exe_path(pid: u32) -> Option<String> {
    unsafe {
        let h = win_ffi::OpenProcess(win_ffi::PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut buf = vec![0u16; 1024];
        let mut size = buf.len() as u32;
        let ok = win_ffi::QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut size);
        win_ffi::CloseHandle(h);
        if ok != 0 && size > 0 {
            let s = String::from_utf16_lossy(&buf[..size as usize]);
            if Path::new(&s).exists() {
                return Some(s);
            }
        }
        None
    }
}

pub fn get_grouped_processes() -> Vec<GroupedProcess> {
    let own = win_ffi::current_pid();
    let mut map: HashMap<String, GroupedProcess> = HashMap::new();
    for p in list_processes() {
        if p.pid == own || p.pid <= 4 || is_protected_system_proc(&p.name_lower) {
            continue;
        }
        let mb = get_process_rss_mb(p.pid);
        let entry = map.entry(p.name_lower.clone()).or_insert_with(|| GroupedProcess {
            exe: p.name_lower,
            display_name: p.name,
            pids: Vec::new(),
            ram_mb: 0.0,
            exe_path: get_process_exe_path(p.pid).unwrap_or_default(),
        });
        entry.pids.push(p.pid);
        entry.ram_mb += mb;
    }
    let mut out: Vec<GroupedProcess> = map
        .into_values()
        .map(|mut g| {
            g.ram_mb = round1(g.ram_mb);
            g
        })
        .collect();
    out.sort_by(|a, b| b.ram_mb.partial_cmp(&a.ram_mb).unwrap_or(std::cmp::Ordering::Equal));
    out
}

pub fn get_process_priority(pid: u32) -> Option<u32> {
    unsafe {
        let h = win_ffi::OpenProcess(win_ffi::PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let prio = win_ffi::GetPriorityClass(h);
        win_ffi::CloseHandle(h);
        if prio == 0 { None } else { Some(prio) }
    }
}

pub fn set_process_priority(pid: u32, priority_class: u32) -> bool {
    unsafe {
        let h = win_ffi::OpenProcess(win_ffi::PROCESS_SET_INFORMATION, 0, pid);
        if h.is_null() {
            return false;
        }
        let ok = win_ffi::SetPriorityClass(h, priority_class) != 0;
        win_ffi::CloseHandle(h);
        ok
    }
}

pub fn set_eco_qos(pid: u32, mode: &str) -> bool {
    unsafe {
        let h = win_ffi::OpenProcess(win_ffi::PROCESS_SET_INFORMATION, 0, pid);
        if h.is_null() {
            return false;
        }
        let (ctrl, state) = match mode {
            "eco" => (
                win_ffi::PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
                win_ffi::PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            ),
            "boost" => (win_ffi::PROCESS_POWER_THROTTLING_EXECUTION_SPEED, 0),
            _ => (0, 0),
        };
        let info = PROCESS_POWER_THROTTLING_STATE {
            Version: win_ffi::PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: ctrl,
            StateMask: state,
        };
        let ok = win_ffi::SetProcessInformation(
            h,
            win_ffi::PROCESS_POWER_THROTTLING_INFORMATION_CLASS,
            &info as *const _ as *const c_void,
            size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        ) != 0;
        win_ffi::CloseHandle(h);
        ok
    }
}

pub fn suspend_process(pid: u32) -> bool {
    if pid == win_ffi::current_pid() || pid <= 4 {
        return false;
    }
    unsafe {
        let h = win_ffi::OpenProcess(win_ffi::PROCESS_SUSPEND_RESUME, 0, pid);
        if h.is_null() {
            return false;
        }
        let st = win_ffi::NtSuspendProcess(h);
        win_ffi::CloseHandle(h);
        st == 0
    }
}

pub fn resume_process(pid: u32) -> bool {
    if pid == win_ffi::current_pid() || pid <= 4 {
        return false;
    }
    unsafe {
        let h = win_ffi::OpenProcess(win_ffi::PROCESS_SUSPEND_RESUME, 0, pid);
        if h.is_null() {
            return false;
        }
        let st = win_ffi::NtResumeProcess(h);
        win_ffi::CloseHandle(h);
        st == 0
    }
}

pub fn trim_process_working_set(pid: u32) -> f64 {
    if pid == win_ffi::current_pid() || pid <= 4 {
        return 0.0;
    }
    let before = get_process_rss_mb(pid);
    if before <= 0.0 {
        return 0.0;
    }
    let ok = unsafe {
        let h = win_ffi::OpenProcess(
            win_ffi::PROCESS_SET_QUOTA | win_ffi::PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            pid,
        );
        if h.is_null() {
            return 0.0;
        }
        let res = win_ffi::EmptyWorkingSet(h) != 0;
        win_ffi::CloseHandle(h);
        res
    };
    if !ok {
        return 0.0;
    }
    let after = get_process_rss_mb(pid);
    (before - after).max(0.0)
}

pub fn list_power_plans() -> (Vec<PowerPlan>, String) {
    let mut plans = Vec::new();
    let mut active_guid = String::new();
    let output = Command::new("powercfg")
        .arg("/list")
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    let Ok(out) = output else {
        return (plans, active_guid);
    };
    let text = win_ffi::oem_bytes_to_string(&out.stdout);
    for line in text.lines() {
        if let Some(plan) = parse_power_plan_line(line) {
            if plan.active {
                active_guid = plan.guid.clone();
            }
            plans.push(plan);
        }
    }
    (plans, active_guid)
}

fn parse_power_plan_line(line: &str) -> Option<PowerPlan> {
    // Format: ... xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx  (Plan Name) *
    let mut guid_start = None;
    let bytes = line.as_bytes();
    for i in 0..bytes.len().saturating_sub(35) {
        let s = &bytes[i..i + 36];
        if s[8] == b'-'
            && s[13] == b'-'
            && s[18] == b'-'
            && s[23] == b'-'
            && s.iter().enumerate().all(|(idx, &b)| {
                matches!(idx, 8 | 13 | 18 | 23) || b.is_ascii_hexdigit()
            })
        {
            guid_start = Some(i);
            break;
        }
    }
    let gs = guid_start?;
    let guid = line[gs..gs + 36].to_lowercase();
    let rest = &line[gs + 36..];
    let lp = rest.find('(')?;
    let rp = rest.rfind(')')?;
    if rp <= lp {
        return None;
    }
    let name = rest[lp + 1..rp].trim().to_string();
    let active = rest[rp + 1..].contains('*');
    Some(PowerPlan { guid, name, active })
}

pub fn set_power_plan(guid: &str) -> bool {
    if guid.trim().is_empty() {
        return false;
    }
    Command::new("powercfg")
        .args(["/setactive", guid.trim()])
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn is_reparse_or_symlink(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return true;
    };
    if meta.file_type().is_symlink() {
        return true;
    }
    (meta.file_attributes() & win_ffi::FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

pub fn dir_size_bytes(path: &Path) -> u64 {
    if !path.exists() || is_reparse_or_symlink(path) {
        return 0;
    }
    let mut total = 0u64;
    let Ok(rd) = fs::read_dir(path) else {
        return 0;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        if let Ok(meta) = fs::symlink_metadata(&p) {
            if (meta.file_attributes() & win_ffi::FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
                continue;
            }
            if ft.is_file() {
                total += meta.len();
            } else if ft.is_dir() {
                total += dir_size_bytes(&p);
            }
        }
    }
    total
}

fn clean_directory(path: &Path, min_age_hours: f64) -> (u64, usize) {
    if !path.exists() || is_reparse_or_symlink(path) {
        return (0, 0);
    }
    let cutoff = if min_age_hours > 0.0 {
        SystemTime::now().checked_sub(Duration::from_secs_f64(min_age_hours * 3600.0))
    } else {
        None
    };

    let mut freed = 0u64;
    let mut count = 0usize;
    let Ok(rd) = fs::read_dir(path) else {
        return (0, 0);
    };
    for entry in rd.flatten() {
        let p = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&p) else {
            continue;
        };
        if (meta.file_attributes() & win_ffi::FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            continue;
        }
        if ft.is_file() {
            if let Some(cut) = cutoff {
                if let Ok(modified) = meta.modified() {
                    if modified > cut {
                        continue;
                    }
                }
            }
            let sz = meta.len();
            if fs::remove_file(&p).is_ok() {
                freed += sz;
                count += 1;
            }
        } else if ft.is_dir() {
            let (f, c) = clean_directory(&p, min_age_hours);
            freed += f;
            count += c;
            let _ = fs::remove_dir(&p);
        }
    }
    (freed, count)
}

#[allow(dead_code)]
pub fn get_temp_size_mb() -> f64 {
    let dir = std::env::temp_dir();
    round1(dir_size_bytes(&dir) as f64 / (1024.0 * 1024.0))
}

pub fn flush_dns_cache() -> Result<String, String> {
    let out = Command::new("ipconfig")
        .arg("/flushdns")
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Не удалось запустить ipconfig: {}", e))?;
    let text = win_ffi::oem_bytes_to_string(&out.stdout).trim().to_string();
    if out.status.success() {
        Ok(if text.is_empty() {
            "Кэш сопоставителя DNS успешно очищен.".to_string()
        } else {
            text
        })
    } else {
        let err = win_ffi::oem_bytes_to_string(&out.stderr).trim().to_string();
        Err(if !err.is_empty() { err } else { text })
    }
}

pub fn clean_temp_dir(min_age_hours: f64) -> (f64, usize) {
    let dir = std::env::temp_dir();
    let (bytes, files) = clean_directory(&dir, min_age_hours);
    (round1(bytes as f64 / (1024.0 * 1024.0)), files)
}

fn query_recycle_bin() -> (f64, i64) {
    let mut info = SHQUERYRBINFO {
        cbSize: size_of::<SHQUERYRBINFO>() as u32,
        i64Size: 0,
        i64NumItems: 0,
    };
    let hr = unsafe { win_ffi::SHQueryRecycleBinW(ptr::null(), &mut info) };
    if hr == 0 {
        let mb = round1(info.i64Size.max(0) as f64 / (1024.0 * 1024.0));
        (mb, info.i64NumItems.max(0))
    } else {
        (0.0, 0)
    }
}

pub fn get_cache_targets() -> Vec<CacheTarget> {
    let local_app = std::env::var("LOCALAPPDATA").unwrap_or_default();
    let local = PathBuf::from(&local_app);
    let temp = std::env::temp_dir();
    let steam_html = local.join("Steam").join("htmlcache");
    let amd_dx = local.join("AMD").join("DxCache");
    let amd_dxc = local.join("AMD").join("DxcCache");
    let dx_cache = local.join("D3DSCache");

    let (rb_mb, rb_items) = query_recycle_bin();
    let to_mb = |b: u64| round1(b as f64 / (1024.0 * 1024.0));

    vec![
        CacheTarget {
            key: "temp".into(),
            title: "Временные файлы (%TEMP%)".into(),
            desc: "Системный и программный временный мусор".into(),
            size_mb: to_mb(dir_size_bytes(&temp)),
            paths: vec![temp.to_string_lossy().to_string()],
        },
        CacheTarget {
            key: "steam_html".into(),
            title: "Кэш браузера Steam (htmlcache)".into(),
            desc: "Кэш картинок, магазина и оверлея Steam".into(),
            size_mb: to_mb(dir_size_bytes(&steam_html)),
            paths: vec![steam_html.to_string_lossy().to_string()],
        },
        CacheTarget {
            key: "amd_shader".into(),
            title: "Кэш шейдеров AMD (DxCache / DxcCache)".into(),
            desc: "Старые скомпилированные шейдеры (пересоздаются в играх)".into(),
            size_mb: to_mb(dir_size_bytes(&amd_dx) + dir_size_bytes(&amd_dxc)),
            paths: vec![
                amd_dx.to_string_lossy().to_string(),
                amd_dxc.to_string_lossy().to_string(),
            ],
        },
        CacheTarget {
            key: "dx_shader".into(),
            title: "Кэш DirectX (D3DSCache)".into(),
            desc: "Временный кэш шейдеров Direct3D".into(),
            size_mb: to_mb(dir_size_bytes(&dx_cache)),
            paths: vec![dx_cache.to_string_lossy().to_string()],
        },
        CacheTarget {
            key: "recycle_bin".into(),
            title: "Корзина Windows".into(),
            desc: format!("Удалённые файлы в корзине ({} шт.)", rb_items),
            size_mb: rb_mb,
            paths: Vec::new(),
        },
    ]
}

pub fn clean_selected_caches(keys: &[String]) -> (f64, usize) {
    let local_app = std::env::var("LOCALAPPDATA").unwrap_or_default();
    let local = PathBuf::from(&local_app);
    let temp = std::env::temp_dir();

    let mut total_mb = 0.0_f64;
    let mut total_items = 0usize;

    for k in keys {
        match k.as_str() {
            "recycle_bin" => {
                let (before, _) = query_recycle_bin();
                let hr = unsafe {
                    win_ffi::SHEmptyRecycleBinW(
                        ptr::null_mut(),
                        ptr::null(),
                        win_ffi::SHERB_NOCONFIRMATION
                            | win_ffi::SHERB_NOPROGRESSUI
                            | win_ffi::SHERB_NOSOUND,
                    )
                };
                if hr == 0 && before > 0.0 {
                    total_mb += before;
                    total_items += 1;
                }
            }
            "temp" => {
                let (bytes, cnt) = clean_directory(&temp, 0.0);
                total_mb += bytes as f64 / (1024.0 * 1024.0);
                total_items += cnt;
            }
            "steam_html" => {
                let p = local.join("Steam").join("htmlcache");
                let (bytes, cnt) = clean_directory(&p, 0.0);
                total_mb += bytes as f64 / (1024.0 * 1024.0);
                total_items += cnt;
            }
            "amd_shader" => {
                for sub in ["DxCache", "DxcCache"] {
                    let p = local.join("AMD").join(sub);
                    let (bytes, cnt) = clean_directory(&p, 0.0);
                    total_mb += bytes as f64 / (1024.0 * 1024.0);
                    total_items += cnt;
                }
            }
            "dx_shader" => {
                let p = local.join("D3DSCache");
                let (bytes, cnt) = clean_directory(&p, 0.0);
                total_mb += bytes as f64 / (1024.0 * 1024.0);
                total_items += cnt;
            }
            _ => {}
        }
    }
    (round1(total_mb), total_items)
}

pub fn measure_tcp_ping(host: &str, port: u16, timeout_ms: u64) -> Option<u32> {
    let addr = (host, port).to_socket_addrs().ok()?.next()?;
    let t0 = Instant::now();
    let stream = TcpStream::connect_timeout(&addr, Duration::from_millis(timeout_ms)).ok()?;
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    drop(stream);
    Some(ms.round() as u32)
}

pub fn get_atlas_ping(manual_target: &[serde_json::Value]) -> AtlasPingInfo {
    if manual_target.len() >= 2 {
        let host = manual_target[0].as_str().unwrap_or("").to_string();
        let port = manual_target[1].as_u64().unwrap_or(443) as u16;
        if !host.is_empty() {
            return AtlasPingInfo {
                running: true,
                connected: true,
                ping_ms: measure_tcp_ping(&host, port, 1500),
                host,
            };
        }
    }

    let atlas_pids: HashSet<u32> = list_processes()
        .into_iter()
        .filter(|p| p.name_lower == "atlas-network.exe" || p.name_lower == "atlas.exe")
        .map(|p| p.pid)
        .collect();

    if atlas_pids.is_empty() {
        return AtlasPingInfo {
            running: false,
            connected: false,
            host: String::new(),
            ping_ms: None,
        };
    }

    let mut endpoint: Option<(String, u16)> = None;
    let mut fallback: Option<(String, u16)> = None;

    for row in get_tcp_connections_v4() {
        if row.dwState != win_ffi::MIB_TCP_STATE_ESTAB || !atlas_pids.contains(&row.dwOwningPid) {
            continue;
        }
        let lip = std::net::Ipv4Addr::from(row.dwLocalAddr.to_ne_bytes());
        let rip = std::net::Ipv4Addr::from(row.dwRemoteAddr.to_ne_bytes());
        let rport = u16::from_be((row.dwRemotePort & 0xFFFF) as u16);
        let lip_s = lip.to_string();
        let rip_s = rip.to_string();
        if rip.is_loopback() || (27000..=27100).contains(&rport) {
            continue;
        }
        if lip_s.starts_with("172.") || lip_s.starts_with("10.") || rport == 8443 {
            endpoint = Some((rip_s, rport));
            break;
        }
        if fallback.is_none() && rport != 443 {
            fallback = Some((rip_s, rport));
        }
    }

    match endpoint.or(fallback) {
        Some((host, port)) => AtlasPingInfo {
            running: true,
            connected: true,
            ping_ms: measure_tcp_ping(&host, port, 1500),
            host,
        },
        None => AtlasPingInfo {
            running: true,
            connected: false,
            host: String::new(),
            ping_ms: None,
        },
    }
}

fn get_tcp_connections_v4() -> Vec<MIB_TCPROW_OWNER_PID> {
    let mut size: u32 = 0;
    unsafe {
        win_ffi::GetExtendedTcpTable(
            ptr::null_mut(),
            &mut size,
            0,
            win_ffi::AF_INET,
            win_ffi::TCP_TABLE_OWNER_PID_ALL,
            0,
        );
        if size < 4 {
            return Vec::new();
        }
        let mut buf = vec![0u8; size as usize];
        let ret = win_ffi::GetExtendedTcpTable(
            buf.as_mut_ptr() as *mut c_void,
            &mut size,
            0,
            win_ffi::AF_INET,
            win_ffi::TCP_TABLE_OWNER_PID_ALL,
            0,
        );
        if ret != 0 {
            return Vec::new();
        }
        let count = u32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
        let row_size = size_of::<MIB_TCPROW_OWNER_PID>();
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let off = 4 + i * row_size;
            if off + row_size > buf.len() {
                break;
            }
            let row = ptr::read_unaligned(buf.as_ptr().add(off) as *const MIB_TCPROW_OWNER_PID);
            out.push(row);
        }
        out
    }
}

fn reg_read_string(subkey: &str, value_name: &str) -> Option<String> {
    let sk = win_ffi::to_wide(subkey);
    let vn = win_ffi::to_wide(value_name);
    unsafe {
        let mut key: HKEY = ptr::null_mut();
        if win_ffi::RegOpenKeyExW(win_ffi::HKEY_CURRENT_USER, sk.as_ptr(), 0, win_ffi::KEY_READ, &mut key) != 0 {
            return None;
        }
        let mut dtype: u32 = 0;
        let mut data_len: u32 = 0;
        let st = win_ffi::RegQueryValueExW(
            key,
            vn.as_ptr(),
            ptr::null_mut(),
            &mut dtype,
            ptr::null_mut(),
            &mut data_len,
        );
        if st != 0 || data_len == 0 {
            win_ffi::RegCloseKey(key);
            return None;
        }
        let mut buf = vec![0u8; data_len as usize];
        let st2 = win_ffi::RegQueryValueExW(
            key,
            vn.as_ptr(),
            ptr::null_mut(),
            &mut dtype,
            buf.as_mut_ptr(),
            &mut data_len,
        );
        win_ffi::RegCloseKey(key);
        if st2 != 0 {
            return None;
        }
        let u16s: Vec<u16> = buf
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        Some(win_ffi::from_wide_nul(&u16s))
    }
}

const AUTOSTART_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const AUTOSTART_NAME: &str = "GamePriorityBoosterV2";
const AUTOSTART_NAME_LEGACY_V1: &str = "GamePriorityBooster";
const AUTOSTART_TASK_NAME: &str = "GamePriorityBoosterV2";

static AUTOSTART_CACHE: Mutex<Option<(bool, Instant)>> = Mutex::new(None);

pub fn is_elevated() -> bool {
    unsafe {
        let mut token: win_ffi::HANDLE = ptr::null_mut();
        if win_ffi::OpenProcessToken(
            win_ffi::GetCurrentProcess(),
            win_ffi::TOKEN_QUERY,
            &mut token,
        ) == 0
        {
            return false;
        }
        let mut elev = win_ffi::TOKEN_ELEVATION::default();
        let mut ret_len: u32 = 0;
        let ok = win_ffi::GetTokenInformation(
            token,
            win_ffi::TOKEN_ELEVATION_CLASS,
            &mut elev as *mut _ as *mut c_void,
            size_of::<win_ffi::TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        );
        win_ffi::CloseHandle(token);
        ok != 0 && elev.TokenIsElevated != 0
    }
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn schtasks_query_exists() -> bool {
    Command::new("schtasks")
        .args(["/Query", "/TN", AUTOSTART_TASK_NAME])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn run_schtasks(args: &[&str]) -> bool {
    if is_elevated() {
        return Command::new("schtasks")
            .args(args)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
    }

    // Однократный запрос UAC для создания/удаления задачи с наивысшими правами
    let joined = args
        .iter()
        .map(|a| {
            if a.contains(' ') {
                format!("\"{}\"", a)
            } else {
                (*a).to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");

    let verb = win_ffi::to_wide("runas");
    let file = win_ffi::to_wide("schtasks.exe");
    let params = win_ffi::to_wide(&joined);
    unsafe {
        let mut sei: win_ffi::SHELLEXECUTEINFOW = zeroed();
        sei.cbSize = size_of::<win_ffi::SHELLEXECUTEINFOW>() as u32;
        sei.fMask = win_ffi::SEE_MASK_NOCLOSEPROCESS;
        sei.lpVerb = verb.as_ptr();
        sei.lpFile = file.as_ptr();
        sei.lpParameters = params.as_ptr();
        sei.nShow = win_ffi::SW_HIDE;
        if win_ffi::ShellExecuteExW(&mut sei) == 0 {
            return false;
        }
        let mut exit_code: u32 = 1;
        if !sei.hProcess.is_null() {
            win_ffi::WaitForSingleObject(sei.hProcess, win_ffi::INFINITE);
            win_ffi::GetExitCodeProcess(sei.hProcess, &mut exit_code);
            win_ffi::CloseHandle(sei.hProcess);
        }
        exit_code == 0
    }
}

fn delete_legacy_run_autostart() {
    let sk = win_ffi::to_wide(AUTOSTART_KEY);
    let vn = win_ffi::to_wide(AUTOSTART_NAME);
    let vn_v1 = win_ffi::to_wide(AUTOSTART_NAME_LEGACY_V1);
    unsafe {
        let mut key: HKEY = ptr::null_mut();
        if win_ffi::RegOpenKeyExW(
            win_ffi::HKEY_CURRENT_USER,
            sk.as_ptr(),
            0,
            win_ffi::KEY_SET_VALUE,
            &mut key,
        ) == 0
        {
            let _ = win_ffi::RegDeleteValueW(key, vn.as_ptr());
            let _ = win_ffi::RegDeleteValueW(key, vn_v1.as_ptr());
            win_ffi::RegCloseKey(key);
        }
    }
}

fn build_autostart_task_xml(exe_path: &Path) -> String {
    let cmd = xml_escape(&exe_path.to_string_lossy());
    let work_dir = xml_escape(
        &exe_path
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default(),
    );
    format!(
        concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\r\n",
            "<Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\r\n",
            "  <RegistrationInfo>\r\n",
            "    <Description>Приоритет Играм v2 (автозапуск с правами администратора)</Description>\r\n",
            "  </RegistrationInfo>\r\n",
            "  <Triggers>\r\n",
            "    <LogonTrigger>\r\n",
            "      <Enabled>true</Enabled>\r\n",
            "    </LogonTrigger>\r\n",
            "  </Triggers>\r\n",
            "  <Principals>\r\n",
            "    <Principal id=\"Author\">\r\n",
            "      <LogonType>InteractiveToken</LogonType>\r\n",
            "      <RunLevel>HighestAvailable</RunLevel>\r\n",
            "    </Principal>\r\n",
            "  </Principals>\r\n",
            "  <Settings>\r\n",
            "    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>\r\n",
            "    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\r\n",
            "    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\r\n",
            "    <AllowHardTerminate>true</AllowHardTerminate>\r\n",
            "    <StartWhenAvailable>true</StartWhenAvailable>\r\n",
            "    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>\r\n",
            "    <AllowStartOnDemand>true</AllowStartOnDemand>\r\n",
            "    <Enabled>true</Enabled>\r\n",
            "    <Hidden>false</Hidden>\r\n",
            "    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>\r\n",
            "    <Priority>7</Priority>\r\n",
            "  </Settings>\r\n",
            "  <Actions Context=\"Author\">\r\n",
            "    <Exec>\r\n",
            "      <Command>{cmd}</Command>\r\n",
            "      <Arguments>--minimized</Arguments>\r\n",
            "      <WorkingDirectory>{work_dir}</WorkingDirectory>\r\n",
            "    </Exec>\r\n",
            "  </Actions>\r\n",
            "</Task>\r\n"
        ),
        cmd = cmd,
        work_dir = work_dir
    )
}

fn write_utf16le_bom(path: &Path, text: &str) -> std::io::Result<()> {
    let mut bytes = Vec::with_capacity(2 + text.len() * 2);
    bytes.extend_from_slice(&[0xFF, 0xFE]);
    for u in text.encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    fs::write(path, bytes)
}

pub fn is_autostart_enabled_cached() -> bool {
    if let Ok(guard) = AUTOSTART_CACHE.lock() {
        if let Some((val, _)) = *guard {
            return val;
        }
    }
    false
}

pub fn refresh_autostart_cache() -> bool {
    let val = schtasks_query_exists() || reg_read_string(AUTOSTART_KEY, AUTOSTART_NAME).is_some();
    if let Ok(mut guard) = AUTOSTART_CACHE.lock() {
        *guard = Some((val, Instant::now()));
    }
    val
}

pub fn is_autostart_enabled() -> bool {
    if let Ok(guard) = AUTOSTART_CACHE.lock() {
        if let Some((val, ts)) = *guard {
            if ts.elapsed() < Duration::from_secs(60) {
                return val;
            }
        }
    }
    refresh_autostart_cache()
}

pub fn set_autostart(enabled: bool) -> bool {
    let ok = if enabled {
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        let xml = build_autostart_task_xml(&exe);
        let xml_path = std::env::temp_dir().join("GamePriorityBoosterV2_autostart.xml");
        if write_utf16le_bom(&xml_path, &xml).is_err() {
            return false;
        }
        let xml_str = xml_path.to_string_lossy().into_owned();
        let res = run_schtasks(&["/Create", "/TN", AUTOSTART_TASK_NAME, "/XML", &xml_str, "/F"]);
        let _ = fs::remove_file(&xml_path);
        if res {
            delete_legacy_run_autostart();
        }
        res
    } else {
        delete_legacy_run_autostart();
        if schtasks_query_exists() {
            run_schtasks(&["/Delete", "/TN", AUTOSTART_TASK_NAME, "/F"])
        } else {
            true
        }
    };
    let actual = if ok { enabled } else { refresh_autostart_cache() };
    if let Ok(mut guard) = AUTOSTART_CACHE.lock() {
        *guard = Some((actual, Instant::now()));
    }
    ok
}

pub fn get_steam_library_paths() -> Vec<PathBuf> {
    let mut libs = Vec::new();
    let Some(steam_path) = reg_read_string(r"Software\Valve\Steam", "SteamPath") else {
        return libs;
    };
    let root = PathBuf::from(steam_path.replace('/', "\\"));
    if root.exists() {
        libs.push(root.clone());
    }
    let vdf = root.join("steamapps").join("libraryfolders.vdf");
    if let Ok(txt) = fs::read_to_string(vdf) {
        for line in txt.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("\"path\"") {
                if let Some(q1) = rest.find('"') {
                    let after = &rest[q1 + 1..];
                    if let Some(q2) = after.rfind('"') {
                        let raw = after[..q2].replace("\\\\", "\\");
                        let p = PathBuf::from(raw);
                        if p.exists() && !libs.contains(&p) {
                            libs.push(p);
                        }
                    }
                }
            }
        }
    }
    libs
}

pub fn find_game_exe_paths(
    target_exes: &[String],
    known_paths: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut remaining: HashSet<String> = target_exes.iter().map(|s| s.to_lowercase()).collect();
    let mut found: HashMap<String, String> = HashMap::new();

    for (exe, path) in known_paths {
        let el = exe.to_lowercase();
        if remaining.contains(&el) && Path::new(path).exists() {
            found.insert(el.clone(), path.clone());
            remaining.remove(&el);
        }
    }
    if remaining.is_empty() {
        return found;
    }

    // 1. Running processes
    for proc in list_processes() {
        if remaining.contains(&proc.name_lower) {
            if let Some(path) = get_process_exe_path(proc.pid) {
                found.insert(proc.name_lower.clone(), path);
                remaining.remove(&proc.name_lower);
                if remaining.is_empty() {
                    return found;
                }
            }
        }
    }

    // 2. Epic Games manifests
    let prog_data = std::env::var("PROGRAMDATA").unwrap_or_else(|_| r"C:\ProgramData".into());
    let epic_dir = PathBuf::from(prog_data)
        .join("Epic")
        .join("EpicGamesLauncher")
        .join("Data")
        .join("Manifests");
    if let Ok(rd) = fs::read_dir(epic_dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) != Some("item") {
                continue;
            }
            if let Ok(raw) = fs::read_to_string(&p) {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
                    let loc = v.get("InstallLocation").and_then(|x| x.as_str()).unwrap_or("");
                    let lexe = v.get("LaunchExecutable").and_then(|x| x.as_str()).unwrap_or("");
                    if !loc.is_empty() && !lexe.is_empty() {
                        let full = Path::new(loc).join(lexe);
                        if let Some(bn) = full.file_name().and_then(|n| n.to_str()) {
                            let bl = bn.to_lowercase();
                            if remaining.contains(&bl) && full.exists() {
                                found.insert(bl.clone(), full.to_string_lossy().to_string());
                                remaining.remove(&bl);
                            }
                        }
                    }
                }
            }
        }
    }
    if remaining.is_empty() {
        return found;
    }

    // 3. Steam libraries (depth <= 4 inside steamapps/common)
    let skip_dirs: HashSet<&str> = [
        "content", "assets", "textures", "audio", "sounds", "movies", "video",
        "mods", "localization", "shader_cache", "shadercache", "pak", "paks",
        "saves", "screenshots", "logs", "crashdumps", "__pycache__",
    ]
    .into_iter()
    .collect();

    fn walk_steam(
        dir: &Path,
        depth: usize,
        remaining: &mut HashSet<String>,
        found: &mut HashMap<String, String>,
        skip: &HashSet<&str>,
    ) {
        if remaining.is_empty() || depth > 4 {
            return;
        }
        let Ok(rd) = fs::read_dir(dir) else {
            return;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_file() {
                if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                    let nl = name.to_lowercase();
                    if remaining.contains(&nl) {
                        found.insert(nl.clone(), p.to_string_lossy().to_string());
                        remaining.remove(&nl);
                        if remaining.is_empty() {
                            return;
                        }
                    }
                }
            } else if ft.is_dir() && depth < 4 {
                if let Some(dn) = p.file_name().and_then(|n| n.to_str()) {
                    if !skip.contains(dn.to_lowercase().as_str()) {
                        walk_steam(&p, depth + 1, remaining, found, skip);
                    }
                }
            }
        }
    }

    for lib in get_steam_library_paths() {
        let common = lib.join("steamapps").join("common");
        if common.exists() {
            walk_steam(&common, 0, &mut remaining, &mut found, &skip_dirs);
            if remaining.is_empty() {
                break;
            }
        }
    }

    found
}

/// Извлекает иконку из .exe в PNG data URL (`data:image/png;base64,...`).
pub fn extract_exe_icon_data_url(exe_path: &str) -> Option<String> {
    if exe_path.is_empty() || !Path::new(exe_path).exists() {
        return None;
    }
    let wide = win_ffi::to_wide(exe_path);
    let dim: i32 = 32;

    unsafe {
        let mut large: HICON = ptr::null_mut();
        let mut small: HICON = ptr::null_mut();
        let count = win_ffi::ExtractIconExW(wide.as_ptr(), 0, &mut large, &mut small, 1);
        if count == 0 {
            return None;
        }
        let hicon = if !large.is_null() { large } else { small };
        if hicon.is_null() {
            return None;
        }

        let screen_dc: HDC = win_ffi::GetDC(ptr::null_mut());
        let mem_dc: HDC = win_ffi::CreateCompatibleDC(screen_dc);
        let hbmp: HBITMAP = win_ffi::CreateCompatibleBitmap(screen_dc, dim, dim);
        let old = win_ffi::SelectObject(mem_dc, hbmp);

        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: dim,
                biHeight: -dim, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: win_ffi::BI_RGB,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [0],
        };

        let mut pixels = vec![0u8; (dim * dim * 4) as usize];
        win_ffi::DrawIconEx(mem_dc, 0, 0, hicon, dim, dim, 0, ptr::null_mut(), win_ffi::DI_NORMAL);
        win_ffi::GetDIBits(
            mem_dc,
            hbmp,
            0,
            dim as u32,
            pixels.as_mut_ptr() as *mut c_void,
            &mut bmi,
            win_ffi::DIB_RGB_COLORS,
        );

        let has_alpha = pixels.chunks_exact(4).any(|p| p[3] != 0);
        if !has_alpha {
            let brush = win_ffi::CreateSolidBrush(0x0027_1E16); // #161e27 BGR
            let rect = RECT {
                left: 0,
                top: 0,
                right: dim,
                bottom: dim,
            };
            win_ffi::FillRect(mem_dc, &rect, brush);
            win_ffi::DeleteObject(brush);
            win_ffi::DrawIconEx(mem_dc, 0, 0, hicon, dim, dim, 0, ptr::null_mut(), win_ffi::DI_NORMAL);
            win_ffi::GetDIBits(
                mem_dc,
                hbmp,
                0,
                dim as u32,
                pixels.as_mut_ptr() as *mut c_void,
                &mut bmi,
                win_ffi::DIB_RGB_COLORS,
            );
            for p in pixels.chunks_exact_mut(4) {
                p[3] = 255;
            }
        }

        // Convert BGRA -> RGBA
        for p in pixels.chunks_exact_mut(4) {
            p.swap(0, 2);
        }

        win_ffi::SelectObject(mem_dc, old);
        win_ffi::DeleteObject(hbmp);
        win_ffi::DeleteDC(mem_dc);
        win_ffi::ReleaseDC(ptr::null_mut(), screen_dc);
        if !large.is_null() {
            win_ffi::DestroyIcon(large);
        }
        if !small.is_null() {
            win_ffi::DestroyIcon(small);
        }

        let png = encode_png_rgba(dim as u32, dim as u32, &pixels);
        Some(format!("data:image/png;base64,{}", base64_encode(&png)))
    }
}

/// Чистый Rust PNG-энкодер (stored DEFLATE, ноль зависимостей).
pub fn encode_png_rgba(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgba.len() + 128);
    out.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
    write_png_chunk(&mut out, b"IHDR", &ihdr);

    let stride = (width * 4) as usize;
    let mut raw = Vec::with_capacity((stride + 1) * height as usize);
    for y in 0..height as usize {
        raw.push(0); // filter type None
        let start = y * stride;
        raw.extend_from_slice(&rgba[start..start + stride]);
    }

    let mut zlib = Vec::with_capacity(raw.len() + 64);
    zlib.extend_from_slice(&[0x78, 0x01]);
    let mut pos = 0usize;
    while pos < raw.len() {
        let end = (pos + 65535).min(raw.len());
        let block = &raw[pos..end];
        let is_final = if end == raw.len() { 1u8 } else { 0u8 };
        zlib.push(is_final);
        let len = block.len() as u16;
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(block);
        pos = end;
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());
    write_png_chunk(&mut out, b"IDAT", &zlib);
    write_png_chunk(&mut out, b"IEND", &[]);
    out
}

fn write_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let mut crc_data = Vec::with_capacity(4 + data.len());
    crc_data.extend_from_slice(chunk_type);
    crc_data.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_data).to_be_bytes());
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let mut s1 = 1u32;
    let mut s2 = 0u32;
    for &b in data {
        s1 = (s1 + b as u32) % 65521;
        s2 = (s2 + s1) % 65521;
    }
    (s2 << 16) | s1
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = if chunk.len() > 1 { chunk[1] as usize } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as usize } else { 0 };
        out.push(TABLE[b0 >> 2] as char);
        out.push(TABLE[((b0 & 3) << 4) | (b1 >> 4)] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((b1 & 0x0F) << 2) | (b2 >> 6)] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[b2 & 0x3F] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Генерирует динамическую 64x64 RGBA иконку для системного трея (без внешних шрифтов).
pub fn render_tray_icon_rgba(free_gb: f64, used_pct: u32, game_active: bool) -> (Vec<u8>, u32, u32) {
    let size: i32 = 64;
    let mut rgba = vec![0u8; (size * size * 4) as usize];

    let (bg, border, fg) = if game_active {
        ([8u8, 52, 68, 255], [34, 211, 238, 255], [186, 246, 255, 255])
    } else if used_pct >= 85 {
        ([69, 20, 24, 255], [239, 68, 68, 255], [254, 202, 202, 255])
    } else if used_pct >= 68 {
        ([66, 46, 12, 255], [245, 158, 11, 255], [253, 230, 138, 255])
    } else {
        ([14, 48, 36, 255], [16, 185, 129, 255], [209, 250, 229, 255])
    };

    // Rounded rectangle SDF
    let half = 29.0_f32;
    let r = 13.0_f32;
    let cx = 31.5_f32;
    let cy = 31.5_f32;
    for y in 0..size {
        for x in 0..size {
            let px = (x as f32 - cx).abs() - (half - r);
            let py = (y as f32 - cy).abs() - (half - r);
            let ox = px.max(0.0);
            let oy = py.max(0.0);
            let inside = px.max(py).min(0.0);
            let dist = (ox * ox + oy * oy).sqrt() + inside - r;
            let idx = ((y * size + x) * 4) as usize;
            if dist <= -4.0 {
                rgba[idx..idx + 4].copy_from_slice(&bg);
            } else if dist <= 0.0 {
                rgba[idx..idx + 4].copy_from_slice(&border);
            }
        }
    }

    let label = if game_active {
        "GO".to_string()
    } else if free_gb < 10.0 {
        format!("{:.1}", free_gb)
    } else {
        format!("{:.0}G", free_gb)
    };

    let scale: i32 = if label.len() <= 2 { 4 } else { 3 };
    let glyph_w = 5 * scale;
    let spacing = scale;
    let total_w = label
        .chars()
        .map(|c| if c == '.' { 2 * scale } else { glyph_w })
        .sum::<i32>()
        + spacing * (label.len().saturating_sub(1) as i32);
    let total_h = 7 * scale;
    let mut cur_x = (size - total_w) / 2;
    let start_y = (size - total_h) / 2;

    for ch in label.chars() {
        let bits = glyph_5x7(ch);
        let cw = if ch == '.' { 2 } else { 5 };
        for (ry, row) in bits.iter().enumerate() {
            for rx in 0..cw {
                if (row >> (4 - rx)) & 1 != 0 {
                    for sy in 0..scale {
                        for sx in 0..scale {
                            let x = cur_x + rx * scale + sx;
                            let y = start_y + (ry as i32) * scale + sy;
                            if (0..size).contains(&x) && (0..size).contains(&y) {
                                let idx = ((y * size + x) * 4) as usize;
                                rgba[idx..idx + 4].copy_from_slice(&fg);
                            }
                        }
                    }
                }
            }
        }
        cur_x += cw * scale + spacing;
    }

    (rgba, size as u32, size as u32)
}

fn glyph_5x7(c: char) -> [u8; 7] {
    match c {
        '0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
        '3' => [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
        '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        '5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        '6' => [0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110],
        '7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        '9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100],
        'G' => [0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01110],
        'O' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        '.' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b11000, 0b11000],
        _ => [0; 7],
    }
}

pub fn parse_hotkey(s: &str) -> Option<(u32, u32)> {
    let mut mods = win_ffi::MOD_NOREPEAT;
    let mut vk: Option<u32> = None;
    for raw in s.split('+') {
        let p = raw.trim().to_uppercase();
        if p.is_empty() {
            continue;
        }
        match p.as_str() {
            "CTRL" | "CONTROL" => mods |= win_ffi::MOD_CONTROL,
            "ALT" => mods |= win_ffi::MOD_ALT,
            "SHIFT" => mods |= win_ffi::MOD_SHIFT,
            "WIN" => mods |= win_ffi::MOD_WIN,
            other if other.len() == 1 => {
                let c = other.as_bytes()[0];
                if c.is_ascii_uppercase() || c.is_ascii_digit() {
                    vk = Some(c as u32);
                }
            }
            other if other.starts_with('F') => {
                if let Ok(n) = other[1..].parse::<u32>() {
                    if (1..=12).contains(&n) {
                        vk = Some(0x70 + (n - 1));
                    }
                }
            }
            _ => {}
        }
    }
    vk.map(|k| (mods, k))
}

pub struct GlobalHotkeyHandle {
    stop: Arc<AtomicBool>,
    thread_id: Arc<AtomicU32>,
}

impl GlobalHotkeyHandle {
    pub fn start<F, E>(hotkey: &str, callback: F, on_error: E) -> Option<Self>
    where
        F: Fn() + Send + 'static,
        E: Fn(String) + Send + 'static,
    {
        let (mods, vk) = match parse_hotkey(hotkey) {
            Some(pair) => pair,
            None => {
                on_error(format!("Некорректный формат горячей клавиши: {}", hotkey));
                return None;
            }
        };
        let stop = Arc::new(AtomicBool::new(false));
        let thread_id = Arc::new(AtomicU32::new(0));
        let stop_c = stop.clone();
        let tid_c = thread_id.clone();
        let hk_name = hotkey.to_string();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<bool>(1);

        thread::spawn(move || unsafe {
            let mut msg = MSG::default();
            // Force creation of the thread message queue before signaling ready
            win_ffi::PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, win_ffi::PM_NOREMOVE);
            tid_c.store(win_ffi::GetCurrentThreadId(), Ordering::SeqCst);

            if win_ffi::RegisterHotKey(ptr::null_mut(), 1, mods, vk) == 0 {
                let err = win_ffi::GetLastError();
                let _ = ready_tx.send(false);
                on_error(format!(
                    "Не удалось зарегистрировать хоткей '{}' (возможно, занят другой программой; код {})",
                    hk_name, err
                ));
                return;
            }
            let _ = ready_tx.send(true);

            while !stop_c.load(Ordering::SeqCst) {
                let ret = win_ffi::GetMessageW(&mut msg, ptr::null_mut(), 0, 0);
                if ret <= 0 {
                    break;
                }
                if msg.message == win_ffi::WM_HOTKEY && msg.wParam == 1 {
                    callback();
                }
            }
            win_ffi::UnregisterHotKey(ptr::null_mut(), 1);
        });

        // Wait briefly for message queue + RegisterHotKey result so stop() cannot race
        let ok = ready_rx.recv_timeout(Duration::from_millis(500)).unwrap_or(false);
        if ok {
            Some(Self { stop, thread_id })
        } else {
            None
        }
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        let tid = self.thread_id.load(Ordering::SeqCst);
        if tid != 0 {
            unsafe {
                win_ffi::PostThreadMessageW(tid, win_ffi::WM_QUIT, 0, 0);
            }
        }
    }
}

impl Drop for GlobalHotkeyHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

// ─── Zapret & TG WS Proxy helpers ───────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolProcStatus {
    pub running: bool,
    pub pid: Option<u32>,
    pub exe_name: String,
    pub exe_path: String,
    pub ram_mb: f64,
    pub listening_ports: Vec<u16>,
    pub service_status: String,
    pub whitelisted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HttpProbeResult {
    pub ok: bool,
    pub status_code: Option<u16>,
    pub latency_ms: Option<u32>,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolsStatus {
    pub zapret: ToolProcStatus,
    pub tgws: ToolProcStatus,
    pub telegram_running: bool,
    pub telegram_via_proxy: bool,
    pub telegram_proxy_port: Option<u16>,
    pub atlas: ToolProcStatus,
    pub dns_widget: ToolProcStatus,
    pub windivert_status: String,
    pub zapret_service_name: String,
    #[serde(default)]
    pub zapret_active_strategy: String,
    pub zapret_strategies: Vec<String>,
    pub zapret_is_raw_exe: bool,
    pub zapret_lists_dir: String,
    #[serde(default)]
    pub zapret_list_files: Vec<String>,
    pub youtube_ping_ms: Option<u32>,
    pub discord_ping_ms: Option<u32>,
    pub youtube_check: HttpProbeResult,
    pub discord_check: HttpProbeResult,
}

const ZAPRET_SERVICE_CANDIDATES: &[&str] = &[
    "zapret",
    "zapret-discord-youtube",
    "zapret_discord_youtube",
];

const HTTPS_PROBE_TTL_SEC: u64 = 15;
static HTTPS_PROBE_CACHE: OnceLock<Mutex<Option<(Instant, HttpProbeResult, HttpProbeResult)>>> =
    OnceLock::new();

pub fn is_zapret_exe(name_lower: &str) -> bool {
    name_lower == "winws.exe" || name_lower == "winws2.exe" || name_lower.starts_with("zapret")
}

pub fn is_tgws_exe(name_lower: &str) -> bool {
    name_lower.contains("tgwsproxy")
        || name_lower.contains("tg-ws-proxy")
        || name_lower.contains("tg_ws_proxy")
}

pub fn is_raw_winws_exe(path_str: &str) -> bool {
    let fname = Path::new(path_str.trim())
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_lowercase();
    fname == "winws.exe" || fname == "winws2.exe"
}

fn extract_exe_filename_lower(path_str: &str) -> Option<String> {
    let p = Path::new(path_str.trim());
    let name = p.file_name()?.to_str()?.to_lowercase();
    if name.ends_with(".exe") {
        Some(name)
    } else {
        None
    }
}

fn detect_zapret_service() -> (String, String) {
    let mut first_existing: Option<(String, String)> = None;
    for svc in ZAPRET_SERVICE_CANDIDATES {
        let st = query_windows_service_state(svc);
        if !st.is_empty() {
            if st == "RUNNING" || st == "PAUSED" || st == "STOP_PENDING" {
                return ((*svc).to_string(), st);
            }
            if first_existing.is_none() {
                first_existing = Some(((*svc).to_string(), st));
            }
        }
    }
    first_existing.unwrap_or_default()
}

fn query_windivert_status() -> String {
    let mut best = String::new();
    for drv in ["WinDivert", "WinDivert14"] {
        let st = query_windows_service_state(drv);
        if st == "RUNNING" || st == "STOP_PENDING" {
            return st;
        }
        if !st.is_empty() && best.is_empty() {
            best = st;
        }
    }
    best
}

fn resolve_zapret_root(path_str: &str) -> Option<PathBuf> {
    let trimmed = path_str.trim();
    if trimmed.is_empty() {
        return None;
    }
    let p = Path::new(trimmed);
    let base = if p.is_file() {
        p.parent()?
    } else if p.is_dir() {
        p
    } else {
        p.parent()?
    };
    let dir_name = base
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_lowercase();
    if dir_name == "bin" {
        base.parent().map(|pp| pp.to_path_buf())
    } else {
        Some(base.to_path_buf())
    }
}

pub fn discover_zapret_layout(path_str: &str) -> (Vec<String>, String, Vec<String>) {
    let Some(root) = resolve_zapret_root(path_str) else {
        return (Vec::new(), String::new(), Vec::new());
    };
    let mut strategies = Vec::new();
    if let Ok(entries) = fs::read_dir(&root) {
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_file() {
                continue;
            }
            let ext = p
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_lowercase();
            if ext != "bat" && ext != "cmd" {
                continue;
            }
            let fname_low = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_lowercase();
            if fname_low.starts_with("service")
                || fname_low.starts_with("uninstall")
                || fname_low.starts_with("remove")
            {
                continue;
            }
            strategies.push(p.to_string_lossy().to_string());
        }
    }
    strategies.sort_by(|a, b| {
        let an = Path::new(a)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_lowercase();
        let bn = Path::new(b)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_lowercase();
        let a_gen = an.starts_with("general");
        let b_gen = bn.starts_with("general");
        match (a_gen, b_gen) {
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            _ => an.cmp(&bn),
        }
    });
    let lists_dir = root.join("lists");
    let mut list_files = Vec::new();
    let lists_str = if lists_dir.is_dir() {
        if let Ok(rd) = fs::read_dir(&lists_dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_file()
                    && p.extension()
                        .and_then(|x| x.to_str())
                        .map(|x| x.eq_ignore_ascii_case("txt"))
                        .unwrap_or(false)
                {
                    list_files.push(p.to_string_lossy().to_string());
                }
            }
        }
        list_files.sort();
        lists_dir.to_string_lossy().to_string()
    } else {
        String::new()
    };
    (strategies, lists_str, list_files)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StrategyTestResult {
    pub path: String,
    pub name: String,
    pub yt_ok: bool,
    pub yt_ms: Option<u32>,
    pub dc_ok: bool,
    pub dc_ms: Option<u32>,
    pub selected: bool,
}

pub fn autotest_zapret_strategies(
    zapret_path_cfg: &str,
    cancel: &AtomicBool,
) -> Result<(Option<String>, Vec<StrategyTestResult>), String> {
    let (strategies, _, _) = discover_zapret_layout(zapret_path_cfg);
    if strategies.is_empty() {
        return Err("В папке Zapret не найдено ни одного .bat-файла стратегии".to_string());
    }
    let to_test: Vec<String> = strategies.into_iter().take(12).collect();
    let mut results: Vec<StrategyTestResult> = Vec::with_capacity(to_test.len());

    for strat in &to_test {
        if cancel.load(Ordering::SeqCst) {
            break;
        }
        let name = Path::new(strat)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(strat)
            .to_string();

        let _ = stop_external_tool("zapret");
        let _ = wait_tool_stopped("zapret", 4000);
        thread::sleep(Duration::from_millis(250));
        if launch_external_tool(strat).is_err() {
            results.push(StrategyTestResult {
                path: strat.clone(),
                name,
                yt_ok: false,
                yt_ms: None,
                dc_ok: false,
                dc_ms: None,
                selected: false,
            });
            continue;
        }
        thread::sleep(Duration::from_millis(1800));
        let yt_h = thread::spawn(|| probe_https("https://www.youtube.com", 3));
        let dc_h = thread::spawn(|| probe_https("https://discord.com/api/v9/gateway", 3));
        let yt = yt_h.join().unwrap_or(HttpProbeResult {
            ok: false,
            status_code: None,
            latency_ms: None,
            detail: "Ошибка".into(),
        });
        let dc = dc_h.join().unwrap_or(HttpProbeResult {
            ok: false,
            status_code: None,
            latency_ms: None,
            detail: "Ошибка".into(),
        });
        results.push(StrategyTestResult {
            path: strat.clone(),
            name,
            yt_ok: yt.ok,
            yt_ms: yt.latency_ms,
            dc_ok: dc.ok,
            dc_ms: dc.latency_ms,
            selected: false,
        });
    }

    // Выбираем лучшую: сначала обе ОК, затем одна ОК, затем минимальная суммарная задержка
    let best_idx = results
        .iter()
        .enumerate()
        .max_by_key(|(_, r)| {
            let ok_score = (r.yt_ok as i32) + (r.dc_ok as i32);
            let total_ms = r.yt_ms.unwrap_or(5000) + r.dc_ms.unwrap_or(5000);
            (ok_score, -(total_ms as i32))
        })
        .map(|(i, _)| i);

    let mut chosen: Option<String> = None;
    if let Some(idx) = best_idx {
        if results[idx].yt_ok || results[idx].dc_ok {
            results[idx].selected = true;
            chosen = Some(results[idx].path.clone());
            // Перезапускаем выбранную лучшую стратегию, чтобы она осталась активной
            let _ = restart_external_tool("zapret", &results[idx].path);
        }
    }
    Ok((chosen, results))
}

pub fn open_text_file(path_str: &str) -> Result<(), String> {
    let p = Path::new(path_str.trim());
    if !p.exists() || !p.is_file() {
        return Err("Файл не найден".to_string());
    }
    let ext = p
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    if ext != "txt" {
        return Err("Открытие доступно только для .txt списков".to_string());
    }
    Command::new("notepad.exe")
        .arg(p)
        .spawn()
        .map_err(|e| format!("Не удалось открыть файл: {}", e))?;
    Ok(())
}

pub fn probe_https(url: &str, timeout_sec: u32) -> HttpProbeResult {
    let t0 = Instant::now();
    let out = Command::new("curl.exe")
        .args([
            "-sS",
            "-o",
            "NUL",
            "-w",
            "%{http_code} %{time_total}",
            "--connect-timeout",
            "2",
            "--max-time",
            &timeout_sec.to_string(),
            "-I",
            url,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output();

    match out {
        Ok(o) => {
            let stdout = String::from_utf8_lossy(&o.stdout).trim().to_string();
            let parts: Vec<&str> = stdout.split_whitespace().collect();
            let code = parts.first().and_then(|s| s.parse::<u16>().ok()).unwrap_or(0);
            let time_s = parts.get(1).and_then(|s| s.parse::<f64>().ok());
            let ms = time_s
                .map(|s| (s * 1000.0).round() as u32)
                .unwrap_or_else(|| (t0.elapsed().as_secs_f64() * 1000.0).round() as u32);
            if code > 0 {
                HttpProbeResult {
                    ok: true,
                    status_code: Some(code),
                    latency_ms: Some(ms),
                    detail: format!("HTTPS {}", code),
                }
            } else {
                let err = win_ffi::oem_bytes_to_string(&o.stderr).trim().to_string();
                let short = if err.to_lowercase().contains("timed out") || err.contains("(28)") {
                    "TLS/DPI таймаут".to_string()
                } else if err.to_lowercase().contains("reset") || err.contains("(35)") || err.contains("(56)") {
                    "Соединение сброшено (DPI)".to_string()
                } else if err.to_lowercase().contains("resolve") || err.contains("(6)") {
                    "Ошибка DNS".to_string()
                } else if !err.is_empty() {
                    err.lines().next().unwrap_or("Недоступно").chars().take(60).collect()
                } else {
                    "Нет ответа HTTPS".to_string()
                };
                HttpProbeResult {
                    ok: false,
                    status_code: None,
                    latency_ms: None,
                    detail: short,
                }
            }
        }
        Err(_) => {
            // Fallback на TCP если curl.exe недоступен
            let host = url
                .trim_start_matches("https://")
                .trim_start_matches("http://")
                .split('/')
                .next()
                .unwrap_or(url);
            match measure_tcp_ping(host, 443, (timeout_sec as u64) * 1000) {
                Some(ms) => HttpProbeResult {
                    ok: true,
                    status_code: None,
                    latency_ms: Some(ms),
                    detail: "TCP (без curl)".to_string(),
                },
                None => HttpProbeResult {
                    ok: false,
                    status_code: None,
                    latency_ms: None,
                    detail: "Таймаут".to_string(),
                },
            }
        }
    }
}

fn get_cached_https_probes(force: bool) -> (HttpProbeResult, HttpProbeResult) {
    let lock = HTTPS_PROBE_CACHE.get_or_init(|| Mutex::new(None));
    if !force {
        if let Ok(guard) = lock.lock() {
            if let Some((ts, ref yt, ref dc)) = *guard {
                if ts.elapsed() < Duration::from_secs(HTTPS_PROBE_TTL_SEC) {
                    return (yt.clone(), dc.clone());
                }
            }
        }
    }
    let yt_h = thread::spawn(|| probe_https("https://www.youtube.com", 3));
    let dc_h = thread::spawn(|| probe_https("https://discord.com/api/v9/gateway", 3));
    let yt = yt_h.join().unwrap_or(HttpProbeResult {
        ok: false,
        status_code: None,
        latency_ms: None,
        detail: "Ошибка проверки".to_string(),
    });
    let dc = dc_h.join().unwrap_or(HttpProbeResult {
        ok: false,
        status_code: None,
        latency_ms: None,
        detail: "Ошибка проверки".to_string(),
    });
    if let Ok(mut guard) = lock.lock() {
        *guard = Some((Instant::now(), yt.clone(), dc.clone()));
    }
    (yt, dc)
}

fn find_first_matching_proc(
    procs: &[RawProcessInfo],
    tcp_rows: &[MIB_TCPROW_OWNER_PID],
    matcher: impl Fn(&str) -> bool,
    whitelist: &HashSet<String>,
) -> ToolProcStatus {
    let mut found: Option<&RawProcessInfo> = None;
    let mut ram_total = 0.0_f64;
    let mut pids = HashSet::new();

    for p in procs {
        if matcher(&p.name_lower) {
            if found.is_none() {
                found = Some(p);
            }
            pids.insert(p.pid);
            ram_total += get_process_rss_mb(p.pid);
        }
    }

    if let Some(first) = found {
        let exe_path = get_process_exe_path(first.pid).unwrap_or_default();
        let mut ports: Vec<u16> = tcp_rows
            .iter()
            .filter(|r| r.dwState == win_ffi::MIB_TCP_STATE_LISTEN && pids.contains(&r.dwOwningPid))
            .map(|r| u16::from_be((r.dwLocalPort & 0xFFFF) as u16))
            .collect();
        ports.sort_unstable();
        ports.dedup();
        ToolProcStatus {
            running: true,
            pid: Some(first.pid),
            exe_name: first.name.clone(),
            exe_path,
            ram_mb: round1(ram_total),
            listening_ports: ports,
            service_status: String::new(),
            whitelisted: whitelist.contains(&first.name_lower),
        }
    } else {
        ToolProcStatus {
            running: false,
            pid: None,
            exe_name: String::new(),
            exe_path: String::new(),
            ram_mb: 0.0,
            listening_ports: Vec::new(),
            service_status: String::new(),
            whitelisted: false,
        }
    }
}

pub fn is_windows_service_running(name: &str) -> bool {
    query_windows_service_state(name) == "RUNNING"
}

pub fn stop_windows_service(name: &str) -> Result<(), String> {
    let out = Command::new("sc")
        .args(["stop", name])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Не удалось запустить sc stop {}: {}", name, e))?;
    if out.status.success() {
        return Ok(());
    }
    let msg = win_ffi::oem_bytes_to_string(&out.stdout).trim().to_string();
    if msg.contains("5") || msg.to_lowercase().contains("отказано") || msg.to_lowercase().contains("access is denied") {
        Err(format!("Требуются права администратора для остановки службы {}", name))
    } else {
        Err(format!("Не удалось остановить службу {}: {}", name, msg))
    }
}

pub fn start_windows_service(name: &str) -> Result<(), String> {
    let out = Command::new("sc")
        .args(["start", name])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Не удалось запустить sc start {}: {}", name, e))?;
    if out.status.success() {
        return Ok(());
    }
    let msg = win_ffi::oem_bytes_to_string(&out.stdout).trim().to_string();
    if msg.to_lowercase().contains("already been started") || msg.to_lowercase().contains("уже запущена") {
        Ok(())
    } else {
        Err(format!("Не удалось запустить службу {}: {}", name, msg))
    }
}

fn enable_privilege(priv_name: &str) -> Result<(), String> {
    unsafe {
        let mut token: win_ffi::HANDLE = ptr::null_mut();
        if win_ffi::OpenProcessToken(
            win_ffi::GetCurrentProcess(),
            win_ffi::TOKEN_ADJUST_PRIVILEGES | win_ffi::TOKEN_QUERY,
            &mut token,
        ) == 0
        {
            return Err("Не удалось открыть токен процесса".to_string());
        }
        let mut luid = win_ffi::LUID::default();
        let wname = win_ffi::to_wide(priv_name);
        if win_ffi::LookupPrivilegeValueW(ptr::null(), wname.as_ptr(), &mut luid) == 0 {
            win_ffi::CloseHandle(token);
            return Err(format!("Привилегия {} не найдена", priv_name));
        }
        let tp = win_ffi::TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [win_ffi::LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: win_ffi::SE_PRIVILEGE_ENABLED,
            }],
        };
        let ok = win_ffi::AdjustTokenPrivileges(
            token,
            0,
            &tp,
            size_of::<win_ffi::TOKEN_PRIVILEGES>() as u32,
            ptr::null_mut(),
            ptr::null_mut(),
        );
        let err = win_ffi::GetLastError();
        win_ffi::CloseHandle(token);
        if ok == 0 || err != win_ffi::ERROR_SUCCESS as u32 {
            return Err("Требуются права администратора (запустите программу от имени администратора)".to_string());
        }
    }
    Ok(())
}

/// Очищает Standby List (кэш оперативной памяти Windows). Требуются права администратора.
pub fn purge_standby_list() -> Result<f64, String> {
    let before = get_ram_stats().available_gb;
    enable_privilege("SeProfileSingleProcessPrivilege")?;
    let mut cmd: u32 = win_ffi::MEMORY_PURGE_STANDBY_LIST;
    let status = unsafe {
        win_ffi::NtSetSystemInformation(
            win_ffi::SYSTEM_MEMORY_LIST_INFORMATION,
            &mut cmd as *mut u32 as *mut c_void,
            size_of::<u32>() as u32,
        )
    };
    if status != 0 {
        let ustatus = status as u32;
        if ustatus == 0xC000_0061 || ustatus == 0xC000_0022 {
            return Err("Требуются права администратора для очистки Standby List".to_string());
        }
        return Err(format!("Ошибка NtSetSystemInformation (0x{:08X})", ustatus));
    }
    let after = get_ram_stats().available_gb;
    Ok(round1(((after - before).max(0.0)) * 1024.0))
}

fn query_windows_service_state(name: &str) -> String {
    let Ok(out) = Command::new("sc")
        .args(["query", name])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return String::new();
    };
    if !out.status.success() {
        return String::new();
    }
    let text = win_ffi::oem_bytes_to_string(&out.stdout).to_uppercase();
    if text.contains("STOP_PENDING") {
        "STOP_PENDING".to_string()
    } else if text.contains("RUNNING") {
        "RUNNING".to_string()
    } else if text.contains("STOPPED") {
        "STOPPED".to_string()
    } else if text.contains("PAUSED") {
        "PAUSED".to_string()
    } else {
        String::new()
    }
}

fn query_zapret_active_strategy(svc_name: &str) -> String {
    if svc_name.is_empty() {
        return String::new();
    }
    let key = format!(r"HKLM\SYSTEM\CurrentControlSet\Services\{}", svc_name);
    let Ok(out) = Command::new("reg")
        .args(["query", &key, "/v", "zapret-discord-youtube"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return String::new();
    };
    if !out.status.success() {
        return String::new();
    }
    let text = win_ffi::oem_bytes_to_string(&out.stdout);
    for line in text.lines() {
        if let Some((_, rest)) = line.split_once("REG_SZ") {
            let val = rest.trim();
            if !val.is_empty() {
                return val.to_string();
            }
        }
    }
    String::new()
}

pub fn get_tools_status(
    whitelist_vec: &[String],
    zapret_path_cfg: &str,
    tgws_path_cfg: &str,
    force_probe: bool,
) -> ToolsStatus {
    let wl: HashSet<String> = whitelist_vec.iter().map(|s| s.to_lowercase()).collect();
    let procs = list_processes();
    let tcp_rows = get_tcp_connections_v4();

    let mut zapret = find_first_matching_proc(
        &procs,
        &tcp_rows,
        is_zapret_exe,
        &wl,
    );
    let (svc_name, svc_state) = detect_zapret_service();
    let zapret_active_strategy = query_zapret_active_strategy(&svc_name);
    zapret.service_status = svc_state.clone();
    if !zapret.running && svc_state == "RUNNING" {
        zapret.running = true;
        zapret.exe_name = format!("{} (служба)", svc_name);
    }
    if zapret.exe_name.is_empty() || !zapret.running {
        let cfg_z_exe = extract_exe_filename_lower(zapret_path_cfg);
        zapret.whitelisted = wl.contains("winws.exe")
            || wl.contains("winws2.exe")
            || cfg_z_exe.as_deref().map(|e| wl.contains(e)).unwrap_or(false);
    }

    let windivert_status = query_windivert_status();
    let layout_seed = if !zapret_path_cfg.trim().is_empty() {
        zapret_path_cfg
    } else {
        zapret.exe_path.as_str()
    };
    let (zapret_strategies, zapret_lists_dir, zapret_list_files) = discover_zapret_layout(layout_seed);
    let zapret_is_raw_exe = is_raw_winws_exe(zapret_path_cfg);

    let mut tgws = find_first_matching_proc(
        &procs,
        &tcp_rows,
        is_tgws_exe,
        &wl,
    );
    if tgws.exe_name.is_empty() || !tgws.running {
        let cfg_t_exe = extract_exe_filename_lower(tgws_path_cfg);
        tgws.whitelisted = wl.contains("tgwsproxy.exe")
            || wl.contains("tgwsproxy_windows.exe")
            || cfg_t_exe.as_deref().map(|e| wl.contains(e)).unwrap_or(false);
    }

    let tg_pids: HashSet<u32> = procs
        .iter()
        .filter(|p| p.name_lower == "telegram.exe")
        .map(|p| p.pid)
        .collect();
    let telegram_running = !tg_pids.is_empty();
    let mut telegram_proxy_port: Option<u16> = None;
    if telegram_running && !tgws.listening_ports.is_empty() {
        for row in &tcp_rows {
            if row.dwState == win_ffi::MIB_TCP_STATE_ESTAB && tg_pids.contains(&row.dwOwningPid) {
                let rip = std::net::Ipv4Addr::from(row.dwRemoteAddr.to_ne_bytes());
                let rport = u16::from_be((row.dwRemotePort & 0xFFFF) as u16);
                if rip.is_loopback() && tgws.listening_ports.contains(&rport) {
                    telegram_proxy_port = Some(rport);
                    break;
                }
            }
        }
    }
    let telegram_via_proxy = telegram_proxy_port.is_some();

    let mut atlas = find_first_matching_proc(
        &procs,
        &tcp_rows,
        |n| n == "atlas-network.exe" || n == "atlas.exe",
        &wl,
    );
    if atlas.exe_name.is_empty() {
        atlas.whitelisted = wl.contains("atlas-network.exe") || wl.contains("atlas.exe");
    }

    let mut dns_widget = find_first_matching_proc(
        &procs,
        &tcp_rows,
        |n| n == "dnstraywidget.exe",
        &wl,
    );
    if dns_widget.exe_name.is_empty() {
        dns_widget.whitelisted = wl.contains("dnstraywidget.exe");
    }

    let (youtube_check, discord_check) = get_cached_https_probes(force_probe);

    ToolsStatus {
        zapret,
        tgws,
        telegram_running,
        telegram_via_proxy,
        telegram_proxy_port,
        atlas,
        dns_widget,
        windivert_status,
        zapret_service_name: svc_name,
        zapret_active_strategy,
        zapret_strategies,
        zapret_is_raw_exe,
        zapret_lists_dir,
        zapret_list_files,
        youtube_ping_ms: youtube_check.latency_ms,
        discord_ping_ms: discord_check.latency_ms,
        youtube_check,
        discord_check,
    }
}

pub fn launch_external_tool(path_str: &str) -> Result<String, String> {
    let trimmed = path_str.trim();
    if trimmed.is_empty() {
        return Err("Путь к файлу не задан".to_string());
    }
    let path = Path::new(trimmed);
    if !path.exists() {
        return Err(format!("Файл не найден: {}", trimmed));
    }
    if is_raw_winws_exe(trimmed) {
        return Err("Нельзя запускать winws.exe / winws2.exe напрямую без аргументов — выберите .bat-стратегию в списке ниже".to_string());
    }
    let parent = path
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();

    if ext == "bat" || ext == "cmd" || ext == "lnk" {
        Command::new("cmd")
            .args([
                "/c",
                "start",
                "",
                "/D",
                &parent.to_string_lossy(),
                &path.to_string_lossy(),
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("Ошибка запуска: {}", e))?;
        return Ok("Запущено".to_string());
    }

    match Command::new(path).current_dir(&parent).spawn() {
        Ok(_) => Ok("Запущено".to_string()),
        Err(e) if e.raw_os_error() == Some(740) => {
            // Требуются права администратора — открываем через cmd start (покажет UAC)
            Command::new("cmd")
                .args([
                    "/c",
                    "start",
                    "",
                    "/D",
                    &parent.to_string_lossy(),
                    &path.to_string_lossy(),
                ])
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .map_err(|e2| format!("Ошибка запуска (UAC): {}", e2))?;
            Ok("Запрос запуска с правами администратора".to_string())
        }
        Err(e) => Err(format!("Ошибка запуска: {}", e)),
    }
}

fn tool_has_running_procs(tool: &str) -> bool {
    list_processes().into_iter().any(|p| match tool {
        "zapret" => is_zapret_exe(&p.name_lower),
        "tgws" => is_tgws_exe(&p.name_lower),
        _ => false,
    })
}

pub fn wait_tool_stopped(tool: &str, timeout_ms: u64) -> bool {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        let proc_alive = tool_has_running_procs(tool);
        let svc_busy = if tool == "zapret" {
            let (_, st) = detect_zapret_service();
            let wd = query_windivert_status();
            st == "RUNNING" || st == "STOP_PENDING" || wd == "STOP_PENDING"
        } else {
            false
        };
        if !proc_alive && !svc_busy {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(180));
    }
}

pub fn stop_external_tool(tool: &str) -> Result<String, String> {
    let mut stopped_any = false;
    let mut last_err = String::new();

    if tool == "zapret" {
        let (svc_name, svc_state) = detect_zapret_service();
        if !svc_name.is_empty() && (svc_state == "RUNNING" || svc_state == "PAUSED") {
            let out = Command::new("sc")
                .args(["stop", &svc_name])
                .creation_flags(CREATE_NO_WINDOW)
                .output();
            if let Ok(o) = out {
                if o.status.success() {
                    stopped_any = true;
                } else {
                    let stdout_msg = win_ffi::oem_bytes_to_string(&o.stdout).trim().to_string();
                    let stderr_msg = win_ffi::oem_bytes_to_string(&o.stderr).trim().to_string();
                    last_err = if !stderr_msg.is_empty() { stderr_msg } else { stdout_msg };
                }
            }
        }
    }

    let procs = list_processes();
    let targets: Vec<u32> = procs
        .into_iter()
        .filter(|p| match tool {
            "zapret" => is_zapret_exe(&p.name_lower),
            "tgws" => is_tgws_exe(&p.name_lower),
            _ => false,
        })
        .map(|p| p.pid)
        .collect();

    for pid in targets {
        let out = Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        match out {
            Ok(o) if o.status.success() => stopped_any = true,
            Ok(o) => {
                let msg = win_ffi::oem_bytes_to_string(&o.stderr).trim().to_string();
                if !msg.is_empty() {
                    last_err = msg;
                }
            }
            Err(e) => last_err = e.to_string(),
        }
    }

    if stopped_any {
        let fully_stopped = wait_tool_stopped(tool, if tool == "zapret" { 5000 } else { 3000 });
        if fully_stopped {
            Ok("Остановлено".to_string())
        } else {
            Ok("Сигнал остановки отправлен (служба/WinDivert ещё выгружается)".to_string())
        }
    } else if !last_err.is_empty() {
        Err(format!("Не удалось остановить (возможно нужны права администратора): {}", last_err))
    } else {
        Ok("Процесс не запущен".to_string())
    }
}

pub fn restart_external_tool(tool: &str, path_str: &str) -> Result<String, String> {
    if path_str.trim().is_empty() {
        return Err("Путь к файлу не задан".to_string());
    }
    if tool == "zapret" && is_raw_winws_exe(path_str) {
        return Err("Нельзя перезапустить голый winws.exe / winws2.exe — выберите .bat-стратегию".to_string());
    }
    let stop_res = stop_external_tool(tool);
    if let Err(err) = stop_res {
        return Err(format!("Не удалось остановить перед рестартом: {}", err));
    }
    let stopped = wait_tool_stopped(tool, if tool == "zapret" { 5000 } else { 3000 });
    if !stopped {
        return Err("Процесс или драйвер WinDivert не завершился за 5 секунд (нужны права администратора?)".to_string());
    }
    thread::sleep(Duration::from_millis(300));
    launch_external_tool(path_str)?;
    Ok("Перезапущено".to_string())
}

pub fn open_in_explorer(path_str: &str) -> Result<(), String> {
    let p = Path::new(path_str.trim());
    if !p.exists() {
        return Err("Путь не найден".to_string());
    }
    if p.is_file() {
        Command::new("explorer")
            .arg(format!("/select,{}", p.to_string_lossy()))
            .spawn()
            .map_err(|e| e.to_string())?;
    } else {
        Command::new("explorer")
            .arg(p)
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}
