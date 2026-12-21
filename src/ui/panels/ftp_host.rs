//! 独立 FTP 会话面板：一台 `HostKind::Ftp` 主机开出来的那个标签页。
//!
//! 形状和 [`super::DockedSftpPanel`] 同构 —— 都只是一个把
//! [`SftpPanel`] 铺成整页的壳 —— 拨号那一侧不同：
//!
//! - **认证用账号密码**。FTP 协议没有"密钥 / Agent"那两档认证 —— 表单里
//!   FTP 主机的认证下拉只给"密码"。
//! - **信任的是证书，不是主机密钥**。FTPS 的证书系统证书库认就直接连；不认
//!   （自签名、内网 CA、过期……）就弹 [`CertTrustDialog`]，点头之后按指纹记进
//!   和 SSH 主机密钥同一张信任库；库里钉过指纹却对不上（服务器重装系统换了
//!   证书）弹的是同一只框的"替换还是拒绝"形态，替换即更新那条记录。规则见
//!   [`crate::ftp::tls`]。明文 FTP 没有这一步。
//! - **走 suppaftp，不走 russh**。拨号、TLS、登录与连接池见 [`crate::ftp::client`]。
//!
//! 与 [`super::DockedSftpPanel`] 的关系是"同一种壳，两种芯"：
//! 渲染 / 文件面板本都一样，只是构造里把 [`FtpService`] 作为
//! [`crate::service::FileService::Ftp`] 喂给 [`SftpPanel`]，面板里
//! 那枚徽标就会标成 "FTP" / "FTPS" 而不是 "SFTP"。

use gpui_kit::component::{
    ActiveTheme as _, IconName, Sizable as _,
    button::{Button, ButtonVariants as _},
    dock::{BasePanel, DockArea, Panel, PanelEvent, PanelId, TabGroup},
    h_flex, v_flex,
};
use gpui_kit::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    WeakEntity, Window, div, px,
};
use rust_i18n::t;

use super::file_diff::open_diff_after_host;
use super::sftp_editor::open_after_host;
use super::{SessionEvent, SftpPanel, SftpPanelEvent};
use crate::ui::dialogs::FileCompareSessionTarget;
use crate::{
    ftp::tls::{CertInfo, CertTrust},
    host::Host,
    service::{FileService, FtpService, TrustedHostService},
    ui::{
        dialogs::{CertTrustDialog, TrustDecision, TrustDecisionHandler},
        theme::palette,
    },
};

/// 标签页上那个颜色点的直径，和别的会话同一档。
const TAB_DOT_SIZE: gpui_kit::Pixels = px(6.);

/// 独立 FTP 会话。握着那条 FTP 连接，开着它的文件面板铺满整页。
pub struct DockedFtpPanel {
    host: Host,
    /// 连没连上。连接本身由 [`FtpService`] 自己的连接池管，这一侧只记一个结论。
    service_connected: bool,
    /// 正在拨号中。"再连一次"那颗按钮靠它知道要灰着。
    connecting: bool,
    /// FTP 文件栏。永远开着，撑满整个标签页。
    sftp_panel: Entity<SftpPanel>,
    /// 所在 Dock。编辑器面板要从 SFTP 栏里开进中心区时经它。
    dock_area: WeakEntity<DockArea>,
    focus_handle: FocusHandle,
    /// 上一次报出去的存活状态。
    alive: bool,
}

impl EventEmitter<PanelEvent> for DockedFtpPanel {}
impl EventEmitter<SessionEvent> for DockedFtpPanel {}

impl Focusable for DockedFtpPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl DockedFtpPanel {
    /// 开一条独立 FTP 会话：面板一建好就把拨号调起来。
    pub fn new(
        host: Host,
        dock_area: WeakEntity<DockArea>,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<Self> {
        cx.new(|cx| {
            let sftp_panel = SftpPanel::new(host.clone(), window, cx);
            sftp_panel.update(cx, |panel, _| panel.bind_dock_area(dock_area.clone()));
            let mut this = Self {
                host,
                service_connected: false,
                connecting: false,
                sftp_panel: sftp_panel.clone(),
                dock_area,
                focus_handle: cx.focus_handle(),
                alive: false,
            };
            sftp_panel.update(cx, |panel, cx| panel.set_open(true, window, cx));
            Self::subscribe_sftp(&sftp_panel, window, cx);
            this.connect(window, cx);
            this
        })
    }

    /// 这条会话还活着吗：FTP 通道开起来了就算连着。
    pub fn alive(&self, _cx: &App) -> bool {
        self.alive
    }

    pub(crate) fn file_compare_target(
        &self,
        exclude: Option<gpui_kit::EntityId>,
        cx: &App,
    ) -> Option<FileCompareSessionTarget> {
        super::terminal::file_compare_target_for_service(
            &self.host,
            &self.sftp_panel,
            self.alive,
            exclude,
            cx,
        )
    }

    // ─── 拨号 ──────────────────────────────────────────────────────────────

    /// 拨 FTP：选路、拨号、TLS、登录，一步到位（见 [`FtpService::connect`]）。
    ///
    /// FTPS 的流程与独立 SFTP 那一段同形：查信任库 → 决定钉不钉指纹 → 先连一次 →
    /// 证书不被系统认 → 弹确认框（库里没有是首次信任，钉过却对不上是"替换还是
    /// 拒绝"）→ 用户点头后钉住指纹再连。
    /// 其余失败（网络不通、密码错）只摆原因 + 一颗"再连一次"，
    /// 不回落本机（见 [`super::DockedSftpPanel`] 上"不回落"的同一个理由）。
    fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.connecting {
            return;
        }
        self.connecting = true;
        cx.notify();
        let host = self.host.clone();
        let panel = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, cx| {
            let hostname = host.hostname.trim().to_string();
            let port = host.port;
            let secure = host.ftp.security.is_secure();
            let pinned = match secure {
                true => TrustedHostService::open()
                    .fingerprint_for(&hostname, port)
                    .await
                    .ok()
                    .flatten(),
                false => None,
            };
            let trust = CertTrust {
                pinned: pinned.clone(),
                ..CertTrust::default()
            };

            match FtpService::connect(&host, trust.clone()).await {
                Ok(service) => {
                    if pinned.is_some() {
                        TrustedHostService::open().touch(&hostname, port).await.ok();
                    }
                    _ = panel.update_in(cx, |this, window, cx| this.attach(service, window, cx));
                }
                Err(error) => {
                    // 证书被拒：拿被拒的那张弹框 —— 有没有旧指纹决定是"首次信任"
                    // 还是"替换还是拒绝"（见 [`CertTrustDialog`]）。被拒槽是空的
                    // 说明失败与证书无关（网络、密码……），只摆原因。
                    let rejected = trust.rejected();
                    _ = panel.update_in(cx, |this, window, cx| match rejected {
                        Some(info) => this.show_trust_dialog(host.clone(), info, window, cx),
                        None => this.finish_error(format!("{error:#}"), window, cx),
                    });
                }
            }
        })
        .detach();
    }

    /// 证书被拒时那只确认框：首次信任 / 证书变更两种形态（由 `info.old_fingerprint`
    /// 区分，见 [`CertTrustDialog`]）。接受就钉住这张证书的指纹再连一次（落库 ——
    /// 首次勾了"保存"才落，变更必然落，`save` 对已有记录是更新指纹）；拒绝就把
    /// 那句提示挂进面板空状态，变更形态下旧记录原样保留。
    fn show_trust_dialog(
        &mut self,
        host: Host,
        info: CertInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let panel = cx.entity().downgrade();
        let replace = info.old_fingerprint.is_some();
        let accept_info = info.clone();
        let handler: TrustDecisionHandler = std::rc::Rc::new(move |decision, win, app| {
            let panel = panel.clone();
            match decision {
                TrustDecision::Accept { save } => {
                    let info = accept_info.clone();
                    let host = host.clone();
                    win.spawn(app, async move |cx| {
                        if save {
                            TrustedHostService::open().save(&info.key_info()).await.ok();
                        }
                        // "仅本次"也钉住这一个指纹：一次会话里每条数据通道都要再握手，
                        // 用户看过、点过头的只是这一张（见 [`CertTrust::pinned`]）。
                        let trust = CertTrust::pinned(info.fingerprint.clone());
                        let outcome = FtpService::connect(&host, trust).await;
                        _ = panel.update_in(cx, |this, window, cx| match outcome {
                            Ok(service) => this.attach(service, window, cx),
                            Err(error) => this.finish_error(format!("{error:#}"), window, cx),
                        });
                    })
                    .detach();
                }
                TrustDecision::Reject => {
                    let note = if replace {
                        t!("ftp_host.replace_rejected")
                    } else {
                        t!("ftp_host.trust_rejected")
                    };
                    _ = panel.update(app, |this, cx| {
                        this.connecting = false;
                        this.sftp_panel.update(cx, |panel, cx| {
                            panel.note_error(SharedString::from(note), cx);
                        });
                        this.set_alive(false, cx);
                        cx.notify();
                    });
                }
            }
        });
        CertTrustDialog::open(&info, handler, window, cx);
    }

    /// 连上了：把服务交给文件面板，颜色点亮起来。
    fn attach(&mut self, service: FtpService, window: &mut Window, cx: &mut Context<Self>) {
        self.connecting = false;
        self.service_connected = true;
        self.sftp_panel.update(cx, |panel, cx| {
            panel.attach(Some(FileService::Ftp(service)), None, window, cx);
        });
        self.set_alive(true, cx);
        cx.notify();
    }

    /// 拨号 / 服务构造失败的收尾：原因摆进面板空状态，颜色点记灰。
    fn finish_error(&mut self, error: String, window: &mut Window, cx: &mut Context<Self>) {
        self.connecting = false;
        self.service_connected = false;
        self.sftp_panel.update(cx, |panel, cx| {
            panel.attach(None, Some(SharedString::from(error.clone())), window, cx)
        });
        self.set_alive(false, cx);
        cx.notify();
    }

    /// 存活状态翻面了就报一声，没变就不报 —— 和终端、独立 SFTP 同一条口径。
    fn set_alive(&mut self, alive: bool, cx: &mut Context<Self>) {
        if self.alive == alive {
            return;
        }
        self.alive = alive;
        cx.emit(SessionEvent::LivenessChanged);
    }

    // ─── 子面板 ────────────────────────────────────────────────────────────

    /// 面板向外报的事。与 [`super::DockedSftpPanel`] 同一组事件被翻译成
    /// 本面板自己的动作 —— `SendCommand` / `SetHeight` 同样没有终端可发，
    /// `Reconnect` 就是重新拨一次。
    fn subscribe_sftp(sftp_panel: &Entity<SftpPanel>, window: &mut Window, cx: &mut Context<Self>) {
        cx.subscribe_in(
            sftp_panel,
            window,
            |this: &mut Self, _, event: &SftpPanelEvent, window, cx| match event {
                SftpPanelEvent::Close => this.close(window, cx),
                SftpPanelEvent::Reconnect => {
                    this.service_connected = false;
                    this.connecting = false;
                    this.connect(window, cx);
                }
                SftpPanelEvent::OpenEditor(editor) => {
                    // 编辑页开在**本标签页**后面，而不是所有标签页的末尾
                    // （见 [`open_after_host`]）。
                    open_after_host(
                        &this.dock_area,
                        PanelId::from(cx.entity_id()),
                        editor.clone(),
                        window,
                        cx,
                    );
                }
                SftpPanelEvent::OpenDiff(diff) => {
                    open_diff_after_host(
                        &this.dock_area,
                        PanelId::from(cx.entity_id()),
                        diff.clone(),
                        window,
                        cx,
                    );
                }
                // 独立面板没有自己的 `Host` 快照可更新，也没有终端可发命令：
                // 收藏夹写在库里的那一份才是真相，下一次开面板时重读就有了。
                SftpPanelEvent::SendCommand(_)
                | SftpPanelEvent::SetHeight(_)
                | SftpPanelEvent::HostChanged(_)
                // 提权按钮只在 SFTP 通道上出现，这里收不到。
                | SftpPanelEvent::Elevate(_) => {}
            },
        )
        .detach();
    }

    /// 关掉自己这个标签页。同 SFTP：走 `DockArea::remove_panel`，帧末执行。
    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dock_area) = self.dock_area.upgrade() else {
            return;
        };
        let panel = cx.entity().clone();
        window.defer(cx, move |window, cx| {
            let _ = dock_area.update(cx, |area, cx| area.remove_panel(panel, window, cx));
        });
    }
}

impl BasePanel for DockedFtpPanel {
    fn panel_name(&self) -> &'static str {
        "DockedFtpPanel"
    }

    fn on_added_to(
        &mut self,
        _: WeakEntity<TabGroup>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.focus_self(window);
        cx.notify();
    }

    fn on_removed(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.alive = false;
        cx.emit(SessionEvent::Ended);
    }
}

impl Panel for DockedFtpPanel {
    /// 标签页和别的会话一致：一颗颜色点、会话名、一个 "FTP" / "FTPS" 的小尾巴、关闭。
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .items_center()
            .gap_1p5()
            .child(
                div()
                    .flex_shrink_0()
                    .size(TAB_DOT_SIZE)
                    .rounded_full()
                    .bg(match self.alive {
                        true => palette::green(),
                        false => palette::idle(cx),
                    }),
            )
            .child(div().min_w_0().truncate().child(self.host.name.clone()))
            .child(
                div()
                    .text_xs()
                    .text_color(palette::teal())
                    .child(self.host.ftp.security.label()),
            )
            .child(
                Button::new("ftp-host-panel-close")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Close)
                    .tooltip(t!("ftp_host.close_session"))
                    .accessibility_id(t!("ftp_host.close_session"))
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

impl Render for DockedFtpPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .id("ftp-host-panel")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().background)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(self.sftp_panel.clone()),
            )
    }
}
