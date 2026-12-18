# 这份 `gpui_platform_windows` 与上游的差别

`vendor/gpui_platform_windows` 来自 crates.io 的 **gpui_platform_windows 0.3.0**
（官方 GPUI 的 Windows 平台层，Apache-2.0，`LICENSE-APACHE` 与 `Cargo.toml.orig`
原样留着），`Cargo.toml` 里的 `[patch.crates-io]` 指着它。

它是 `vendor/gpui` 补丁一（**应用给的光标位图**）与补丁二（**窗口隐藏**）的
Windows 一半，接口说明见 `vendor/gpui/PATCHES.md`。

## 补丁一：应用光标位图与即时生效

- `CreateIconIndirect` 按 `CursorPixels` 的 `Bgra` / `Masked` / `Hidden` 生成原生
  `HCURSOR`，由 `CursorImageCache` 按 `CursorImageId` 缓存并按弱引用回收（销毁前
  确认平台与所有窗口当前均不再引用该句柄）。
- `events.rs` 在 `WM_SETCURSOR` 中记录当前光标是否由本窗口设定（`cursor_under_pointer`），
  当 `WM_GPUI_CURSOR_STYLE_CHANGED` 到达且指针正停在本窗口内时立即 `SetCursor`，
  使远端光标切换不必等下一次鼠标移动。

## 补丁二：纯 COLR 字体国旗回归测试

上游已原生按 COLR 彩色层并集计算 emoji 包围盒，不再需要渲染逻辑补丁，只在
`src/direct_write.rs` 保留回归单测 `pure_colr_font_flag_rasterizes_to_visible_pixels`
（引用应用侧 `assets/fonts/Twemoji.Mozilla.ttf`），守住 Windows 彩色国旗渲染不回归。

## 补丁三：窗口隐藏（`SW_HIDE`）

`WindowsWindow::hide_window` 调用 `ShowWindowAsync(hwnd, SW_HIDE)`，连同任务栏按钮
一起隐藏同时保持 GPUI 窗口与会话存活；`show_window` 幂等：若隐藏前已被最小化
（`IsIconic`）则走 `SW_RESTORE`，否则走 `SW_SHOW`。`WindowsPlatform::supports_window_hiding`
恒返回 `true`。

## 逐文件改动

| 文件 | 改了什么 |
| --- | --- |
| `src/cursor_image.rs` | 新文件：`CursorImageCache`、`NativeCursor`、`create_cursor` 及单测。 |
| `src/gpui_platform_windows.rs` | `mod cursor_image` 与 `pub(crate) use`。 |
| `src/platform.rs` | `WindowsPlatformState` 新增 `cursor_images`；抽取 `apply_cursor` 统一应用并回收原生光标；实现 `set_cursor_image`、`supports_cursor_images`、`supports_window_hiding`。 |
| `src/events.rs` | `handle_set_cursor` 维护 `cursor_under_pointer`；`handle_cursor_changed` 在窗口悬停且非缩放边框时立即 `SetCursor`。 |
| `src/window.rs` | `WindowsWindowState` 新增 `cursor_under_pointer`；实现 `hide_window` / `show_window`。 |
| `src/direct_write.rs` | 保留全管线回归单测 `pure_colr_font_flag_rasterizes_to_visible_pixels`。 |

## 单测跑法

```sh
cargo test -p gpui_platform_windows --lib cursor_image
cargo test -p gpui_platform_windows --lib pure_colr_font_flag_rasterizes_to_visible_pixels
```
