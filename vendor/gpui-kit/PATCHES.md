# 这份 `gpui-kit` 与上游的差别

`vendor/gpui-kit` 复制自 `refs/gpui-kit/crates/kit`（1.0.0，Apache-2.0），是薄门面包装层，**源码零修改**。

存在的唯一原因：将门面里的 `gpui-component` 依赖改为指向本地补丁副本 `../gpui-component`（见 `vendor/gpui-component/PATCHES.md`），同时其余 `gpui-base`、`gpui-kit-assets` 仍直接指向 `../../refs/gpui-kit/crates/*`，避免改动 `refs/gpui-kit` 子模块。
