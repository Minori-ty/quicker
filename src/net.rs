//! 共享的 HTTP 客户端构造。
//!
//! `ureq` 默认的 TLS 提供者是 rustls（需要额外加密后端与 cmake 工具链）；
//! 这里统一改为系统 TLS（Windows 下为 schannel，随系统更新根证书），
//! 桌面应用不需要自带根证书包，也更符合「纯 Rust 依赖、零额外构建工具」的目标。

use std::time::Duration;

/// 构造带全局超时与连接超时的 HTTP Agent。
///
/// `status_as_error` 为 `true` 时 4xx/5xx 会返回 [`ureq::Error::StatusCode`]；
/// 为 `false` 时由调用方自行读取状态码与响应体。
#[must_use]
pub fn build_agent(timeout: Duration, status_as_error: bool) -> ureq::Agent {
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::NativeTls)
        .build();
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .timeout_connect(Some(Duration::from_secs(10)))
        .http_status_as_error(status_as_error)
        .tls_config(tls)
        .build();
    config.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_builds_with_system_tls() {
        let agent = build_agent(Duration::from_secs(5), true);
        // 仅验证构造不 panic；真正的网络请求放在 examples/ai_generate.rs 手工验证。
        drop(agent);
    }
}
