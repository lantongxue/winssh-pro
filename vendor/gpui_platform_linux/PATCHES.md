# 这份 `gpui_platform_linux` 与上游的差别

`vendor/gpui_platform_linux` 来自 crates.io 的 **gpui_platform_linux 0.3.0**
（官方 GPUI 的 Linux 平台层，Apache-2.0，`LICENSE-APACHE` 与 `Cargo.toml.orig`
原样留着），`Cargo.toml` 里的 `[patch.crates-io]` 指着它。

它是 `vendor/gpui` 补丁二（**窗口隐藏**）的 Linux 一半，背景与接口见
`vendor/gpui/PATCHES.md`。

## X11 与 Wayland 双后端均支持隐藏

- **X11 后端**：按 ICCCM §4.1.4（`XWithdrawWindow` 语义）执行 `unmap_window` + 发往根
  窗口的合成 `UnmapNotify` + `xcb_flush`；`show_window` 调用 `map_window` + `xcb_flush`。
  同时 `should_close` 先释放 `callbacks` 的 `RefCell` 借用再调用回调，防止回调里调用
  `hide_window` 时重入冲突。
- **Wayland 后端**：`hide_window` 先调用 `WgpuRenderer::unconfigure_surface()` 释放
  swapchain（保留 GPU 设备、管线与图集），再按协议依赖顺序销毁 `kde_blur` →
  `background_effects` → `decoration` → `xdg_dialog`/`xdg_toplevel`/`xdg_surface` →
  `fractional_scale` → `viewport` → `wl_surface`，将窗口移入
  `WaylandClientState.hidden_windows` 并延后通知焦点/可见性变化。`show_window` 重建
  一套干净的 `wl_surface` + xdg 角色对象并重放标题、`app_id`、最小/最大尺寸、装饰模式、
  最大化/全屏态，通过 `WgpuRenderer::replace_surface`（`device_lost` 时 `recover`）挂回
  新表面，并在首次 configure 时补设 `viewport.set_destination`。
- `DisplayConnection::supports_window_hiding` 对 X11 与 Wayland 均返回 `true`，仅
  Headless 返回 `false`。

## 逐文件改动

| 文件 | 改了什么 |
| --- | --- |
| `src/linux/x11/window.rs` | `should_close` 先释放 `callbacks` 借用；实现 `hide_window`（`unmap_window` + 合成 `UnmapNotify`）与 `show_window`（`map_window`）。 |
| `src/linux/x11/client.rs` | `X11Client::supports_window_hiding` 返回 `true`。 |
| `src/linux/wayland/window.rs` | `WaylandSurfaceState` 与 `FrameLoop` 增加 `Hidden` 态；`surface` 改为 `Option<WlSurface>` 并保留重建元数据；`xdg_toplevel::Event::Close` 先释放 `callbacks` 借用；`initial_configure` 补设 `viewport.set_destination`；实现 `hide_window` / `show_window`。 |
| `src/linux/wayland/client.rs` | `WaylandClientState` 新增 `hidden_windows` 及 `hide_window` / `show_window` / `drop_hidden_window`；`has_windows` 与 XDG Portal 外观/按钮布局更新覆盖隐藏窗口；`supports_window_hiding` 返回 `true`。 |
| `src/linux/display_connection.rs` | 新增 `supports_window_hiding`，X11/Wayland 转发到连接，Headless 返回 `false`。 |
| `src/linux/platform.rs` | `LinuxPlatform::supports_window_hiding` 转发给当前 `DisplayConnection`；将 `str::trim_prefix` 替换为稳定版 `strip_prefix(...).unwrap_or(...)`，保持 sysfs 十六进制设备 ID 的解析行为。 |

## Rust 工具链兼容

上游在 `read_sysfs_hex_id` 中调用了尚未稳定的 `str::trim_prefix`。Linux Actions
使用的稳定 Rust 工具链无法编译该调用，因此改用稳定的 `strip_prefix` 并在没有
`0x` 前缀时保留原字符串。
