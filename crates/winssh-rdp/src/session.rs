//! RDP（远程桌面协议）连接层：照着一台 [`Host`] 连上远端桌面，把画面帧递
//! 给 GPUI，再把界面上的键鼠与剪贴板送回对端。
//!
//! 协议整套交给 IronRDP（`ironrdp` 门面 + `ironrdp-tokio` + `ironrdp-tls`）。
//! 这个模块负责把它的状态机接上应用的既有两个世界：
//!
//! - **拨号**（[`transport`]）：直连还是先经 SOCKS5 代理，按 [`winssh_proxy`]
//!   那一档决定 —— 和 SSH / VNC 同一套规则。
//! - **连接序列**：`connect_begin` → TLS 升级 → `connect_finalize`
//!   （CredSSP/NLA 在 `connect_finalize` 里、由 `ironrdp-tokio` 驱动）。
//!   连它带后面的会话循环跑在**这条会话自己的线程**上（[`RdpSession::connect`]），
//!   不进应用级 tokio runtime 的 spawn —— `ironrdp-tokio` 的 `Framed` 用带生命
//!   周期的 GAT future 套状态机，rustc 在高阶生命周期下证不出整条循环的
//!   `Send`（上游 `ironrdp-client` 同样从不在多线程 runtime 上 spawn 它，
//!   一律 `block_on`）。线程里一个 current-thread runtime 就够一条桌面连接，
//!   界面与循环之间只靠 mpsc / oneshot 通道说话，通道跨 executor 无碍。
//! - **会话循环**（[`run`]）：照 `ironrdp-client` 的 `active_session` 移植，
//!   但输出不是它那套 `RdpOutputEvent`，而是 GPUI 认得的
//!   [`RdpOutput::Frame`]（`RenderImage`）。反激活-再激活序列、动态改分辨率、
//!   剪贴板回程都在这里。
//!
//! 画面：`DecodedImage` 按 **`PixelFormat::BgrX32`** 建 —— 字节序恰好是 GPUI
//! 纹理要的 BGRA，不做换序，但填充字节 X 必须转成不透明 alpha。
//! GraphicsUpdate 只记损伤；有帧标记时在 End 提交，无标记更新等待短暂
//! 接收间隙并检查未完成的协议包。发布时只重建损伤盖到的 tile
//! （[`super::tiles`]），干净格子的 GPU 纹理常驻复用。完整快照最多挂一张，
//! 慢窗口不阻塞解码，也不积压旧画面。
//!
//! 图形管线：协商了 GFX（MS-RDPEGFX）时，服务器改走 H.264 表面流：
//! [`GraphicsPipelineClient`] 挂在 Drdynvc 上，ActiveStage 每条 PDU 后自动
//! 把解码结果合成进画布并报损伤，走的还是同一条 tile 呈现路。H.264 解码
//! 按平台：macOS VideoToolbox（[`super::videotoolbox`]）、Windows Media
//! Foundation（ironrdp-egfx-native），其余平台暂无 AVC 档。服务器不支持
//! GFX 或解码器建不起来时，自动落回 RemoteFX/位图那条路。
//!
//! 指针：连接时报了 Pointer / LargePointer 能力，服务器就不把光标画进桌面，
//! 而是单独发光标位图。这些更新在帧边界适配拼好整包后就被截下
//! （[`process_graphics_frame`]），由 [`super::pointer`] 解成
//! [`RdpOutput::Cursor`]，不进 ActiveStage。面板把它交给平台当系统光标：
//! 位置由本地鼠标决定，形状、隐藏、反色都跟着远端 —— mstsc 的做法。
//!
//! 键鼠：面板把 GPUI 事件翻成 [`Operation`]（见 [`super::keyboard`]），这里
//! 统一喂给 `Database` 换成 fast-path 输入事件 —— 去重、自动重复、
//! `release_all` 由 `Database` 兜底。
//!
//! 剪贴板：[`super::clipboard::GpuiClipboard`] 作为 CLIPRDR 的后端挂在静态
//! 通道上，正文与 GPUI 剪贴板之间的来回在 [`RdpInput::Clipboard`] 与
//! [`RdpOutput::Clipboard`] 上走；文件复制（见 [`super::file_copy`]）走
//! [`RdpInput::ClipboardFiles`] / [`RdpInput::SaveRemoteFiles`] 与
//! [`RdpOutput::Files`]。剪贴板这一路出的错一律只记日志、不断会话 ——
//! 上游 `ironrdp-client` 在这里一路 `?`，一次不合规的文件请求就断线。
//!
//! 声音：`audio` 那档开着时报 `enable_audio_playback`（不落
//! `INFO_NOAUDIOPLAYBACK` 旗），并挂三条通道 —— 静态 RDPSND（老服务器的
//! 回退）与 AUDIO_PLAYBACK_DVC / AUDIO_PLAYBACK_LOSSY_DVC（Windows 8 起
//! 优先走的动态通道）。三条共享同一个 cpal 播放后端
//! （[`super::audio::SharedPlayback`]），解码出的音频直接进本地默认输出
//! 设备，不经 GPUI，会话循环只承担 wave 块的解码（约 10µs/块）。
//! 另外**必须**陪挂一条空的 RDPDR（设备重定向）静态通道：Windows 没见到它
//! 就不给这条会话建"远程音频"设备，三条声音通道全程一个字节都收不到
//! （见 [`attach_audio`]）。
//!
//! 不支持的（有意）：麦克风重定向（MS-RDPEAI）、驱动器重定向、智能卡、
//! UDP 多传输、Kerberos（NTLM 够用，Kerberos 要 KDC 配置，走不到）。

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow};
use futures::FutureExt as _;
use gpui_kit::SharedString;
use ironrdp_cliprdr::backend::ClipboardMessage;
use ironrdp_cliprdr::pdu::{ClipboardFormat, ClipboardFormatId};
use ironrdp_cliprdr::{Cliprdr, CliprdrClient};
use ironrdp_connector::connection_activation::{
    ConnectionActivationSequence, ConnectionActivationState,
};
use ironrdp_connector::{
    ClientConnector, ConnectionResult, ConnectorError, ConnectorErrorKind, Credentials,
    DesktopSize, Sequence as _, ServerName,
};
use ironrdp_core::{ReadCursor, WriteBuf, decode, decode_cursor, encode_vec};
use ironrdp_displaycontrol::client::DisplayControlClient;
use ironrdp_displaycontrol::pdu::MonitorLayoutEntry;
use ironrdp_dvc::DrdynvcClient;
use ironrdp_egfx::client::{BitmapUpdate, GraphicsPipelineClient, GraphicsPipelineHandler};
use ironrdp_egfx::decode::H264Decoder;
use ironrdp_egfx::pdu::CapabilitySet;
use ironrdp_graphics::image_processing::PixelFormat;
use ironrdp_input::{Database, Operation};
use ironrdp_pdu::fast_path::{
    EncryptionFlags, FastPathHeader, FastPathUpdatePdu, Fragmentation, UpdateCode,
};
use ironrdp_pdu::gcc::{ChannelName, KeyboardType};
use ironrdp_pdu::geometry::InclusiveRectangle;
use ironrdp_pdu::rdp::capability_sets::{MajorPlatformType, client_codecs_capabilities};
use ironrdp_pdu::rdp::client_info::{CompressionType, TimezoneInfo};
use ironrdp_pdu::rdp::headers::{ShareControlHeader, ShareControlPdu, ShareDataPdu};
use ironrdp_pdu::surface_commands::FrameAction;
use ironrdp_pdu::{Action, PduResult, mcs, x224::X224};
use ironrdp_rdpdr::{NoopRdpdrBackend, Rdpdr};
use ironrdp_rdpsnd::client::{DVC_CHANNEL_NAME, LOSSY_DVC_CHANNEL_NAME, Rdpsnd, RdpsndDvcState};
use ironrdp_session::image::DecodedImage;
use ironrdp_session::{
    ActiveStage, ActiveStageBuilder, ActiveStageOutput, GracefulDisconnectReason,
};
use ironrdp_svc::{
    CompressionCondition, SvcClientProcessor, SvcMessage, SvcProcessor, SvcProcessorMessages,
};
use ironrdp_tls::upgrade as tls_upgrade;
use ironrdp_tokio::reqwest::ReqwestNetworkClient;
use ironrdp_tokio::{
    FramedWrite, TokioFramed, connect_begin, connect_finalize, mark_as_upgraded, split_tokio_framed,
};
use rust_i18n::t;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;

use super::audio::{self, SharedPlayback};
use super::clipboard::{GpuiClipboard, LocalClipboard};
use super::file_copy::FileCopyEvent;
use super::file_copy::outgoing::LocalFileList;
use super::graphics::FastPathFrames;
use super::pointer::{PointerDecoder, PointerEvent};
use super::settings::RdpSettings;
use super::tiles::TileCache;
use super::transport;
use winssh_desktop::{DesktopFrame, FrameReceiver, FrameSender, RemoteCursor, frame_channel};
use winssh_domain::host::Host;
use winssh_netstats::{self as netstats, LinkStats, TrafficCounters};
use winssh_proxy::ProxyConfig;

/// 连接序列（含 TLS 与 CredSSP）最多等多久。
///
/// 比 VNC 的 10 秒宽：CredSSP 要在 TLS 里再跑一轮 NTLM，遇到慢的域控还会
/// 多几个来回。超过这个数就是"连不上"，不是"再等等"。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// 界面向会话要它做的事。每一条都对应会话循环里的一次输入。
#[derive(Debug)]
pub enum RdpInput {
    /// 键鼠的高层动作，见 [`super::keyboard`]。
    Input(Vec<Operation>),
    /// 把对端那边按着的键鼠全松开（失焦、切窗、会话关闭）。
    ReleaseAll,
    /// 本地方剪贴板变了，把文本报给对端。
    Clipboard(String),
    /// 本地复制了一组文件（已经展开成文件表）。对端不认文件流时退回把
    /// `text`（剪贴板里那份文字说法，通常是文件名）当文本报过去。
    ClipboardFiles {
        files: Arc<LocalFileList>,
        text: Option<String>,
    },
    /// 把对端复制的那组文件存到这个目录。
    SaveRemoteFiles(PathBuf),
    /// 取消正在跑的那次保存。
    CancelFileTransfer,
    /// 桌面改成这个尺寸（窗口拖大拖小）。对端不认动态分辨率时忽略。
    Resize { width: u16, height: u16 },
    /// 用户关掉面板：走一次优雅断开。
    Close,
}

/// 会话送给界面的东西。
#[derive(Debug)]
pub enum RdpOutput {
    /// 一帧完整桌面（脏 tile 网格，BGRA）。图形更新来了才产。
    Frame(Arc<DesktopFrame>),
    /// 远端光标变了（形状、隐藏或默认箭头），见 [`super::pointer`]。
    Cursor(RemoteCursor),
    /// 远端程序主动把光标挪到了这里（远端像素）。
    PointerPosition { x: u16, y: u16 },
    /// 对端复制了文本。
    Clipboard(String),
    /// 文件复制的动静：对端复制了文件、保存的进度与终局。
    Files(FileCopyEvent),
    /// 链路读数：往返时延与本会话上/下行速率，信息栏每几秒刷一次。
    Stats(LinkStats),
    /// 会话结束（正常或失败），界面据此显示原因。
    Disconnected(SharedString),
}

/// 一条活着的 RDP 会话的把手。
pub struct RdpSession {
    input_tx: mpsc::UnboundedSender<RdpInput>,
    events_rx: Option<FrameReceiver<RdpOutput>>,
}

impl RdpSession {
    /// 照着主机连过去，连上（含 TLS/NLA）才算成功。
    ///
    /// `desktop` 是这次要请求的桌面尺寸 —— 面板拿自己视口的像素尺寸来要，
    /// 这样远端桌面和窗口一样大，不需要本地缩放。
    ///
    /// 连接序列与会话循环都搬到这条会话自己的线程上跑（见模块文档对 `Send`
    /// 那笔账）；这里只把"连上了没有"用 oneshot 取回来，通道本身跨 executor。
    pub async fn connect(host: Host, desktop: (u16, u16)) -> Result<Self> {
        let (input_tx, input_rx) = mpsc::unbounded_channel();
        let (events_tx, events_rx) = frame_channel(|event| matches!(event, RdpOutput::Frame(_)));

        let settings = host.rdp.clone();
        let clipboard = settings.clipboard;
        let (clip_tx, clip_rx) = mpsc::unbounded_channel();
        let local: LocalClipboard = Arc::new(Mutex::new(String::new()));
        let (result_tx, result_rx) = tokio::sync::oneshot::channel();
        let counters = Arc::new(TrafficCounters::default());

        let thread_host = host.hostname.clone();
        let parts = SessionParts {
            host,
            desktop,
            settings,
            clip_tx,
            clipboard_rx: clipboard.then_some(clip_rx),
            input_rx,
            events_tx,
            local,
            counters,
            result_tx,
        };
        std::thread::Builder::new()
            .name(format!("rdp-{thread_host}"))
            .spawn(move || session_thread(parts))
            .map_err(|error| anyhow!("启动 RDP 会话线程失败：{error}"))?;

        // `open` 的报错自带主机与端口上下文，这里只兜"线程没活到回报"那一档。
        result_rx
            .await
            .map_err(|_| anyhow!("{}", t!("rdp.thread_crashed", host => thread_host)))??;

        Ok(Self {
            input_tx,
            events_rx: Some(events_rx),
        })
    }

    /// 往会话里送东西的把手。
    pub fn inputs(&self) -> mpsc::UnboundedSender<RdpInput> {
        self.input_tx.clone()
    }

    /// 把事件流取走（只能取一次）。之后由面板的任务循环收。
    pub fn take_events(&mut self) -> Option<FrameReceiver<RdpOutput>> {
        self.events_rx.take()
    }
}

/// [`RdpSession::connect`] 备好的零件，整箱搬进会话线程。
///
/// 单拎出来是因为线程本体一次就要收这九样（连配置带四条通道），摊成函数参数
/// 太宽；收成一个结构，spawn 时整份 move 进去，读起来也是"这就是这条会话的
/// 全部家当"。
struct SessionParts {
    host: Host,
    desktop: (u16, u16),
    settings: RdpSettings,
    clip_tx: mpsc::UnboundedSender<ClipboardMessage>,
    clipboard_rx: Option<mpsc::UnboundedReceiver<ClipboardMessage>>,
    input_rx: mpsc::UnboundedReceiver<RdpInput>,
    events_tx: FrameSender<RdpOutput>,
    local: LocalClipboard,
    counters: Arc<TrafficCounters>,
    result_tx: tokio::sync::oneshot::Sender<Result<()>>,
}

/// 一条会话的线程本体：一个 current-thread runtime，`block_on` 先选路、再跑带
/// 超时的连接序列、把成败回报给 [`RdpSession::connect`]，成了就接着跑会话循环。
/// 选路不算进超时：经组网的主机在那一步等那张网加入（见 [`transport`] 的模块文档）。
/// runtime 建不起来（系统资源等）就静默 drop `result_tx`，由 `connect` 报
/// "线程意外停止"。
fn session_thread(parts: SessionParts) {
    let SessionParts {
        host,
        desktop,
        settings,
        clip_tx,
        clipboard_rx,
        input_rx,
        events_tx,
        local,
        counters,
        result_tx,
    } = parts;
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return;
    };
    runtime.block_on(async move {
        let via = match transport::route(&host).await {
            Ok(via) => via,
            Err(error) => {
                let _ = result_tx.send(Err(error));
                return;
            }
        };
        let outcome = tokio::time::timeout(
            CONNECT_TIMEOUT,
            open(
                host.clone(),
                via,
                desktop,
                settings,
                clip_tx,
                events_tx.clone(),
                local.clone(),
                counters.clone(),
            ),
        )
        .await;
        match outcome {
            Err(_) => {
                let _ = result_tx.send(Err(anyhow!(
                    "{}",
                    t!("rdp.connect_timeout", host => host.hostname)
                )));
            }
            Ok(Err(error)) => {
                let _ = result_tx.send(Err(error));
            }
            Ok(Ok((framed, connection_result, peer))) => {
                let _ = result_tx.send(Ok(()));
                run(
                    framed,
                    connection_result,
                    input_rx,
                    clipboard_rx,
                    events_tx,
                    local,
                    counters,
                    peer,
                )
                .await;
            }
        }
    });
}

/// 一条能读能写、可以装箱的字节流。TLS 升级前后流的具体类型不同，
/// 连接序列的 `Framed` 要一份统一的说法。
trait AsyncReadWrite: AsyncRead + AsyncWrite {}
impl<T> AsyncReadWrite for T where T: AsyncRead + AsyncWrite {}

/// 升级过 TLS 之后的那条流。
type UpgradedFramed = TokioFramed<Box<dyn AsyncReadWrite + Unpin + Send + Sync>>;

/// 拨号 + TLS + 连接序列。跑在 tokio runtime 上。
///
/// `counters` 挂到拨号得到的那条流上数进出字节；连同对端地址一起交回，
/// 供 [`run`] 起链路时延探测（走代理时对端是代理）。
#[allow(clippy::too_many_arguments)]
async fn open(
    host: Host,
    via: Option<ProxyConfig>,
    desktop: (u16, u16),
    settings: RdpSettings,
    clip_tx: mpsc::UnboundedSender<ClipboardMessage>,
    events_tx: FrameSender<RdpOutput>,
    local: LocalClipboard,
    counters: Arc<TrafficCounters>,
) -> Result<(UpgradedFramed, ConnectionResult, SocketAddr)> {
    let (stream, peer) = transport::dial(&host, via, counters).await?;
    let client_addr = stream.local_addr().with_context(|| {
        t!("rdp.connect_failed", host => host.hostname, port => host.port).to_string()
    })?;

    let mut framed = TokioFramed::new(stream);
    let mut connector =
        ClientConnector::new(connector_config(&host, desktop, &settings), client_addr);

    // 动态通道：DisplayControl 是"改分辨率"那条（窗口拖大拖小时用）；
    // GraphicsPipeline 是 GFX 图形管线（H.264 硬解那条，见模块文档）。
    let mut drdynvc = DrdynvcClient::new()
        .with_dynamic_channel(DisplayControlClient::new(|_| Ok(Vec::new())))
        .with_dynamic_channel(GraphicsPipelineClient::new(
            Box::new(GfxHandler::new()),
            platform_h264_decoder(),
        ));

    if settings.audio {
        drdynvc = attach_audio(&mut connector, drdynvc, client_name(&host));
    }
    connector.attach_static_channel(drdynvc);

    if settings.clipboard {
        connector.attach_static_channel(Cliprdr::new(Box::new(GpuiClipboard::new(
            clip_tx, events_tx, local,
        ))));
    }

    let should_upgrade = connect_begin(&mut framed, &mut connector)
        .await
        .map_err(connect_error)?;

    let (initial_stream, leftover) = framed.into_inner();
    let (tls_stream, certificate) = tls_upgrade(initial_stream, host.hostname.as_ref())
        .await
        .with_context(|| t!("rdp.tls_failed", host => host.hostname).to_string())?;
    let server_public_key = ironrdp_tls::extract_tls_server_public_key(&certificate)
        .ok_or_else(|| anyhow!("{}", t!("rdp.tls_failed", host => host.hostname)))?
        .to_owned();

    let upgraded = mark_as_upgraded(should_upgrade, &mut connector);
    let erased: Box<dyn AsyncReadWrite + Unpin + Send + Sync> = Box::new(tls_stream);
    let mut framed = TokioFramed::new_with_leftover(erased, leftover);

    let connection_result = connect_finalize(
        upgraded,
        connector,
        &mut framed,
        &mut ReqwestNetworkClient::new(),
        ServerName::new(host.hostname.as_ref()),
        server_public_key,
        None,
    )
    .await
    .map_err(connect_error)?
    // 服务器负载均衡重定向（Server Redirection）不支持：照上游口径报错，不追连。
    .into_connected()
    .map_err(connect_error)?;

    Ok((framed, connection_result, peer))
}

/// 声音输出（MS-RDPEA）要挂的全部通道，返回添好两条动态通道的 `drdynvc`。
///
/// 一个 [`SharedPlayback`] 后端同时喂静态 RDPSND 通道与
/// AUDIO_PLAYBACK_DVC[_LOSSY] 两条动态通道（Windows 8+ 优先走动态，静态是
/// 老服务器的回退）。两条动态通道共享一份协商状态，用 factory 注册，服务器
/// 关掉再开时状态机重建（见 `super::audio` 的模块文档）；`with_clock` 让
/// Wave Confirm 报得上持有时间，服务器靠它给音频流调速。
///
/// **RDPDR 那条不能省。** 它是设备重定向（驱动器、打印机、智能卡）的通道，
/// 我们一样设备都不重定向，后端是空的，握手完就没有下文 —— 但 Windows 是
/// 经它给会话建"远程音频"播放设备的：客户端不报 `rdpdr`，服务器就不建设备，
/// 既不来开 AUDIO_PLAYBACK_DVC，也不在静态 RDPSND 上发格式表，声音通道全程
/// 一个字节都没有，远端应用照常"播放"，本地一片安静。FreeRDP 的命令行里
/// 同一处写着"rdpsnd requires rdpdr to be registered"。
///
/// 事故："远程桌面没有声音"（2026-11，Win10 精简版虚拟机实测）：只挂 RDPSND
/// 时会话线程的 rdpsnd 日志是空的；补上这条通道，同一条播放命令立刻走完
/// 格式协商（AAC 44.1kHz）并出声。拿掉再测又归零，一挂一摘对照过。
fn attach_audio(
    connector: &mut ClientConnector,
    drdynvc: DrdynvcClient,
    client_name: String,
) -> DrdynvcClient {
    let playback = SharedPlayback::new();
    let state = RdpsndDvcState::new(Box::new(playback.clone())).with_clock(audio::clock());
    let lossy = state.clone();
    connector.attach_static_channel(Rdpsnd::new(Box::new(playback)).with_clock(audio::clock()));
    connector.attach_static_channel(TolerantRdpdr::new(client_name));
    drdynvc
        .with_dynamic_channel_factory(DVC_CHANNEL_NAME, move || state.channel())
        .with_dynamic_channel_factory(LOSSY_DVC_CHANNEL_NAME, move || lossy.lossy_channel())
}

/// RDPDR is required for Windows to create the remote audio device, even though
/// this client does not redirect any drives, printers, or smart cards.
///
/// A few RDP servers send a `Client ID Confirm` with a different ID or repeat
/// the server capability request during the audio-device handshake. IronRDP
/// treats those server quirks as fatal channel errors. There is no device state
/// to recover for the empty backend, so consume only those two errors and keep
/// the desktop and audio channels alive. Every other RDPDR error is still
/// propagated to the session loop.
#[derive(Debug)]
struct TolerantRdpdr {
    inner: Rdpdr,
    logged_client_id_mismatch: bool,
    logged_duplicate_capability: bool,
}

const RDPDR_UNEXPECTED_CLIENT_ID: &str =
    "received RDPDR client ID confirm for an unexpected client ID";
const RDPDR_DUPLICATE_SERVER_CAPABILITY: &str =
    "received duplicate RDPDR server capability request";

impl TolerantRdpdr {
    fn new(client_name: String) -> Self {
        Self {
            inner: Rdpdr::new(Box::new(NoopRdpdrBackend), client_name),
            logged_client_id_mismatch: false,
            logged_duplicate_capability: false,
        }
    }
}

ironrdp_core::impl_as_any!(TolerantRdpdr);

impl SvcProcessor for TolerantRdpdr {
    fn channel_name(&self) -> ChannelName {
        Rdpdr::NAME
    }

    fn compression_condition(&self) -> CompressionCondition {
        CompressionCondition::WhenRdpDataIsCompressed
    }

    fn process(&mut self, payload: &[u8]) -> PduResult<Vec<SvcMessage>> {
        match self.inner.process(payload) {
            Err(error) if error.to_string().contains(RDPDR_UNEXPECTED_CLIENT_ID) => {
                if !self.logged_client_id_mismatch {
                    log::warn!(
                        "RDPDR server confirmed an unexpected client ID; continuing without device redirection"
                    );
                    self.logged_client_id_mismatch = true;
                }
                Ok(Vec::new())
            }
            Err(error)
                if error
                    .to_string()
                    .contains(RDPDR_DUPLICATE_SERVER_CAPABILITY) =>
            {
                if !self.logged_duplicate_capability {
                    log::warn!(
                        "RDPDR server repeated its capability request; continuing with the existing negotiation"
                    );
                    self.logged_duplicate_capability = true;
                }
                Ok(Vec::new())
            }
            result => result,
        }
    }
}

impl SvcClientProcessor for TolerantRdpdr {}

/// 报给服务器的客户端名：主机配置的名字，没起名就用应用名。
fn client_name(host: &Host) -> String {
    match host.name.is_empty() {
        true => "WinSSH-Pro".to_owned(),
        false => host.name.to_string(),
    }
}

/// GFX 事件回调：能力确认后记一笔协商到的档（实机排障用），其余全用默认。
/// 桌面像素不经这里：ActiveStage 每条 PDU 后自动把 GFX 输出合成进画布，
/// 经 `GraphicsUpdate` 报损伤，走的还是 tile 呈现那条路。
struct GfxHandler {
    /// 首次 GFX 解码只记一次，确认硬解路径在走。
    logged_first_decode: std::sync::atomic::AtomicBool,
}

impl GfxHandler {
    const fn new() -> Self {
        Self {
            logged_first_decode: std::sync::atomic::AtomicBool::new(false),
        }
    }
}

impl GraphicsPipelineHandler for GfxHandler {
    fn on_capabilities_confirmed(&mut self, caps: &CapabilitySet) {
        log::warn!("RDP: GFX 能力协商完成：{caps:?}");
    }

    fn on_bitmap_updated(&mut self, update: &BitmapUpdate) {
        if !self
            .logged_first_decode
            .swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            log::warn!(
                "RDP: GFX 首帧解码到达（codec={:?}, {}×{}）——硬解路径已激活",
                update.codec_id,
                update.width,
                update.height
            );
        }
    }
}

/// 平台的 H.264 解码器：macOS 用 VideoToolbox，Windows 用 Media Foundation，
/// 其余平台没有（egfx 自动滤掉 AVC 能力，GFX 仍可用非 AVC 编码；服务器
/// 不支持 GFX 时整条落回 RemoteFX 路径）。建不起来只降档，不断会话。
fn platform_h264_decoder() -> Option<Box<dyn H264Decoder>> {
    #[cfg(target_os = "macos")]
    {
        match super::videotoolbox::VideoToolboxDecoder::new() {
            Ok(decoder) => {
                log::warn!("RDP: VideoToolbox H.264 硬解已启用（BGRA 直出，不走 YUV 中转）");
                Some(Box::new(decoder))
            }
            Err(error) => {
                log::warn!("RDP: VideoToolbox 解码器不可用，落回非 AVC 编码：{error}");
                None
            }
        }
    }
    #[cfg(windows)]
    {
        match ironrdp_egfx_native::MediaFoundationH264Decoder::new(
            ironrdp_egfx_native::YuvMatrix::Bt709Full,
        ) {
            Ok(decoder) => Some(Box::new(decoder)),
            Err(error) => {
                log::warn!("RDP: Media Foundation 解码器不可用，落回非 AVC 编码：{error}");
                None
            }
        }
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        None
    }
}

/// 一台主机的 IronRDP 连接参数。
fn connector_config(
    host: &Host,
    desktop: (u16, u16),
    settings: &RdpSettings,
) -> ironrdp_connector::Config {
    // 位图能力：色深按设置，lossy 与 RemoteFX 码流照 ironrdp-client 的默认来。
    let codecs = client_codecs_capabilities(&["remotefx"]).unwrap_or_default();
    let bitmap = ironrdp_connector::BitmapConfig {
        lossy_compression: true,
        color_depth: settings.color_depth.bitmap_depth(),
        codecs,
    };

    let client_name = client_name(host);
    let login = normalize_rdp_login(host.user.as_ref(), &settings.domain);

    ironrdp_connector::Config {
        credentials: Credentials::UsernamePassword {
            username: login.username,
            password: host.password.to_string(),
        },
        domain: login.domain,
        enable_tls: settings.security.enable_tls(),
        enable_credssp: settings.security.enable_credssp(),
        enable_standard_rdp_security: false,
        keyboard_type: KeyboardType::IBM_ENHANCED,
        keyboard_subtype: 0,
        keyboard_layout: 0,
        keyboard_functional_keys_count: 12,
        ime_file_name: String::new(),
        dig_product_id: "WinSSH Pro".to_owned(),
        desktop_size: ironrdp_connector::DesktopSize {
            width: desktop.0,
            height: desktop.1,
        },
        desktop_scale_factor: 0,
        monitor_layout: None,
        desktop_physical_size: None,
        desktop_orientation: None,
        device_scale_factor: None,
        monitor_extended_layout: None,
        relative_mouse_input: false,
        connection_type: ironrdp_pdu::gcc::ConnectionType::NotUsed,
        bitmap: Some(bitmap),
        client_build: 0,
        client_name,
        client_dir: String::new(),
        platform: platform(),
        hardware_id: None,
        request_data: None,
        autologon: false,
        // 声音输出那档开着就不落 `INFO_NOAUDIOPLAYBACK` 旗，服务器才会把
        // 远端声音经 RDPSND 推过来（通道在 `open()` 里挂）。麦克风重定向没做，
        // 恒关。
        enable_audio_playback: settings.audio,
        enable_audio_capture: false,
        performance_flags: settings.performance.flags(),
        license_cache: None,
        timezone_info: TimezoneInfo::default(),
        // MPPC 64K：快路径解压是全通了的，默认开；排障时才关。
        compression_type: match settings.compression {
            true => Some(CompressionType::K64),
            false => None,
        },
        // 只是交给 ActiveStage 的两面旗：指针更新根本不进 ActiveStage
        // （见模块文档）。能力集照报，桌面帧里不掺光标。
        enable_server_pointer: true,
        pointer_software_rendering: false,
        multitransport_flags: None,
        alternate_shell: String::new(),
        work_dir: String::new(),
        remote_application_mode: false,
        rail_support_level: ironrdp_pdu::rdp::capability_sets::RailSupportLevel::empty(),
        // GFX 图形管线：open() 里注册了 GraphicsPipelineClient 才敢报这面旗，
        // 否则服务器会把画面路到没人接的通道上，桌面一片黑。
        support_dyn_vc_gfx_protocol: true,
    }
}

/// 把主机表单里的 RDP 登录名整理成 IronRDP 能无歧义解释的一对值。
///
/// `ironrdp-connector` 会在显式域存在时调用 `sspi::Username::new`，这会把
/// 用户名当作**未限定**的账号来组合成 `DOMAIN\user`。因此已经带限定符的
/// 登录名必须保留原样并清空独立域字段，否则 `DOMAIN\user` 会被判作混合格式，
/// `user@example.com` 则会被误解成 `DOMAIN\user@example.com`。
#[derive(Debug, PartialEq, Eq)]
struct RdpLogin {
    username: String,
    domain: Option<String>,
}

fn normalize_rdp_login(username: &str, domain: &str) -> RdpLogin {
    let username = username.trim();
    let domain = domain.trim();

    if username.contains(['\\', '@']) {
        return RdpLogin {
            username: username.to_owned(),
            domain: None,
        };
    }

    RdpLogin {
        username: username.to_owned(),
        domain: (!domain.is_empty()).then(|| domain.to_owned()),
    }
}

/// 报到 `TS_UD_CS_CORE` 里的客户端平台，按编译目标来。
fn platform() -> MajorPlatformType {
    if cfg!(windows) {
        MajorPlatformType::WINDOWS
    } else if cfg!(target_os = "macos") {
        MajorPlatformType::MACINTOSH
    } else if cfg!(target_os = "ios") {
        MajorPlatformType::IOS
    } else if cfg!(target_os = "android") {
        MajorPlatformType::ANDROID
    } else {
        MajorPlatformType::UNIX
    }
}

/// 连接序列的报错翻译。用户看得懂的那几档翻成人话，剩下的带着上下文原样上抛。
fn connect_error(error: ConnectorError) -> anyhow::Error {
    match error.kind() {
        ConnectorErrorKind::AccessDenied => anyhow!("{}", t!("rdp.access_denied")),
        // Windows uses STATUS_LOGON_FAILURE for both invalid credentials and a
        // local/domain account that is not allowed to log on through RDP.  Keep
        // the protocol status in logs, but give the user the checks that can
        // actually resolve this failure instead of exposing only IronRDP's
        // nested `InvalidToken` wording.
        ConnectorErrorKind::Credssp(sspi_error)
            if sspi_error.nstatus == Some(sspi::credssp::NStatusCode::LOGON_FAILURE) =>
        {
            log::warn!(
                "RDP CredSSP logon rejected by the server: {}",
                error.report()
            );
            anyhow!("{}", t!("rdp.auth_logon_failure"))
        }
        ConnectorErrorKind::Credssp(_) => {
            anyhow!("{}", t!("rdp.auth_failed", detail => error.report()))
        }
        ConnectorErrorKind::Negotiation(failure) => {
            anyhow!("{}", t!("rdp.negotiation_failed", detail => failure))
        }
        _ => anyhow!("{}", t!("rdp.handshake_failed", detail => error.report())),
    }
}

/// 会话循环的外壳：把"为什么结束"翻成一句界面话，送到事件通道上。
///
/// 顺带起一条链路采样（[`netstats::spawn_pump`]）：它在这条会话活着期间每隔
/// 几秒量一次本会话上/下行速率与往返时延，推 [`RdpOutput::Stats`]。会话一结束
/// 就把它停掉 —— 断了还去探测那个对端地址没有意义。
#[allow(clippy::too_many_arguments)]
async fn run(
    framed: UpgradedFramed,
    connection_result: ConnectionResult,
    mut input_rx: mpsc::UnboundedReceiver<RdpInput>,
    mut clipboard_rx: Option<mpsc::UnboundedReceiver<ClipboardMessage>>,
    events_tx: FrameSender<RdpOutput>,
    local: LocalClipboard,
    counters: Arc<TrafficCounters>,
    peer: SocketAddr,
) {
    let monitor = netstats::spawn_pump(counters, peer, events_tx.clone(), RdpOutput::Stats);
    let reason = match session_loop(
        framed,
        connection_result,
        &mut input_rx,
        &mut clipboard_rx,
        &events_tx,
        local,
    )
    .await
    {
        Ok(reason) => reason,
        Err(error) => {
            log::error!("RDP 会话中断：{error:#}");
            SharedString::from(format!("{error:#}"))
        }
    };
    monitor.abort();
    let _ = events_tx.send(RdpOutput::Disconnected(reason));
}

/// 循环本体。返回的是"为什么结束"的那句话。
async fn session_loop(
    framed: UpgradedFramed,
    connection_result: ConnectionResult,
    input_rx: &mut mpsc::UnboundedReceiver<RdpInput>,
    clipboard_rx: &mut Option<mpsc::UnboundedReceiver<ClipboardMessage>>,
    events_tx: &FrameSender<RdpOutput>,
    local: LocalClipboard,
) -> Result<SharedString> {
    let (mut reader, mut writer) = split_tokio_framed(framed);

    let desktop = connection_result.desktop_size;
    let mut image = DecodedImage::new(PixelFormat::BgrX32, desktop.width, desktop.height);
    let activation_factory = connection_result.activation_factory;
    let compression_type = connection_result.compression_type;
    let mut fastpath = FastPathFrames::new(compression_type)?;
    // 光标缓存跟着会话走，重新激活不清（服务器仍会按旧下标引用）。
    let mut pointers = PointerDecoder::default();
    let mut presentation = Presentation::default();
    let mut tiles = TileCache::default();
    let mut prof = Prof::new();
    // 定时到点前先取走已就绪的下一包，不能从可读的网络更新批次中间截帧。
    let mut pending_frame = None;
    let fastpath_share_id = connection_result.share_id;
    let mut share_id = fastpath_share_id;
    let enable_server_pointer = connection_result.enable_server_pointer;
    let io_channel_id = connection_result.io_channel_id;

    let mut active_stage = ActiveStageBuilder {
        static_channels: connection_result.static_channels,
        user_channel_id: connection_result.user_channel_id,
        io_channel_id: connection_result.io_channel_id,
        message_channel_id: connection_result.message_channel_id,
        share_id: connection_result.share_id,
        // 包络适配已解压并保留帧边界，ActiveStage 只收到未压缩的更新。
        compression_type: None,
        enable_server_pointer: connection_result.enable_server_pointer,
        pointer_software_rendering: connection_result.pointer_software_rendering,
    }
    .build();

    let mut database = Database::new();
    // CLIPRDR 的锁有超时，要有人定期推它一把（和 ironrdp-client 一样每 5 秒）。
    let mut cleanup_interval = tokio::time::interval(Duration::from_secs(5));
    // 剪贴板通道关了就把它从 select 里摘掉（`recv()` 在关闭的通道上会立刻
    // 返回 `None`，继续挂着就是忙轮询）。它只在会话整条收摊时才会关。
    let clipboard_open = AtomicBool::new(true);
    let mut activation: Option<ConnectionActivationSequence> = None;
    let mut activation_buf = WriteBuf::new();
    // 连接成功不代表 DisplayControl 已完成能力交换。保留最新画布尺寸，
    // 通道就绪后再发，避免握手期间拖动窗口的那次调整被静默丢掉。
    let mut pending_resize = None;

    let reason = 'outer: loop {
        prof.tick();
        // 重激活仍走同一条读包循环。read_by_hint 会丢弃夹在握手里的 FastPath，
        // 既漏帧又丢压缩历史；静态通道消息也不能塞给只认识握手的 Sequence。
        while let Some(sequence) = activation.as_mut() {
            if let ConnectionActivationState::Finalized { desktop_size, .. } =
                sequence.connection_activation_state()
            {
                log::debug!(
                    "RDP 桌面重新激活完成：{}×{}",
                    desktop_size.width,
                    desktop_size.height
                );
                activation = None;
                break;
            }
            if sequence.next_pdu_hint().is_some() {
                break;
            }
            activation_buf.clear();
            let written = sequence
                .step_no_input(&mut activation_buf)
                .map_err(|error| {
                    anyhow!("{}", t!("rdp.session_failed", detail => error.report()))
                })?;
            if written.size().is_some() {
                writer
                    .write_all(activation_buf.filled())
                    .await
                    .map_err(|error| anyhow!("{}", t!("rdp.write_failed", detail => error)))?;
            }
        }
        if activation.is_none()
            && let Some((width, height)) = pending_resize
            && display_control_ready(&mut active_stage)
            && let Some(frame) = active_stage.encode_resize(width, height, None, None)
        {
            let frame =
                frame.map_err(|error| anyhow!("{}", t!("rdp.resize_failed", detail => error)))?;
            writer
                .write_all(&frame)
                .await
                .map_err(|error| anyhow!("{}", t!("rdp.write_failed", detail => error)))?;
            pending_resize = None;
        }
        let outputs = tokio::select! {
            frame = async {
                match pending_frame.take() {
                    Some(frame) => frame,
                    None => reader.read_pdu().await,
                }
            } => {
                let (action, payload) = frame
                    .map_err(|error| anyhow!("{}", t!("rdp.read_failed", detail => error)))?;
                if let Some(sequence) = activation.as_mut()
                    && is_activation_frame(sequence, action, &payload)
                {
                    let exchanging_capabilities = matches!(
                        sequence.connection_activation_state(),
                        ConnectionActivationState::CapabilitiesExchange,
                    );
                    activation_buf.clear();
                    let written = sequence
                        .step(&payload, None, &mut activation_buf)
                        .map_err(|error| anyhow!("{}", t!("rdp.session_failed", detail => error.report())))?;
                    if exchanging_capabilities
                        && let ConnectionActivationState::ConnectionFinalization {
                            desktop_size, share_id: new_share_id, ..
                        } = sequence.connection_activation_state()
                    {
                        // 发完 FontList 后服务器就可以发新尺寸的图形，不必等 FontMap。
                        reactivate_desktop(
                            &mut active_stage, &mut image, &mut tiles, desktop_size,
                            new_share_id, enable_server_pointer,
                        );
                        share_id = new_share_id;
                        presentation = Presentation::default();
                    }
                    if written.size().is_some() {
                        vec![ActiveStageOutput::ResponseFrame(activation_buf.filled().to_vec())]
                    } else {
                        Vec::new()
                    }
                } else {
                    process_graphics_frame(
                        &mut active_stage, &mut image, &mut fastpath, &mut pointers,
                        &mut presentation, &mut tiles, (action, &payload), events_tx,
                        (fastpath_share_id, share_id, io_channel_id), &mut prof,
                    )?
                }
            }
            _ = wait_for_presentation(presentation.deadline()), if pending_frame.is_none() => {
                // select 的随机分支顺序可能让定时器抢在已就绪的 PDU 前面。
                // read_pdu 是取消安全的；未读完的数据仍留在 Framed 的缓冲里。
                if let Some(frame) = reader.read_pdu().now_or_never() {
                    pending_frame = Some(frame);
                    // 优先收完短批次，但持续满速发送的未标记流也不能让显示饿死。
                    // 新取到的完整包留到下一轮，决不覆盖、丢弃协议增量。
                    if !presentation.batch_expired(Instant::now()) || fastpath.has_pending_update() {
                        continue;
                    }
                } else if !reader.peek().is_empty() || fastpath.has_pending_update() {
                    presentation.postpone(Instant::now());
                    continue;
                }
                presentation.publish_due(Instant::now(), &image, &mut tiles, events_tx, &mut prof);
                Vec::new()
            }
            input = input_rx.recv(), if activation.is_none() => {
                let Some(input) = input else {
                    // 面板走了：尽力优雅断开，把响应的帧写完就收摊。
                    if let Ok(outputs) = active_stage.graceful_shutdown() {
                        for output in outputs {
                            if let ActiveStageOutput::ResponseFrame(frame) = output {
                                let _ = writer.write_all(&frame).await;
                            }
                        }
                    }
                    break 'outer SharedString::from(t!("rdp.closed"));
                };
                match input {
                    RdpInput::Input(operations) => {
                        let events = database.apply(operations);
                        match events.is_empty() {
                            true => Vec::new(),
                            false => active_stage.process_fastpath_input(&mut image, &events)
                                .map_err(|error| anyhow!("{}", t!("rdp.session_failed", detail => error)))?,
                        }
                    }
                    RdpInput::ReleaseAll => {
                        let events = database.release_all();
                        match events.is_empty() {
                            true => Vec::new(),
                            false => active_stage.process_fastpath_input(&mut image, &events)
                                .map_err(|error| anyhow!("{}", t!("rdp.session_failed", detail => error)))?,
                        }
                    }
                    RdpInput::Clipboard(text) => copy_text(&mut active_stage, &local, text),
                    RdpInput::ClipboardFiles { files, text } => {
                        copy_files(&mut active_stage, &local, files, text)
                    }
                    RdpInput::SaveRemoteFiles(dir) => {
                        if let Some(backend) = clipboard_backend(&mut active_stage) {
                            backend.start_download(dir);
                        }
                        Vec::new()
                    }
                    RdpInput::CancelFileTransfer => {
                        if let Some(backend) = clipboard_backend(&mut active_stage) {
                            backend.cancel_download();
                        }
                        Vec::new()
                    }
                    RdpInput::Resize { width, height } => {
                        pending_resize = Some(MonitorLayoutEntry::adjust_display_size(
                            u32::from(width), u32::from(height),
                        ));
                        Vec::new()
                    }
                    RdpInput::Close => active_stage.graceful_shutdown()
                        .map_err(|error| anyhow!("{}", t!("rdp.session_failed", detail => error)))?,
                }
            }
            message = clipboard_message(clipboard_rx, &clipboard_open), if activation.is_none() => {
                let Some(message) = message else {
                    clipboard_open.store(false, Ordering::Relaxed);
                    continue;
                };
                clipboard_message_frame(&mut active_stage, message)
            }
            _ = cleanup_interval.tick(), if activation.is_none() => {
                // 让 CLIPRDR 把过期的锁收掉、把超时的文件请求判成失败。
                match active_stage.get_svc_processor_mut::<CliprdrClient>() {
                    Some(client) => {
                        let messages = client.drive_timeouts();
                        clipboard_frame(&active_stage, messages)
                    }
                    None => Vec::new(),
                }
            }
        };

        for output in outputs {
            match output {
                ActiveStageOutput::ResponseFrame(frame) => writer
                    .write_all(&frame)
                    .await
                    .map_err(|error| anyhow!("{}", t!("rdp.write_failed", detail => error)))?,
                ActiveStageOutput::GraphicsUpdate(rect) => {
                    presentation.damage(Instant::now(), rect);
                }
                // 指针更新在 process_graphics_frame 里就截走了，ActiveStage
                // 见不到，也就产不出这几样。
                ActiveStageOutput::PointerBitmap(_)
                | ActiveStageOutput::PointerPosition { .. }
                | ActiveStageOutput::PointerHidden
                | ActiveStageOutput::PointerDefault => {}
                ActiveStageOutput::DeactivateAll => {
                    presentation = Presentation::default();
                    log::debug!("RDP 桌面开始重新激活");
                    activation = Some(activation_factory.create());
                }
                // UDP 传输没实现：不理会，会话继续走 TCP。
                ActiveStageOutput::MultitransportRequest(_) => {}
                ActiveStageOutput::AutoDetect(_) => {}
                // GFX 批次新增的输出：监视器布局、RemoteApp 窗口订单/画面、
                // 登录信息、自动重连 Cookie 等都不支持，忽略，会话继续走
                // TCP 桌面那条路。GFX 的桌面像素已由 ActiveStage 合成进
                // 画布并经 GraphicsUpdate 报损伤，不经过这几样。
                ActiveStageOutput::MonitorLayout(_)
                | ActiveStageOutput::WindowingOrders(_)
                | ActiveStageOutput::WindowSurfaceUpdates(_)
                | ActiveStageOutput::SaveSessionInfo { .. }
                | ActiveStageOutput::SessionId(_)
                | ActiveStageOutput::AutoReconnectCookie(_)
                | ActiveStageOutput::LogonErrors(_)
                | ActiveStageOutput::AutoReconnectFailed
                | ActiveStageOutput::ServerRedirection(_) => {}
                ActiveStageOutput::Terminate(reason) => {
                    log::info!("RDP 会话结束：{}", reason.description());
                    break 'outer disconnect_reason(&reason);
                }
            }
        }
    };

    presentation.publish(&image, &mut tiles, events_tx, &mut prof);
    Ok(reason)
}

/// 挂在 CLIPRDR 上的那个后端。主机关了剪贴板时没有这条通道。
fn clipboard_backend(active_stage: &mut ActiveStage) -> Option<&mut GpuiClipboard> {
    active_stage
        .get_svc_processor_mut::<CliprdrClient>()?
        .downcast_backend_mut::<GpuiClipboard>()
}

/// 本地复制了文本：写进与后端共享的那一格，报给对端。之前报过的文件表作废。
fn copy_text(
    active_stage: &mut ActiveStage,
    local: &LocalClipboard,
    text: String,
) -> Vec<ActiveStageOutput> {
    if let Ok(mut current) = local.lock() {
        *current = text;
    }
    let Some(client) = active_stage.get_svc_processor_mut::<CliprdrClient>() else {
        return Vec::new();
    };
    if let Some(backend) = client.downcast_backend_mut::<GpuiClipboard>() {
        backend.forget_local_files();
    }
    let formats = [ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT)];
    let messages = client.initiate_copy(&formats);
    clipboard_frame(active_stage, messages)
}

/// 本地复制了一组文件：表交给后端（对端来要内容时照它读），同一张表报给
/// 对端。对端不认文件流就退回成文本。
fn copy_files(
    active_stage: &mut ActiveStage,
    local: &LocalClipboard,
    files: Arc<LocalFileList>,
    text: Option<String>,
) -> Vec<ActiveStageOutput> {
    let Some(client) = active_stage.get_svc_processor_mut::<CliprdrClient>() else {
        return Vec::new();
    };
    let Some(backend) = client.downcast_backend_mut::<GpuiClipboard>() else {
        return Vec::new();
    };
    if !backend.files_enabled() {
        return match text {
            Some(text) => copy_text(active_stage, local, text),
            None => Vec::new(),
        };
    }
    let descriptors = backend.offer_local_files(files);
    // 文件表那一份格式表里没有文本；对端真来要文本，回"没有"。
    if let Ok(mut current) = local.lock() {
        current.clear();
    }
    let messages = client.initiate_file_copy(descriptors);
    clipboard_frame(active_stage, messages)
}

/// 后端的一条回程消息 → 线上要发的帧。没发出去的粘贴请求与文件内容请求
/// 要回头告诉后端，它才收得了自己的在途状态（排着的下一个请求、正在跑的下载）。
fn clipboard_message_frame(
    active_stage: &mut ActiveStage,
    message: ClipboardMessage,
) -> Vec<ActiveStageOutput> {
    let Some(client) = active_stage.get_svc_processor_mut::<CliprdrClient>() else {
        return Vec::new();
    };
    let messages = match message {
        ClipboardMessage::SendInitiateCopy(formats) => client.initiate_copy(&formats),
        ClipboardMessage::SendInitiatePaste(format) => {
            let messages = client.initiate_paste(format);
            if messages.is_err()
                && let Some(backend) = client.downcast_backend_mut::<GpuiClipboard>()
            {
                backend.paste_failed();
            }
            messages
        }
        ClipboardMessage::SendFormatData(response) => client.submit_format_data(response),
        ClipboardMessage::SendInitiateFileCopy(files) => client.initiate_file_copy(files),
        ClipboardMessage::SendFileContentsRequest(request) => {
            let stream_id = request.stream_id;
            let messages = client.request_file_contents(request);
            if messages.is_err()
                && let Some(backend) = client.downcast_backend_mut::<GpuiClipboard>()
            {
                backend.file_request_failed(stream_id);
            }
            messages
        }
        ClipboardMessage::SendFileContentsResponse(response) => {
            client.submit_file_contents(response)
        }
        ClipboardMessage::Error(error) => {
            log::warn!("RDP 剪贴板后端报错：{error}");
            return Vec::new();
        }
    };
    clipboard_frame(active_stage, messages)
}

/// 剪贴板这一路的消息编成帧。出什么错都只记一笔，不带走会话。
fn clipboard_frame(
    active_stage: &ActiveStage,
    messages: PduResult<SvcProcessorMessages<CliprdrClient>>,
) -> Vec<ActiveStageOutput> {
    let frame = match messages {
        Ok(messages) => active_stage
            .process_svc_processor_messages(messages)
            .map_err(|error| error.to_string()),
        Err(error) => Err(error.to_string()),
    };
    match frame {
        Ok(frame) if frame.is_empty() => Vec::new(),
        Ok(frame) => vec![ActiveStageOutput::ResponseFrame(frame)],
        Err(error) => {
            log::warn!("{}", t!("rdp.clipboard_failed", detail => error));
            Vec::new()
        }
    }
}

#[derive(Default)]
struct Presentation {
    open: bool,
    dirty: bool,
    end_only_surfaces: bool,
    first_damage: Option<Instant>,
    last_damage: Option<Instant>,
    retry_after: Option<Instant>,
    /// 本批累积的损伤矩形，发布时用来圈脏 tile。
    dirty_rects: Vec<InclusiveRectangle>,
    /// 矩形太多不再逐条记，发布时按整屏重建。
    rects_overflow: bool,
}

impl Presentation {
    // 没有协议帧边界时等一小段无像素更新的间隙，避免固定时钟切开同批数据。
    // 4ms：对齐 60fps vsync 周期（16.7ms）的四分之一——服务器的 RemoteFX
    // 编码一批 tile 通常要 2-5ms，4ms 间隙足以区分同一批内的小间隔与
    // 不同批之间的停顿。更短（如 2ms）会在操作时让 Presentation 每隔
    // 2ms 就发布一帧，但 vsync 只有 60-120fps，超出的帧被 FrameSender
    // 丢弃，TileCache::build 做的 tile 拷出和 RenderImage 分配全是空转。
    // 有帧标记（Begin/End）的更新不受此限制，在 End 时立即提交。
    const QUIET: Duration = Duration::from_millis(4);
    // 持续不断的未标记更新不能无限等待；不在半个 PDU/逻辑分片中截帧。
    // 16ms：对齐 60fps vsync 周期。无标记更新的帧率上限是 ~60fps——
    // 超出 vsync 的帧全部被 FrameSender 丢弃，TileCache::build 的
    // tile 拷出 + RenderImage 分配全是浪费。有帧标记的更新不受此限制。
    const MAX_BATCH: Duration = Duration::from_millis(16);
    // 单批损伤矩形上限：超过就折叠成整屏重建，防无界增长。
    const MAX_RECTS: usize = 128;

    fn damage(&mut self, now: Instant, rect: InclusiveRectangle) {
        self.dirty = true;
        self.first_damage.get_or_insert(now);
        self.last_damage = Some(now);
        self.retry_after = None;
        if self.rects_overflow {
            return;
        }
        if self.dirty_rects.len() >= Self::MAX_RECTS {
            self.dirty_rects.clear();
            self.rects_overflow = true;
        } else {
            self.dirty_rects.push(rect);
        }
    }

    fn deadline(&self) -> Option<Instant> {
        if !self.dirty || self.open {
            return None;
        }
        let deadline = (self.last_damage? + Self::QUIET).min(self.first_damage? + Self::MAX_BATCH);
        Some(
            self.retry_after
                .map_or(deadline, |retry| retry.max(deadline)),
        )
    }

    fn postpone(&mut self, now: Instant) {
        self.retry_after = Some(now + Self::QUIET);
    }

    fn batch_expired(&self, now: Instant) -> bool {
        self.first_damage
            .is_some_and(|first| now.saturating_duration_since(first) >= Self::MAX_BATCH)
    }

    fn publish_due(
        &mut self,
        now: Instant,
        image: &DecodedImage,
        tiles: &mut TileCache,
        events: &FrameSender<RdpOutput>,
        prof: &mut Prof,
    ) {
        if self.deadline().is_some_and(|deadline| now >= deadline) {
            self.publish(image, tiles, events, prof);
        }
    }

    fn publish(
        &mut self,
        image: &DecodedImage,
        tiles: &mut TileCache,
        events: &FrameSender<RdpOutput>,
        prof: &mut Prof,
    ) {
        if self.dirty && !self.open {
            self.dirty = false;
            self.first_damage = None;
            self.last_damage = None;
            self.retry_after = None;
            if prof.enabled {
                prof.publishes += 1;
                prof.overflows += u64::from(self.rects_overflow);
            }
            let rects = if self.rects_overflow {
                vec![InclusiveRectangle {
                    left: 0,
                    top: 0,
                    right: image.width().saturating_sub(1),
                    bottom: image.height().saturating_sub(1),
                }]
            } else {
                std::mem::take(&mut self.dirty_rects)
            };
            self.rects_overflow = false;
            if prof.enabled {
                prof.rects += rects.len() as u64;
            }
            let start = prof.enabled.then(Instant::now);
            let frame = tiles.build(image, &rects);
            if let Some(start) = start {
                prof.tiles_ns += start.elapsed().as_nanos() as u64;
            }
            if let Some(frame) = frame {
                let _ = events.send(RdpOutput::Frame(frame));
            }
        }
    }
}

async fn wait_for_presentation(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline.into()).await,
        None => std::future::pending().await,
    }
}

/// 实机排障用的轻量分段计时（`WINSSH_RDP_PROF=1` 开启）。
///
/// 会话循环是单线程：包络适配（MPPC/分片/重封装）、ActiveStage 解码、
/// tile 打包都在这条线程上抢 CPU。操作时 CPU 升高，用它看时间花在哪段。
/// 关闭时连时钟都不读，零开销；开启时每秒打一行汇总（`log::warn!`，
/// 不配 RUST_LOG 也看得见）。`graphics` 是图形包处理总时长，`stage` 是
/// 其中 ActiveStage（解码＋写画布）的部分，两者之差约等于包络适配。
#[derive(Default)]
struct Prof {
    enabled: bool,
    window: Option<Instant>,
    pdus: u64,
    bytes: u64,
    /// 按 [`UpdateCode`] 判别值计更新条数（最大 0xc）。
    updates: [u64; 16],
    graphics_ns: u64,
    stage_ns: u64,
    tiles_ns: u64,
    publishes: u64,
    rects: u64,
    overflows: u64,
    /// 上一窗读到的解码器累计值（跨窗保留，用来算本窗增量）。
    last_recon: u64,
    last_frames: u64,
}

impl Prof {
    fn new() -> Self {
        Self {
            enabled: std::env::var_os("WINSSH_RDP_PROF").is_some(),
            ..Self::default()
        }
    }

    /// 循环每圈调一次；开启且满一秒就打汇总、开下一窗。
    fn tick(&mut self) {
        if !self.enabled {
            return;
        }
        let now = Instant::now();
        let Some(start) = self.window else {
            self.window = Some(now);
            return;
        };
        if now.duration_since(start) < Duration::from_secs(1) {
            return;
        }
        let ms = |ns: u64| ns as f64 / 1e6;
        // 解码器累计值 → 本窗增量。decode_fps 是解码帧率，publishes 是呈现帧率；
        // coalesce=decode_fps/publishes > 1 说明有帧被丢弃，延迟重建才有收益空间。
        let recon_total = ironrdp_graphics::progressive::progressive_recon_count();
        let frames_total = ironrdp_graphics::progressive::progressive_frame_count();
        let recon = recon_total.saturating_sub(self.last_recon);
        let decode_fps = frames_total.saturating_sub(self.last_frames);
        let coalesce = decode_fps as f64 / self.publishes.max(1) as f64;
        log::warn!(
            "RDP prof: pdus={} bytes={} updates[0..=12]={:?} | graphics={:.1}ms stage={:.1}ms envelope≈{:.1}ms tiles={:.1}ms | publishes={} rects={} overflow={} | decode_fps={} recon/s={} coalesce={:.2}",
            self.pdus,
            self.bytes,
            self.updates,
            ms(self.graphics_ns),
            ms(self.stage_ns),
            ms(self.graphics_ns.saturating_sub(self.stage_ns)),
            ms(self.tiles_ns),
            self.publishes,
            self.rects,
            self.overflows,
            decode_fps,
            recon,
            coalesce,
        );
        *self = Self {
            enabled: true,
            window: Some(now),
            last_recon: recon_total,
            last_frames: frames_total,
            ..Self::default()
        };
    }
}

#[allow(clippy::too_many_arguments)]
fn process_graphics_frame(
    active_stage: &mut ActiveStage,
    image: &mut DecodedImage,
    fastpath: &mut FastPathFrames,
    pointers: &mut PointerDecoder,
    presentation: &mut Presentation,
    tiles: &mut TileCache,
    packet: (Action, &[u8]),
    events_tx: &FrameSender<RdpOutput>,
    share_ids: (u32, u32, u16),
    prof: &mut Prof,
) -> Result<Vec<ActiveStageOutput>> {
    let start = prof.enabled.then(Instant::now);
    if prof.enabled {
        prof.pdus += 1;
        prof.bytes += packet.1.len() as u64;
    }
    let result = process_graphics_frame_inner(
        active_stage,
        image,
        fastpath,
        pointers,
        presentation,
        tiles,
        packet,
        events_tx,
        share_ids,
        prof,
    );
    if let Some(start) = start {
        prof.graphics_ns += start.elapsed().as_nanos() as u64;
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn process_graphics_frame_inner(
    active_stage: &mut ActiveStage,
    image: &mut DecodedImage,
    fastpath: &mut FastPathFrames,
    pointers: &mut PointerDecoder,
    presentation: &mut Presentation,
    tiles: &mut TileCache,
    packet: (Action, &[u8]),
    events_tx: &FrameSender<RdpOutput>,
    share_ids: (u32, u32, u16),
    prof: &mut Prof,
) -> Result<Vec<ActiveStageOutput>> {
    let mut outputs = Vec::new();
    let mut emit = |code: UpdateCode, data: &[u8], boundary: Option<FrameAction>| -> Result<()> {
        if prof.enabled {
            prof.updates[usize::from(code.as_u8())] += 1;
        }
        if PointerDecoder::handles(code) {
            // 快路径与慢路径的指针都从这里过，已解压、已拼好分片。
            // 自己解，不交给 ActiveStage（见模块文档）。
            let event = match pointers.decode(code, data) {
                Some(PointerEvent::Cursor(cursor)) => RdpOutput::Cursor(cursor),
                Some(PointerEvent::Position { x, y }) => RdpOutput::PointerPosition { x, y },
                None => return Ok(()),
            };
            let _ = events_tx.send(event);
            return Ok(());
        }
        if boundary == Some(FrameAction::Begin) {
            // 切入有标记的帧前提交已经完成的旧式更新。
            presentation.publish(image, tiles, events_tx, prof);
            presentation.end_only_surfaces = false;
            presentation.open = true;
        }
        if code == UpdateCode::SurfaceCommands
            && boundary.is_none()
            && presentation.end_only_surfaces
        {
            // 已确认只用 End 的 Surface 流继续由 End 提交，不能因这帧省了 Begin
            // 就退回定时截帧。Bitmap/SlowPath 更新不受 Surface 帧模式限制。
            presentation.open = true;
        }
        for output in process_complete_update(
            active_stage,
            image,
            code,
            data,
            share_ids.0,
            share_ids.1,
            prof,
        )? {
            match output {
                ActiveStageOutput::GraphicsUpdate(rect) => {
                    // IronRDP 对纯帧标记也返回空损伤，不能因此复制整屏。
                    if boundary.is_none() {
                        presentation.damage(Instant::now(), rect);
                    }
                }
                output => outputs.push(output),
            }
        }
        if boundary == Some(FrameAction::End) {
            if !presentation.open && !presentation.end_only_surfaces {
                log::debug!("RDP: Surface frames use End without Begin");
                presentation.end_only_surfaces = true;
            }
            presentation.open = false;
            presentation.publish(image, tiles, events_tx, prof);
        }
        Ok(())
    };
    match packet.0 {
        Action::FastPath => fastpath.process(packet.1, &mut emit)?,
        Action::X224 => {
            if !fastpath.process_slow_path(packet.1, share_ids.2, &mut emit)? {
                return process_server_frame(
                    active_stage,
                    image,
                    packet.0,
                    packet.1,
                    share_ids.0,
                    share_ids.1,
                    prof,
                );
            }
        }
    }
    Ok(outputs)
}

/// 用公开 API 把完整更新交回 IronRDP。包长度字段有上限，大位图重新分片；
/// 不把两帧的命令放在同一次 process 中，End 时的 image 才确实属于那帧。
fn process_complete_update(
    active_stage: &mut ActiveStage,
    image: &mut DecodedImage,
    code: UpdateCode,
    data: &[u8],
    fastpath_share_id: u32,
    share_id: u32,
    prof: &mut Prof,
) -> Result<Vec<ActiveStageOutput>> {
    // FastPath 长度字段 15 位（上限 32767），给包头留余量；比 16KB 省一半重封装开销。
    const CHUNK: usize = 30 * 1024;
    let count = data.len().div_ceil(CHUNK).max(1);
    let mut outputs = Vec::new();
    for index in 0..count {
        let fragmentation = if count == 1 {
            Fragmentation::Single
        } else if index == 0 {
            Fragmentation::First
        } else if index + 1 == count {
            Fragmentation::Last
        } else {
            Fragmentation::Next
        };
        let update = encode_vec(&FastPathUpdatePdu {
            fragmentation,
            update_code: code,
            compression_flags: None,
            compression_type: None,
            data: &data[index * CHUNK..data.len().min((index + 1) * CHUNK)],
        })?;
        let mut packet = encode_vec(&FastPathHeader::new(EncryptionFlags::empty(), update.len()))?;
        packet.extend_from_slice(&update);
        outputs.extend(process_server_frame(
            active_stage,
            image,
            Action::FastPath,
            &packet,
            fastpath_share_id,
            share_id,
            prof,
        )?);
    }
    Ok(outputs)
}

fn display_control_ready(active_stage: &mut ActiveStage) -> bool {
    active_stage
        .get_dvc::<DisplayControlClient>()
        .is_some_and(|channel| channel.processor().ready())
}

/// 只把当前阶段的握手消息交给激活序列；图形、光标、剪贴板以及断开通知
/// 继续交给 ActiveStage。这里匹配失败不吞包，普通会话处理器仍会校验它。
fn is_activation_frame(
    sequence: &ConnectionActivationSequence,
    action: Action,
    payload: &[u8],
) -> bool {
    if action != Action::X224 {
        return false;
    }
    let Ok(context) = mcs::decode_send_data_indication(payload) else {
        return false;
    };
    if context.channel_id != sequence.io_channel_id() {
        return false;
    }
    let Ok(context) = ironrdp_pdu::rdp::headers::decode_share_control(context) else {
        return false;
    };
    match sequence.connection_activation_state() {
        ConnectionActivationState::CapabilitiesExchange => matches!(
            context.pdu,
            ShareControlPdu::ServerDemandActive(_) | ShareControlPdu::ServerDeactivateAll(_)
        ),
        ConnectionActivationState::ConnectionFinalization { .. } => matches!(
            context.pdu,
            ShareControlPdu::Data(data) if matches!(data.share_data_pdu,
                ShareDataPdu::Synchronize(_) | ShareDataPdu::Control(_) |
                ShareDataPdu::FontMap(_) | ShareDataPdu::ServerSetErrorInfo(_)
            )
        ),
        _ => false,
    }
}

/// 分辨率改变没有新建传输连接。MPPC 的历史由服务器包里的 FLUSHED / AT_FRONT
/// 标志维护；单方清零会把后续的历史引用解成零字节（包括光标尺寸和图形数据）。
/// 同样保留光标缓存，服务器随后仍可能发送 CachedPointer。
/// 画布重建后 tile 缓存作废：即使尺寸不变，新画布也是清零的。
fn reactivate_desktop(
    active_stage: &mut ActiveStage,
    image: &mut DecodedImage,
    tiles: &mut TileCache,
    desktop: DesktopSize,
    share_id: u32,
    enable_server_pointer: bool,
) {
    *image = DecodedImage::new(PixelFormat::BgrX32, desktop.width, desktop.height);
    tiles.invalidate();
    active_stage.set_share_id(share_id);
    active_stage.set_enable_server_pointer(enable_server_pointer);
}

fn process_server_frame(
    active_stage: &mut ActiveStage,
    image: &mut DecodedImage,
    action: Action,
    payload: &[u8],
    fastpath_share_id: u32,
    share_id: u32,
    prof: &mut Prof,
) -> Result<Vec<ActiveStageOutput>> {
    let start = prof.enabled.then(Instant::now);
    let processed = active_stage.process(image, action, payload, None);
    if let Some(start) = start {
        prof.stage_ns += start.elapsed().as_nanos() as u64;
    }
    let mut outputs = processed
        .map_err(|error| anyhow!("{}", t!("rdp.session_failed", detail => error.report())))?;

    // IronRDP 的 set_share_id 只更新 X224 处理器。保留 FastPath 处理器后，
    // 它生成的帧确认还带首次激活的 share ID；服务器换 ID 时按公开编解码 API
    // 重封装确认。常见的 ID 不变路径没有额外解析或分配。
    if action == Action::FastPath && fastpath_share_id != share_id {
        for output in &mut outputs {
            if let ActiveStageOutput::ResponseFrame(frame) = output {
                let mut input = ReadCursor::new(frame);
                let mut rewritten = WriteBuf::new();
                while !input.is_empty() {
                    let request = decode_cursor::<X224<mcs::SendDataRequest<'_>>>(&mut input)?.0;
                    let mut header = decode::<ShareControlHeader>(&request.user_data)?;
                    header.share_id = share_id;
                    mcs::encode_send_data_request(
                        request.initiator_id,
                        request.channel_id,
                        &header,
                        &mut rewritten,
                    )?;
                }
                *frame = rewritten.into_inner();
            }
        }
    }
    Ok(outputs)
}

/// 剪贴板回程消息的下一次投递。
///
/// 返回 `None` 表示这条通道已经关了；`open` 那面旗由调用方在那一刻放倒，
/// 之后这个 future 就永久挂起（见 [`session_loop`] 里的注释）。
async fn clipboard_message(
    clipboard_rx: &mut Option<mpsc::UnboundedReceiver<ClipboardMessage>>,
    open: &AtomicBool,
) -> Option<ClipboardMessage> {
    match clipboard_rx {
        Some(rx) if open.load(Ordering::Relaxed) => rx.recv().await,
        _ => std::future::pending().await,
    }
}

/// 服务器主动断开时，把原因翻成人话。
fn disconnect_reason(reason: &GracefulDisconnectReason) -> SharedString {
    SharedString::from(format!(
        "{}",
        t!("rdp.session_ended", detail => reason.description())
    ))
}

#[cfg(test)]
#[path = "tests/session.rs"]
mod tests;
