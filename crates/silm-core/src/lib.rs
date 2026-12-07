//! silm-core：多平台直播聚合的核心业务逻辑。
//!
//! 不依赖任何 web 框架（没有 axum），纯粹是：
//!   - `sites::*`      6 大平台站点逆向（房间详情 / 清晰度 / 播放地址 / 搜索 / 链接解析）
//!   - `danmaku::*`    6 大平台弹幕协议 + 跨客户端广播 Hub
//!   - `sign`          QuickJS 签名引擎（斗鱼 crypto / 抖音 a_bogus & MSSDK）
//!   - `tars` / `pb`   虎牙 TARS 二进制协议 / 抖音 protobuf
//!   - `store`         JSON 文件持久化（关注列表 / Cookie / 设置）
//!   - `auth`          面板访问鉴权状态（校验逻辑与传输层无关）
//!   - `state`         `AppState`/`Shared`：把以上全部装配起来的应用句柄
//!
//! `silm-web`（axum 网页服务）与 `silm-gpui`（Windows GPUI 原生客户端）
//! 都直接依赖这个 crate、共享同一套 `AppState`，不存在业务逻辑分叉。

pub mod auth;
pub mod config;
pub mod danmaku;
pub mod error;
pub mod http_client;
pub mod identity;
pub mod models;
pub mod pb;
pub mod sign;
pub mod sites;
pub mod state;
pub mod store;
pub mod tars;
pub mod util;

pub use error::{AppError, ApiResult};
pub use state::{AppState, Shared};
