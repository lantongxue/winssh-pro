# 这份 `gpui-pre-macros` 与上游的差别

`vendor/gpui-pre-macros` 来自 crates.io 的 **gpui-pre-macros 0.3.16**（`gpui-kit`
1.0.0 重导出门面宏用的过程宏包，Apache-2.0，`LICENSE-APACHE` 与 `Cargo.toml.orig`
原样留着），`Cargo.toml` 里的 `[patch.crates-io]` 指着它。

## 为什么要动它

与 `vendor/gpui-macros` 同一原因：上游 0.3.16 的 `src/derive_inspector_reflection.rs`
调用了 Rust 1.100 才稳定的 `str::trim_prefix(' ')`，在 Rust 1.98 下编不过。

## 逐文件改动

| 文件 | 改了什么 |
| --- | --- |
| `src/derive_inspector_reflection.rs` | `extract_doc_comment` 中将 `line.trim_prefix(' ')` 替换为语义等价的 `line.strip_prefix(' ').unwrap_or(line.as_str())`。 |

其余文件与 crates.io 上的 0.3.16 逐字节相同。工具链升到支持 `str::trim_prefix` 的
稳定版后，可直接删掉本目录并移除 `Cargo.toml` 里对应的 patch 行。
