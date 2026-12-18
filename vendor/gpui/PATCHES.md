# 这份 `gpui` 与上游的差别

`vendor/gpui` 来自 crates.io 的 **gpui 0.3.0**（官方 GPUI，由 gpui-kit 1.0.0
钉住版本，Apache-2.0，`LICENSE-APACHE` 与 `Cargo.toml.orig` 原样留着），
`Cargo.toml` 里的 `[patch.crates-io]` 指着它。版本号必须和 gpui-kit 钉的
`=0.3.0` 一致，patch 才会生效。

改动有三件事：**应用给的光标位图**、**窗口隐藏**，以及 **Rust 1.98 工具链兼容**。
前两者的平台那一半分别在 `vendor/gpui_platform_windows`、`vendor/gpui_platform_macos`、
`vendor/gpui_platform_linux`（见各份 `PATCHES.md`）。

## 为什么要动它

### 补丁一：应用给的光标位图

RDP / VNC 远程桌面要像 mstsc 那样显示远端光标：形状、隐藏、热点都跟着远端，
位置跟着本地鼠标、没有一帧延迟，文本 I 形光标这类 AND/XOR 光标在深色背景上
要反色。能做到这些的只有系统光标本身 —— 画进画面的图既做不了反色，也永远
比鼠标慢一帧，而且本地那颗光标还在（两颗光标）。

GPUI 的光标接口只有一张固定的 `CursorStyle` 表，没有"应用给的位图"和"隐藏"。
另开一条并行接口（不修改 `CursorStyle` 枚举），未打补丁的平台保持默认回退。

### 补丁二：窗口隐藏

系统托盘要"点 × 缩起来，SSH 会话还连着"。GPUI 原有接口只有 `minimize()`（仍占
任务栏）与 `remove_window()`（销毁整棵视图树并断开连接）。在 `PlatformWindow`
上增加带默认空实现的 `hide_window` / `show_window` 以及 `Platform::supports_window_hiding`，
三端各自落地：Windows 用 `SW_HIDE`，macOS 用 `orderOut:`，Linux X11 用
`unmap_window` + 合成 `UnmapNotify`，Wayland 释放 wgpu surface 并重建
`wl_surface` / `xdg_toplevel`；Headless 与 Web 保持 `false`。

### 补丁三：Rust 1.98 工具链兼容

上游 `gpui 0.3.0` 在 `src/app.rs` 的 `GpuiBorrow` 中使用了尚未在 Rust 1.98 稳定的
`std::mem::DropGuard`。本地保持原先等价的 `Option<Lease<T>>` + `impl Drop` 实现。

## 逐文件改动

| 文件 | 改了什么 |
| --- | --- |
| `src/platform/cursor_image.rs` | 新文件：`CursorImage`、`CursorPixels`、`CursorImageId`。 |
| `src/platform.rs` | 导出 `cursor_image`；`Platform` trait 加 `set_cursor_image` / `supports_cursor_images` / `supports_window_hiding`（带默认实现）；`PlatformWindow` trait 加 `hide_window` / `show_window`（默认空实现）。 |
| `src/window.rs` | `CursorStyleRequest` 增加 `image` 字段；新增 `Window::set_cursor_image`；`Frame::cursor_style` 返回整条请求；`reset_cursor_style` 优先尝试应用光标图；新增 `Window::hide_window` / `Window::show_window`。 |
| `src/app.rs` | 新增 `App::supports_cursor_images` 与 `App::supports_window_hiding`；`GpuiBorrow` 去掉 `std::mem::DropGuard` 以兼容 Rust 1.98。 |

另外删掉了 `examples/`（约 4.9 MB，主要是示例图片与示例源码，作为依赖时 Cargo
不编译示例）。其余文件与 crates.io 上的 0.3.0 逐字节相同。

## 测试与升级

- 原生光标生成与回收见 `vendor/gpui_platform_windows` 的 `cursor_image` 单测；
- paint 阶段登记与退回路径见 `src/tests/ui/elements/frame.rs`（`every_cursor_form_draws`）；
- 窗口隐藏决策见 `src/tests/tray.rs`，三端原生行为由人工手动验证。

gpui-kit 升级 GPUI 版本时，连同三份平台 crate 一起替换为新版本源码并按上表重打补丁；
工具链升至稳定包含 `DropGuard` 后，可撤回补丁三。
