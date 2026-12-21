# 这份 `gpui-component` 与上游的差别

`vendor/gpui-component` 复制自 `refs/gpui-kit/crates/component`（`gpui-kit` 1.0.0，Apache-2.0），通过同目录薄门面 `vendor/gpui-kit` 接入本工作区；`refs/gpui-kit` 保持零修改。

## 为什么要动它

### 补丁一：`Diff` 组件新增 Split 中缝操作列插槽

WinSSH Pro 的远程文件差异对比（`FileDiffPanel`）与编辑器未保存改动审阅（`SftpEditorPanel`）需要在并排（`DiffMode::Split`）对比时，在左右两列之间的中缝位置提供逐块双向应用按钮（`→` / `←` / `✕`，类似 VS Code / Beyond Compare）。

上游 `gpui-component` 的 `Diff` 在 Split 模式下两列直接紧贴（`render_cell(Original)` + `border_r_1` + `render_cell(Modified)`），仅提供位于外侧行号旁的 `gutter_markers`，没有中缝列插槽；若从应用外部强行绝对定位叠浮层，会导致滚动滞后一帧且遮挡左侧长代码行。

因此补充一组最小可选接口：
- 公开 `DiffSplitRow`（携带文件 `path`、`original_line`、`modified_line`、`is_changed`）；
- `Diff::split_seam_width(Pixels)` 与 `Diff::render_split_seam(...)`；
- Split 模式宽度计算先扣除 `seam_width` 再按 `split_ratio` 分配两列，确保零代码遮挡、横向滚动时中缝与行号一同固定、虚拟列表同帧渲染；未设置时 `seam_width = 0`，对既有调用方零影响。

## 逐文件改动

| 文件 | 改了什么 |
| --- | --- |
| `Cargo.toml` | 脱离 `refs/gpui-kit` 工作区继承，展开具体版本与指向 `../../refs/gpui-kit/crates/*` 的相对路径 |
| `src/diff/state.rs` | `LayoutKey` 新增 `seam_width` 字段，中缝宽度变化时正确触发布局重算 |
| `src/diff/mod.rs` | 导出 `DiffSplitRow`，新增 `split_seam_width` / `render_split_seam`，Split 模式扣除中缝宽并在两列之间渲染中缝槽位 |
