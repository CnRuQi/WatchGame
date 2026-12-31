use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{unbounded, Receiver, Sender};
use wg_core::config::AppConfig;
use wg_core::handle::open_process_wait_handle;
use wg_core::ipc::{IpcRequest, IpcResponse};
use wg_core::model::{
    CacheSummary, ExportFormat, MetricsSnapshot, ProcessEntry, SessionDetail, SessionSummary,
    StorageStats, UpdateStateSnapshot, UpdateStatus,
};
use windows::Win32::Foundation::WAIT_OBJECT_0;
use windows::Win32::System::Threading::WaitForSingleObject;

use crate::ipc_server;

#[derive(Debug)]
pub enum UiCmd {
    FetchConfig,
    SaveConfig(Box<AppConfig>),
    SaveConfigQuiet(Box<AppConfig>),
    SetOverlayPreview(bool),
    SetOverlayVisible(bool),
    SetOverlayLocked(bool),
    ResetFpsLows,
    SetProcessScanActive(bool),
    SetStatsPolling(bool),
    SetUpdatePolling(bool),
    RefreshProcesses,
    RefreshSessions,
    LoadSessionDetail(i64),
    DeleteSession(i64),
    ExportSession {
        session_id: i64,
        format: ExportFormat,
        output_path: String,
    },
    StartMockSession(String),
    StopMockSession,
    RefreshStorageStats,
    RequestElevateRestart,
    GetUpdateState,
    CheckForUpdates,
    DownloadUpdate,
    CancelUpdateDownload,
    ApplyDownloadedUpdate,
    PinTargetProcess {
        pid: u32,
        exe_name: String,
        exe_path: Option<String>,
    },
    UnpinTargetProcess,
    RefreshCacheSummary,
    CleanupCache {
        clear_logs: bool,
        vacuum_db: bool,
        clear_history: bool,
        prune_keep_latest: Option<u32>,
    },
    ShutdownDaemon,
}

#[derive(Debug, Default, Clone)]
pub struct UiSharedState {
    pub connected: bool,
    pub last_error: Option<String>,
    pub snapshot: MetricsSnapshot,
    pub config: Option<AppConfig>,
    pub sessions: Vec<SessionSummary>,
    pub selected_detail: Option<SessionDetail>,
    pub top_processes: Vec<ProcessEntry>,
    pub storage_stats: Option<StorageStats>,
    pub cache_summary: Option<CacheSummary>,
    pub last_cleanup_msg: Option<String>,
    pub available_fonts: Vec<String>,
    pub connected_monitors: Vec<String>,
    pub update_state: Option<UpdateStateSnapshot>,
    pub toast: Option<(String, bool, Instant)>,
    pub config_dirty_sync: bool,
}

pub struct UiIpcClient {
    cmd_tx: Sender<UiCmd>,
    state: Arc<Mutex<UiSharedState>>,
    stop: Arc<AtomicBool>,
    daemon_exited: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl UiIpcClient {
    pub fn spawn(daemon_pid: Option<u32>, ctx: eframe::egui::Context) -> Self {
        let (cmd_tx, cmd_rx) = unbounded::<UiCmd>();
        let initial_state = UiSharedState {
            available_fonts: wg_overlay::list_available_hud_fonts(),
            connected_monitors: wg_overlay::list_connected_monitors(),
            ..Default::default()
        };
        let state = Arc::new(Mutex::new(initial_state));
        let stop = Arc::new(AtomicBool::new(false));
        let daemon_exited = Arc::new(AtomicBool::new(false));

        let state_bg = Arc::clone(&state);
        let stop_bg = Arc::clone(&stop);
        let exited_bg = Arc::clone(&daemon_exited);

        let worker = thread::Builder::new()
            .name("wg-ui-ipc".to_string())
            .spawn(move || {
                ipc_worker_loop(daemon_pid, cmd_rx, state_bg, stop_bg, exited_bg, ctx);
            })
            .ok();

        let client = Self {
            cmd_tx,
            state,
            stop,
            daemon_exited,
            worker,
        };
        client.send(UiCmd::FetchConfig);
        client.send(UiCmd::RefreshSessions);
        client.send(UiCmd::GetUpdateState);
        client.send(UiCmd::RefreshCacheSummary);
        client
    }

    pub fn send(&self, cmd: UiCmd) {
        let _ = self.cmd_tx.send(cmd);
    }

    pub fn snapshot_state(&self) -> UiSharedState {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn clear_config_sync_flag(&self) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .config_dirty_sync = false;
    }

    pub fn has_daemon_exited(&self) -> bool {
        self.daemon_exited.load(Ordering::Acquire)
    }

    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
        let _ = ipc_server::send_request(&IpcRequest::SetOverlayPreview(false), 300);
        let _ = ipc_server::send_request(&IpcRequest::SetStatsPolling(false), 300);
        let _ = ipc_server::send_request(&IpcRequest::SetProcessScanActive(false), 300);
    }
}

impl Drop for UiIpcClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn set_toast(state: &Arc<Mutex<UiSharedState>>, msg: impl Into<String>, is_err: bool) {
    let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
    s.toast = Some((msg.into(), is_err, Instant::now()));
}

fn is_update_busy(snap: Option<&UpdateStateSnapshot>) -> bool {
    matches!(
        snap.map(|s| &s.status),
        Some(UpdateStatus::Checking | UpdateStatus::Downloading { .. } | UpdateStatus::Applying)
    )
}

fn store_update_state(state: &Arc<Mutex<UiSharedState>>, snap: UpdateStateSnapshot) -> bool {
    let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
    let changed = s.update_state.as_ref() != Some(&snap);
    s.update_state = Some(snap);
    s.connected = true;
    changed
}

fn ipc_worker_loop(
    daemon_pid: Option<u32>,
    cmd_rx: Receiver<UiCmd>,
    state: Arc<Mutex<UiSharedState>>,
    stop: Arc<AtomicBool>,
    daemon_exited: Arc<AtomicBool>,
    egui_ctx: eframe::egui::Context,
) {
    let daemon_handle = daemon_pid.and_then(|pid| open_process_wait_handle(pid).ok());
    let mut last_snap_poll = Instant::now() - Duration::from_secs(5);
    let mut last_proc_poll = Instant::now() - Duration::from_secs(5);
    let mut last_stats_poll = Instant::now() - Duration::from_secs(10);
    let mut last_update_poll = Instant::now() - Duration::from_secs(5);
    let mut proc_scan_active = false;
    let mut stats_poll_active = false;
    let mut update_poll_active = false;
    let mut update_busy = false;

    while !stop.load(Ordering::Acquire) {
        if let Some(ref handle) = daemon_handle {
            let rc = unsafe { WaitForSingleObject(handle.as_win32(), 0) };
            if rc == WAIT_OBJECT_0 {
                daemon_exited.store(true, Ordering::Release);
                egui_ctx.request_repaint();
                break;
            }
        }

        let mut dirty = false;
        while let Ok(cmd) = cmd_rx.try_recv() {
            dirty = true;
            match cmd {
                UiCmd::FetchConfig => {
                    if let Ok(IpcResponse::Config(cfg)) =
                        ipc_server::send_request(&IpcRequest::GetConfig, 1500)
                    {
                        let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
                        s.config = Some(cfg);
                        s.config_dirty_sync = true;
                        s.connected = true;
                    }
                }
                UiCmd::SaveConfig(cfg) => {
                    match ipc_server::send_request(&IpcRequest::UpdateConfig(*cfg), 2000) {
                        Ok(IpcResponse::Config(saved)) => {
                            {
                                let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
                                s.config = Some(saved);
                                s.config_dirty_sync = true;
                                s.connected = true;
                            }
                            set_toast(&state, "配置已保存并即时应用", false);
                        }
                        Ok(IpcResponse::Error(err)) => {
                            set_toast(&state, format!("保存失败: {err}"), true)
                        }
                        Err(err) => set_toast(&state, err, true),
                        _ => {}
                    }
                }
                UiCmd::SaveConfigQuiet(cfg) => {
                    match ipc_server::send_request(&IpcRequest::UpdateConfig(*cfg), 2000) {
                        Ok(IpcResponse::Config(saved)) => {
                            let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
                            s.config = Some(saved);
                            s.connected = true;
                        }
                        Ok(IpcResponse::Error(err)) => {
                            set_toast(&state, format!("保存失败: {err}"), true)
                        }
                        Err(err) => set_toast(&state, err, true),
                        _ => {}
                    }
                }
                UiCmd::SetOverlayPreview(on) => {
                    match ipc_server::send_request(&IpcRequest::SetOverlayPreview(on), 1500) {
                        Ok(IpcResponse::Ack) => {
                            let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
                            if let Some(ref mut c) = s.config {
                                c.overlay.preview_mode = on;
                            }
                        }
                        Ok(IpcResponse::Error(e)) => set_toast(&state, e, true),
                        Err(e) => set_toast(&state, e, true),
                        _ => {}
                    }
                }
                UiCmd::SetOverlayVisible(on) => {
                    match ipc_server::send_request(&IpcRequest::SetOverlayVisible(on), 1500) {
                        Ok(IpcResponse::Ack) => {
                            let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
                            if let Some(ref mut c) = s.config {
                                c.overlay.enabled = on;
                            }
                        }
                        Err(e) => set_toast(&state, e, true),
                        _ => {}
                    }
                }
                UiCmd::SetOverlayLocked(locked) => {
                    match ipc_server::send_request(&IpcRequest::SetOverlayLocked(locked), 1500) {
                        Ok(IpcResponse::Ack) => {
                            let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
                            if let Some(ref mut c) = s.config {
                                c.overlay.locked = locked;
                            }
                        }
                        Err(e) => set_toast(&state, e, true),
                        _ => {}
                    }
                }
                UiCmd::ResetFpsLows => {
                    let _ = ipc_server::send_request(&IpcRequest::ResetFpsLows, 1500);
                    set_toast(&state, "已重置 1% / 0.1% Low 基线", false);
                }
                UiCmd::SetProcessScanActive(active) => {
                    proc_scan_active = active;
                    let _ = ipc_server::send_request(&IpcRequest::SetProcessScanActive(active), 1500);
                    if !active {
                        state
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .top_processes
                            .clear();
                    } else {
                        last_proc_poll = Instant::now() - Duration::from_secs(5);
                    }
                }
                UiCmd::SetStatsPolling(active) => {
                    stats_poll_active = active;
                    let _ = ipc_server::send_request(&IpcRequest::SetStatsPolling(active), 1500);
                    if active {
                        last_stats_poll = Instant::now() - Duration::from_secs(10);
                    }
                }
                UiCmd::SetUpdatePolling(active) => {
                    update_poll_active = active;
                    if active {
                        last_update_poll = Instant::now() - Duration::from_secs(5);
                    }
                }
                UiCmd::RefreshProcesses => {
                    if let Ok(IpcResponse::TopProcesses(list)) =
                        ipc_server::send_request(&IpcRequest::GetTopProcesses, 2500)
                    {
                        state.lock().unwrap_or_else(|e| e.into_inner()).top_processes = list;
                    }
                }
                UiCmd::RefreshSessions => {
                    match ipc_server::send_request(&IpcRequest::ListSessions { limit: 100 }, 2000) {
                        Ok(IpcResponse::Sessions(list)) => {
                            state.lock().unwrap_or_else(|e| e.into_inner()).sessions = list;
                        }
                        Ok(IpcResponse::Error(err)) => set_toast(&state, err, true),
                        Err(err) => set_toast(&state, err, true),
                        _ => {}
                    }
                }
                UiCmd::LoadSessionDetail(session_id) => {
                    match ipc_server::send_request(
                        &IpcRequest::GetSessionDetail { session_id },
                        3000,
                    ) {
                        Ok(IpcResponse::SessionDetail(detail)) => {
                            state
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .selected_detail = Some(detail);
                        }
                        Ok(IpcResponse::Error(err)) => set_toast(&state, err, true),
                        Err(err) => set_toast(&state, err, true),
                        _ => {}
                    }
                }
                UiCmd::DeleteSession(session_id) => {
                    match ipc_server::send_request(
                        &IpcRequest::DeleteSession { session_id },
                        2000,
                    ) {
                        Ok(IpcResponse::Ack) => {
                            {
                                let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
                                s.sessions.retain(|r| r.id != session_id);
                                if s.selected_detail
                                    .as_ref()
                                    .is_some_and(|d| d.summary.id == session_id)
                                {
                                    s.selected_detail = None;
                                }
                            }
                            set_toast(&state, format!("已删除会话 #{session_id}"), false);
                        }
                        Ok(IpcResponse::Error(err)) => set_toast(&state, err, true),
                        Err(err) => set_toast(&state, err, true),
                        _ => {}
                    }
                }
                UiCmd::ExportSession {
                    session_id,
                    format,
                    output_path,
                } => match ipc_server::send_request(
                    &IpcRequest::ExportSession {
                        session_id,
                        format,
                        output_path,
                    },
                    5000,
                ) {
                    Ok(IpcResponse::Exported {
                        output_path,
                        byte_count,
                    }) => {
                        set_toast(
                            &state,
                            format!("导出成功 ({byte_count} B): {output_path}"),
                            false,
                        );
                    }
                    Ok(IpcResponse::Error(err)) => set_toast(&state, err, true),
                    Err(err) => set_toast(&state, err, true),
                    _ => {}
                },
                UiCmd::StartMockSession(exe_name) => {
                    match ipc_server::send_request(&IpcRequest::StartMockSession { exe_name }, 2000)
                    {
                        Ok(IpcResponse::SessionStarted(info)) => {
                            set_toast(
                                &state,
                                format!("已启动模拟会话: {} (预览浮窗已自动开启)", info.exe_name),
                                false,
                            );
                        }
                        Ok(IpcResponse::Error(err)) => set_toast(&state, err, true),
                        Err(err) => set_toast(&state, err, true),
                        _ => {}
                    }
                }
                UiCmd::StopMockSession => {
                    match ipc_server::send_request(&IpcRequest::StopMockSession, 2000) {
                        Ok(IpcResponse::Ack) => {
                            set_toast(&state, "已停止模拟会话并写入历史报告", false);
                            if let Ok(IpcResponse::Sessions(list)) =
                                ipc_server::send_request(&IpcRequest::ListSessions { limit: 100 }, 2000)
                            {
                                state.lock().unwrap_or_else(|e| e.into_inner()).sessions = list;
                            }
                        }
                        Ok(IpcResponse::Error(err)) => set_toast(&state, err, true),
                        Err(err) => set_toast(&state, err, true),
                        _ => {}
                    }
                }
                UiCmd::RefreshStorageStats => {
                    if let Ok(IpcResponse::StorageStats(stats)) =
                        ipc_server::send_request(&IpcRequest::GetStorageStats, 2000)
                    {
                        state.lock().unwrap_or_else(|e| e.into_inner()).storage_stats = Some(stats);
                    }
                }
                UiCmd::RequestElevateRestart => {
                    match ipc_server::send_request(&IpcRequest::RequestElevateRestart, 5000) {
                        Ok(IpcResponse::Ack) => {
                            set_toast(&state, "正在请求管理员权限并重启...", false);
                        }
                        Ok(IpcResponse::Error(err)) => set_toast(&state, err, true),
                        Err(err) => set_toast(&state, err, true),
                        _ => {}
                    }
                }
                UiCmd::GetUpdateState => {
                    if let Ok(IpcResponse::UpdateState(snap)) =
                        ipc_server::send_request(&IpcRequest::GetUpdateState, 1500)
                    {
                        update_busy = is_update_busy(Some(&snap));
                        store_update_state(&state, snap);
                    }
                }
                UiCmd::CheckForUpdates => {
                    match ipc_server::send_request(&IpcRequest::CheckForUpdates, 2500) {
                        Ok(IpcResponse::UpdateState(snap)) => {
                            update_busy = is_update_busy(Some(&snap));
                            store_update_state(&state, snap);
                            last_update_poll = Instant::now() - Duration::from_secs(1);
                        }
                        Ok(IpcResponse::Error(err)) => {
                            set_toast(&state, format!("检查更新失败: {err}"), true)
                        }
                        Err(err) => set_toast(&state, err, true),
                        _ => {}
                    }
                }
                UiCmd::DownloadUpdate => {
                    match ipc_server::send_request(&IpcRequest::DownloadUpdate, 2500) {
                        Ok(IpcResponse::UpdateState(snap)) => {
                            update_busy = is_update_busy(Some(&snap));
                            store_update_state(&state, snap);
                            last_update_poll = Instant::now() - Duration::from_secs(1);
                            set_toast(&state, "已开始下载更新包…", false);
                        }
                        Ok(IpcResponse::Error(err)) => {
                            set_toast(&state, format!("下载更新失败: {err}"), true)
                        }
                        Err(err) => set_toast(&state, err, true),
                        _ => {}
                    }
                }
                UiCmd::CancelUpdateDownload => {
                    match ipc_server::send_request(&IpcRequest::CancelUpdateDownload, 2000) {
                        Ok(IpcResponse::UpdateState(snap)) => {
                            update_busy = is_update_busy(Some(&snap));
                            store_update_state(&state, snap);
                            set_toast(&state, "已取消下载", false);
                        }
                        Ok(IpcResponse::Error(err)) => {
                            set_toast(&state, format!("取消下载失败: {err}"), true)
                        }
                        Err(err) => set_toast(&state, err, true),
                        _ => {}
                    }
                }
                UiCmd::ApplyDownloadedUpdate => {
                    match ipc_server::send_request(&IpcRequest::ApplyDownloadedUpdate, 5000) {
                        Ok(IpcResponse::UpdateState(snap)) => {
                            update_busy = is_update_busy(Some(&snap));
                            store_update_state(&state, snap);
                            set_toast(&state, "正在重启更新…", false);
                        }
                        Ok(IpcResponse::Ack) => {
                            set_toast(&state, "正在重启更新…", false);
                        }
                        Ok(IpcResponse::Error(err)) => {
                            set_toast(&state, format!("安装更新失败: {err}"), true)
                        }
                        Err(err) => set_toast(&state, err, true),
                        _ => {}
                    }
                }
                UiCmd::PinTargetProcess {
                    pid,
                    exe_name,
                    exe_path,
                } => match ipc_server::send_request(
                    &IpcRequest::PinTargetProcess {
                        pid,
                        exe_name: exe_name.clone(),
                        exe_path,
                    },
                    2500,
                ) {
                    Ok(IpcResponse::SessionStarted(info)) => {
                        set_toast(
                            &state,
                            format!("已锁定监控目标: {} (PID {})", info.exe_name, info.pid),
                            false,
                        );
                    }
                    Ok(IpcResponse::Error(err)) => {
                        set_toast(&state, format!("监控绑定失败: {err}"), true)
                    }
                    Err(err) => set_toast(&state, err, true),
                    _ => {}
                },
                UiCmd::UnpinTargetProcess => {
                    match ipc_server::send_request(&IpcRequest::UnpinTargetProcess, 2000) {
                        Ok(IpcResponse::Ack) => {
                            set_toast(&state, "已停止手动监控并恢复自动检测", false);
                        }
                        Ok(IpcResponse::Error(err)) => set_toast(&state, err, true),
                        Err(err) => set_toast(&state, err, true),
                        _ => {}
                    }
                }
                UiCmd::RefreshCacheSummary => {
                    if let Ok(IpcResponse::CacheSummary(summary)) =
                        ipc_server::send_request(&IpcRequest::GetCacheSummary, 2500)
                    {
                        state.lock().unwrap_or_else(|e| e.into_inner()).cache_summary = Some(summary);
                    }
                }
                UiCmd::CleanupCache {
                    clear_logs,
                    vacuum_db,
                    clear_history,
                    prune_keep_latest,
                } => match ipc_server::send_request(
                    &IpcRequest::CleanupCache {
                        clear_logs,
                        vacuum_db,
                        clear_history,
                        prune_keep_latest,
                    },
                    10_000,
                ) {
                    Ok(IpcResponse::CacheCleanup(res)) => {
                        let freed_kb = res.freed_bytes as f64 / 1024.0;
                        let msg = if freed_kb >= 1024.0 {
                            format!(
                                "清理完成：释放 {:.2} MB，删文件 {} 个，删会话 {} 条",
                                freed_kb / 1024.0,
                                res.deleted_files,
                                res.deleted_sessions
                            )
                        } else {
                            format!(
                                "清理完成：释放 {:.1} KB，删文件 {} 个，删会话 {} 条",
                                freed_kb, res.deleted_files, res.deleted_sessions
                            )
                        };
                        {
                            let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
                            s.last_cleanup_msg = Some(msg.clone());
                            if clear_history {
                                s.sessions.clear();
                                s.selected_detail = None;
                            }
                        }
                        set_toast(&state, msg, false);
                        if let Ok(IpcResponse::CacheSummary(summary)) =
                            ipc_server::send_request(&IpcRequest::GetCacheSummary, 2500)
                        {
                            state.lock().unwrap_or_else(|e| e.into_inner()).cache_summary =
                                Some(summary);
                        }
                        if let Ok(IpcResponse::StorageStats(stats)) =
                            ipc_server::send_request(&IpcRequest::GetStorageStats, 2000)
                        {
                            state.lock().unwrap_or_else(|e| e.into_inner()).storage_stats =
                                Some(stats);
                        }
                        if clear_history || prune_keep_latest.is_some() {
                            if let Ok(IpcResponse::Sessions(list)) =
                                ipc_server::send_request(&IpcRequest::ListSessions { limit: 100 }, 2000)
                            {
                                state.lock().unwrap_or_else(|e| e.into_inner()).sessions = list;
                            }
                        }
                    }
                    Ok(IpcResponse::Error(err)) => {
                        set_toast(&state, format!("清理失败: {err}"), true)
                    }
                    Err(err) => set_toast(&state, err, true),
                    _ => {}
                },
                UiCmd::ShutdownDaemon => {
                    let _ = ipc_server::send_request(&IpcRequest::Shutdown, 2000);
                    daemon_exited.store(true, Ordering::Release);
                    egui_ctx.request_repaint();
                    return;
                }
            }
        }

        let now = Instant::now();
        if now.duration_since(last_snap_poll) >= Duration::from_millis(900) {
            last_snap_poll = now;
            match ipc_server::send_request(&IpcRequest::GetSnapshot, 1200) {
                Ok(IpcResponse::Snapshot(snap)) => {
                    let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
                    s.snapshot = snap;
                    s.connected = true;
                    s.last_error = None;
                    dirty = true;
                }
                Err(err) => {
                    let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
                    s.connected = false;
                    s.last_error = Some(err);
                    dirty = true;
                }
                _ => {}
            }
        }

        if (update_poll_active || update_busy)
            && now.duration_since(last_update_poll) >= Duration::from_millis(250)
        {
            last_update_poll = now;
            if let Ok(IpcResponse::UpdateState(snap)) =
                ipc_server::send_request(&IpcRequest::GetUpdateState, 1200)
            {
                update_busy = is_update_busy(Some(&snap));
                if store_update_state(&state, snap) {
                    dirty = true;
                }
            }
        }

        if proc_scan_active && now.duration_since(last_proc_poll) >= Duration::from_millis(1200) {
            last_proc_poll = now;
            if let Ok(IpcResponse::TopProcesses(list)) =
                ipc_server::send_request(&IpcRequest::GetTopProcesses, 2500)
            {
                state.lock().unwrap_or_else(|e| e.into_inner()).top_processes = list;
                dirty = true;
            }
        }

        if stats_poll_active && now.duration_since(last_stats_poll) >= Duration::from_secs(5) {
            last_stats_poll = now;
            if let Ok(IpcResponse::StorageStats(stats)) =
                ipc_server::send_request(&IpcRequest::GetStorageStats, 1500)
            {
                state.lock().unwrap_or_else(|e| e.into_inner()).storage_stats = Some(stats);
                dirty = true;
            }
        }

        if dirty {
            egui_ctx.request_repaint();
        }
        thread::sleep(Duration::from_millis(80));
    }
}
