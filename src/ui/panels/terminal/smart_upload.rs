//! 终端智能拖入文件的上传调度、进度平滑与结果摘要。
//!
//! 从 [`TerminalPanel`](super::TerminalPanel) 里拆出这一层，避免主文件继续膨胀，
//! 同时让速率估算与结果文案这些纯逻辑脱开 GPUI 单独测试。

use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use gpui_kit::{Context, Entity, EntityId, SharedString, Window};
use gpui_kit::component::WindowExt as _;
use rust_i18n::t;

use crate::{
    service::{
        FileService, SftpService,
        sftp_service::{TransferEvent, TransferHandle, TransferJob},
    },
    sftp::{TransferDirection, path as remote_path},
    ui::panels::SftpPanel,
};

use super::{
    TerminalPanel,
    pane::{SmartUploadProgress, TerminalPane},
};

/// 进度浮条刷新的最小间隔：高速上传时节流，避免每 32 KiB 块都触发整帧重绘。
const UI_PROGRESS_INTERVAL: Duration = Duration::from_millis(80);

/// 等待底部 SFTP 通道完成建连的轮询间隔与上限。
const WAIT_SFTP_POLL: Duration = Duration::from_millis(50);
const WAIT_SFTP_TIMEOUT: Duration = Duration::from_secs(15);

/// 单个终端窗格上的智能拖入任务槽：记录当前取消控制与后续排队的批次。
pub(super) struct PaneUploadSlot {
    cancel_flag: Arc<AtomicBool>,
    active_handle: Arc<Mutex<Option<TransferHandle>>>,
    queued: VecDeque<Vec<PathBuf>>,
}

impl PaneUploadSlot {
    fn new() -> Self {
        Self {
            cancel_flag: Arc::new(AtomicBool::new(false)),
            active_handle: Arc::new(Mutex::new(None)),
            queued: VecDeque::new(),
        }
    }

    /// 构造给进度条"取消"按钮和 `TerminalPane::Drop` 使用的取消回调。
    pub(super) fn cancel_callback(&self) -> Rc<dyn Fn()> {
        let flag = self.cancel_flag.clone();
        let handle = self.active_handle.clone();
        Rc::new(move || {
            flag.store(true, Ordering::SeqCst);
            if let Ok(guard) = handle.lock()
                && let Some(active) = guard.as_ref()
            {
                active.cancel();
            }
        })
    }

    pub(super) fn cancel_now(&self) {
        self.cancel_flag.store(true, Ordering::SeqCst);
        if let Ok(guard) = self.active_handle.lock()
            && let Some(active) = guard.as_ref()
        {
            active.cancel();
        }
    }

    fn reset_for_next_batch(&mut self) {
        self.cancel_flag = Arc::new(AtomicBool::new(false));
        self.active_handle = Arc::new(Mutex::new(None));
    }
}

/// 单个文件上传过程中的简易速率估算器。
#[derive(Debug)]
struct SpeedMeter {
    window_start: Instant,
    window_bytes: u64,
    bytes_per_sec: u64,
    last_transferred: u64,
    last_push: Instant,
}

impl SpeedMeter {
    fn new(now: Instant) -> Self {
        Self {
            window_start: now,
            window_bytes: 0,
            bytes_per_sec: 0,
            last_transferred: 0,
            last_push: now.checked_sub(UI_PROGRESS_INTERVAL).unwrap_or(now),
        }
    }

    /// 喂入最新累计字节数；返回是否应当刷新界面进度条。
    fn sample(&mut self, transferred: u64, now: Instant) -> bool {
        let delta = transferred.saturating_sub(self.last_transferred);
        self.last_transferred = transferred;
        self.window_bytes = self.window_bytes.saturating_add(delta);

        let elapsed = now.saturating_duration_since(self.window_start);
        if elapsed >= Duration::from_millis(400) {
            let secs = elapsed.as_secs_f64();
            if secs > 0. {
                self.bytes_per_sec = (self.window_bytes as f64 / secs).round() as u64;
            }
            self.window_start = now;
            self.window_bytes = 0;
        }

        if now.saturating_duration_since(self.last_push) >= UI_PROGRESS_INTERVAL {
            self.last_push = now;
            true
        } else {
            false
        }
    }
}

/// 把一批本地文件按顺序排入该窗格的智能拖入上传流程。
pub(super) fn enqueue_pane_upload(
    panel: &mut TerminalPanel,
    pane: Entity<TerminalPane>,
    paths: Vec<PathBuf>,
    window: &mut Window,
    cx: &mut Context<TerminalPanel>,
) {
    if paths.is_empty() {
        return;
    }
    let pane_id = pane.entity_id();
    if let Some(slot) = panel.smart_uploads.get_mut(&pane_id) {
        slot.queued.push_back(paths);
        let queued = slot.queued.len();
        pane.update(cx, |pane, cx| pane.update_queued_batches(queued, cx));
        return;
    }

    let slot = PaneUploadSlot::new();
    panel.smart_uploads.insert(pane_id, slot);
    start_batch(panel, pane, paths, window, cx);
}

/// 取消并清理所有窗格上正在进行的智能拖入（用于重连或面板销毁）。
pub(super) fn cancel_all_uploads(slots: &mut HashMap<EntityId, PaneUploadSlot>) {
    for (_, slot) in slots.drain() {
        slot.cancel_now();
    }
}

/// 取消并清理单个窗格的智能拖入（用于关闭分屏窗格）。
pub(super) fn cancel_pane_upload(
    slots: &mut HashMap<EntityId, PaneUploadSlot>,
    pane_id: EntityId,
) {
    if let Some(slot) = slots.remove(&pane_id) {
        slot.cancel_now();
    }
}

fn start_batch(
    panel: &mut TerminalPanel,
    pane: Entity<TerminalPane>,
    paths: Vec<PathBuf>,
    window: &mut Window,
    cx: &mut Context<TerminalPanel>,
) {
    let pane_id = pane.entity_id();
    let Some(slot) = panel.smart_uploads.get(&pane_id) else {
        return;
    };
    let cancel_flag = slot.cancel_flag.clone();
    let active_handle = slot.active_handle.clone();
    let on_cancel = slot.cancel_callback();
    let queued_batches = slot.queued.len();

    let total_items = paths.len();
    let candidates = pane.read(cx).directory_candidates(cx);
    let epoch = panel.reconnect_epoch();
    let sftp_panel = panel.sftp_panel();
    let ssh_handle = panel.ssh_handle();

    // 先把准备阶段的进度浮条亮起来，大文件或懒开 SFTP 通道时用户立刻看到反馈。
    let initial_name = paths
        .first()
        .and_then(|p| p.file_name())
        .map(|n| SharedString::from(n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| SharedString::from(t!("terminal.upload_preparing").to_string()));
    pane.update(cx, |pane, cx| {
        pane.set_smart_upload(
            Some(SmartUploadProgress {
                current_index: 1,
                total_items,
                name: initial_name,
                target_dir: None,
                transferred: 0,
                total_bytes: 0,
                bytes_per_sec: 0,
                queued_batches,
                on_cancel: on_cancel.clone(),
            }),
            cx,
        );
    });

    let pane_weak = pane.downgrade();
    cx.spawn_in(window, async move |this, cx| {
        // ── 1. 获取或按需建立文件服务（SFTP / WSL）──────────────────────────
        let service = match resolve_file_service(
            &this,
            &sftp_panel,
            ssh_handle,
            epoch,
            &cancel_flag,
            cx,
        )
        .await
        {
            Ok(service) => service,
            Err(ServiceResolveError::Cancelled) => {
                finish_cancelled(&this, &pane_weak, pane_id, cx);
                return;
            }
            Err(ServiceResolveError::Failed(reason)) => {
                let _ = this.update_in(cx, |this, window, cx| {
                    clear_and_notify_failure(
                        this,
                        &pane_weak,
                        pane_id,
                        t!("terminal.drop_upload_sftp_failed", error => reason).to_string(),
                        window,
                        cx,
                    );
                });
                return;
            }
        };

        if cancel_flag.load(Ordering::SeqCst) {
            finish_cancelled(&this, &pane_weak, pane_id, cx);
            return;
        }

        // ── 2. 定位远端当前目录（优先候选目录，均失效时回退远端家目录）──────
        let target_dir = match resolve_target_directory(&service, &candidates, &cancel_flag).await {
            Ok(Some(dir)) => dir,
            Ok(None) => {
                finish_cancelled(&this, &pane_weak, pane_id, cx);
                return;
            }
            Err(reason) => {
                let _ = this.update_in(cx, |this, window, cx| {
                    clear_and_notify_failure(
                        this,
                        &pane_weak,
                        pane_id,
                        t!("terminal.drop_upload_dir_failed", error => reason).to_string(),
                        window,
                        cx,
                    );
                });
                return;
            }
        };

        // ── 3. 逐项上传并实时回报进度 ────────────────────────────────────────
        let mut uploaded_paths = Vec::with_capacity(total_items);
        let mut uploaded_names = Vec::with_capacity(total_items);
        let mut failures: Vec<(String, String)> = Vec::new();
        let mut cancelled = false;
        let target_dir_label = SharedString::from(target_dir.clone());

        for (idx, local_path) in paths.into_iter().enumerate() {
            if cancel_flag.load(Ordering::SeqCst) {
                cancelled = true;
                break;
            }
            let Some(name_os) = local_path.file_name() else {
                continue;
            };
            let name = name_os.to_string_lossy().into_owned();
            let name_shared = SharedString::from(name.clone());

            let queued_now = this
                .read_with(cx, |panel, _| {
                    panel
                        .smart_uploads
                        .get(&pane_id)
                        .map_or(0, |slot| slot.queued.len())
                })
                .unwrap_or(0);

            let _ = pane_weak.update(cx, |pane, cx| {
                pane.set_smart_upload(
                    Some(SmartUploadProgress {
                        current_index: idx + 1,
                        total_items,
                        name: name_shared.clone(),
                        target_dir: Some(target_dir_label.clone()),
                        transferred: 0,
                        total_bytes: 0,
                        bytes_per_sec: 0,
                        queued_batches: queued_now,
                        on_cancel: on_cancel.clone(),
                    }),
                    cx,
                );
            });

            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<TransferEvent>();
            let job = TransferJob {
                id: (idx + 1) as u64,
                direction: TransferDirection::Upload,
                local: local_path.clone(),
                remote: target_dir.clone(),
            };
            let handle = service.spawn_upload(job, tx);
            if let Ok(mut guard) = active_handle.lock() {
                *guard = Some(handle);
            }
            // 防止在 `spawn_upload` 与登记句柄的空档里用户恰好点了取消。
            if cancel_flag.load(Ordering::SeqCst)
                && let Ok(guard) = active_handle.lock()
                && let Some(active) = guard.as_ref()
            {
                active.cancel();
            }

            let mut meter = SpeedMeter::new(Instant::now());
            let mut item_error: Option<String> = None;
            while let Some(event) = rx.recv().await {
                match event {
                    TransferEvent::Progress {
                        transferred, total, ..
                    } => {
                        if meter.sample(transferred, Instant::now()) {
                            let bps = meter.bytes_per_sec;
                            let queued_now = this
                                .read_with(cx, |panel, _| {
                                    panel
                                        .smart_uploads
                                        .get(&pane_id)
                                        .map_or(0, |slot| slot.queued.len())
                                })
                                .unwrap_or(0);
                            if pane_weak
                                .update(cx, |pane, cx| {
                                    pane.set_smart_upload(
                                        Some(SmartUploadProgress {
                                            current_index: idx + 1,
                                            total_items,
                                            name: name_shared.clone(),
                                            target_dir: Some(target_dir_label.clone()),
                                            transferred,
                                            total_bytes: total,
                                            bytes_per_sec: bps,
                                            queued_batches: queued_now,
                                            on_cancel: on_cancel.clone(),
                                        }),
                                        cx,
                                    );
                                })
                                .is_err()
                            {
                                cancel_flag.store(true, Ordering::SeqCst);
                                if let Ok(guard) = active_handle.lock()
                                    && let Some(active) = guard.as_ref()
                                {
                                    active.cancel();
                                }
                                cancelled = true;
                                break;
                            }
                        }
                    }
                    TransferEvent::Done { error, .. } => {
                        item_error = error;
                        break;
                    }
                    TransferEvent::Children { .. }
                    | TransferEvent::ChildProgress { .. }
                    | TransferEvent::ChildDone { .. } => {}
                }
            }

            if let Ok(mut guard) = active_handle.lock() {
                *guard = None;
            }

            if cancel_flag.load(Ordering::SeqCst)
                || item_error.as_deref() == Some(crate::sftp::CANCELED)
            {
                cancelled = true;
                break;
            }

            match item_error {
                None => {
                    uploaded_paths.push(remote_path::join(&target_dir, &name));
                    uploaded_names.push(name);
                }
                Some(err) => failures.push((name, err)),
            }
        }

        if cancelled {
            finish_cancelled(&this, &pane_weak, pane_id, cx);
            return;
        }

        // ── 4. 收尾：把远端路径插回光标位置、刷新 SFTP、通知结果、推进队列 ──
        let _ = this.update_in(cx, |this, window, cx| {
            let _ = pane_weak.update(cx, |pane, cx| {
                pane.set_smart_upload(None, cx);
                if let Some(text) = remote_path::shell_join(&uploaded_paths) {
                    pane.insert_text(&text, cx);
                }
            });

            if !uploaded_paths.is_empty() {
                sftp_panel.update(cx, |panel, cx| {
                    panel.reload_if_current(&target_dir, window, cx);
                });
            }

            if let Some(msg) = format_upload_outcome(&uploaded_names, &failures, &target_dir) {
                window.push_notification(msg, cx);
            }

            advance_queue(this, &pane_weak, pane_id, window, cx);
        });
    })
    .detach();
}

enum ServiceResolveError {
    Cancelled,
    Failed(String),
}

async fn resolve_file_service(
    panel: &gpui_kit::WeakEntity<TerminalPanel>,
    sftp_panel: &Entity<SftpPanel>,
    ssh_handle: Option<Arc<russh::client::Handle<crate::ssh::SshHandler>>>,
    epoch: u64,
    cancel_flag: &AtomicBool,
    cx: &mut gpui_kit::AsyncWindowContext,
) -> Result<FileService, ServiceResolveError> {
    if cancel_flag.load(Ordering::SeqCst) {
        return Err(ServiceResolveError::Cancelled);
    }

    if let Some(service) = sftp_panel.read_with(cx, |panel, _| panel.file_service()) {
        return Ok(service);
    }

    // 若宿主正在建连 SFTP（刚连上 SSH 的瞬间），等它落定再复用，避免撞出两条通道。
    let deadline = Instant::now() + WAIT_SFTP_TIMEOUT;
    loop {
        if cancel_flag.load(Ordering::SeqCst) {
            return Err(ServiceResolveError::Cancelled);
        }
        let still_opening = panel
            .read_with(cx, |panel, _| {
                panel.reconnect_epoch() == epoch && panel.is_sftp_opening()
            })
            .unwrap_or(false);
        if !still_opening {
            break;
        }
        if Instant::now() >= deadline {
            break;
        }
        cx.background_executor().timer(WAIT_SFTP_POLL).await;
    }

    if let Some(service) = sftp_panel.read_with(cx, |panel, _| panel.file_service()) {
        return Ok(service);
    }

    // 仍没有通道（如 sudo 提权主机延迟建连，或上次打开失败）：按需建立并挂回 SftpPanel 复用。
    let Some(handle) = ssh_handle.filter(|h| !h.is_closed()) else {
        return Err(ServiceResolveError::Failed(
            t!("terminal.drop_upload_not_connected").to_string(),
        ));
    };
    let launch = sftp_panel.read_with(cx, |panel, _| panel.launch());

    let connected = SftpService::connect(handle.clone(), launch)
        .await
        .map_err(|error| ServiceResolveError::Failed(format!("{error:#}")))?;
    let service = FileService::Sftp(connected);

    if cancel_flag.load(Ordering::SeqCst) {
        return Err(ServiceResolveError::Cancelled);
    }

    let current_epoch = panel
        .read_with(cx, |panel, _| panel.reconnect_epoch() == epoch)
        .unwrap_or(false);
    if current_epoch {
        let attached = service.clone();
        let _ = sftp_panel.update_in(cx, |panel, window, cx| {
            panel.bind_session(handle);
            if !panel.has_channel() {
                panel.attach(Some(attached), None, window, cx);
            }
        });
    }
    Ok(service)
}

async fn resolve_target_directory(
    service: &FileService,
    candidates: &[String],
    cancel_flag: &AtomicBool,
) -> Result<Option<String>, String> {
    if cancel_flag.load(Ordering::SeqCst) {
        return Ok(None);
    }
    // 先查一次家目录：既能把 SFTP 侧 `cached_home` 预热起来，也是所有候选都落空时的兜底目录。
    let home_result = service.home().await;
    for candidate in candidates {
        if cancel_flag.load(Ordering::SeqCst) {
            return Ok(None);
        }
        if let Some(resolved) = service.resolve_existing_dir(candidate).await {
            return Ok(Some(resolved));
        }
    }
    if cancel_flag.load(Ordering::SeqCst) {
        return Ok(None);
    }
    home_result
        .map(Some)
        .map_err(|error| format!("{error:#}"))
}

fn finish_cancelled(
    panel: &gpui_kit::WeakEntity<TerminalPanel>,
    pane_weak: &gpui_kit::WeakEntity<TerminalPane>,
    pane_id: EntityId,
    cx: &mut gpui_kit::AsyncWindowContext,
) {
    let _ = panel.update_in(cx, |this, window, cx| {
        this.smart_uploads.remove(&pane_id);
        let _ = pane_weak.update(cx, |pane, cx| pane.set_smart_upload(None, cx));
        window.push_notification(t!("terminal.drop_upload_cancelled").to_string(), cx);
    });
}

fn clear_and_notify_failure(
    panel: &mut TerminalPanel,
    pane_weak: &gpui_kit::WeakEntity<TerminalPane>,
    pane_id: EntityId,
    message: String,
    window: &mut Window,
    cx: &mut Context<TerminalPanel>,
) {
    let _ = pane_weak.update(cx, |pane, cx| pane.set_smart_upload(None, cx));
    window.push_notification(message, cx);
    advance_queue(panel, pane_weak, pane_id, window, cx);
}

fn advance_queue(
    panel: &mut TerminalPanel,
    pane_weak: &gpui_kit::WeakEntity<TerminalPane>,
    pane_id: EntityId,
    window: &mut Window,
    cx: &mut Context<TerminalPanel>,
) {
    let next_batch = panel.smart_uploads.get_mut(&pane_id).and_then(|slot| {
        let next = slot.queued.pop_front()?;
        slot.reset_for_next_batch();
        Some(next)
    });
    match (next_batch, pane_weak.upgrade()) {
        (Some(next), Some(pane)) => start_batch(panel, pane, next, window, cx),
        _ => {
            panel.smart_uploads.remove(&pane_id);
        }
    }
}

/// 拼装上传结束后的通知文案（纯函数，单测直测）。
pub(crate) fn format_upload_outcome(
    uploaded_names: &[String],
    failures: &[(String, String)],
    target_dir: &str,
) -> Option<String> {
    let ok_count = uploaded_names.len();
    let fail_count = failures.len();
    if ok_count == 0 && fail_count == 0 {
        return None;
    }
    let reasons = || -> String {
        failures
            .iter()
            .map(|(name, err)| format!("{name}: {err}"))
            .collect::<Vec<_>>()
            .join("；")
    };
    Some(match (ok_count, fail_count) {
        (1, 0) => t!(
            "terminal.drop_upload_done_single",
            name => uploaded_names[0],
            dir => target_dir,
        )
        .to_string(),
        (count, 0) => t!(
            "terminal.drop_upload_done_batch",
            count => count,
            dir => target_dir,
        )
        .to_string(),
        (0, _) => t!("terminal.drop_upload_failed", error => reasons()).to_string(),
        (ok, failed) => t!(
            "terminal.drop_upload_partial",
            ok => ok,
            dir => target_dir,
            failed => failed,
            error => reasons(),
        )
        .to_string(),
    })
}

#[cfg(test)]
#[path = "../../../tests/ui/panels/terminal_smart_upload.rs"]
mod tests;
