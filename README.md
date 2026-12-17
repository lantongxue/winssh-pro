<div align="center">

<img src="assets/logo.png" width="88" alt="WinSSH Pro" />

# WinSSH Pro

跨平台桌面 SSH 客户端，Rust + GPUI 原生渲染，渲染目标 120fps。

[![Version](https://img.shields.io/badge/version-0.0.5-0078D4)](https://github.com/lantongxue/winssh-pro/releases)
[![Platform](https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux-0078D4)](https://github.com/lantongxue/winssh-pro)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue)](LICENSE)

[winssh.net](https://winssh.net) · [Releases](https://github.com/lantongxue/winssh-pro/releases) · [Issues](https://github.com/lantongxue/winssh-pro/issues)

<img src="docs/screenshot-workspace.png" width="900" alt="WinSSH Pro 主工作区：终端、资源监控与 SFTP" />

</div>

<br/>

## 功能

- AI 助手面板可以读取终端内容、传输文件，支持 OpenAI Responses 协议
- 终端内核是 zed 同款的 `alacritty_terminal`（VT 解析、屏幕缓冲、PTY），整帧走 GPU 渲染
- SSH、SFTP、Telnet、串口、VNC、RDP、FTP、WebDAV、S3 在同一个窗口里管理
- 文件传输支持拖拽、断点续传和 Zmodem（rz/sz），SFTP 面板内嵌文本编辑器
- 主机按分组管理；密码、私钥、令牌统一放在凭据保险箱，建主机时取用
- 支持 ProxyJump 跳板主机和 SOCKS5 代理，可全局配置也可按主机单独指定
- 持久化终端：通过服务器已有的 tmux 保存工作现场，每台主机可管理多个命名会话，断线或下次打开可逐个接管（服务器需安装 tmux）
- 本地、远程、动态三类端口转发，配置跟随主机保存
- 内嵌 EasyTier 组网，网络就绪后主机自动经虚拟网络接入
- Clash 订阅管理
- 主机信息面板实时显示 CPU、内存、磁盘、网络吞吐与进程列表
- 命令片段库、事件日志、全量数据备份与恢复
- Docker 容器与 Swarm 管理经现有 SSH 会话接 Engine API：容器/镜像/日志/统计/文件，服务/节点/任务管理与扩缩容

## 界面预览

**Docker 容器管理** —— 容器详情带实时 CPU/内存/网络统计与流式日志跟随，另有文件浏览与内嵌终端；右栏可切到 Swarm 服务/节点/任务管理与扩缩容。

<img src="docs/screenshot-docker.png" width="900" alt="Docker 容器详情与流式日志" />

**凭据保险箱** —— 账号密码、SSH 私钥、API 令牌分档存放，带密码生成器与 SSH 密钥对生成，建主机时取用。

<img src="docs/screenshot-vault.png" width="900" alt="凭据保险箱窗口" />

## 安装

| 平台 | 安装包 |
| --- | --- |
| Windows | `winssh-pro-<version>-setup.exe` |
| macOS | `winssh-pro-<version>.dmg`（Apple Silicon / Intel） |
| Linux | `.deb` / `.rpm` |

在 [Releases](https://github.com/lantongxue/winssh-pro/releases) 下载对应平台的最新版本。

## 从源码构建

前置依赖：

```sh
rustup default stable

# macOS
brew install protobuf

# Debian / Ubuntu
sudo apt install protobuf-compiler

# Windows 不需要手动装，protoc 和 wintun.dll 由构建脚本处理
```

拉取代码并编译：

```sh
git clone https://github.com/lantongxue/winssh-pro.git
cd winssh-pro
git submodule update --init --recursive
cargo run --release
```

`refs/` 下的 gpui-kit 和 alacritty 是 path 依赖，来自 git 子模块。子模块没拉下来无法编译。

## 技术栈

| 层 | 选用 |
| --- | --- |
| UI 框架 | [GPUI](https://github.com/zed-industries/zed)，zed 的原生渲染引擎 |
| 组件库 | [gpui-kit](https://github.com/lantongxue/winssh-pro/tree/main/refs/gpui-kit)，shadcn 风格的 GPUI 组件框架 |
| 终端内核 | [alacritty_terminal](https://github.com/alacritty/alacritty)，zed 钉版的 fork |
| SSH / SFTP | [russh](https://github.com/warp-tech/russh) |
| 组网 | [EasyTier](https://github.com/EasyTier/EasyTier) |
| 数据层 | SeaORM + SQLite |

工程是一个 Cargo workspace：根包只留应用外壳，各协议后端和领域层拆成 `crates/` 下的 20 多个独立 crate。分层规则、渲染性能预算（每帧 8.3ms）和代码规范见 [AGENTS.md](AGENTS.md)。

## 参与贡献

欢迎提交 Issue 和 PR。动手前请先读 [AGENTS.md](AGENTS.md)，里面的分层和性能约束是硬性要求。

## 开源协议

[Apache License 2.0](LICENSE) © 2026 WinSSH Pro contributors
