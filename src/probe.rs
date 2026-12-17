//! 全球监测（探针）兼容桩：把 `winssh-domain::probe` 与 `winssh-probe` 统一再导出给 UI 层。

pub use winssh_domain::probe::*;
pub use winssh_probe::*;
