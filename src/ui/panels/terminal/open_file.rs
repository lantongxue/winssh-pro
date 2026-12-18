//! 终端路径直接打开：按住 Ctrl/Cmd 点击终端里的文件路径（如 `/etc/nginx/nginx.conf:128`），
//! 解析出目标绝对路径并通过内置编辑器（[`SftpEditorPanel`]）打开、自动定位到对应行/列。
//!
//! 职责划分：
//! - 路径与行号识别在 `winssh_terminal::links`（无 UI 依赖、纯函数）。
//! - 本模块只做三件事：把相对路径/`~` 按终端当前目录（OSC 7 / 标题 / 提示符）补全、
//!   按会话类型（SSH / WSL / 本机 Shell）取得文件读写通道、复用或新建中心区编辑标签页。
//! - 复用规则：同一台主机（或同一 WSL 发行版 / 本机）的同一规范路径已在中心区打开时，
//!   直接切回那扇编辑标签页并跳到新行号，避免开出重复标签页互相覆盖保存。

use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::dock::{DockArea, DockPlacement, PanelId};
use gpui_kit::{App, AppContext as _, Context, Entity, SharedString, WeakEntity, Window};
use rust_i18n::t;

use super::{Source, TerminalPane, TerminalPanel};
use crate::{
    assistant::SessionTarget,
    service::{EditorFileService, FileService},
    terminal::FileLink,
    ui::panels::{
        SessionGroupPanel, SftpPanel,
        sftp_editor::{
            FileLocation, SavedHandler, ServerIdentity, SftpEditorPanel, find_open_editor,
            focus_existing_editor, open_after_host,
        },
    },
};

/// 响应终端窗格发出的 [`super::pane::TerminalPaneEvent::OpenFile`]：
/// 解析路径并在中心区打开（或切回并跳转）内置编辑器标签页。
pub(super) fn open_pane_file(
    panel: &mut TerminalPanel,
    pane: &Entity<TerminalPane>,
    link: FileLink,
    cwd: Option<&str>,
    window: &mut Window,
    cx: &mut Context<TerminalPanel>,
) {
    let location = link.line.map(|line| FileLocation {
        line,
        column: link.column,
    });
    // 已结束的命令必须用执行时的目录定位，不能跟着用户后来的 cd 漂移。
    let mut candidates = match cwd {
        Some(dir) => vec![dir.to_owned()],
        None => pane.read(cx).directory_candidates(cx),
    };
    let pane_id = pane.entity_id();
    let epoch = panel.reconnect_epoch();
    let mut raw = link.path;
    let mut waiting = None;
    let mut service = None;
    match &panel.source {
        Source::Local => {}
        Source::Wsl(_) => {
            // WSL 文件服务已经在创建终端时挂上，不需要另开通道。
            service = panel.sftp_panel.read(cx).file_service();
            if service.is_none() {
                window.push_notification(t!("terminal.open_file_not_connected"), cx);
                return;
            }
        }
        Source::Ssh | Source::Persistent(_) => {
            if panel.host.kind != crate::host::HostKind::Ssh {
                return;
            }
            let Some(handle) = panel.ssh_handle().filter(|handle| !handle.is_closed()) else {
                window.push_notification(t!("terminal.open_file_not_connected"), cx);
                return;
            };
            if crate::ui::panels::sftp::is_windows_platform(&panel.host.platform) {
                raw = windows_sftp_path(&raw);
                for dir in &mut candidates {
                    *dir = windows_sftp_path(dir);
                }
            }
            service = panel.sftp_panel.read(cx).file_service();
            if service.is_none() {
                // 首连未结束，或 sudo 通道尚未开启。复用宿主建连逻辑，多次点击只问一次密码。
                waiting = Some(
                    panel
                        .sftp_panel
                        .update(cx, |sftp, _| sftp.wait_for_attach()),
                );
                if !panel.is_sftp_opening() {
                    panel.open_sftp(handle, window, cx);
                }
            }
        }
        #[cfg(test)]
        Source::Detached => return,
    }

    // 等待通道及家目录时，用户可能已关闭窗格、重新连接或拆出会话组。
    // 在最终落点重新找宿主，归还 TerminalPanel 的借用后再改 Dock，避免切换标签重入。
    cx.spawn_in(window, async move |this, cx| {
        if let Some(waiting) = waiting {
            match waiting.await {
                Ok(Ok(attached)) => service = Some(attached),
                Ok(Err(error)) => {
                    _ = this.update_in(cx, |panel, window, cx| {
                        if panel.reconnect_epoch == epoch {
                            window.push_notification(
                                t!("terminal.open_file_sftp_failed", error => error),
                                cx,
                            );
                        }
                    });
                    return;
                }
                Err(_) => return, // 断线重连，旧请求已撤销。
            }
        }

        let candidates = if candidates.len() > 1 {
            if let Some(remote) = service.as_ref()
                && let Some(dir) = first_existing_remote_dir(remote, &candidates).await
            {
                vec![dir]
            } else {
                candidates
            }
        } else {
            candidates
        };
        let path: SharedString = if let Some(remote) = &service {
            let home = if posix_path_needs_home(&raw, &candidates) {
                match remote.home().await {
                    Ok(home) => Some(home),
                    Err(error) => {
                        _ = this.update_in(cx, |panel, window, cx| {
                            if panel.reconnect_epoch == epoch {
                                window.push_notification(format!("{error:#}"), cx);
                            }
                        });
                        return;
                    }
                }
            } else {
                None
            };
            resolve_posix_path(&raw, &candidates, home.as_deref()).into()
        } else {
            let home = dirs::home_dir();
            let candidates = if let Some(dir) = first_existing_local_dir(&candidates, home.as_deref())
            {
                vec![dir]
            } else {
                candidates
            };
            let path = resolve_local_path(&raw, &candidates, home.as_deref());
            path.to_string_lossy().into_owned().into()
        };
        _ = cx.update(|window, cx| {
            let Some(host) = this.upgrade() else { return };
            let panel = host.read(cx);
            if panel.reconnect_epoch != epoch
                || !panel.panes.iter().any(|pane| pane.entity_id() == pane_id)
            {
                return;
            }
            let host_tab = host_tab_for_editor(panel, PanelId::from(host.entity_id()), cx);
            let dock_area = panel.dock_area.clone();
            let server = ServerIdentity {
                name: panel.host.name.clone(),
                address: panel.host.address().into(),
            };
            let session = panel.session_target(cx);
            let (owner_key, service, on_saved): (_, _, SavedHandler) = match service {
                Some(service) => (
                    panel.sftp_panel.read(cx).editor_owner_key(),
                    EditorFileService::from(service),
                    make_sftp_on_saved(panel.sftp_panel.downgrade(), &path),
                ),
                None => (
                    SharedString::from("local"),
                    EditorFileService::Local,
                    Rc::new(|_, _| {}),
                ),
            };
            open_or_focus_editor(
                dock_area, host_tab, owner_key, path, location, service, server, session, on_saved,
                window, cx,
            );
        });
    })
    .detach();
}

/// 归入会话组的终端不在 Dock 顶层，找到包着它的那个 [`SessionGroupPanel`] 当作编辑页的宿主，
/// 这样新编辑页仍插在会话组标签旁边，关闭后也落回该会话组。
fn host_tab_for_editor(panel: &TerminalPanel, self_id: PanelId, cx: &App) -> PanelId {
    if !panel.grouped {
        return self_id;
    }
    let Some(area) = panel.dock_area.upgrade() else {
        return self_id;
    };
    let area = area.read(cx);
    let Some(tree) = area.layout(DockPlacement::Center) else {
        return self_id;
    };
    for panel_id in tree.panels() {
        let Some(held) = area.panel(panel_id) else {
            continue;
        };
        if let Ok(group) = held.view().downcast::<SessionGroupPanel>()
            && group
                .read(cx)
                .member_sessions()
                .iter()
                .any(|member| PanelId::from(member.entity_id()) == self_id)
        {
            return panel_id;
        }
    }
    self_id
}

/// 存盘后若底部 SFTP 栏正停在父目录里就顺手重列，让文件大小与修改时间保持新鲜。
fn make_sftp_on_saved(sftp_panel: WeakEntity<SftpPanel>, path: &str) -> SavedHandler {
    let dir = crate::sftp::path::parent(path);
    Rc::new(move |window, app| {
        if let Some(panel) = sftp_panel.upgrade() {
            panel.update(app, |panel, cx| panel.reload_if_current(&dir, window, cx));
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn open_or_focus_editor(
    dock_area: WeakEntity<DockArea>,
    host_tab: PanelId,
    owner_key: SharedString,
    path: SharedString,
    location: Option<FileLocation>,
    service: EditorFileService,
    server: ServerIdentity,
    session: Option<SessionTarget>,
    on_saved: SavedHandler,
    window: &mut Window,
    cx: &mut App,
) {
    if let Some(existing) = find_open_editor(&dock_area, &owner_key, &path, cx) {
        focus_existing_editor(&existing, location, window, cx);
        return;
    }

    let name = display_file_name(&path);
    let editor = cx.new(|cx| {
        let mut panel = SftpEditorPanel::new(
            service,
            path.clone(),
            name,
            Some(server),
            session,
            on_saved,
            window,
            cx,
        );
        panel.set_owner_key(owner_key);
        panel.set_initial_location(location);
        panel
    });
    open_after_host(&dock_area, host_tab, editor, window, cx);
}

// ─── 纯路径解析函数 ─────────────────────────────────────────────────────────

/// 这条 POSIX 路径解析时是否需要向远端查一次 `$HOME`。
///
/// 绝对路径（`/etc/nginx/nginx.conf`）或当前目录已经是绝对路径（`/etc/nginx`）的
/// 相对路径都不需要查家目录，走同步快路径。
pub(super) fn posix_path_needs_home(raw: &str, cwd_candidates: &[String]) -> bool {
    let raw = raw.trim();
    if raw.starts_with('/') {
        return false;
    }
    if raw == "~" || raw.starts_with("~/") {
        return true;
    }
    match first_posix_cwd(cwd_candidates) {
        Some(cwd) => !cwd.starts_with('/'),
        None => true,
    }
}

/// 把终端里点击的 POSIX 路径解析成规范化的绝对路径（用于 SSH / WSL）。
pub(super) fn resolve_posix_path(
    raw: &str,
    cwd_candidates: &[String],
    home: Option<&str>,
) -> String {
    let raw = raw.trim();
    if raw.starts_with('/') {
        return crate::sftp::path::normalize(raw);
    }
    if raw == "~" || raw.starts_with("~/") {
        let expanded = crate::sftp::path::expand_tilde(raw, home);
        return crate::sftp::path::normalize(&expanded);
    }
    if let Some(cwd) = first_posix_cwd(cwd_candidates) {
        let base = crate::sftp::path::expand_tilde(cwd, home);
        return crate::sftp::path::join(&base, raw);
    }
    if let Some(home) = home {
        return crate::sftp::path::join(home, raw);
    }
    crate::sftp::path::normalize(raw)
}

fn first_posix_cwd(candidates: &[String]) -> Option<&str> {
    candidates
        .iter()
        .map(|s| s.trim())
        .find(|s| *s == "~" || s.starts_with("~/") || s.starts_with('/'))
}

/// 多个目录候选里优先选远端真实存在的那个。标题 / 提示符的启发式偶有失手时，
/// 不能让排在前面的不存在目录截走后面的精确候选；没有候选通过校验则保留原位，
/// 让随后真正的文件读取错误把具体路径报给用户。
async fn first_existing_remote_dir(
    service: &FileService,
    candidates: &[String],
) -> Option<String> {
    for candidate in candidates {
        if let Some(dir) = service.resolve_existing_dir(candidate).await {
            return Some(dir);
        }
    }
    None
}

/// 把本机终端里点击的路径解析成规范化的本地路径（支持 Unix 与 Windows）。
pub(super) fn resolve_local_path(
    raw: &str,
    cwd_candidates: &[String],
    home: Option<&Path>,
) -> PathBuf {
    let raw = local_path_text(raw);
    let candidate = if let Some(expanded) = expand_local_tilde(raw, home) {
        expanded
    } else if Path::new(raw).is_absolute() || is_windows_drive_abs(raw) {
        PathBuf::from(raw)
    } else if let Some(cwd) = first_local_cwd(cwd_candidates) {
        let base = expand_local_tilde(cwd, home).unwrap_or_else(|| PathBuf::from(cwd));
        base.join(raw)
    } else if let Some(home) = home {
        home.join(raw)
    } else {
        PathBuf::from(raw)
    };
    clean_local_path(&candidate)
}

fn expand_local_tilde(raw: &str, home: Option<&Path>) -> Option<PathBuf> {
    if raw == "~" {
        return home.map(Path::to_path_buf);
    }
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        return home.map(|h| h.join(rest));
    }
    None
}

/// Windows 上 OSC 7 的 file:///C:/work 会给出 /C:/work；本地文件 API 要求去掉开头的 /。
fn local_path_text(raw: &str) -> &str {
    let raw = raw.trim();
    if cfg!(windows)
        && let Some(path) = raw.strip_prefix('/')
        && is_windows_drive_abs(path)
    {
        return path;
    }
    raw
}

/// Windows 对端路径进入 SFTP 后采用 /C:/... 形式；POSIX 对端的反斜杠仍是文件名本身。
fn windows_sftp_path(raw: &str) -> String {
    let path = raw.replace('\\', "/");
    if is_windows_drive_abs(&path) {
        format!("/{path}")
    } else {
        path
    }
}

fn first_local_cwd(candidates: &[String]) -> Option<&str> {
    candidates.iter().map(|s| local_path_text(s)).find(|s| {
        *s == "~"
            || s.starts_with("~/")
            || s.starts_with("~\\")
            || s.starts_with('/')
            || is_windows_drive_abs(s)
    })
}

fn first_existing_local_dir(candidates: &[String], home: Option<&Path>) -> Option<String> {
    candidates.iter().find_map(|candidate| {
        let raw = local_path_text(candidate);
        let path = expand_local_tilde(raw, home).unwrap_or_else(|| PathBuf::from(raw));
        let path = clean_local_path(&path);
        path.is_dir()
            .then(|| path.to_string_lossy().into_owned())
    })
}

fn is_windows_drive_abs(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
}

/// 词法级折叠本地路径里的 `.` 与 `..`，不碰磁盘（文件不存在也能得到干净的显示与去重键）。
fn clean_local_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    let mut has_root = false;
    for comp in path.components() {
        match comp {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => {
                has_root = true;
                out.push(comp.as_os_str());
            }
            Component::CurDir => {}
            Component::ParentDir => {
                let can_pop = out
                    .components()
                    .next_back()
                    .is_some_and(|last| matches!(last, Component::Normal(_)));
                if can_pop {
                    out.pop();
                } else if !has_root {
                    out.push(comp.as_os_str());
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

/// 标签页标题要画的文件名（兼容 `/` 与 `\`）。
pub(super) fn display_file_name(path: &str) -> SharedString {
    let trimmed = path.trim_end_matches(['/', '\\']);
    let name = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    if name.is_empty() {
        SharedString::from(path.to_owned())
    } else {
        SharedString::from(name.to_owned())
    }
}

#[cfg(test)]
#[path = "../../../tests/ui/panels/terminal_open_file.rs"]
mod tests;
