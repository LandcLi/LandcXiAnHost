//! manifest 类型与校验 —— 实现在 `LandcClientFrame/rust/kit-plugin`（D118）。
//!
//! 这里只做**再导出**，让宿主既有的 `crate::manifest::X` 调用点一行不改。
//! manifest 是插件作者写、宿主校验的那份数据契约，它的权威定义不该住在宿主仓库
//! 里（插件作者拿不到宿主仓库），所以随 D118 一起迁进了 Frame。
//!
//! 直接 `pub use` 整个模块：`crate::manifest::validate_manifest` /
//! `crate::manifest::Permissions` / `crate::manifest::semver_gte` 等路径全部照旧。

pub use kit_plugin::manifest::*;
