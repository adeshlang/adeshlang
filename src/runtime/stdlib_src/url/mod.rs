//! AdeshLang URL Standard Library Module Root.
//!
//! Pure-Rust parsing/resolution/pattern/template/security logic lives in
//! `adesh_runtime::url` so Interpreter, NJIT, Native AOT, and WASM share a
//! single implementation.

pub mod api;

pub use adesh_runtime::url::{
    DataURL, IPAddress, QueryParams, URL, URLBuilder, URLPattern, URLPatternMatch,
    URLSecurityPolicy, URLTemplate, URLView, parse_url, security_report, url_diff,
};
pub use adesh_runtime::url::{
    builder, idna_punycode, ipv4_ipv6, parser, pattern, percent, query, security, special_urls,
    template, url_object, view,
};
pub use api::{build_url_module_object, register_all};

#[cfg(test)]
mod tests;
