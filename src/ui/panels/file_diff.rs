//! 远程 / 本地文件差异对比标签页（Dock 中心区面板）。
//!
//! 视觉与交互严格对齐设计稿 `design/sketches/remote_file_diff.html`（V3 中缝逐块应用版）：
//!
//! - **标签页**：Teal `AppIcon::FileDiff` 图标 + `文件名 · 差异对比` + 琥珀色未保存点 + 关闭按钮；
//! - **28px 顶层控制条**：`+N −M` 统计胶囊 + `第 i / N 处变更` + 上/下一处变更 + 撤销/重做 +
//!   `并排 | 单列` 分段切换 + 语法语言标 + `EditorEncodingMenu` + 显示选项下拉 + 重载 + `全部应用 ▾`；
//! - **36px 双端来源栏**：Split 模式下与下方 `Diff` 严格对齐三列（`1fr | 46px 中缝 | 1fr`），
//!   中缝顶部正好落着 `⇄` 交换按钮；有未保存修改的一侧亮起琥珀底色与「还原 / 保存左侧(右侧)」按钮；
//! - **46px 原生中缝列**：借 `vendor/gpui-component` 新增的 `Diff::split_seam_width` /
//!   `Diff::render_split_seam`，每处差异块首行并排呈现 `→`（A→B）与 `←`（B→A）；纯新增 / 纯删除
//!   行同样双键直达（`✕` 移除 / 箭头复制），多行块下方以细竖线贯通；单列模式下自动回退至原生
//!   `gutter_markers`。
//! - **内存暂存 + 显式保存**：点击中缝箭头仅修改内存缓冲并实时重算 Diff、保持滚动锚点，支持
//!   `⌘Z` / `⌘⇧Z` 撤销重做，直到用户点击「保存左侧 / 保存右侧」才真正写回远端或本地。

use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme as _, Colorize as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
    WindowExt as _,
    button::{Button, ButtonCustomVariant, ButtonVariants as _},
    dialog::DialogFooter,
    diff::{
        Diff, DiffChangeIndicator, DiffFile, DiffGutterMarker, DiffHoverHighlight, DiffInlineUnit,
        DiffLinePosition, DiffMode, DiffSide, DiffSplitRow, DiffState,
    },
    dock::{
        BasePanel, DockArea, DockPlacement, InsertTarget, PaneRef, Panel, PanelEvent, PanelId,
        TabGroup, panel_handle,
    },
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::{
    Anchor, AnyElement, App, AppContext as _, ClipboardItem, Context, CursorStyle, Entity,
    EventEmitter, FocusHandle, Focusable, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    WeakEntity, Window, div, prelude::FluentBuilder as _, px, relative,
};
use rust_i18n::t;

use crate::{
    assistant::SessionTarget,
    service::{
        ApplyDirection, ComputedDiff, DiffChangeGroup, DiffChangeKind, DiffOptions,
        FileDiffService, LineEnding, apply_change, compute_text_diff, export_compact_unified_patch,
        is_binary, sha256_hex, sha256_short,
    },
    sftp::human_size,
    ui::{
        dialogs::{DiffFileEndpoint, FileCompareDialog},
        menus::{EditorEncodingMenu, TextEncoding},
        panels::sftp_editor::{
            SavedHandler, ServerIdentity, SftpEditorPanel, find_open_editor, focus_existing_editor,
            language_for, language_for_shebang, open_after_host,
        },
        theme::{AppIcon, palette},
    },
};

gpui_kit::actions!(
    file_diff,
    [
        /// `Shift+F7`：跳到上一处变更块。
        DiffPrevChange,
        /// `F7`：跳到下一处变更块。
        DiffNextChange,
        /// `Cmd+Z` / `Ctrl+Z`：撤销上一次逐块合并。
        DiffUndo,
        /// `Cmd+Shift+Z` / `Ctrl+Shift+Z`：重做逐块合并。
        DiffRedo,
        /// `Cmd+R` / `Ctrl+R`：重新从两侧拉取文件。
        DiffReload,
    ]
);

/// 顶层工具栏高度（对齐设计稿与 `SftpEditorPanel` / `SessionInfoBar`）。
const TOOLBAR_HEIGHT: Pixels = px(28.);
/// 双端来源栏高度（对齐设计稿 36px）。
const SOURCE_BAR_HEIGHT: Pixels = px(36.);
/// 底部状态栏高度（对齐 `SessionStatusBar` 26px）。
const STATUS_BAR_HEIGHT: Pixels = px(26.);
/// Split 模式下中缝操作列固定宽度（46px = 左右边框 + 两个 18px 按钮 + 3px 间距）。
pub(super) const SPLIT_SEAM_WIDTH: Pixels = px(46.);
/// 工具栏小图标尺寸。
const ICON_SIZE: Pixels = px(12.);

/// 哪一侧（视觉上的左 A / 右 B）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

/// 内存撤销栈快照。
#[derive(Clone)]
struct UndoSnapshot {
    left_text: String,
    right_text: String,
    left_dirty: bool,
    right_dirty: bool,
}

/// 读取与解析后的整体状态。
enum DiffReadState {
    Loading,
    ReadyText,
    Binary {
        left_size: usize,
        right_size: usize,
        left_sha256: String,
        right_sha256: String,
        same: bool,
    },
    Failed {
        left_ok: bool,
        right_ok: bool,
        left_summary: SharedString,
        right_summary: SharedString,
        banner: SharedString,
        decode_error: bool,
    },
}

/// 把建好的对比标签页挂进中心区，**紧跟在打开它的宿主标签页后面**（同 `sftp_editor::open_after_host`）。
///
/// 事件订阅通常仍借着宿主实体时调用这里。Dock 重排会回读宿主，必须等当前 effect
/// cycle 结束、宿主的 `Entity::update` 归还之后再挂载，否则会触发 GPUI 的实体重复借用
/// panic。
pub(super) fn open_diff_after_host(
    dock_area: &WeakEntity<DockArea>,
    host: PanelId,
    diff_panel: Entity<FileDiffPanel>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(area) = dock_area.upgrade() else {
        return;
    };
    let panel_id = PanelId::from(diff_panel.entity_id());
    window.defer(cx, move |window, cx| {
        diff_panel.update(cx, |panel, _| panel.host_tab = Some(host));
        area.update(cx, |area, cx| {
            area.add_panel_view(
                panel_handle(diff_panel),
                DockPlacement::Center,
                None,
                window,
                cx,
            );
            let target = area.layout(DockPlacement::Center).and_then(|tree| {
                let node = tree.find_panel_node(host)?;
                let PaneRef::Tabs { panels, .. } = tree.find_node(node)?.kind() else {
                    return None;
                };
                let ix = panels.iter().position(|held| *held == host)?;
                Some(InsertTarget::Tabs {
                    node,
                    ix: Some(ix + 1),
                    activate: true,
                })
            });
            if let Some(target) = target {
                area.move_panel(panel_id, target, window, cx);
            }
        });
    });
}

/// 远程 / 本地文件差异对比标签页。
pub struct FileDiffPanel {
    left: DiffFileEndpoint,
    right: DiffFileEndpoint,
    dock_area: WeakEntity<DockArea>,
    /// 当前对比显示的路径键（喂给 `DiffFile` 与语法高亮）。
    display_path: SharedString,
    language: Option<SharedString>,
    /// 供「更换目标」预填本地目录的路径提示。
    local_dir_hint: Option<SharedString>,

    /// 读取代数，丢弃过期的并发读结果。
    generation: u64,
    read_state: DiffReadState,
    /// 最近一次从两端读到（或写回）的原始字节；换编码与二进制覆盖直接复用，不重复拉取。
    left_bytes: Option<Vec<u8>>,
    right_bytes: Option<Vec<u8>>,
    /// 解码后且可能经过逐块合入的内存正文。
    left_text: String,
    right_text: String,
    /// 磁盘/远端最近一次基线文本（供「还原」整侧放弃未保存修改）。
    left_base_text: String,
    right_base_text: String,
    left_dirty: bool,
    right_dirty: bool,
    saving_left: bool,
    saving_right: bool,
    save_error: Option<SharedString>,
    /// 本次会话是否执行过逐块合入（为 true 且差异归零时展示「已全部合入」横幅而非初始空态卡片）。
    has_merged_activity: bool,
    /// 初始完全一致时，用户是否点击了「查看完整原文」。
    show_full_unchanged: bool,

    encoding: TextEncoding,
    diff_options: DiffOptions,
    soft_wrap: bool,
    show_line_numbers: bool,

    computed: ComputedDiff,
    /// 当前聚焦的变更块索引（0 起数，供工具栏 `第 i / N 处变更` 与 F7 导航）。
    active_change: usize,
    undo_stack: Vec<UndoSnapshot>,
    redo_stack: Vec<UndoSnapshot>,

    /// `gpui-kit::component::diff::DiffState` 实例，跨帧保留。
    diff: Entity<DiffState>,
    group: Option<WeakEntity<TabGroup>>,
    host_tab: Option<PanelId>,
    focus_handle: FocusHandle,
}

impl FileDiffPanel {
    /// 建一个差异对比标签页并立即并发读取左右两侧文件。
    pub fn new(
        left: DiffFileEndpoint,
        right: DiffFileEndpoint,
        dock_area: WeakEntity<DockArea>,
        local_dir_hint: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::build_shell(left, right, dock_area, local_dir_hint, cx);
        this.start_load(window, cx);
        this
    }

    /// 供 `#[gpui_kit::test]` 使用：只搭界面壳子，不触发 tokio 后台线程读盘
    /// （`TestScheduler` 禁止非测试线程唤醒前台任务），由测试主动调用 [`Self::finish_load`]。
    #[cfg(test)]
    fn new_detached(
        left: DiffFileEndpoint,
        right: DiffFileEndpoint,
        dock_area: WeakEntity<DockArea>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build_shell(left, right, dock_area, None, cx)
    }

    fn build_shell(
        left: DiffFileEndpoint,
        right: DiffFileEndpoint,
        dock_area: WeakEntity<DockArea>,
        local_dir_hint: Option<SharedString>,
        cx: &mut Context<Self>,
    ) -> Self {
        let display_path = left.path.clone();
        let language = language_for(&left.name).or_else(|| language_for(&right.name));
        let diff = cx.new(|cx| {
            DiffState::new([], cx)
                .with_mode(DiffMode::Split)
                .with_context_lines(Some(3))
                .with_inline_unit(Some(DiffInlineUnit::Word))
        });

        Self {
            left,
            right,
            dock_area,
            display_path,
            language,
            local_dir_hint,
            generation: 0,
            read_state: DiffReadState::Loading,
            left_bytes: None,
            right_bytes: None,
            left_text: String::new(),
            right_text: String::new(),
            left_base_text: String::new(),
            right_base_text: String::new(),
            left_dirty: false,
            right_dirty: false,
            saving_left: false,
            saving_right: false,
            save_error: None,
            has_merged_activity: false,
            show_full_unchanged: false,
            encoding: TextEncoding::Utf8,
            diff_options: DiffOptions::default(),
            soft_wrap: false,
            show_line_numbers: true,
            computed: ComputedDiff {
                unified_patch: String::new(),
                additions: 0,
                deletions: 0,
                changes: Vec::new(),
                identical: true,
                left_line_ending: LineEnding::None,
                right_line_ending: LineEnding::None,
            },
            active_change: 0,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            diff,
            group: None,
            host_tab: None,
            focus_handle: cx.focus_handle(),
        }
    }

    /// 供右栏智能助手识别当前标签页归属的 SSH 会话（优先取左侧，左侧为本地则取右侧）。
    pub fn session_target(&self) -> Option<SessionTarget> {
        self.left
            .session
            .clone()
            .or_else(|| self.right.session.clone())
    }

    /// 并发拉取左右两侧文件的原始字节。
    fn start_load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.read_state = DiffReadState::Loading;
        self.save_error = None;
        self.left_dirty = false;
        self.right_dirty = false;
        self.has_merged_activity = false;
        self.show_full_unchanged = false;
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.diff.update(cx, |state, cx| state.set_files([], cx));
        cx.notify();

        let left_svc = self.left.service.clone();
        let left_path = self.left.path.to_string();
        let right_svc = self.right.service.clone();
        let right_path = self.right.path.to_string();
        let this = cx.entity().downgrade();

        cx.spawn_in(window, async move |_, cx| {
            let (left_res, right_res) =
                FileDiffService::read_pair(&left_svc, &left_path, &right_svc, &right_path).await;
            _ = this.update_in(cx, |this, _, cx| {
                if this.generation != generation {
                    return;
                }
                this.finish_load(left_res, right_res, cx);
            });
        })
        .detach();
    }

    fn finish_load(
        &mut self,
        left_res: anyhow::Result<Vec<u8>>,
        right_res: anyhow::Result<Vec<u8>>,
        cx: &mut Context<Self>,
    ) {
        match (left_res, right_res) {
            (Ok(l_bytes), Ok(r_bytes)) => {
                self.left.size = Some(l_bytes.len() as u64);
                self.right.size = Some(r_bytes.len() as u64);
                // 任意一侧有 UTF-8 BOM 且当前处于默认 UTF-8 时自动切到 UTF-8 BOM。
                if self.encoding == TextEncoding::Utf8
                    && (TextEncoding::has_utf8_bom(&l_bytes)
                        || TextEncoding::has_utf8_bom(&r_bytes))
                {
                    self.encoding = TextEncoding::Utf8Bom;
                }
                self.left_bytes = Some(l_bytes);
                self.right_bytes = Some(r_bytes);
                self.decode_and_diff(cx);
            }
            (l_res, r_res) => {
                let (left_ok, left_summary, left_err) = match l_res {
                    Ok(bytes) => {
                        let len = bytes.len();
                        self.left.size = Some(len as u64);
                        self.left_bytes = Some(bytes);
                        (
                            true,
                            SharedString::from(format!(
                                "{} ({})",
                                t!("file_diff.side_ready"),
                                human_size(len as u64)
                            )),
                            None,
                        )
                    }
                    Err(err) => {
                        self.left_bytes = None;
                        let msg = format!("{err:#}");
                        (false, SharedString::from(msg.clone()), Some(msg))
                    }
                };
                let (right_ok, right_summary, right_err) = match r_res {
                    Ok(bytes) => {
                        let len = bytes.len();
                        self.right.size = Some(len as u64);
                        self.right_bytes = Some(bytes);
                        (
                            true,
                            SharedString::from(format!(
                                "{} ({})",
                                t!("file_diff.side_ready"),
                                human_size(len as u64)
                            )),
                            None,
                        )
                    }
                    Err(err) => {
                        self.right_bytes = None;
                        let msg = format!("{err:#}");
                        (false, SharedString::from(msg.clone()), Some(msg))
                    }
                };
                let banner = match (left_err, right_err) {
                    (Some(l), Some(r)) => format!("A: {l}\nB: {r}"),
                    (Some(l), None) => format!("{}: {l}", self.left.display_ref()),
                    (None, Some(r)) => format!("{}: {r}", self.right.display_ref()),
                    (None, None) => String::new(),
                };
                self.read_state = DiffReadState::Failed {
                    left_ok,
                    right_ok,
                    left_summary,
                    right_summary,
                    banner: banner.into(),
                    decode_error: false,
                };
                cx.notify();
            }
        }
    }

    /// 用当前 `encoding` 解码已缓存的原始字节并计算差异。换编码不重拉远端。
    fn decode_and_diff(&mut self, cx: &mut Context<Self>) {
        let (Some(l_bytes), Some(r_bytes)) = (self.left_bytes.as_deref(), self.right_bytes.as_deref())
        else {
            return;
        };
        if is_binary(l_bytes) || is_binary(r_bytes) {
            let left_sha256 = sha256_hex(l_bytes);
            let right_sha256 = sha256_hex(r_bytes);
            let same = l_bytes == r_bytes;
            self.read_state = DiffReadState::Binary {
                left_size: l_bytes.len(),
                right_size: r_bytes.len(),
                left_sha256,
                right_sha256,
                same,
            };
            self.diff.update(cx, |state, cx| state.set_files([], cx));
            cx.notify();
            return;
        }

        let left_decoded = self.encoding.decode(l_bytes);
        let right_decoded = self.encoding.decode(r_bytes);
        match (left_decoded, right_decoded) {
            (Some(l_text), Some(r_text)) => {
                if self.language.is_none() {
                    self.language = l_text
                        .lines()
                        .next()
                        .and_then(language_for_shebang)
                        .or_else(|| r_text.lines().next().and_then(language_for_shebang));
                }
                self.left_base_text = l_text.clone();
                self.right_base_text = r_text.clone();
                self.left_text = l_text;
                self.right_text = r_text;
                self.left_dirty = false;
                self.right_dirty = false;
                self.has_merged_activity = false;
                self.undo_stack.clear();
                self.redo_stack.clear();
                self.read_state = DiffReadState::ReadyText;
                self.recompute_diff(None, cx);
            }
            (l_opt, r_opt) => {
                let enc_label = self.encoding.label();
                let left_ok = l_opt.is_some();
                let right_ok = r_opt.is_some();
                let banner = if !left_ok {
                    t!("file_diff.decode_failed_left", encoding => enc_label)
                } else {
                    t!("file_diff.decode_failed_right", encoding => enc_label)
                };
                self.read_state = DiffReadState::Failed {
                    left_ok,
                    right_ok,
                    left_summary: SharedString::from(format!(
                        "{} ({enc_label} · {})",
                        if left_ok {
                            t!("file_diff.side_ready")
                        } else {
                            t!("file_diff.side_failed")
                        },
                        human_size(l_bytes.len() as u64)
                    )),
                    right_summary: SharedString::from(format!(
                        "{} ({enc_label} · {})",
                        if right_ok {
                            t!("file_diff.side_ready")
                        } else {
                            t!("file_diff.side_failed")
                        },
                        human_size(r_bytes.len() as u64)
                    )),
                    banner: banner.into(),
                    decode_error: true,
                };
                self.diff.update(cx, |state, cx| state.set_files([], cx));
                cx.notify();
            }
        }
    }

    /// 根据当前内存 `left_text` / `right_text` 与 `diff_options` 重算并安装到 `DiffState`。
    /// `anchor_line` 用于合并单块后把视口锚定在原行附近，不跳回文件顶部。
    fn recompute_diff(
        &mut self,
        anchor: Option<(DiffSide, usize)>,
        cx: &mut Context<Self>,
    ) {
        self.computed = compute_text_diff(
            self.display_path.as_str(),
            &self.left_text,
            &self.right_text,
            self.diff_options,
        );
        if self.computed.changes.is_empty() {
            self.active_change = 0;
        } else if self.active_change >= self.computed.changes.len() {
            self.active_change = self.computed.changes.len() - 1;
        }

        let files = if self.computed.identical {
            if self.show_full_unchanged || self.has_merged_activity {
                let mut unchanged =
                    DiffFile::unchanged(self.display_path.clone(), &self.right_text);
                if let Some(lang) = &self.language {
                    unchanged = unchanged.with_language(lang.clone());
                }
                vec![unchanged]
            } else {
                Vec::new()
            }
        } else {
            match DiffFile::parse(&self.computed.unified_patch) {
                Ok(mut parsed) => {
                    if let Some(lang) = &self.language {
                        for file in &mut parsed {
                            *file = file.clone().with_language(lang.clone());
                        }
                    }
                    parsed
                }
                Err(_) => Vec::new(),
            }
        };

        let file_path = files.first().map(|f| f.path().clone());
        self.diff.update(cx, |state, cx| {
            state.set_files(files, cx);
            if let (Some(path), Some((side, line))) = (file_path, anchor) {
                let pos = DiffLinePosition::new(path, side, line.max(1));
                if state.has_line(&pos) {
                    state.scroll_to_line(pos, cx);
                }
            }
        });
        cx.notify();
    }

    /// 逐块应用某处变更（仅改内存、压撤销栈、重算 Diff 并锚定行号）。
    fn apply_group(
        &mut self,
        group_index: usize,
        direction: ApplyDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(self.read_state, DiffReadState::ReadyText) {
            return;
        }
        let Some(group) = self.computed.changes.get(group_index).cloned() else {
            return;
        };

        self.undo_stack.push(UndoSnapshot {
            left_text: self.left_text.clone(),
            right_text: self.right_text.clone(),
            left_dirty: self.left_dirty,
            right_dirty: self.right_dirty,
        });
        self.redo_stack.clear();

        let anchor = match direction {
            ApplyDirection::LeftToRight => (
                DiffSide::Modified,
                group.first_right_line.or(group.first_left_line).unwrap_or(1),
            ),
            ApplyDirection::RightToLeft => (
                DiffSide::Original,
                group.first_left_line.or(group.first_right_line).unwrap_or(1),
            ),
        };

        let (next_left, next_right) =
            apply_change(&self.left_text, &self.right_text, &group, direction);
        self.left_text = next_left;
        self.right_text = next_right;
        match direction {
            ApplyDirection::LeftToRight => {
                self.right_dirty = self.right_text != self.right_base_text;
            }
            ApplyDirection::RightToLeft => {
                self.left_dirty = self.left_text != self.left_base_text;
            }
        }
        self.has_merged_activity = true;
        self.save_error = None;
        self.recompute_diff(Some(anchor), cx);

        let target_host = match direction {
            ApplyDirection::LeftToRight => self.right.host_name.clone(),
            ApplyDirection::RightToLeft => self.left.host_name.clone(),
        };
        window.push_notification(
            SharedString::from(t!("file_diff.applied_toast", host => target_host)),
            cx,
        );
    }

    /// 整文件批量合入内存缓冲（仍需点击保存才写远端）。
    fn apply_all(&mut self, direction: ApplyDirection, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.read_state, DiffReadState::ReadyText) || self.computed.changes.is_empty() {
            return;
        }
        let count = self.computed.changes.len();
        self.undo_stack.push(UndoSnapshot {
            left_text: self.left_text.clone(),
            right_text: self.right_text.clone(),
            left_dirty: self.left_dirty,
            right_dirty: self.right_dirty,
        });
        self.redo_stack.clear();

        match direction {
            ApplyDirection::LeftToRight => {
                self.right_text = self.left_text.clone();
                self.right_dirty = self.right_text != self.right_base_text;
            }
            ApplyDirection::RightToLeft => {
                self.left_text = self.right_text.clone();
                self.left_dirty = self.left_text != self.left_base_text;
            }
        }
        self.has_merged_activity = true;
        self.save_error = None;
        self.recompute_diff(None, cx);
        window.push_notification(
            SharedString::from(t!("file_diff.applied_all_toast", count => count)),
            cx,
        );
    }

    fn undo(&mut self, cx: &mut Context<Self>) {
        let Some(prev) = self.undo_stack.pop() else {
            return;
        };
        self.redo_stack.push(UndoSnapshot {
            left_text: self.left_text.clone(),
            right_text: self.right_text.clone(),
            left_dirty: self.left_dirty,
            right_dirty: self.right_dirty,
        });
        self.left_text = prev.left_text;
        self.right_text = prev.right_text;
        self.left_dirty = prev.left_dirty;
        self.right_dirty = prev.right_dirty;
        self.recompute_diff(None, cx);
    }

    fn redo(&mut self, cx: &mut Context<Self>) {
        let Some(next) = self.redo_stack.pop() else {
            return;
        };
        self.undo_stack.push(UndoSnapshot {
            left_text: self.left_text.clone(),
            right_text: self.right_text.clone(),
            left_dirty: self.left_dirty,
            right_dirty: self.right_dirty,
        });
        self.left_text = next.left_text;
        self.right_text = next.right_text;
        self.left_dirty = next.left_dirty;
        self.right_dirty = next.right_dirty;
        self.recompute_diff(None, cx);
    }

    /// 放弃单侧全部未保存合并改动。
    fn revert_side(&mut self, side: Side, cx: &mut Context<Self>) {
        let is_dirty = match side {
            Side::Left => self.left_dirty,
            Side::Right => self.right_dirty,
        };
        if !is_dirty {
            return;
        }
        self.undo_stack.push(UndoSnapshot {
            left_text: self.left_text.clone(),
            right_text: self.right_text.clone(),
            left_dirty: self.left_dirty,
            right_dirty: self.right_dirty,
        });
        self.redo_stack.clear();
        match side {
            Side::Left => {
                self.left_text = self.left_base_text.clone();
                self.left_dirty = false;
            }
            Side::Right => {
                self.right_text = self.right_base_text.clone();
                self.right_dirty = false;
            }
        }
        self.save_error = None;
        self.recompute_diff(None, cx);
    }

    /// 将指定侧的内存正文按当前编码写回远端或本地。
    fn save_side(&mut self, side: Side, window: &mut Window, cx: &mut Context<Self>) {
        let (text, endpoint, saving_flag) = match side {
            Side::Left => (self.left_text.clone(), self.left.clone(), self.saving_left),
            Side::Right => (self.right_text.clone(), self.right.clone(), self.saving_right),
        };
        if saving_flag {
            return;
        }
        let Some(bytes) = self.encoding.encode(&text) else {
            self.save_error = Some(SharedString::from(t!(
                "file_diff.encoding_encode_failed",
                encoding => self.encoding.label()
            )));
            cx.notify();
            return;
        };

        match side {
            Side::Left => self.saving_left = true,
            Side::Right => self.saving_right = true,
        }
        self.save_error = None;
        cx.notify();

        let service = endpoint.service.clone();
        let path = endpoint.path.to_string();
        let host_name = endpoint.host_name.clone();
        let on_saved = endpoint.on_saved.clone();
        let bytes_len = bytes.len();
        let bytes_for_cache = bytes.clone();
        let this = cx.entity().downgrade();

        cx.spawn_in(window, async move |_, cx| {
            let outcome = service.write_bytes(&path, bytes).await;
            _ = this.update_in(cx, |this, window, cx| {
                match side {
                    Side::Left => this.saving_left = false,
                    Side::Right => this.saving_right = false,
                }
                match outcome {
                    Ok(()) => {
                        match side {
                            Side::Left => {
                                this.left_base_text = text;
                                this.left_bytes = Some(bytes_for_cache);
                                this.left.size = Some(bytes_len as u64);
                                this.left_dirty = this.left_text != this.left_base_text;
                            }
                            Side::Right => {
                                this.right_base_text = text;
                                this.right_bytes = Some(bytes_for_cache);
                                this.right.size = Some(bytes_len as u64);
                                this.right_dirty = this.right_text != this.right_base_text;
                            }
                        }
                        if let Some(cb) = on_saved {
                            cb(window, cx);
                        }
                        window.push_notification(
                            SharedString::from(t!(
                                "file_diff.saved_toast",
                                host => host_name,
                                path => path
                            )),
                            cx,
                        );
                    }
                    Err(err) => {
                        this.save_error = Some(SharedString::from(t!(
                            "file_diff.save_failed",
                            error => format!("{err:#}")
                        )));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 二进制文件单向覆盖（弹二次确认框）。
    fn confirm_binary_overwrite(
        &mut self,
        direction: ApplyDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (src, dst, payload) = match direction {
            ApplyDirection::LeftToRight => (
                self.left.display_ref(),
                self.right.display_ref(),
                self.left_bytes.clone(),
            ),
            ApplyDirection::RightToLeft => (
                self.right.display_ref(),
                self.left.display_ref(),
                self.right_bytes.clone(),
            ),
        };
        let Some(bytes) = payload else {
            return;
        };
        let this = cx.weak_entity();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
            let bytes = bytes.clone();
            alert
                .title(t!("file_diff.binary_overwrite_title"))
                .description(SharedString::from(t!(
                    "file_diff.binary_overwrite_desc",
                    src => src.clone(),
                    dst => dst.clone()
                )))
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("file-diff-bin-cancel")
                                .ghost()
                                .label(t!("file_compare.cancel"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("file-diff-bin-confirm")
                                .danger()
                                .label(t!("file_diff.confirm_overwrite"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    if let Some(panel) = this.upgrade() {
                                        panel.update(cx, |panel, cx| {
                                            panel.execute_binary_overwrite(
                                                direction,
                                                bytes.clone(),
                                                window,
                                                cx,
                                            );
                                        });
                                    }
                                }),
                        ),
                )
        });
    }

    fn execute_binary_overwrite(
        &mut self,
        direction: ApplyDirection,
        bytes: Vec<u8>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = match direction {
            ApplyDirection::LeftToRight => self.right.clone(),
            ApplyDirection::RightToLeft => self.left.clone(),
        };
        let service = target.service.clone();
        let path = target.path.to_string();
        let host = target.host_name.clone();
        let on_saved = target.on_saved.clone();
        let this = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, cx| {
            let outcome = service.write_bytes(&path, bytes).await;
            _ = this.update_in(cx, |this, window, cx| match outcome {
                Ok(()) => {
                    if let Some(cb) = on_saved {
                        cb(window, cx);
                    }
                    window.push_notification(
                        SharedString::from(t!("file_diff.saved_toast", host => host, path => path)),
                        cx,
                    );
                    this.start_load(window, cx);
                }
                Err(err) => {
                    this.save_error = Some(SharedString::from(t!(
                        "file_diff.save_failed",
                        error => format!("{err:#}")
                    )));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// 交换左右两侧（端点、原始字节、内存正文与未保存状态整体对调）。
    fn swap_sides(&mut self, cx: &mut Context<Self>) {
        std::mem::swap(&mut self.left, &mut self.right);
        std::mem::swap(&mut self.left_bytes, &mut self.right_bytes);
        std::mem::swap(&mut self.left_text, &mut self.right_text);
        std::mem::swap(&mut self.left_base_text, &mut self.right_base_text);
        std::mem::swap(&mut self.left_dirty, &mut self.right_dirty);
        self.display_path = self.left.path.clone();
        // 撤销栈里的快照也要左右对调，确保交换后 ⌘Z 仍然语义正确。
        for snap in self.undo_stack.iter_mut().chain(self.redo_stack.iter_mut()) {
            std::mem::swap(&mut snap.left_text, &mut snap.right_text);
            std::mem::swap(&mut snap.left_dirty, &mut snap.right_dirty);
        }
        match &mut self.read_state {
            DiffReadState::ReadyText => self.recompute_diff(None, cx),
            DiffReadState::Binary {
                left_size,
                right_size,
                left_sha256,
                right_sha256,
                ..
            } => {
                std::mem::swap(left_size, right_size);
                std::mem::swap(left_sha256, right_sha256);
                cx.notify();
            }
            _ => cx.notify(),
        }
    }

    fn navigate_change(&mut self, delta: isize, cx: &mut Context<Self>) {
        let len = self.computed.changes.len();
        if len == 0 {
            return;
        }
        let next = if delta >= 0 {
            (self.active_change + delta as usize) % len
        } else {
            let back = (-delta) as usize % len;
            (self.active_change + len - back) % len
        };
        self.active_change = next;
        let path = self
            .diff
            .read(cx)
            .files()
            .first()
            .map(|f| f.path().clone());
        if let (Some(path), Some((is_right, line))) =
            (path, self.computed.changes[next].scroll_target())
        {
            let side = if is_right {
                DiffSide::Modified
            } else {
                DiffSide::Original
            };
            self.diff.update(cx, |state, cx| {
                state.scroll_to_line(DiffLinePosition::new(path, side, line), cx);
            });
        }
        cx.notify();
    }

    fn set_mode(&mut self, mode: DiffMode, cx: &mut Context<Self>) {
        self.diff.update(cx, |state, cx| state.set_mode(mode, cx));
        cx.notify();
    }

    fn set_encoding(&mut self, encoding: TextEncoding, cx: &mut Context<Self>) {
        if self.encoding == encoding {
            return;
        }
        self.encoding = encoding;
        if self.left_bytes.is_some() && self.right_bytes.is_some() {
            self.decode_and_diff(cx);
        } else {
            cx.notify();
        }
    }

    fn toggle_ignore_whitespace(&mut self, cx: &mut Context<Self>) {
        self.diff_options.ignore_trailing_whitespace =
            !self.diff_options.ignore_trailing_whitespace;
        if matches!(self.read_state, DiffReadState::ReadyText) {
            self.recompute_diff(None, cx);
        } else {
            cx.notify();
        }
    }

    fn copy_compact_patch(&self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.read_state, DiffReadState::ReadyText) {
            return;
        }
        let patch = export_compact_unified_patch(
            &self.left.display_ref(),
            &self.right.display_ref(),
            &self.left_text,
            &self.right_text,
            3,
        );
        cx.write_to_clipboard(ClipboardItem::new_string(patch));
        window.push_notification(t!("file_diff.patch_copied"), cx);
    }

    /// 在内置代码编辑器 `SftpEditorPanel` 中打开左侧或右侧文件。
    fn open_side_in_editor(&self, side: Side, window: &mut Window, cx: &mut Context<Self>) {
        let endpoint = match side {
            Side::Left => &self.left,
            Side::Right => &self.right,
        };
        if let Some(owner_key) = endpoint.owner_key.as_deref()
            && let Some(existing) =
                find_open_editor(&self.dock_area, owner_key, endpoint.path.as_str(), cx)
        {
            focus_existing_editor(&existing, None, window, cx);
            return;
        }
        let server = ServerIdentity {
            name: endpoint.host_name.clone(),
            address: endpoint.host_address.clone(),
        };
        let on_saved: SavedHandler = endpoint
            .on_saved
            .clone()
            .unwrap_or_else(|| Rc::new(|_, _| {}));
        let owner_key = endpoint.owner_key.clone();
        let editor = cx.new(|cx| {
            let mut panel = SftpEditorPanel::new(
                endpoint.service.clone(),
                endpoint.path.clone(),
                endpoint.name.clone(),
                Some(server),
                endpoint.session.clone(),
                on_saved,
                window,
                cx,
            );
            if let Some(key) = owner_key {
                panel.set_owner_key(key);
            }
            panel
        });
        open_after_host(
            &self.dock_area,
            PanelId::from(cx.entity_id()),
            editor,
            window,
            cx,
        );
    }

    /// 打开 `FileCompareDialog` 更换左侧或右侧对比文件。
    fn open_replace_dialog(&self, side: Side, window: &mut Window, cx: &mut Context<Self>) {
        let current = match side {
            Side::Left => self.left.clone(),
            Side::Right => self.right.clone(),
        };
        let targets = self
            .dock_area
            .upgrade()
            .map(|area| super::terminal::file_compare_targets(&area, None, cx))
            .unwrap_or_default();
        let default_local = match &self.local_dir_hint {
            Some(dir) if !dir.is_empty() => {
                SharedString::from(format!("{}/{}", dir.trim_end_matches(['/', '\\']), current.name))
            }
            _ => {
                if current.is_local {
                    current.path.clone()
                } else {
                    SharedString::default()
                }
            }
        };
        let panel = cx.entity().downgrade();
        FileCompareDialog::open_replace(
            current,
            targets,
            default_local,
            Rc::new(move |new_endpoint, window, app| {
                if let Some(panel) = panel.upgrade() {
                    panel.update(app, |this, cx| {
                        match side {
                            Side::Left => this.left = new_endpoint,
                            Side::Right => this.right = new_endpoint,
                        }
                        this.display_path = this.left.path.clone();
                        this.language = language_for(&this.left.name)
                            .or_else(|| language_for(&this.right.name));
                        this.start_load(window, cx);
                    });
                }
            }),
            window,
            cx,
        );
    }

    /// 关闭标签页：存在未保存合并修改时先二次确认。
    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.left_dirty && !self.right_dirty {
            self.close_now(window, cx);
            return;
        }
        let this = cx.weak_entity();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let discard = this.clone();
            alert
                .title(t!("file_diff.close_dirty_title"))
                .description(t!("file_diff.close_dirty_desc"))
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("file-diff-close-cancel")
                                .ghost()
                                .label(t!("file_compare.cancel"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("file-diff-close-discard")
                                .danger()
                                .label(t!("file_diff.close_discard"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    if let Some(panel) = discard.upgrade() {
                                        panel.update(cx, |panel, cx| panel.close_now(window, cx));
                                    }
                                }),
                        ),
                )
        });
    }

    fn close_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panel = PanelId::from(cx.entity_id());
        let host = self.host_tab;
        let Some(group) = self.group.clone() else {
            return;
        };
        window.defer(cx, move |window, cx| {
            _ = group.update(cx, |group, cx| {
                if let Some(host) = host
                    && group
                        .active_panel(cx)
                        .is_some_and(|active| active.panel_id(cx) == panel)
                    && let Some(ix) = group
                        .panels()
                        .iter()
                        .position(|held| held.panel_id(cx) == host)
                {
                    group.select_tab(ix, window, cx);
                }
                group.close_panel(panel, cx);
            });
        });
    }

    // ─── 视图片段 ──────────────────────────────────────────────────────────

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mode = self.diff.read(cx).mode();
        let inline = self.diff.read(cx).inline_unit();
        let wrap = self.soft_wrap;
        let nums = self.show_line_numbers;
        let ignore_ws = self.diff_options.ignore_trailing_whitespace;
        let total = self.computed.changes.len();
        let ready = matches!(self.read_state, DiffReadState::ReadyText);
        let has_changes = ready && total > 0;
        let can_undo = ready && !self.undo_stack.is_empty();
        let can_redo = ready && !self.redo_stack.is_empty();
        let loading = matches!(self.read_state, DiffReadState::Loading);

        let panel_opts = cx.entity().downgrade();
        let panel_apply = cx.entity().downgrade();

        h_flex()
            .flex_shrink_0()
            .h(TOOLBAR_HEIGHT)
            .w_full()
            .items_center()
            .justify_between()
            .gap_2()
            .px_2()
            .bg(palette::recessed(cx))
            .border_b_1()
            .border_color(cx.theme().border)
            .text_xs()
            .text_color(palette::idle(cx))
            // 左段：+N -M 胶囊 + 变更计数 + 上/下一处 + 撤销/重做
            .child(
                h_flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .px_1p5()
                            .py(px(1.))
                            .rounded(px(4.))
                            .bg(palette::surface(cx))
                            .font_family(cx.theme().mono_font_family.clone())
                            .font_semibold()
                            .child(
                                div()
                                    .text_color(cx.theme().success)
                                    .child(format!("+{}", self.computed.additions)),
                            )
                            .child(
                                div()
                                    .text_color(cx.theme().danger)
                                    .child(format!("−{}", self.computed.deletions)),
                            ),
                    )
                    .child(
                        div()
                            .text_color(cx.theme().muted_foreground)
                            .child(if total > 0 {
                                SharedString::from(t!(
                                    "file_diff.change_counter",
                                    current => self.active_change + 1,
                                    total => total
                                ))
                            } else {
                                SharedString::from(t!("file_diff.zero_changes"))
                            }),
                    )
                    .child(toolbar_divider(cx))
                    .child(
                        Button::new("file-diff-prev")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::ChevronUp).with_size(ICON_SIZE))
                            .label(t!("file_diff.prev_change"))
                            .tooltip(t!("file_diff.prev_change_tooltip"))
                            .disabled(!has_changes)
                            .on_click(cx.listener(|this, _, _, cx| this.navigate_change(-1, cx))),
                    )
                    .child(
                        Button::new("file-diff-next")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::ChevronDown).with_size(ICON_SIZE))
                            .label(t!("file_diff.next_change"))
                            .tooltip(t!("file_diff.next_change_tooltip"))
                            .disabled(!has_changes)
                            .on_click(cx.listener(|this, _, _, cx| this.navigate_change(1, cx))),
                    )
                    .child(toolbar_divider(cx))
                    .child(
                        Button::new("file-diff-undo")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::Undo2).with_size(ICON_SIZE))
                            .label(t!("file_diff.undo"))
                            .tooltip(t!("file_diff.undo_tooltip"))
                            .disabled(!can_undo)
                            .on_click(cx.listener(|this, _, _, cx| this.undo(cx))),
                    )
                    .child(
                        Button::new("file-diff-redo")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::Redo2).with_size(ICON_SIZE))
                            .tooltip(t!("file_diff.redo_tooltip"))
                            .disabled(!can_redo)
                            .on_click(cx.listener(|this, _, _, cx| this.redo(cx))),
                    ),
            )
            // 右段：并排/单列分段 + 语言 + 编码 + 选项 + 重载 + 全部应用
            .child(
                h_flex()
                    .items_center()
                    .gap_1p5()
                    .child(self.render_mode_segmented(mode, cx))
                    .when_some(self.language.clone(), |this, lang| {
                        this.child(
                            div()
                                .flex_shrink_0()
                                .px_1p5()
                                .rounded(px(4.))
                                .bg(cx.theme().secondary)
                                .text_color(cx.theme().secondary_foreground)
                                .font_family(cx.theme().mono_font_family.clone())
                                .child(lang),
                        )
                    })
                    .child(
                        EditorEncodingMenu::new("file-diff-encoding", self.encoding)
                            .on_change(cx.listener(|this, enc, _, cx| this.set_encoding(*enc, cx))),
                    )
                    .child(
                        Button::new("file-diff-options")
                            .outline()
                            .xsmall()
                            .icon(Icon::new(IconName::Settings2).with_size(ICON_SIZE))
                            .label(t!("file_diff.options"))
                            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                                let p1 = panel_opts.clone();
                                let p2 = panel_opts.clone();
                                let p3 = panel_opts.clone();
                                let p4 = panel_opts.clone();
                                let p5 = panel_opts.clone();
                                let p6 = panel_opts.clone();
                                let p7 = panel_opts.clone();
                                let p8 = panel_opts.clone();
                                menu.item(
                                    PopupMenuItem::new(t!("file_diff.opt_soft_wrap"))
                                        .checked(wrap)
                                        .on_click(move |_, _, cx| {
                                            if let Some(p) = p1.upgrade() {
                                                p.update(cx, |this, cx| {
                                                    this.soft_wrap = !this.soft_wrap;
                                                    cx.notify();
                                                });
                                            }
                                        }),
                                )
                                .item(
                                    PopupMenuItem::new(t!("file_diff.opt_line_numbers"))
                                        .checked(nums)
                                        .on_click(move |_, _, cx| {
                                            if let Some(p) = p2.upgrade() {
                                                p.update(cx, |this, cx| {
                                                    this.show_line_numbers =
                                                        !this.show_line_numbers;
                                                    cx.notify();
                                                });
                                            }
                                        }),
                                )
                                .item(
                                    PopupMenuItem::new(t!("file_diff.opt_ignore_ws"))
                                        .checked(ignore_ws)
                                        .on_click(move |_, _, cx| {
                                            if let Some(p) = p3.upgrade() {
                                                p.update(cx, |this, cx| {
                                                    this.toggle_ignore_whitespace(cx);
                                                });
                                            }
                                        }),
                                )
                                .separator()
                                .item(
                                    PopupMenuItem::new(t!("file_diff.opt_inline_word"))
                                        .checked(inline == Some(DiffInlineUnit::Word))
                                        .on_click(move |_, _, cx| {
                                            if let Some(p) = p4.upgrade() {
                                                p.update(cx, |this, cx| {
                                                    this.diff.update(cx, |s, cx| {
                                                        s.set_inline_unit(
                                                            Some(DiffInlineUnit::Word),
                                                            cx,
                                                        )
                                                    });
                                                });
                                            }
                                        }),
                                )
                                .item(
                                    PopupMenuItem::new(t!("file_diff.opt_inline_char"))
                                        .checked(inline == Some(DiffInlineUnit::Character))
                                        .on_click(move |_, _, cx| {
                                            if let Some(p) = p5.upgrade() {
                                                p.update(cx, |this, cx| {
                                                    this.diff.update(cx, |s, cx| {
                                                        s.set_inline_unit(
                                                            Some(DiffInlineUnit::Character),
                                                            cx,
                                                        )
                                                    });
                                                });
                                            }
                                        }),
                                )
                                .item(
                                    PopupMenuItem::new(t!("file_diff.opt_inline_none"))
                                        .checked(inline.is_none())
                                        .on_click(move |_, _, cx| {
                                            if let Some(p) = p6.upgrade() {
                                                p.update(cx, |this, cx| {
                                                    this.diff.update(cx, |s, cx| {
                                                        s.set_inline_unit(None, cx)
                                                    });
                                                });
                                            }
                                        }),
                                )
                                .separator()
                                .item(
                                    PopupMenuItem::new(t!("file_diff.opt_expand_all")).on_click(
                                        move |_, _, cx| {
                                            if let Some(p) = p7.upgrade() {
                                                p.update(cx, |this, cx| {
                                                    this.diff.update(cx, |s, cx| {
                                                        s.expand_unchanged(cx)
                                                    });
                                                });
                                            }
                                        },
                                    ),
                                )
                                .item(
                                    PopupMenuItem::new(t!("file_diff.opt_collapse_all")).on_click(
                                        move |_, _, cx| {
                                            if let Some(p) = p8.upgrade() {
                                                p.update(cx, |this, cx| {
                                                    this.diff.update(cx, |s, cx| {
                                                        s.collapse_unchanged(cx)
                                                    });
                                                });
                                            }
                                        },
                                    ),
                                )
                            }),
                    )
                    .child(
                        Button::new("file-diff-reload")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(AppIcon::RefreshCw).with_size(ICON_SIZE))
                            .tooltip(t!("file_diff.reload_tooltip"))
                            .disabled(loading || self.saving_left || self.saving_right)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.start_load(window, cx);
                            })),
                    )
                    .child(
                        Button::new("file-diff-apply-all")
                            .outline()
                            .xsmall()
                            .label(t!("file_diff.apply_all"))
                            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                                let p1 = panel_apply.clone();
                                let p2 = panel_apply.clone();
                                let p3 = panel_apply.clone();
                                menu.item(
                                    PopupMenuItem::new(t!("file_diff.apply_all_to_right"))
                                        .disabled(!has_changes)
                                        .on_click(move |_, window, cx| {
                                            if let Some(p) = p1.upgrade() {
                                                p.update(cx, |this, cx| {
                                                    this.apply_all(
                                                        ApplyDirection::LeftToRight,
                                                        window,
                                                        cx,
                                                    )
                                                });
                                            }
                                        }),
                                )
                                .item(
                                    PopupMenuItem::new(t!("file_diff.apply_all_to_left"))
                                        .disabled(!has_changes)
                                        .on_click(move |_, window, cx| {
                                            if let Some(p) = p2.upgrade() {
                                                p.update(cx, |this, cx| {
                                                    this.apply_all(
                                                        ApplyDirection::RightToLeft,
                                                        window,
                                                        cx,
                                                    )
                                                });
                                            }
                                        }),
                                )
                                .separator()
                                .item(
                                    PopupMenuItem::new(t!("file_diff.copy_patch"))
                                        .disabled(!ready)
                                        .on_click(move |_, window, cx| {
                                            if let Some(p) = p3.upgrade() {
                                                p.update(cx, |this, cx| {
                                                    this.copy_compact_patch(window, cx)
                                                });
                                            }
                                        }),
                                )
                            }),
                    ),
            )
    }

    fn render_mode_segmented(&self, mode: DiffMode, cx: &mut Context<Self>) -> impl IntoElement {
        let seg_btn = |id: &'static str,
                       target: DiffMode,
                       icon: AppIcon,
                       label: SharedString,
                       cx: &mut Context<Self>| {
            let active = mode == target;
            div()
                .id(id)
                .h(px(18.))
                .px_1p5()
                .rounded(px(3.5))
                .flex()
                .items_center()
                .gap_1()
                .cursor_pointer()
                .when(active, |this| {
                    this.bg(cx.theme().secondary)
                        .font_medium()
                        .text_color(cx.theme().foreground)
                })
                .when(!active, |this| {
                    this.text_color(cx.theme().muted_foreground)
                        .hover(|s| s.text_color(cx.theme().foreground))
                })
                .on_click(cx.listener(move |this, _, _, cx| this.set_mode(target, cx)))
                .child(Icon::new(icon).with_size(px(11.)))
                .child(label)
        };

        h_flex()
            .h(px(22.))
            .p(px(1.))
            .rounded(px(5.))
            .bg(cx.theme().tab_bar)
            .border_1()
            .border_color(cx.theme().border)
            .child(seg_btn(
                "file-diff-mode-split",
                DiffMode::Split,
                AppIcon::Columns2,
                SharedString::from(t!("file_diff.mode_split")),
                cx,
            ))
            .child(seg_btn(
                "file-diff-mode-unified",
                DiffMode::Unified,
                AppIcon::Rows2,
                SharedString::from(t!("file_diff.mode_unified")),
                cx,
            ))
    }

    /// 36px 双端来源栏（Split 模式严格 1fr | 46px 中缝 | 1fr；Unified 模式合为单行）。
    fn render_source_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let mode = self.diff.read(cx).mode();
        if mode == DiffMode::Unified {
            return self.render_unified_source_bar(cx).into_any_element();
        }
        h_flex()
            .flex_shrink_0()
            .h(SOURCE_BAR_HEIGHT)
            .w_full()
            .items_stretch()
            .bg(cx.theme().tab_bar)
            .border_b_1()
            .border_color(cx.theme().border)
            .child(self.render_source_side(Side::Left, cx))
            .child(
                div()
                    .w(SPLIT_SEAM_WIDTH)
                    .flex_shrink_0()
                    .h_full()
                    .bg(palette::recessed(cx))
                    .border_l_1()
                    .border_r_1()
                    .border_color(cx.theme().border)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        Button::new("file-diff-swap")
                            .outline()
                            .xsmall()
                            .icon(Icon::new(AppIcon::ArrowLeftRight).with_size(ICON_SIZE))
                            .tooltip(t!("file_diff.swap_tooltip"))
                            .on_click(cx.listener(|this, _, _, cx| this.swap_sides(cx))),
                    ),
            )
            .child(self.render_source_side(Side::Right, cx))
            .into_any_element()
    }

    fn render_source_side(&self, side: Side, cx: &mut Context<Self>) -> impl IntoElement {
        let (endpoint, dirty, saving) = match side {
            Side::Left => (&self.left, self.left_dirty, self.saving_left),
            Side::Right => (&self.right, self.right_dirty, self.saving_right),
        };
        let (tag_label, tag_color) = match side {
            Side::Left => (t!("file_diff.side_a_tag"), cx.theme().danger),
            Side::Right => (t!("file_diff.side_b_tag"), cx.theme().success),
        };
        let source_icon = if endpoint.is_local {
            Icon::new(AppIcon::Laptop)
                .with_size(ICON_SIZE)
                .text_color(palette::teal())
        } else {
            Icon::new(AppIcon::Server)
                .with_size(ICON_SIZE)
                .text_color(if side == Side::Left {
                    palette::sky()
                } else {
                    palette::teal()
                })
        };
        let path_copy = endpoint.path.clone();
        let meta_text = match (endpoint.size, endpoint.modified.as_deref()) {
            (Some(sz), Some(m)) => Some(format!("{} · {m}", human_size(sz))),
            (Some(sz), None) => Some(human_size(sz)),
            (None, Some(m)) => Some(m.to_string()),
            (None, None) => None,
        };
        let blue = palette::blue();
        let save_variant = ButtonCustomVariant::new(cx)
            .color(blue)
            .foreground(palette::on_accent())
            .hover(blue.lighten(0.08))
            .active(blue.darken(0.08));

        let side_ix: usize = match side {
            Side::Left => 0,
            Side::Right => 1,
        };

        h_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .px_2p5()
            .items_center()
            .justify_between()
            .gap_1p5()
            .when(dirty, |this| this.bg(palette::amber().opacity(0.08)))
            // 左信息：A/B 标签 + 主机图标 + 主机名 + 地址 + 路径 + 未保存胶囊
            .child(
                h_flex()
                    .min_w_0()
                    .items_center()
                    .gap_1p5()
                    .text_xs()
                    .child(
                        div()
                            .flex_shrink_0()
                            .px_1()
                            .py(px(1.))
                            .rounded(px(3.))
                            .bg(tag_color.opacity(0.14))
                            .border_1()
                            .border_color(tag_color.opacity(0.28))
                            .text_size(px(10.))
                            .font_semibold()
                            .text_color(tag_color)
                            .child(SharedString::from(tag_label)),
                    )
                    .child(source_icon.flex_shrink_0())
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_semibold()
                            .text_color(cx.theme().foreground)
                            .child(endpoint.host_name.clone()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_color(palette::idle(cx))
                            .child(endpoint.host_address.clone()),
                    )
                    .child(div().flex_shrink_0().text_color(cx.theme().border).child("|"))
                    .child(
                        div()
                            .id(("file-diff-path", side_ix))
                            .min_w_0()
                            .truncate()
                            .cursor(CursorStyle::PointingHand)
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_color(cx.theme().muted_foreground)
                            .hover(|s| s.text_color(cx.theme().foreground))
                            .tooltip(move |window, cx| {
                                Tooltip::new(SharedString::from(t!(
                                    "sftp_editor.copy_path_tooltip"
                                )))
                                .build(window, cx)
                            })
                            .on_click(move |_, window, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    path_copy.to_string(),
                                ));
                                window.push_notification(t!("sftp_editor.path_copied"), cx);
                            })
                            .child(endpoint.path.clone()),
                    )
                    .when(dirty, |this| {
                        this.child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_1()
                                .px_1p5()
                                .py(px(1.))
                                .rounded_full()
                                .bg(palette::amber().opacity(0.14))
                                .border_1()
                                .border_color(palette::amber().opacity(0.32))
                                .text_size(px(10.5))
                                .font_semibold()
                                .text_color(palette::amber())
                                .child(
                                    div()
                                        .size(px(5.))
                                        .rounded_full()
                                        .bg(palette::amber()),
                                )
                                .child(SharedString::from(t!("file_diff.unsaved_pill"))),
                        )
                    }),
            )
            // 右操作：干净态显示大小 + ✎ 编辑 + 更换；脏态显示 还原 + 保存左侧/右侧
            .child(if dirty {
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1()
                    .child(
                        Button::new(("file-diff-revert", side_ix))
                            .ghost()
                            .xsmall()
                            .label(t!("file_diff.revert"))
                            .disabled(saving)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.revert_side(side, cx);
                            })),
                    )
                    .child(
                        Button::new(("file-diff-save", side_ix))
                            .custom(save_variant)
                            .xsmall()
                            .bg(blue)
                            .rounded(px(4.))
                            .label(if saving {
                                t!("file_diff.saving")
                            } else if side == Side::Left {
                                t!("file_diff.save_left")
                            } else {
                                t!("file_diff.save_right")
                            })
                            .disabled(saving)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.save_side(side, window, cx);
                            })),
                    )
                    .into_any_element()
            } else {
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1()
                    .text_size(px(11.))
                    .text_color(palette::idle(cx))
                    .when_some(meta_text, |row, meta| row.child(meta))
                    .child(
                        Button::new(("file-diff-edit", side_ix))
                            .ghost()
                            .xsmall()
                            .icon(
                                Icon::new(AppIcon::Pencil)
                                    .with_size(ICON_SIZE)
                                    .text_color(palette::sky()),
                            )
                            .tooltip(t!("file_diff.edit_side_tooltip"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_side_in_editor(side, window, cx);
                            })),
                    )
                    .child(
                        Button::new(("file-diff-replace", side_ix))
                            .ghost()
                            .xsmall()
                            .label(t!("file_diff.change_side"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_replace_dialog(side, window, cx);
                            })),
                    )
                    .into_any_element()
            })
    }

    fn render_unified_source_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let blue = palette::blue();
        let save_variant = ButtonCustomVariant::new(cx)
            .color(blue)
            .foreground(palette::on_accent())
            .hover(blue.lighten(0.08))
            .active(blue.darken(0.08));

        h_flex()
            .flex_shrink_0()
            .h(SOURCE_BAR_HEIGHT)
            .w_full()
            .px_3()
            .items_center()
            .justify_between()
            .gap_2()
            .bg(cx.theme().tab_bar)
            .border_b_1()
            .border_color(cx.theme().border)
            .text_xs()
            .child(
                h_flex()
                    .min_w_0()
                    .items_center()
                    .gap_1p5()
                    .child(side_badge("A", cx.theme().danger))
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_semibold()
                            .text_color(cx.theme().foreground)
                            .child(self.left.host_name.clone()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_color(cx.theme().muted_foreground)
                            .child(self.left.path.clone()),
                    )
                    .when(self.left_dirty, |this| {
                        this.child(
                            div()
                                .flex_shrink_0()
                                .text_color(palette::amber())
                                .child(format!("● {}", t!("file_diff.unsaved_pill"))),
                        )
                    })
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_bold()
                            .text_color(palette::teal())
                            .child("↔"),
                    )
                    .child(side_badge("B", cx.theme().success))
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_semibold()
                            .text_color(cx.theme().foreground)
                            .child(self.right.host_name.clone()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_color(cx.theme().muted_foreground)
                            .child(self.right.path.clone()),
                    )
                    .when(self.right_dirty, |this| {
                        this.child(
                            div()
                                .flex_shrink_0()
                                .text_color(palette::amber())
                                .child(format!("● {}", t!("file_diff.unsaved_pill"))),
                        )
                    }),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1()
                    .when(self.left_dirty, |this| {
                        this.child(
                            Button::new("file-diff-uni-save-left")
                                .custom(save_variant.clone())
                                .xsmall()
                                .bg(blue)
                                .rounded(px(4.))
                                .label(t!("file_diff.save_left"))
                                .disabled(self.saving_left)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.save_side(Side::Left, window, cx)
                                })),
                        )
                    })
                    .when(self.right_dirty, |this| {
                        this.child(
                            Button::new("file-diff-uni-save-right")
                                .custom(save_variant)
                                .xsmall()
                                .bg(blue)
                                .rounded(px(4.))
                                .label(t!("file_diff.save_right"))
                                .disabled(self.saving_right)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.save_side(Side::Right, window, cx)
                                })),
                        )
                    })
                    .child(
                        Button::new("file-diff-uni-swap")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(AppIcon::ArrowLeftRight).with_size(ICON_SIZE))
                            .tooltip(t!("file_diff.swap_tooltip"))
                            .on_click(cx.listener(|this, _, _, cx| this.swap_sides(cx))),
                    ),
            )
    }

    fn render_merged_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !matches!(self.read_state, DiffReadState::ReadyText)
            || !self.computed.identical
            || !self.has_merged_activity
        {
            return None;
        }
        let hint = if self.left_dirty || self.right_dirty {
            t!("file_diff.merged_banner_dirty")
        } else {
            t!("file_diff.merged_banner_clean")
        };
        Some(
            h_flex()
                .flex_shrink_0()
                .w_full()
                .px_3()
                .py_1p5()
                .items_center()
                .justify_between()
                .gap_2()
                .bg(palette::teal().opacity(0.11))
                .border_b_1()
                .border_color(palette::teal().opacity(0.28))
                .text_xs()
                .child(
                    h_flex()
                        .min_w_0()
                        .items_center()
                        .gap_1p5()
                        .child(
                            Icon::new(IconName::Check)
                                .with_size(px(13.))
                                .text_color(palette::teal())
                                .flex_shrink_0(),
                        )
                        .child(
                            div()
                                .font_semibold()
                                .text_color(cx.theme().foreground)
                                .child(SharedString::from(t!("file_diff.merged_banner_title"))),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_color(cx.theme().muted_foreground)
                                .child(SharedString::from(hint)),
                        ),
                )
                .when(!self.undo_stack.is_empty(), |this| {
                    this.child(
                        Button::new("file-diff-banner-undo")
                            .outline()
                            .xsmall()
                            .icon(Icon::new(IconName::Undo2).with_size(ICON_SIZE))
                            .label(t!("file_diff.undo"))
                            .on_click(cx.listener(|this, _, _, cx| this.undo(cx))),
                    )
                })
                .into_any_element(),
        )
    }

    /// 构建主 `Diff` 视图（含 Split 46px 中缝操作列 + Unified 回退 `gutter_markers`）。
    fn render_diff_surface(&self, cx: &mut Context<Self>) -> AnyElement {
        let mode = self.diff.read(cx).mode();
        let changes = Rc::new(self.computed.changes.clone());
        let panel_weak = cx.entity().downgrade();
        let is_unchanged = self.computed.identical;

        let mut diff_view = Diff::new(&self.diff)
            .w_full()
            .h(relative(1.))
            .border_0()
            .header_visible(false)
            .line_number(self.show_line_numbers)
            .soft_wrap(self.soft_wrap)
            .hover_highlight(DiffHoverHighlight::Line)
            .change_indicator(DiffChangeIndicator::Signs)
            .split_ratio(0.5);

        if mode == DiffMode::Split {
            let changes_seam = changes.clone();
            let panel_seam = panel_weak.clone();
            diff_view = diff_view
                .split_seam_width(SPLIT_SEAM_WIDTH)
                .render_split_seam(move |row: &DiffSplitRow, _, cx| {
                    render_split_seam_cell(row, &changes_seam, &panel_seam, cx)
                });
        } else if !is_unchanged && mode == DiffMode::Unified {
            let file_path = self
                .diff
                .read(cx)
                .files()
                .first()
                .map(|f| f.path().clone())
                .unwrap_or_else(|| self.display_path.clone());
            let mut markers = Vec::with_capacity(changes.len() * 2);
            for group in changes.iter() {
                if let Some(line) = group.first_left_line {
                    markers.push(
                        DiffGutterMarker::new(
                            ("uni-a2b", group.index),
                            DiffLinePosition::new(file_path.clone(), DiffSide::Original, line),
                        )
                        .with_label(SharedString::from(t!("file_diff.apply_left_to_right_tip"))),
                    );
                }
                if let Some(line) = group.first_right_line {
                    markers.push(
                        DiffGutterMarker::new(
                            ("uni-b2a", group.index),
                            DiffLinePosition::new(file_path.clone(), DiffSide::Modified, line),
                        )
                        .with_label(SharedString::from(t!("file_diff.apply_right_to_left_tip"))),
                    );
                }
            }
            let changes_uni = changes.clone();
            let panel_uni = panel_weak;
            diff_view = diff_view
                .gutter_markers(markers)
                .render_gutter_marker(move |marker, _, cx| {
                    let side = marker.position().side();
                    let line = marker.position().line();
                    let found = changes_uni.iter().find(|g| match side {
                        DiffSide::Original => g.first_left_line == Some(line),
                        DiffSide::Modified => g.first_right_line == Some(line),
                    });
                    let Some(group) = found else {
                        return div().into_any_element();
                    };
                    let idx = group.index;
                    let (dir, glyph, tone, tip) = match side {
                        DiffSide::Original => (
                            ApplyDirection::LeftToRight,
                            "→",
                            palette::teal(),
                            t!("file_diff.apply_left_to_right_tip"),
                        ),
                        DiffSide::Modified => (
                            ApplyDirection::RightToLeft,
                            "←",
                            palette::sky(),
                            t!("file_diff.apply_right_to_left_tip"),
                        ),
                    };
                    let panel = panel_uni.clone();
                    seam_action_button(
                        ("uni-marker", idx * 2 + usize::from(side == DiffSide::Modified)),
                        glyph,
                        tone,
                        SharedString::from(tip),
                        move |window, cx| {
                            if let Some(p) = panel.upgrade() {
                                p.update(cx, |this, cx| this.apply_group(idx, dir, window, cx));
                            }
                        },
                        cx,
                    )
                    .into_any_element()
                });
        }

        div().flex_1().min_h_0().w_full().child(diff_view).into_any_element()
    }

    /// 完全一致卡片（支持点击「查看完整原文」与「重新检查」）。
    fn render_identical_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let size = self.left.size.unwrap_or(self.left_text.len() as u64);
        let sha = self
            .left_bytes
            .as_deref()
            .map(|b| sha256_short(&sha256_hex(b)))
            .unwrap_or_else(|| "—".to_string());
        let eol = format!(
            "{} / {}",
            self.computed.left_line_ending.label(),
            self.computed.right_line_ending.label()
        );
        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .items_center()
            .justify_center()
            .p_6()
            .child(
                v_flex()
                    .w(px(420.))
                    .items_center()
                    .gap_2p5()
                    .child(
                        div()
                            .size(px(44.))
                            .rounded(px(12.))
                            .bg(cx.theme().success.opacity(0.14))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                Icon::new(IconName::Check)
                                    .with_size(px(20.))
                                    .text_color(cx.theme().success),
                            ),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_semibold()
                            .text_color(cx.theme().foreground)
                            .child(SharedString::from(t!("file_diff.identical_title"))),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_center()
                            .text_color(cx.theme().muted_foreground)
                            .child(SharedString::from(t!(
                                "file_diff.identical_desc",
                                left => self.left.display_ref(),
                                right => self.right.display_ref()
                            ))),
                    )
                    .child(
                        v_flex()
                            .w_full()
                            .mt_1()
                            .p_2p5()
                            .gap_1p5()
                            .rounded(cx.theme().radius)
                            .bg(palette::recessed(cx))
                            .border_1()
                            .border_color(cx.theme().border)
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_xs()
                            .child(meta_kv_row(
                                t!("file_diff.meta_size"),
                                format!("{} ({} B)", human_size(size), size),
                                cx.theme().foreground,
                                cx,
                            ))
                            .child(meta_kv_row(
                                t!("file_diff.meta_sha256"),
                                sha,
                                palette::teal(),
                                cx,
                            ))
                            .child(meta_kv_row(
                                t!("file_diff.meta_eol"),
                                eol,
                                cx.theme().foreground,
                                cx,
                            )),
                    )
                    .child(
                        h_flex()
                            .mt_2()
                            .gap_2()
                            .child(
                                Button::new("file-diff-view-full")
                                    .outline()
                                    .small()
                                    .label(t!("file_diff.view_full_source"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_full_unchanged = true;
                                        this.recompute_diff(None, cx);
                                    })),
                            )
                            .child(
                                Button::new("file-diff-recheck")
                                    .outline()
                                    .small()
                                    .label(t!("file_diff.recheck"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.start_load(window, cx);
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// 二进制文件对比卡片。
    fn render_binary_card(
        &self,
        left_size: usize,
        right_size: usize,
        left_sha: &str,
        right_sha: &str,
        same: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let delta = right_size as i64 - left_size as i64;
        let right_size_label = if delta == 0 {
            human_size(right_size as u64)
        } else if delta > 0 {
            format!("{} (+{})", human_size(right_size as u64), human_size(delta as u64))
        } else {
            format!(
                "{} (−{})",
                human_size(right_size as u64),
                human_size(delta.unsigned_abs())
            )
        };
        let accent = if same {
            cx.theme().success
        } else {
            palette::amber()
        };

        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .items_center()
            .justify_center()
            .p_6()
            .child(
                v_flex()
                    .w(px(440.))
                    .items_center()
                    .gap_2p5()
                    .child(
                        div()
                            .size(px(44.))
                            .rounded(px(12.))
                            .bg(accent.opacity(0.15))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                Icon::new(AppIcon::FileDiff)
                                    .with_size(px(20.))
                                    .text_color(accent),
                            ),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_semibold()
                            .text_color(cx.theme().foreground)
                            .child(SharedString::from(if same {
                                t!("file_diff.binary_title_same")
                            } else {
                                t!("file_diff.binary_title_diff")
                            })),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_center()
                            .text_color(cx.theme().muted_foreground)
                            .child(SharedString::from(t!("file_diff.binary_desc"))),
                    )
                    .child(
                        v_flex()
                            .w_full()
                            .mt_1()
                            .p_2p5()
                            .gap_1p5()
                            .rounded(cx.theme().radius)
                            .bg(palette::recessed(cx))
                            .border_1()
                            .border_color(cx.theme().border)
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_xs()
                            .child(meta_kv_row(
                                format!("A · {}", self.left.host_name),
                                human_size(left_size as u64),
                                cx.theme().danger,
                                cx,
                            ))
                            .child(meta_kv_row(
                                t!("file_diff.meta_sha256"),
                                sha256_short(left_sha),
                                cx.theme().foreground,
                                cx,
                            ))
                            .child(div().h(px(1.)).w_full().bg(cx.theme().border))
                            .child(meta_kv_row(
                                format!("B · {}", self.right.host_name),
                                right_size_label,
                                cx.theme().success,
                                cx,
                            ))
                            .child(meta_kv_row(
                                t!("file_diff.meta_sha256"),
                                sha256_short(right_sha),
                                if same {
                                    palette::teal()
                                } else {
                                    palette::amber()
                                },
                                cx,
                            )),
                    )
                    .when(!same, |this| {
                        this.child(
                            h_flex()
                                .mt_2()
                                .gap_2()
                                .child(
                                    Button::new("file-diff-bin-a2b")
                                        .outline()
                                        .small()
                                        .label(t!("file_diff.binary_overwrite_right"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.confirm_binary_overwrite(
                                                ApplyDirection::LeftToRight,
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    Button::new("file-diff-bin-b2a")
                                        .outline()
                                        .small()
                                        .label(t!("file_diff.binary_overwrite_left"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.confirm_binary_overwrite(
                                                ApplyDirection::RightToLeft,
                                                window,
                                                cx,
                                            );
                                        })),
                                ),
                        )
                    }),
            )
            .into_any_element()
    }

    /// 读取或解码失败卡片。
    fn render_failed_card(
        &self,
        left_ok: bool,
        right_ok: bool,
        left_summary: &SharedString,
        right_summary: &SharedString,
        banner: &SharedString,
        decode_error: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let blue = palette::blue();
        let gbk_variant = ButtonCustomVariant::new(cx)
            .color(blue)
            .foreground(palette::on_accent())
            .hover(blue.lighten(0.08))
            .active(blue.darken(0.08));

        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .items_center()
            .justify_center()
            .p_6()
            .child(
                v_flex()
                    .w(px(460.))
                    .gap_3()
                    .child(
                        h_flex()
                            .w_full()
                            .items_start()
                            .gap_2()
                            .p_2p5()
                            .rounded(cx.theme().radius)
                            .bg(cx.theme().danger.opacity(0.12))
                            .border_1()
                            .border_color(cx.theme().danger.opacity(0.30))
                            .text_xs()
                            .text_color(cx.theme().danger)
                            .child(
                                Icon::new(IconName::TriangleAlert)
                                    .with_size(px(14.))
                                    .flex_shrink_0(),
                            )
                            .child(div().min_w_0().child(banner.clone())),
                    )
                    .child(
                        v_flex()
                            .w_full()
                            .p_2p5()
                            .gap_1p5()
                            .rounded(cx.theme().radius)
                            .bg(palette::recessed(cx))
                            .border_1()
                            .border_color(cx.theme().border)
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_xs()
                            .child(meta_kv_row(
                                format!("● A · {}", self.left.host_name),
                                left_summary.clone(),
                                if left_ok {
                                    cx.theme().success
                                } else {
                                    cx.theme().danger
                                },
                                cx,
                            ))
                            .child(meta_kv_row(
                                format!("● B · {}", self.right.host_name),
                                right_summary.clone(),
                                if right_ok {
                                    cx.theme().success
                                } else {
                                    cx.theme().danger
                                },
                                cx,
                            )),
                    )
                    .child(
                        h_flex()
                            .justify_center()
                            .gap_2()
                            .when(decode_error && self.encoding != TextEncoding::Gbk, |this| {
                                this.child(
                                    Button::new("file-diff-try-gbk")
                                        .custom(gbk_variant)
                                        .small()
                                        .bg(blue)
                                        .rounded(cx.theme().radius)
                                        .label("GBK")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.set_encoding(TextEncoding::Gbk, cx);
                                        })),
                                )
                            })
                            .child(
                                Button::new("file-diff-retry")
                                    .outline()
                                    .small()
                                    .label(t!("file_diff.retry"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.start_load(window, cx);
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_status_bar(&self, cx: &App) -> impl IntoElement {
        let pair_label = format!("{} ↔ {}", self.left.protocol, self.right.protocol);
        let eol_label = t!(
            "file_diff.status_eol",
            left => self.computed.left_line_ending.label(),
            right => self.computed.right_line_ending.label()
        );
        h_flex()
            .flex_shrink_0()
            .h(STATUS_BAR_HEIGHT)
            .w_full()
            .px_2p5()
            .items_center()
            .justify_between()
            .bg(palette::recessed(cx))
            .border_t_1()
            .border_color(cx.theme().border)
            .text_size(px(11.))
            .text_color(palette::idle(cx))
            .child(
                h_flex()
                    .items_center()
                    .gap_3()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .size(px(6.))
                                    .rounded_full()
                                    .bg(palette::teal())
                                    .flex_shrink_0(),
                            )
                            .child(pair_label),
                    )
                    .child(SharedString::from(eol_label))
                    .child(SharedString::from(t!("file_diff.status_hint"))),
            )
            .child(SharedString::from(t!("file_diff.status_shortcuts")))
    }
}

/// 渲染 Split 模式下 46px 中缝操作列的一行（供 `Diff::render_split_seam` 与单测复用）。
fn render_split_seam_cell(
    row: &DiffSplitRow,
    changes: &Rc<Vec<DiffChangeGroup>>,
    panel: &WeakEntity<FileDiffPanel>,
    cx: &App,
) -> AnyElement {
    let base = div()
        .w(SPLIT_SEAM_WIDTH)
        .h_full()
        .border_l_1()
        .border_r_1()
        .border_color(cx.theme().border)
        .flex()
        .items_center()
        .justify_center()
        .gap(px(3.));

    if !row.is_changed() {
        return base.bg(palette::recessed(cx)).into_any_element();
    }

    let first_group = changes
        .iter()
        .find(|g| g.matches_split_first_row(row.original_line(), row.modified_line()));

    let Some(group) = first_group else {
        // 多行差异块的后续行：中缝画一条干净的 2px 垂直延续指示线。
        return base
            .bg(palette::surface(cx))
            .child(
                div()
                    .w(px(2.))
                    .h_full()
                    .bg(cx.theme().border.opacity(0.65)),
            )
            .into_any_element();
    };

    let idx = group.index;
    let kind = group.kind();
    let (left_glyph, left_tone, left_tip) = match kind {
        DiffChangeKind::PureAddition => (
            "✕",
            cx.theme().danger,
            SharedString::from(t!("file_diff.remove_right_tip")),
        ),
        _ => (
            "→",
            palette::teal(),
            SharedString::from(t!("file_diff.apply_left_to_right_tip")),
        ),
    };
    let (right_glyph, right_tone, right_tip) = match kind {
        DiffChangeKind::PureDeletion => (
            "✕",
            cx.theme().danger,
            SharedString::from(t!("file_diff.remove_left_tip")),
        ),
        _ => (
            "←",
            palette::sky(),
            SharedString::from(t!("file_diff.apply_right_to_left_tip")),
        ),
    };

    let p_left = panel.clone();
    let p_right = panel.clone();

    base.bg(palette::surface(cx))
        .child(seam_action_button(
            ("seam-a2b", idx),
            left_glyph,
            left_tone,
            left_tip,
            move |window, cx| {
                if let Some(p) = p_left.upgrade() {
                    p.update(cx, |this, cx| {
                        this.apply_group(idx, ApplyDirection::LeftToRight, window, cx)
                    });
                }
            },
            cx,
        ))
        .child(seam_action_button(
            ("seam-b2a", idx),
            right_glyph,
            right_tone,
            right_tip,
            move |window, cx| {
                if let Some(p) = p_right.upgrade() {
                    p.update(cx, |this, cx| {
                        this.apply_group(idx, ApplyDirection::RightToLeft, window, cx)
                    });
                }
            },
            cx,
        ))
        .into_any_element()
}

/// 18×18px 中缝 / marker 操作按钮（公共样式，与 `sftp_editor` 编辑器未保存对比共用）。
pub(super) fn seam_action_button(
    id: (&'static str, usize),
    glyph: &'static str,
    tone: Hsla,
    tooltip: SharedString,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
    _cx: &App,
) -> impl IntoElement {
    div()
        .id(id)
        .size(px(18.))
        .rounded(px(4.))
        .bg(tone.opacity(0.14))
        .border_1()
        .border_color(tone.opacity(0.32))
        .flex()
        .items_center()
        .justify_center()
        .cursor(CursorStyle::PointingHand)
        .text_size(px(11.))
        .font_semibold()
        .text_color(tone)
        .hover(move |s| s.bg(tone).text_color(palette::on_accent()))
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_click(window, cx);
        })
        .child(glyph)
}

fn toolbar_divider(cx: &App) -> impl IntoElement {
    div()
        .flex_shrink_0()
        .w(px(1.))
        .h(px(13.))
        .bg(cx.theme().border)
}

fn side_badge(label: &'static str, color: Hsla) -> impl IntoElement {
    div()
        .flex_shrink_0()
        .px_1()
        .py(px(1.))
        .rounded(px(3.))
        .bg(color.opacity(0.14))
        .border_1()
        .border_color(color.opacity(0.28))
        .text_size(px(10.))
        .font_semibold()
        .text_color(color)
        .child(label)
}

fn meta_kv_row(
    label: impl Into<SharedString>,
    value: impl Into<SharedString>,
    value_color: Hsla,
    cx: &App,
) -> impl IntoElement {
    h_flex()
        .w_full()
        .justify_between()
        .gap_2()
        .child(
            div()
                .flex_shrink_0()
                .text_color(palette::idle(cx))
                .child(label.into()),
        )
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_color(value_color)
                .child(value.into()),
        )
}

impl EventEmitter<PanelEvent> for FileDiffPanel {}

impl Focusable for FileDiffPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        if matches!(self.read_state, DiffReadState::ReadyText) && !self.computed.identical {
            self.diff.read(cx).focus_handle(cx)
        } else {
            self.focus_handle.clone()
        }
    }
}

impl BasePanel for FileDiffPanel {
    fn panel_name(&self) -> &'static str {
        "FileDiffPanel"
    }

    fn on_added_to(
        &mut self,
        group: WeakEntity<TabGroup>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.group = Some(group);
        cx.focus_self(window);
        cx.notify();
    }
}

impl Panel for FileDiffPanel {
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dirty = self.left_dirty || self.right_dirty;
        let tab_label = SharedString::from(t!("file_diff.tab_title", name => self.left.name));
        h_flex()
            .items_center()
            .gap_1p5()
            .child(
                Icon::new(AppIcon::FileDiff)
                    .with_size(px(13.))
                    .flex_shrink_0()
                    .text_color(palette::teal()),
            )
            .child(div().min_w_0().truncate().child(tab_label))
            .when(dirty, |this| {
                this.child(
                    div()
                        .flex_shrink_0()
                        .size(px(6.))
                        .rounded_full()
                        .bg(palette::amber()),
                )
            })
            .child(
                Button::new("file-diff-close")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Close)
                    .tooltip(t!("file_diff.close_tab"))
                    .accessibility_id(t!("file_diff.close_tab"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        cx.stop_propagation();
                        this.close(window, cx);
                    })),
            )
    }

    fn title_suffix(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        Some(super::SessionGroupPanel::tab_bar_create_button(
            cx.entity_id(),
            cx,
        ))
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for FileDiffPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body: AnyElement = match &self.read_state {
            DiffReadState::Loading => div()
                .flex_1()
                .min_h_0()
                .w_full()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(SharedString::from(t!("file_diff.loading")))
                .into_any_element(),
            DiffReadState::ReadyText => {
                if self.computed.identical
                    && !self.show_full_unchanged
                    && !self.has_merged_activity
                {
                    self.render_identical_card(cx)
                } else {
                    self.render_diff_surface(cx)
                }
            }
            DiffReadState::Binary {
                left_size,
                right_size,
                left_sha256,
                right_sha256,
                same,
            } => self.render_binary_card(
                *left_size,
                *right_size,
                &left_sha256.clone(),
                &right_sha256.clone(),
                *same,
                cx,
            ),
            DiffReadState::Failed {
                left_ok,
                right_ok,
                left_summary,
                right_summary,
                banner,
                decode_error,
            } => self.render_failed_card(
                *left_ok,
                *right_ok,
                &left_summary.clone(),
                &right_summary.clone(),
                &banner.clone(),
                *decode_error,
                cx,
            ),
        };

        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .track_focus(&self.focus_handle)
            .key_context("FileDiff")
            .on_action(cx.listener(|this, _: &DiffPrevChange, _, cx| {
                this.navigate_change(-1, cx);
            }))
            .on_action(cx.listener(|this, _: &DiffNextChange, _, cx| {
                this.navigate_change(1, cx);
            }))
            .on_action(cx.listener(|this, _: &DiffUndo, _, cx| this.undo(cx)))
            .on_action(cx.listener(|this, _: &DiffRedo, _, cx| this.redo(cx)))
            .on_action(cx.listener(|this, _: &DiffReload, window, cx| {
                this.start_load(window, cx);
            }))
            .child(self.render_toolbar(cx))
            .child(self.render_source_bar(cx))
            .when_some(self.save_error.clone(), |this, reason| {
                this.child(
                    h_flex()
                        .w_full()
                        .flex_shrink_0()
                        .items_start()
                        .gap_1p5()
                        .px_3()
                        .py_1p5()
                        .bg(cx.theme().danger.opacity(0.12))
                        .border_b_1()
                        .border_color(cx.theme().danger.opacity(0.30))
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .child(
                            Icon::new(IconName::TriangleAlert)
                                .with_size(px(12.))
                                .flex_shrink_0(),
                        )
                        .child(div().min_w_0().child(reason)),
                )
            })
            .children(self.render_merged_banner(cx))
            .child(body)
            .child(self.render_status_bar(cx))
    }
}

#[cfg(test)]
#[path = "../../tests/ui/panels/file_diff.rs"]
mod tests;
