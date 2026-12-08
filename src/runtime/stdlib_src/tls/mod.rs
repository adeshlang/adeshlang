//! Standard Library TLS module.

pub mod api;
pub mod cert;
pub mod connection;
pub mod errors;
pub mod policy;

pub fn init_crypto_provider() {
    // Prefer the runtime helper (allows rustls 0.23 ring deprecation).
    adesh_runtime::net::tls::ensure_tls_provider();
}

pub fn register_all(registry: &mut crate::runtime::stdlib_src::registry::BuiltinRegistry) {
    init_crypto_provider();
    api::register_all(registry);
}
