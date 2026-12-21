//! 只接受当前会话组顶栏和终端网格里的本地文件。底部 SFTP 抽屉保留单机会话的拖放语义。

use std::{collections::HashMap, path::PathBuf, time::Duration};

use anyhow::{Result, anyhow, bail};
use gpui_kit::{AsyncWindowContext, ExternalPaths};
use tokio::sync::Mutex;

use super::*;
use crate::{
    service::{FileService, SftpService, sftp_service::distribution::FileDistributionService},
    ssh::SftpLaunch,
    ui::{dialogs::FileDistributionDialog, panels::DraggedLocalEntries},
};

impl SessionGroupPanel {
    /// 外层始终登记 drop，才能接住进入后还来不及重绘就松开的文件。作为最后一个
    /// 兄弟绘制，它先于单机终端处理本地文件，不拦截鼠标、键盘和远端条目。
    pub(super) fn distribution_drop_zone(
        &self,
        header: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let accent = palette::teal();
        div()
            .absolute()
            .inset_0()
            .on_drop(cx.listener(|this, files: &ExternalPaths, window, cx| {
                this.distribute_file(files.0.to_vec(), window, cx);
            }))
            .on_drop(
                cx.listener(|this, files: &DraggedLocalEntries, window, cx| {
                    this.distribute_file(files.local_paths(), window, cx);
                }),
            )
            .child(
                h_flex()
                    .size_full()
                    .invisible()
                    .drag_over::<ExternalPaths>(|style, _, _, _| style.visible())
                    .drag_over::<DraggedLocalEntries>(|style, _, _, _| style.visible())
                    .justify_center()
                    .gap_2()
                    .bg(cx
                        .theme()
                        .background
                        .opacity(if header { 0.98 } else { 0.94 }))
                    .border_1()
                    .border_dashed()
                    .border_color(accent)
                    .text_color(accent)
                    .text_sm()
                    .font_medium()
                    .child(Icon::new(AppIcon::Upload).with_size(px(16.)))
                    .child(SharedString::from(
                        t!("distribution.hint", group => &self.name),
                    )),
            )
    }

    /// 同一条主机配置可在组内打开多次，只分发一次，优先选在线的那条会话。
    pub(super) fn distribution_targets(&self, cx: &App) -> Vec<Entity<TerminalPanel>> {
        let mut targets = Vec::<Entity<TerminalPanel>>::new();
        let mut positions = HashMap::new();
        if !self.distribution_enabled {
            return targets;
        }
        for member in &self.members {
            let session = member.session.read(cx);
            if !session.is_ssh_session() {
                continue;
            }
            let host = session.host();
            let key = (host.id.clone(), host.address());
            let ix = *positions.entry(key).or_insert(targets.len());
            if ix == targets.len() {
                targets.push(member.session.clone());
            } else if !targets[ix].read(cx).is_connected(cx) && session.is_connected(cx) {
                targets[ix] = member.session.clone();
            }
        }
        targets
    }

    fn distribute_file(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.distribution_enabled || window.has_active_dialog(cx) {
            return;
        }
        let [path] = paths.as_slice() else {
            window.push_notification(t!("distribution.single_file"), cx);
            return;
        };
        let path = path.clone();
        let targets = self.distribution_targets(cx);
        if targets.is_empty() {
            window.push_notification(t!("distribution.no_targets"), cx);
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let service = FileDistributionService::new(path).await;
            _ = this.update_in(cx, |this, window, cx| {
                if !this.distribution_enabled || window.has_active_dialog(cx) {
                    return;
                }
                match service {
                    Err(error) => window.push_notification(format!("{error:#}"), cx),
                    Ok(service) => FileDistributionDialog::open(
                        cx.weak_entity(),
                        this.name.clone(),
                        targets,
                        service,
                        window,
                        cx,
                    ),
                }
            });
        })
        .detach();
    }

    /// 每次从本组按实体 id 重新取成员，拆出的会话和新加入的会话都不沿用旧确认。
    pub(crate) fn distribution_member(&self, id: EntityId) -> Option<Entity<TerminalPanel>> {
        if !self.distribution_enabled {
            return None;
        }
        self.members
            .iter()
            .find(|member| member.session.entity_id() == id)
            .map(|member| member.session.clone())
    }

    /// 沿用终端的 SSH 身份和 SFTP 通道。通道未打开时也由原宿主统一打开并持有，
    /// 预览、上传和单机重试都不会重新拨号或让用户重复验证主机密钥。
    pub(crate) async fn distribution_channel(
        group: WeakEntity<Self>,
        id: EntityId,
        sudo_prompts: Rc<Mutex<()>>,
        mut cx: AsyncWindowContext,
    ) -> Result<SftpService> {
        let offline = || anyhow!("{}", t!("distribution.offline"));
        let current = |cx: &AsyncWindowContext| {
            group
                .read_with(cx, |group, _| group.distribution_member(id))
                .ok()
                .flatten()
                .ok_or_else(offline)
        };
        let member = current(&cx)?;
        let interactive = member.read_with(&cx, |session, cx| {
            let panel = session.sftp_panel();
            let panel = panel.read(cx);
            panel.sftp_service().is_none() && matches!(panel.launch(), SftpLaunch::Sudo { .. })
        });
        let _prompt = if interactive {
            Some(sudo_prompts.lock().await)
        } else {
            None
        };
        // 排队期间会话可能重新连接或被拆出，再取一次当下的句柄。
        let member = current(&cx)?;
        let (handle, panel) = member.read_with(&cx, |session, cx| {
            let handle = session
                .ssh_handle()
                .filter(|ssh| session.is_connected(cx) && !ssh.is_closed());
            (handle, session.sftp_panel())
        });
        let handle = handle.ok_or_else(offline)?;
        if let Some(service) = panel.read_with(&cx, |panel, _| panel.sftp_service()) {
            return Ok(service);
        }
        // 组内直接渲染 TerminalPane，成员 TerminalPanel 自身未必关联窗口。
        let waiting = cx.update(|window, cx| {
            let waiting = panel.update(cx, |panel, _| panel.wait_for_attach());
            member.update(cx, |session, cx| {
                if !session.is_sftp_opening() {
                    session.open_sftp(handle, window, cx);
                }
            });
            waiting
        })?;
        let attached = tokio::select! {
            result = waiting => result.map_err(|_| offline())?,
            _ = cx.background_executor().timer(Duration::from_secs(30)), if !interactive => {
                bail!("{}", t!("distribution.timeout"))
            }
        };
        current(&cx)?;
        match attached {
            Ok(FileService::Sftp(service)) => Ok(service),
            Err(error) => bail!("{error}"),
            _ => Err(offline()),
        }
    }
}
