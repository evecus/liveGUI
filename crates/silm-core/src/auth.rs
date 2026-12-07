//! 可选鉴权：默认关闭，可在设置面板运行时开关 / 改密码，状态持久化到 silm.json。
//!
//! 这里只保留**与传输层无关**的鉴权状态和校验逻辑（`Auth` 结构体）。
//! `verify()` 的入参用 `http::HeaderMap`（通用 HTTP 类型 crate，不是 axum 本身），
//! 所以 silm-web（axum 中间件）和 silm-gpui（如果将来要接鉴权）都能直接复用，
//! 不需要 silm-core 依赖 axum。
//! axum 中间件 / 登录登出 handler 留在 silm-web::auth_web。

use http::header::AUTHORIZATION;
use http::HeaderMap;
use std::sync::{Arc, RwLock};

use crate::config::AuthConfig;
use crate::util::{cookie_value, random_hex, sha256_hex};

pub const COOKIE_NAME: &str = "silm_session";

struct AuthInner {
    enabled: bool,
    password: String,
    token: String,
}

/// 可运行时更新的鉴权状态（RwLock 保证多请求并发读，设置页保存时写入）
#[derive(Clone)]
pub struct Auth {
    secret: String,
    inner: Arc<RwLock<AuthInner>>,
}

impl Auth {
    pub fn new(cfg: &AuthConfig) -> Self {
        let secret = random_hex(32);
        let enabled = cfg.enabled && !cfg.password.trim().is_empty();
        let token = Self::derive(&secret, &cfg.password);
        Self {
            secret,
            inner: Arc::new(RwLock::new(AuthInner {
                enabled,
                password: cfg.password.clone(),
                token,
            })),
        }
    }

    fn derive(secret: &str, password: &str) -> String {
        sha256_hex(&format!("{secret}:{password}"))
    }

    pub fn enabled(&self) -> bool {
        self.inner.read().map(|i| i.enabled).unwrap_or(false)
    }

    pub fn has_password(&self) -> bool {
        self.inner.read().map(|i| !i.password.trim().is_empty()).unwrap_or(false)
    }

    pub fn password(&self) -> String {
        self.inner.read().map(|i| i.password.clone()).unwrap_or_default()
    }

    pub fn cookie(&self) -> String {
        self.inner.read().map(|i| i.token.clone()).unwrap_or_default()
    }

    /// 运行时更新；开启时必须带非空密码，密码变化会让旧 Cookie 立即失效
    pub fn update(&self, enabled: bool, password: &str) -> Result<(), String> {
        if enabled && password.trim().is_empty() {
            return Err("开启访问验证时必须设置访问密码".into());
        }
        let token = Self::derive(&self.secret, password);
        let mut inner = self.inner.write().map_err(|_| "鉴权状态更新失败".to_string())?;
        inner.enabled = enabled;
        inner.password = password.to_string();
        inner.token = token;
        Ok(())
    }

    /// 校验请求：Cookie / Bearer Token / ?token= 三种方式之一命中即通过。
    /// `headers` 用通用 `http::HeaderMap`，调用方（axum handler 或其它传输层）自行转换。
    pub fn verify(&self, headers: &HeaderMap, query_token: Option<&str>) -> bool {
        let inner = match self.inner.read() { Ok(i) => i, Err(_) => return false };
        if !inner.enabled { return true; }
        if let Some(t) = query_token { if t == inner.token { return true; } }
        if let Some(v) = headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok()) {
            let t = v.strip_prefix("Bearer ").unwrap_or(v).trim();
            if t == inner.token { return true; }
        }
        if let Some(v) = headers.get(http::header::COOKIE).and_then(|v| v.to_str().ok()) {
            if cookie_value(v, COOKIE_NAME).as_deref() == Some(inner.token.as_str()) { return true; }
        }
        false
    }
}
