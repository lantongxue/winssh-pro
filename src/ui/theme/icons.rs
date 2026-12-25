//! 本仓库自带的图标，补齐组件库默认图标集（`gpui_kit::assets`）里没有的那几个。
//!
//! 实现 [`IconNamed`] 之后，`AppIcon` 与 `IconName` 用法完全一致：
//! `Icon::new(AppIcon::Server)`、`Button::icon(AppIcon::Zap)` 都能直接写。
//! SVG 文件由 [`crate::assets::Assets`] 内嵌，路径必须与那里登记的一致。

use gpui_kit::SharedString;
use gpui_kit::component::IconNamed;

use crate::service::ui_logo::LogoStyle;

/// 设计稿用到、组件库没有提供的图标。全部取自 Lucide，与组件库同一套线条风格。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum AppIcon {
    /// 折线脉冲：资源监控。
    Activity,
    /// 三角感叹号：高危广播命令提示。
    AlertTriangle,
    /// 打包箱：`.tar.gz`、`.zip` 这类归档。
    Archive,
    /// 缎带书签：收藏夹的入口（SFTP 远端目录收藏那一颗）。组件库默认图标集
    /// 没带这一枚（`Bookmark` 只在全量目录里，默认不内嵌，取不到字节），
    /// 所以自带一份 —— 收藏**列表**用的是它，收藏**状态**用的是
    /// `IconName::Star` / `StarFill`，两枚形状不同才分得开。
    Bookmark,
    /// 大脑：智能助手输入行上的思考强度。组件库默认图标集没带这一枚。
    Brain,
    /// 一头插头、一头裸线的线缆：串口协议的专属配置页，也是串口这一类。
    /// 组件库默认图标集没带这一枚（`Cable` 只在全量目录里，默认不内嵌，
    /// 取不到字节），所以自带一份。
    Cable,
    /// 两份叠着的方框加一个加号：复制会话 —— 照同一台主机再开一份。
    /// 和组件库默认集里的 `Copy` 分开：那一枚说的是复制文本，信息栏右端
    /// 的"复制全部输出"已经在用；这一枚说的是再开一条同样的会话。
    /// 默认图标集没带 `CopyPlus`（只在全量目录里），所以自带一份。
    CopyPlus,
    /// 三层圆柱：S3 对象存储协议图标。默认图标集没带 `Database`，自带一份。
    Database,
    /// Docker 鲸鱼标：Docker 容器管理（右活动栏那一枚、详情标签页）。
    /// 用仓库自带的 `assets/icons/docker.svg`（填充式商标），不用组件库的集装箱。
    Docker,
    /// 双竖条：暂停（Swarm 节点 pause）。默认图标集没带，自带一份。
    Pause,
    /// 向下箭头：drain（Swarm 节点迁走任务）。默认图标集没带，自带一份。
    ArrowDown,
    /// 左右双向箭头：对调左右对比文件。默认图标集没带，自带一份。
    ArrowLeftRight,
    /// 竖着一分为二的方框：左右分屏。
    Columns2,
    /// 横着一分为二的方框：上下分屏。
    Rows2,
    /// 横竖各切一刀的方框：四宫格分屏。
    Grid2x2,
    /// 完整的方框：不分屏，一个终端占满。
    Square,
    /// `</>`：命令片段，也是源码文件的类型图标。
    CodeXml,
    /// 向下箭头入盘：下载到本地。
    Download,
    /// 带 `<>` 的文件：一份 SSH 私钥。和 [`Self::CodeXml`] 分开 ——
    /// 那个裸尖括号说的是"一段命令"，这个带着文件外框，说的是"一份文本文件"。
    FileCode,
    /// 带加号的文件：新建远端文件。
    FilePlus,
    /// 带加减号的文件：远程文件差异对比。
    FileDiff,
    /// 带加号的文件夹：新建目录。
    FolderPlus,
    /// 带同步箭头的文件夹：SFTP 传输。
    FolderSync,
    /// 指针仪表盘：监控面板 RTT 往返时延卡片。组件库默认图标集没带这一枚
    /// （`Gauge` 只在全量目录里，默认不内嵌，取不到字节），所以自带一份。
    Gauge,
    /// 时钟：终端命令执行时间开关与命令块表头时间标签。组件库默认图标集没带这一枚。
    Clock,
    /// 逆时针箭头绕着一只钟：命令历史。组件库那一套里没有钟。
    History,
    /// 屋顶加门：远端家目录。组件库没有 home 那个图标。
    Home,
    /// 一把带齿的钥匙：API 令牌那一档凭据。
    Key,
    /// 圆头钥匙：账号密码那一档凭据。
    KeyRound,
    /// 键盘：RDP 面板"发一次 Ctrl+Alt+Del"那颗按钮。组件库默认图标集没带这一枚
    /// （`Keyboard` 只在全量目录里，默认不内嵌，取不到字节），所以自带一份。
    Keyboard,
    /// 开盖的笔记本：本地那一栏。
    Laptop,
    /// 一台显示器：VNC / RDP 这类远程桌面协议的专属配置页。组件库默认图标集
    /// 没带这一枚（`Monitor` 只在全量目录里，默认不内嵌，取不到字节），所以自带一份。
    Monitor,
    /// 铅笔：编辑已有的东西。
    Pencil,
    /// 插头：Telnet 协议图标。默认图标集没带 `Plug`，自带一份。
    Plug,
    /// 首尾相接的两个箭头：重新列一次。组件库的 `Reload` 不存在，`LoaderCircle` 是转圈。
    RefreshCw,
    /// 一条穿过两个端点的路径：Clash 订阅这一档 —— 流量从哪儿进、按什么规矩
    /// 分流、从哪儿出去，画的就是这条路。组件库默认图标集没带这一枚。
    Route,
    /// 双层机架：主机与会话。
    Server,
    /// 带感叹号的盾牌：主机密钥变更警告。和 [`Self::ShieldCheck`] 分开 ——
    /// 那个是"确认身份"，这个是"身份对不上了"。
    ShieldAlert,
    /// 打勾的盾牌：凭据保险箱。
    ShieldCheck,
    /// 星芒：AI 助手，以及"生成一份新的"这类动作。
    Sparkles,
    /// 圆角到近乎圆的方块：停下正在跑的那一条。和 [`Self::Square`] 分开 ——
    /// 那个是分屏布局里的"一整格"，这个是播放器上的停止键。
    Squircle,
    /// `>_`：终端。组件库只有加了外框的 `SquareTerminal`，设计稿用的是裸提示符。
    Terminal,
    /// 垃圾桶：删除。组件库的 `Delete` 是退格键那个图标，不是桶。
    Trash,
    /// 极简屏幕：VNC 远程桌面图标（与 RDP 的 `Monitor` 区分）。默认图标集没带，自带一份。
    TvMinimal,
    /// 向上箭头出盘：上传到远端。
    Upload,
    /// 拆出窗口：将会话组里的某个窗格拆回独立标签页。
    ExternalLink,
    /// 三层叠片：SSH 会话组。
    Layers,
    /// 对角外扩：临时最大化单个窗格。
    Maximize2,
    /// 对角内收：从单窗格最大化还原分屏网格。
    Minimize2,
    /// 广播电波：命令广播开启。
    Radio,
    /// 带斜杠的广播电波：单窗格静音（不接收命令广播）。
    RadioOff,
    /// 拆分方块：解散会话组（全部还原为独立标签）。
    Ungroup,
    /// 闪电：快速连接这类即时动作。
    Zap,
    /// 雷达扫描：全球监测（探针）导航与大盘。
    Radar,
    /// 铃铛：告警规则与告警事件页签。
    Bell,
    /// 紧凑列表：卡片墙与紧凑表格视图切换。
    List,
    /// 品牌主徽标（带深色圆角底座与发光效果）。
    Logo,
    /// 标题栏跟随应用图标样式的单色透明标。
    LogoSlim(LogoStyle),
}

impl IconNamed for AppIcon {
    fn path(self) -> SharedString {
        match self {
            Self::Activity => "icons/activity.svg",
            Self::AlertTriangle => "icons/alert-triangle.svg",
            Self::Archive => "icons/archive.svg",
            Self::Bookmark => "icons/bookmark.svg",
            Self::Brain => "icons/brain.svg",
            Self::Cable => "icons/cable.svg",
            Self::CopyPlus => "icons/copy-plus.svg",
            Self::Database => "icons/database.svg",
            Self::Docker => "icons/docker.svg",
            Self::Pause => "icons/pause.svg",
            Self::ArrowDown => "icons/arrow-down.svg",
            Self::ArrowLeftRight => "icons/arrow-left-right.svg",
            Self::Columns2 => "icons/columns-2.svg",
            Self::Rows2 => "icons/rows-2.svg",
            Self::Grid2x2 => "icons/grid-2x2.svg",
            Self::Square => "icons/square.svg",
            Self::CodeXml => "icons/code-xml.svg",
            Self::Download => "icons/download.svg",
            Self::FileCode => "icons/file-code.svg",
            Self::FilePlus => "icons/file-plus.svg",
            Self::FileDiff => "icons/file-diff.svg",
            Self::FolderPlus => "icons/folder-plus.svg",
            Self::FolderSync => "icons/folder-sync.svg",
            Self::Gauge => "icons/gauge.svg",
            Self::Clock => "icons/clock.svg",
            Self::History => "icons/history.svg",
            Self::Home => "icons/home.svg",
            Self::Key => "icons/key.svg",
            Self::KeyRound => "icons/key-round.svg",
            Self::Keyboard => "icons/keyboard.svg",
            Self::Laptop => "icons/laptop.svg",
            Self::Monitor => "icons/monitor.svg",
            Self::Pencil => "icons/pencil.svg",
            Self::Plug => "icons/plug.svg",
            Self::RefreshCw => "icons/refresh-cw.svg",
            Self::Route => "icons/route.svg",
            Self::Server => "icons/server.svg",
            Self::ShieldAlert => "icons/shield-alert.svg",
            Self::ShieldCheck => "icons/shield-check.svg",
            Self::Sparkles => "icons/sparkles.svg",
            Self::Squircle => "icons/squircle.svg",
            Self::Terminal => "icons/terminal.svg",
            Self::Trash => "icons/trash-2.svg",
            Self::TvMinimal => "icons/tv-minimal.svg",
            Self::Upload => "icons/upload.svg",
            Self::ExternalLink => "icons/external-link.svg",
            Self::Layers => "icons/layers.svg",
            Self::Maximize2 => "icons/maximize-2.svg",
            Self::Minimize2 => "icons/minimize-2.svg",
            Self::Radio => "icons/radio.svg",
            Self::RadioOff => "icons/radio-off.svg",
            Self::Ungroup => "icons/ungroup.svg",
            Self::Zap => "icons/zap.svg",
            Self::Radar => "icons/radar.svg",
            Self::Bell => "icons/bell.svg",
            Self::List => "icons/list.svg",
            Self::Logo => "icons/logo.svg",
            Self::LogoSlim(LogoStyle::Classic) => "icons/logo-slim.svg",
            Self::LogoSlim(LogoStyle::Porcelain) => "icons/logo-slim-porcelain.svg",
            Self::LogoSlim(LogoStyle::Prompt) => "icons/logo-slim-prompt.svg",
            Self::LogoSlim(LogoStyle::Echo) => "icons/logo-slim-echo.svg",
        }
        .into()
    }
}

/// 操作系统的标识，画在主机卡片的平台标签里。
///
/// 这一组**不是** Lucide：Lucide 不做商标，各发行版的标志只有各家自己有。
/// 用的是 Simple Icons 那一份（CC0），实心单色、同一个 24 见方的画布，
/// 缩到 12px 还认得出来 —— 这正是它要干的事：一眼看出这台是什么系统。
/// 上面那套线条图标是界面动作的符号，两者本来就是两类东西，所以分开放
/// （`assets/icons/os/`），也不要拿这两套的画法互相要求。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum OsIcon {
    AlmaLinux,
    Alpine,
    Arch,
    CentOs,
    Debian,
    Deepin,
    Fedora,
    Gentoo,
    Kali,
    MacOs,
    Manjaro,
    Mint,
    NixOs,
    OpenSuse,
    RedHat,
    Rocky,
    Ubuntu,
    Windows,
    /// 认不出是哪一家时的兜底：Tux。主机的平台是一个自由文本字段，
    /// 库里存着什么都有可能，但至少"是台 Linux"这句话在 SSH 场景里八成不错。
    Linux,
}

#[allow(dead_code)]
impl OsIcon {
    /// 从主机的平台字段认出是哪一家。
    ///
    /// 按**子串**匹配整个字段，不是只看第一个词：这一列是自由文本，历史上
    /// 存过 `Ubuntu / Debian Linux`、`CentOS / RedHat / Rocky` 这种一格里
    /// 写好几家的写法，也存过 `Ubuntu 24.04` 这种带版本号的。顺序即优先级，
    /// 一格里写了好几家就认头一个。
    pub fn from_platform(platform: &str) -> Self {
        const MARKS: [(&str, OsIcon); 22] = [
            ("macos", OsIcon::MacOs),
            ("darwin", OsIcon::MacOs),
            ("windows", OsIcon::Windows),
            ("ubuntu", OsIcon::Ubuntu),
            ("debian", OsIcon::Debian),
            ("centos", OsIcon::CentOs),
            ("redhat", OsIcon::RedHat),
            ("red hat", OsIcon::RedHat),
            ("rhel", OsIcon::RedHat),
            ("rocky", OsIcon::Rocky),
            ("alpine", OsIcon::Alpine),
            ("arch", OsIcon::Arch),
            ("fedora", OsIcon::Fedora),
            ("opensuse", OsIcon::OpenSuse),
            ("suse", OsIcon::OpenSuse),
            ("alma", OsIcon::AlmaLinux),
            ("kali", OsIcon::Kali),
            ("mint", OsIcon::Mint),
            ("manjaro", OsIcon::Manjaro),
            ("gentoo", OsIcon::Gentoo),
            ("nixos", OsIcon::NixOs),
            ("deepin", OsIcon::Deepin),
        ];

        let platform = platform.to_lowercase();
        MARKS
            .iter()
            .find(|(mark, _)| platform.contains(mark))
            .map(|(_, icon)| *icon)
            .unwrap_or(Self::Linux)
    }
}

impl IconNamed for OsIcon {
    fn path(self) -> SharedString {
        match self {
            Self::AlmaLinux => "icons/os/almalinux.svg",
            Self::Alpine => "icons/os/alpine.svg",
            Self::Arch => "icons/os/arch.svg",
            Self::CentOs => "icons/os/centos.svg",
            Self::Debian => "icons/os/debian.svg",
            Self::Deepin => "icons/os/deepin.svg",
            Self::Fedora => "icons/os/fedora.svg",
            Self::Gentoo => "icons/os/gentoo.svg",
            Self::Kali => "icons/os/kali.svg",
            Self::MacOs => "icons/os/macos.svg",
            Self::Manjaro => "icons/os/manjaro.svg",
            Self::Mint => "icons/os/mint.svg",
            Self::NixOs => "icons/os/nixos.svg",
            Self::OpenSuse => "icons/os/opensuse.svg",
            Self::RedHat => "icons/os/redhat.svg",
            Self::Rocky => "icons/os/rocky.svg",
            Self::Ubuntu => "icons/os/ubuntu.svg",
            Self::Windows => "icons/os/windows.svg",
            Self::Linux => "icons/os/linux.svg",
        }
        .into()
    }
}

#[cfg(test)]
#[path = "../../tests/ui/theme/icons.rs"]
mod tests;
