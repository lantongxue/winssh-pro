use std::sync::{Arc, Mutex};

use russh::keys::{Algorithm, HashAlg, PrivateKey};
use russh::server::{self, Auth, Msg as ServerMsg, Server as _};
use russh::{Channel, ChannelId, ChannelOpenFailure, Pty};
use tokio::net::{TcpListener, TcpStream};
use winssh_domain::host::{AuthMethod, Host, HostKind};
use winssh_domain::proxy::{HostProxy, ProxyMode};
use winssh_domain::trusted_host::{HostKeyInfo, TrustPolicy};

use super::*;

#[derive(Clone)]
struct TestSshd {
    expected_user: String,
    expected_password: String,
    allow_forward: bool,
    banner: String,
    forwarded_targets: Arc<Mutex<Vec<String>>>,
    shell_opened: Arc<Mutex<usize>>,
}

impl server::Server for TestSshd {
    type Handler = Self;

    fn new_client(&mut self, _: Option<std::net::SocketAddr>) -> Self {
        self.clone()
    }
}

impl server::Handler for TestSshd {
    type Error = russh::Error;

    async fn auth_password(
        &mut self,
        user: &str,
        password: &str,
    ) -> std::result::Result<Auth, Self::Error> {
        if user == self.expected_user && password == self.expected_password {
            Ok(Auth::Accept)
        } else {
            Ok(Auth::Reject {
                proceed_with_methods: None,
                partial_success: false,
            })
        }
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        channel: Channel<ServerMsg>,
        host_to_connect: &str,
        port_to_connect: u32,
        _: &str,
        _: u32,
        reply: server::ChannelOpenHandle,
        _: &mut server::Session,
    ) -> std::result::Result<(), Self::Error> {
        self.forwarded_targets
            .lock()
            .unwrap()
            .push(format!("{host_to_connect}:{port_to_connect}"));
        if !self.allow_forward {
            reply
                .reject(ChannelOpenFailure::AdministrativelyProhibited)
                .await;
            return Ok(());
        }
        match TcpStream::connect((host_to_connect, port_to_connect as u16)).await {
            Ok(mut target) => {
                reply.accept().await;
                tokio::spawn(async move {
                    let mut stream = channel.into_stream();
                    let _ = tokio::io::copy_bidirectional(&mut stream, &mut target).await;
                });
            }
            Err(_) => reply.reject(ChannelOpenFailure::ConnectFailed).await,
        }
        Ok(())
    }

    async fn channel_open_session(
        &mut self,
        _: Channel<ServerMsg>,
        reply: server::ChannelOpenHandle,
        _: &mut server::Session,
    ) -> std::result::Result<(), Self::Error> {
        reply.accept().await;
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _: &str,
        _: u32,
        _: u32,
        _: u32,
        _: u32,
        _: &[(Pty, u32)],
        session: &mut server::Session,
    ) -> std::result::Result<(), Self::Error> {
        session.channel_success(channel)?;
        Ok(())
    }

    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut server::Session,
    ) -> std::result::Result<(), Self::Error> {
        *self.shell_opened.lock().unwrap() += 1;
        session.channel_success(channel)?;
        if !self.banner.is_empty() {
            session.data(channel, self.banner.as_bytes().to_vec())?;
        }
        Ok(())
    }
}

struct StartedSshd {
    port: u16,
    fingerprint: String,
    forwarded_targets: Arc<Mutex<Vec<String>>>,
    shell_opened: Arc<Mutex<usize>>,
}

async fn spawn_sshd(
    user: &str,
    password: &str,
    allow_forward: bool,
    banner: &str,
) -> StartedSshd {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
    let fingerprint = key.public_key().fingerprint(HashAlg::Sha256).to_string();
    let config = Arc::new(server::Config {
        keys: vec![key],
        ..Default::default()
    });
    let forwarded_targets = Arc::new(Mutex::new(Vec::new()));
    let shell_opened = Arc::new(Mutex::new(0));
    let mut sshd = TestSshd {
        expected_user: user.to_owned(),
        expected_password: password.to_owned(),
        allow_forward,
        banner: banner.to_owned(),
        forwarded_targets: forwarded_targets.clone(),
        shell_opened: shell_opened.clone(),
    };
    tokio::spawn(async move {
        let _ = sshd.run_on_socket(config, &listener).await;
    });
    StartedSshd {
        port,
        fingerprint,
        forwarded_targets,
        shell_opened,
    }
}

fn ssh_host(id: &str, name: &str, port: u16, user: &str, password: &str) -> Host {
    Host {
        id: id.to_owned().into(),
        name: name.to_owned().into(),
        kind: HostKind::Ssh,
        user: user.to_owned().into(),
        hostname: "127.0.0.1".into(),
        port,
        platform: "Linux".into(),
        auth_method: AuthMethod::Password,
        password: password.to_owned().into(),
        key_content: String::new().into(),
        key_passphrase: String::new().into(),
        jump_host_id: None,
        monitor_intervals: Default::default(),
        forwards: Vec::new(),
        tags: Vec::new(),
        proxy: HostProxy {
            mode: ProxyMode::Disabled,
            ..Default::default()
        },
        vnc: Default::default(),
        rdp: Default::default(),
        serial: Default::default(),
        easytier: Default::default(),
        s3: Default::default(),
        ftp: Default::default(),
        webdav: Default::default(),
        sftp: Default::default(),
        terminal_scheme: String::new().into(),
        terminal_font_size: None,
        shell_integration: false,
        favorites: Vec::new(),
    }
}

/// 单级跳板机：client -> bastion -> target，跳板机收到 `direct-tcpip` 并把目标
/// SSH 会话和交互式 shell 完整打通。
#[test]
fn connect_through_single_jump_host_forwards_via_direct_tcpip() {
    winssh_db::runtime().block_on(async {
        let bastion_srv = spawn_sshd("jump-user", "jump-pass", true, "").await;
        let target_srv = spawn_sshd("app-user", "app-pass", false, "hello-from-target").await;

        let bastion = ssh_host("bastion", "Bastion", bastion_srv.port, "jump-user", "jump-pass");
        let target = ssh_host("target", "Target", target_srv.port, "app-user", "app-pass");

        let mut conn = SshConnection::connect_trusted_via(
            &target,
            WindowSize::new(80, 24, 640, 384),
            TrustPolicy::Skip,
            &[JumpHop {
                host: bastion,
                trust: TrustPolicy::Skip,
            }],
        )
        .await
        .expect("经跳板机应成功连上目标并打开 shell");

        // 验证目标 shell 真的能穿过跳板通道把字节送回客户端；
        // 收到横幅后，服务端必然已完成 `shell_request`。
        let mut got = Vec::new();
        while let Some(msg) = conn.channel.wait().await {
            if let russh::ChannelMsg::Data { data } = msg {
                got.extend_from_slice(&data);
                if got.starts_with(b"hello-from-target") {
                    break;
                }
            }
        }
        assert_eq!(String::from_utf8_lossy(&got), "hello-from-target");
        assert_eq!(
            *bastion_srv.forwarded_targets.lock().unwrap(),
            vec![format!("127.0.0.1:{}", target_srv.port)]
        );
        assert_eq!(*target_srv.shell_opened.lock().unwrap(), 1);
        let _ = conn.disconnect().await;
    });
}

/// 多级跳板机：client -> bastion1 -> bastion2 -> target，按从外到内顺序逐级转发。
#[test]
fn connect_through_multi_hop_jump_chain_traverses_hops_in_order() {
    winssh_db::runtime().block_on(async {
        let b1_srv = spawn_sshd("u1", "p1", true, "").await;
        let b2_srv = spawn_sshd("u2", "p2", true, "").await;
        let target_srv = spawn_sshd("u3", "p3", false, "").await;

        let b1 = ssh_host("b1", "Hop1", b1_srv.port, "u1", "p1");
        let b2 = ssh_host("b2", "Hop2", b2_srv.port, "u2", "p2");
        let target = ssh_host("t", "Target", target_srv.port, "u3", "p3");

        let session = SshConnection::connect_session_trusted_via(
            &target,
            TrustPolicy::Skip,
            &[
                JumpHop {
                    host: b1,
                    trust: TrustPolicy::Skip,
                },
                JumpHop {
                    host: b2,
                    trust: TrustPolicy::Skip,
                },
            ],
        )
        .await
        .expect("两级跳板串联应成功连上目标");

        assert_eq!(
            *b1_srv.forwarded_targets.lock().unwrap(),
            vec![format!("127.0.0.1:{}", b2_srv.port)]
        );
        assert_eq!(
            *b2_srv.forwarded_targets.lock().unwrap(),
            vec![format!("127.0.0.1:{}", target_srv.port)]
        );
        drop(session);
    });
}

/// 跳板机与目标均未信任时，先捕获跳板机指纹并中止（绝不发凭据、也不向目标发起转发）；
/// 信任跳板后再次拨号捕获目标指纹；两者都信任后成功连通。
#[test]
fn jump_host_trust_policy_captures_bastion_key_before_target() {
    winssh_db::runtime().block_on(async {
        let bastion_srv = spawn_sshd("jump", "jpw", true, "").await;
        let target_srv = spawn_sshd("app", "apw", false, "").await;

        let bastion = ssh_host("b", "Bastion", bastion_srv.port, "jump", "jpw");
        let target = ssh_host("t", "Target", target_srv.port, "app", "apw");

        // 1. 两者都未信任 -> 先截获跳板机指纹。
        let capture = Arc::new(Mutex::new(None::<HostKeyInfo>));
        let err = SshConnection::connect_session_trusted_via(
            &target,
            TrustPolicy::CaptureAndAbort {
                capture: capture.clone(),
            },
            &[JumpHop {
                host: bastion.clone(),
                trust: TrustPolicy::CaptureAndAbort {
                    capture: capture.clone(),
                },
            }],
        )
        .await;
        assert!(err.is_err());
        let info = capture.lock().unwrap().take().expect("应捕获跳板机公钥");
        assert_eq!(info.port, bastion_srv.port);
        assert_eq!(info.fingerprint, bastion_srv.fingerprint);
        assert!(
            bastion_srv.forwarded_targets.lock().unwrap().is_empty(),
            "跳板机未获信任前不得发起转发"
        );

        // 2. 跳板机已信任、目标未信任 -> 穿过跳板并捕获目标公钥。
        let capture = Arc::new(Mutex::new(None::<HostKeyInfo>));
        let err = SshConnection::connect_session_trusted_via(
            &target,
            TrustPolicy::CaptureAndAbort {
                capture: capture.clone(),
            },
            &[JumpHop {
                host: bastion.clone(),
                trust: TrustPolicy::Verify {
                    expected: bastion_srv.fingerprint.clone(),
                    capture: capture.clone(),
                },
            }],
        )
        .await;
        assert!(err.is_err());
        let info = capture.lock().unwrap().take().expect("应捕获目标公钥");
        assert_eq!(info.port, target_srv.port);
        assert_eq!(info.fingerprint, target_srv.fingerprint);

        // 3. 两者均按真实指纹 Verify -> 成功连通。
        let capture = Arc::new(Mutex::new(None::<HostKeyInfo>));
        let session = SshConnection::connect_session_trusted_via(
            &target,
            TrustPolicy::Verify {
                expected: target_srv.fingerprint.clone(),
                capture: capture.clone(),
            },
            &[JumpHop {
                host: bastion,
                trust: TrustPolicy::Verify {
                    expected: bastion_srv.fingerprint.clone(),
                    capture: capture.clone(),
                },
            }],
        )
        .await
        .expect("跳板机与目标指纹均匹配时应连上");
        assert!(capture.lock().unwrap().is_none());
        drop(session);
    });
}

/// 跳板机禁用 TCP 转发时，错误文案应明确指出跳板机名与目标地址。
#[test]
fn jump_host_forwarding_rejection_reports_clear_error() {
    winssh_db::runtime().block_on(async {
        let bastion_srv = spawn_sshd("jump", "jpw", false, "").await;
        let bastion = ssh_host("b", "GateBox", bastion_srv.port, "jump", "jpw");
        let target = ssh_host("t", "AppBox", 22999, "app", "apw");

        let error = match SshConnection::connect_session_trusted_via(
            &target,
            TrustPolicy::Skip,
            &[JumpHop {
                host: bastion,
                trust: TrustPolicy::Skip,
            }],
        )
        .await
        {
            Ok(_) => panic!("跳板机拒绝转发时不得成功"),
            Err(error) => format!("{error:#}"),
        };
        assert!(error.contains("GateBox"), "错误应包含跳板机名：{error}");
        assert!(error.contains("22999"), "错误应包含目标端口：{error}");
    });
}
