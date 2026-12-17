//! SSH 连接服务：UI 层打开会话的唯一入口。
//!
//! 按 AGENTS.md 的分层规矩，界面不直接依赖 `russh`，只通过这里拿连接。
//! 数据（`Host`）来自 `HostService`，连接与认证由 `crate::ssh` 完成，
//! 会话状态（`HostStatus` / `SessionTelemetry`）后续会由此处回填。

use anyhow::Result;

use crate::{
    credential::KeyAlgorithm,
    host::Host,
    ssh::{
        GeneratedKey, KeyFacts, SshConnection, SshSession, WindowSize, decode_private_key,
        generate_key, inspect_private_key,
        tmux::{self, SessionList},
    },
    trusted_host::TrustPolicy,
};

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
    pub async fn connect_trusted(
        &self,
        host: &Host,
        window: WindowSize,
        trust: TrustPolicy,
    ) -> Result<SshConnection> {
        let host = host.clone();
        crate::db::run(async move { SshConnection::connect_trusted(&host, window, trust).await })
            .await
    }

    /// 拨号 + 认证之后就停手，把已认证的会话凭据交出来。
    ///
    /// 独立 SFTP（[`crate::host::HostKind::Sftp`]）走这条路：那台服务器上根本没有
    /// shell 可开，面板要的只是能在上面开子系统通道的那条连接（见
    /// [`crate::ssh::SshConnection::connect_session_trusted`]）。
    pub async fn connect_session_trusted(
        &self,
        host: &Host,
        trust: TrustPolicy,
    ) -> Result<SshSession> {
        let host = host.clone();
        crate::db::run(async move { SshConnection::connect_session_trusted(&host, trust).await })
            .await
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
