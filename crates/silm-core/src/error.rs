//! 核心层统一错误类型。
//!
//! 原 live-server 版本这里直接 `impl IntoResponse`（与 axum 绑死），
//! 拆库后改为纯 Rust 错误类型：silm-web 在边界处包一层 `WebError` 做
//! `IntoResponse` 转换，silm-gpui 直接把 `AppError` 的信息显示在 UI 上。

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("{0}")]
    BadRequest(String),
    #[error("{0}")]
    Unauthorized(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Upstream(String),
    #[error("{0}")]
    Internal(String),
}

pub type ApiResult<T> = std::result::Result<T, AppError>;

impl AppError {
    pub fn upstream<S: Into<String>>(s: S) -> Self { AppError::Upstream(s.into()) }
    pub fn internal<S: Into<String>>(s: S) -> Self { AppError::Internal(s.into()) }
    pub fn bad<S: Into<String>>(s: S) -> Self { AppError::BadRequest(s.into()) }
    pub fn not_found<S: Into<String>>(s: S) -> Self { AppError::NotFound(s.into()) }

    /// 便于 UI 层展示：不区分具体分类，只要一句人类可读的错误文案
    pub fn message(&self) -> &str {
        match self {
            AppError::BadRequest(m)
            | AppError::Unauthorized(m)
            | AppError::NotFound(m)
            | AppError::Upstream(m)
            | AppError::Internal(m) => m,
        }
    }
}

impl From<anyhow::Error> for AppError {
    fn from(e: anyhow::Error) -> Self { AppError::Internal(e.to_string()) }
}
impl From<reqwest::Error> for AppError {
    fn from(e: reqwest::Error) -> Self { AppError::Upstream(format!("上游请求失败：{e}")) }
}
impl From<serde_json::Error> for AppError {
    fn from(e: serde_json::Error) -> Self { AppError::Upstream(format!("上游数据解析失败：{e}")) }
}

/// 把内部 anyhow 结果转成 API 结果
pub trait IntoApi<T> {
    fn api(self, prefix: &str) -> ApiResult<T>;
}
impl<T> IntoApi<T> for anyhow::Result<T> {
    fn api(self, prefix: &str) -> ApiResult<T> {
        self.map_err(|e| AppError::Upstream(format!("{prefix}：{e}")))
    }
}
