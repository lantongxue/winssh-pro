//! 单文件分发。按需借用当前会话组成员的 SFTP 通道，预览和分发必须走同一条通道。
//! 用户确认前不写入，重连、提权、路径或文件状态变化都会使原来的确认失效。

use std::{
    fs::Metadata,
    path::PathBuf,
    sync::{Arc, Weak},
    time::SystemTime,
};

use anyhow::{Context as _, Result, bail, ensure};
use russh_sftp::protocol::OpenFlags;
use rust_i18n::t;
use tokio::sync::{Semaphore, SemaphorePermit};
use tokio_util::sync::CancellationToken;

use super::{
    AtomicU64, FileAttributes, FileType, PauseState, PumpCtx, SftpError, SftpService, SftpSession,
    StatusCode, TempFileGuard, TokioFile, TransferEvent, UnboundedSender, copy_part_path, path,
    pump, remote,
};
use crate::{db, sftp::CANCELED};

const CONCURRENCY: usize = 4;

#[derive(Clone)]
pub struct FileDistributionService {
    source: Arc<Source>,
    slots: Arc<Semaphore>,
}

struct Source {
    local: PathBuf,
    name: String,
    size: u64,
    modified: Option<SystemTime>,
}

impl Source {
    async fn load(local: PathBuf) -> Result<Self> {
        let meta = tokio::fs::metadata(&local)
            .await
            .with_context(|| t!("sftp_err.read_local_meta", path => local.display()).to_string())?;
        let name = local
            .file_name()
            .and_then(|name| name.to_str())
            .with_context(|| {
                t!("sftp_err.filename_not_utf8", path => local.display()).to_string()
            })?;
        ensure!(
            meta.is_file() && !name.contains(['\\', '\0']) && !name.chars().any(char::is_control),
            "{}",
            t!("distribution.single_file")
        );
        Ok(Self {
            name: name.to_owned(),
            local,
            size: meta.len(),
            modified: meta.modified().ok(),
        })
    }

    fn check(&self, meta: Metadata) -> Result<()> {
        ensure!(
            meta.is_file() && meta.len() == self.size && meta.modified().ok() == self.modified,
            "{}",
            t!("distribution.source_changed")
        );
        Ok(())
    }
}

/// 只由实际探测生成。将这份预览带回服务层才表示确认写入这个落点。
#[derive(Clone, Debug)]
pub struct Destination {
    path: String,
    // 不保活已经断开的通道。即使重连后同名文件属性相同，也必须重新预览。
    channel: Weak<SftpSession>,
    existing: Option<FileStamp>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    size: Option<u64>,
    mtime: Option<u32>,
    mode: Option<u32>,
}

impl PartialEq for Destination {
    fn eq(&self, other: &Self) -> bool {
        self.channel.ptr_eq(&other.channel)
            && self.path == other.path
            && self.existing == other.existing
    }
}

impl Destination {
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn for_test(path: &str, exists: bool) -> Self {
        Self {
            path: path.into(),
            channel: Weak::new(),
            existing: exists.then_some(FileStamp {
                size: Some(32),
                mtime: Some(1),
                mode: Some(0o100644),
            }),
        }
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn exists(&self) -> bool {
        self.existing.is_some()
    }
}

pub enum DistributionOutcome {
    Preview(Destination),
    Uploaded,
}

impl FileDistributionService {
    pub async fn new(local: PathBuf) -> Result<Self> {
        let source = db::run(Source::load(local)).await?;
        Ok(Self {
            source: Arc::new(source),
            slots: Arc::new(Semaphore::new(CONCURRENCY)),
        })
    }

    pub fn size(&self) -> u64 {
        self.source.size
    }

    pub fn name(&self) -> &str {
        &self.source.name
    }

    async fn acquire_slot(&self, cancel: &CancellationToken) -> Result<SemaphorePermit<'_>> {
        match cancel.run_until_cancelled(self.slots.acquire()).await {
            Some(permit) => Ok(permit?),
            None => bail!(CANCELED),
        }
    }

    /// 拿到并发名额后才向宿主要通道，预览、传输、重试共用上限。
    /// 通道由宿主在自己的执行器上取得，网络和本地文件 I/O 在应用 runtime 上跑。
    pub async fn run(
        &self,
        channel: impl Future<Output = Result<SftpService>>,
        directory: String,
        confirmed: Option<Destination>,
        cancel: CancellationToken,
        progress: UnboundedSender<TransferEvent>,
    ) -> Result<DistributionOutcome> {
        let _permit = self.acquire_slot(&cancel).await?;
        ensure!(!cancel.is_cancelled(), CANCELED);
        let service = match cancel.run_until_cancelled(channel).await {
            Some(service) => service?,
            None => bail!(CANCELED),
        };
        let source = self.source.clone();
        db::run(async move {
            let preview = async {
                let dir = target_directory(&service, directory.trim()).await?;
                let path = path::join(&dir, &source.name);
                let existing = inspect_target(&service.session, &path).await?;
                Ok::<_, anyhow::Error>(Destination {
                    path,
                    channel: Arc::downgrade(&service.session),
                    existing,
                })
            };
            let Some(destination) = cancel.run_until_cancelled(preview).await else {
                bail!(CANCELED);
            };
            let ctx = PumpCtx {
                id: 0,
                cancel: &cancel,
                pause: &Arc::new(PauseState::default()),
                progress: &progress,
            };
            send_if_confirmed(
                &service.session,
                &source,
                destination?,
                confirmed.as_ref(),
                &ctx,
            )
            .await
        })
        .await
    }
}

async fn target_directory(service: &SftpService, raw: &str) -> Result<String> {
    ensure!(
        !raw.is_empty() && !raw.chars().any(char::is_control),
        "{}",
        t!("remote_copy.path_required")
    );
    let directory =
        if crate::terminal::cwd::is_plausible_dir_path(raw) && !raw.starts_with(['/', '~']) {
            format!("/{}", raw.replace('\\', "/"))
        } else if raw.starts_with('/') {
            raw.to_owned()
        } else {
            let home = service.home().await?;
            if raw == "~" || raw.starts_with("~/") {
                path::expand_tilde(raw, Some(&home))
            } else {
                path::join(&home, raw)
            }
        };
    let dir = service.resolve(&directory).await;
    match service.is_dir(&dir).await? {
        Some(true) => Ok(dir),
        Some(false) => bail!("{}", t!("remote_copy.not_a_dir", path => dir)),
        None => bail!("{}", t!("remote_copy.dir_missing", path => dir)),
    }
}

/// lstat 能区分悬空链接与空闲文件名。无权限也必须作为该机失败展示。
async fn inspect_target(session: &SftpSession, target: &str) -> Result<Option<FileStamp>> {
    match session.symlink_metadata(target).await {
        Ok(attrs) if attrs.file_type() == FileType::File => Ok(Some(FileStamp {
            size: attrs.size,
            mtime: attrs.mtime,
            mode: attrs.permissions,
        })),
        Ok(_) => bail!("{}", t!("distribution.not_file", path => target)),
        Err(SftpError::Status(status)) if status.status_code == StatusCode::NoSuchFile => Ok(None),
        Err(error) => Err(remote(
            &t!("sftp_err.action_stat_remote", path => target),
            error,
        )),
    }
}

async fn send_if_confirmed(
    session: &Arc<SftpSession>,
    source: &Source,
    destination: Destination,
    confirmed: Option<&Destination>,
    ctx: &PumpCtx<'_>,
) -> Result<DistributionOutcome> {
    // 重试期间文件可能已经由另一个任务写入。此时把新预览交回用户决定。
    if confirmed != Some(&destination) {
        return Ok(DistributionOutcome::Preview(destination));
    }
    ensure!(!ctx.cancel.is_cancelled(), CANCELED);
    let mut reader = TokioFile::open(&source.local).await.with_context(|| {
        t!("sftp_err.open_local_file", path => source.local.display()).to_string()
    })?;
    source.check(reader.metadata().await?)?;
    let target = destination.path();
    let temp = copy_part_path(target, ctx.id);
    let attrs = FileAttributes {
        permissions: destination
            .existing
            .and_then(|file| file.mode)
            .map(|mode| mode & 0o777),
        ..FileAttributes::empty()
    };
    let mut writer = session
        .open_with_flags_and_attributes(
            &temp,
            OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE,
            attrs,
        )
        .await
        .map_err(|error| {
            remote(
                &t!("sftp_err.action_create_remote_temp", path => temp),
                error,
            )
        })?;
    let mut guard = TempFileGuard {
        session: session.clone(),
        path: temp,
        armed: true,
    };
    let moved = pump(
        &mut reader,
        &mut writer,
        source.size,
        &AtomicU64::new(0),
        None,
        ctx,
    )
    .await;
    let closed = writer.close().await;
    ensure!(
        moved? == source.size,
        "{}",
        t!("distribution.source_changed")
    );
    closed.with_context(|| t!("sftp_err.write_data").to_string())?;
    source.check(reader.metadata().await?)?;
    ensure!(
        inspect_target(session, target).await? == destination.existing,
        "{}",
        t!("distribution.target_changed")
    );
    ensure!(!ctx.cancel.is_cancelled(), CANCELED);
    // 开始提交后把改名或回滚走完，取消不能把原件留在备份名下。
    install(session, &guard.path, &destination).await?;
    guard.armed = false;
    Ok(DistributionOutcome::Uploaded)
}

/// SFTP v3 的普通 rename 要求落点不存在。新建文件绝不走删目标再重命名的兜底。
/// 已确认覆盖时先临时移开旧文件，第二步失败就恢复原名。
async fn install(session: &SftpSession, temp: &str, destination: &Destination) -> Result<()> {
    let target = destination.path();
    let action = t!("sftp_err.action_finalize_remote", path => target);
    if !destination.exists() {
        return session
            .rename(temp, target)
            .await
            .map_err(|err| remote(&action, err));
    }
    let backup = copy_part_path(target, 1);
    session
        .rename(target, &backup)
        .await
        .map_err(|err| remote(&action, err))?;
    // 旧文件可能在最后一次检查到改名之间被替换，核对移开的那一份再提交。
    let commit = async {
        ensure!(
            inspect_target(session, &backup).await? == destination.existing,
            "{}",
            t!("distribution.target_changed")
        );
        session
            .rename(temp, target)
            .await
            .map_err(|err| remote(&action, err))
    }
    .await;
    if let Err(err) = commit {
        if session.rename(&backup, target).await.is_err() {
            bail!("{}", t!("distribution.restore_failed", path => backup));
        }
        return Err(err);
    }
    if let Err(error) = session.remove_file(&backup).await {
        log::warn!("分发完成后未能删除旧文件 {backup}: {error}");
    }
    Ok(())
}

#[cfg(test)]
#[path = "../tests/service/sftp_service/distribution.rs"]
mod tests;
