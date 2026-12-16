//! 外观基础：主题模式、品牌色与图标。
//!
//! 这个目录里没有组件，只有组件用来画自己的那套东西。
//!
//! - [`appearance`]：深浅主题跟不跟随系统、应用挑中的主题；
//! - [`selection`]：内置主题的装载与配对（gpui-kit `themes/` 那 21 套）；
//! - [`font`]：默认界面字体按平台挑（雅黑／苹方／gpui 默认）；
//! - [`palette`]：主题给不出的品牌语义色与表面层级；
//! - [`ansi`]：终端网格那一套 ANSI 配色；
//! - [`logo`]：应用图标的尺寸适配与 macOS Dock 图标；
//! - [`icons`]：组件库图标集里缺的那几个，以及各操作系统的标识。

pub mod ansi;
pub mod appearance;
pub mod font;
pub mod icons;
pub mod logo;
pub mod palette;
pub mod selection;

pub use icons::AppIcon;
