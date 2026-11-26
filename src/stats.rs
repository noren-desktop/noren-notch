#![allow(unsafe_op_in_unsafe_fn)]

use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::core::w;
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_TABLE2};
use windows::Win32::NetworkManagement::Ndis::MediaConnectStateConnected;
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Performance::{
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW,
    PdhOpenQueryW, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY,
    PDH_MORE_DATA,
};
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::SystemInformation::{
    GetSystemInfo, GlobalMemoryStatusEx, MEMORYSTATUSEX, SYSTEM_INFO,
};
use windows::Win32::System::Threading::{
    GetProcessTimes, GetSystemTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

pub const WM_APP_STATS_UPDATED: u32 = WM_APP + 25;

pub const HIST_LEN: usize = 28;
const TOP_PROCESSES: usize = 6;
const DISK_REFRESH: Duration = Duration::from_secs(30);
const PDH_SUCCESS: u32 = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatsMode {
    Idle,
    Dashboard,
    System,
}

#[derive(Clone, Debug, Default)]
pub struct SystemStats {
    pub cpu_pct: f32,
    pub mem_used: u64,
    pub mem_total: u64,
    pub disk_used: u64,
    pub disk_total: u64,
    pub net_down_bps: u64,
    pub net_up_bps: u64,
    pub gpu_pct: Option<f32>,
}

#[derive(Clone, Debug)]
pub struct ProcEntry {
    pub name: String,
    pub cpu_pct: f32,
    pub mem_bytes: u64,
    pub count: u32,
}

#[derive(Clone, Debug)]
pub struct SysHistory {
    pub cpu: VecDeque<f32>,
    pub ram: VecDeque<f32>,
    pub gpu: VecDeque<f32>,
    pub down: VecDeque<f32>,
    pub up: VecDeque<f32>,
}

impl Default for SysHistory {
    fn default() -> Self {
        let zeros = || VecDeque::from(vec![0.0; HIST_LEN]);
        Self {
            cpu: zeros(),
            ram: zeros(),
            gpu: zeros(),
            down: zeros(),
            up: zeros(),
        }
    }
}

impl SysHistory {
    pub fn push(&mut self, s: &SystemStats) {
        let ram_pct = if s.mem_total > 0 {
            (s.mem_used as f64 / s.mem_total as f64 * 100.0) as f32
        } else {
            0.0
        };
        push_ring(&mut self.cpu, s.cpu_pct);
        push_ring(&mut self.ram, ram_pct);
        push_ring(&mut self.gpu, s.gpu_pct.unwrap_or(0.0));
        push_ring(&mut self.down, s.net_down_bps as f32);
        push_ring(&mut self.up, s.net_up_bps as f32);
    }
}

fn push_ring(q: &mut VecDeque<f32>, val: f32) {
    if q.len() >= HIST_LEN {
        q.pop_front();
    }
    q.push_back(val);
}

#[derive(Clone, Debug, Default)]
pub struct StatsBundle {
    pub stats: SystemStats,
    pub procs: Vec<ProcEntry>,
    pub history: SysHistory,
}

fn ft_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

struct HandleGuard(HANDLE);
impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct GpuProbe {
    query: PDH_HQUERY,
    counter: PDH_HCOUNTER,
    buffer: Vec<u64>,
    last_collect: Option<Instant>,
}

unsafe impl Send for GpuProbe {}

impl GpuProbe {
    unsafe fn new() -> Option<Self> {
        let mut query: PDH_HQUERY = std::mem::zeroed();
        if PdhOpenQueryW(None, 0, &mut query) != PDH_SUCCESS {
            return None;
        }
        let mut counter: PDH_HCOUNTER = std::mem::zeroed();
        if PdhAddEnglishCounterW(
            query,
            w!("\\GPU Engine(*)\\Utilization Percentage"),
            0,
            &mut counter,
        ) != PDH_SUCCESS
        {
            let _ = PdhCloseQuery(query);
            return None;
        }
        Some(Self {
            query,
            counter,
            buffer: Vec::new(),
            last_collect: None,
        })
    }

    unsafe fn read(&mut self) -> Option<f32> {
        let stale = self
            .last_collect
            .map_or(true, |t| t.elapsed() > Duration::from_secs(3));
        if PdhCollectQueryData(self.query) != PDH_SUCCESS {
            return None;
        }
        if stale {
            thread::sleep(Duration::from_millis(200));
            if PdhCollectQueryData(self.query) != PDH_SUCCESS {
                return None;
            }
        }
        self.last_collect = Some(Instant::now());

        let mut bytes: u32 = 0;
        let mut count: u32 = 0;
        let sized = PdhGetFormattedCounterArrayW(
            self.counter,
            PDH_FMT_DOUBLE,
            &mut bytes,
            &mut count,
            None,
        );
        if sized != PDH_MORE_DATA as u32 || bytes == 0 {
            return None;
        }

        let words = (bytes as usize).div_ceil(size_of::<u64>());
        self.buffer.resize(words, 0);

        let status = PdhGetFormattedCounterArrayW(
            self.counter,
            PDH_FMT_DOUBLE,
            &mut bytes,
            &mut count,
            Some(self.buffer.as_mut_ptr().cast()),
        );
        if status != PDH_SUCCESS {
            return None;
        }

        let items = std::slice::from_raw_parts(
            self.buffer.as_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>(),
            count as usize,
        );

        let mut sums: HashMap<(String, String), f64> = HashMap::new();
        for item in items {
            let cstatus = item.FmtValue.CStatus;
            if cstatus != 0 && cstatus != 1 {
                continue;
            }
            let Ok(name) = item.szName.to_string() else {
                continue;
            };
            let luid = name
                .split("_luid_")
                .nth(1)
                .and_then(|s| s.split("_phys_").next())
                .unwrap_or("")
                .to_string();
            let engine = name.rsplit("engtype_").next().unwrap_or("").to_string();
            *sums.entry((luid, engine)).or_insert(0.0) += item.FmtValue.Anonymous.doubleValue;
        }

        sums.values()
            .copied()
            .fold(None, |best: Option<f64>, v| {
                Some(best.map_or(v, |b| b.max(v)))
            })
            .map(|v| v.clamp(0.0, 100.0) as f32)
    }
}

impl Drop for GpuProbe {
    fn drop(&mut self) {
        unsafe {
            let _ = PdhCloseQuery(self.query);
        }
    }
}

fn read_memory() -> (u64, u64) {
    let mut mem = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    unsafe {
        if GlobalMemoryStatusEx(&mut mem).is_ok() {
            let total = mem.ullTotalPhys;
            let used = total.saturating_sub(mem.ullAvailPhys);
            return (used, total);
        }
    }
    (0, 0)
}

fn read_disk_c() -> (u64, u64) {
    let mut total: u64 = 0;
    let mut free: u64 = 0;
    unsafe {
        if GetDiskFreeSpaceExW(w!("C:\\"), None, Some(&mut total), Some(&mut free)).is_ok() {
            return (total.saturating_sub(free), total);
        }
    }
    (0, 0)
}

fn read_net_octets() -> Option<(u64, u64)> {
    unsafe {
        let mut table_ptr: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        if GetIfTable2(&mut table_ptr).is_err() || table_ptr.is_null() {
            return None;
        }
        let num = (*table_ptr).NumEntries as usize;
        let rows = std::slice::from_raw_parts((*table_ptr).Table.as_ptr(), num);
        let mut rx: u64 = 0;
        let mut tx: u64 = 0;
        for row in rows {
            // Skip software loopback (24) and disconnected interfaces.
            if row.Type == 24 || row.MediaConnectState != MediaConnectStateConnected {
                continue;
            }
            if row.InterfaceAndOperStatusFlags._bitfield & 0x01 == 0 {
                continue;
            }
            rx = rx.saturating_add(row.InOctets);
            tx = tx.saturating_add(row.OutOctets);
        }
        FreeMibTable(table_ptr.cast::<c_void>());
        Some((rx, tx))
    }
}

fn read_system_cpu(prev: &mut Option<(u64, u64)>) -> f32 {
    let (mut idle_ft, mut kernel_ft, mut user_ft) =
        (FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe {
        if GetSystemTimes(Some(&mut idle_ft), Some(&mut kernel_ft), Some(&mut user_ft)).is_err() {
            return 0.0;
        }
    }
    let idle = ft_to_u64(idle_ft);
    let total = ft_to_u64(kernel_ft).saturating_add(ft_to_u64(user_ft));
    let pct = if let Some((prev_idle, prev_total)) = *prev {
        let d_total = total.saturating_sub(prev_total);
        let d_idle = idle.saturating_sub(prev_idle);
        if d_total > 0 {
            ((d_total.saturating_sub(d_idle)) as f64 / d_total as f64 * 100.0).clamp(0.0, 100.0)
                as f32
        } else {
            0.0
        }
    } else {
        0.0
    };
    *prev = Some((idle, total));
    pct
}

fn logical_cpu_count() -> f64 {
    let mut info = SYSTEM_INFO::default();
    unsafe { GetSystemInfo(&mut info) };
    (info.dwNumberOfProcessors as f64).max(1.0)
}

fn read_top_processes(
    prev_proc_times: &mut HashMap<u32, u64>,
    prev_wall: &mut Option<Instant>,
    cpu_count: f64,
) -> Vec<ProcEntry> {
    let now = Instant::now();
    let elapsed_100ns = prev_wall
        .map(|t| now.duration_since(t).as_secs_f64() * 10_000_000.0)
        .unwrap_or(0.0);
    *prev_wall = Some(now);

    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return Vec::new();
    };
    let _snap_guard = HandleGuard(snap);

    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };

    let mut next_times: HashMap<u32, u64> = HashMap::new();
    // name -> (cpu_pct, mem_bytes, count)
    let mut grouped: HashMap<String, (f32, u64, u32)> = HashMap::new();

    unsafe {
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let pid = entry.th32ProcessID;
                if pid != 0 {
                    let end = entry
                        .szExeFile
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(entry.szExeFile.len());
                    let raw_name = String::from_utf16_lossy(&entry.szExeFile[..end]);
                    let display_name = raw_name
                        .strip_suffix(".exe")
                        .or_else(|| raw_name.strip_suffix(".EXE"))
                        .unwrap_or(&raw_name)
                        .to_string();

                    if !display_name.is_empty() {
                        if let Ok(proc_h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
                        {
                            let _proc_guard = HandleGuard(proc_h);
                            let (mut cr, mut ex, mut kt, mut ut) = (
                                FILETIME::default(),
                                FILETIME::default(),
                                FILETIME::default(),
                                FILETIME::default(),
                            );
                            let mut cpu_pct = 0.0f32;
                            if GetProcessTimes(proc_h, &mut cr, &mut ex, &mut kt, &mut ut).is_ok() {
                                let proc_time = ft_to_u64(kt).saturating_add(ft_to_u64(ut));
                                next_times.insert(pid, proc_time);
                                if elapsed_100ns > 100_000.0 {
                                    if let Some(&prev_t) = prev_proc_times.get(&pid) {
                                        let delta = proc_time.saturating_sub(prev_t) as f64;
                                        cpu_pct = ((delta / (elapsed_100ns * cpu_count)) * 100.0)
                                            .clamp(0.0, 100.0)
                                            as f32;
                                    }
                                }
                            }

                            let mut pmc = PROCESS_MEMORY_COUNTERS {
                                cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
                                ..Default::default()
                            };
                            let mem = if K32GetProcessMemoryInfo(
                                proc_h,
                                &mut pmc,
                                size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
                            )
                            .as_bool()
                            {
                                pmc.WorkingSetSize as u64
                            } else {
                                0
                            };

                            let acc = grouped.entry(display_name).or_insert((0.0, 0, 0));
                            acc.0 += cpu_pct;
                            acc.1 = acc.1.saturating_add(mem);
                            acc.2 += 1;
                        }
                    }
                }
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
    }

    *prev_proc_times = next_times;

    let mut list: Vec<ProcEntry> = grouped
        .into_iter()
        .map(|(name, (cpu_pct, mem_bytes, count))| ProcEntry {
            name,
            cpu_pct,
            mem_bytes,
            count,
        })
        .collect();

    list.sort_by(|a, b| {
        b.cpu_pct
            .total_cmp(&a.cpu_pct)
            .then_with(|| b.mem_bytes.cmp(&a.mem_bytes))
    });
    list.truncate(TOP_PROCESSES);
    list
}

pub struct StatsService {
    bundle: Arc<Mutex<StatsBundle>>,
    mode: Arc<(Mutex<StatsMode>, Condvar)>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl StatsService {
    pub fn start(hwnd_raw: isize) -> Self {
        let bundle = Arc::new(Mutex::new(StatsBundle::default()));
        let mode = Arc::new((Mutex::new(StatsMode::Idle), Condvar::new()));
        let stop = Arc::new(AtomicBool::new(false));

        let bundle_bg = Arc::clone(&bundle);
        let mode_bg = Arc::clone(&mode);
        let stop_bg = Arc::clone(&stop);

        let worker = thread::spawn(move || {
            let cpu_count = logical_cpu_count();
            let mut prev_sys_cpu: Option<(u64, u64)> = None;
            let mut prev_net: Option<(u64, u64, Instant)> = None;
            let mut disk_cache: (u64, u64) = (0, 0);
            let mut disk_at: Option<Instant> = None;
            let mut gpu_probe: Option<GpuProbe> = None;
            let mut proc_times: HashMap<u32, u64> = HashMap::new();
            let mut proc_wall: Option<Instant> = None;

            // Warm up initial CPU/net samples.
            let _ = read_system_cpu(&mut prev_sys_cpu);
            if let Some((rx, tx)) = read_net_octets() {
                prev_net = Some((rx, tx, Instant::now()));
            }

            while !stop_bg.load(Ordering::Acquire) {
                let current_mode = {
                    let (lock, cvar) = &*mode_bg;
                    let mut guard = lock.lock().unwrap();
                    while !stop_bg.load(Ordering::Acquire) && *guard == StatsMode::Idle {
                        guard = cvar.wait(guard).unwrap();
                    }
                    if stop_bg.load(Ordering::Acquire) {
                        break;
                    }
                    *guard
                };

                let cpu_pct = read_system_cpu(&mut prev_sys_cpu);
                let (mem_used, mem_total) = read_memory();
                if disk_at.map_or(true, |t| t.elapsed() >= DISK_REFRESH) {
                    disk_cache = read_disk_c();
                    disk_at = Some(Instant::now());
                }

                let (net_down_bps, net_up_bps) = match read_net_octets() {
                    Some((rx, tx)) => {
                        let now = Instant::now();
                        let rates = if let Some((prx, ptx, pat)) = prev_net {
                            let secs = now.duration_since(pat).as_secs_f64();
                            if (0.2..=3.0).contains(&secs) {
                                (
                                    (rx.saturating_sub(prx) as f64 / secs) as u64,
                                    (tx.saturating_sub(ptx) as f64 / secs) as u64,
                                )
                            } else {
                                (0, 0)
                            }
                        } else {
                            (0, 0)
                        };
                        prev_net = Some((rx, tx, now));
                        rates
                    }
                    None => (0, 0),
                };

                if gpu_probe.is_none() {
                    gpu_probe = unsafe { GpuProbe::new() };
                }
                let gpu_pct = gpu_probe.as_mut().and_then(|p| unsafe { p.read() });

                let procs = if current_mode == StatsMode::System {
                    read_top_processes(&mut proc_times, &mut proc_wall, cpu_count)
                } else {
                    proc_times.clear();
                    proc_wall = None;
                    Vec::new()
                };

                let stats = SystemStats {
                    cpu_pct,
                    mem_used,
                    mem_total,
                    disk_used: disk_cache.0,
                    disk_total: disk_cache.1,
                    net_down_bps,
                    net_up_bps,
                    gpu_pct,
                };

                if let Ok(mut g) = bundle_bg.lock() {
                    g.history.push(&stats);
                    g.stats = stats;
                    if current_mode == StatsMode::System {
                        g.procs = procs;
                    }
                }

                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(hwnd_raw as *mut c_void)),
                        WM_APP_STATS_UPDATED,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }

                let (lock, cvar) = &*mode_bg;
                if let Ok(guard) = lock.lock() {
                    if *guard != StatsMode::Idle {
                        let _ = cvar.wait_timeout(guard, Duration::from_secs(1));
                    }
                }
            }
        });

        Self {
            bundle,
            mode,
            stop,
            worker: Some(worker),
        }
    }

    pub fn set_mode(&self, next: StatsMode) {
        let (lock, cvar) = &*self.mode;
        if let Ok(mut g) = lock.lock() {
            if *g != next {
                *g = next;
                cvar.notify_all();
            }
        }
    }

    pub fn snapshot(&self) -> StatsBundle {
        self.bundle.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        let (_, cvar) = &*self.mode;
        cvar.notify_all();
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}

impl Drop for StatsService {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_and_history_ring_work() {
        let (used, total) = read_memory();
        assert!(total > 0);
        assert!(used <= total);

        let mut hist = SysHistory::default();
        assert_eq!(hist.cpu.len(), HIST_LEN);
        hist.push(&SystemStats {
            cpu_pct: 42.5,
            mem_used: 400,
            mem_total: 1000,
            gpu_pct: Some(18.0),
            net_down_bps: 1024,
            net_up_bps: 512,
            ..Default::default()
        });
        assert_eq!(hist.cpu.len(), HIST_LEN);
        assert_eq!(*hist.cpu.back().unwrap(), 42.5);
        assert_eq!(*hist.ram.back().unwrap(), 40.0);
        assert_eq!(*hist.gpu.back().unwrap(), 18.0);
    }
}
