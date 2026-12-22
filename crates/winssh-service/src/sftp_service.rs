//! SFTP 服务：底部文件面板拿数据的唯一入口。
//!
//! 一条会话一个实例，握着 [`crate::ssh::sftp`] 开出来的那条子系统通道
//! （与终端、监控采集共用同一条 SSH 连接）。界面因此不知道 `russh-sftp`、
//! SFTP 包与 `FileAttributes` 的存在，只会要 [`FileEntry`]、丢传输任务。
//!
//! 五条口径值得写下来：
//!
//! - **只报对端说过的话**。列目录缺什么字段（多数服务器不在 `readdir` 里给属主名）
//!   就留 `None`，由领域层显示成 `—` 或数字 uid，不猜。
//! - **传输先落到 `.part` 再改名**。中断、取消、对端报错都不能留下一个看着完整
//!   的半成品文件 —— 那比失败更难发现。
//! - **进度是分块报的**，一次一个事件；界面按事件更新那一行，不需要自己掐时间。
//! - **错误是一句人话，并且带上对端的原话**。`Permission denied` 是 sshd 说的，
//!   比我们能写的任何转述都准。
//! - **跨服务器复制从本机中转**。源与目标各一条 SFTP 通道，A 读、B 写，字节
//!   不落本地盘 —— 两台服务器不需要能互相看见。**同一台服务器换目录不走中转**：
//!   在既有 SSH 连接上另开一条 exec 通道跑 `cp -r -f -p`（[`ServerCopyJob`]），字节
//!   根本不进本进程。

use std::path::{Path, PathBuf};
use std::io::SeekFrom;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context as _, Result, anyhow, bail};
use futures::stream::{self, StreamExt as _, TryStreamExt as _};
use russh::client::Handle;
use russh_sftp::client::SftpSession;
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::protocol::{FileAttributes, FileType, StatusCode};
use tokio::fs::File as TokioFile;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{Notify, mpsc::UnboundedSender};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::{
    sftp::{FileEntry, FileKind, TransferChild, TransferDirection, path},
    ssh::{SftpLaunch, SshHandler, open_sftp_session},
};
use rust_i18n::t;

pub mod distribution;

/// 一次搬运的块大小。SFTP 包上限一般是 32 KiB（`limits@openssh.com` 会自己收小），
/// 比它大的读请求会被对端截短，所以再大也只是白占内存。
///
/// `pub(crate)`：[`super::FtpService`] 的传输循环也用这个块尺寸，避免复制定义。
pub(crate) const CHUNK: usize = 32 * 1024;

/// 一次目录传输内部同时搬运的文件数。一个文件夹在队列里是一行、一个任务，
/// 里头的文件以前是一个搬完再搬下一个；这里让最多这么多文件并行走同一条 SFTP
/// 会话（`russh-sftp` 会在一条通道上多路复用请求），小文件多的目录不再挨个干等。
///
/// `pub(crate)`：FTP 那侧目录传输也用同一档，与 SFTP 体验一致。
pub(crate) const FOLDER_CONCURRENCY: usize = 10;

/// 进度上报的最小间隔。搬运是 32 KiB 一块一块走的，但**没必要每块都惊动主线程** ——
/// 一条进度条一秒刷十几次和刷几千次看着一样，后者只把界面刷到掉帧（并发时更放大十倍）。
/// 所以 `pump` 攒够这个间隔才发一次；块始终在累加，收尾时一定补发一次准确值，进度条
/// 到得了 100%。调小更跟手、更耗 UI；调大更省、看着更"跳"。
///
/// `pub(crate)`：FTP 传输循环也用同一档节奏。
pub(crate) const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(80);

/// 编辑远端文本文件的大小上限。超过就当二进制文件处理（提示先下载到本地打开），
/// 把 200 MB 的日志读进一个输入框是给自己找麻烦。
pub const MAX_TEXT_BYTES: u64 = 2 * 1024 * 1024;

/// 一条会话的 SFTP 入口。廉价克隆（几个 `Arc`），可以直接搬进后台任务。
#[derive(Clone)]
pub struct SftpService {
    session: Arc<SftpSession>,
    /// 开这条 SFTP 通道的那条 SSH 连接。同会话的服务端复制在它上面另开一条
    /// `exec` 通道跑 `cp`，字节不经过本机（见 [`ServerCopyJob`]）。
    handle: Arc<Handle<SshHandler>>,
    /// 远端家目录，第一次要的时候问一次就存下来（`realpath .`）。
    home: Arc<Mutex<Option<String>>>,
    /// 换了谁的身份开的，见 [`Self::identity`]。
    identity: Option<Arc<str>>,
}

/// 面板发起一次传输时要给的东西。
#[derive(Clone, Debug)]
pub struct TransferJob {
    /// 队列里的那一行用它对齐进度事件。
    pub id: u64,
    pub direction: TransferDirection,
    /// 本地路径。上传时它是源（文件或目录），下载时是目标文件本身。
    pub local: PathBuf,
    /// 远端目标：上传时是目标目录（名字取本地的 basename），下载时是那个文件本身。
    pub remote: String,
}

/// 一次跨会话复制：从一条 SFTP 通道上的文件或目录，搬到另一条通道上的目标目录。
///
/// 两条通道都由调用方准备好（源面板开着的那条 A、目标会话的 B）；字节在这台机器
/// 上过一遍，不落本地盘 —— 两台服务器不需要能互相看见。目标目录必须已经存在，
/// 复制出的条目落在它下面，名字取源条目的 basename（同一次上传的口径）。
#[derive(Clone)]
pub struct RemoteCopyJob {
    /// 队列里的那一行用它对齐进度事件。
    pub id: u64,
    /// 源条目在 A 上的绝对路径（文件或目录）。
    pub source: String,
    /// B 上的目标目录。
    pub destination: String,
    pub source_service: SftpService,
    pub target_service: SftpService,
}

/// 一次服务端移动：在同一台服务器上把条目挪进另一个目录，源条目随之消失。
///
/// 标准子系统走对端 `mv -f`（另开一条 exec 通道，字节不过本机）；`sudo` / 自定义
/// 命令开的通道与 Windows 对端退回 SFTP 的 `rename` —— 那一档 `exec` 会以登录
/// 账号的身份跑，权限与提权后的通道对不上，Windows 也没有 `mv`。
#[derive(Clone)]
pub struct ServerMoveJob {
    /// 队列里的那一行用它对齐进度事件。
    pub id: u64,
    /// 源条目的绝对路径（文件或目录）。
    pub source: String,
    /// 目标目录（调用方已确认它存在且是目录）。
    pub destination: String,
    /// 能不能在对端跑 `/bin/sh` + `mv`（标准子系统且不是 Windows）。
    pub shell: bool,
    /// 握着那条 SSH 连接的入口，`mv` 在它的连接上另开一条 exec 通道跑；
    /// 走 SFTP 兜底时用它那条子系统通道。
    pub service: SftpService,
}

/// 一次服务端复制：在同一台服务器上用 `cp -r -f -p` 搬，字节不过本机。
///
/// 只有源与目标是**同一条 SFTP 通道**（同会话换目录）、通道是标准子系统，
/// 且对端不是 Windows 时才走这一档；跨会话、跨服务器以及 `sudo` / 自定义命令
/// 开的通道仍走 [`RemoteCopyJob`] 的本机中转。
#[derive(Clone)]
pub struct ServerCopyJob {
    /// 队列里的那一行用它对齐进度事件。
    pub id: u64,
    /// 源条目的绝对路径（文件或目录）。
    pub source: String,
    /// 目标目录（调用方已确认它存在且是目录）。
    pub destination: String,
    /// 握着那条 SSH 连接的入口，`cp` 在它的连接上另开一条 exec 通道跑。
    pub service: SftpService,
}

/// 传输任务发回界面的事件。
#[derive(Debug)]
pub enum TransferEvent {
    /// 已搬字节数。`total` 以任务实际算出来的为准（目录上传的总数是走出来的）。
    Progress {
        id: u64,
        transferred: u64,
        total: u64,
    },
    /// 目录传输：规划完成，一次报出全部子项，顺序就是之后逐个搬运的顺序。
    /// 界面拿它把展开行里的文件清单铺出来，之后每个文件各有自己的进度。
    Children { id: u64, items: Vec<TransferChild> },
    /// 目录传输：序号 `index` 的子项搬完了一块。
    ChildProgress {
        id: u64,
        index: usize,
        transferred: u64,
    },
    /// 目录传输：序号 `index` 的子项落定（改名成功，真的到了最终名字上）。
    ChildDone { id: u64, index: usize },
    /// 结束了。`error` 为空即成功；取消也是一条 `error`，内容是
    /// [`crate::sftp::CANCELED`] 那个记号（不是给用户看的文案）。
    Done { id: u64, error: Option<String> },
}

/// 一次传输的把手。丢掉它不会打断传输，所以要显式 [`Self::cancel`]；
/// 面板关掉时统一取消，不留"界面没了还在偷偷写盘"的任务。
pub struct TransferHandle {
    cancel: CancellationToken,
    pause: Arc<PauseState>,
    join: JoinHandle<()>,
    /// 这一档传输能不能暂停。服务端 `cp` 是一条远端子进程，本地没法在块之间
    /// 停住，队列上就不画暂停键；上 / 下载与本机中转的复制都能暂停。
    pausable: bool,
}

impl TransferHandle {
    /// 把三个底层零件装成一个把手。`pub(crate)`：[`super::FtpService`] 的
    /// 传输任务也产出同一形状的把手，与 [`super::SftpService`] 共一份实现。
    pub(crate) fn new(
        cancel: CancellationToken,
        pause: Arc<PauseState>,
        join: JoinHandle<()>,
    ) -> Self {
        Self {
            cancel,
            pause,
            join,
            pausable: true,
        }
    }

    /// 让任务在下一块之前停下。半截的 `.part` 留在原地，名字已经说明它是什么。
    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    /// 暂停：块与块之间停住，字节不再流动；句柄还在，恢复接着搬。
    pub fn pause(&self) {
        self.pause.pause();
    }

    /// 恢复一块暂停中的传输。
    pub fn resume(&self) {
        self.pause.resume();
    }

    pub fn is_paused(&self) -> bool {
        self.pause.is_paused()
    }

    /// 这一条能不能暂停。服务端复制不能 —— 队列据此决定画不画暂停键。
    pub fn is_pausable(&self) -> bool {
        self.pausable
    }

    pub fn is_finished(&self) -> bool {
        self.join.is_finished()
    }
}

/// 暂停开关。与 [`CancellationToken`] 同一思想，只是可逆：暂停在块与块之间
/// 生效（一块 32 KiB 是最小的停顿单位），恢复要能把等待中的任务叫醒。
///
/// `pub(crate)`：[`super::FtpService`] 的传输循环也走同一个暂停实现，与
/// [`super::SftpService`] 共用一个语义（暂停粒度、恢复兜底、可见性一致）。
#[derive(Default)]
pub(crate) struct PauseState {
    paused: AtomicBool,
    notify: Notify,
}

impl PauseState {
    fn pause(&self) {
        self.paused.store(true, Ordering::SeqCst);
    }

    fn resume(&self) {
        self.paused.store(false, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    /// 停在块与块之间，直到恢复或取消。
    ///
    /// 除了被 `notify` 叫醒，还挂了一个 200ms 一班的轮询兜底：恢复若发生在
    /// `notified()` 注册之前，通知会丢，靠着这一班最多晚 200ms 起身 ——
    /// 对一次人手点的暂停来说无关痛痒。
    ///
    /// `pub(crate)`：[`super::FtpService`] 的传输循环也在这同一份状态上等暂停。
    pub(crate) async fn wait(&self, cancel: &CancellationToken) {
        while self.is_paused() {
            tokio::select! {
                _ = cancel.cancelled() => return,
                _ = self.notify.notified() => {}
                _ = tokio::time::sleep(Duration::from_millis(200)) => {}
            }
        }
    }
}

impl SftpService {
    /// 在已认证的连接上开一条 SFTP 会话，按 `launch` 定的开法（标准子系统 /
    /// sudo / 自定义命令，见 [`crate::ssh::sftp`]）。
    ///
    /// 这一步是真要等网络的：对端没配 `Subsystem sftp`、sudo 不放行时会失败，
    /// 错误里带着原因，界面原样通知即可。sudo 要密码时会经 `launch` 里的钩子
    /// 去问（见 [`crate::sudo_auth`]），这一趟可能等人很久。
    pub async fn connect(handle: Arc<Handle<SshHandler>>, launch: SftpLaunch) -> Result<Self> {
        let identity = launch.identity().map(Arc::from);
        let opener = handle.clone();
        let session = crate::db::run(async move { open_sftp_session(&opener, &launch).await })
            .await
            .with_context(|| t!("sftp_err.action_open_session").to_string())?;
        Ok(Self {
            session,
            handle,
            home: Arc::new(Mutex::new(None)),
            identity,
        })
    }

    /// 服务端复制能不能走 `cp`：只有标准子系统这一档可以 —— `sudo` / 自定义
    /// 命令开的通道权限与普通 `exec` 不一致，`cp` 会以登录账号的身份跑，读不
    /// 动提权后才看得见的文件。那一档退回本机中转。
    pub fn can_server_copy(&self) -> bool {
        self.identity.is_none()
    }

    /// 两个入口是不是同一条 SFTP 通道。同会话换目录时源与目标是同一个服务的
    /// 克隆，服务端复制要在这种情况下才成立。
    pub fn same_channel(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.session, &other.session)
    }

    /// 这条通道换了谁的身份开的（`sudo`、`sudo -u www-data` 或那条自定义命令）。
    /// 标准子系统是 `None`。面板的提权按钮与它的提示看这个。
    pub fn identity(&self) -> Option<&str> {
        self.identity.as_deref()
    }

    /// 远端家目录。SFTP 子系统的当前工作目录就是登录用户的家目录，
    /// `realpath .` 问一次就够了，之后缓存。
    pub async fn home(&self) -> Result<String> {
        if let Some(known) = self.cached_home() {
            return Ok(known);
        }
        let session = self.session.clone();
        let resolved = crate::db::run(async move { session.canonicalize(".").await })
            .await
            .map_err(|error| remote(&t!("sftp_err.action_query_home"), error))?;
        let normalized = path::normalize(&resolved);
        *self.home.lock().map_err(|_| anyhow!("家目录缓存已损坏"))? = Some(normalized.clone());
        Ok(normalized)
    }

    fn cached_home(&self) -> Option<String> {
        self.home.lock().ok().and_then(|cached| cached.clone())
    }

    /// 把用户敲进路径框的东西变成一个能用的绝对路径：展开 `~`，再让对端
    /// `realpath` 解析软链接与相对写法。
    ///
    /// 解析失败（目录不存在、没权限进去）时退回本地词法折叠的结果 ——
    /// 界面接下来要去 `list`，那里的错误更具体（"不存在"到底是谁说的）。
    pub async fn resolve(&self, raw: &str) -> String {
        let expanded = path::expand_tilde(raw.trim(), self.cached_home().as_deref());
        if expanded.is_empty() {
            return expanded;
        }
        let session = self.session.clone();
        let fallback = expanded.clone();
        let resolved = crate::db::run(async move { session.canonicalize(expanded).await }).await;
        match resolved {
            Ok(real) => path::normalize(&real),
            Err(_) => path::normalize(&fallback),
        }
    }

    /// 解析并校验一个远端候选目录是否真实存在且为目录（供终端智能拖入使用）。
    ///
    /// 只接受绝对路径（`/`）、家目录路径（`~` / `~/...`）或 Windows 盘符路径；
    /// 拒绝裸相对词（避免把标题里的命令名误解析到 `$HOME` 下）。若以 `~` 开头且
    /// 尚未缓存家目录，会先向对端查一次 [`Self::home`]。
    pub async fn resolve_existing_dir(&self, raw: &str) -> Option<String> {
        let trimmed = raw.trim();
        if !crate::terminal::cwd::is_plausible_dir_path(trimmed) {
            return None;
        }
        let home = if trimmed == "~" || trimmed.starts_with("~/") {
            match self.cached_home() {
                Some(home) => Some(home),
                None => self.home().await.ok(),
            }
        } else {
            self.cached_home()
        };
        let mut expanded = path::expand_tilde(trimmed, home.as_deref());
        if expanded.len() >= 3
            && expanded.as_bytes()[0].is_ascii_alphabetic()
            && expanded.as_bytes()[1] == b':'
            && expanded.as_bytes()[2] == b'\\'
        {
            expanded = format!("/{}", expanded.replace('\\', "/"));
        }
        if expanded.is_empty() || expanded == "~" || expanded.starts_with("~/") {
            return None;
        }
        let session = self.session.clone();
        let real = crate::db::run(async move { session.canonicalize(expanded).await })
            .await
            .ok()?;
        let normalized = path::normalize(&real);
        match self.is_dir(&normalized).await {
            Ok(Some(true)) => Some(normalized),
            _ => None,
        }
    }

    /// 列一个目录。排序与过滤都不在这里 —— 那是界面每次显示前的加工，
    /// 服务只负责"对端认为这个目录里有什么"。
    pub async fn list(&self, dir: &str) -> Result<Vec<FileEntry>> {
        Self::list_with(&self.session, dir).await
    }

    /// [`Self::list`] 的实现，收一个 `session` 而不是 `&self`：递归删除要在拿到子项后
    /// 逐层下钻，那里只有 `session` 可用。normalize 口径两处共用一份。
    async fn list_with(session: &Arc<SftpSession>, dir: &str) -> Result<Vec<FileEntry>> {
        let dir = path::normalize(dir);
        let session = session.clone();
        let label = dir.clone();
        let entries = crate::db::run(async move { session.read_dir(dir).await })
            .await
            .map_err(|error| remote(&t!("sftp_err.action_read_dir", path => label), error))?;

        Ok(entries
            .into_iter()
            .map(|entry| entry_of(&entry.file_name(), &entry.path(), &entry.metadata()))
            .collect())
    }

    /// 存不存在。只有 `NoSuchFile` 算不存在，其余错误照旧冒泡 ——
    /// "没权限 stat" 不等于 "没有这个文件"。
    pub async fn exists(&self, target: &str) -> Result<bool> {
        let target = path::normalize(target);
        let session = self.session.clone();
        crate::db::run(async move { session.try_exists(target).await })
            .await
            .map_err(|error| remote(&t!("sftp_err.action_stat_path"), error))
    }

    /// 远端这个路径是不是目录；不存在是 `None`。和 [`Self::exists`] 一样，
    /// 只有 `NoSuchFile` 算不存在，"没权限 stat" 照旧冒泡。
    pub async fn is_dir(&self, target: &str) -> Result<Option<bool>> {
        let target = path::normalize(target);
        let session = self.session.clone();
        let label = target.clone();
        match crate::db::run(async move { session.metadata(target).await }).await {
            Ok(attrs) => Ok(Some(attrs.file_type() == FileType::Dir)),
            Err(SftpError::Status(status)) if status.status_code == StatusCode::NoSuchFile => {
                Ok(None)
            }
            Err(error) => Err(remote(
                &t!("sftp_err.action_stat_remote", path => label),
                error,
            )),
        }
    }

    /// 新建目录。
    pub async fn create_dir(&self, target: &str) -> Result<()> {
        let target = path::normalize(target);
        let session = self.session.clone();
        let label = target.clone();
        crate::db::run(async move { session.create_dir(target).await })
            .await
            .map_err(|error| remote(&t!("sftp_err.action_create_dir", path => label), error))
    }

    /// 新建空文件。已存在就报错，不清空别人的东西。
    pub async fn create_file(&self, target: &str) -> Result<()> {
        let target = path::normalize(target);
        if self.exists(&target).await.unwrap_or(false) {
            bail!("{}", t!("sftp_err.already_exists", path => target));
        }
        let session = self.session.clone();
        let path_for_error = target.clone();
        crate::db::run(async move {
            let file = session.create(target).await?;
            // `close` 会等到句柄真的被对端关掉；drop 是把错误咽下去。
            file.close()
                .await
                .map_err(|error| SftpError::IO(error.to_string()))
        })
        .await
        .map_err(|error| {
            remote(
                &t!("sftp_err.action_create_file", path => path_for_error),
                error,
            )
        })
    }

    /// 删一个条目。目录走递归删除：自底向上把整棵子树清空，最后 rmdir 这一层。
    ///
    /// 软链接即便指向目录也只删链接本身（它的 `kind` 是 `Symlink` 不是 `Dir`），
    /// 不顺着它删到别处去。这一步不可逆，界面负责先确认一次。
    pub async fn remove(&self, entry: &FileEntry) -> Result<()> {
        let target = entry.path.to_string();
        if entry.kind == FileKind::Dir {
            return Self::remove_dir_all(self.session.clone(), target).await;
        }
        let session = self.session.clone();
        let label = target.clone();
        crate::db::run(async move { session.remove_file(target).await })
            .await
            .map_err(|error| remote(&t!("sftp_err.action_delete", path => label), error))
    }

    /// 递归删一个远端目录：先把每一层的子项删干净，再对这一层 `rmdir`。
    ///
    /// 子项的绝对路径由 [`Self::list_with`] 拼好，递归下去就能直接当再次删除的目标；
    /// `.` 与 `..` 挡掉，免得原地绕圈。async fn 自递归要装箱，所以这里是收 `session`
    /// 的关联函数而不是 `&self` 方法。
    fn remove_dir_all(
        session: Arc<SftpSession>,
        dir: String,
    ) -> impl std::future::Future<Output = Result<()>> + Send + 'static {
        async move {
            for child in Self::list_with(&session, &dir).await? {
                if matches!(child.name.as_str(), "." | "..") {
                    continue;
                }
                let target = child.path.to_string();
                let label = target.clone();
                if child.kind == FileKind::Dir {
                    // 真目录才再往下钻一层；其余（文件、软链接、特殊）当单个条目删掉。
                    Box::pin(Self::remove_dir_all(session.clone(), target)).await?;
                } else {
                    let session = session.clone();
                    crate::db::run(async move { session.remove_file(target).await })
                        .await
                        .map_err(|error| {
                            remote(&t!("sftp_err.action_delete", path => label), error)
                        })?;
                }
            }
            let target = dir;
            let label = target.clone();
            crate::db::run(async move { session.remove_dir(target).await })
                .await
                .map_err(|error| remote(&t!("sftp_err.action_delete_dir", path => label), error))
        }
    }

    /// 重命名（给绝对路径时就是移动）。
    ///
    /// **不会顶掉同名条目**：这一版协议里的 `SSH_FXP_RENAME` 就是裸的一次
    /// `rename(2)`（报文中没有覆盖标志，也没有走 `posix-rename@openssh.com`
    /// 扩展），目标已经存在时对端直接回失败。要不要覆盖是调用方的判断 ——
    /// 一次上传覆盖一份旧文件和改名撞上一个同名条目，是两件不同的事。
    pub async fn rename(&self, from: &str, to: &str) -> Result<()> {
        let (from, to) = (path::normalize(from), path::normalize(to));
        let session = self.session.clone();
        let (from_label, to_label) = (from.clone(), to.clone());
        crate::db::run(async move { session.rename(from, to).await })
            .await
            .map_err(|error| {
                remote(
                    &t!("sftp_err.action_rename", from => from_label, to => to_label),
                    error,
                )
            })
    }

    /// 改权限。`octal` 是 `0o644` 这种只含权限位的数。
    pub async fn set_mode(&self, target: &str, octal: u32) -> Result<()> {
        let target = path::normalize(target);
        check_mode(octal)?;
        let session = self.session.clone();
        let label = target.clone();
        crate::db::run(async move {
            // `flags` 由哪些字段给出了自动推出来：只填 permissions，就只改权限，
            // 不会顺手把大小和时间写成 0。
            let attrs = FileAttributes {
                permissions: Some(octal),
                ..Default::default()
            };
            session.set_metadata(target, attrs).await
        })
        .await
        .map_err(|error| remote(&t!("sftp_err.action_chmod", path => label), error))
    }

    /// 读一个远端文件的原始字节，交给编辑对话框。文本编码由调用方决定
    /// （编辑页按用户选的那一档解），这一层只搬字节。
    pub async fn read_bytes(&self, target: &str) -> Result<Vec<u8>> {
        let target = path::normalize(target);
        let session = self.session.clone();
        let limit = MAX_TEXT_BYTES;
        let label = target.clone();
        crate::db::run(async move {
            let attrs = session.metadata(target.clone()).await?;
            if attrs.is_dir() {
                return Err(SftpError::UnexpectedBehavior(
                    t!("sftp_err.cannot_edit_directory", path => target).to_string(),
                ));
            }
            if attrs.size.unwrap_or(0) > limit {
                return Err(SftpError::UnexpectedBehavior(
                    t!(
                        "sftp_err.too_large_to_edit",
                        bytes => attrs.size.unwrap_or(0),
                    )
                    .to_string(),
                ));
            }
            session.read(target).await
        })
        .await
        .map_err(|error| remote(&t!("sftp_err.action_read_file", path => label), error))
    }

    /// 返回文件大小，不读取正文。
    pub async fn file_len(&self, target: &str) -> Result<u64> {
        let target = path::normalize(target);
        let session = self.session.clone();
        let label = target.clone();
        crate::db::run(async move {
            let attrs = session.metadata(&target).await?;
            if attrs.is_dir() {
                return Err(SftpError::UnexpectedBehavior(
                    t!("sftp_err.cannot_edit_directory", path => target).to_string(),
                ));
            }
            attrs.size.ok_or_else(|| {
                SftpError::UnexpectedBehavior(
                    t!("sftp_err.action_stat_remote", path => target).to_string(),
                )
            })
        })
        .await
        .map_err(|error| remote(&t!("sftp_err.action_stat_remote", path => label), error))
    }

    /// 按字节范围读取正文。
    pub async fn read_range(&self, target: &str, offset: u64, length: usize) -> Result<Vec<u8>> {
        if length == 0 {
            return Ok(Vec::new());
        }
        let target = path::normalize(target);
        let session = self.session.clone();
        let label = target.clone();
        crate::db::run(async move {
            let mut file = session.open(&target).await?;
            file.seek(SeekFrom::Start(offset)).await?;
            let mut bytes = Vec::with_capacity(length.min(CHUNK));
            let mut buffer = vec![0u8; length.min(CHUNK)];
            let mut remaining = length;
            while remaining > 0 {
                let read_limit = remaining.min(buffer.len());
                let read = file.read(&mut buffer[..read_limit]).await?;
                if read == 0 {
                    break;
                }
                bytes.extend_from_slice(&buffer[..read]);
                remaining -= read;
            }
            file.close()
                .await
                .map_err(|error| SftpError::IO(error.to_string()))?;
            Ok(bytes)
        })
        .await
        .map_err(|error| remote(&t!("sftp_err.action_read_file", path => label), error))
    }

    /// 读一个远端文本文件（按 UTF-8）。编辑页改走 [`Self::read_bytes`]，
    /// 自己按选中的编码解 —— 留着这条给按 UTF-8 收发的调用方。
    pub async fn read_text(&self, target: &str) -> Result<String> {
        let bytes = self.read_bytes(target).await?;
        String::from_utf8(bytes).map_err(|_| {
            anyhow!(
                "{}",
                t!("sftp_err.not_utf8", path => path::normalize(target))
            )
        })
    }

    /// 保存远端文件（整篇覆盖）。`bytes` 已经由调用方按目标编码编好。
    pub async fn write_bytes(&self, target: &str, bytes: Vec<u8>) -> Result<()> {
        let target = path::normalize(target);
        let session = self.session.clone();
        let label = target.clone();
        crate::db::run(async move {
            let mut file = session.create(&target).await?;
            file.write_all(&bytes).await?;
            // `close` 会等在途的写请求确认完；直接 drop 是把错误咽下去。
            file.close()
                .await
                .map_err(|error| SftpError::IO(error.to_string()))
        })
        .await
        .map_err(|error| remote(&t!("sftp_err.action_save_file", path => label), error))
    }

    /// 以流式方式重建文件，只替换给出的零起始行号，行尾沿用原文件。
    pub async fn rewrite_lines(
        &self,
        target: &str,
        mut replacements: Vec<(u64, Vec<u8>)>,
    ) -> Result<()> {
        if replacements.is_empty() {
            return Ok(());
        }
        replacements.sort_by_key(|(line, _)| *line);
        let target = path::normalize(target);
        let session = self.session.clone();
        let label = target.clone();
        crate::db::run(async move {
            let temp = remote_large_part(&target);
            let mut source = session.open(&target).await?;
            let mut sink = session.create(&temp).await?;
            let outcome = rewrite_line_stream(&mut source, &mut sink, &replacements).await;
            let source_close = source.close().await;
            let sink_close = sink.close().await;
            if let Err(error) = outcome {
                let _ = session.remove_file(&temp).await;
                return Err(SftpError::IO(error.to_string()));
            }
            source_close.map_err(|error| SftpError::IO(error.to_string()))?;
            sink_close.map_err(|error| SftpError::IO(error.to_string()))?;
            if let Err(error) = rename_into_place(&session, &temp, &target).await {
                let _ = session.remove_file(&temp).await;
                return Err(error);
            }
            Ok(())
        })
        .await
        .map_err(|error| remote(&t!("sftp_err.action_save_file", path => label), error))
    }

    /// 保存远端文本文件（按 UTF-8，整篇覆盖）。
    pub async fn write_text(&self, target: &str, content: &str) -> Result<()> {
        self.write_bytes(target, content.as_bytes().to_vec()).await
    }

    /// 派一个下载到本地的任务。
    ///
    /// 传输都跑在数据层那个 tokio runtime 上：SFTP 的读写要 reactor，而派任务的
    /// 线程是 gpui 的前台（[`crate::ssh::bridge`] 里是同样的处理）。
    pub fn spawn_download(
        &self,
        job: TransferJob,
        progress: UnboundedSender<TransferEvent>,
    ) -> TransferHandle {
        let session = self.session.clone();
        let cancel = CancellationToken::new();
        let pause = Arc::new(PauseState::default());
        let task_cancel = cancel.clone();
        let task_pause = pause.clone();
        let task_progress = progress.clone();
        let id = job.id;

        let join = crate::db::runtime().spawn(async move {
            let ctx = PumpCtx {
                id,
                cancel: &task_cancel,
                pause: &task_pause,
                progress: &task_progress,
            };
            let outcome = download(&session, &job, &ctx).await;
            report_done(&progress, id, outcome, task_cancel.is_cancelled());
        });

        TransferHandle {
            cancel,
            pause,
            join,
            pausable: true,
        }
    }

    /// 派一个上传（本地文件或整棵目录树）到远端的任务。
    pub fn spawn_upload(
        &self,
        job: TransferJob,
        progress: UnboundedSender<TransferEvent>,
    ) -> TransferHandle {
        let session = self.session.clone();
        let cancel = CancellationToken::new();
        let pause = Arc::new(PauseState::default());
        let task_cancel = cancel.clone();
        let task_pause = pause.clone();
        let task_progress = progress.clone();
        let id = job.id;

        let join = crate::db::runtime().spawn(async move {
            let ctx = PumpCtx {
                id,
                cancel: &task_cancel,
                pause: &task_pause,
                progress: &task_progress,
            };
            let outcome = upload(&session, &job, &ctx).await;
            report_done(&progress, id, outcome, task_cancel.is_cancelled());
        });

        TransferHandle {
            cancel,
            pause,
            join,
            pausable: true,
        }
    }

    /// 派一个"远端 A → 远端 B"的复制任务。
    ///
    /// 和上 / 下载共用同一个搬运循环（[`pump`]）：源是 A 上的一条读句柄，目标是
    /// B 上的一条写句柄，字节在本进程里过一遍就交出去。两端各走各的会话，任何
    /// 一端断了都只影响这一条任务。
    pub fn spawn_remote_copy(
        job: RemoteCopyJob,
        progress: UnboundedSender<TransferEvent>,
    ) -> TransferHandle {
        let cancel = CancellationToken::new();
        let pause = Arc::new(PauseState::default());
        let task_cancel = cancel.clone();
        let task_pause = pause.clone();
        let task_progress = progress.clone();
        let id = job.id;

        let join = crate::db::runtime().spawn(async move {
            let ctx = PumpCtx {
                id,
                cancel: &task_cancel,
                pause: &task_pause,
                progress: &task_progress,
            };
            let outcome = remote_copy(&job, &ctx).await;
            report_done(&progress, id, outcome, task_cancel.is_cancelled());
        });

        TransferHandle {
            cancel,
            pause,
            join,
            pausable: true,
        }
    }

    /// 派一个"同一台服务器内换目录"的服务端复制任务。
    ///
    /// 在既有 SSH 连接上另开一条 exec 通道跑 `cp -r -f -p`，字节不经过本机；`cp`
    /// 不报字节，队列那一条按未知总数画成滑动的进度条。取消会关掉那条通道，
    /// 远端 `cp` 随之被挂断 —— 不会在后台接着把目录写完。
    pub fn spawn_server_copy(
        job: ServerCopyJob,
        progress: UnboundedSender<TransferEvent>,
    ) -> TransferHandle {
        let cancel = CancellationToken::new();
        let pause = Arc::new(PauseState::default());
        let task_cancel = cancel.clone();
        let task_pause = pause.clone();
        let task_progress = progress.clone();
        let id = job.id;

        let join = crate::db::runtime().spawn(async move {
            let ctx = PumpCtx {
                id,
                cancel: &task_cancel,
                pause: &task_pause,
                progress: &task_progress,
            };
            let outcome = server_copy(&job, &ctx).await;
            report_done(&progress, id, outcome, task_cancel.is_cancelled());
        });

        TransferHandle {
            cancel,
            pause,
            join,
            // `cp` 是一条远端子进程，本地没法在块与块之间停住它。
            pausable: false,
        }
    }

    /// 派一个"同一台服务器内换目录"的服务端移动任务。
    ///
    /// 标准子系统在既有 SSH 连接上另开一条 exec 通道跑 `mv -f`，字节不经过本机；
    /// 提权 / 自定义命令开的通道与 Windows 对端退回 SFTP 的 `rename`。
    /// `mv` 不报字节，队列那一条按未知总数画成滑动的进度条。取消会关掉那条
    /// 通道，远端 `mv` 随之被挂断。
    pub fn spawn_server_move(
        job: ServerMoveJob,
        progress: UnboundedSender<TransferEvent>,
    ) -> TransferHandle {
        let cancel = CancellationToken::new();
        let pause = Arc::new(PauseState::default());
        let task_cancel = cancel.clone();
        let task_pause = pause.clone();
        let task_progress = progress.clone();
        let id = job.id;

        let join = crate::db::runtime().spawn(async move {
            let ctx = PumpCtx {
                id,
                cancel: &task_cancel,
                pause: &task_pause,
                progress: &task_progress,
            };
            let outcome = server_move(&job, &ctx).await;
            report_done(&progress, id, outcome, task_cancel.is_cancelled());
        });

        TransferHandle {
            cancel,
            pause,
            join,
            // `mv` 是一条远端子进程，本地没法在块与块之间停住它。
            pausable: false,
        }
    }
}

/// 搬运循环共用的那捆东西：任务身份、取消令牌、暂停开关与进度管子。
///
/// 捆在一起传，`pump` 的参数表就不用长到需要竖着读。
/// `pub(crate)`：WSL 那一档的文件服务（[`super::WslFileService`]）与本模块
/// 共用同一条搬运循环 —— 两端都是本机句柄，只有"谁读谁写"不同。
pub(crate) struct PumpCtx<'a> {
    pub(crate) id: u64,
    pub(crate) cancel: &'a CancellationToken,
    pub(crate) pause: &'a Arc<PauseState>,
    pub(crate) progress: &'a UnboundedSender<TransferEvent>,
}

/// 传输结束：把结果说成一个事件。取消不是失败，界面上是另一种颜色。
pub(crate) fn report_done(
    progress: &UnboundedSender<TransferEvent>,
    id: u64,
    outcome: Result<()>,
    canceled: bool,
) {
    let error = match outcome {
        Ok(()) => None,
        Err(error) => Some(match canceled {
            true => crate::sftp::CANCELED.to_owned(),
            false => error.to_string(),
        }),
    };
    let _ = progress.send(TransferEvent::Done { id, error });
}

/// 只接受权限位（`0o7777` 以内）。类型位混进来多半是调用方忘了掩码，
/// 将错就错会把 `0o100644` 存成 `0o0644` 之外的怪东西。
fn check_mode(octal: u32) -> Result<()> {
    if octal > 0o7777 {
        bail!("{}", t!("sftp_err.bad_mode", mode => format!("{octal:o}")));
    }
    Ok(())
}

/// 远端 → 本地。单文件写目标路径；目录则整棵树照搬到本地目标目录（并发下载）。
async fn download(session: &Arc<SftpSession>, job: &TransferJob, ctx: &PumpCtx<'_>) -> Result<()> {
    let remote_path = path::normalize(&job.remote);
    let local = job.local.clone();

    let root_attrs = session.metadata(&remote_path).await.map_err(|error| {
        remote(
            &t!("sftp_err.action_stat_remote", path => remote_path),
            error,
        )
    })?;

    if root_attrs.file_type() == FileType::Dir {
        download_folder(session, job, &remote_path, &local, ctx).await
    } else {
        download_single_file(
            session,
            job,
            &remote_path,
            &local,
            root_attrs.size.unwrap_or(0),
            root_attrs.permissions,
            ctx,
        )
        .await
    }
}

/// 下载单个文件：先写本地 `.<name>.<id>.part`，成功后改名落到最终名字上。
async fn download_single_file(
    session: &Arc<SftpSession>,
    _job: &TransferJob,
    remote_path: &str,
    local: &Path,
    total: u64,
    _mode: Option<u32>,
    ctx: &PumpCtx<'_>,
) -> Result<()> {
    if let Some(parent) = local.parent() {
        tokio::fs::create_dir_all(parent).await.with_context(|| {
            t!("sftp_err.create_local_dir", path => parent.display()).to_string()
        })?;
    }
    let temp = part_path(local, Some(ctx.id));

    let mut source = session.open(remote_path).await.map_err(|error| {
        remote(
            &t!("sftp_err.action_open_remote", path => remote_path),
            error,
        )
    })?;

    let mut sink = TokioFile::create(&temp)
        .await
        .with_context(|| t!("sftp_err.create_local_temp", path => temp.display()).to_string())?;

    let agg = AtomicU64::new(0);
    let pump_res = pump(&mut source, &mut sink, total, &agg, None, ctx).await;
    let _ = sink.shutdown().await;
    drop(sink);
    let _ = source.close().await;

    let moved = match pump_res {
        Ok(moved) => moved,
        Err(err) => {
            let _ = tokio::fs::remove_file(&temp).await;
            return Err(err);
        }
    };

    if total > 0 && moved < total {
        let _ = tokio::fs::remove_file(&temp).await;
        bail!(
            "{}",
            t!("sftp_err.download_incomplete", moved => moved, total => total)
        );
    }

    if let Err(err) = replace_with(&temp, local) {
        let _ = tokio::fs::remove_file(&temp).await;
        return Err(err);
    }

    // 远端权限顺手带到本地：下载一个脚本，可执行位不该在搬运路上丢了。
    #[cfg(unix)]
    if let Some(mode) = _mode {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(local, std::fs::Permissions::from_mode(mode & 0o7777));
    }

    Ok(())
}

/// 远端目录树 → 本地目录树。支持最多 [`FOLDER_CONCURRENCY`] 个文件并行下载。
async fn download_folder(
    session: &Arc<SftpSession>,
    job: &TransferJob,
    remote_dir: &str,
    local_dir: &Path,
    ctx: &PumpCtx<'_>,
) -> Result<()> {
    let plan = plan_download(session, remote_dir, local_dir, ctx).await?;
    let total = plan.total_bytes();

    for dir in &plan.dirs {
        tokio::fs::create_dir_all(dir)
            .await
            .with_context(|| t!("sftp_err.create_local_dir", path => dir.display()).to_string())?;
    }

    let items = plan
        .files
        .iter()
        .map(|file| TransferChild::new(relative_local(&file.local, local_dir).into(), file.size))
        .collect();
    let _ = ctx
        .progress
        .send(TransferEvent::Children { id: job.id, items });

    if plan.files.is_empty() {
        let _ = ctx.progress.send(TransferEvent::Progress {
            id: job.id,
            transferred: 0,
            total: 0,
        });
        return Ok(());
    }

    let agg = AtomicU64::new(0);
    stream::iter(plan.files.into_iter().enumerate())
        .map(|(index, file)| download_file_to(session, file, index, total, &agg, ctx))
        .buffer_unordered(FOLDER_CONCURRENCY)
        .try_collect::<()>()
        .await?;

    Ok(())
}

/// 把远端目录树里的一个文件下载到本地：开远端、在本地写 `.<name>.<id>.part`、`pump` 回来、改名落定。
/// 供 [`download_folder`] 的并发调度逐文件调用；`agg` 是整条传输共享的累计字节。
async fn download_file_to(
    session: &Arc<SftpSession>,
    file: DownloadFile,
    index: usize,
    total: u64,
    agg: &AtomicU64,
    ctx: &PumpCtx<'_>,
) -> Result<()> {
    if ctx.cancel.is_cancelled() {
        bail!("{}", crate::sftp::CANCELED);
    }

    if let Some(parent) = file.local.parent() {
        tokio::fs::create_dir_all(parent).await.with_context(|| {
            t!("sftp_err.create_local_dir", path => parent.display()).to_string()
        })?;
    }

    let temp = part_path(&file.local, Some(ctx.id));
    let mut source = session.open(&file.remote).await.map_err(|error| {
        remote(
            &t!("sftp_err.action_open_remote", path => file.remote),
            error,
        )
    })?;

    let mut sink = TokioFile::create(&temp)
        .await
        .with_context(|| t!("sftp_err.create_local_temp", path => temp.display()).to_string())?;

    let pump_res = pump(
        &mut source,
        &mut sink,
        total,
        agg,
        Some((index, file.size)),
        ctx,
    )
    .await;

    let _ = sink.shutdown().await;
    drop(sink);
    let _ = source.close().await;

    let moved = match pump_res {
        Ok(moved) => moved,
        Err(err) => {
            let _ = tokio::fs::remove_file(&temp).await;
            return Err(err);
        }
    };

    if file.size > 0 && moved < file.size {
        let _ = tokio::fs::remove_file(&temp).await;
        bail!(
            "{}",
            t!(
                "sftp_err.download_incomplete",
                moved => moved,
                total => file.size,
            )
        );
    }

    if let Err(err) = replace_with(&temp, &file.local) {
        let _ = tokio::fs::remove_file(&temp).await;
        return Err(err);
    }

    #[cfg(unix)]
    if let Some(mode) = file.mode {
        use std::os::unix::fs::PermissionsExt as _;
        let _ =
            std::fs::set_permissions(&file.local, std::fs::Permissions::from_mode(mode & 0o7777));
    }

    let _ = ctx
        .progress
        .send(TransferEvent::ChildDone { id: ctx.id, index });

    Ok(())
}

/// 本地 → 远端。`job.remote` 是目标目录；单文件写 `<dir>/<basename>`，
/// 目录则整棵树照搬（远端目录不存在就建，已存在就并进去）。
async fn upload(session: &Arc<SftpSession>, job: &TransferJob, ctx: &PumpCtx<'_>) -> Result<()> {
    let remote_dir = path::normalize(&job.remote);
    let plan = plan_upload(&job.local, &remote_dir)?;
    let total = plan.total_bytes();
    let folder = job.local.is_dir();

    // 先把骨架搭出来再搬字节：中途失败时界面上多出来的空目录是本来就要建的，
    // 不会被人误读成"这次上传留下了一半形状"。
    for dir in &plan.dirs {
        ensure_dir(session, dir).await?;
    }

    // 目录上传在聚合进度之外还逐个文件报进度：先一次性把子项清单报出去
    // （界面展开就有完整的文件列表），之后每搬一块、落定一个都有事件跟上。
    // 单文件传输不报 —— 没有可展开的东西。子项名带上传目录自己的名字
    // （`pkg/a/one`），一行能看出它是树里的哪一个。
    if folder {
        let items = plan
            .files
            .iter()
            .map(|file| {
                TransferChild::new(relative_remote(&file.remote, &remote_dir).into(), file.size)
            })
            .collect();
        let _ = ctx
            .progress
            .send(TransferEvent::Children { id: job.id, items });
    }

    // 一个目录上传在界面上是**一条**进度条：分母是整棵树。并发搬多个文件时，这条
    // 聚合进度靠 `agg` 累加各文件已搬的字节（不再靠"前面文件搬了多少"的偏移量），
    // 子项进度仍各报各的。同一时刻最多 [`FOLDER_CONCURRENCY`] 个文件在同一条会话上
    // 并行走；任一文件出错就地停，没轮到的那些交给结束事件落成父行的状态。
    let agg = AtomicU64::new(0);
    stream::iter(plan.files.into_iter().enumerate())
        .map(|(index, file)| upload_file_to(session, file, index, folder, total, &agg, ctx))
        .buffer_unordered(FOLDER_CONCURRENCY)
        .try_collect::<()>()
        .await?;
    Ok(())
}

/// 把目录树里的一个文件搬到远端：开本地、在远端开 `.<name>.<id>.part`、`pump` 过去、改名落定。
/// 供 [`upload`] 的并发调度逐文件调用；`agg` 是整条传输共享的累计字节。
async fn upload_file_to(
    session: &Arc<SftpSession>,
    file: UploadFile,
    index: usize,
    folder: bool,
    total: u64,
    agg: &AtomicU64,
    ctx: &PumpCtx<'_>,
) -> Result<()> {
    if ctx.cancel.is_cancelled() {
        bail!("{}", crate::sftp::CANCELED);
    }
    let mut source = TokioFile::open(&file.local).await.with_context(|| {
        t!("sftp_err.open_local_file", path => file.local.display()).to_string()
    })?;
    let temp = part_path_str(&file.remote, Some(ctx.id));
    let mut sink = session.create(&temp).await.map_err(|error| {
        remote(
            &t!("sftp_err.action_create_remote_temp", path => temp),
            error,
        )
    })?;

    let pump_res = pump(
        &mut source,
        &mut sink,
        total,
        agg,
        folder.then_some((index, file.size)),
        ctx,
    )
    .await;

    // 先关闭远端句柄
    let _ = sink.close().await;

    let moved = match pump_res {
        Ok(moved) => moved,
        Err(err) => {
            let _ = session.remove_file(&temp).await;
            return Err(err);
        }
    };

    // 完整性校验：非空文件如果传输字节数少于预期，说明本地读取或传输不完整
    if file.size > 0 && moved < file.size {
        let _ = session.remove_file(&temp).await;
        bail!(
            "{}",
            t!(
                "sftp_err.upload_incomplete",
                moved => moved,
                total => file.size,
            )
        );
    }

    // 上传是要顶掉旧文件的（用户挑了同一个名字再传一次），而协议的 rename
    // 不覆盖，所以落到 `rename_into_place` 里去处理这件事。
    if let Err(error) = rename_into_place(session, &temp, &file.remote).await {
        let _ = session.remove_file(&temp).await;
        return Err(remote(
            &t!("sftp_err.action_finalize_remote", path => file.remote),
            error,
        ));
    }

    // 改名成功才算这个文件到了：报在收尾之后，而不是最后一块写完时。
    if folder {
        let _ = ctx
            .progress
            .send(TransferEvent::ChildDone { id: ctx.id, index });
    }
    Ok(())
}

// ─── 远端 A → 远端 B ───────────────────────────────────────────────────────

/// 跨会话复制的入口：源是文件就直接搬，是目录就摊平成计划、建骨架、并发搬。
///
/// 两条通道都来自 [`RemoteCopyJob`]，这一层不看界面 —— 源面板关掉也不影响已经
/// 开跑的任务，它握着的是 [`SftpSession`] 的克隆。
async fn remote_copy(job: &RemoteCopyJob, ctx: &PumpCtx<'_>) -> Result<()> {
    let source_path = path::normalize(&job.source);
    let destination = path::normalize(&job.destination);
    let source = job.source_service.session.clone();
    let target = job.target_service.session.clone();

    let root_attrs = source.metadata(&source_path).await.map_err(|error| {
        remote(
            &t!("sftp_err.action_stat_remote", path => source_path),
            error,
        )
    })?;

    // 文件系统根目录没有 basename，复制它等于把整个盘塞进目标目录 —— 不做。
    let name = path::file_name(&source_path);
    if name.is_empty() {
        bail!("{}", t!("sftp_err.copy_root"));
    }

    match root_attrs.file_type() {
        FileType::Dir => {
            remote_copy_folder(&source, &target, &source_path, &destination, ctx).await
        }
        _ => {
            let target_path = path::join(&destination, name);
            let file = RemoteCopyFile {
                source: source_path,
                target: target_path,
                size: root_attrs.size.unwrap_or(0),
                mode: root_attrs.permissions,
            };
            let agg = AtomicU64::new(0);
            let size = file.size;
            remote_copy_file(&source, &target, file, None, size, &agg, ctx).await
        }
    }
}

/// 远端目录树 → 另一台远端目录树：先规划（读源树，但一个字节不搬），把目标骨架
/// 建好，再按 [`FOLDER_CONCURRENCY`] 并发搬文件。
///
/// 规划和上传那边同一条口径：计划里的字节数就是进度条的分母，所以不会停在 99%。
/// 目标目录已存在就当是并进去，同名的旧文件由 [`rename_into_place`] 顶掉。
async fn remote_copy_folder(
    source: &Arc<SftpSession>,
    target: &Arc<SftpSession>,
    source_dir: &str,
    destination_dir: &str,
    ctx: &PumpCtx<'_>,
) -> Result<()> {
    let plan = plan_remote_copy(source, source_dir, destination_dir, ctx).await?;
    let total = plan.total_bytes();

    for dir in &plan.dirs {
        // 建骨架也是网络往返（高延迟对端上一棵树能建很久），取消要在这里就生效，
        // 不能等第一个文件开跑才发现。
        if ctx.cancel.is_cancelled() {
            bail!("{}", crate::sftp::CANCELED);
        }
        ensure_dir(target, dir).await?;
    }

    // 子项名带着复制目录自己的名字（`pkg/a/one`），和上传 / 下载同一条口径 ——
    // 从**目标**路径剥目标目录，源路径剥源目录会把根目录名剥掉。
    let items = plan
        .files
        .iter()
        .map(|file| {
            TransferChild::new(
                relative_remote(&file.target, destination_dir).into(),
                file.size,
            )
        })
        .collect();
    let _ = ctx
        .progress
        .send(TransferEvent::Children { id: ctx.id, items });

    if plan.files.is_empty() {
        let _ = ctx.progress.send(TransferEvent::Progress {
            id: ctx.id,
            transferred: 0,
            total: 0,
        });
        return Ok(());
    }

    // 先把分母报出去：界面那一行在第一个文件开跑之前就有进度条刻度。
    let _ = ctx.progress.send(TransferEvent::Progress {
        id: ctx.id,
        transferred: 0,
        total,
    });

    let agg = AtomicU64::new(0);
    stream::iter(plan.files.into_iter().enumerate())
        .map(|(index, file)| remote_copy_file(source, target, file, Some(index), total, &agg, ctx))
        .buffer_unordered(FOLDER_CONCURRENCY)
        .try_collect::<()>()
        .await
}

/// 搬一个文件：A 上开读句柄，B 上先写 `.<name>.<id>.<随机段>.part`，`pump` 过去，
/// 最后改名落到最终名字上。中途任何一步失败都把半截临时文件清掉 —— 失败的复制
/// 不该给目标目录留下一个看着完整的半成品；被中途丢弃（目录复制里别的文件先失败，
/// `try_collect` 收摊）时由 [`TempFileGuard`] 兜底清掉。
async fn remote_copy_file(
    source: &Arc<SftpSession>,
    target: &Arc<SftpSession>,
    file: RemoteCopyFile,
    child: Option<usize>,
    total: u64,
    agg: &AtomicU64,
    ctx: &PumpCtx<'_>,
) -> Result<()> {
    if ctx.cancel.is_cancelled() {
        bail!("{}", crate::sftp::CANCELED);
    }

    let mut reader = source.open(&file.source).await.map_err(|error| {
        remote(
            &t!("sftp_err.action_open_remote", path => file.source),
            error,
        )
    })?;
    let temp = copy_part_path(&file.target, ctx.id);
    let mut writer = target.create(&temp).await.map_err(|error| {
        remote(
            &t!("sftp_err.action_create_remote_temp", path => temp),
            error,
        )
    })?;
    let mut temp_guard = TempFileGuard {
        session: target.clone(),
        path: temp.clone(),
        armed: true,
    };

    let pump_res = pump(
        &mut reader,
        &mut writer,
        total,
        agg,
        child.map(|index| (index, file.size)),
        ctx,
    )
    .await;

    let _ = writer.close().await;
    let _ = reader.close().await;

    let moved = match pump_res {
        Ok(moved) => moved,
        Err(err) => {
            let _ = target.remove_file(&temp).await;
            temp_guard.armed = false;
            return Err(err);
        }
    };

    // 完整性校验：非空文件少了字节就是半截，宁可失败也不落成最终名字。
    if file.size > 0 && moved < file.size {
        let _ = target.remove_file(&temp).await;
        temp_guard.armed = false;
        bail!(
            "{}",
            t!(
                "sftp_err.copy_incomplete",
                moved => moved,
                total => file.size,
            )
        );
    }

    if let Err(error) = rename_into_place(target, &temp, &file.target).await {
        let _ = target.remove_file(&temp).await;
        temp_guard.armed = false;
        return Err(remote(
            &t!("sftp_err.action_finalize_remote", path => file.target),
            error,
        ));
    }
    // 临时文件已经落成最终名字，守卫不再清它。
    temp_guard.armed = false;

    // 源上的权限位顺手带到目标：复制一个脚本，可执行位不该在搬运路上丢了。
    // 对端不让改（chmod 不支持的服务器）不算这次复制失败 —— 文件已经到齐了。
    if let Some(mode) = file.mode {
        let attrs = FileAttributes {
            permissions: Some(mode & 0o7777),
            ..Default::default()
        };
        let _ = target.set_metadata(&file.target, attrs).await;
    }

    if let Some(index) = child {
        let _ = ctx
            .progress
            .send(TransferEvent::ChildDone { id: ctx.id, index });
    }
    Ok(())
}

/// 半截临时文件的兜底守卫：目录复制里一个文件先失败时，`try_collect` 会把其余
/// 还在跑的文件任务直接丢弃，它们 Err 路径上的清理没机会跑 —— 只有 Drop 接得住。
/// 丢弃时派一个脱管任务去删临时文件；改名落定后解除，别把真文件删了。
struct TempFileGuard {
    session: Arc<SftpSession>,
    path: String,
    armed: bool,
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let session = self.session.clone();
        let path = std::mem::take(&mut self.path);
        crate::db::runtime().spawn(async move {
            let _ = session.remove_file(&path).await;
        });
    }
}

/// 一次跨会话复制摊平出来的计划。目录与文件都按源树的走法排好顺序。
#[derive(Default)]
struct RemoteCopyPlan {
    /// 要在目标上建的目录，外层在前。
    dirs: Vec<String>,
    files: Vec<RemoteCopyFile>,
}

struct RemoteCopyFile {
    source: String,
    target: String,
    size: u64,
    mode: Option<u32>,
}

impl RemoteCopyPlan {
    /// 进度条的分母：和目标上真正会写下去的字节数一致。
    fn total_bytes(&self) -> u64 {
        self.files.iter().map(|file| file.size).sum()
    }
}

/// 把一棵源远端树摊平成目标上的落点计划。`source_dir` 是用户选中的那个目录，
/// 复制出来的根目录挂在 `destination_dir` 下面，名字取源目录自己的 basename。
///
/// 走法与 [`plan_download`] 一致：显式队列、文件在目录之前、软链接只在指向普通
/// 文件时按内容搬（指向目录的跳过，避免死循环或把整棵树再走一遍）。
async fn plan_remote_copy(
    source: &Arc<SftpSession>,
    source_dir: &str,
    destination_dir: &str,
    ctx: &PumpCtx<'_>,
) -> Result<RemoteCopyPlan> {
    let mut plan = RemoteCopyPlan::default();
    let root_target = remote_copy_target_path(destination_dir, source_dir);
    plan.dirs.push(root_target.clone());

    let mut pending = std::collections::VecDeque::from([(source_dir.to_string(), root_target)]);

    while let Some((current_source, current_target)) = pending.pop_front() {
        if ctx.cancel.is_cancelled() {
            bail!("{}", crate::sftp::CANCELED);
        }

        let entries = source.read_dir(&current_source).await.map_err(|error| {
            remote(
                &t!("sftp_err.action_read_remote_dir", path => current_source),
                error,
            )
        })?;

        let mut sorted_entries: Vec<_> = entries.into_iter().collect();
        // file_name() 每次调用都克隆一个 String；sort_by 的比较次数是 n·log n 量级，
        // 缓存键让它每个条目只分配一次。
        sorted_entries
            .sort_by_cached_key(|entry| (entry.file_type() == FileType::Dir, entry.file_name()));

        for entry in sorted_entries {
            let name = entry.file_name();
            if name == "." || name == ".." {
                continue;
            }
            let child_source = path::join(&current_source, &name);
            let child_target = path::join(&current_target, &name);
            match entry.file_type() {
                FileType::Dir => {
                    plan.dirs.push(child_target.clone());
                    pending.push_back((child_source, child_target));
                }
                FileType::File => {
                    let attrs = entry.metadata();
                    plan.files.push(RemoteCopyFile {
                        source: child_source,
                        target: child_target,
                        size: attrs.size.unwrap_or(0),
                        mode: attrs.permissions,
                    });
                }
                FileType::Symlink => {
                    if let Ok(target_attrs) = source.metadata(&child_source).await {
                        if target_attrs.file_type() == FileType::Dir {
                            log::warn!("跳过远端目录软链接：{child_source}");
                        } else if target_attrs.file_type() == FileType::File {
                            plan.files.push(RemoteCopyFile {
                                source: child_source,
                                target: child_target,
                                size: target_attrs.size.unwrap_or(0),
                                mode: target_attrs.permissions,
                            });
                        }
                    } else {
                        log::warn!("跳过失效远端软链接：{child_source}");
                    }
                }
                _ => {}
            }
        }
    }

    Ok(plan)
}

/// 复制出来的条目在目标目录下的落点：目标目录 + 源条目的 basename。
fn remote_copy_target_path(destination_dir: &str, source_path: &str) -> String {
    path::join(destination_dir, path::file_name(source_path))
}

// ─── 同一台服务器上 cp ─────────────────────────────────────────────────────

/// 一次服务端复制 / 移动的上限。`cp` / `mv` 可能搬一棵很大的树，这里只防对端
/// 彻底卡死，不拿它当正常时限 —— 一整天还没搬完，肯定是出事了。
const SERVER_OP_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);

/// 服务端复制的入口：在既有 SSH 连接上另开一条 exec 通道，把一段 POSIX sh
/// 交给 `/bin/sh` 跑 `cp -r -f -p`。字节不进本进程，也不落本地盘。
async fn server_copy(job: &ServerCopyJob, ctx: &PumpCtx<'_>) -> Result<()> {
    let source = path::normalize(&job.source);
    if path::file_name(&source).is_empty() {
        bail!("{}", t!("sftp_err.copy_root"));
    }
    let destination = path::normalize(&job.destination);
    let target = remote_copy_target_path(&destination, &source);
    let script = server_copy_script(&source, &target);

    let output = crate::ssh::exec_script_cancellable(
        &job.service.handle,
        &script,
        SERVER_OP_TIMEOUT,
        ctx.cancel,
    )
    .await?;
    if !output.success() {
        bail!("{}", output.failure_reason());
    }
    Ok(())
}

/// 拼一次服务端复制的 sh 脚本。`target` 是最终落点（目标目录 + 源条目名）。
///
/// 目标已有同名目录时按合并处理（`cp -r -f -p "$src/." "$dst/"`），与中转那条路径
/// "同名旧文件由改名顶掉"是同一层意思；同名目录挡着一个文件时明确失败，
/// 不让 `cp` 悄悄在它里面再套一层同名文件。
fn server_copy_script(source: &str, target: &str) -> String {
    let src = sh_quote(source);
    let dst = sh_quote(target);
    let conflict = sh_quote(t!("sftp_err.server_copy_conflict", path => target).as_ref());
    format!(
        "src={src}\n\
dst={dst}\n\
if [ -d \"$dst\" ]; then\n\
  if [ -d \"$src\" ]; then\n\
    cp -r -f -p \"$src/.\" \"$dst/\"\n\
  else\n\
    printf '%s\\n' {conflict} >&2\n\
    exit 1\n\
  fi\n\
else\n\
  cp -r -f -p \"$src\" \"$dst\"\n\
fi\n"
    )
}

// ─── 同一台服务器上 mv ─────────────────────────────────────────────────────

/// 服务端移动的入口：标准子系统上另开一条 exec 通道跑 `mv -f`；提权 / 自定义
/// 命令开的通道与 Windows 对端退回 SFTP 的 `rename` —— 仍然是对端自己挪，
/// 字节不过本机，只是那一档 `exec` 的权限与 SFTP 通道对不上。
async fn server_move(job: &ServerMoveJob, ctx: &PumpCtx<'_>) -> Result<()> {
    let source = path::normalize(&job.source);
    if path::file_name(&source).is_empty() {
        bail!("{}", t!("sftp_err.copy_root"));
    }
    let destination = path::normalize(&job.destination);
    let target = remote_copy_target_path(&destination, &source);

    if job.shell {
        let script = server_move_script(&source, &target);
        let output = crate::ssh::exec_script_cancellable(
            &job.service.handle,
            &script,
            SERVER_OP_TIMEOUT,
            ctx.cancel,
        )
        .await?;
        if !output.success() {
            bail!("{}", output.failure_reason());
        }
        return Ok(());
    }

    // 提权通道 / Windows：走那条通道自己的 SFTP rename。文件沿用上传收尾那套
    // 「同名旧文件顶掉」，目录直接 rename（同名目录挡着就让它报错）。
    let session = job.service.session.clone();
    let (from_label, to_label) = (source.clone(), target.clone());
    let work = async move {
        let attrs = session.metadata(&source).await?;
        match attrs.file_type() {
            FileType::Dir => session.rename(source, target).await,
            _ => rename_into_place(&session, &source, &target).await,
        }
    };
    crate::db::run(work).await.map_err(|error| {
        remote(
            &t!("sftp_err.action_move", from => from_label, to => to_label),
            error,
        )
    })
}

/// 拼一次服务端移动的 sh 脚本。`target` 是最终落点（目标目录 + 源条目名）。
///
/// `mv -f` 在目标是既有目录时会把源**塞进那个目录里**（`dst/a/a`），所以在
/// 脚本里先拦下同名目录；同名文件由 `-f` 直接顶掉，与复制那条路径的
/// 「同名旧文件由改名顶掉」是同一层意思。
fn server_move_script(source: &str, target: &str) -> String {
    let src = sh_quote(source);
    let dst = sh_quote(target);
    let conflict = sh_quote(t!("sftp_err.server_move_conflict", path => target).as_ref());
    format!(
        "src={src}\n\
dst={dst}\n\
if [ -d \"$dst\" ]; then\n\
  printf '%s\\n' {conflict} >&2\n\
  exit 1\n\
fi\n\
mv -f \"$src\" \"$dst\"\n"
    )
}

/// POSIX sh 单引号转义。远端路径里空格、`$`、引号都合法，一律加引号：
/// 单引号本身拆成 `'\''`，其余字符原样进引号。
fn sh_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

/// 让 `from` 变成 `to`，把同名的旧文件顶掉。
///
/// 先直接试一次改名：目标不存在（绝大多数情况）时这就够了，而且是原子的。
/// 失败了再看是什么挡在那儿 —— 只有当它是个能删的东西（普通文件、软链接）才
/// 删掉重演一次。撞上目录就保留对端原本的报错：把别人的目录连根删了来放这个
/// 文件，不是任何人点"上传"时想要的结果。
///
/// 删与改名之间有个空档，中间断了这个条目就暂时没了。取舍是拿它换"重传同一个
/// 文件不用先去手删一遍"——`SSH_FXP_RENAME` 这一版报文里没有覆盖标志，没有
/// 第三条路可走。
async fn rename_into_place(
    session: &Arc<SftpSession>,
    from: &str,
    to: &str,
) -> Result<(), SftpError> {
    let Err(first) = session.rename(from, to).await else {
        return Ok(());
    };
    // 这里用 `metadata`（会跟着软链接走）而不是 `lstat`：`foo -> /etc` 这种，
    // 顶掉一个指向目录的链接跟顶掉一个目录差不多危险，让它留在原地报错。
    let replaceable = session
        .metadata(to)
        .await
        .is_ok_and(|attrs| matches!(attrs.file_type(), FileType::File | FileType::Symlink));
    if !replaceable {
        // 目标根本不存在（那是别的原因失败的）、是个目录、或者问不出来：
        // 把对端第一次说的话原样交回去，不在背后删任何东西。
        return Err(first);
    }
    session.remove_file(to).await?;
    session.rename(from, to).await
}

fn remote_large_part(target: &str) -> String {
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    format!("{target}.winssh-large-{stamp}.part")
}

/// 从一个异步字节流重建文本文件，只替换指定行，保留原文件的换行风格。
pub(crate) async fn rewrite_line_stream<R, W>(
    reader: &mut R,
    writer: &mut W,
    replacements: &[(u64, Vec<u8>)],
) -> Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut input = vec![0u8; CHUNK];
    let mut output = Vec::with_capacity(CHUNK);
    let mut line_number = 0u64;
    let mut replacement_index = 0usize;
    let mut line_last_was_cr = false;

    for window in replacements.windows(2) {
        if window[0].0 >= window[1].0 {
            bail!("line replacements must be sorted and unique");
        }
    }

    loop {
        let read = reader.read(&mut input).await?;
        if read == 0 {
            break;
        }
        for byte in &input[..read] {
            if *byte == b'\n' {
                let replacement = replacements
                    .get(replacement_index)
                    .filter(|(line, _)| *line == line_number)
                    .map(|(_, bytes)| bytes.as_slice());
                if replacements
                    .get(replacement_index)
                    .is_some_and(|(line, _)| *line < line_number)
                {
                    bail!("line replacements must be sorted and unique");
                }
                if let Some(bytes) = replacement {
                    if !output.is_empty() {
                        writer.write_all(&output).await?;
                        output.clear();
                    }
                    writer.write_all(bytes).await?;
                    writer
                        .write_all(if line_last_was_cr { b"\r\n" } else { b"\n" })
                        .await?;
                    replacement_index += 1;
                } else {
                    output.push(b'\n');
                }
                line_number += 1;
                line_last_was_cr = false;
            } else {
                let replacing = replacements
                    .get(replacement_index)
                    .is_some_and(|(line, _)| *line == line_number);
                if replacing {
                    line_last_was_cr = *byte == b'\r';
                } else {
                    output.push(*byte);
                }
            }
            if output.len() >= CHUNK {
                writer.write_all(&output).await?;
                output.clear();
            }
        }
    }

    let trailing_replacement = replacements
        .get(replacement_index)
        .filter(|(line, _)| *line == line_number)
        .map(|(_, bytes)| bytes.as_slice());
    if replacements
        .get(replacement_index)
        .is_some_and(|(line, _)| *line < line_number)
    {
        bail!("line replacements must be sorted and unique");
    }
    if let Some(bytes) = trailing_replacement {
        if !output.is_empty() {
            writer.write_all(&output).await?;
            output.clear();
        }
        writer.write_all(bytes).await?;
        replacement_index += 1;
    }
    if !output.is_empty() {
        writer.write_all(&output).await?;
    }
    if replacement_index != replacements.len() {
        bail!("line replacement is outside the file");
    }
    writer.flush().await?;
    Ok(())
}

/// 让远端有这一个目录：已经有就当是并进去。`create_dir` 对已存在会回一个错误，
/// 那不该打断一次重传的上传。
async fn ensure_dir(session: &Arc<SftpSession>, target: &str) -> Result<()> {
    if session.try_exists(target).await.map_err(|error| {
        remote(
            &t!("sftp_err.action_stat_remote_dir", path => target),
            error,
        )
    })? {
        return Ok(());
    }
    match session.create_dir(target).await {
        Ok(()) => Ok(()),
        Err(err) => {
            // 如果并发任务刚刚创建了该目录，再次确认存在即可，不中断传输
            if session.try_exists(target).await.unwrap_or(false) {
                Ok(())
            } else {
                Err(remote(
                    &t!("sftp_err.action_create_remote_dir", path => target),
                    err,
                ))
            }
        }
    }
}

/// 一次目录树上传摊平出来的计划。
///
/// `pub(crate)`：WSL 上传（[`super::WslFileService`]）的目标也是 POSIX 路径，
/// 摊平一棵本地树这件事与 SFTP 一字不差，共用一份。
#[derive(Default)]
pub(crate) struct UploadPlan {
    /// 要建的远端目录，外层在前。
    pub(crate) dirs: Vec<String>,
    pub(crate) files: Vec<UploadFile>,
}

pub(crate) struct UploadFile {
    pub(crate) local: PathBuf,
    pub(crate) remote: String,
    pub(crate) size: u64,
}

impl UploadPlan {
    /// 进度条的分母。它就是计划里这些文件的字节数之和，所以和实际会搬过去的字节
    /// 一定对得上 —— 不会出现"卡在 99%"的那种分母。
    pub(crate) fn total_bytes(&self) -> u64 {
        self.files.iter().map(|file| file.size).sum()
    }
}

/// 把一棵本地树摊平成计划。
///
/// 用显式队列而不是递归：`async fn` 自己调自己要装箱（递归的未来大小未知），
/// 而一棵很深的树也不该把任务的栈吃掉。
///
/// 顶层是用户自己挑的，跟着软链接走一步没问题；树**里面**的目录软链接跳过，
/// 避免死循环或当成普通文件打开报错。普通文件的有效软链接按其指向内容搬运。
pub(crate) fn plan_upload(local: &Path, remote_dir: &str) -> Result<UploadPlan> {
    let mut plan = UploadPlan::default();
    let root = remote_for(local, remote_dir)?;

    if !local.is_dir() {
        plan.files.push(upload_file(local, &root)?);
        return Ok(plan);
    }

    plan.dirs.push(root.clone());
    let mut pending = std::collections::VecDeque::from([(local.to_path_buf(), root)]);
    while let Some((dir, parent)) = pending.pop_front() {
        for child in sorted_children(&dir)? {
            let Ok(symlink_meta) = child.symlink_metadata() else {
                continue;
            };
            let target = remote_for(&child, &parent)?;
            if symlink_meta.is_dir() {
                plan.dirs.push(target.clone());
                pending.push_back((child, target));
            } else if symlink_meta.is_file() {
                plan.files.push(upload_file(&child, &target)?);
            } else if symlink_meta.file_type().is_symlink() {
                if let Ok(target_meta) = std::fs::metadata(&child) {
                    if target_meta.is_dir() {
                        log::warn!("跳过目录软链接：{}", child.display());
                    } else if target_meta.is_file() {
                        plan.files.push(upload_file(&child, &target)?);
                    }
                } else {
                    log::warn!("跳过失效软链接：{}", child.display());
                }
            }
        }
    }
    Ok(plan)
}

/// 同一个名字挂到 `remote_dir` 底下。
fn remote_for(local: &Path, remote_dir: &str) -> Result<String> {
    let name = local
        .file_name()
        .and_then(|name| name.to_str())
        .with_context(|| t!("sftp_err.filename_not_utf8", path => local.display()).to_string())?;
    Ok(path::join(remote_dir, name))
}

/// 一个目录里的条目：文件在前、目录在后，各自按名字。顺序稳定，人才看得出传到哪了。
fn sorted_children(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut children: Vec<PathBuf> = std::fs::read_dir(dir)
        .with_context(|| t!("sftp_err.read_local_dir", path => dir.display()).to_string())?
        .filter_map(|item| item.ok().map(|item| item.path()))
        .collect();
    children.sort_by_key(|child| {
        (
            is_plain_dir(child),
            child.file_name().unwrap_or_default().to_owned(),
        )
    });
    Ok(children)
}

/// 真目录（不是指过来的软链接）。
fn is_plain_dir(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|metadata| metadata.is_dir())
}

fn upload_file(local: &Path, remote: &str) -> Result<UploadFile> {
    let metadata = std::fs::metadata(local)
        .with_context(|| t!("sftp_err.read_local_meta", path => local.display()).to_string())?;
    Ok(UploadFile {
        local: local.to_path_buf(),
        remote: remote.to_owned(),
        size: metadata.len(),
    })
}

/// 一次目录树下载摊平出来的计划。
#[derive(Default)]
struct DownloadPlan {
    /// 要在本地创建的目录，外层在前。
    dirs: Vec<PathBuf>,
    files: Vec<DownloadFile>,
}

struct DownloadFile {
    remote: String,
    local: PathBuf,
    size: u64,
    #[allow(dead_code)]
    mode: Option<u32>,
}

impl DownloadPlan {
    /// 进度条的分母。它就是计划里这些文件的字节数之和。
    fn total_bytes(&self) -> u64 {
        self.files.iter().map(|file| file.size).sum()
    }
}

/// 把一棵远端树摊平成下载计划。
async fn plan_download(
    session: &Arc<SftpSession>,
    remote_dir: &str,
    local_dir: &Path,
    ctx: &PumpCtx<'_>,
) -> Result<DownloadPlan> {
    let mut plan = DownloadPlan::default();
    plan.dirs.push(local_dir.to_path_buf());

    let mut pending =
        std::collections::VecDeque::from([(remote_dir.to_string(), local_dir.to_path_buf())]);

    while let Some((current_remote, current_local)) = pending.pop_front() {
        if ctx.cancel.is_cancelled() {
            bail!("{}", crate::sftp::CANCELED);
        }

        let entries = session.read_dir(&current_remote).await.map_err(|err| {
            remote(
                &t!("sftp_err.action_read_remote_dir", path => current_remote),
                err,
            )
        })?;

        let mut sorted_entries: Vec<_> = entries.into_iter().collect();
        sorted_entries.sort_by(|a, b| {
            let a_is_dir = a.file_type() == FileType::Dir;
            let b_is_dir = b.file_type() == FileType::Dir;
            (a_is_dir, a.file_name()).cmp(&(b_is_dir, b.file_name()))
        });

        for entry in sorted_entries {
            let name = entry.file_name();
            if name == "." || name == ".." {
                continue;
            }
            let child_remote = path::join(&current_remote, &name);
            let child_local = current_local.join(&name);
            let file_type = entry.file_type();
            let attrs = entry.metadata();

            match file_type {
                FileType::Dir => {
                    plan.dirs.push(child_local.clone());
                    pending.push_back((child_remote, child_local));
                }
                FileType::File => {
                    plan.files.push(DownloadFile {
                        remote: child_remote,
                        local: child_local,
                        size: attrs.size.unwrap_or(0),
                        mode: attrs.permissions,
                    });
                }
                FileType::Symlink => {
                    if let Ok(target_attrs) = session.metadata(&child_remote).await {
                        if target_attrs.file_type() == FileType::Dir {
                            log::warn!("跳过远端目录软链接：{child_remote}");
                        } else if target_attrs.file_type() == FileType::File {
                            plan.files.push(DownloadFile {
                                remote: child_remote,
                                local: child_local,
                                size: target_attrs.size.unwrap_or(0),
                                mode: target_attrs.permissions,
                            });
                        }
                    } else {
                        log::warn!("跳过失效远端软链接：{child_remote}");
                    }
                }
                _ => {}
            }
        }
    }

    Ok(plan)
}

/// 子项的展示名（本地路径相对下载根目录的相对路径，如 `pkg/a/one`）。
pub(crate) fn relative_local(file_local: &Path, local_root: &Path) -> String {
    let fallback = file_local
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let base = local_root.parent().unwrap_or(local_root);
    match file_local.strip_prefix(base) {
        Ok(rel) => rel.to_string_lossy().replace('\\', "/"),
        Err(_) => fallback,
    }
}

/// 一块一块地搬；进度按 [`PROGRESS_EMIT_INTERVAL`] 节流上报（收尾必补一次准确值），
/// 取消与暂停都在块与块之间生效。
///
/// 读写两端都是泛型：远端是 [`russh_sftp::client::fs::File`]，本地是
/// [`tokio::fs::File`]，两边都只要求 `AsyncRead`/`AsyncWrite`。
/// `agg` 是这一条传输的累计已搬字节（目录并发时多个文件共享同一份）：每搬一块
/// 就往里加，聚合进度报它的最新值，`total` 是整条传输的分母。
/// `child` 是目录上传里正在搬的那个子项（序号与它自己的大小）：聚合进度
/// 照旧报整棵树，子项进度只在这一份文件自己的范围内报。
pub(crate) async fn pump<R, W>(
    read: &mut R,
    write: &mut W,
    total: u64,
    agg: &AtomicU64,
    child: Option<(usize, u64)>,
    ctx: &PumpCtx<'_>,
) -> Result<u64>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut buffer = vec![0u8; CHUNK];
    let mut moved = 0u64;
    let mut last_emit = Instant::now();

    loop {
        // 暂停就停在块与块之间：一块是最小的停顿单位，字节不会断在半截。
        ctx.pause.wait(ctx.cancel).await;
        let Some(result) = ctx.cancel.run_until_cancelled(read.read(&mut buffer)).await else {
            bail!("{}", crate::sftp::CANCELED);
        };
        let read_len = result.with_context(|| t!("sftp_err.read_data").to_string())?;
        if read_len == 0 {
            break;
        }

        let Some(result) = ctx
            .cancel
            .run_until_cancelled(write.write_all(&buffer[..read_len]))
            .await
        else {
            bail!("{}", crate::sftp::CANCELED);
        };
        result.with_context(|| t!("sftp_err.write_data").to_string())?;

        moved += read_len as u64;
        agg.fetch_add(read_len as u64, Ordering::Relaxed);
        // 攒够时间才报一次：块一直在累加，这里只是给主线程的更新限个速。
        if last_emit.elapsed() >= PROGRESS_EMIT_INTERVAL {
            last_emit = Instant::now();
            emit_progress(ctx, total, agg, child, moved);
        }
    }

    // 收尾补发一次准确值：末块没到上报节奏就靠这里兜住，进度条才落得到 100%、
    // 子行才落得到自己那份大小。取消是 bail 出去的，走不到这里，正合适。
    emit_progress(ctx, total, agg, child, moved);
    Ok(moved)
}

/// 发一条聚合进度（整条传输）+ 对应子项进度（目录传输里这一份文件）。
/// 与 [`pump`] 里节流后的调用配对：一处发送，收尾与节流两处共用。
fn emit_progress(
    ctx: &PumpCtx<'_>,
    total: u64,
    agg: &AtomicU64,
    child: Option<(usize, u64)>,
    moved: u64,
) {
    let _ = ctx.progress.send(TransferEvent::Progress {
        id: ctx.id,
        transferred: agg.load(Ordering::Relaxed),
        total,
    });
    if let Some((index, size)) = child {
        let _ = ctx.progress.send(TransferEvent::ChildProgress {
            id: ctx.id,
            index,
            transferred: moved.min(size),
        });
    }
}

/// 子项的展示名：远端绝对路径剥掉目标目录后的相对路径（`pkg/a/one`），
/// 带着上传目录自己的名字，一行能看出它是树里的哪一个。
/// 树的走法保证了剥得掉；万一剥不掉，退回文件名本身。
pub(crate) fn relative_remote(remote: &str, remote_dir: &str) -> String {
    let name = path::file_name(remote).to_owned();
    match remote.strip_prefix(remote_dir) {
        Some(rest) if !rest.is_empty() => rest.trim_start_matches('/').to_owned(),
        _ => name,
    }
}

/// 用 `from` 顶掉 `to`：本地这边先删同名再改名（`rename` 在 Windows 上不覆盖）。
pub(crate) fn replace_with(from: &Path, to: &Path) -> Result<()> {
    if to.exists() {
        std::fs::remove_file(to)
            .with_context(|| t!("sftp_err.overwrite_local", path => to.display()).to_string())?;
    }
    std::fs::rename(from, to).with_context(|| {
        t!(
            "sftp_err.move_into_place",
            from => from.display(),
            to => to.display(),
        )
        .to_string()
    })
}

/// 本地临时名：`.` 开头，列目录时不挡道，中途死了也一眼看得出它是什么。
/// `id` 标识任务，多任务并发下载/上传同名文件时避免碰撞。
pub(crate) fn part_path(local: &Path, id: Option<u64>) -> PathBuf {
    let name = local
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "download".to_owned());
    let part_name = match id {
        Some(id) => format!(".{name}.{id}.part"),
        None => format!(".{name}.part"),
    };
    local.with_file_name(part_name)
}

pub(crate) fn part_path_str(remote: &str, id: Option<u64>) -> String {
    let name = path::file_name(remote);
    let directory = path::parent(remote);
    let part_name = match id {
        Some(id) => format!(".{name}.{id}.part"),
        None => format!(".{name}.part"),
    };
    match directory.as_str() {
        "" | "." => part_name,
        directory => path::join(directory, &part_name),
    }
}

/// 跨会话复制的临时落点：比 [`part_path_str`] 多一段随机数。id 是**每个面板**
/// 自己的传输序号，两个面板往同一台服务器的同一个目录复制同名文件时序号会撞
/// （都是各自的第一条任务），不带随机段两边就写进同一个 .part，互相覆盖。
fn copy_part_path(remote: &str, id: u64) -> String {
    let name = path::file_name(remote);
    let part_name = format!(".{name}.{id}.{:016x}.part", rand::random::<u64>());
    let directory = path::parent(remote);
    match directory.as_str() {
        "" | "." => part_name,
        directory => path::join(directory, &part_name),
    }
}

/// 把 `russh-sftp` 的错误说成一句人话：`{做什么}失败：{对端原话}`。
fn remote(action: &str, error: SftpError) -> anyhow::Error {
    let (message, hint) = match &error {
        // 对端在 Status 包里给的就是它自己的解释，别拿我们的猜测替换它。
        SftpError::Status(status) => (
            status.error_message.clone(),
            match status.status_code {
                StatusCode::NoSuchFile => t!("sftp_err.hint_no_such_file"),
                StatusCode::PermissionDenied => t!("sftp_err.hint_permission_denied"),
                StatusCode::OpUnsupported => t!("sftp_err.hint_unsupported"),
                StatusCode::ConnectionLost | StatusCode::NoConnection => {
                    t!("sftp_err.hint_connection_lost")
                }
                // 其余码（Failure、BadMessage…）服务器自己在 error_message 里讲了，
                // 不再追加转述 —— 这一层的口径是只报对端说过的话。
                _ => std::borrow::Cow::Borrowed(""),
            },
        ),
        other => (other.to_string(), std::borrow::Cow::Borrowed("")),
    };
    anyhow!(
        "{}",
        t!(
            "sftp_err.failed",
            action => action,
            message => message,
            hint => hint,
        )
    )
}

/// [`FileAttributes`] → 我们的一行。对端没给的字段一律留 `None`。
fn entry_of(name: &str, target: &str, attrs: &FileAttributes) -> FileEntry {
    FileEntry {
        name: name.to_owned().into(),
        path: target.to_owned().into(),
        kind: match attrs.file_type() {
            FileType::Dir => FileKind::Dir,
            FileType::File => FileKind::File,
            FileType::Symlink => FileKind::Symlink,
            FileType::Other => FileKind::Special,
        },
        size: attrs.size.unwrap_or(0),
        mode: attrs.permissions,
        uid: attrs.uid,
        owner: attrs.user.as_deref().map(Into::into),
        modified: attrs
            .mtime
            .map(|secs| SystemTime::UNIX_EPOCH + Duration::from_secs(secs as u64)),
    }
}

#[cfg(test)]
#[path = "tests/service/sftp_service.rs"]
mod tests;
