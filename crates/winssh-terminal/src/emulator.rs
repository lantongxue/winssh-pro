//! 终端模拟器：一条 PTY、一份屏幕缓冲，以及两者之间的那条泵。
//!
//! 结构照着 zed 的 `crates/terminal/src/terminal.rs` 移植，去掉了 zed 自己那些
//! 东西（任务、超链接、搜索、远程），只留下一个终端必须有的部分：
//!
//! 本机 PTY 的后台 EventLoop 负责轮询、写入、resize 和子进程生命周期。TapPty
//! 将读到的字节送到有界队列，pty_pump 在前台按批交给 write_output，与远端共用
//! OSC 133 和目录解析。终端事件（标题、响铃等）经 pump 送回界面。
//!
//! [`Content`] 是渲染快照。输出只标脏，prepaint 每帧重取一次。
//!
//! 字节源有两条：本机 PTY（`Emulator::spawn`）与远端 SSH 通道
//! （`Emulator::from_ssh`）。两者在 `Transport` 枚举里二选一，解析、缓冲与渲染
//! 都复用同一套：对终端来说，SSH 通道和本机 PTY 都只是一条双向字节流，
//! 输入经 `Transport` 送往对端，输出经 `write_output` 喂回解析器。

use std::{borrow::Cow, collections::HashMap, io, path::PathBuf, sync::Arc, time::Instant};

use alacritty_terminal::{
    event::{Event as AlacEvent, EventListener, Notify as _, OnResize, VoidListener, WindowSize},
    event_loop::{EventLoop, Msg, Notifier},
    grid::{Dimensions, Scroll},
    index::{Column, Direction, Line, Point as AlacPoint},
    selection::{Selection, SelectionType},
    sync::FairMutex,
    term::{
        Config, RenderableCursor, SEMANTIC_ESCAPE_CHARS, Term, TermMode,
        cell::{Cell as AlacCell, Flags},
    },
    tty,
    // `Handler` 是 `Term` 实现的那个解析器回调接口。它得在作用域里，
    // `clear_screen` 这些方法才调得到。
    vte::ansi::{ClearMode, Color as AnsiColor, CursorShape, Handler as _, NamedColor, Processor},
};
use anyhow::{Context as _, Result};
use futures::{StreamExt as _, channel::mpsc};
use gpui_kit::{
    App, AppContext as _, Bounds, Context, Entity, EventEmitter, Keystroke, Modifiers, Pixels,
    Point, SharedString, Size, Task, px,
};
use polling::{Event as PollEvent, PollMode, Poller};

use super::{
    blocks::{BlockTracker, CommandFold, RunningFold},
    history::CommandHistoryTracker,
    keys::to_esc_str,
    local_shell::{default_shell, default_working_directory},
    projection::Projection,
    search::SearchState,
    semantic::{Mark, MarkScanner, command_bounds},
    timestamps::{TimestampTracker, VisibleTimestamp},
};

use russh::{Channel, client::Handle, client::Msg as ClientMsg};
use rust_i18n::t;
use winssh_domain::command_history::{CommandRun, should_record};
use winssh_serial::SerialConnection;
use winssh_ssh::{SshHandler, spawn_bridge};
use winssh_telnet::TelnetConnection;

/// 回卷缓冲保留多少行。10000 行是常见的默认值，也是 zed 的默认值。
const SCROLL_HISTORY_LINES: usize = 10_000;

/// 网格还没量出来之前先用的尺寸。第一帧 prepaint 会立刻按真实字号覆盖它，
/// 但 `Term::new` 需要一个非零的初值 —— 0 行 0 列的网格会让解析器越界。
const INITIAL_COLUMNS: usize = 80;
const INITIAL_LINES: usize = 24;

/// 双击选词时分隔符之外补认的中文标点（含全角空格）。
///
/// alacritty 那张默认表只认 ASCII 标点，而中文句子里没有空格 —— 不补这一档，
/// 双击中文会把逗号句号连同前后整句连成一坨。
const CJK_ESCAPE_CHARS: &str = "，。、；：？！“”‘’（）《》〈〉【】〔〕「」『』…—·　";

/// 四条字节源（PTY / SSH / Telnet / 串口）共用的那份 `Term` 配置。
fn term_config() -> Config {
    Config {
        scrolling_history: SCROLL_HISTORY_LINES,
        // 制表画线也当分隔符，`tree` 的输出才不会连成一坨。
        semantic_escape_chars: format!("{SEMANTIC_ESCAPE_CHARS}─{CJK_ESCAPE_CHARS}"),
        ..Config::default()
    }
}

/// 终端在窗口里占的那一块，连同一个字符格子有多大。
///
/// 行列数由这三个量算出来，所以它同时是 alacritty 的 [`Dimensions`]：
/// 网格的形状归根到底是"这块地方能放下几个格子"。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TerminalBounds {
    pub cell_width: Pixels,
    pub line_height: Pixels,
    pub bounds: Bounds<Pixels>,
}

impl TerminalBounds {
    pub fn new(line_height: Pixels, cell_width: Pixels, bounds: Bounds<Pixels>) -> Self {
        Self {
            cell_width,
            line_height,
            bounds,
        }
    }

    pub fn num_lines(&self) -> usize {
        // `next_up` 是为了别丢掉一行：N 个行高相加再除以行高，浮点上可能落在
        // N-ε，floor 下去就把第一行挤进看不见的回卷区了。
        (self.bounds.size.height / self.line_height)
            .next_up()
            .floor() as usize
    }

    pub fn num_columns(&self) -> usize {
        (self.bounds.size.width / self.cell_width).next_up().floor() as usize
    }

    /// 至少留一行一列：窗口拖到极窄时算出来的 0 行 0 列会让解析器越界。
    fn normalized(mut self) -> Self {
        self.bounds.size.height = self.bounds.size.height.max(self.line_height);
        self.bounds.size.width = self.bounds.size.width.max(self.cell_width);
        self
    }

    fn window_size(&self) -> WindowSize {
        WindowSize {
            num_lines: self.num_lines() as u16,
            num_cols: self.num_columns() as u16,
            cell_width: f32::from(self.cell_width) as u16,
            cell_height: f32::from(self.line_height) as u16,
        }
    }
}

impl Default for TerminalBounds {
    fn default() -> Self {
        let cell_width = px(8.);
        let line_height = px(16.);
        Self::new(
            line_height,
            cell_width,
            Bounds {
                origin: Point::default(),
                size: Size {
                    width: cell_width * INITIAL_COLUMNS as f32,
                    height: line_height * INITIAL_LINES as f32,
                },
            },
        )
    }
}

impl Dimensions for TerminalBounds {
    /// alacritty 只在 `Term::new` 与 `resize` 时读这三个值，而那两处要的都是
    /// 可见区域的形状；回卷缓冲的长度由 [`Config::scrolling_history`] 决定。
    fn total_lines(&self) -> usize {
        self.screen_lines()
    }

    fn screen_lines(&self) -> usize {
        self.num_lines()
    }

    fn columns(&self) -> usize {
        self.num_columns()
    }
}

/// 网格里的一个位置。行号以可见区域的第一行为 0，往上（回卷区）是负数。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct GridPoint {
    pub line: i32,
    pub column: usize,
}

impl GridPoint {
    fn from_alacritty(point: AlacPoint) -> Self {
        Self {
            line: point.line.0,
            column: point.column.0,
        }
    }

    fn to_alacritty(self) -> AlacPoint {
        AlacPoint::new(Line(self.line), Column(self.column))
    }
}

/// 快照里的一个格子：一个字符，加上它自己的颜色与字形。
#[derive(Clone, Debug)]
pub struct GridCell {
    pub point: GridPoint,
    pub(crate) cell: AlacCell,
}

impl GridCell {
    /// 供测试构造：用给定的字符和标志造一个格子。
    #[cfg(test)]
    pub(crate) fn from_parts(line: i32, column: usize, c: char, flags: Flags) -> Self {
        Self {
            point: GridPoint { line, column },
            cell: AlacCell {
                c,
                flags,
                fg: AnsiColor::Named(NamedColor::Foreground),
                bg: AnsiColor::Named(NamedColor::Background),
                ..AlacCell::default()
            },
        }
    }

    pub fn character(&self) -> char {
        self.cell.c
    }

    /// 组合到这个格子上的零宽字符（重音符、emoji 变体选择符）。
    pub fn zero_width(&self) -> Option<&[char]> {
        self.cell.zerowidth()
    }

    pub fn foreground(&self) -> AnsiColor {
        self.cell.fg
    }

    pub fn background(&self) -> AnsiColor {
        self.cell.bg
    }

    pub fn is_inverse(&self) -> bool {
        self.cell.flags.contains(Flags::INVERSE)
    }

    /// 宽字符（CJK、emoji）本身，落在它占的两格里的前一格。
    pub fn is_wide_char(&self) -> bool {
        self.cell.flags.contains(Flags::WIDE_CHAR)
    }

    /// 宽字符（CJK、emoji）占两格，后一格是这样的占位符，不画。
    pub fn is_wide_char_spacer(&self) -> bool {
        self.cell.flags.contains(Flags::WIDE_CHAR_SPACER)
    }

    pub fn is_dim(&self) -> bool {
        self.cell.flags.contains(Flags::DIM)
    }

    pub fn is_bold(&self) -> bool {
        self.cell.flags.contains(Flags::BOLD)
    }

    pub fn is_italic(&self) -> bool {
        self.cell.flags.contains(Flags::ITALIC)
    }

    pub fn has_underline(&self) -> bool {
        self.cell.flags.intersects(Flags::ALL_UNDERLINES)
    }

    pub fn has_undercurl(&self) -> bool {
        self.cell.flags.contains(Flags::UNDERCURL)
    }

    pub fn has_strikeout(&self) -> bool {
        self.cell.flags.contains(Flags::STRIKEOUT)
    }

    /// 这一格是否带 `WRAPLINE` 标志（软换行接到下一行）。
    pub fn is_wrap(&self) -> bool {
        self.cell.flags.contains(Flags::WRAPLINE)
    }

    /// 这个格子除了字符本身还画了别的东西（下划线、反显、删除线）。
    fn has_visible_style(&self) -> bool {
        self.cell
            .flags
            .intersects(Flags::ALL_UNDERLINES | Flags::INVERSE | Flags::STRIKEOUT)
    }

    /// 空格且没有任何装饰，画它和不画它没有区别。
    pub fn is_blank(&self) -> bool {
        self.character() == ' '
            && is_default_background(self.background())
            && !self.has_visible_style()
    }
}

/// 这个颜色就是"终端的默认底色"，也就是不必单独画一块底的那一种。
pub fn is_default_background(color: AnsiColor) -> bool {
    matches!(color, AnsiColor::Named(NamedColor::Background))
}

/// 光标现在在哪儿、长什么样。
#[derive(Clone, Copy, Debug)]
pub struct Cursor {
    pub point: GridPoint,
    pub shape: CursorShape,
}

/// 选中的那一段。行列都含首含尾。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelectionRange {
    pub start: GridPoint,
    pub end: GridPoint,
}

impl SelectionRange {
    pub fn contains(&self, point: GridPoint) -> bool {
        (self.start..=self.end).contains(&point)
    }
}

/// 一帧要画的东西。每批 PTY 事件之后重取一次，渲染只读这份快照。
#[derive(Clone, Debug, Default)]
pub struct Content {
    pub cells: Vec<GridCell>,
    /// 当前屏幕上能折叠的命令行，已换算为屏幕行号。
    pub folds: Vec<CommandFold>,
    /// 当前屏幕上正在执行中的命令块区域（已回车提交、等待下一条提示符）。
    pub running_fold: Option<RunningFold>,
    /// 当前屏幕上可见的命令执行时间锚点（已换算为投影后的屏幕行号）。
    pub timestamps: Vec<VisibleTimestamp>,
    pub cursor: Option<Cursor>,
    pub selection: Option<SelectionRange>,
    /// 可见区域相对缓冲底部的偏移，0 表示贴着最新的输出。
    pub display_offset: usize,
    /// 取快照时回卷区已有的行数。
    pub history_size: usize,
    pub screen_lines: usize,
    pub columns: usize,
    /// 终端当前打开的那些模式。按键要按它翻译，粘贴要按它决定加不加包裹。
    pub mode: TermMode,
}

/// 回卷区的样子，按行计。见 [`Emulator::scrollback`]。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Scrollback {
    /// 视口上面攒了多少行历史。备用屏（vim、htop）没有回卷区，恒为 0。
    pub history: usize,
    /// 视口往回滚过了其中多少行，0 是贴着最新的输出。
    pub display_offset: usize,
    /// 视口有几行。
    pub screen_lines: usize,
}

/// 模拟器往外发的消息。
///
/// 只有"外面需要跟着变"的才发出来。屏幕内容变了不在其列 —— 那走
/// `cx.notify()`，订阅方用 `cx.observe` 收，不必为每一批输出建一个事件。
#[derive(Clone, Copy, Debug)]
pub enum EmulatorEvent {
    /// 窗口标题变了（`OSC 0/2`）。新的标题读 [`Emulator::title`]。
    TitleChanged,
    /// 当前工作目录变了（`OSC 7` / `OSC 9;9`）。新的目录读 [`Emulator::cwd`]。
    CwdChanged,
    /// 响铃（`\a`）。
    Bell,
    /// 子进程结束了，这条会话到此为止。
    Exited,
    /// 有命令跑完了。跑完的那几条用 [`Emulator::take_commands`] 取。
    ///
    /// 和标题一个路子：事件只说"有变化"，内容另取 —— 这个枚举是 `Copy` 的，
    /// 一条命令文本挂在上面就不是了，而它每帧都在被到处传。
    CommandRecorded,
    /// 远端在等着 rz / sz 的交代：[`Emulator::zmodem_offer`] 现在有东西了。
    ZmodemOffer,
    /// 有几句要跟用户说的话（自动落盘时跳过的文件），用
    /// [`Emulator::take_zmodem_notices`] 取。和命令历史同一个路子：事件是
    /// `Copy` 的，话在别处排着队。
    ZmodemNotice,
    /// 一场 ZMODEM 收场了：[`Emulator::take_zmodem_outcome`] 拿终局。
    ZmodemFinished,
}

/// 终端的字节源：要么是本机 PTY，要么是远端 SSH 通道，要么是远端 Telnet
/// 会话，要么是本机串口设备。
enum Transport {
    Pty(Notifier),
    Ssh(winssh_ssh::SshBridge),
    Telnet(winssh_telnet::TelnetBridge),
    Serial(winssh_serial::SerialBridge),
    None,
}

/// ZMODEM 会话在跑的时候，多久没有对端字节就当它没气了。
///
/// 上传时回执每 ≤64 KiB 就来一次，下载更是连着来 —— 一分钟没有一点动静，
/// 那边基本已经不在了（进程被暂停、链路断了、`sz` 被 Ctrl+Z 了），拖着只是
/// 让进度条停在原地。
const ZMODEM_SILENT_GIVE_UP: std::time::Duration = std::time::Duration::from_secs(60);

/// 冷却期的基数：正常收场短一点（只需吞掉 `OO` 与尾随的换行），
/// 取消/失败长一点（对端停手前已经在路上的字节更多）。
const ZMODEM_COOLDOWN_DONE: std::time::Duration = std::time::Duration::from_millis(600);
const ZMODEM_COOLDOWN_ABORT: std::time::Duration = std::time::Duration::from_millis(1500);
/// 冷却期内还在来字节就顺延，但最多延到这儿。
const ZMODEM_COOLDOWN_MAX: std::time::Duration = std::time::Duration::from_millis(3000);
/// 冷却收尾要求的静默：最后一枚字节之后安安静静地过这么久，尾巴里
/// 剩的才是"提示符"而不是"残渣中间的一截"。
const ZMODEM_COOLDOWN_QUIET: std::time::Duration = std::time::Duration::from_millis(250);

/// 指纹扫描器扣住候选前缀之后的兜底放行时限：签名被网络切在两个 chunk
/// 之间是常事（毫秒级接上），但下一段永远不来时不能把字节永远扣着。
const ZMODEM_HOLD_RELEASE: std::time::Duration = std::time::Duration::from_millis(400);

/// ZMODEM 状态机的驱动节拍：会话在跑时每拍推一轮、顺带处理
/// 决策过期与冷却到期。一帧的预算里，250ms 一拍的重量可以忽略。
const ZMODEM_TICK: std::time::Duration = std::time::Duration::from_millis(250);

/// 一次 `zmodem_drive` 里最多推几轮会话（每轮内部还有
/// [`zmodem::session`] 的步数预算）。轮数到顶就挂一个 1ms 的续批任务，
/// 让渲染帧插得进来。
const ZMODEM_DRIVE_ROUNDS: usize = 4;

/// ZMODEM 在这条终端上的挂载点。
///
/// 字节路由的四个态（与 `src/zmodem/` 的模块文档一一对应）：
///
/// - [`ZmodemState::Idle`]：嗅探器在扫签名，其余字节原样进屏幕；
/// - [`ZmodemState::OfferSend`]：远端 `rz` 认出来了，等用户在弹窗上选文件
///   —— 这段里对端重试的 `ZRINIT` 全吞；
/// - [`ZmodemState::Run`]：会话在跑，入站字节都归它（接收侧等落点的那一段
///   也不例外，那时状态机自己会停在手动接受上）；
/// - [`ZmodemState::Cooldown`]：取消/收场之后的一小段，协议残渣不进屏幕，
///   尾巴留到最后按文本判据放出来。
struct ZmodemSlot {
    /// Idle 态的签名扫描器。
    scanner: winssh_zmodem::Scanner,
    state: ZmodemState,
    /// 最近一次有远端字节到达（冷却顺延用它）。
    last_inbound: Instant,
    /// 远端 `rz` 等决策的开始时刻（决策过期的计时起点）。
    offered_at: Option<Instant>,
    /// 这一件提议已经报给界面过了，别重复弹窗。
    offer_notified: bool,
    /// 攒着要跟用户说的话，等界面来取。
    notices: Vec<String>,
    /// 已经收场、还没被界面取走的终局。
    outcome: Option<winssh_zmodem::Outcome>,
    /// 续批任务已经挂上了没有（同一时间只挂一个）。
    resume_armed: bool,
    /// 兜底放行任务已经挂上了没有。
    hold_release_armed: bool,
    /// 节拍任务已经挂上了没有。
    ticker_armed: bool,
}

impl ZmodemSlot {
    fn new() -> Self {
        Self {
            scanner: winssh_zmodem::Scanner::new(),
            state: ZmodemState::Idle,
            last_inbound: Instant::now(),
            offered_at: None,
            offer_notified: false,
            notices: Vec::new(),
            outcome: None,
            resume_armed: false,
            hold_release_armed: false,
            ticker_armed: false,
        }
    }
}

enum ZmodemState {
    Idle,
    /// 远端 `rz` 在等选文件，会话还没建。
    OfferSend,
    Run(Box<winssh_zmodem::Session>),
    Cooldown {
        /// 最早放行时刻（静默一久就顺延，不超过 `hard_until`）。
        until: Instant,
        /// 最晚放行时刻：字节一直来也要收手。
        hard_until: Instant,
        tail: winssh_zmodem::CooledTail,
    },
}

/// 一条终端（PTY 或 SSH）。
pub struct Emulator {
    /// 真实屏幕缓冲，写入与解析统一在前台执行。
    pub(super) term: Arc<FairMutex<Term<EventProxy>>>,
    transport: Transport,
    /// [`Emulator::write_output`] 用的解析器。它有跨调用的状态（一个转义序列
    /// 可能被切在两次写入之间），所以要留着，不能每次现建一个。
    parser: Processor,
    bounds: TerminalBounds,
    content: Content,
    title: Option<String>,
    /// shell 通过 `OSC 7` / `OSC 9;9` 主动上报的当前工作目录。
    cwd: Option<String>,
    exited: bool,
    /// 上一次报给对端的鼠标格子。移动与拖动只在**跨过格子边界**时才报一次，
    /// 不然一次划过屏幕就是几百条报文，对端（btop、vim）会被淹掉。
    last_mouse_cell: Option<(usize, usize)>,
    /// OSC 133 / OSC 7 / 清屏切屏的旁路解析（见 [`super::semantic`]）。和 `parser`
    /// 一样有跨调用的状态，一条序列可能被切在两次写入之间。
    marks: MarkScanner,
    /// 原生 OSC 133 状态机（仅用于增强终端左侧执行时间槽的精确退出码与耗时）。
    command: CommandState,
    /// 纯本地命令历史追踪器（零注入、不依赖 OSC 133）。
    history_tracker: CommandHistoryTracker,
    /// 命令块模式的状态与已完成区块列表。
    blocks: BlockTracker,
    /// 命令执行时间追踪器（与命令块并行，未开显示时也在后台轻量记录）。
    timestamps: TimestampTracker,
    /// 已经认出来、还没被取走的那几条。通常最多一条 —— 界面在事件里当场就取。
    recorded: Vec<CommandRun>,
    /// 终端内搜索。`None` 表示搜索栏没开着，那时下面两个字段也没有意义。
    pub(super) search: Option<SearchState>,
    /// 输出批次的计数，防抖重扫用它判断"这一觉里有没有来新东西"。
    pub(super) scan_epoch: u32,
    /// 已经有一个防抖重扫在等着了，不要再起第二个。
    pub(super) scan_armed: bool,
    /// 事件泵。丢掉它就等于停掉这条会话的更新。
    _pump: Task<()>,
    /// PTY / 远端输出转发任务（GPUI 侧）。丢掉它就停掉字节流。
    _ssh_forward: Option<Task<()>>,
    /// ZMODEM 在这条终端上的挂载点（见 [`ZmodemSlot`]）。
    zmodem: ZmodemSlot,
    /// 仅测试：`Transport::None` 下 `transport_send` 送出的字节都落在这里，
    /// 让协议方向在离线的用例里也验得出来。
    #[cfg(any(test, feature = "test-support"))]
    sent_by_test: Vec<Vec<u8>>,
}

impl Emulator {
    /// 在本机开一条 shell，默认值见 [`Self::spawn_with`]。
    ///
    /// 失败的原因只有一个：PTY 开不出来（没有可用的 pty 设备、shell 不存在），
    /// 错误里带着系统给的原话。
    ///
    /// SSH 通道由 [`Self::from_ssh`] 承接，两者共用下面这一整套解析与缓冲 ——
    /// 对终端来说，SSH 通道和本机 PTY 都只是一条双向字节流，从通道里读到的字节走
    /// [`Emulator::write_output`]。
    pub fn spawn(working_directory: Option<PathBuf>, cx: &mut App) -> Result<Entity<Self>> {
        Self::spawn_with(working_directory, None, cx)
    }

    /// 同 [`Self::spawn`]，只是给 PTY 指定了要跑的程序（如 `wsl.exe -d Ubuntu`）。
    ///
    /// `shell` 为 `None` 时用 [`default_shell`]：Windows 上检测到 PowerShell 7
    /// 就用它，否则是系统默认 shell（Windows 自带 powershell，Unix 登录 shell）。
    /// `working_directory` 为 `None` 时落在当前用户的 home（见
    /// [`default_working_directory`]），而不是继承应用进程的当前目录。
    pub fn spawn_with(
        working_directory: Option<PathBuf>,
        shell: Option<tty::Shell>,
        cx: &mut App,
    ) -> Result<Entity<Self>> {
        let bounds = TerminalBounds::default();
        let (events_tx, events_rx) = mpsc::unbounded();

        let config = term_config();
        let term = Arc::new(FairMutex::new(Term::new(
            config,
            &bounds,
            EventProxy(events_tx),
        )));

        let options = tty::Options {
            shell: shell.or_else(default_shell),
            working_directory: working_directory.or_else(default_working_directory),
            drain_on_exit: true,
            env: child_env(),
            #[cfg(not(windows))]
            child_signal_mask: None,
            #[cfg(windows)]
            escape_args: false,
        };
        // 第三个参数是给子进程的 `WINDOWID`。GPUI 不给我们平台窗口句柄，
        // 而这个变量只有 X11 下的少数程序（xdotool、xterm -into）会读，留 0。
        let pty = tty::new(&options, bounds.window_size(), 0)
            .with_context(|| t!("emulator.open_pty_failed").to_string())?;
        // 至多排队八个 64 KiB 批次，刷屏时由后台读取线程承受反压。
        let (output_tx, output_rx) = tokio::sync::mpsc::channel(8);
        let pty = TapPty::new(pty, output_tx);

        // EventLoop 必须持有一份 Term，且 pty_read 会在调用 read 之前预占其锁。
        // TapPty 不返回可解析字节，给它一个最小的独立终端。若共用真实终端，
        // 队列满时读线程会等前台取数据，而前台会等读线程释放这把锁。
        let mut minimum = bounds;
        minimum.bounds.size = Size {
            width: minimum.cell_width * 2.,
            height: minimum.line_height,
        };
        let placeholder = Term::new(Config::default(), &minimum, VoidListener);
        let event_loop = EventLoop::new(
            Arc::new(FairMutex::new(placeholder)),
            VoidListener,
            pty,
            options.drain_on_exit,
            false,
        )
        .with_context(|| t!("emulator.event_loop_failed").to_string())?;
        let pty = Notifier(event_loop.channel());
        // 返回的 join handle 丢掉：这条线程的生命周期由 `Msg::Shutdown` 管，
        // 也就是 `Emulator` 的 `Drop`。
        let _ = event_loop.spawn();

        Ok(cx.new(|cx| {
            let mut this = Self {
                term,
                transport: Transport::Pty(pty),
                parser: Processor::new(),
                marks: MarkScanner::default(),
                command: CommandState::Idle,
                history_tracker: CommandHistoryTracker::default(),
                blocks: BlockTracker::default(),
                timestamps: TimestampTracker::default(),
                recorded: Vec::new(),
                bounds,
                content: Content::default(),
                title: None,
                cwd: None,
                exited: false,
                last_mouse_cell: None,
                search: None,
                scan_epoch: 0,
                scan_armed: false,
                zmodem: ZmodemSlot::new(),
                #[cfg(any(test, feature = "test-support"))]
                sent_by_test: Vec::new(),
                _pump: cx.spawn(async move |this, cx| pump(this, events_rx, cx).await),
                _ssh_forward: None,
            };
            this.snapshot();
            let forward = cx.spawn(async move |this, cx| {
                pty_pump(this, output_rx, cx).await;
            });
            this._ssh_forward = Some(forward);
            this
        }))
    }

    /// 基于已建立的 SSH 通道创建一个终端。
    ///
    /// 与 [`Self::spawn`] 不同，这里没有 PTY 与子进程，字节源是 `channel`。
    /// 调用方需已完成 `connect → authenticate → channel_open_session → request_pty → request_shell`，
    /// 这里只负责把通道的双向字节流与 `Term` 黏合：输入经 `SshBridge::input_tx` 送往
    /// `channel.data`，输出经 `channel.wait` 回到 `write_output`。
    pub fn from_ssh(
        handle: Arc<Handle<SshHandler>>,
        channel: Channel<ClientMsg>,
        cx: &mut App,
    ) -> Entity<Self> {
        let bounds = TerminalBounds::default();
        let (events_tx, events_rx) = mpsc::unbounded();

        let config = term_config();
        let term = Arc::new(FairMutex::new(Term::new(
            config,
            &bounds,
            EventProxy(events_tx.clone()),
        )));

        let (bridge, output_rx) = spawn_bridge(handle, channel);

        cx.new(|cx| {
            let mut this = Self {
                term,
                transport: Transport::Ssh(bridge),
                parser: Processor::new(),
                marks: MarkScanner::default(),
                command: CommandState::Idle,
                history_tracker: CommandHistoryTracker::default(),
                blocks: BlockTracker::default(),
                timestamps: TimestampTracker::default(),
                recorded: Vec::new(),
                bounds,
                content: Content::default(),
                title: None,
                cwd: None,
                exited: false,
                last_mouse_cell: None,
                search: None,
                scan_epoch: 0,
                scan_armed: false,
                zmodem: ZmodemSlot::new(),
                #[cfg(any(test, feature = "test-support"))]
                sent_by_test: Vec::new(),
                _pump: cx.spawn(async move |this, cx| pump(this, events_rx, cx).await),
                _ssh_forward: None,
            };
            this.snapshot();
            // SSH 输出转发：把远端字节喂回 `write_output`，复用解析与快照路径。
            let forward = cx.spawn(async move |this, cx| {
                ssh_pump(this, output_rx, cx).await;
            });
            this._ssh_forward = Some(forward);
            this
        })
    }

    /// 基于一条已经建立的 Telnet 会话创建一个终端。
    ///
    /// 与 [`Self::from_ssh`] 是同一个形状：`TelnetConnection` 已经握着 socket
    /// 与两条 OS 线程（reader / writer），这里只把 `bridge` 塞进 `Transport`，
    /// 再把 `output_rx` 里的字节接到 `write_output` 上 —— 终端本身不知道
    /// 底下的字节是从 SSH 通道里来的还是从一条 Telnet 里读出来的。
    ///
    /// 与 SSH 的差别只在没有 `handle` 那一份 Arc：Telnet 一条 socket 就是
    /// 一条会话，不会在同一条连接上再开一条 shell 或子系统。
    pub fn from_telnet(conn: TelnetConnection, cx: &mut App) -> Entity<Self> {
        let bounds = TerminalBounds::default();
        let (events_tx, events_rx) = mpsc::unbounded();

        let config = term_config();
        let term = Arc::new(FairMutex::new(Term::new(
            config,
            &bounds,
            EventProxy(events_tx.clone()),
        )));

        let TelnetConnection {
            bridge,
            mut output_rx,
        } = conn;

        cx.new(|cx| {
            let mut this = Self {
                term,
                transport: Transport::Telnet(bridge),
                parser: Processor::new(),
                marks: MarkScanner::default(),
                command: CommandState::Idle,
                history_tracker: CommandHistoryTracker::default(),
                blocks: BlockTracker::default(),
                timestamps: TimestampTracker::default(),
                recorded: Vec::new(),
                bounds,
                content: Content::default(),
                title: None,
                cwd: None,
                exited: false,
                last_mouse_cell: None,
                search: None,
                scan_epoch: 0,
                scan_armed: false,
                zmodem: ZmodemSlot::new(),
                #[cfg(any(test, feature = "test-support"))]
                sent_by_test: Vec::new(),
                _pump: cx.spawn(async move |this, cx| pump(this, events_rx, cx).await),
                _ssh_forward: None,
            };
            this.snapshot();
            // Telnet 输出转发：从桥那端把远端字节喂回 `write_output`。
            // 与 SSH 用的是同一条 pump 逻辑，只是通道类型不一样。
            let forward = cx.spawn(async move |this, cx| {
                remote_pump(this, &mut output_rx, cx).await;
            });
            this._ssh_forward = Some(forward);
            this
        })
    }

    /// 基于一条已经打开的串口会话创建一个终端。
    ///
    /// 与 [`Self::from_telnet`] 逐字同构：`SerialConnection` 已经握着设备
    /// 句柄与两条 OS 线程（reader / writer），这里只把 `bridge` 塞进
    /// `Transport`，再把 `output_rx` 里的字节接到 `write_output` 上 ——
    /// 终端本身不知道底下的字节是从 SSH 通道、Telnet 还是串口来的。
    ///
    /// 与 Telnet 的差别：串口是本机设备，没有窗口尺寸协议（[`Self::resize`]
    /// 对它是个空操作），本地回显是用户在主机表单里拧的明确开关而不是
    /// 自适应嗅探（见 `Transport::Serial` 那条分支的注释）。
    pub fn from_serial(conn: SerialConnection, cx: &mut App) -> Entity<Self> {
        let bounds = TerminalBounds::default();
        let (events_tx, events_rx) = mpsc::unbounded();

        let config = term_config();
        let term = Arc::new(FairMutex::new(Term::new(
            config,
            &bounds,
            EventProxy(events_tx.clone()),
        )));

        let SerialConnection {
            bridge,
            mut output_rx,
        } = conn;

        cx.new(|cx| {
            let mut this = Self {
                term,
                transport: Transport::Serial(bridge),
                parser: Processor::new(),
                marks: MarkScanner::default(),
                command: CommandState::Idle,
                history_tracker: CommandHistoryTracker::default(),
                blocks: BlockTracker::default(),
                timestamps: TimestampTracker::default(),
                recorded: Vec::new(),
                bounds,
                content: Content::default(),
                title: None,
                cwd: None,
                exited: false,
                last_mouse_cell: None,
                search: None,
                scan_epoch: 0,
                scan_armed: false,
                zmodem: ZmodemSlot::new(),
                #[cfg(any(test, feature = "test-support"))]
                sent_by_test: Vec::new(),
                _pump: cx.spawn(async move |this, cx| pump(this, events_rx, cx).await),
                _ssh_forward: None,
            };
            this.snapshot();
            // 串口输出转发：从桥那端把设备字节喂回 `write_output`。
            // 与 SSH / Telnet 用的是同一条 pump 逻辑。
            let forward = cx.spawn(async move |this, cx| {
                remote_pump(this, &mut output_rx, cx).await;
            });
            this._ssh_forward = Some(forward);
            this
        })
    }

    /// 仅用于测试或无需通道的占位终端，不持有任何传输层。
    ///
    /// 它**不是**一条活着的终端（见 [`Self::live`]）：拨号时摆在屏幕上的
    /// "正在连接"用它，拨失败了留下的也是它。
    pub fn new_empty(cx: &mut App) -> Entity<Self> {
        let bounds = TerminalBounds::default();
        let (events_tx, events_rx) = mpsc::unbounded();
        let config = term_config();
        let term = Arc::new(FairMutex::new(Term::new(
            config,
            &bounds,
            EventProxy(events_tx.clone()),
        )));
        cx.new(|cx| {
            let mut this = Self {
                term,
                transport: Transport::None,
                parser: Processor::new(),
                marks: MarkScanner::default(),
                command: CommandState::Idle,
                history_tracker: CommandHistoryTracker::default(),
                blocks: BlockTracker::default(),
                timestamps: TimestampTracker::default(),
                recorded: Vec::new(),
                bounds,
                content: Content::default(),
                title: None,
                cwd: None,
                exited: false,
                last_mouse_cell: None,
                search: None,
                scan_epoch: 0,
                scan_armed: false,
                zmodem: ZmodemSlot::new(),
                #[cfg(any(test, feature = "test-support"))]
                sent_by_test: Vec::new(),
                _pump: cx.spawn(async move |this, cx| pump(this, events_rx, cx).await),
                _ssh_forward: None,
            };
            this.snapshot();
            this
        })
    }

    pub fn content(&self) -> &Content {
        &self.content
    }

    /// 子进程报上来的窗口标题。shell 一般设成 `user@host: cwd`，
    /// 会话的基本信息栏用它显示当前目录。
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// 子进程通过 `OSC 7` / `OSC 9;9` 上报的当前工作目录。
    pub fn cwd(&self) -> Option<&str> {
        self.cwd.as_deref()
    }

    /// 光标所在行以及紧邻的上一行文本（仅在拖放释放瞬间按需锁一次 `Term` 读取，
    /// 绝不在渲染热路径里调用）。
    pub fn prompt_lines(&self) -> Vec<String> {
        let term = self.term.lock();
        let cursor_line = term.grid().cursor.point.line;
        let topmost = term.topmost_line();
        let last_col = term.last_column();
        let mut lines = Vec::with_capacity(2);
        if cursor_line > topmost {
            let prev = cursor_line - 1;
            lines.push(term.bounds_to_string(
                AlacPoint::new(prev, Column(0)),
                AlacPoint::new(prev, last_col),
            ));
        }
        lines.push(term.bounds_to_string(
            AlacPoint::new(cursor_line, Column(0)),
            AlacPoint::new(cursor_line, last_col),
        ));
        lines
    }

    /// 命令块只影响本地行映射。切换开关既不发送输入，也不改命令历史状态机。
    pub fn set_block_mode(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.blocks.enabled == enabled {
            return;
        }
        let mut term = self.term.lock();
        self.blocks.enabled = enabled;
        self.blocks.clear();
        self.blocks.sync(&term);
        term.selection = None;
        drop(term);
        self.refresh(cx);
    }

    pub fn block_mode(&self) -> bool {
        self.blocks.enabled
    }

    /// 切换是否展示命令执行时间（不影响后台持续记录，重新开启可立刻回看历史命令时间）。
    pub fn set_command_timestamps(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.timestamps.enabled == enabled {
            return;
        }
        self.timestamps.enabled = enabled;
        self.refresh(cx);
    }

    pub fn command_timestamps(&self) -> bool {
        self.timestamps.enabled
    }

    /// 当前是否正处于备用屏（`btop`、`vim`、`tmux` 等全屏 TUI 程序）。
    ///
    /// 供 `TerminalGridElement::prepaint` 在计算左右留白之前实时查询，
    /// 进入备用屏首帧即可收起时间槽，将完整列宽还给全屏程序。
    pub fn in_alt_screen(&self) -> bool {
        self.term.lock().mode().contains(TermMode::ALT_SCREEN)
    }

    pub fn folds_enabled(&self) -> bool {
        self.blocks.enabled
            && self.search.is_none()
            && !self
                .term
                .lock()
                .mode()
                .intersects(TermMode::ALT_SCREEN | TermMode::MOUSE_MODE)
    }

    fn projection(&self, term: &Term<EventProxy>) -> Projection {
        self.blocks.projection(term, self.search.is_some())
    }

    pub fn toggle_fold(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.folds_enabled() {
            self.blocks.toggle(&mut self.term.lock(), Some(id), false);
            self.refresh(cx);
        }
    }

    pub fn fold_all(&mut self, collapsed: bool, cx: &mut Context<Self>) {
        if self.folds_enabled() {
            self.blocks.toggle(&mut self.term.lock(), None, collapsed);
            self.refresh(cx);
        }
    }

    /// 传入快照中指针命中的行，命令行和展开的输出都能打开同一个块的菜单。
    pub fn fold_at(&self, line: i32) -> Option<(u64, bool)> {
        if !self.folds_enabled() {
            return None;
        }
        let term = self.term.lock();
        self.blocks.at(&term, self.projection(&term).physical(line))
    }

    pub fn block_cwd_at(&self, line: i32) -> Option<SharedString> {
        if !self.folds_enabled() {
            return None;
        }
        let term = self.term.lock();
        self.blocks
            .cwd_at(&term, self.projection(&term).physical(line))
            .map(|s| SharedString::from(s.to_owned()))
    }

    pub fn copy_block(
        &self,
        id: u64,
        include_command: bool,
        include_output: bool,
    ) -> Option<String> {
        if !self.folds_enabled() {
            return None;
        }
        self.blocks
            .copy(&self.term.lock(), id, include_command, include_output)
    }

    /// 供吸顶条展示的单行命令摘要。
    pub fn block_command_preview(&self, id: u64) -> Option<SharedString> {
        if !self.folds_enabled() {
            return None;
        }
        self.blocks
            .command_preview(&self.term.lock(), id)
            .map(SharedString::from)
    }

    /// 将指定命令块的命令行滚动回视口顶部。
    pub fn scroll_to_block(&mut self, id: u64, cx: &mut Context<Self>) {
        if !self.folds_enabled() {
            return;
        }
        let scrolled = {
            let mut term = self.term.lock();
            self.blocks.scroll_to_header(&mut term, id)
        };
        if scrolled {
            self.refresh(cx);
        }
    }

    /// 已完成命令块的 `(总数, 已折叠数)`；未启用命令块、搜索中或备用屏下为 `(0, 0)`。
    pub fn block_counts(&self) -> (usize, usize) {
        if !self.folds_enabled() {
            return (0, 0);
        }
        self.blocks.counts(&self.term.lock())
    }

    /// ZMODEM 当前是否正在占用这条终端。
    pub fn is_zmodem_busy(&self) -> bool {
        self.zmodem_busy()
    }

    pub fn exited(&self) -> bool {
        self.exited
    }

    /// 这条终端背后还有一条活着的字节源吗：至少得有一条真的传输
    /// （PTY / SSH / Telnet / 串口），而且它还没走到头。
    ///
    /// 占位终端（[`Self::new_empty`]）**不**算。它从建出来的那一刻就摆在那儿，
    /// 拨号还没落地、拨失败了也不会走开 —— 拿它当"连着"，标签页上那颗连接点
    /// 就永远是红的（SSH 会话断没断都看不出来）。
    pub fn live(&self) -> bool {
        !self.exited && !matches!(self.transport, Transport::None)
    }

    /// 把终端记成"到头了"，并报一声 [`EmulatorEvent::Exited`]。
    ///
    /// PTY / SSH / Telnet / 串口由各自的输出泵处理最后一段字节。通道关了、
    /// 设备断了，泵收尾时就地补这一声（见 `ssh_pump` / `remote_pump`）。
    /// 占位终端拨号失败时也走这里：那一刻它才真的"到头"。
    pub fn mark_exited(&mut self, cx: &mut Context<Self>) {
        if self.exited {
            return;
        }
        self.exited = true;
        // 断开连接时结算时间槽中的运行态命令与待定命令历史（如 `exit` / `reboot`）。
        self.timestamps.finish_on_exit();
        self.command = CommandState::Idle;
        let recorded = {
            let term = self.term.lock();
            let before = self.recorded.len();
            self.history_tracker
                .finish_on_exit(&term, &mut self.recorded);
            self.recorded.len() != before
        };
        if recorded {
            cx.emit(EmulatorEvent::CommandRecorded);
        }
        cx.emit(EmulatorEvent::Exited);
        cx.notify();
    }

    pub fn bounds(&self) -> TerminalBounds {
        self.bounds
    }

    /// 把网格调整到新的尺寸。
    ///
    /// 只在行列数或格子尺寸真的变了的时候动手：拖窗口边缘时每一帧的像素尺寸
    /// 都不一样，逐帧 resize 会让子进程被 `SIGWINCH` 淹掉，画面跟着抖。
    ///
    /// 刻意不发 `cx.notify()`：这个方法由元素的 prepaint 调用，那时候这一帧
    /// 已经在画了，再请求一帧就成了死循环。
    pub fn resize(&mut self, bounds: TerminalBounds) {
        let bounds = bounds.normalized();
        let unchanged = self.bounds.num_lines() == bounds.num_lines()
            && self.bounds.num_columns() == bounds.num_columns()
            && self.bounds.cell_width == bounds.cell_width
            && self.bounds.line_height == bounds.line_height;
        self.bounds = bounds;
        if unchanged {
            return;
        }

        {
            let mut term = self.term.lock();
            let geometry_changed = term.columns() != bounds.num_columns()
                || term.history_size() + term.screen_lines().saturating_sub(bounds.num_lines())
                    > SCROLL_HISTORY_LINES;
            let block_reflow = self.blocks.enabled && geometry_changed;
            let ts_reflow = self.timestamps.has_records() && geometry_changed;
            let history_reflow = self.history_tracker.has_pending() && geometry_changed;
            let block_starts = block_reflow.then(|| self.blocks.logical_starts(&term));
            let ts_starts = ts_reflow.then(|| self.timestamps.logical_starts(&term));
            let history_starts = history_reflow.then(|| self.history_tracker.logical_starts(&term));
            term.resize(bounds);
            if let Some(starts) = block_starts {
                self.blocks.reflow(&term, &starts);
            }
            if let Some(starts) = ts_starts {
                self.timestamps.reflow(&term, &starts);
            }
            if let Some(starts) = history_starts {
                self.history_tracker
                    .reflow(&term, &starts, &mut self.recorded);
            }
        }
        match &self.transport {
            Transport::Pty(pty) => {
                // 发不出去只可能是事件循环已经退了，那时候子进程也没了，没人需要这个消息。
                let _ = pty.0.send(Msg::Resize(bounds.window_size()));
            }
            Transport::Ssh(bridge) => {
                let size = bounds.window_size();
                let _ = bridge
                    .window_tx
                    .send((size.num_cols as u32, size.num_lines as u32));
            }
            Transport::Telnet(bridge) => {
                // Telnet 走 IAC SB NAWS，只带列与行两个数；像素尺寸协议里没有。
                let size = bounds.window_size();
                let _ = bridge
                    .window_tx
                    .send((size.num_cols as u32, size.num_lines as u32));
            }
            Transport::Serial(_) => {
                // 串口没有窗口尺寸这一说：NAWS 是 Telnet 的协商，线上只有字节。
                // 屏幕多大只影响本地渲染，对端一无所知。
            }
            Transport::None => {}
        }
        // 不在这儿重取快照：这个方法只被元素的 prepaint 调用，紧接着 prepaint
        // 就会 `snapshot` 一次。这里再取一遍是把同一屏拷两次。
    }

    /// 把一段字节直接喂给解析器，当成是对端发过来的输出。
    ///
    /// 不经过 PTY，所以子进程不知道有这回事。两个用处：一是开场那几行说明
    /// （见 [`crate::ui::panels::TerminalPanel`]），二是 SSH 传输接上以后
    /// 从通道里读到的字节 —— 那时候这个方法就是终端的主要输入口。
    ///
    /// 换行要写 `\r\n`：`\n` 只是往下一行，不回到第一列，这是终端而不是文件。
    ///
    /// 同一段字节喂两遍：一遍给屏幕（`parser`），一遍给 OSC 133 的旁路扫描器
    /// （`marks`，见 [`super::semantic`]）。屏幕那一遍一个字节都没变 ——
    /// 命令历史是从这条流上**看**出来的，没往对端多发过任何东西。
    ///
    /// 两遍是错开走的：扫描器扫到一个标记就停，把它**连同标记那串转义序列**
    /// 吃掉的那一段先交给屏幕，于是标记被处理的那一刻，屏幕正好是标记所指的
    /// 那一刻 —— 这时候读到的光标才是对的。一口气扫完再读，读到的是这一整段
    /// 画完之后的样子，`B` 记下的列和 `C` 圈出的行就都错位了。
    pub fn write_output(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        // ZMODEM 是第一道关：认出手就是协议的路（字节不进屏幕），冷却期还要
        // 把协议残渣挡掉。见 [`ZmodemSlot`] 与 `src/zmodem/`。
        let terminal = self.zmodem_intake(bytes, cx);
        if !terminal.is_empty() {
            self.write_terminal(&terminal, cx);
        }
        self.zmodem_drive(cx);
        self.refresh(cx);
    }

    /// 把一段字节喂给屏幕与标记扫描器（[`Emulator::write_output`] 的终端那半）。
    fn write_terminal(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        let recorded = feed(
            bytes,
            &self.term,
            &mut self.parser,
            &mut self.marks,
            &mut self.command,
            &mut self.history_tracker,
            &mut self.blocks,
            &mut self.timestamps,
            &mut self.recorded,
        );
        if let Some(cwd) = self.marks.take_cwd()
            && self.cwd.as_deref() != Some(cwd.as_str())
        {
            self.cwd = Some(cwd);
            cx.emit(EmulatorEvent::CwdChanged);
        }
        if recorded {
            cx.emit(EmulatorEvent::CommandRecorded);
        }
        self.note_output_under_search(cx);
    }

    /// 取走已经认出来的那几条命令，清空队列。
    pub fn take_commands(&mut self) -> Vec<CommandRun> {
        std::mem::take(&mut self.recorded)
    }

    /// 往对端写一段字节：PTY 时走 PTY，SSH / Telnet / 串口时走各自的桥。
    pub fn input(&mut self, bytes: impl Into<Cow<'static, [u8]>>, cx: &mut Context<Self>) {
        // ZMODEM 占着这条终端的时候，键盘与粘贴都不往对端送：那边在跑协议，
        // 插进去的字节会把它搅乱。要停它，只有进度条上那颗"取消"。
        if self.zmodem_busy() {
            return;
        }
        // 有输入就意味着用户在跟最新的输出打交道：跳回底部，并撤掉选中
        // —— 那一段的位置是按当前视图记的，滚过之后就不是原来那一段了。
        self.clear_selection();
        self.scroll(Scroll::Bottom, cx);
        let bytes: Cow<'static, [u8]> = bytes.into();
        // 只看提交动作。括号粘贴以 ESC [ 201 ~ 结束，粘贴正文里的换行不算回车。
        if !bytes.is_empty() {
            let term = self.term.lock();
            if self.blocks.enabled {
                let submit = matches!(bytes.last(), Some(b'\r' | b'\n'));
                self.blocks.input(&term, submit, || {
                    self.cwd
                        .clone()
                        .or_else(|| super::cwd::parse_title_directory(self.title.as_deref()?))
                });
            }
            let history_recorded = self
                .history_tracker
                .on_input(&term, &bytes, &mut self.recorded);
            let started = self.timestamps.on_input(&term, &bytes);
            drop(term);
            if history_recorded {
                cx.emit(EmulatorEvent::CommandRecorded);
            }
            if started {
                self.refresh(cx);
            }
        }
        match &self.transport {
            Transport::Pty(pty) => pty.notify(bytes),
            Transport::Ssh(bridge) => {
                let _ = bridge.input_tx.send(bytes.into_owned());
            }
            Transport::Telnet(bridge) => {
                // HK Telnet Server 那一类"管道到 cmd.exe"的服务器在 shell
                // 阶段不做远端回显；bridge 会跟踪"最近用户发送 / 最近服务器
                // 有回音"的时间戳，一旦发现用户刚打过字而服务器 500ms 静默,
                // 就把这一帧在本地回显一份。见 [`winssh_telnet::LocalEcho`]。
                let local_echo = bridge.should_local_echo();
                let owned = bytes.into_owned();
                let _ = bridge.input_tx.send(owned.clone());
                if local_echo {
                    self.write_output(&owned, cx);
                }
            }
            Transport::Serial(bridge) => {
                // 本地回显是主机表单里那个开关：串口的对端是一块硬件，
                // 它回显不回显用户自己清楚，不做 Telnet 那种自适应嗅探。
                // 开着就把这一帧同时写一份到屏幕上，见
                // [`winssh_serial::SerialSettings::local_echo`]。
                let local_echo = bridge.local_echo();
                let owned = bytes.into_owned();
                bridge.send(owned.clone());
                if local_echo {
                    self.write_output(&owned, cx);
                }
            }
            Transport::None => {
                // 占位终端：直接回显，给用户一个"还没连上"的反馈
                self.write_output(&bytes, cx);
            }
        }
    }

    fn send_bytes(&mut self, bytes: Vec<u8>) {
        // ZMODEM 占着终端时这些一律不发：对端在跑 `rz`/`sz`，没有谁在等
        // 鼠标位置。协议自己的出站不走这里，见 [`Self::transport_send`]。
        if self.zmodem_busy() {
            return;
        }
        self.transport_send(bytes);
    }

    /// 往对端写一段字节（不做 ZMODEM 挂起检查）。
    fn transport_send(&mut self, bytes: Vec<u8>) {
        match &self.transport {
            Transport::Pty(pty) => pty.notify(bytes),
            Transport::Ssh(bridge) => {
                let _ = bridge.input_tx.send(bytes);
            }
            Transport::Telnet(bridge) => {
                let _ = bridge.input_tx.send(bytes);
            }
            Transport::Serial(bridge) => {
                bridge.send(bytes);
            }
            Transport::None => {
                // 占位终端没有对端；测试拿它当"收件箱"验协议方向。
                #[cfg(any(test, feature = "test-support"))]
                self.sent_by_test.push(bytes);
            }
        }
    }

    /// ZMODEM 是不是正占着这条终端（有会话在跑，或者在等用户决策）。
    fn zmodem_busy(&self) -> bool {
        matches!(
            self.zmodem.state,
            ZmodemState::OfferSend | ZmodemState::Run(_)
        )
    }

    // ─── ZMODEM（rz / sz）────────────────────────────────────────────────────

    /// 远端字节进屏幕前的第一道关。返回该进屏幕的那一段。
    ///
    /// 四个态各自的路由见 [`ZmodemSlot`]；Idle 态里签名扫到一半的候选
    /// 前缀会被扣住，扣住时挂一个兜底（[`Self::zmodem_flush_hold`]），
    /// 免得下一段永远不来时那几个字节永远不见天日。
    fn zmodem_intake<'a>(&mut self, bytes: &'a [u8], cx: &mut Context<Self>) -> Cow<'a, [u8]> {
        self.zmodem.last_inbound = Instant::now();
        match &self.zmodem.state {
            ZmodemState::Idle => {}
            // 等用户选文件：对端重试的 ZRINIT 全吞。
            ZmodemState::OfferSend => return Cow::Borrowed(&[]),
            // 会话在跑：入站字节都归它。
            ZmodemState::Run(_) => {
                if let ZmodemState::Run(session) = &mut self.zmodem.state {
                    session.feed(bytes);
                }
                return Cow::Borrowed(&[]);
            }
            // 冷却：全吞，尾巴留着；字节还在来就顺延，不超过硬顶。
            ZmodemState::Cooldown { .. } => {
                let now = Instant::now();
                if let ZmodemState::Cooldown {
                    tail,
                    until,
                    hard_until,
                } = &mut self.zmodem.state
                {
                    tail.swallow(bytes);
                    *until = (now + ZMODEM_COOLDOWN_QUIET).min(*hard_until).max(*until);
                }
                return Cow::Borrowed(&[]);
            }
        }

        if !winssh_zmodem::config::enabled() {
            return Cow::Borrowed(bytes);
        }
        let routed = self.zmodem.scanner.route(bytes);
        if self.zmodem.scanner.has_hold() {
            self.zmodem_arm_hold_release(cx);
        }
        if let Some(trigger) = routed.trigger {
            self.zmodem_open(trigger, cx);
        }
        routed.terminal
    }

    /// 认出一枚握手：接收（远端 `sz`）当场建会话，发送（远端 `rz`）先摆
    /// 提议等用户选文件。
    fn zmodem_open(&mut self, trigger: winssh_zmodem::Trigger, cx: &mut Context<Self>) {
        self.zmodem.offer_notified = false;
        self.zmodem.offered_at = None;
        match trigger.kind {
            winssh_zmodem::TriggerKind::Receive => {
                // 会话当场建：它会把 `ZRINIT` 排上，对端收到才会把 `ZFILE`
                // （文件名与大小）送过来 —— 弹窗与自动落盘都靠它。
                match winssh_zmodem::Session::receive(&trigger.bytes) {
                    Ok(session) => {
                        self.zmodem.state = ZmodemState::Run(Box::new(session));
                        self.zmodem_arm_ticker(cx);
                    }
                    Err(error) => log::warn!("ZMODEM 接收会话建不起来：{error:#}"),
                }
            }
            winssh_zmodem::TriggerKind::Send => {
                self.zmodem.state = ZmodemState::OfferSend;
                self.zmodem.offered_at = Some(Instant::now());
                self.zmodem.offer_notified = true;
                self.zmodem_arm_ticker(cx);
                cx.emit(EmulatorEvent::ZmodemOffer);
            }
        }
    }

    /// 推一轮 ZMODEM：把会话的线字节送出去、把协议往前推、处理提议与终局。
    ///
    /// 轮数用完就挂一个 1ms 的续批任务 —— 上传是自驱泵（不等入站字节也要
    /// 接着读文件），不能让一次调用把一帧占死。
    fn zmodem_drive(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.zmodem.state, ZmodemState::Run(_)) {
            return;
        }
        // 把会话从槽里取出来推进，推完再放回去 —— 免得隔着枚举借用 self。
        let ZmodemState::Run(mut session) =
            std::mem::replace(&mut self.zmodem.state, ZmodemState::Idle)
        else {
            unreachable!("刚检查过是 Run");
        };

        let out = session.take_out();
        if !out.is_empty() {
            self.transport_send(out);
        }

        let mut resume = false;
        for round in 0..ZMODEM_DRIVE_ROUNDS {
            let more = session.step();
            let out = session.take_out();
            if !out.is_empty() {
                self.transport_send(out);
            }
            self.zmodem_handle_offer(&mut session, cx);
            let notices = session.take_warnings();
            if !notices.is_empty() {
                self.zmodem.notices.extend(notices);
                cx.emit(EmulatorEvent::ZmodemNotice);
            }
            if session.outcome().is_some() {
                break;
            }
            if !more {
                break;
            }
            if round + 1 == ZMODEM_DRIVE_ROUNDS {
                resume = true;
            }
        }

        match session.outcome().cloned() {
            Some(outcome) => {
                // 收场：剩下的入站字节进冷却（`OO`、尾随换行、报错行都在这
                // 一段里淌完），终局挂着等界面来取。
                let leftover = session.take_leftover();
                let base = match outcome {
                    winssh_zmodem::Outcome::Completed { .. } => ZMODEM_COOLDOWN_DONE,
                    _ => ZMODEM_COOLDOWN_ABORT,
                };
                self.zmodem_enter_cooldown(&leftover, base);
                self.zmodem.outcome = Some(outcome);
                self.zmodem.offer_notified = false;
                self.zmodem.offered_at = None;
                cx.emit(EmulatorEvent::ZmodemFinished);
            }
            None => {
                self.zmodem.state = ZmodemState::Run(session);
                if resume {
                    self.zmodem_arm_resume(cx);
                }
            }
        }
    }

    /// 会话摆出了提议（接收侧文件宣布了）：自动模式直接落默认目录，
    /// 否则报给界面弹确认框。
    fn zmodem_handle_offer(
        &mut self,
        session: &mut winssh_zmodem::Session,
        cx: &mut Context<Self>,
    ) {
        if session.offer().is_none() {
            self.zmodem.offer_notified = false;
            self.zmodem.offered_at = None;
            return;
        }
        if self.zmodem.offer_notified {
            return;
        }
        // 只报一次：决策还挂着时，每一轮驱动都会再走到这里。
        self.zmodem.offer_notified = true;
        self.zmodem.offered_at = Some(Instant::now());

        let config = winssh_zmodem::config::global();
        if config.ask_before_receive {
            cx.emit(EmulatorEvent::ZmodemOffer);
            return;
        }

        // 自动模式：直接落默认目录；打不开就跳过这一个（对端会接着下一个），
        // 并跟用户说一声 —— 不说话的跳过是最坏的。
        let name = match session.offer() {
            Some(winssh_zmodem::Offer::Receive { name, .. }) => name.clone(),
            _ => return,
        };
        let dir = config.dir_or_start_dir();
        if let Err(error) = session.accept(&dir) {
            let notice = format!(
                "{}",
                t!(
                    "zmodem.skipped_file",
                    name => name.clone(),
                    error => format!("{error:#}"),
                )
            );
            self.zmodem_notice(notice, cx);
            if let Err(error) = session.skip_current() {
                log::warn!("ZMODEM 跳过文件失败：{error:#}");
            }
        }
    }

    /// 记一句要跟用户说的话，并叫界面来取。
    fn zmodem_notice(&mut self, message: String, cx: &mut Context<Self>) {
        self.zmodem.notices.push(message);
        cx.emit(EmulatorEvent::ZmodemNotice);
    }

    /// 进冷却：把这段残渣先吞进尾巴，其后的字节也全归它，直到静下来。
    fn zmodem_enter_cooldown(&mut self, seed: &[u8], base: std::time::Duration) {
        let now = Instant::now();
        let mut tail = winssh_zmodem::CooledTail::new();
        tail.swallow(seed);
        self.zmodem.state = ZmodemState::Cooldown {
            until: now + base,
            hard_until: now + ZMODEM_COOLDOWN_MAX,
            tail,
        };
    }

    /// 冷却到期：尾巴里那段"看着像终端文本"的字节放回屏幕。
    fn zmodem_release_cooldown(&mut self, cx: &mut Context<Self>) {
        let ZmodemState::Cooldown { mut tail, .. } =
            std::mem::replace(&mut self.zmodem.state, ZmodemState::Idle)
        else {
            return;
        };
        if let Some(text) = tail.release() {
            self.write_terminal(&text, cx);
        }
    }

    /// 节拍：处理决策过期、对端没气、冷却到期；会话在跑就再推一轮。
    ///
    /// 由 [`Self::zmodem_arm_ticker`] 挂上的任务按 [`ZMODEM_TICK`] 的
    /// 节奏调它。
    fn zmodem_tick(&mut self, cx: &mut Context<Self>) {
        let decision_expired = self
            .zmodem
            .offered_at
            .is_some_and(|since| since.elapsed() >= winssh_zmodem::config::DECISION_TIMEOUT);

        // 冷却：静下来又到了最早放行时刻就放行；字节一直来就到硬顶收手。
        if matches!(self.zmodem.state, ZmodemState::Cooldown { .. }) {
            let (until, hard_until) = match &self.zmodem.state {
                ZmodemState::Cooldown {
                    until, hard_until, ..
                } => (*until, *hard_until),
                _ => unreachable!("刚检查过是 Cooldown"),
            };
            let now = Instant::now();
            let quiet = now.duration_since(self.zmodem.last_inbound) >= ZMODEM_COOLDOWN_QUIET;
            if now >= hard_until || (now >= until && quiet) {
                self.zmodem_release_cooldown(cx);
            }
            return;
        }

        // 远端 `rz` 等太久：对端多半已经放弃了，放它走。
        if matches!(self.zmodem.state, ZmodemState::OfferSend) {
            if decision_expired {
                self.transport_send(winssh_zmodem::can_run());
                self.zmodem_notice(t!("zmodem.notify_timeout").to_string(), cx);
                self.zmodem_enter_cooldown(&[], ZMODEM_COOLDOWN_ABORT);
                self.zmodem.offer_notified = false;
                self.zmodem.offered_at = None;
                // 确认框可能还开着：发一发收场信号让它自己收起来。
                cx.emit(EmulatorEvent::ZmodemFinished);
            }
            return;
        }

        if matches!(self.zmodem.state, ZmodemState::Run(_)) {
            let (waiting_decision, quiet_for) = match &self.zmodem.state {
                ZmodemState::Run(session) => (session.offer().is_some(), session.quiet_for()),
                _ => unreachable!("刚检查过是 Run"),
            };
            if waiting_decision && decision_expired {
                // 用户一直没点头，对端多半也等不下去了。
                if let ZmodemState::Run(session) = &mut self.zmodem.state {
                    session.abandon(t!("zmodem.notify_timeout").to_string());
                }
                self.zmodem_drive(cx);
            } else if !waiting_decision && quiet_for >= ZMODEM_SILENT_GIVE_UP {
                // 等决策的窗口里对端本来就在安静地重试，不算"没气"。
                if let ZmodemState::Run(session) = &mut self.zmodem.state {
                    session.abandon(t!("zmodem.notify_peer_gone").to_string());
                }
                self.zmodem_drive(cx);
            } else {
                self.zmodem_drive(cx);
            }
        }
    }

    /// 挂一个节拍任务；回到 Idle 之后任务自己收手。
    fn zmodem_arm_ticker(&mut self, cx: &mut Context<Self>) {
        if self.zmodem.ticker_armed {
            return;
        }
        self.zmodem.ticker_armed = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(ZMODEM_TICK).await;
                let keep_going = this
                    .update(cx, |this, cx| {
                        this.zmodem_tick(cx);
                        if matches!(this.zmodem.state, ZmodemState::Idle) {
                            // 先放标记再收手：下一场会话要能挂上新的节拍。
                            this.zmodem.ticker_armed = false;
                            false
                        } else {
                            true
                        }
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    /// 一次驱动没推完（预算到顶）：挂一个 1ms 的续批，让渲染帧插进来。
    fn zmodem_arm_resume(&mut self, cx: &mut Context<Self>) {
        if self.zmodem.resume_armed {
            return;
        }
        self.zmodem.resume_armed = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(1))
                .await;
            _ = this.update(cx, |this, cx| {
                this.zmodem.resume_armed = false;
                this.zmodem_drive(cx);
            });
        })
        .detach();
    }

    /// 扫描器扣住了候选前缀（签名可能被切成两段）：挂一个兜底。
    fn zmodem_arm_hold_release(&mut self, cx: &mut Context<Self>) {
        if self.zmodem.hold_release_armed {
            return;
        }
        self.zmodem.hold_release_armed = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(ZMODEM_HOLD_RELEASE).await;
            _ = this.update(cx, |this, cx| {
                this.zmodem.hold_release_armed = false;
                this.zmodem_flush_hold(cx);
            });
        })
        .detach();
    }

    /// 把扫描器扣住的候选前缀放出来，当作普通输出进屏幕。
    pub fn zmodem_flush_hold(&mut self, cx: &mut Context<Self>) {
        if !self.zmodem.scanner.has_hold() {
            return;
        }
        let held = self.zmodem.scanner.flush();
        self.write_terminal(&held, cx);
        self.refresh(cx);
    }

    /// 远端在等交代的那件事（没有就是 `None`）。
    pub fn zmodem_offer(&self) -> Option<winssh_zmodem::Offer> {
        match &self.zmodem.state {
            ZmodemState::OfferSend => Some(winssh_zmodem::Offer::Send),
            ZmodemState::Run(session) => session.offer().cloned(),
            _ => None,
        }
    }

    /// ZMODEM 的进度读数；没有在跑的传输就是 `None`。
    ///
    /// 接收侧"等落点"的那一段不算：那时该看的是弹窗，不是进度条。
    pub fn zmodem_progress(&self) -> Option<winssh_zmodem::Progress> {
        match &self.zmodem.state {
            ZmodemState::Run(session) if session.offer().is_none() => Some(session.progress()),
            _ => None,
        }
    }

    /// 取走攒下的提醒（跳过某个文件之类）。
    pub fn take_zmodem_notices(&mut self) -> Vec<String> {
        std::mem::take(&mut self.zmodem.notices)
    }

    /// 取走已经收场的终局（没取走之前一直挂着）。
    pub fn take_zmodem_outcome(&mut self) -> Option<winssh_zmodem::Outcome> {
        self.zmodem.outcome.take()
    }

    /// 用户确认了落点：打开目标文件、请对端从 0 开始发。
    ///
    /// 打开失败时把错误原样带回去（弹窗那边可以换个目录再试）——
    /// 这是唯一个会带着用户看得懂的理由失败在弹窗面前的路径。
    pub fn zmodem_accept_save(
        &mut self,
        dir: std::path::PathBuf,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        let ZmodemState::Run(session) = &mut self.zmodem.state else {
            anyhow::bail!("{}", t!("zmodem.no_pending_file"));
        };
        session.accept(&dir)?;
        self.zmodem.offer_notified = false;
        self.zmodem.offered_at = None;
        self.zmodem_drive(cx);
        Ok(())
    }

    /// 用户挑好了要上传的文件：建发送会话，自己送 `ZRQINIT` 起手。
    pub fn zmodem_accept_send(
        &mut self,
        files: Vec<std::path::PathBuf>,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        if !matches!(self.zmodem.state, ZmodemState::OfferSend) {
            anyhow::bail!("{}", t!("zmodem.no_pending_file"));
        }
        let session = winssh_zmodem::Session::send(files)?;
        self.zmodem.state = ZmodemState::Run(Box::new(session));
        self.zmodem.offer_notified = false;
        self.zmodem.offered_at = None;
        self.zmodem_arm_ticker(cx);
        self.zmodem_drive(cx);
        Ok(())
    }

    /// 用户按了取消（或者等决策过期、对端没气了之后由节拍代手）。
    pub fn zmodem_cancel(&mut self, cx: &mut Context<Self>) {
        match std::mem::replace(&mut self.zmodem.state, ZmodemState::Idle) {
            ZmodemState::Run(mut session) => {
                session.cancel();
                // 放回去，让 drive 把 CAN 排出去、把终局结算掉。
                self.zmodem.state = ZmodemState::Run(session);
                self.zmodem_drive(cx);
            }
            ZmodemState::OfferSend => {
                // 会话都还没建：一串 CAN 直接送出去，对端 `rz` 读到就停手。
                self.transport_send(winssh_zmodem::can_run());
                self.zmodem_enter_cooldown(&[], ZMODEM_COOLDOWN_ABORT);
                self.zmodem.offer_notified = false;
                self.zmodem.offered_at = None;
                // 让节拍在冷却到期时收尾。
                self.zmodem_arm_ticker(cx);
            }
            other => self.zmodem.state = other,
        }
    }

    /// 仅测试：占位终端上协议方向送出的字节（`transport_send` 的收件箱）。
    // 跨 crate：根包的 ui 测试（zmodem 传输那几幅）经它取走发往对端的字节，故门在
    // `test-support` 特性后面（与 `sent_by_test` 字段同进同退），根包 dev-dependencies 点亮。
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn take_sent_by_test(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.sent_by_test)
    }

    /// 一下按键。返回是否被终端吃掉了 —— 没吃掉的留给窗口的快捷键。
    pub fn key_down(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) -> bool {
        if let Some(esc) = to_esc_str(keystroke, self.content.mode, false) {
            let bytes = match esc {
                Cow::Borrowed(esc) => Cow::Borrowed(esc.as_bytes()),
                Cow::Owned(esc) => Cow::Owned(esc.into_bytes()),
            };
            self.input(bytes, cx);
            return true;
        }

        // 普通字符走这里。`key_char` 是 GPUI 把输入法与键盘布局都算进去之后
        // 的结果，所以中文、重音符、非 US 布局的符号都能直接送出去。
        match keystroke.key_char.as_ref() {
            Some(text) if !text.is_empty() && keystroke.modifiers.is_subset_of(&SHIFT_ONLY) => {
                self.input(text.clone().into_bytes(), cx);
                true
            }
            _ => false,
        }
    }

    /// 粘贴一段文本。编码见 [`paste_bytes`]。
    pub fn paste(&mut self, text: &str, cx: &mut Context<Self>) {
        let bracketed = self.content.mode.contains(TermMode::BRACKETED_PASTE);
        self.input(paste_bytes(text, bracketed), cx);
    }

    /// 滚轮。`lines` 为正表示往回看（显示更早的输出），按住 Shift 时强制
    /// 走本地回卷 —— 那是各家终端约定的"绕过程序、我要自己滚"的逃生门。
    ///
    /// 三条去向由 [`wheel_route`] 决定：报给对端、翻译成方向键、或者本地回卷。
    /// 中间那条是备用屏（btop、htop、less）能用滚轮的唯一原因 —— 那种屏幕没有
    /// 回卷区，滚动得由程序自己做，而它只认方向键或鼠标报文。
    pub fn scroll_lines(&mut self, lines: i32, mods: &Modifiers, cx: &mut Context<Self>) {
        if lines == 0 {
            return;
        }
        match wheel_route(self.content.mode, mods.shift, lines > 0) {
            WheelRoute::Report { base } => {
                // 滚轮没有自己的位置，报的是指针上一次停在的那一格 —— 这也是
                // xterm 的做法，`btop` 靠它判断滚的是哪个面板。
                let (column, line) = self.last_mouse_cell.unwrap_or((0, 0));
                for _ in 0..lines.unsigned_abs() {
                    self.write_mouse(base, mods, column, line, true);
                }
            }
            WheelRoute::Arrows { seq } => {
                let mut out = Vec::with_capacity(seq.len() * lines.unsigned_abs() as usize);
                for _ in 0..lines.unsigned_abs() {
                    out.extend_from_slice(seq);
                }
                self.send_bytes(out);
            }
            WheelRoute::Scrollback => self.scroll(Scroll::Delta(lines), cx),
        }
    }

    fn scroll(&mut self, scroll: Scroll, cx: &mut Context<Self>) {
        // 备用屏（vim、htop 这类全屏程序）没有回卷区，没什么可滚的。
        if self.content.mode.contains(TermMode::ALT_SCREEN) {
            return;
        }
        let mut term = self.term.lock();
        if let Scroll::Delta(lines) = scroll {
            let view = self.projection(&term);
            let offset = view.offset().saturating_add_signed(lines as isize);
            let delta = view.raw_offset(offset) as i32 - term.grid().display_offset() as i32;
            term.scroll_display(Scroll::Delta(delta));
        } else {
            term.scroll_display(scroll);
        }
        drop(term);
        self.refresh(cx);
    }

    /// 滚动条与滚轮都以折叠后的可见行计数。
    pub fn scroll_to(&mut self, display_offset: usize, cx: &mut Context<Self>) {
        let mut term = self.term.lock();
        let target = self.projection(&term).raw_offset(display_offset);
        let delta = target as i32 - term.grid().display_offset() as i32;
        if delta != 0 {
            term.scroll_display(Scroll::Delta(delta));
            drop(term);
            self.refresh(cx);
        }
    }

    /// 回卷区此刻的样子，读的是活的 `Term` 而不是上一帧的快照 —— 滚轮刚滚过
    /// 的那一帧，快照还没重取，滚动条按它画就会慢一拍。
    ///
    /// 只试着拿锁：读线程正握着锁时返回 `None`，滚动条沿用上一帧的样子，
    /// 不为了刷一个滑块把整帧卡在锁上。
    pub fn scrollback(&self) -> Option<Scrollback> {
        let term = self.term.try_lock_unfair()?;
        let view = self.projection(&term);
        Some(Scrollback {
            history: view.history(),
            display_offset: view.offset(),
            screen_lines: term.screen_lines(),
        })
    }

    /// 对端此刻是不是要自己收鼠标。
    ///
    /// 开着的时候点击、拖动、悬停都归它（btop 的行高亮、vim 的 `set mouse=a`、
    /// lazygit 的面板切换），本地的划词选中让位 —— 按住 Shift 可以抢回来。
    pub fn mouse_mode(&self) -> bool {
        self.content.mode.intersects(TermMode::MOUSE_MODE)
    }

    /// 按下。`column` / `line` 是可见区域里的格子坐标，0 起。
    pub fn mouse_press(
        &mut self,
        button: gpui_kit::MouseButton,
        column: usize,
        line: usize,
        mods: &Modifiers,
    ) {
        let Some(base) = button_base(button) else {
            return;
        };
        self.last_mouse_cell = Some((column, line));
        self.write_mouse(base, mods, column, line, true);
    }

    /// 松开。
    pub fn mouse_release(
        &mut self,
        button: gpui_kit::MouseButton,
        column: usize,
        line: usize,
        mods: &Modifiers,
    ) {
        let Some(base) = button_base(button) else {
            return;
        };
        self.write_mouse(base, mods, column, line, false);
    }

    /// 按着键移动。只有开了 `MOUSE_DRAG` 或 `MOUSE_MOTION` 的程序要这个。
    pub fn mouse_drag(
        &mut self,
        button: gpui_kit::MouseButton,
        column: usize,
        line: usize,
        mods: &Modifiers,
    ) {
        if self.last_mouse_cell == Some((column, line)) {
            return;
        }
        if !self
            .content
            .mode
            .intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION)
        {
            return;
        }
        let Some(base) = button_base(button) else {
            return;
        };
        self.last_mouse_cell = Some((column, line));
        // 拖动的按钮编码是"按下的编码 + 32"。
        self.write_mouse(base + 32, mods, column, line, true);
    }

    /// 不按键移动。只有开了 `MOUSE_MOTION`（1003）的程序要这个 ——
    /// btop 的行悬停高亮就靠它。
    pub fn mouse_motion(&mut self, column: usize, line: usize, mods: &Modifiers) {
        if self.last_mouse_cell == Some((column, line)) {
            return;
        }
        if !self.content.mode.contains(TermMode::MOUSE_MOTION) {
            return;
        }
        self.last_mouse_cell = Some((column, line));
        self.write_mouse(35, mods, column, line, true);
    }

    fn write_mouse(&mut self, base: u8, mods: &Modifiers, column: usize, line: usize, down: bool) {
        let sgr = self.content.mode.contains(TermMode::SGR_MOUSE);
        if let Some(msg) = encode_mouse(sgr, base, mods, column, line, down) {
            self.send_bytes(msg);
        }
    }

    /// 清屏：回卷区一起丢掉，光标所在那一行提到最上面。
    ///
    /// 做法与 zed 的 `clear_saved_screen` 一致。之所以要搬那一行而不是简单地
    /// 把整块重置掉：光标那一行上通常正是提示符（`user@host $ `），
    /// 一起清掉的话屏幕上就一个字都没有了，得再敲一次回车才看得见提示符。
    pub fn clear(&mut self, cx: &mut Context<Self>) {
        let mut term = self.term.lock();
        term.clear_screen(ClearMode::Saved);

        // 光标那一行以上全部重置。
        let cursor = term.grid().cursor.point;
        term.grid_mut().reset_region(..cursor.line);

        // 再把那一行原样搬到第 0 行。
        let columns = term.grid().columns();
        let line: Vec<AlacCell> = term.grid()[cursor.line][..Column(columns)].to_vec();
        for (column, cell) in line.into_iter().enumerate() {
            term.grid_mut()[Line(0)][Column(column)] = cell;
        }
        term.grid_mut().cursor.point = AlacPoint::new(Line(0), cursor.column);

        // 它下面的都清掉。
        if term.screen_lines() > 1 {
            term.grid_mut().reset_region(Line(1)..);
        }
        term.scroll_display(Scroll::Bottom);
        drop(term);
        let before = self.recorded.len();
        self.history_tracker.on_reset(&mut self.recorded);
        let recorded = self.recorded.len() != before;
        self.blocks.clear();
        self.timestamps.clear();
        if recorded {
            cx.emit(EmulatorEvent::CommandRecorded);
        }
        self.refresh(cx);
    }

    /// 整个缓冲的文本，回卷区也算进去。
    pub fn text(&self) -> String {
        let term = self.term.lock();
        let start = AlacPoint::new(term.topmost_line(), Column(0));
        let end = AlacPoint::new(term.bottommost_line(), term.last_column());
        term.bounds_to_string(start, end)
    }

    /// 缓冲最底下那 `lines` 行的文本（回卷区也算）—— 智能助手"看看终端"读的
    /// 就是它。末尾的空行不算，见 [`tail_text`]。
    pub fn tail_text(&self, lines: usize) -> String {
        tail_text(&self.term.lock(), lines)
    }

    /// 选中的文本。没选中任何东西时是 `None`。
    pub fn selected_text(&self) -> Option<String> {
        let term = self.term.lock();
        let view = self.projection(&term);
        if view.is_identity() {
            return term.selection_to_string().filter(|text| !text.is_empty());
        }
        // 拖过折叠区时只复制可见的文字。每个片段仍由 Alacritty 合并软换行。
        let selection = term.selection.as_ref()?;
        let range = selection.to_range(&term)?;
        let mut start = range.start;
        let mut pieces = Vec::new();
        for gap in view.hidden() {
            if gap.end <= start.line.0 || gap.start > range.end.line.0 {
                continue;
            }
            if start.line.0 < gap.start {
                let end = AlacPoint::new(Line(gap.start - 1), term.last_column());
                pieces.push(term.bounds_to_string(start, end));
            }
            start = AlacPoint::new(Line(gap.end), Column(0));
        }
        if start <= range.end {
            pieces.push(term.bounds_to_string(start, range.end));
        }
        let mut text = pieces.join("\n");
        if selection.ty == SelectionType::Lines {
            text.push('\n');
        }
        (!text.is_empty()).then_some(text)
    }

    /// 现在有没有选中什么。
    ///
    /// 读快照而不是 [`Self::selected_text`]：后者要把整段选区拼成一个 `String`
    /// 才知道它非空，而右键菜单每次弹出都要问一遍"复制"该不该灰掉。
    pub fn has_selection(&self) -> bool {
        self.content.selection.is_some()
    }

    /// 全选：从回卷区最上面一行到缓冲最下面一行。
    ///
    /// 选的是整个缓冲而不是看得见的那一屏 —— "全选"在终端里的意思一向是
    /// "连滚上去的那些也算"，和 [`Self::text`] 取的范围一致。
    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        let mut term = self.term.lock();
        let start = AlacPoint::new(term.topmost_line(), Column(0));
        let end = AlacPoint::new(term.bottommost_line(), term.last_column());
        let mut selection = Selection::new(SelectionType::Simple, start, Direction::Left);
        selection.update(end, Direction::Right);
        term.selection = Some(selection);
        drop(term);
        self.refresh(cx);
    }

    /// 开始拖选。`ty` 决定这一下选的是字符、词还是整行；`side` 说的是指针落在
    /// 首格的哪半边 —— 右半边意味着"从这格**之后**起选"，alacritty 按它削掉
    /// 首格（见 [`Selection::new`]）。
    pub fn start_selection(
        &mut self,
        point: GridPoint,
        side: Direction,
        ty: SelectionType,
        cx: &mut Context<Self>,
    ) {
        let mut term = self.term.lock();
        let mut start = point.to_alacritty();
        start.line = Line(self.projection(&term).physical(point.line));
        term.selection = Some(Selection::new(ty, start, side));
        drop(term);
        self.refresh(cx);
    }

    /// 把选中的那一端拖到新的位置。没有正在选的东西时什么也不做。
    pub fn extend_selection(&mut self, point: GridPoint, side: Direction, cx: &mut Context<Self>) {
        let mut term = self.term.lock();
        let Some(mut selection) = term.selection.take() else {
            return;
        };
        let mut end = point.to_alacritty();
        end.line = Line(self.projection(&term).physical(point.line));
        selection.update(end, side);
        term.selection = Some(selection);
        drop(term);
        self.refresh(cx);
    }

    /// 拖选自动滚动走一步：本地回卷 `lines` 行，再把选区的活动端钉到视口
    /// 上沿或下沿的同一列 —— 指针已经跑到网格外面了，这一端能到哪儿
    /// 就到哪儿。
    ///
    /// 滚到回卷区顶（或底）之后 `scroll_display` 自然空转，视口不动也就不
    /// 请求重画。备用屏没有回卷区，本来就是空转。
    pub fn drag_scroll_extend(
        &mut self,
        lines: i32,
        column: usize,
        side: Direction,
        cx: &mut Context<Self>,
    ) {
        if lines == 0 {
            return;
        }
        let mut term = self.term.lock();
        let before = term.grid().display_offset();
        let view = self.projection(&term);
        let offset = view
            .offset()
            .saturating_add_signed(lines as isize)
            .min(view.history());
        let after = view.raw_offset(offset);
        term.scroll_display(Scroll::Delta(after as i32 - before as i32));
        let row = if lines > 0 {
            0
        } else {
            view.visible_rows().saturating_sub(1)
        };
        let point = AlacPoint::new(
            Line(view.physical(row as i32 - offset as i32)),
            Column(column),
        );
        if let Some(mut selection) = term.selection.take() {
            selection.update(point, side);
            term.selection = Some(selection);
        }
        drop(term);
        if before != after {
            self.refresh(cx);
        }
    }

    /// 收掉选区并重画。右键复制档复制完用它收高亮 —— 选区留着的话，
    /// 下一次右键还会走复制而不是粘贴（VSCode 同款手感）。
    pub fn deselect(&mut self, cx: &mut Context<Self>) {
        self.clear_selection();
        self.refresh(cx);
    }

    fn clear_selection(&mut self) {
        self.term.lock().selection = None;
    }

    /// 一批事件处理完之后请求重画。
    ///
    /// **这里不再重取快照。** 取快照（`snapshot`）是把整屏格子拷一遍的活，过去
    /// 挂在每个事件批次上 —— SSH 那条路径甚至是每收一个数据包一次，而它比屏幕
    /// 真正重绘的次数勤得多。现在它跟着 `cx.notify()` 一起交给 GPUI：GPUI 把一帧
    /// 内所有 notify 合并成一次重绘（对齐 vsync），快照就在那一次重绘的 prepaint
    /// 里取。于是"拷整屏"从按输入速率降到了按帧速率，且每帧最多一次。
    /// 屏幕内容本身就在 `Term` 里，快照只是它给渲染用的一份缓存。
    pub(super) fn refresh(&mut self, cx: &mut Context<Self>) {
        cx.notify();
    }

    /// 从 `Term` 里取一份渲染用的快照。由元素的 prepaint 每帧调一次。
    ///
    /// 跨 crate：终端图元（`crate::ui::elements` 里）每帧经它刷快照，故 `pub`。
    pub fn snapshot(&mut self) {
        let term = self.term.lock();
        let content = term.renderable_content();

        // 复用上帧那串格子的容量：`mem::take` 拿回来、清空、再装满，屏幕尺寸
        // 不变时整段重绘一次堆分配都不发生。过去每批现开一个
        // `Vec::with_capacity`，是刷屏时最稳定的一笔分配开销。
        let mut cells = std::mem::take(&mut self.content.cells);
        cells.clear();
        let grid = term.grid();
        let view = self.projection(&term);
        let mut folds = std::mem::take(&mut self.content.folds);
        self.blocks
            .visible(&term, &view, self.search.is_some(), &mut folds);
        let running_fold = self.blocks.running(&term, &view, self.search.is_some());
        let mut timestamps = std::mem::take(&mut self.content.timestamps);
        self.timestamps.visible(&term, &view, &mut timestamps);
        if view.is_identity() {
            cells.reserve(content.display_iter.size_hint().0);
            cells.extend(content.display_iter.map(|cell| GridCell {
                point: GridPoint::from_alacritty(cell.point),
                cell: cell.cell.clone(),
            }));
        } else {
            // 折叠只改变取哪几行。仍然是一屏原始字格，颜色、字形、链接与选区共用同一坐标系。
            cells.reserve(view.visible_rows() * grid.columns());
            for row in 0..view.visible_rows() {
                let line = row as i32 - view.offset() as i32;
                let source = &grid[Line(view.physical(line))];
                cells.extend((0..grid.columns()).map(|column| GridCell {
                    point: GridPoint { line, column },
                    cell: source[Column(column)].clone(),
                }));
            }
        }
        let project = |point: GridPoint| {
            Some(GridPoint {
                line: view.visual(point.line)?,
                column: point.column,
            })
        };
        self.content = Content {
            cells,
            folds,
            running_fold,
            timestamps,
            cursor: cursor(content.cursor, content.mode).and_then(|mut c| {
                c.point = project(c.point)?;
                Some(c)
            }),
            selection: content.selection.and_then(|range| {
                Some(SelectionRange {
                    start: project(GridPoint::from_alacritty(range.start))?,
                    end: project(GridPoint::from_alacritty(range.end))?,
                })
            }),
            display_offset: view.offset(),
            history_size: view.history(),
            screen_lines: grid.screen_lines(),
            columns: grid.columns(),
            mode: content.mode,
        };
    }

    fn handle(&mut self, event: AlacEvent, cx: &mut Context<Self>) {
        match event {
            // 屏幕脏了。快照在这一批的末尾统一重取，这里不用做别的。
            AlacEvent::Wakeup | AlacEvent::MouseCursorDirty => {}
            AlacEvent::Title(title) => {
                self.title = Some(title);
                cx.emit(EmulatorEvent::TitleChanged);
            }
            AlacEvent::ResetTitle => {
                self.title = None;
                cx.emit(EmulatorEvent::TitleChanged);
            }
            AlacEvent::Bell => cx.emit(EmulatorEvent::Bell),
            AlacEvent::Exit | AlacEvent::ChildExit(_) => self.mark_exited(cx),
            // 终端里的程序请求写回 stdin（比如 `\x1b[6n` 问光标位置），
            // 解析器已经把要回的内容算好了，照原样送回去。
            AlacEvent::PtyWrite(text) => self.send_bytes(text.into_bytes()),
            AlacEvent::TextAreaSizeRequest(format) => {
                self.send_bytes(format(self.bounds.window_size()).into_bytes())
            }
            // 剪贴板与颜色查询这两类请求还没有接。剩下的（光标闪烁开关）
            // 归渲染层管，这里没有它的状态。
            AlacEvent::ClipboardStore(..)
            | AlacEvent::ClipboardLoad(..)
            | AlacEvent::ColorRequest(..)
            | AlacEvent::CursorBlinkingChange => {}
        }
    }
}

impl Drop for Emulator {
    fn drop(&mut self) {
        // 让事件循环收摊：它会关掉 PTY，子进程随之收到 SIGHUP。
        // 送不出去说明它已经自己退了。SSH 通道则由 SshBridge 的 Drop abort 掉 I/O 任务。
        if let Transport::Pty(pty) = &self.transport {
            let _ = pty.0.send(Msg::Shutdown);
        }
    }
}

impl EventEmitter<EmulatorEvent> for Emulator {}

/// 缓冲最底下那 `lines` 行的文本，末尾的空行不算。
///
/// 光标常常停在屏幕中间（刚清过屏、输出不满一屏），它下面那半屏是空的 ——
/// 照着缓冲底边硬切 `lines` 行，用户想让人看的那几行反倒被空行挤出去。所以
/// 多取一屏，转成文本之后再从尾巴上剪掉空行（[`last_lines`]）。
///
/// 只取这一段而不是整个缓冲：回卷区能有上万行，"看看最后一百行"不该先拼出
/// 几 MB 的字符串再扔掉。
fn tail_text(term: &Term<EventProxy>, lines: usize) -> String {
    let span = lines.saturating_add(term.screen_lines());
    let bottom = term.bottommost_line();
    let top = std::cmp::max(term.topmost_line(), bottom - span.saturating_sub(1));
    let text = term.bounds_to_string(
        AlacPoint::new(top, Column(0)),
        AlacPoint::new(bottom, term.last_column()),
    );
    last_lines(&text, lines)
}

/// 一段文本的最后 `count` 行：先剪掉末尾的空行，每行行尾的空白也去掉。
fn last_lines(text: &str, count: usize) -> String {
    let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
    let end = lines
        .iter()
        .rposition(|line| !line.is_empty())
        .map_or(0, |last| last + 1);
    lines[end.saturating_sub(count)..end].join("\n")
}

/// 屏幕和旁路扫描器共用原始字节。折叠、纯本地命令历史与命令时间读取解析完成的主屏网格。
#[allow(clippy::too_many_arguments)]
fn feed(
    bytes: &[u8],
    term: &FairMutex<Term<EventProxy>>,
    parser: &mut Processor,
    marks: &mut MarkScanner,
    state: &mut CommandState,
    history_tracker: &mut CommandHistoryTracker,
    tracker: &mut BlockTracker,
    timestamps: &mut TimestampTracker,
    recorded: &mut Vec<CommandRun>,
) -> bool {
    let mut term = term.lock();
    let before = recorded.len();
    let mut rest = bytes;
    // Alacritty 没有累计滚出行数。给主屏留一小段计数余量，读完立刻截回原上限。
    // 若单批输出连余量都打满，就按实际留存的网格重建，避免旧锚点隐藏无关内容。
    const RESERVE: usize = 512;
    while !rest.is_empty() {
        let on_main = !term.mode().contains(TermMode::ALT_SCREEN);
        let tracking =
            on_main && (tracker.enabled || timestamps.has_records() || history_tracker.has_pending());
        let limit = if tracking {
            // 普通 LF 最多每字节滚动一行，分段避免高速输出反复触发全量重建。
            term.grid_mut()
                .update_history(SCROLL_HISTORY_LINES + RESERVE);
            (SCROLL_HISTORY_LINES + RESERVE - 1)
                .saturating_sub(term.history_size())
                .max(1)
        } else {
            rest.len()
        };
        let (consumed, mark) = marks.advance(&rest[..rest.len().min(limit)]);
        debug_assert!(consumed > 0, "OSC 扫描器没有前进");
        let (head, tail) = rest.split_at(if consumed == 0 { rest.len() } else { consumed });
        parser.advance(&mut *term, head);
        let screen_cleared = marks.screen_cleared();
        if !term.mode().contains(TermMode::ALT_SCREEN) {
            let evicted = term.history_size().saturating_sub(SCROLL_HISTORY_LINES);
            if tracking {
                term.grid_mut().update_history(SCROLL_HISTORY_LINES);
            }
            if tracker.enabled {
                if marks.reset() || evicted >= RESERVE {
                    tracker.clear();
                } else {
                    tracker.evict(evicted as i32);
                }
            }
            if timestamps.has_records() {
                if marks.reset() || evicted >= RESERVE {
                    timestamps.clear();
                } else {
                    timestamps.evict(evicted as i32);
                }
            }
            if history_tracker.has_pending() {
                if marks.reset() || evicted >= RESERVE {
                    history_tracker.on_reset(recorded);
                } else {
                    history_tracker.on_evict(evicted as i32, recorded);
                }
            }
        }
        history_tracker.sync(&term, screen_cleared, recorded);
        if !term.mode().contains(TermMode::ALT_SCREEN)
            && let Some(mark) = mark
        {
            match state.apply(mark, &term) {
                MarkOutcome::Started { command, start_row } => {
                    timestamps.on_osc133_start(&term, start_row, &command);
                }
                MarkOutcome::Ended(code) => {
                    timestamps.on_osc133_end(code);
                }
                MarkOutcome::None => {}
            }
        }
        rest = tail;
    }
    tracker.sync(&term);
    timestamps.sync(&term);
    recorded.len() != before
}

enum MarkOutcome {
    None,
    Started { command: String, start_row: i32 },
    Ended(Option<i32>),
}

/// 原生 OSC 133 状态机：仅供终端左侧执行时间槽在收到对端原生标记时升级精确退出码与耗时。
enum CommandState {
    Idle,
    Prompt { column: usize },
    Running,
}

impl CommandState {
    fn apply(&mut self, mark: Mark, term: &Term<EventProxy>) -> MarkOutcome {
        match mark {
            Mark::PromptStart => {
                *self = Self::Idle;
                MarkOutcome::Ended(None)
            }
            Mark::CommandEnd(code) => {
                *self = Self::Idle;
                MarkOutcome::Ended(code)
            }
            Mark::PromptEnd => {
                *self = Self::Prompt {
                    column: term.grid().cursor.point.column.0,
                };
                MarkOutcome::None
            }
            Mark::CommandStart => {
                if let Self::Prompt { column } = *self {
                    match read_command(term, column) {
                        Some((command, start_row)) => {
                            *self = Self::Running;
                            return MarkOutcome::Started { command, start_row };
                        }
                        None => *self = Self::Idle,
                    }
                }
                MarkOutcome::None
            }
        }
    }
}

/// 包装 alacritty 的 `Pty`，把本机 PTY 读出的字节旁路送进 `output_tx`（由前台
/// `pty_pump` 统一喂进 [`Emulator::write_output`]），使本机 Shell / WSL 与 SSH
/// 走同一条命令历史 / OSC 7 目录 / ZMODEM 管线，同时继续由 `EventLoop`
/// 负责跨平台轮询、写入、resize 与子进程退出监听。
struct TapPty<T> {
    inner: T,
    tx: tokio::sync::mpsc::Sender<Vec<u8>>,
    draining: bool,
    #[cfg(windows)]
    poll: Option<Arc<Poller>>,
}

impl<T> TapPty<T> {
    fn new(inner: T, tx: tokio::sync::mpsc::Sender<Vec<u8>>) -> Self {
        Self {
            inner,
            tx,
            draining: false,
            #[cfg(windows)]
            poll: None,
        }
    }
}

impl<T: tty::EventedPty> io::Read for TapPty<T> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // 只在 EventLoop 的后台线程里调用。单次最多读取 64 KiB，然后让出一轮
        // 处理输入、窗口变化和 Shutdown。子进程已退出时则排空最后一批数据。
        const MAX_BATCH: usize = 64 * 1024;
        let limit = buf.len().min(MAX_BATCH);
        let mut used = 0;
        let result = loop {
            match self.inner.reader().read(&mut buf[used..limit]) {
                Ok(0) => break Ok(0),
                Ok(n) => used += n,
                Err(err) => break Err(err),
            }
            if used == limit {
                self.tx
                    .blocking_send(buf[..used].to_vec())
                    .map_err(|_| io::ErrorKind::BrokenPipe)?;
                used = 0;
                if self.draining {
                    continue;
                }
                #[cfg(windows)]
                if let Some(poll) = &self.poll {
                    // UnblockedReader 只有返回 Ok(0) 后才重挂唤醒器。提前让出时
                    // 主动补一条可读事件，避免剩余字节一直卡到下一次输入。
                    use polling::os::iocp::{CompletionPacket, PollerIocpExt};
                    poll.post(CompletionPacket::new(PollEvent::readable(
                        tty::PTY_READ_WRITE_TOKEN,
                    )))?;
                }
                break Err(io::ErrorKind::WouldBlock.into());
            }
        };
        if used > 0 {
            self.tx
                .blocking_send(buf[..used].to_vec())
                .map_err(|_| io::ErrorKind::BrokenPipe)?;
        }
        result
    }
}

impl<T: tty::EventedPty> io::Write for TapPty<T> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.writer().write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.writer().flush()
    }
}

impl<T: OnResize> OnResize for TapPty<T> {
    fn on_resize(&mut self, window_size: WindowSize) {
        self.inner.on_resize(window_size);
    }
}

impl<T: tty::EventedPty> tty::EventedReadWrite for TapPty<T> {
    type Reader = Self;
    type Writer = Self;

    unsafe fn register(
        &mut self,
        poll: &Arc<Poller>,
        event: PollEvent,
        poll_opts: PollMode,
    ) -> io::Result<()> {
        #[cfg(windows)]
        {
            self.poll = Some(poll.clone());
        }
        // SAFETY: 底层 PTY 与包装器同寿命，由同一个 EventLoop 配对注册和注销。
        unsafe { self.inner.register(poll, event, poll_opts) }
    }

    fn reregister(
        &mut self,
        poll: &Arc<Poller>,
        event: PollEvent,
        poll_opts: PollMode,
    ) -> io::Result<()> {
        self.inner.reregister(poll, event, poll_opts)
    }

    fn deregister(&mut self, poll: &Arc<Poller>) -> io::Result<()> {
        self.inner.deregister(poll)
    }

    fn reader(&mut self) -> &mut Self::Reader {
        self
    }

    fn writer(&mut self) -> &mut Self::Writer {
        self
    }
}

impl<T: tty::EventedPty> tty::EventedPty for TapPty<T> {
    fn next_child_event(&mut self) -> Option<tty::ChildEvent> {
        let event = self.inner.next_child_event();
        self.draining = matches!(event, Some(tty::ChildEvent::Exited(_)));
        event
    }
}

/// 从屏幕上把命令文本连同逻辑起始行一起刮下来。范围怎么圈的见 [`command_bounds`]。
fn read_command(term: &Term<EventProxy>, prompt_column: usize) -> Option<(String, i32)> {
    let last_column = term.last_column().0;
    let topmost_line = term.topmost_line().0;
    let cursor = term.grid().cursor.point;

    let bounds = command_bounds(
        (cursor.line.0, cursor.column.0),
        prompt_column,
        topmost_line,
        last_column,
        // 末格带着 `WRAPLINE` 就是这一行软换行接到了下一行。
        |line| {
            term.grid()[Line(line)][Column(last_column)]
                .flags
                .contains(Flags::WRAPLINE)
        },
    )?;

    // `bounds_to_string` 是选区复制用的那一套：软换行会被接成一行，行尾空白
    // 自己会截掉，宽字符与制表符也都算对了。
    let text = term.bounds_to_string(
        AlacPoint::new(Line(bounds.start_line), Column(bounds.start_column)),
        AlacPoint::new(Line(bounds.end_line), Column(bounds.end_column)),
    );
    let text = text.trim();
    let start_row = term.history_size() as i32 + bounds.start_line;
    should_record(text).then(|| (text.to_owned(), start_row))
}

/// 只带 Shift 的修饰键组合。别的组合（Ctrl、Alt、Command）要么已经被
/// [`to_esc_str`] 翻译掉了，要么是窗口的快捷键，不能当普通字符送进终端。
const SHIFT_ONLY: gpui_kit::Modifiers = gpui_kit::Modifiers {
    control: false,
    alt: false,
    shift: true,
    platform: false,
    function: false,
};

/// 事件泵：把 PTY 线程送来的事件搬到前台，一批一批地处理。
///
/// 每一轮先 `await` 到第一条事件（channel 空的时候这里让出执行权，不占 CPU），
/// 再把已经排在后面的一次性取干净，最后统一重取快照。批处理是必须的：
/// alacritty 每解析出一块输出就送一条 `Wakeup`，逐条重画的话刷屏的命令
/// 会让渲染跟不上。
async fn pump(
    this: gpui_kit::WeakEntity<Emulator>,
    mut events: mpsc::UnboundedReceiver<AlacEvent>,
    cx: &mut gpui_kit::AsyncApp,
) {
    /// 一批最多处理多少条。上限是为了别让一条无限刷屏的命令把这一轮拖到没有尽头。
    const BATCH_LIMIT: usize = 512;

    while let Some(first) = events.next().await {
        let mut batch = Vec::with_capacity(BATCH_LIMIT);
        batch.push(first);
        while batch.len() < BATCH_LIMIT {
            // 排空已经到了的，不再 await 一轮。取不到的两种情况（暂时没有、
            // 对端关了）都该收手，先把手上这批处理掉。
            match events.try_recv() {
                Ok(event) => batch.push(event),
                Err(_) => break,
            }
        }

        let updated = this.update(cx, |this, cx| {
            for event in batch {
                this.handle(event, cx);
            }
            // 开着搜索栏的话，这一批输出可能把命中挪了位置、也可能改写了它们
            // 指的那段文字。两件事怎么处理见 `super::search`。
            this.note_output_under_search(cx);
            this.refresh(cx);
        });
        if updated.is_err() {
            return;
        }

        // 让出一次执行权。少了这一步，一条持续刷屏的命令会让上面的 `await`
        // 永远立刻就绪，这个循环就把前台线程整个占住，一帧也画不出来。
        yield_now().await;
    }
}

/// 本地 PTY。后台线程收尾时关闭发送端，排空剩余数据之后才报告退出。
async fn pty_pump(
    this: gpui_kit::WeakEntity<Emulator>,
    mut rx: tokio::sync::mpsc::Receiver<Vec<u8>>,
    cx: &mut gpui_kit::AsyncApp,
) {
    while let Some(data) = rx.recv().await {
        if this
            .update(cx, |this, cx| this.write_output(&data, cx))
            .is_err()
        {
            return;
        }
        yield_now().await;
    }
    let _ = this.update(cx, |this, cx| this.mark_exited(cx));
}

/// SSH 输出泵：把远端字节喂回 `Emulator::write_output`。
async fn ssh_pump(
    this: gpui_kit::WeakEntity<Emulator>,
    mut rx: winssh_ssh::SshOutputReceiver,
    cx: &mut gpui_kit::AsyncApp,
) {
    while let Some(data) = rx.recv().await {
        let outcome = this.update(cx, |this, cx| {
            this.write_output(&data, cx);
        });
        if outcome.is_err() {
            return;
        }
        yield_now().await;
    }
    // 流走到头了：对端关了这条通道，或者整条连接没了。SSH 没有 PTY 事件循环，
    // 这一声只能由泵来补 —— 少了它，`exited` 永远不翻，标签页上那颗点就一直是红的。
    let _ = this.update(cx, |this, cx| this.mark_exited(cx));
}

/// 远端输出泵：把 Telnet / 串口两种桥送来的字节喂回
/// [`Emulator::write_output`]。形状与 [`ssh_pump`] 完全一致，只是接收端类型
/// 不同。
///
/// 之所以复制一份而不是抽个泛型出来：两边的 `UnboundedReceiver<Vec<u8>>`
/// 其实是**同一个具体类型**（都是 `tokio::sync::mpsc::UnboundedReceiver`），
/// 泛型参数会写成 `R: DerefMut<Target=...>` 之类的噪音；直接抄 12 行更好读。
/// Telnet 与串口共用这一份。
///
/// `rx` 用 `&mut` 传进来，是因为 `Emulator::from_telnet` / `from_serial`
/// 里已经把接收端放在了 `conn` 的解构里，`cx.spawn(async move { ... })` 会
/// 把它 move 进闭包，再 borrow 给这个函数用 —— 这样也能省一层 `Box::pin`。
async fn remote_pump(
    this: gpui_kit::WeakEntity<Emulator>,
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>,
    cx: &mut gpui_kit::AsyncApp,
) {
    while let Some(data) = rx.recv().await {
        let outcome = this.update(cx, |this, cx| {
            this.write_output(&data, cx);
        });
        if outcome.is_err() {
            return;
        }
        yield_now().await;
    }
    // 同 `ssh_pump`：Telnet / 串口也没有事件循环，流断了要在这里把终端记成到头。
    let _ = this.update(cx, |this, cx| this.mark_exited(cx));
}

/// 只在下一次轮询时就绪的 future。
async fn yield_now() {
    let mut pending = true;
    std::future::poll_fn(move |cx| {
        if !pending {
            return std::task::Poll::Ready(());
        }
        pending = false;
        cx.waker().wake_by_ref();
        std::task::Poll::Pending
    })
    .await
}

/// 覆盖给子进程的环境变量。其余的从本进程继承。
///
/// 这几个必须显式给，不能指望继承：
///
/// - **`TERM`** 决定对端按什么能力集输出。继承来的值是启动 WinSSH Pro 的那个
///   终端的（从 Finder 启动时干脆没有），跟这里画得出什么毫无关系。
///   `xterm-256color` 是各家 terminfo 库都有的那一条，也是 zed 的选择。
/// - **`COLORTERM`** 告诉对端可以用真彩色。[`crate::ui::theme::ansi`] 确实
///   照 24 位色画。
/// - **`SHLVL`** 抹掉，子 shell 就会把它初始化成 1。不抹的话在 WinSSH Pro
///   里开的每条会话都以为自己是嵌套 shell，提示符上会多一层计数。
fn child_env() -> HashMap<String, String> {
    let mut env: HashMap<String, String> = std::env::vars().collect();
    env.remove("SHLVL");
    env.insert("TERM".into(), "xterm-256color".into());
    env.insert("COLORTERM".into(), "truecolor".into());
    env.insert("TERM_PROGRAM".into(), "WinSSH Pro".into());
    // 从 .app 里启动时父进程没有 locale，对端就会按 ASCII 输出，
    // 中文和框线字符全成问号。
    env.entry("LANG".into())
        .or_insert_with(|| "en_US.UTF-8".into());
    env
}

/// 光标：终端把它藏起来（`DECTCEM`）或者形状本身是"不画"的时候，就没有光标。
fn cursor(cursor: RenderableCursor, mode: TermMode) -> Option<Cursor> {
    if !mode.contains(TermMode::SHOW_CURSOR) || cursor.shape == CursorShape::Hidden {
        return None;
    }

    Some(Cursor {
        point: GridPoint::from_alacritty(cursor.point),
        shape: cursor.shape,
    })
}

/// 一次粘贴编成的字节。
///
/// 开了 bracketed paste 的程序（bash、zsh、vim）靠 `\x1b[200~` / `\x1b[201~`
/// 那对包裹序列分清"粘进来的"和"敲进来的"，不然多行文本会被逐行当命令执行。
///
/// 两件事必须在这里做掉：
///
/// - **CRLF 折成 LF**。Windows 剪贴板里的换行是 `\r\n`，而 readline 在
///   bracketed paste 里把读到的 `\r` 也当成一个换行（`_rl_bracketed_text`
///   里 `c == '\r'` 就换成 `'\n'`），一对 CRLF 于是变成两个换行 —— 粘进来的
///   多行命令行行之间凭空多一个空行，行尾续行的 `\` 也就接不上了。折成 LF
///   之后，从浏览器/编辑器拷来的命令和在 Unix 终端里粘的完全一样。
/// - **抹掉 ESC**。文本里自带一个 `\x1b[201~` 就能提前关掉包裹，让后面的内容
///   变成"敲进来的"直接执行；连 ESC 一起滤掉，那串就只剩无害的 `[201~`。
///   非 bracketed 的那条路上没有包裹可关，原样送出去。
///
/// 对端没开 bracketed paste 时只能退回逐行送：换行统一成 `\r`，因为终端上
/// 的回车键送的是 CR，`\n` 在这条路上不是"执行"而是换行。
fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    if bracketed {
        let text = text.replace("\r\n", "\n");
        let mut bytes = b"\x1b[200~".to_vec();
        bytes.extend(text.bytes().filter(|&b| b != 0x1b));
        bytes.extend_from_slice(b"\x1b[201~");
        bytes
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}

/// 三个键在 xterm 编码里的基数。侧键（前进/后退）没有编码，不报。
fn button_base(button: gpui_kit::MouseButton) -> Option<u8> {
    Some(match button {
        gpui_kit::MouseButton::Left => 0,
        gpui_kit::MouseButton::Middle => 1,
        gpui_kit::MouseButton::Right => 2,
        _ => return None,
    })
}

/// 一次鼠标事件编成的字节。
///
/// 两套编码，对端选哪套由它自己开的模式决定：
///
/// - **SGR（`\x1b[?1006h`）**：`\x1b[<b;col;lineM`，松开是小写 `m`。十进制，
///   坐标没有上限，现在的程序基本都用这套。
/// - **传统（X10/normal）**：`\x1b[M` 后跟三个字节，每个都是 `32 + 值`。
///   一个字节装不下 223 以上的坐标，超了就只能不报 —— 报一个错的位置比不报更坏。
///
/// 两套都是 1 起的坐标，所以这里统一 `+1`；松开在传统编码里不区分是哪个键
/// （固定 3），SGR 才分得出来。
fn encode_mouse(
    sgr: bool,
    base: u8,
    mods: &Modifiers,
    column: usize,
    line: usize,
    down: bool,
) -> Option<Vec<u8>> {
    // xterm 的修饰键位：Shift = 4、Alt = 8、Ctrl = 16。
    let mut bits = 0u8;
    if mods.shift {
        bits += 4;
    }
    if mods.alt {
        bits += 8;
    }
    if mods.control {
        bits += 16;
    }

    if sgr {
        let tail = if down { 'M' } else { 'm' };
        return Some(
            format!("\x1b[<{};{};{}{}", base + bits, column + 1, line + 1, tail).into_bytes(),
        );
    }

    if column >= 223 || line >= 223 {
        return None;
    }
    let code = if down { base + bits } else { 3 + bits };
    Some(vec![
        0x1b,
        b'[',
        b'M',
        32 + code,
        (32 + 1 + column) as u8,
        (32 + 1 + line) as u8,
    ])
}

/// 一次滚轮该去哪儿。
#[derive(Debug, PartialEq)]
enum WheelRoute {
    /// 报给对端（它开了鼠标模式）。64 是上滚、65 是下滚。
    Report { base: u8 },
    /// 翻译成方向键。备用屏里开了 `ALTERNATE_SCROLL`（默认就是开的）的程序
    /// 靠这个滚 —— `less`、`man`、`git log` 都是。
    Arrows { seq: &'static [u8] },
    /// 本地回卷。
    Scrollback,
}

fn wheel_route(mode: TermMode, shift: bool, up: bool) -> WheelRoute {
    // Shift 是逃生门：任何时候都能绕过对端，滚自己的回卷区。
    if !shift && mode.intersects(TermMode::MOUSE_MODE) {
        return WheelRoute::Report {
            base: if up { 64 } else { 65 },
        };
    }
    if !shift && mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) {
        // 开了 `DECCKM` 的程序要 `\x1bO?` 那套，不是 `\x1b[?`。
        let seq: &'static [u8] = match (up, mode.contains(TermMode::APP_CURSOR)) {
            (true, true) => b"\x1bOA",
            (true, false) => b"\x1b[A",
            (false, true) => b"\x1bOB",
            (false, false) => b"\x1b[B",
        };
        return WheelRoute::Arrows { seq };
    }
    WheelRoute::Scrollback
}

/// alacritty 那一头的事件出口。它在 PTY 线程上被调用，所以只做一件事：
/// 把事件塞进 channel。
#[derive(Clone)]
pub(super) struct EventProxy(pub(super) mpsc::UnboundedSender<AlacEvent>);

impl EventListener for EventProxy {
    fn send_event(&self, event: AlacEvent) {
        // 送不出去只可能是 `Emulator` 已经没了，这条事件也就没有意义。
        let _ = self.0.unbounded_send(event);
    }
}

#[cfg(test)]
#[path = "tests/terminal/emulator.rs"]
mod tests;
