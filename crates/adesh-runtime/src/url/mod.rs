//! Shared Pure-Rust WHATWG/RFC 3986 URL Engine for AdeshLang.
//!
//! Compiles on all targets (native and `wasm32`) and backs both the
//! Interpreter (`import URL;`) and Native AOT / NJIT (`import "std:url";` / `import URL;`).

pub mod builder;
pub mod idna_punycode;
pub mod ipv4_ipv6;
pub mod parser;
pub mod pattern;
pub mod percent;
pub mod query;
pub mod security;
pub mod special_urls;
pub mod template;
pub mod url_object;
pub mod view;

#[cfg(not(target_arch = "wasm32"))]
pub mod c_abi;

pub use builder::URLBuilder;
pub use ipv4_ipv6::IPAddress;
pub use parser::parse_url;
pub use pattern::{URLPattern, URLPatternMatch};
pub use query::QueryParams;
pub use security::{URLSecurityPolicy, security_report, url_diff};
pub use special_urls::{
    DataURL, create_data_url, from_file_path, to_file_path, to_http_url, to_web_socket_url,
};
pub use template::URLTemplate;
pub use url_object::URL;
pub use view::URLView;
