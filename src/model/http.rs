//! Shared HTTP client construction for provider calls.

use std::sync::Once;
use std::time::Duration;

const DEFAULT_CONNECT_SECS: u64 = 30;
/// Maximum silence between body chunks before the request is abandoned. SSE
/// streams normally emit keep-alives or tokens well within this window.
const DEFAULT_READ_SECS: u64 = 120;

fn env_secs(var: &str, default: u64) -> Duration {
    let secs = std::env::var(var)
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|s| *s > 0)
        .unwrap_or(default);
    Duration::from_secs(secs)
}

/// Install *ring* as the process-wide rustls crypto provider (idempotent).
///
/// reqwest and rmcp are built without a bundled provider, and building a
/// client before one is installed panics. *ring* is deprecated upstream for
/// lacking post-quantum key exchange, but the alternative (aws-lc-rs) links C.
pub fn ensure_crypto_provider() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// `reqwest::Client::builder()` for every okeanos HTTP client.
///
/// Installs the crypto provider. On Linux and other non-Apple Unix systems,
/// Mozilla's root certificates are merged with the system store, so hosts
/// without a CA bundle (minimal containers) can still verify servers.
pub fn client_builder() -> reqwest::ClientBuilder {
    ensure_crypto_provider();
    let builder = reqwest::Client::builder();
    #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
    let builder = builder.tls_certs_merge(bundled_roots().iter().cloned());
    builder
}

#[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
fn bundled_roots() -> &'static [reqwest::Certificate] {
    static ROOTS: std::sync::LazyLock<Vec<reqwest::Certificate>> = std::sync::LazyLock::new(|| {
        webpki_root_certs::TLS_SERVER_ROOT_CERTS
            .iter()
            .filter_map(|der| reqwest::Certificate::from_der(der).ok())
            .collect()
    });
    &ROOTS
}

/// A client with default settings, for tests.
#[cfg(test)]
pub(crate) fn test_client() -> reqwest::Client {
    client_builder().build().expect("test HTTP client")
}

/// Build a client with a connect timeout and a per-read idle timeout, so a
/// silent provider connection fails (as a retryable error) instead of hanging.
/// Overridable via `OKEANOS_HTTP_CONNECT_TIMEOUT_SECS` / `OKEANOS_HTTP_READ_TIMEOUT_SECS`.
///
/// `socks5_proxy` is used only by model-provider callers. It is deliberately
/// not a process-wide proxy setting, so unrelated HTTP clients remain direct.
pub fn provider_client(socks5_proxy: Option<&str>) -> Result<reqwest::Client, reqwest::Error> {
    let mut builder = client_builder()
        .connect_timeout(env_secs(
            "OKEANOS_HTTP_CONNECT_TIMEOUT_SECS",
            DEFAULT_CONNECT_SECS,
        ))
        .read_timeout(env_secs(
            "OKEANOS_HTTP_READ_TIMEOUT_SECS",
            DEFAULT_READ_SECS,
        ));
    if let Some(proxy_url) = socks5_proxy {
        builder = builder.proxy(reqwest::Proxy::all(proxy_url)?);
    }
    builder.build()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_invalid_proxy_never_falls_back_to_direct_client() {
        assert!(provider_client(Some("not a proxy URL")).is_err());
    }

    #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
    #[test]
    fn bundled_roots_back_up_the_system_store() {
        assert!(bundled_roots().len() > 100);
    }

    #[test]
    fn socks5_proxy_clients_build() {
        assert!(provider_client(Some("socks5://127.0.0.1:1080")).is_ok());
        assert!(provider_client(Some("socks5h://proxy.example:1080")).is_ok());
    }

    #[test]
    fn direct_client_builds() {
        assert!(provider_client(None).is_ok());
    }
}
