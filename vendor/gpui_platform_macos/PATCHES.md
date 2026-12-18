# 这份 `gpui_platform_macos` 与上游的差别

`vendor/gpui_platform_macos` 来自 crates.io 的 **gpui_platform_macos 0.3.0**
（官方 GPUI 的 macOS 平台层，Apache-2.0，`LICENSE-APACHE` 与 `Cargo.toml.orig`
原样留着），`Cargo.toml` 里的 `[patch.crates-io]` 指着它。

它是 `vendor/gpui` 补丁二（**窗口隐藏**）的 macOS 一半，背景与接口见
`vendor/gpui/PATCHES.md`。

## 怎么落地

- **隐藏**：在主线程 `foreground_executor` 上经 `if_window_not_closed` 调用 AppKit
  `orderOut:`，把窗口从屏幕上撤下同时保留窗口与后台任务。
- **显示**：在主线程上先检查 `isVisible`，仅在不可见时调用 `orderFront:`（不自动抢
  焦点，由应用侧决定是否随后 `activate_window()`）。
- `MacPlatform::supports_window_hiding` 恒返回 `true`。

## 逐文件改动

| 文件 | 改了什么 |
| --- | --- |
| `src/window.rs` | `impl PlatformWindow for MacWindow` 的 `minimize` 后新增 `hide_window`（`orderOut:`）与 `show_window`（`isVisible` 为假时 `orderFront:`）。 |
| `src/platform.rs` | `impl Platform for MacPlatform` 新增 `supports_window_hiding` 返回 `true`。 |

其余文件与 crates.io 上的 0.3.0 逐字节相同。
