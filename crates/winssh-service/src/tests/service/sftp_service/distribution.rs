use super::*;
use russh_sftp::{
    protocol::{Attrs, File, Handle, Name, Status},
    server,
};
use std::{collections::HashMap, sync::Mutex as StdMutex};

const TARGET: &str = "/home/测试/app.yml";

// 通过真实的 SFTP 客户端和内存双工流跑完整的数据包往返。服务端只实现本功能需要的请求。
#[derive(Default, Clone)]
struct MemoryServer {
    files: Arc<StdMutex<HashMap<String, Vec<u8>>>>,
    reject_commit: bool,
    replace_on_close: bool,
}

impl MemoryServer {
    fn put(&self, path: &str, data: &[u8]) {
        self.files
            .lock()
            .unwrap()
            .insert(path.into(), data.to_vec());
    }

    async fn connect(&self) -> Arc<SftpSession> {
        let (local, remote) = tokio::io::duplex(65536);
        server::run(remote, self.clone()).await;
        Arc::new(SftpSession::new(local).await.unwrap())
    }
}

impl server::Handler for MemoryServer {
    type Error = StatusCode;

    fn unimplemented(&self) -> StatusCode {
        StatusCode::OpUnsupported
    }

    async fn open(
        &mut self,
        id: u32,
        filename: String,
        flags: OpenFlags,
        _: FileAttributes,
    ) -> Result<Handle, StatusCode> {
        assert!(flags.contains(OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE));
        assert_ne!(filename, TARGET, "写入须先落到独占临时文件");
        let mut files = self.files.lock().unwrap();
        if files.contains_key(&filename) {
            return Err(StatusCode::Failure);
        }
        files.insert(filename.clone(), Vec::new());
        Ok(Handle {
            id,
            handle: filename,
        })
    }

    async fn write(
        &mut self,
        _: u32,
        handle: String,
        offset: u64,
        data: Vec<u8>,
    ) -> Result<Status, StatusCode> {
        let mut files = self.files.lock().unwrap();
        let file = files.get_mut(&handle).ok_or(StatusCode::NoSuchFile)?;
        assert_eq!(offset, file.len() as u64);
        file.extend(data);
        Err(StatusCode::Ok)
    }

    async fn close(&mut self, _: u32, _: String) -> Result<Status, StatusCode> {
        if self.replace_on_close {
            self.put(TARGET, b"concurrent writer");
        }
        Err(StatusCode::Ok)
    }

    async fn realpath(&mut self, id: u32, path: String) -> Result<Name, StatusCode> {
        let name = if path == "." { "/home/测试" } else { &path };
        Ok(Name {
            id,
            files: vec![File::dummy(name)],
        })
    }

    async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, StatusCode> {
        if path != "/home/测试" {
            return Err(StatusCode::NoSuchFile);
        }
        Ok(Attrs {
            id,
            attrs: FileAttributes {
                permissions: Some(0o40755),
                ..FileAttributes::empty()
            },
        })
    }

    async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, StatusCode> {
        let files = self.files.lock().unwrap();
        let file = files.get(&path).ok_or(StatusCode::NoSuchFile)?;
        let mode = match path.as_str() {
            "/link" => 0o120777,
            "/dir" => 0o40755,
            _ => 0o100644,
        };
        Ok(Attrs {
            id,
            attrs: FileAttributes {
                size: Some(file.len() as u64),
                permissions: Some(mode),
                ..FileAttributes::empty()
            },
        })
    }

    async fn rename(&mut self, _: u32, from: String, to: String) -> Result<Status, StatusCode> {
        if self.reject_commit && to == TARGET {
            self.reject_commit = false;
            return Err(StatusCode::PermissionDenied);
        }
        let mut files = self.files.lock().unwrap();
        if files.contains_key(&to) {
            return Err(StatusCode::Failure);
        }
        let bytes = files.remove(&from).ok_or(StatusCode::NoSuchFile)?;
        files.insert(to, bytes);
        Err(StatusCode::Ok)
    }

    async fn remove(&mut self, _: u32, path: String) -> Result<Status, StatusCode> {
        self.files.lock().unwrap().remove(&path);
        Err(StatusCode::Ok)
    }
}

async fn preview(session: &Arc<SftpSession>) -> Destination {
    Destination {
        path: TARGET.into(),
        channel: Arc::downgrade(session),
        existing: inspect_target(session, TARGET).await.unwrap(),
    }
}

async fn transfer(
    session: &Arc<SftpSession>,
    confirmed: Option<&Destination>,
    cancel: CancellationToken,
) -> Result<DistributionOutcome> {
    let source =
        Source::load(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../locales/app.yml"))
            .await?;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let ctx = PumpCtx {
        id: 0,
        cancel: &cancel,
        pause: &Arc::new(PauseState::default()),
        progress: &tx,
    };
    let result =
        send_if_confirmed(session, &source, preview(session).await, confirmed, &ctx).await?;
    if matches!(result, DistributionOutcome::Uploaded) {
        let mut last = 0;
        while let Ok(TransferEvent::Progress { transferred, .. }) = rx.try_recv() {
            last = transferred;
        }
        assert_eq!(last, source.size);
    } else {
        assert!(rx.try_recv().is_err());
    }
    Ok(result)
}

#[test]
#[ignore = "测试用 sshd 需要绑定回环端口，受限沙箱会拒绝"]
fn two_sessions_preview_in_parallel_and_only_the_failed_upload_is_retried() {
    db::runtime().block_on(async {
        let local = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../locales/app.yml");
        let file = tokio::fs::read(&local).await.unwrap();
        let batch = FileDistributionService::new(local).await.unwrap();
        let a = MemoryServer::default();
        let b = MemoryServer {
            reject_commit: true,
            ..Default::default()
        };
        b.put(TARGET, b"keep me");
        // 连接句柄来自项目测试用的回环 sshd。两个 SFTP 子系统独立走内存流。
        let (handle, _) = crate::ssh::exec::fake::connect("", "", true).await;
        let connect = |session| SftpService {
            session,
            handle: handle.clone(),
            home: Default::default(),
            identity: None,
        };
        let first = connect(a.connect().await);
        let second = connect(b.connect().await);
        let run = |service: &SftpService, confirmed| {
            batch.run(
                std::future::ready(Ok(service.clone())),
                "~".to_owned(),
                confirmed,
                CancellationToken::new(),
                tokio::sync::mpsc::unbounded_channel().0,
            )
        };
        let (one, two) = tokio::join!(run(&first, None), run(&second, None));
        let DistributionOutcome::Preview(one) = one.unwrap() else {
            panic!("应返回预览")
        };
        let DistributionOutcome::Preview(two) = two.unwrap() else {
            panic!("应返回预览")
        };
        assert_eq!(one.path(), TARGET);
        assert!(!one.exists() && two.exists());
        assert_eq!(b.files.lock().unwrap()[TARGET], b"keep me");
        let (ok, failed) = tokio::join!(run(&first, Some(one)), run(&second, Some(two.clone())));
        assert!(matches!(ok.unwrap(), DistributionOutcome::Uploaded));
        assert!(failed.is_err());
        assert_eq!(a.files.lock().unwrap()[TARGET], file);
        assert_eq!(b.files.lock().unwrap()[TARGET], b"keep me");
        a.put(TARGET, b"edited after success");
        assert!(matches!(
            run(&second, Some(two)).await.unwrap(),
            DistributionOutcome::Uploaded
        ));
        assert_eq!(a.files.lock().unwrap()[TARGET], b"edited after success");
        assert_eq!(b.files.lock().unwrap()[TARGET], file);
    });
}

#[test]
fn preview_does_not_write_and_confirmation_transfers_the_entire_file() {
    db::runtime().block_on(async {
        let server = MemoryServer::default();
        let session = server.connect().await;
        let DistributionOutcome::Preview(target) =
            transfer(&session, None, CancellationToken::new())
                .await
                .unwrap()
        else {
            panic!("应先返回预览")
        };
        assert!(!target.exists());
        assert!(server.files.lock().unwrap().is_empty());
        let result = transfer(&session, Some(&target), CancellationToken::new())
            .await
            .unwrap();
        assert!(matches!(result, DistributionOutcome::Uploaded));
        let files = server.files.lock().unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(
            files[TARGET],
            include_bytes!("../../../../../../locales/app.yml").as_slice()
        );
    });
}

#[test]
fn confirmed_replacement_removes_the_backup() {
    db::runtime().block_on(async {
        let server = MemoryServer::default();
        server.put(TARGET, b"old");
        let session = server.connect().await;
        let target = preview(&session).await;
        assert!(target.exists());
        let result = transfer(&session, Some(&target), CancellationToken::new())
            .await
            .unwrap();
        assert!(matches!(result, DistributionOutcome::Uploaded));
        let files = server.files.lock().unwrap();
        assert_eq!(files.len(), 1);
        assert_ne!(files[TARGET], b"old");
    });
}

#[test]
fn a_reopened_sftp_channel_requires_new_confirmation_even_for_the_same_path() {
    db::runtime().block_on(async {
        let server = MemoryServer::default();
        let session = server.connect().await;
        let before = preview(&session).await;
        drop(session);
        let reopened = server.connect().await;
        let outcome = transfer(&reopened, Some(&before), CancellationToken::new())
            .await
            .unwrap();
        assert!(matches!(outcome, DistributionOutcome::Preview(_)));
        assert!(server.files.lock().unwrap().is_empty());
    });
}

#[test]
fn changed_destination_requires_new_confirmation_on_retry() {
    db::runtime().block_on(async {
        let server = MemoryServer::default();
        let session = server.connect().await;
        let before = preview(&session).await;
        server.put(TARGET, b"newcomer");
        let result = transfer(&session, Some(&before), CancellationToken::new())
            .await
            .unwrap();
        assert!(matches!(result, DistributionOutcome::Preview(target) if target.exists()));
        assert_eq!(server.files.lock().unwrap()[TARGET], b"newcomer");
    });
}

#[test]
fn changed_destination_during_upload_is_never_replaced() {
    db::runtime().block_on(async {
        let server = MemoryServer {
            replace_on_close: true,
            ..Default::default()
        };
        let session = server.connect().await;
        let before = preview(&session).await;
        assert!(
            transfer(&session, Some(&before), CancellationToken::new())
                .await
                .is_err()
        );
        assert_eq!(server.files.lock().unwrap()[TARGET], b"concurrent writer");
    });
}

#[test]
fn failed_commit_restores_the_original_file() {
    db::runtime().block_on(async {
        let server = MemoryServer {
            reject_commit: true,
            ..Default::default()
        };
        server.put(TARGET, b"old");
        let session = server.connect().await;
        let target = preview(&session).await;
        assert!(
            transfer(&session, Some(&target), CancellationToken::new())
                .await
                .is_err()
        );
        assert_eq!(server.files.lock().unwrap()[TARGET], b"old");
    });
}

#[test]
fn cancelled_transfer_never_opens_a_remote_file() {
    db::runtime().block_on(async {
        let server = MemoryServer::default();
        let session = server.connect().await;
        let target = preview(&session).await;
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert!(transfer(&session, Some(&target), cancel).await.is_err());
        assert!(server.files.lock().unwrap().is_empty());
    });
}

#[test]
fn symlinks_and_directories_are_ineligible_for_replacement() {
    db::runtime().block_on(async {
        let server = MemoryServer::default();
        let session = server.connect().await;
        for path in ["/link", "/dir"] {
            server.put(path, b"");
            assert!(inspect_target(&session, path).await.is_err());
        }
    });
}

#[test]
fn a_local_directory_is_rejected_before_connecting() {
    db::runtime().block_on(async {
        assert!(
            Source::load(env!("CARGO_MANIFEST_DIR").into())
                .await
                .is_err()
        );
    });
}

#[test]
fn previews_and_retries_share_four_slots_and_cancel_while_queued() {
    db::runtime().block_on(async {
        let local = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let batch = FileDistributionService::new(local).await.unwrap();
        let retry = batch.clone();
        let active = CancellationToken::new();
        let mut held = Vec::new();
        for _ in 0..4 {
            let permit = futures::poll!(Box::pin(batch.acquire_slot(&active)));
            let std::task::Poll::Ready(Ok(permit)) = permit else {
                panic!("应允许四台同时传输")
            };
            held.push(permit);
        }
        let cancelled = CancellationToken::new();
        let queued = retry.acquire_slot(&cancelled);
        tokio::pin!(queued);
        assert!(futures::poll!(&mut queued).is_pending());
        cancelled.cancel();
        assert_eq!(queued.await.unwrap_err().to_string(), CANCELED);
        held.pop();
        assert!(matches!(
            futures::poll!(Box::pin(retry.acquire_slot(&active))),
            std::task::Poll::Ready(Ok(_))
        ));
    });
}

#[test]
fn changed_local_file_is_rejected_before_staging() {
    db::runtime().block_on(async {
        let local = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let mut source = Source::load(local).await.unwrap();
        source.size += 1;
        let server = MemoryServer::default();
        let session = server.connect().await;
        let target = preview(&session).await;
        let ctx = PumpCtx {
            id: 0,
            cancel: &CancellationToken::new(),
            pause: &Arc::new(PauseState::default()),
            progress: &tokio::sync::mpsc::unbounded_channel().0,
        };
        assert!(
            send_if_confirmed(&session, &source, target.clone(), Some(&target), &ctx)
                .await
                .is_err()
        );
        assert!(server.files.lock().unwrap().is_empty());
    });
}
