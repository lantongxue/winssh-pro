//! 单文件分发。每台主机独立保存预览和确认状态，只有用户选中的预览可以发起写入。

use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _, VirtualListScrollHandle,
    WindowExt as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputEvent, InputState},
    progress::Progress,
    scroll::{ScrollableElement as _, ScrollbarAxis},
    tooltip::Tooltip,
    v_flex, v_virtual_list,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EntityId, InteractiveElement as _,
    IntoElement, ParentElement as _, Pixels, Render, SharedString, Size,
    StatefulInteractiveElement as _, Styled as _, WeakEntity, Window, div,
    prelude::FluentBuilder as _, px, size,
};
use rust_i18n::t;
use tokio::sync::{Mutex, mpsc};
use tokio_util::sync::CancellationToken;

use super::max_form_height;
use crate::{
    service::{
        TransferEvent,
        sftp_service::distribution::{Destination, DistributionOutcome, FileDistributionService},
    },
    sftp::{CANCELED, human_size, parent},
    ui::{
        panels::{SessionGroupPanel, TerminalPanel},
        theme::palette,
    },
};

const ROW_HEIGHT: Pixels = px(54.);

enum Phase {
    Pending,
    Checking,
    Ready { selected: bool, changed: bool },
    Sending(Option<f32>),
    Uploaded,
    Failed(SharedString),
    Cancelled,
}

struct Target {
    member: EntityId,
    address: SharedString,
    destination: Option<Destination>,
    phase: Phase,
}

impl Target {
    fn new(member: EntityId, address: SharedString) -> Self {
        Self {
            member,
            address,
            destination: None,
            phase: Phase::Pending,
        }
    }

    fn selected(&self) -> bool {
        matches!(self.phase, Phase::Ready { selected: true, .. })
    }

    fn existing_choice(&self) -> bool {
        matches!(self.phase, Phase::Ready { .. })
            && self.destination.as_ref().is_some_and(Destination::exists)
    }

    fn select(&mut self, checked: bool) {
        if let Phase::Ready { selected, .. } = &mut self.phase {
            *selected = checked;
        }
    }

    fn busy(&self) -> bool {
        matches!(self.phase, Phase::Checking | Phase::Sending(_))
    }

    fn retryable(&self) -> bool {
        matches!(self.phase, Phase::Failed(_) | Phase::Cancelled)
    }

    fn invalidate(&mut self) {
        self.destination = None;
        self.phase = Phase::Pending;
    }

    /// 失败行保留发起时的确认。预览失败重新预览，上传失败只重发这一台。
    fn begin(&mut self) -> Option<Destination> {
        self.phase = if self.destination.is_some() {
            Phase::Sending(None)
        } else {
            Phase::Checking
        };
        self.destination.clone()
    }

    fn finish(&mut self, result: anyhow::Result<DistributionOutcome>) {
        self.phase = match result {
            Ok(DistributionOutcome::Preview(destination)) => {
                // 用户已按过分发，却又收到了预览，说明目标已变化。需再次选择。
                let changed = self.destination.is_some();
                let selected = !changed && !destination.exists();
                self.destination = Some(destination);
                Phase::Ready { selected, changed }
            }
            Ok(DistributionOutcome::Uploaded) => Phase::Uploaded,
            Err(error) if error.to_string() == CANCELED => Phase::Cancelled,
            Err(error) => Phase::Failed(format!("{error:#}").into()),
        };
    }
}

pub struct FileDistributionDialog {
    service: FileDistributionService,
    group: WeakEntity<SessionGroupPanel>,
    group_name: SharedString,
    /// 只有尚未开通道的 sudo 会话要排队问密码，其余会话照常并行。
    sudo_prompts: Rc<Mutex<()>>,
    path: Entity<InputState>,
    directory: String,
    rows: Vec<Target>,
    sizes: Rc<Vec<Size<Pixels>>>,
    scroll: VirtualListScrollHandle,
    /// 一旦发送就锁定目录，已完成行和未完成行始终指向同一批目标。
    started: bool,
    generation: u64,
    cancel: CancellationToken,
}

impl Drop for FileDistributionDialog {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl FileDistributionDialog {
    pub fn open(
        group: WeakEntity<SessionGroupPanel>,
        group_name: SharedString,
        sessions: Vec<Entity<TerminalPanel>>,
        service: FileDistributionService,
        window: &mut Window,
        cx: &mut App,
    ) {
        let rows = sessions
            .into_iter()
            .map(|session| {
                let host = session.read(cx).host();
                Target::new(
                    session.entity_id(),
                    format!("{} · {}", host.name, host.address()).into(),
                )
            })
            .collect();
        let form = cx.new(|cx| Self::new(group, group_name, rows, service, window, cx));
        form.update(cx, |this, cx| this.preview(window, cx));
        window.open_dialog(cx, move |dialog, window, cx| {
            let busy = form.read(cx).busy();
            dialog
                .w(px(720.).min(window.viewport_size().width - px(40.)))
                .max_h(max_form_height(window))
                .overlay_closable(false)
                .close_button(!busy)
                .keyboard(!busy)
                .title(SharedString::from(t!("distribution.title")))
                .child(form.clone())
        });
    }

    fn new(
        group: WeakEntity<SessionGroupPanel>,
        group_name: SharedString,
        rows: Vec<Target>,
        service: FileDistributionService,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let path = cx.new(|cx| InputState::new(window, cx).default_value("~"));
        cx.subscribe_in(
            &path,
            window,
            |this, path, event: &InputEvent, window, cx| {
                if this.started {
                    return;
                }
                match event {
                    InputEvent::Change => {
                        let directory = path.read(cx).value().trim().to_owned();
                        if this.directory != directory {
                            this.directory = directory;
                            this.invalidate();
                            cx.notify();
                        }
                    }
                    InputEvent::PressEnter { .. } => this.preview(window, cx),
                    _ => {}
                }
            },
        )
        .detach();
        Self {
            service,
            group,
            group_name,
            sudo_prompts: Rc::new(Mutex::new(())),
            path,
            directory: "~".into(),
            sizes: Rc::new(vec![size(px(0.), ROW_HEIGHT); rows.len()]),
            rows,
            scroll: VirtualListScrollHandle::new(),
            started: false,
            generation: 0,
            cancel: CancellationToken::new(),
        }
    }

    fn busy(&self) -> bool {
        self.rows.iter().any(Target::busy)
    }

    fn invalidate(&mut self) {
        self.cancel.cancel();
        self.cancel = CancellationToken::new();
        self.generation += 1;
        for row in &mut self.rows {
            row.invalidate();
        }
    }

    fn preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.started || self.busy() || self.directory.is_empty() {
            return;
        }
        self.invalidate();
        for ix in 0..self.rows.len() {
            self.launch(ix, window, cx);
        }
    }

    fn send_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        for ix in 0..self.rows.len() {
            if self.rows[ix].selected() {
                self.started = true;
                self.launch(ix, window, cx);
            }
        }
    }

    fn select_existing(&mut self, checked: bool, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        for row in &mut self.rows {
            if row.existing_choice() {
                row.select(checked);
            }
        }
        cx.notify();
    }

    fn retry(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.rows[ix].retryable() && !self.cancelling() {
            self.launch(ix, window, cx);
        }
    }

    fn cancelling(&self) -> bool {
        self.cancel.is_cancelled() && self.busy()
    }

    fn launch(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.cancel.is_cancelled() {
            self.cancel = CancellationToken::new();
        }
        let cancel = self.cancel.clone();
        let group = self.group.clone();
        let sudo_prompts = self.sudo_prompts.clone();
        let member = self.rows[ix].member;
        let confirmed = self.rows[ix].begin();
        let directory = self.directory.clone();
        let generation = self.generation;
        let service = self.service.clone();
        cx.spawn_in(window, async move |this, cx| {
            let (tx, mut rx) = mpsc::unbounded_channel();
            let channel =
                SessionGroupPanel::distribution_channel(group, member, sudo_prompts, cx.clone());
            let run = service.run(channel, directory, confirmed, cancel, tx);
            tokio::pin!(run);
            let result = loop {
                tokio::select! {
                    result = &mut run => break result,
                    Some(TransferEvent::Progress { transferred, total, .. }) = rx.recv() => {
                        _ = this.update(cx, |this, cx| {
                            if this.generation != generation { return; }
                            let percent = transferred as f32 * 100. / total.max(1) as f32;
                            this.rows[ix].phase = Phase::Sending(Some(percent.min(100.)));
                            cx.notify();
                        });
                    }
                }
            };
            _ = this.update_in(cx, |this, window, cx| {
                if this.generation != generation {
                    return;
                }
                let row = &mut this.rows[ix];
                row.finish(result);
                if matches!(row.phase, Phase::Uploaded)
                    && let Some(target) = &row.destination
                    && let Some(member) = this
                        .group
                        .upgrade()
                        .and_then(|group| group.read(cx).distribution_member(member))
                {
                    let dir = parent(target.path());
                    member.read(cx).sftp_panel().update(cx, |panel, cx| {
                        panel.reload_if_current(&dir, window, cx);
                    });
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn render_row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let row = &self.rows[ix];
        let address = row.address.clone();
        let path: SharedString = row
            .destination
            .as_ref()
            .map(|target| target.path().into())
            .unwrap_or_default();
        let mut detail = path.clone();
        let mut color = cx.theme().muted_foreground;
        let action = match &row.phase {
            Phase::Ready { selected, changed } => {
                let exists = row.destination.as_ref().is_some_and(Destination::exists);
                if *changed {
                    detail = format!("{} · {path}", t!("distribution.changed")).into();
                }
                if exists || *changed {
                    color = palette::amber();
                }
                let label: SharedString = if exists {
                    t!("distribution.overwrite").into()
                } else {
                    t!("distribution.new").into()
                };
                Checkbox::new(("file-distribution-select", ix))
                    .small()
                    .label(label)
                    .checked(*selected)
                    .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                        this.rows[ix].select(*checked);
                        cx.notify();
                    }))
                    .into_any_element()
            }
            Phase::Failed(_) | Phase::Cancelled => {
                match &row.phase {
                    Phase::Failed(message) => {
                        color = cx.theme().danger;
                        detail = message.clone();
                    }
                    _ => detail = t!("distribution.cancelled").into(),
                }
                if !path.is_empty() {
                    detail = format!("{detail} · {path}").into();
                }
                Button::new(("file-distribution-retry", ix))
                    .debug_selector(move || format!("file-distribution-retry-{ix}"))
                    .small()
                    .label(t!("distribution.retry"))
                    .disabled(self.cancelling())
                    .on_click(cx.listener(move |this, _, window, cx| this.retry(ix, window, cx)))
                    .into_any_element()
            }
            Phase::Sending(Some(percent)) => h_flex()
                .w(px(128.))
                .gap_2()
                .child(
                    Progress::new(("file-distribution-progress", ix))
                        .xsmall()
                        .flex_1()
                        .value(*percent)
                        .color(palette::teal()),
                )
                .child(format!("{percent:.0}%"))
                .into_any_element(),
            Phase::Uploaded => div()
                .text_color(palette::green())
                .child(SharedString::from(t!("distribution.done")))
                .into_any_element(),
            Phase::Checking | Phase::Pending | Phase::Sending(None) => {
                let status: SharedString = match row.phase {
                    Phase::Checking => t!("distribution.checking").into(),
                    Phase::Pending => t!("distribution.pending").into(),
                    _ => t!("distribution.waiting").into(),
                };
                div().text_color(color).child(status).into_any_element()
            }
        };
        let full = SharedString::from(format!("{address}\n{detail}"));
        h_flex()
            .w_full()
            .h(ROW_HEIGHT)
            .px_2()
            .gap_3()
            .text_xs()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .id(("file-distribution-host", ix))
                    .debug_selector(move || format!("file-distribution-host-{ix}"))
                    .flex_1()
                    .min_w_0()
                    .tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx))
                    .child(div().truncate().font_medium().child(address))
                    .when(!detail.is_empty(), |body| {
                        body.child(div().truncate().text_color(color).child(detail))
                    }),
            )
            .child(action)
            .into_any_element()
    }
}

impl Render for FileDistributionDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.busy();
        let mut selected = 0;
        let mut existing = 0;
        let mut overwrite = 0;
        let mut done = 0;
        let mut failed = 0;
        for row in &self.rows {
            if row.selected() {
                selected += 1;
            }
            if row.existing_choice() {
                existing += 1;
                if row.selected() {
                    overwrite += 1;
                }
            }
            match row.phase {
                Phase::Uploaded => done += 1,
                Phase::Failed(_) => failed += 1,
                _ => {}
            }
        }
        let max_list_height = (max_form_height(window) - px(258.)).max(ROW_HEIGHT * 2.);
        let list_height = (ROW_HEIGHT * self.rows.len().min(8) as f32).min(max_list_height);
        let summary: SharedString = t!("distribution.summary",
            done => done, failed => failed, overwrite => overwrite)
        .into();
        v_flex()
            .w_full()
            .min_w_0()
            .gap_3()
            .text_sm()
            .child(div().font_semibold().truncate().child(format!(
                "{}  ·  {}",
                self.service.name(),
                human_size(self.service.size())
            )))
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .truncate()
                    .child(SharedString::from(
                        t!("distribution.scope", group => &self.group_name, count => self.rows.len()),
                    )),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(SharedString::from(t!("distribution.folder")))
                    .child(
                        Input::new(&self.path)
                            .small()
                            .flex_1()
                            .disabled(self.started),
                    )
                    .when(!self.started, |row| {
                        row.child(
                            Button::new("file-distribution-preview")
                                .small()
                                .label(t!("distribution.preview"))
                                .disabled(busy || self.directory.is_empty())
                                .on_click(cx.listener(|this, _, window, cx| this.preview(window, cx))),
                        )
                    }),
            )
            .child(
                h_flex()
                    .gap_2()
                    .text_xs()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_color(cx.theme().muted_foreground)
                            .child(SharedString::from(t!("distribution.instructions"))),
                    )
                    .when(existing > 1, |bar| {
                        bar.child(
                            Checkbox::new("file-distribution-overwrite-all")
                                .small()
                                .label(SharedString::from(
                                    t!("distribution.overwrite_all", count => existing),
                                ))
                                .checked(overwrite == existing)
                                .indeterminate(overwrite > 0 && overwrite < existing)
                                .disabled(busy)
                                .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                    this.select_existing(*checked, cx)
                                })),
                        )
                    }),
            )
            .child(
                v_flex()
                    .id("file-distribution-list")
                    .relative()
                    .h(list_height)
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(
                        v_virtual_list(
                            cx.entity(),
                            "file-distribution-rows",
                            self.sizes.clone(),
                            |this, visible, _, cx| {
                                visible.map(|ix| this.render_row(ix, cx)).collect()
                            },
                        )
                        .track_scroll(&self.scroll),
                    )
                    .scrollbar(&self.scroll, ScrollbarAxis::Vertical),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(if failed > 0 {
                                cx.theme().danger
                            } else {
                                cx.theme().muted_foreground
                            })
                            .child(summary),
                    )
                    .child(if busy {
                        Button::new("file-distribution-cancel")
                            .ghost()
                            .label(t!("distribution.cancel"))
                            .disabled(self.cancelling())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.cancel.cancel();
                                cx.notify();
                            }))
                    } else {
                        Button::new("file-distribution-close")
                            .ghost()
                            .label(t!("distribution.close"))
                            .on_click(|_, window, cx| window.close_dialog(cx))
                    })
                    .child(
                        Button::new("file-distribution-start")
                            .primary()
                            .disabled(busy || selected == 0)
                            .label(t!("distribution.start", count => selected))
                            .on_click(cx.listener(|this, _, window, cx| this.send_selected(window, cx))),
                    ),
            )
    }
}

#[cfg(test)]
#[path = "../../tests/ui/dialogs/file_distribution.rs"]
mod tests;
