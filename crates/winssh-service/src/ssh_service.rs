//! SSH 连接服务：UI 层打开会话的唯一入口。
//!
//! 按 AGENTS.md 的分层规矩，界面不直接依赖 `russh`，只通过这里拿连接。
//! 数据（`Host`）来自 `HostService`，连接与认证由 `crate::ssh` 完成，
//! 会话状态（`HostStatus` / `SessionTelemetry`）后续会由此处回填。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use anyhow::Result;

use crate::{
    HostService, TrustedHostService,
    credential::KeyAlgorithm,
    host::Host,
    ssh::{
        GeneratedKey, JumpHop, KeyFacts, SshConnection, SshSession, WindowSize, decode_private_key,
        generate_key, inspect_private_key,
        tmux::{self, SessionList},
    },
    trusted_host::{HostKeyInfo, KeyCapture, TrustPolicy},
};

/// 一次带跳板链的建连信任规划：跳板链里的每一跳与目标主机共用同一个 [`KeyCapture`] 槽位。
///
/// 无论哪一跳（跳板机还是最终目标）首次未信任或密钥变更，都会把该节点自己的
/// [`HostKeyInfo`] 写进 `capture` 并立刻中止握手 —— 凭据绝不发往未信任的对端。
pub struct DialTrustPlan {
    pub jumps: Vec<JumpHop>,
    pub target: TrustPolicy,
    pub capture: KeyCapture,
    /// 本次连接经过的全部 `(hostname, port)`（含跳板与目标），建连成功后一并刷新 `last_seen`。
    pub endpoints: Vec<(String, u16)>,
}

/// SSH 连接的业务入口。无状态，廉价克隆。
#[derive(Clone, Default, Debug)]
pub struct SshService;

impl SshService {
    pub fn new() -> Self {
        Self
    }

    /// 按 [`Host`] 建立一条已认证的交互式 Shell 通道。
    ///
    /// 失败时把对端的提示原样带回，调用方（[`crate::ui::panels::TerminalPanel`]）
    /// 决定是弹通知还是在终端里展示错误。
    ///
    /// `russh` 基于 `tokio`，必须在 `tokio` 的 reactor 上执行；界面侧的
    /// `gpui` executor 没有 reactor，直接 `await` 会 panic（`there is no
    /// reactor running`）。因此这里经由 [`crate::db::run`] 派到应用级
    /// `tokio` runtime 上，`await` 到的仍是普通 future，GPUI 侧可直接等。
    #[allow(dead_code)]
    pub async fn connect(&self, host: &Host, window: WindowSize) -> Result<SshConnection> {
        let host = host.clone();
        crate::db::run(async move { SshConnection::connect(&host, window).await }).await
    }

    /// 建一条带主机密钥信任检查的连接。
    ///
    /// `trust` 决定握手时 `check_server_key` 的处置，见 [`TrustPolicy`]。
    /// 典型用法：首次连接传 `CaptureAndAbort`，已有记录传 `Verify`，两者都带
    /// `capture` 槽位；失败后检查槽位，有值就展示确认框 —— 首次是"是否信任"，
    /// 密钥变更（`Verify` 失配）是"替换还是拒绝"。
    #[allow(dead_code)]
    pub async fn connect_trusted(
        &self,
        host: &Host,
        window: WindowSize,
        trust: TrustPolicy,
    ) -> Result<SshConnection> {
        self.connect_trusted_via(host, window, trust, Vec::new())
            .await
    }

    /// 经由跳板链（`jumps`，从外到内排列）建一条带主机密钥信任检查的交互式 Shell 连接。
    pub async fn connect_trusted_via(
        &self,
        host: &Host,
        window: WindowSize,
        trust: TrustPolicy,
        jumps: Vec<JumpHop>,
    ) -> Result<SshConnection> {
        let host = host.clone();
        crate::db::run(async move {
            SshConnection::connect_trusted_via(&host, window, trust, &jumps).await
        })
        .await
    }

    /// 拨号 + 认证之后就停手，把已认证的会话凭据交出来。
    ///
    /// 独立 SFTP（[`crate::host::HostKind::Sftp`]）走这条路：那台服务器上根本没有
    /// shell 可开，面板要的只是能在上面开子系统通道的那条连接（见
    /// [`crate::ssh::SshConnection::connect_session_trusted`]）。
    #[allow(dead_code)]
    pub async fn connect_session_trusted(
        &self,
        host: &Host,
        trust: TrustPolicy,
    ) -> Result<SshSession> {
        self.connect_session_trusted_via(host, trust, Vec::new())
            .await
    }

    /// 经由跳板链（`jumps`，从外到内排列）拨号并认证，不开交互式 Shell。
    pub async fn connect_session_trusted_via(
        &self,
        host: &Host,
        trust: TrustPolicy,
        jumps: Vec<JumpHop>,
    ) -> Result<SshSession> {
        let host = host.clone();
        crate::db::run(async move {
            SshConnection::connect_session_trusted_via(&host, trust, &jumps).await
        })
        .await
    }

    /// 为一次交互式连接（终端 / 独立 SFTP）解析跳板链并为链上每一跳与目标配好信任策略。
    ///
    /// - `trust_once`：本次拨号流程里用户选了"仅本次信任"的 `(hostname, port)`。
    /// - `confirmed_fingerprints`：本次拨号流程里用户刚确认保存/替换的 `(hostname, port) -> fingerprint`；
    ///   重试时用不挂回调槽的 `Verify`，既防止同一跳反复弹窗死循环，也避免落库异常时卡死。
    pub async fn prepare_dial_trust(
        &self,
        host: &Host,
        trust_once: &HashSet<(String, u16)>,
        confirmed_fingerprints: &HashMap<(String, u16), String>,
    ) -> Result<DialTrustPlan> {
        self.prepare_dial_trust_with(
            host,
            &HostService::open(),
            &TrustedHostService::open(),
            trust_once,
            confirmed_fingerprints,
        )
        .await
    }

    /// 同 [`Self::prepare_dial_trust`]，但允许调用方注入服务实例（供单测在内存库上跑）。
    pub async fn prepare_dial_trust_with(
        &self,
        host: &Host,
        hosts: &HostService,
        trusted: &TrustedHostService,
        trust_once: &HashSet<(String, u16)>,
        confirmed_fingerprints: &HashMap<(String, u16), String>,
    ) -> Result<DialTrustPlan> {
        let jump_hosts = hosts.resolve_jump_chain(host).await?;
        let capture: KeyCapture = Arc::new(Mutex::new(None::<HostKeyInfo>));
        let mut jumps = Vec::with_capacity(jump_hosts.len());
        let mut endpoints = Vec::with_capacity(jump_hosts.len() + 1);

        for hop in jump_hosts {
            let key = (hop.hostname.to_string(), hop.port);
            let policy = policy_for_endpoint(
                &key,
                trusted,
                trust_once,
                confirmed_fingerprints,
                &capture,
            )
            .await;
            endpoints.push(key);
            jumps.push(JumpHop {
                host: hop,
                trust: policy,
            });
        }

        let target_key = (host.hostname.to_string(), host.port);
        let target = policy_for_endpoint(
            &target_key,
            trusted,
            trust_once,
            confirmed_fingerprints,
            &capture,
        )
        .await;
        endpoints.push(target_key);

        Ok(DialTrustPlan {
            jumps,
            target,
            capture,
            endpoints,
        })
    }

    /// 为一次非交互式连接（右键 tmux 会话菜单等）解析跳板链并校验链上所有节点均已信任。
    ///
    /// 任一跳板机或目标尚未在信任库建档时返回 `Ok(None)`，由调用方提示用户先走正常
    /// 终端连接确认指纹；跳板配置有误（缺失、成环、非 SSH）仍返回 `Err`。
    pub async fn prepare_verified_dial_trust(&self, host: &Host) -> Result<Option<DialTrustPlan>> {
        self.prepare_verified_dial_trust_with(
            host,
            &HostService::open(),
            &TrustedHostService::open(),
        )
        .await
    }

    /// 同 [`Self::prepare_verified_dial_trust`]，但允许注入服务实例供测试使用。
    pub async fn prepare_verified_dial_trust_with(
        &self,
        host: &Host,
        hosts: &HostService,
        trusted: &TrustedHostService,
    ) -> Result<Option<DialTrustPlan>> {
        let jump_hosts = hosts.resolve_jump_chain(host).await?;
        let capture: KeyCapture = Arc::new(Mutex::new(None::<HostKeyInfo>));
        let mut jumps = Vec::with_capacity(jump_hosts.len());
        let mut endpoints = Vec::with_capacity(jump_hosts.len() + 1);

        for hop in jump_hosts {
            let key = (hop.hostname.to_string(), hop.port);
            let Some(fp) = trusted.fingerprint_for(&key.0, key.1).await? else {
                return Ok(None);
            };
            endpoints.push(key);
            jumps.push(JumpHop {
                host: hop,
                trust: TrustPolicy::Verify {
                    expected: fp,
                    capture: capture.clone(),
                },
            });
        }

        let target_key = (host.hostname.to_string(), host.port);
        let Some(target_fp) = trusted.fingerprint_for(&target_key.0, target_key.1).await? else {
            return Ok(None);
        };
        endpoints.push(target_key);

        Ok(Some(DialTrustPlan {
            jumps,
            target: TrustPolicy::Verify {
                expected: target_fp,
                capture: capture.clone(),
            },
            capture,
            endpoints,
        }))
    }

    /// 在一条已认证的 SSH 连接上读取服务器端 tmux 会话。
    ///
    /// 菜单用它展示已有会话；终端和持久化面板用同一套 `SshSession`，因此这里
    /// 只需要借共享句柄另开一条 exec 通道，不会碰用户正在使用的交互式 Shell。
    pub async fn list_persistent_sessions(&self, session: &SshSession) -> Result<SessionList> {
        let handle = session.handle.clone();
        crate::db::run(async move { tmux::list_sessions(&handle).await }).await
    }

    /// 在一条已经建立好的连接上再开一条交互式 Shell。
    ///
    /// 分屏用这条：第二个窗格要的是"同一台机器上的另一个 shell"，不是
    /// 另一次登录。不重新认证也就没有第二次密码提示，开出来是立刻的。
    pub async fn open_shell(
        &self,
        session: SshSession,
        window: WindowSize,
    ) -> Result<SshConnection> {
        crate::db::run(async move { SshConnection::open_shell(session, window).await }).await
    }

    /// 这份私钥文本连同这个密码，能不能真的解出一把私钥来。
    ///
    /// 主机表单在存之前问一次：粘错文件（`.pub` 是最常见的那一个）、少复制
    /// 半截、密码敲错，这三样在这一步就说得清楚；不问的话，用户要等到下一次
    /// 开会话才知道刚才存下去的那台主机根本连不上。
    ///
    /// 派到 `spawn_blocking` 上：加密私钥要过一遍 bcrypt-pbkdf，那是**故意**
    /// 设计得慢的，在 gpui 线程上直接解会看得见地卡一下。
    pub async fn check_private_key(&self, content: String, passphrase: String) -> Result<()> {
        crate::db::run(async move {
            tokio::task::spawn_blocking(move || decode_private_key(&content, &passphrase).map(drop))
                .await?
        })
        .await
    }

    /// 解开一份私钥，问它自己的指纹、公钥与算法。
    ///
    /// 保险箱在存一份粘进来的私钥之前走这条：既当了一次"这份私钥认不认得"的
    /// 校验（和 [`Self::check_private_key`] 同一条路），又把卡片上那行指纹
    /// 从钥匙本身算了出来 —— 那一行是要和对端 `authorized_keys` 对得上的。
    pub async fn inspect_private_key(
        &self,
        content: String,
        passphrase: String,
    ) -> Result<KeyFacts> {
        crate::db::run(async move {
            tokio::task::spawn_blocking(move || inspect_private_key(&content, &passphrase)).await?
        })
        .await
    }

    /// 生成一对新的 SSH 密钥，交给保险箱存起来。
    ///
    /// 和上面那条同一个理由派到 `spawn_blocking`，而且更硬：RSA 4096 要找两个
    /// 2048 位的素数，那是**秒级**的纯计算，在 gpui 线程上跑就是整个界面停住
    /// 好几秒。真正生成的那几行在 [`crate::ssh::keygen`]。
    pub async fn generate_key(
        &self,
        algorithm: KeyAlgorithm,
        comment: String,
        passphrase: String,
    ) -> Result<GeneratedKey> {
        crate::db::run(async move {
            tokio::task::spawn_blocking(move || generate_key(algorithm, &comment, &passphrase))
                .await?
        })
        .await
    }
}

#[cfg(test)]
#[path = "tests/service/ssh_service.rs"]
mod tests;

async fn policy_for_endpoint(
    key: &(String, u16),
    trusted: &TrustedHostService,
    trust_once: &HashSet<(String, u16)>,
    confirmed_fingerprints: &HashMap<(String, u16), String>,
    capture: &KeyCapture,
) -> TrustPolicy {
    if trust_once.contains(key) {
        return TrustPolicy::TrustOnce;
    }
    if let Some(fp) = confirmed_fingerprints.get(key) {
        return TrustPolicy::Verify {
            expected: fp.clone(),
            capture: Arc::new(Mutex::new(None)),
        };
    }
    match trusted.fingerprint_for(&key.0, key.1).await.ok().flatten() {
        Some(fp) => TrustPolicy::Verify {
            expected: fp,
            capture: capture.clone(),
        },
        None => TrustPolicy::CaptureAndAbort {
            capture: capture.clone(),
        },
    }
}
