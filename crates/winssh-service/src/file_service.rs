//! 面板眼里的一份"文件服务"：SFTP（SSH 子系统）、FTP / FTPS（suppaftp）或 S3（rust-s3）。
//!
//! 界面把"这台主机是哪一种"压扁成这一档枚举，把"调用什么方法"留成一行
//! `match` —— 两边的公开方法签名被刻意做成一样，所以这个枚举的每个方法
//! 就是一个分支：
//!
//! ```rust,ignore
//! match self.service.as_ref()? {
//!     FileService::Sftp(service) => service.list("/tmp").await,
//!     FileService::Ftp(service) => service.list("/tmp").await,
//! }
//! ```
//!
//! 走这条路而不是 trait：异步生命周期 + `Send` 界比一行 `match` 复杂得多，
//! 两边的赢面却是零 —— 调用方本来就只关心"能不能开 SFTP、能不能开 FTP"。
//!
//! [`TransferJob`] / [`TransferEvent`] / [`TransferHandle`] 三个类型两个
//! 后端共用 —— 传输调度那一组形状是一致的。

use anyhow::Result;

use crate::sftp::FileEntry;

use super::{
    FtpService, S3Service, SftpService, WebdavService, WslFileService,
    sftp_service::{TransferEvent, TransferHandle, TransferJob},
};
use tokio::sync::mpsc::UnboundedSender;

/// 一台主机 / 一条会话能为底部文件栏提供的同一份服务。
///
/// 前四档来自保存下来的主机（SFTP / FTP / S3 / WebDAV）；`Wsl` 不是主机，
/// 是 WSL 终端标签页自己带的那条共享通道 —— 面板不关心这个区别。
#[derive(Clone)]
pub enum FileService {
    Sftp(SftpService),
    Ftp(FtpService),
    S3(S3Service),
    Webdav(WebdavService),
    /// WSL 发行版：不是网络协议，走 `\\wsl.localhost` 共享（见
    /// [`WslFileService`]）。面板对它和 SFTP 一视同仁。
    Wsl(WslFileService),
}

/// 编辑器打开文件时先拿到的轻量元数据。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EditorFileMetadata {
    pub size: u64,
}

/// 大文件保存时的零起始行替换。字节内容不包含原文件的换行符，保存过程会沿用
/// 原文件对应行的 `LF` 或 `CRLF`。
pub type EditorLineReplacement = (u64, Vec<u8>);

impl FileService {
    /// 面板在徽标上要标注协议名（"SFTP" / "FTP" / "FTPS" / "WSL"），从这一档取。
    pub fn label(&self) -> &'static str {
        match self {
            Self::Sftp(_) => "SFTP",
            Self::Ftp(service) => service.label(),
            Self::S3(_) => "S3",
            Self::Webdav(service) => service.label(),
            Self::Wsl(_) => "WSL",
        }
    }

    /// 远端家目录。SFTP 会来真的查一次；FTP 答登录时 `PWD` 问出来的那一个。
    pub async fn home(&self) -> Result<String> {
        match self {
            Self::Sftp(service) => service.home().await,
            Self::Ftp(service) => service.home().await,
            Self::S3(service) => service.home().await,
            Self::Webdav(service) => service.home().await,
            Self::Wsl(service) => service.home().await,
        }
    }

    /// 把面板上敲的那一格路径变成一个绝对路径。
    pub async fn resolve(&self, raw: &str) -> String {
        match self {
            Self::Sftp(service) => service.resolve(raw).await,
            Self::Ftp(service) => service.resolve(raw).await,
            Self::S3(service) => service.resolve(raw).await,
            Self::Webdav(service) => service.resolve(raw).await,
            Self::Wsl(service) => service.resolve(raw).await,
        }
    }

    /// 解析并校验候选目录是否真实存在且为目录（供终端智能拖入定位远端当前目录）。
    pub async fn resolve_existing_dir(&self, raw: &str) -> Option<String> {
        match self {
            Self::Sftp(service) => service.resolve_existing_dir(raw).await,
            Self::Wsl(service) => service.resolve_existing_dir(raw).await,
            Self::Ftp(_) | Self::S3(_) | Self::Webdav(_) => None,
        }
    }

    /// 列一个目录。
    pub async fn list(&self, dir: &str) -> Result<Vec<FileEntry>> {
        match self {
            Self::Sftp(service) => service.list(dir).await,
            Self::Ftp(service) => service.list(dir).await,
            Self::S3(service) => service.list(dir).await,
            Self::Webdav(service) => service.list(dir).await,
            Self::Wsl(service) => service.list(dir).await,
        }
    }

    /// 新建目录。
    pub async fn create_dir(&self, target: &str) -> Result<()> {
        match self {
            Self::Sftp(service) => service.create_dir(target).await,
            Self::Ftp(service) => service.create_dir(target).await,
            Self::S3(service) => service.create_dir(target).await,
            Self::Webdav(service) => service.create_dir(target).await,
            Self::Wsl(service) => service.create_dir(target).await,
        }
    }

    /// 新建空文件，已存在就报错。
    pub async fn create_file(&self, target: &str) -> Result<()> {
        match self {
            Self::Sftp(service) => service.create_file(target).await,
            Self::Ftp(service) => service.create_file(target).await,
            Self::S3(service) => service.create_file(target).await,
            Self::Webdav(service) => service.create_file(target).await,
            Self::Wsl(service) => service.create_file(target).await,
        }
    }

    /// 删一个条目（目录走递归）。
    pub async fn remove(&self, entry: &FileEntry) -> Result<()> {
        match self {
            Self::Sftp(service) => service.remove(entry).await,
            Self::Ftp(service) => service.remove(entry).await,
            Self::S3(service) => service.remove(entry).await,
            Self::Webdav(service) => service.remove(entry).await,
            Self::Wsl(service) => service.remove(entry).await,
        }
    }

    /// 重命名（不顶替同名目标）。
    pub async fn rename(&self, from: &str, to: &str) -> Result<()> {
        match self {
            Self::Sftp(service) => service.rename(from, to).await,
            Self::Ftp(service) => service.rename(from, to).await,
            Self::S3(service) => service.rename(from, to).await,
            Self::Webdav(service) => service.rename(from, to).await,
            Self::Wsl(service) => service.rename(from, to).await,
        }
    }

    /// 改权限位。FTP 走 `SITE CHMOD`，服务器不认时那一头报"不支持"；
    /// S3 与 WebDAV 都没有权限位可改。
    pub async fn set_mode(&self, target: &str, octal: u32) -> Result<()> {
        match self {
            Self::Sftp(service) => service.set_mode(target, octal).await,
            Self::Ftp(service) => service.set_mode(target, octal).await,
            Self::S3(service) => service.set_mode(target, octal).await,
            Self::Webdav(service) => service.set_mode(target, octal).await,
            Self::Wsl(service) => service.set_mode(target, octal).await,
        }
    }

    /// 读远端文件的原始字节交给编辑器。文本编码是编辑器那一层的事，这一档
    /// 只搬字节 —— 编辑器按用户选中的编码自己解。
    pub async fn read_bytes(&self, target: &str) -> Result<Vec<u8>> {
        match self {
            Self::Sftp(service) => service.read_bytes(target).await,
            Self::Ftp(service) => service.read_bytes(target).await,
            Self::S3(service) => service.read_bytes(target).await,
            Self::Webdav(service) => service.read_bytes(target).await,
            Self::Wsl(service) => service.read_bytes(target).await,
        }
    }

    /// 返回文件大小，不读取正文。
    pub async fn metadata(&self, target: &str) -> Result<EditorFileMetadata> {
        let size = match self {
            Self::Sftp(service) => service.file_len(target).await?,
            Self::Ftp(service) => service.file_len(target).await?,
            Self::S3(service) => service.file_len(target).await?,
            Self::Webdav(service) => service.file_len(target).await?,
            Self::Wsl(service) => service.file_len(target).await?,
        };
        Ok(EditorFileMetadata { size })
    }

    /// 按字节范围读取正文，不把范围外的内容带回内存。
    pub async fn read_range(&self, target: &str, offset: u64, length: usize) -> Result<Vec<u8>> {
        match self {
            Self::Sftp(service) => service.read_range(target, offset, length).await,
            Self::Ftp(service) => service.read_range(target, offset, length).await,
            Self::S3(service) => service.read_range(target, offset, length).await,
            Self::Webdav(service) => service.read_range(target, offset, length).await,
            Self::Wsl(service) => service.read_range(target, offset, length).await,
        }
    }

    /// 以流式方式重建文件并替换指定行，避免把原文件装进一个大缓冲区。
    pub async fn rewrite_lines(
        &self,
        target: &str,
        replacements: Vec<EditorLineReplacement>,
    ) -> Result<()> {
        match self {
            Self::Sftp(service) => service.rewrite_lines(target, replacements).await,
            Self::Ftp(service) => service.rewrite_lines(target, replacements).await,
            Self::S3(service) => service.rewrite_lines(target, replacements).await,
            Self::Webdav(service) => service.rewrite_lines(target, replacements).await,
            Self::Wsl(service) => service.rewrite_lines(target, replacements).await,
        }
    }

    /// 整篇覆盖写回已经按目标编码编好的字节。
    pub async fn write_bytes(&self, target: &str, bytes: Vec<u8>) -> Result<()> {
        match self {
            Self::Sftp(service) => service.write_bytes(target, bytes).await,
            Self::Ftp(service) => service.write_bytes(target, bytes).await,
            Self::S3(service) => service.write_bytes(target, bytes).await,
            Self::Webdav(service) => service.write_bytes(target, bytes).await,
            Self::Wsl(service) => service.write_bytes(target, bytes).await,
        }
    }

    /// 派一个下载到本地的任务。
    pub fn spawn_download(
        &self,
        job: TransferJob,
        progress: UnboundedSender<TransferEvent>,
    ) -> TransferHandle {
        match self {
            Self::Sftp(service) => service.spawn_download(job, progress),
            Self::Ftp(service) => service.spawn_download(job, progress),
            Self::S3(service) => service.spawn_download(job, progress),
            Self::Webdav(service) => service.spawn_download(job, progress),
            Self::Wsl(service) => service.spawn_download(job, progress),
        }
    }

    /// 派一个上传（本地文件或目录树）到远端的任务。
    pub fn spawn_upload(
        &self,
        job: TransferJob,
        progress: UnboundedSender<TransferEvent>,
    ) -> TransferHandle {
        match self {
            Self::Sftp(service) => service.spawn_upload(job, progress),
            Self::Ftp(service) => service.spawn_upload(job, progress),
            Self::S3(service) => service.spawn_upload(job, progress),
            Self::Webdav(service) => service.spawn_upload(job, progress),
            Self::Wsl(service) => service.spawn_upload(job, progress),
        }
    }
}

/// 内置文本编辑器读写文件用的通道：远端文件服务（SFTP / FTP / S3 / WebDAV / WSL）
/// 或本机文件系统（本地 Shell 终端里 Ctrl/Cmd 点击路径打开时走这一档）。
///
/// 刻意不把 `Local` 塞进 [`FileService`]：`FileService` 面向 SFTP 面板的远端列，
/// 带着列目录、上传下载等十余个远端操作；编辑器只需要读写字节这两条。
#[derive(Clone)]
pub enum EditorFileService {
    Remote(FileService),
    Local,
}

impl From<FileService> for EditorFileService {
    fn from(service: FileService) -> Self {
        Self::Remote(service)
    }
}

impl EditorFileService {
    /// 读目标文件的原始字节交给编辑器（远端或本机均遵守 2 MiB 上限并拒绝目录）。
    pub async fn read_bytes(&self, target: &str) -> Result<Vec<u8>> {
        match self {
            Self::Remote(service) => service.read_bytes(target).await,
            Self::Local => {
                super::LocalFileService::read_bytes(
                    std::path::PathBuf::from(target),
                    super::sftp_service::MAX_TEXT_BYTES,
                )
                .await
            }
        }
    }

    /// 返回文件大小，不读取正文。
    pub async fn metadata(&self, target: &str) -> Result<EditorFileMetadata> {
        match self {
            Self::Remote(service) => service.metadata(target).await,
            Self::Local => Ok(EditorFileMetadata {
                size: super::LocalFileService::file_len(std::path::PathBuf::from(target)).await?,
            }),
        }
    }

    /// 按字节范围读取正文。
    pub async fn read_range(&self, target: &str, offset: u64, length: usize) -> Result<Vec<u8>> {
        match self {
            Self::Remote(service) => service.read_range(target, offset, length).await,
            Self::Local => {
                super::LocalFileService::read_range(std::path::PathBuf::from(target), offset, length)
                    .await
            }
        }
    }

    /// 以流式方式重建文件并替换指定行。
    pub async fn rewrite_lines(
        &self,
        target: &str,
        replacements: Vec<EditorLineReplacement>,
    ) -> Result<()> {
        match self {
            Self::Remote(service) => service.rewrite_lines(target, replacements).await,
            Self::Local => {
                super::LocalFileService::rewrite_lines(std::path::PathBuf::from(target), replacements)
                    .await
            }
        }
    }

    /// 整篇覆盖写回已经按目标编码编好的字节。
    pub async fn write_bytes(&self, target: &str, bytes: Vec<u8>) -> Result<()> {
        match self {
            Self::Remote(service) => service.write_bytes(target, bytes).await,
            Self::Local => {
                super::LocalFileService::write_bytes(std::path::PathBuf::from(target), bytes).await
            }
        }
    }
}
