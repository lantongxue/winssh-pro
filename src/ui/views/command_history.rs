//! 一台主机的命令历史，常驻在右侧栏里（原先是一扇居中的对话框）。
//!
//! 列的是**这台机器**上跑过的命令，不是这条会话跑过的 —— 历史跟着主机走
//! （见 [`crate::command_history`]），所以关掉标签页再连回来，上次那些还在，
//! 同一台机器开着两条会话时看到的也是同一份。
//!
//! 命令由终端层直接从主屏提示符行的本地提交与回显中采集，不依赖 OSC 协议
//! 注入，连上即可记录；右侧栏打开时，当前会话新执行的命令会实时追加到列表顶部。
//!
//! 一行一条：命令本身、执行时间，行尾有一颗悬停显形的删除按钮。点一行就把那条
//! 命令发回当前这条会话的终端里 —— 这一层最常见的用法就是"上次那条长命令是怎么写的"。
//!
//! 数据是打开这一刻从库里取的一份快照（最多 [`HISTORY_LIMIT`] 条），搜索在这份
//! 快照上过滤，不回库里查：一台主机的历史就这么多，输入框每敲一个字都发一次查询
//! 才是真的卡。

use std::{rc::Rc, time::Duration};

use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _, VirtualListScrollHandle,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    scroll::{ScrollableElement as _, ScrollbarAxis},
    tooltip::Tooltip,
    v_flex, v_virtual_list,
};
use gpui_kit::{
    AnyElement, AnyView, App, AppContext as _, ClipboardItem, Context, Entity,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render, SharedString, Size,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
    prelude::FluentBuilder as _, px, size,
};

use crate::{
    command_history::CommandRecord,
    host::Host,
    service::{CommandHistoryService, command_history_service::HISTORY_LIMIT},
    ui::{
        Workspace,
        theme::{AppIcon, palette},
        views::{SessionTool, right_collapse_button, session_tool_header},
    },
};
use rust_i18n::t;

/// 一行有多高。定高才能走虚拟列表 —— 五百行都靠 flex 量尺的话，
/// 光是打开这一层就要把一帧的预算吃光（见 AGENTS.md 的渲染性能那一节）。
const ROW_HEIGHT: Pixels = px(30.);

const ICON: Pixels = px(14.);

/// 行尾那颗删除的图标大小。比标题栏那颗「清空」小一号：一条和一整台不是同一件事，
/// 分量也该看得出来。
const ROW_ICON: Pixels = px(12.);

/// 每一行自己是一个悬停组，行尾那颗删除认它显形。
const ROW_GROUP: &str = "command-history-row";

/// 悬停命令详情浮层的显示延迟：短于默认 500ms 以便快速预览截断命令，又避免扫过列表时闪烁。
const DETAIL_TOOLTIP_DELAY: Duration = Duration::from_millis(250);

/// 详情浮层中完整命令文本的字符上限，防止极端超长命令把浮层撑满屏幕。
const DETAIL_MAX_CHARS: usize = 800;

/// 详情浮层最大宽度，配合自动换行让窄侧边栏里被截断的长命令一览无余。
const DETAIL_MAX_WIDTH: Pixels = px(380.);

/// 点击复制按钮后绿色对勾反馈的持续时长。
const COPY_FEEDBACK_DURATION: Duration = Duration::from_millis(1100);

/// 点中一条历史之后把命令交给谁。宿主（终端标签页）拿它送进当前会话。
pub type HistoryRunHandler = Rc<dyn Fn(String, &mut Window, &mut App)>;

pub struct CommandHistoryView {
    host_id: SharedString,
    /// 标题行上那台主机的名字。历史跟着主机走，名字只是给人看的副标题。
    host_name: SharedString,
    service: CommandHistoryService,
    search: Entity<InputState>,
    /// 打开这一刻从库里取的快照，最近跑的在最前。
    records: Vec<CommandRecord>,
    /// 过了搜索之后还剩哪几条，存的是 [`Self::records`] 里的下标。
    visible: Vec<usize>,
    /// 虚拟列表的行高表，长度必须和 [`Self::visible`] 一致。
    row_sizes: Rc<Vec<Size<Pixels>>>,
    scroll: VirtualListScrollHandle,
    on_run: HistoryRunHandler,
    /// 还没读完库。读完之前列表是空的，但那不等于"没有历史"，
    /// 空状态那句话得分得清这两者。
    loading: bool,
    /// 最近刚复制成功的那条记录主键，用来在按钮上短暂亮出绿色对勾反馈。
    copied_id: Option<SharedString>,
    copied_epoch: u64,
    _search_sub: Subscription,
}

impl CommandHistoryView {
    /// 建一扇常驻在终端标签页里的命令历史视图。
    ///
    /// 读库不在这里起（[`Self::load`] 另行调用）：构造函数不做 I/O，测试才能
    /// 拿一份现成的快照把这一层画出来（gpui 的确定性测试容不下一次跨线程的唤醒）。
    pub(crate) fn new(
        host: Host,
        service: CommandHistoryService,
        on_run: HistoryRunHandler,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t!("command_history.search_placeholder"))
        });
        let _search_sub = cx.subscribe_in(&search, window, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::Change) {
                this.apply_filter(cx);
            }
        });

        Self {
            host_id: host.id.clone(),
            host_name: host.name.clone(),
            service,
            search,
            records: Vec::new(),
            visible: Vec::new(),
            row_sizes: Rc::new(Vec::new()),
            scroll: VirtualListScrollHandle::new(),
            on_run,
            loading: true,
            copied_id: None,
            copied_epoch: 0,
            _search_sub,
        }
    }

    /// 从库里取一份快照。读不出来只记日志、当成空的 —— 这一层不是会话的
    /// 关键路径，为它弹一个错误框打断用户不值当。
    pub(crate) fn load(&mut self, cx: &mut Context<Self>) {
        let service = self.service.clone();
        let host_id = self.host_id.to_string();
        cx.spawn(async move |this, cx| {
            let records = service
                .load_for_host(&host_id)
                .await
                .unwrap_or_else(|error| {
                    log::warn!("命令历史读不出来：{error:#}");
                    Vec::new()
                });
            this.update(cx, |this, cx| {
                this.records = records;
                this.loading = false;
                this.apply_filter(cx);
            })
            .ok();
        })
        .detach();
    }

    /// 右栏开始看这一页：取一份新快照 —— 和原先"每次打开都读一遍"同口径，
    /// 本次会话里新跑的命令才看得见。收起时不必做什么：快照留着，下次再看再读。
    /// 读库只在这一刻起，常驻实体平时不碰 I/O（测试也才画得动它）。
    pub(crate) fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if visible {
            self.load(cx);
        }
    }

    /// 实时追加刚落库的命令到列表顶部（`incoming` 按执行先后排列，最新执行的排最前）。
    ///
    /// 若快照仍在首次加载中则跳过：随后的 `load` 结果已经覆盖这批记录，避免重复。
    pub(crate) fn prepend_records(&mut self, incoming: Vec<CommandRecord>, cx: &mut Context<Self>) {
        if self.loading || incoming.is_empty() {
            return;
        }
        let mut merged = Vec::with_capacity(
            (incoming.len() + self.records.len()).min(HISTORY_LIMIT as usize),
        );
        for record in incoming.into_iter().rev() {
            if !self.records.iter().any(|existing| existing.id == record.id) {
                merged.push(record);
            }
        }
        if merged.is_empty() {
            return;
        }
        let keep = (HISTORY_LIMIT as usize).saturating_sub(merged.len());
        merged.extend(self.records.drain(..self.records.len().min(keep)));
        self.records = merged;
        self.apply_filter(cx);
    }

    /// 按搜索框里的字重算一遍还剩哪几条。
    fn apply_filter(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().trim().to_lowercase();
        self.visible = self
            .records
            .iter()
            .enumerate()
            .filter(|(_, record)| {
                query.is_empty() || record.command.to_lowercase().contains(&query)
            })
            .map(|(index, _)| index)
            .collect();
        // 行高表跟着行数走：两者不一致时虚拟列表算出来的可见区间就是错的。
        self.row_sizes = Rc::new(vec![size(px(0.), ROW_HEIGHT); self.visible.len()]);
        cx.notify();
    }

    /// 点了某一行：把那条命令发回当前会话。
    ///
    /// 这一栏不收起 —— 用户常连着发好几条历史命令，收一次就得再点一次回来。
    /// 焦点跟着命令进终端（[`HistoryRunHandler`] 那头走 `run_line`）。
    fn run(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(command) = self.record_at(row).map(|record| record.command.to_string()) else {
            return;
        };
        let on_run = self.on_run.clone();
        on_run(command, window, cx);
    }

    /// 复制某一条完整命令到系统剪贴板，并在行尾按钮上短暂显示绿色对勾反馈。
    fn copy(&mut self, row: usize, cx: &mut Context<Self>) {
        let Some((id, command)) = self
            .record_at(row)
            .map(|record| (record.id.clone(), record.command.to_string()))
        else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(command));
        self.copied_id = Some(id);
        self.copied_epoch = self.copied_epoch.wrapping_add(1);
        let epoch = self.copied_epoch;
        cx.notify();

        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPY_FEEDBACK_DURATION).await;
            let _ = this.update(cx, |this, cx| {
                if this.copied_epoch == epoch {
                    this.copied_id = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// 删掉一条历史。界面先少一行，落库随后 —— 和「清空」一个规矩：
    /// 用户按下去的那一下该立刻看得见。
    ///
    /// 删的是**库里那一行**（拿 [`CommandRecord::id`]），不是"列表的第几条"：
    /// 列表是过了搜索的一份子集，搜着的时候行号和库里对不上。
    fn delete(&mut self, row: usize, cx: &mut Context<Self>) {
        let Some(index) = self.visible.get(row).copied() else {
            return;
        };
        let id = self.records.remove(index).id.to_string();
        self.apply_filter(cx);

        let service = self.service.clone();
        crate::db::runtime().spawn(async move {
            if let Err(error) = service.delete(&id).await {
                log::warn!("命令历史删不掉：{error:#}");
            }
        });
    }

    /// 清空这台主机的历史。界面先空掉，落库随后 —— 顺序和别处一致：
    /// 用户按下去的那一下该立刻看得见。
    fn clear(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.records.clear();
        self.apply_filter(cx);

        let service = self.service.clone();
        let host_id = self.host_id.to_string();
        crate::db::runtime().spawn(async move {
            if let Err(error) = service.clear_host(&host_id).await {
                log::warn!("命令历史清不掉：{error:#}");
            }
        });
    }

    fn record_at(&self, row: usize) -> Option<&CommandRecord> {
        self.visible
            .get(row)
            .and_then(|index| self.records.get(*index))
    }

    fn render_row(&self, row: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(record) = self.record_at(row) else {
            return div().h(ROW_HEIGHT).into_any_element();
        };
        let detail_id = SharedString::from(format!("command-history-detail-{}", record.id));
        let detail_command = record.command.clone();
        let detail_time = record.executed_at.clone();
        let copied = self.copied_id.as_ref() == Some(&record.id);

        h_flex()
            .id(("command-history-row", row))
            .h(ROW_HEIGHT)
            .w_full()
            .px_2()
            .gap_1()
            .items_center()
            .cursor_pointer()
            .group(ROW_GROUP)
            .hover(|this| this.bg(cx.theme().table_hover))
            .on_click(cx.listener(move |this, _, window, cx| this.run(row, window, cx)))
            .child(
                // 悬停详情挂在左侧主区域（命令 + 时间），与行尾操作按钮的 tooltip 互不重叠；
                // 使用记录主键作为 ElementId，实时追加新命令或滚动时浮层不会串行显示旧内容。
                h_flex()
                    .id(detail_id)
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .pr_1()
                    .gap_2()
                    .items_center()
                    .tooltip(move |window, cx| {
                        build_command_tooltip(&detail_command, &detail_time, window, cx)
                    })
                    .tooltip_show_delay(DETAIL_TOOLTIP_DELAY)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_color(cx.theme().foreground)
                            .child(record.command.clone()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(palette::idle(cx))
                            .child(record.executed_at.clone()),
                    ),
            )
            .child(self.render_row_copy(row, copied, cx))
            .child(self.render_row_delete(row, cx))
            .into_any_element()
    }

    /// 行尾复制按钮：悬停在这一行上才显形（刚复制完反馈期内保持可见），平时隐着但占着位。
    fn render_row_copy(&self, row: usize, copied: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let icon = if copied {
            Icon::new(IconName::Check)
                .with_size(ROW_ICON)
                .text_color(palette::green())
        } else {
            Icon::new(IconName::Copy).with_size(ROW_ICON)
        };
        let tip = if copied {
            t!("command_history.copied")
        } else {
            t!("command_history.copy")
        };

        Button::new(("command-history-copy", row))
            .ghost()
            .xsmall()
            .icon(icon)
            .tooltip(tip.clone())
            .accessibility_id(tip)
            .when(!copied, |btn| {
                btn.invisible().group_hover(ROW_GROUP, |style| style.visible())
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                // 这一击只复制这一条，不再冒泡成"把它发进会话"。
                cx.stop_propagation();
                this.copy(row, cx);
            }))
    }

    /// 行尾那颗删除：悬停在这一行上才显形，平时隐着但占着位。
    ///
    /// 和主机分组那一颗同一套（见 [`crate::ui::views::HostExplorerView`]）——
    /// 隐着的时候点不到（`invisible` 的元素不参与命中测试），时间那一列也不会
    /// 因为它来回出现左右挪。
    ///
    /// 删一条不问。这一层的分量和「清空」不一样：清空是一台机器的历史全没，
    /// 而这里去掉的是列表上的一行，代价小到不值得拦一道 —— 何况用户按它的
    /// 常见理由正是"这行有不该留的东西，现在就拿掉"。
    fn render_row_delete(&self, row: usize, cx: &mut Context<Self>) -> impl IntoElement {
        Button::new(("command-history-delete", row))
            .ghost()
            .xsmall()
            .icon(
                Icon::new(AppIcon::Trash)
                    .with_size(ROW_ICON)
                    .text_color(cx.theme().danger),
            )
            .tooltip(t!("command_history.delete"))
            .accessibility_id(t!("command_history.delete"))
            .invisible()
            .group_hover(ROW_GROUP, |style| style.visible())
            .on_click(cx.listener(move |this, _, _, cx| {
                // 这一击只删这一条，不再冒泡成"把它发进会话"。
                cx.stop_propagation();
                this.delete(row, cx);
            }))
    }

    /// 列表空着的时候那句话。读库还没回来、这台机器确实没有历史、
    /// 搜索没搜着 —— 三件事得分开说。
    fn empty_note(&self) -> SharedString {
        if self.loading {
            return t!("command_history.loading").into();
        }
        if self.records.is_empty() {
            return t!("command_history.empty").into();
        }
        t!("command_history.no_match").into()
    }
}

/// 裁切极端超长的命令文本，按字符边界安全截断并补省略号，确保悬停详情卡片可控。
fn format_command_detail(raw: &str) -> SharedString {
    let mut iter = raw.char_indices();
    match iter.nth(DETAIL_MAX_CHARS) {
        Some((cut, _)) => SharedString::from(format!("{}…", &raw[..cut])),
        None => SharedString::from(raw.to_owned()),
    }
}

/// 悬停命令历史行时弹出的命令详情卡片：标题与执行时间、多行折行完整命令、底部操作提示。
fn build_command_tooltip(
    command: &SharedString,
    executed_at: &SharedString,
    window: &mut Window,
    cx: &mut App,
) -> AnyView {
    let command = format_command_detail(command);
    let executed_at = executed_at.clone();

    Tooltip::element(move |_, cx| {
        let fg = cx.theme().foreground;
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let mono = cx.theme().mono_font_family.clone();

        div()
            .py_1p5()
            .px_1()
            .min_w(px(220.))
            .max_w(DETAIL_MAX_WIDTH)
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .pb_1p5()
                    .mb_1p5()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div()
                            .text_size(px(10.5))
                            .font_semibold()
                            .text_color(muted)
                            .child(SharedString::from(t!("command_history.detail_title"))),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(10.5))
                            .font_family(mono.clone())
                            .text_color(muted)
                            .child(executed_at.clone()),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .p_2()
                    .rounded(cx.theme().radius)
                    .bg(palette::recessed(cx))
                    .border_1()
                    .border_color(border)
                    .font_family(mono)
                    .text_xs()
                    .text_color(fg)
                    .whitespace_normal()
                    .child(command.clone()),
            )
            .child(
                div()
                    .pt_1p5()
                    .pb_0p5()
                    .text_size(px(11.))
                    .line_height(px(16.))
                    .text_color(muted)
                    .child(SharedString::from(t!("command_history.detail_click_hint"))),
            )
    })
    .build(window, cx)
}

impl Render for CommandHistoryView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.visible.len();
        let empty_note = self.empty_note();

        // 标题行：工具图标 + 名称 + 主机名，右端清空与收起。
        let header = session_tool_header(SessionTool::History, Some(self.host_name.clone()), cx)
            .child(
                Button::new("command-history-clear")
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(AppIcon::Trash).with_size(ICON))
                    .tooltip(t!("command_history.clear"))
                    .accessibility_id(t!("command_history.clear"))
                    .on_click(cx.listener(|this, _, window, cx| this.clear(window, cx))),
            )
            .child(
                right_collapse_button()
                    .on_click(|_, window, cx| Workspace::collapse_session_tools(window, cx)),
            );

        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .child(header)
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .gap_2()
                    // 四周留白也替搜索框聚焦时那圈向外 4px 的 ring 让了位置
                    // （gpui-kit 的 `focus_ring_style`），贴着边画会被裁掉半圈。
                    .p_2()
                    .child(Input::new(&self.search).small().w_full())
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .rounded(cx.theme().radius)
                            .border_1()
                            .border_color(cx.theme().border)
                            // 行是方角的，滚到边上不能盖住这一圈圆角。
                            .overflow_hidden()
                            .child(match rows {
                                0 => div()
                                    .p_4()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(empty_note)
                                    .into_any_element(),
                                _ => v_flex()
                                    .id("command-history-list")
                                    .relative()
                                    .size_full()
                                    .child(
                                        v_virtual_list(
                                            cx.entity().clone(),
                                            "command-history-rows",
                                            self.row_sizes.clone(),
                                            |this, visible, _, cx| {
                                                visible
                                                    .map(|row| this.render_row(row, cx))
                                                    .collect()
                                            },
                                        )
                                        .track_scroll(&self.scroll),
                                    )
                                    .scrollbar(&self.scroll, ScrollbarAxis::Vertical)
                                    .into_any_element(),
                            }),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(palette::idle(cx))
                            .child(SharedString::from(t!(
                                "command_history.hint",
                                limit => HISTORY_LIMIT,
                            ))),
                    ),
            )
    }
}

#[cfg(test)]
#[path = "../../tests/ui/views/command_history.rs"]
mod tests;
