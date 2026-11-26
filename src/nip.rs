use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use noren_sdk::protocol::{
    CAP_LAUNCHER_ACTIONS, CAP_LAYOUT_RESERVED_AREA, CAP_OSD_WORKSPACE, CAP_SETTINGS_SCHEMA,
    CAP_TRAY_ACTIONS, CAP_WORKSPACE_STATE,
};
use noren_sdk::storage::install_manifest;
use noren_sdk::tray::{TrayConfig, TrayMenuItem, TrayModulePayload, TrayService};
use noren_sdk::{NipEvent, NipNode, NodeConfig, SdkError};
use serde_json::{json, Value};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use crate::config::{autostart_enabled, build_notch_manifest};

pub const WM_APP_NIP_EVENT: u32 = WM_APP + 10;
pub const WM_APP_TRAY_ACTION: u32 = WM_APP + 11;
pub const WM_APP_QUIT: u32 = WM_APP + 12;

pub const TRAY_ACT_DASHBOARD: usize = 1;
pub const TRAY_ACT_MEDIA: usize = 2;
pub const TRAY_ACT_STATS: usize = 3;
pub const TRAY_ACT_AUTOSTART: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkspaceOsdPayload {
    pub active: usize,
    pub active_1based: usize,
    pub total: usize,
    pub dots: bool,
}

impl WorkspaceOsdPayload {
    pub fn from_json(v: &Value) -> Self {
        let active = v.get("active").and_then(Value::as_u64).unwrap_or(0) as usize;
        let active_1based = v
            .get("active_1based")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(active + 1);
        let total = v
            .get("total")
            .and_then(Value::as_u64)
            .map(|n| (n as usize).max(1))
            .unwrap_or(1);
        let dots = v.get("dots").and_then(Value::as_bool).unwrap_or(true);
        Self {
            active,
            active_1based,
            total,
            dots,
        }
    }
}

pub fn launcher_actions_payload() -> Value {
    json!({
        "module": "notch",
        "actions": [
            {
                "id": "dashboard",
                "label": "Notch Dashboard",
                "description": "Open Notch on the Dashboard tab",
                "cap": CAP_LAUNCHER_ACTIONS,
                "cmd": "dashboard"
            },
            {
                "id": "media",
                "label": "Notch Media & Lyrics",
                "description": "Open Notch on the Media tab",
                "cap": CAP_LAUNCHER_ACTIONS,
                "cmd": "media"
            },
            {
                "id": "stats",
                "label": "Notch System Stats",
                "description": "Open Notch on the System tab",
                "cap": CAP_LAUNCHER_ACTIONS,
                "cmd": "stats"
            }
        ]
    })
}

pub fn build_notch_tray_payload() -> TrayModulePayload {
    TrayModulePayload {
        module: "notch".to_string(),
        title: "Notch".to_string(),
        paused: false,
        items: vec![
            TrayMenuItem {
                id: "dashboard".to_string(),
                label: "Open Dashboard".to_string(),
                checked: false,
                enabled: true,
                separator_before: false,
                open_path: None,
            },
            TrayMenuItem {
                id: "media".to_string(),
                label: "Open Media & Lyrics".to_string(),
                checked: false,
                enabled: true,
                separator_before: false,
                open_path: None,
            },
            TrayMenuItem {
                id: "stats".to_string(),
                label: "Open System Stats".to_string(),
                checked: false,
                enabled: true,
                separator_before: false,
                open_path: None,
            },
            TrayMenuItem {
                id: "autostart".to_string(),
                label: "Run at login".to_string(),
                checked: autostart_enabled(),
                enabled: true,
                separator_before: true,
                open_path: None,
            },
        ],
    }
}

pub struct NotchNipRuntime {
    node: Arc<NipNode>,
    tray: TrayService,
    queue: Arc<Mutex<VecDeque<NipEvent>>>,
    stop: Arc<AtomicBool>,
    forwarder: Option<JoinHandle<()>>,
}

impl NotchNipRuntime {
    pub fn start(hwnd_raw: isize) -> Result<Self, SdkError> {
        let manifest = build_notch_manifest();
        if let Err(e) = install_manifest(&manifest) {
            eprintln!("noren-notch: failed to install manifest: {e}");
        }

        let tray_payload = build_notch_tray_payload();
        let mut initial_state = HashMap::new();
        initial_state.insert(CAP_OSD_WORKSPACE.to_string(), json!({ "enabled": true }));
        initial_state.insert(
            CAP_LAUNCHER_ACTIONS.to_string(),
            launcher_actions_payload(),
        );
        initial_state.insert(
            CAP_SETTINGS_SCHEMA.to_string(),
            serde_json::to_value(&manifest).unwrap_or(Value::Null),
        );
        initial_state.insert(
            CAP_TRAY_ACTIONS.to_string(),
            serde_json::to_value(&tray_payload).unwrap_or(Value::Null),
        );

        let (node, rx) = NipNode::start(NodeConfig {
            module: "notch".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            provides: vec![
                CAP_OSD_WORKSPACE.to_string(),
                CAP_LAUNCHER_ACTIONS.to_string(),
                CAP_SETTINGS_SCHEMA.to_string(),
                CAP_TRAY_ACTIONS.to_string(),
            ],
            wants: vec![
                CAP_WORKSPACE_STATE.to_string(),
                CAP_LAYOUT_RESERVED_AREA.to_string(),
                CAP_TRAY_ACTIONS.to_string(),
            ],
            allowlist: None,
            initial_state,
        })?;
        let node = Arc::new(node);

        let tray = TrayService::start(TrayConfig {
            module: "notch".to_string(),
            tooltip: "noren-notch".to_string(),
            initial_payload: tray_payload,
            node: Some(Arc::clone(&node)),
            on_local_action: Arc::new(move |id| {
                let code = match id {
                    "dashboard" => TRAY_ACT_DASHBOARD,
                    "media" => TRAY_ACT_MEDIA,
                    "stats" => TRAY_ACT_STATS,
                    "autostart" => TRAY_ACT_AUTOSTART,
                    _ => return,
                };
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(hwnd_raw as *mut c_void)),
                        WM_APP_TRAY_ACTION,
                        WPARAM(code),
                        LPARAM(0),
                    );
                }
            }),
            on_local_quit: Arc::new(move || unsafe {
                let _ = PostMessageW(
                    Some(HWND(hwnd_raw as *mut c_void)),
                    WM_APP_QUIT,
                    WPARAM(0),
                    LPARAM(0),
                );
            }),
            on_open_settings: Some(Arc::new(|tab| {
                let _ = noren_sdk::control_center::open_control_center(tab.or(Some("notch")));
            })),
            headless: false,
        })?;

        let queue = Arc::new(Mutex::new(VecDeque::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let q_bg = Arc::clone(&queue);
        let stop_bg = Arc::clone(&stop);

        let forwarder = thread::spawn(move || {
            while !stop_bg.load(Ordering::Acquire) {
                match rx.recv_timeout(Duration::from_millis(120)) {
                    Ok(ev) => {
                        if let Ok(mut guard) = q_bg.lock() {
                            guard.push_back(ev);
                        }
                        unsafe {
                            let _ = PostMessageW(
                                Some(HWND(hwnd_raw as *mut c_void)),
                                WM_APP_NIP_EVENT,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        });

        Ok(Self {
            node,
            tray,
            queue,
            stop,
            forwarder: Some(forwarder),
        })
    }

    pub fn drain_events(&self) -> Vec<NipEvent> {
        self.queue
            .lock()
            .map(|mut g| g.drain(..).collect())
            .unwrap_or_default()
    }

    pub fn sync_tray_state(&self) {
        self.tray.update_local_payload(build_notch_tray_payload());
    }

    pub fn notify_tray_topology(&self) {
        self.tray.notify_topology_changed();
    }

    pub fn handle_tray_yield(&self, peer_module: &str) -> bool {
        let peer_elevated = self
            .node
            .peers()
            .into_iter()
            .find(|p| p.module == peer_module)
            .is_some_and(|p| p.elevated);
        self.tray.request_yield(peer_elevated)
    }

    pub fn reserved_top_px(&self) -> i32 {
        let mut max_top = 0i32;
        for peer in self.node.providers_of(CAP_LAYOUT_RESERVED_AREA) {
            if let Some(val) = self.node.latest_state(&peer, CAP_LAYOUT_RESERVED_AREA) {
                let top = val
                    .get("top")
                    .or_else(|| val.get("top_px"))
                    .and_then(Value::as_i64)
                    .unwrap_or(0)
                    .clamp(0, 400) as i32;
                max_top = max_top.max(top);
            }
        }
        max_top
    }

    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.tray.shutdown();
        self.node.shutdown();
        if let Some(handle) = self.forwarder.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for NotchNipRuntime {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn wait_until(timeout: Duration, mut cond: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if cond() {
            return true;
        }
        thread::sleep(Duration::from_millis(25));
    }
    cond()
}

/// Automated Phase 4 NIP integration self-test (`--nip-self-test`).
pub fn run_nip_self_test() -> Result<(), String> {
    struct EnvGuard {
        dir: std::path::PathBuf,
    }
    impl Drop for EnvGuard {
        fn drop(&mut self) {
            std::env::remove_var("NOREN_CONFIG_DIR");
            std::env::remove_var("NOREN_PIPE_PREFIX");
            std::env::remove_var("NOREN_TRAY_HEADLESS");
            std::env::remove_var("NOREN_SIMULATE_ELEVATED");
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    let pid = std::process::id();
    let dir = std::env::temp_dir().join(format!("noren_notch_selftest_{pid}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("create temp dir failed: {e}"))?;
    let _guard = EnvGuard { dir: dir.clone() };

    let prefix = format!("noren_notch_test_{pid}.");
    std::env::set_var("NOREN_CONFIG_DIR", &dir);
    std::env::set_var("NOREN_PIPE_PREFIX", &prefix);
    std::env::set_var("NOREN_TRAY_HEADLESS", "1");

    let manifest = build_notch_manifest();
    install_manifest(&manifest).map_err(|e| format!("install_manifest failed: {e}"))?;
    let loaded = noren_sdk::storage::load_installed_manifests();
    if !loaded.iter().any(|m| m.id == "notch") {
        return Err("notch manifest missing after install".into());
    }
    println!("NOTCH_NIP_TEST_MANIFEST=PASS");

    // 1. Simulated elevated WM node (wants osd.workspace, provides workspace.state + tray.actions).
    std::env::set_var("NOREN_SIMULATE_ELEVATED", "1");
    let mut wm_init = HashMap::new();
    wm_init.insert(
        CAP_WORKSPACE_STATE.to_string(),
        json!({ "active": 0, "count": 3, "paused": false }),
    );
    wm_init.insert(
        CAP_TRAY_ACTIONS.to_string(),
        json!({
            "module": "wm",
            "title": "Window Manager",
            "paused": false,
            "items": [{ "id": "pause", "label": "Pause", "checked": false, "enabled": true, "separator_before": false }]
        }),
    );
    let (wm_node, wm_rx) = NipNode::start(NodeConfig {
        module: "wm".to_string(),
        version: "0.1.0".to_string(),
        provides: vec![
            CAP_WORKSPACE_STATE.to_string(),
            CAP_TRAY_ACTIONS.to_string(),
        ],
        wants: vec![CAP_OSD_WORKSPACE.to_string(), CAP_TRAY_ACTIONS.to_string()],
        allowlist: Some(vec!["tray.yield".to_string()]),
        initial_state: wm_init,
    })
    .map_err(|e| format!("wm node start failed: {e}"))?;
    let wm_node = Arc::new(wm_node);
    std::env::remove_var("NOREN_SIMULATE_ELEVATED");

    let wm_tray = TrayService::start(TrayConfig {
        module: "wm".to_string(),
        tooltip: "noren-wm".to_string(),
        initial_payload: TrayModulePayload {
            module: "wm".to_string(),
            title: "Window Manager".to_string(),
            paused: false,
            items: vec![],
        },
        node: Some(Arc::clone(&wm_node)),
        on_local_action: Arc::new(|_| {}),
        on_local_quit: Arc::new(|| {}),
        on_open_settings: None,
        headless: true,
    })
    .map_err(|e| format!("wm_tray start failed: {e}"))?;

    // 2. Standard-level notch node + tray.
    let notch_tray_payload = build_notch_tray_payload();
    let mut notch_init = HashMap::new();
    notch_init.insert(CAP_OSD_WORKSPACE.to_string(), json!({ "enabled": true }));
    notch_init.insert(
        CAP_LAUNCHER_ACTIONS.to_string(),
        launcher_actions_payload(),
    );
    notch_init.insert(
        CAP_SETTINGS_SCHEMA.to_string(),
        serde_json::to_value(&manifest).unwrap(),
    );
    notch_init.insert(
        CAP_TRAY_ACTIONS.to_string(),
        serde_json::to_value(&notch_tray_payload).unwrap(),
    );

    let (notch_node, notch_rx) = NipNode::start(NodeConfig {
        module: "notch".to_string(),
        version: "0.1.0".to_string(),
        provides: vec![
            CAP_OSD_WORKSPACE.to_string(),
            CAP_LAUNCHER_ACTIONS.to_string(),
            CAP_SETTINGS_SCHEMA.to_string(),
            CAP_TRAY_ACTIONS.to_string(),
        ],
        wants: vec![
            CAP_WORKSPACE_STATE.to_string(),
            CAP_LAYOUT_RESERVED_AREA.to_string(),
            CAP_TRAY_ACTIONS.to_string(),
        ],
        allowlist: None,
        initial_state: notch_init,
    })
    .map_err(|e| format!("notch node start failed: {e}"))?;
    let notch_node = Arc::new(notch_node);

    let notch_tray = TrayService::start(TrayConfig {
        module: "notch".to_string(),
        tooltip: "noren-notch".to_string(),
        initial_payload: notch_tray_payload,
        node: Some(Arc::clone(&notch_node)),
        on_local_action: Arc::new(|_| {}),
        on_local_quit: Arc::new(|| {}),
        on_open_settings: None,
        headless: true,
    })
    .map_err(|e| format!("notch_tray start failed: {e}"))?;

    // 3. Simulated launcher node (wants launcher.actions).
    let (launcher_node, launcher_rx) = NipNode::start(NodeConfig {
        module: "launcher".to_string(),
        version: "0.1.0".to_string(),
        provides: vec![],
        wants: vec![CAP_LAUNCHER_ACTIONS.to_string()],
        allowlist: None,
        initial_state: HashMap::new(),
    })
    .map_err(|e| format!("launcher node start failed: {e}"))?;
    let launcher_node = Arc::new(launcher_node);

    let wm_stop = Arc::new(AtomicBool::new(false));
    let wm_stop_bg = Arc::clone(&wm_stop);
    let wm_node_bg = Arc::clone(&wm_node);
    let wm_tray_bg = Arc::new(wm_tray);
    let wm_tray_thread = Arc::clone(&wm_tray_bg);
    let wm_loop = thread::spawn(move || {
        while !wm_stop_bg.load(Ordering::Acquire) {
            match wm_rx.recv_timeout(Duration::from_millis(40)) {
                Ok(NipEvent::PeerConnected(_) | NipEvent::PeerDisconnected { .. }) => {
                    wm_tray_thread.notify_topology_changed();
                }
                Ok(NipEvent::Command {
                    from, name, reply, ..
                }) if name == "tray.yield" => {
                    let peer_elev = wm_node_bg
                        .peers()
                        .into_iter()
                        .find(|p| p.module == from)
                        .is_some_and(|p| p.elevated);
                    let yielded = wm_tray_thread.request_yield(peer_elev);
                    let _ = reply.ok(json!({ "yielded": yielded }));
                }
                Ok(_) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });

    let osd_received = Arc::new(Mutex::new(None::<WorkspaceOsdPayload>));
    let osd_bg = Arc::clone(&osd_received);
    let media_cmd_received = Arc::new(AtomicBool::new(false));
    let media_cmd_bg = Arc::clone(&media_cmd_received);
    let notch_stop = Arc::new(AtomicBool::new(false));
    let notch_stop_bg = Arc::clone(&notch_stop);
    let notch_loop = thread::spawn(move || {
        while !notch_stop_bg.load(Ordering::Acquire) {
            match notch_rx.recv_timeout(Duration::from_millis(40)) {
                Ok(NipEvent::EventReceived {
                    cap, name, data, ..
                }) if cap.as_deref() == Some(CAP_OSD_WORKSPACE)
                    && name == "workspace.switch" =>
                {
                    if let Ok(mut g) = osd_bg.lock() {
                        *g = Some(WorkspaceOsdPayload::from_json(&data));
                    }
                }
                Ok(NipEvent::Command { name, reply, .. }) => match name.as_str() {
                    "dashboard" | "media" | "stats" => {
                        if name == "media" {
                            media_cmd_bg.store(true, Ordering::Release);
                        }
                        let _ = reply.ok(json!({ "tab": name }));
                    }
                    other => {
                        let _ = reply.err(format!("unexpected cmd {other}"));
                    }
                },
                Ok(_) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });

    let ready = wait_until(Duration::from_secs(5), || {
        while launcher_rx.try_recv().is_ok() {}
        wm_node.has_capability(CAP_OSD_WORKSPACE)
            && launcher_node
                .latest_state("notch", CAP_LAUNCHER_ACTIONS)
                .is_some()
            && notch_tray.is_host()
    });
    if !ready {
        wm_stop.store(true, Ordering::Release);
        notch_stop.store(true, Ordering::Release);
        let _ = wm_loop.join();
        let _ = notch_loop.join();
        return Err("notch/wm/launcher discovery or tray host election timed out".into());
    }
    println!("NOTCH_NIP_TEST_DISCOVERY_AND_TRAY_HOST=PASS");

    // Verify WM -> Notch workspace.switch OSD event.
    wm_node
        .emit_event(
            Some("notch"),
            Some(CAP_OSD_WORKSPACE),
            "workspace.switch",
            json!({ "active": 1, "active_1based": 2, "total": 4, "dots": true }),
        )
        .map_err(|e| format!("emit workspace.switch failed: {e}"))?;

    let got_osd = wait_until(Duration::from_secs(3), || {
        osd_received
            .lock()
            .ok()
            .and_then(|g| *g)
            .is_some_and(|p| p.active_1based == 2 && p.total == 4 && p.dots)
    });
    if !got_osd {
        wm_stop.store(true, Ordering::Release);
        notch_stop.store(true, Ordering::Release);
        let _ = wm_loop.join();
        let _ = notch_loop.join();
        return Err("notch did not receive workspace.switch OSD payload".into());
    }
    println!("NOTCH_NIP_TEST_WORKSPACE_OSD=PASS");

    // Verify Launcher -> Notch >media command.
    let reply = launcher_node
        .send_cmd(
            "notch",
            CAP_LAUNCHER_ACTIONS,
            "media",
            Value::Null,
            Duration::from_secs(2),
        )
        .map_err(|e| format!("send_cmd media failed: {e}"))?;
    if !media_cmd_received.load(Ordering::Acquire)
        || reply.get("tab").and_then(Value::as_str) != Some("media")
    {
        wm_stop.store(true, Ordering::Release);
        notch_stop.store(true, Ordering::Release);
        let _ = wm_loop.join();
        let _ = notch_loop.join();
        return Err("notch did not handle launcher >media action".into());
    }
    println!("NOTCH_NIP_TEST_LAUNCHER_ACTIONS=PASS");

    // Verify Tray failover when notch shuts down.
    notch_tray.shutdown();
    notch_node.shutdown();
    let wm_took_over = wait_until(Duration::from_secs(4), || wm_tray_bg.is_host());
    if !wm_took_over {
        wm_stop.store(true, Ordering::Release);
        notch_stop.store(true, Ordering::Release);
        let _ = wm_loop.join();
        let _ = notch_loop.join();
        return Err("wm tray did not fail over after notch exited".into());
    }
    println!("NOTCH_NIP_TEST_TRAY_FAILOVER=PASS");

    wm_stop.store(true, Ordering::Release);
    notch_stop.store(true, Ordering::Release);
    let _ = wm_loop.join();
    let _ = notch_loop.join();
    launcher_node.shutdown();
    wm_node.shutdown();
    println!("NOTCH_NIP_SELF_TEST=PASS");
    Ok(())
}
