//! 应用图标偏好。只持有样式，图像和平台适配由应用外壳负责。

use std::sync::RwLock;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LogoStyle {
    #[default]
    Classic,
    Porcelain,
    Prompt,
    Echo,
}

impl LogoStyle {
    pub const ALL: [Self; 4] = [Self::Classic, Self::Porcelain, Self::Prompt, Self::Echo];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Classic => "classic",
            Self::Porcelain => "porcelain",
            Self::Prompt => "prompt",
            Self::Echo => "echo",
        }
    }

    /// 老库没有这一项，读到未知样式时也沿用原图标。
    pub fn decode(raw: &str) -> Self {
        let id = raw.trim();
        Self::ALL
            .into_iter()
            .find(|style| style.as_str() == id)
            .unwrap_or_default()
    }
}

static GLOBAL: RwLock<LogoStyle> = RwLock::new(LogoStyle::Classic);

pub fn global() -> LogoStyle {
    *GLOBAL.read().unwrap_or_else(|err| err.into_inner())
}

pub fn set_global(style: LogoStyle) {
    *GLOBAL.write().unwrap_or_else(|err| err.into_inner()) = style;
}

#[cfg(test)]
#[path = "tests/ui_logo.rs"]
mod tests;
