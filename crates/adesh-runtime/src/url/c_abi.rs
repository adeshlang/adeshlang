//! C-ABI entry points (`adesh_url_*`) backed by the shared `crates/adesh-runtime/src/url` engine.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::net::error::{NetworkError, NetworkErrorKind, set_last_network_error};
use crate::{RuntimeValue, aot_store_value, runtime_handle_to_bytes, runtime_string_to_handle};

use super::percent::{form_decode, form_encode, percent_decode, percent_encode};
use super::url_object::URL;

struct UrlStore {
    next: AtomicI64,
    map: Mutex<HashMap<i64, URL>>,
}

impl UrlStore {
    fn new() -> Self {
        Self {
            next: AtomicI64::new(1),
            map: Mutex::new(HashMap::new()),
        }
    }

    fn insert(&self, url: URL) -> i64 {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut g) = self.map.lock() {
            g.insert(id, url);
        }
        id
    }

    fn with_ref<R>(&self, id: i64, f: impl FnOnce(&URL) -> R) -> Option<R> {
        if id <= 0 {
            return None;
        }
        self.map.lock().ok()?.get(&id).map(f)
    }

    fn with_mut<R>(&self, id: i64, f: impl FnOnce(&mut URL) -> R) -> Option<R> {
        if id <= 0 {
            return None;
        }
        self.map.lock().ok()?.get_mut(&id).map(f)
    }

    fn remove(&self, id: i64) -> bool {
        if id <= 0 {
            return false;
        }
        self.map
            .lock()
            .ok()
            .and_then(|mut g| g.remove(&id))
            .is_some()
    }
}

fn store() -> &'static UrlStore {
    static STORE: OnceLock<UrlStore> = OnceLock::new();
    STORE.get_or_init(UrlStore::new)
}

fn read_str(handle: u64) -> String {
    String::from_utf8_lossy(&runtime_handle_to_bytes(handle)).into_owned()
}

fn write_str(s: String) -> i64 {
    runtime_string_to_handle(s) as i64
}

fn ffi_i64(f: impl FnOnce() -> i64 + std::panic::UnwindSafe) -> i64 {
    std::panic::catch_unwind(f).unwrap_or_else(|_| {
        set_last_network_error(NetworkError::new(
            NetworkErrorKind::InvalidAddress,
            "panic contained at URL FFI boundary",
        ));
        -1
    })
}

/// Convert a parsed `URL` + handle into a `RuntimeValue::Object` so both
/// property reads (`url.scheme`, `url.host`, `url.port`) and method calls
/// (`url.redacted()`, `url.origin()`, `url.resolve(...)`) work in AOT/NJIT.
pub fn url_to_runtime_object(id: i64, url: &URL) -> RuntimeValue {
    let mut map = BTreeMap::new();
    map.insert(
        "__net_kind".to_string(),
        RuntimeValue::String("URL".to_string()),
    );
    map.insert("__net_id".to_string(), RuntimeValue::Int(id));
    map.insert(
        "scheme".to_string(),
        RuntimeValue::String(url.scheme().to_string()),
    );
    map.insert(
        "username".to_string(),
        RuntimeValue::String(url.username().unwrap_or("").to_string()),
    );
    map.insert(
        "password".to_string(),
        RuntimeValue::String(url.password().unwrap_or("").to_string()),
    );
    map.insert(
        "host".to_string(),
        RuntimeValue::String(url.host().unwrap_or("").to_string()),
    );
    map.insert(
        "hostname".to_string(),
        RuntimeValue::String(url.hostname().unwrap_or("").to_string()),
    );
    map.insert(
        "port".to_string(),
        RuntimeValue::Int(url.effective_port().map(|p| p as i64).unwrap_or(0)),
    );
    map.insert(
        "path".to_string(),
        RuntimeValue::String(url.path().to_string()),
    );
    map.insert("query".to_string(), RuntimeValue::String(url.query()));
    map.insert(
        "fragment".to_string(),
        RuntimeValue::String(url.fragment().unwrap_or("").to_string()),
    );
    map.insert("origin".to_string(), RuntimeValue::String(url.origin()));
    map.insert("href".to_string(), RuntimeValue::String(url.to_string()));
    RuntimeValue::Object(map.into())
}

pub fn dispatch_url_method(id: i64, method: &str, args: &[RuntimeValue]) -> Option<RuntimeValue> {
    match method {
        "toString" | "href" => {
            let s = store().with_ref(id, |u| u.to_string()).unwrap_or_default();
            Some(RuntimeValue::String(s))
        }
        "redacted" => {
            let s = store().with_ref(id, |u| u.redacted()).unwrap_or_default();
            Some(RuntimeValue::String(s))
        }
        "origin" => {
            let s = store().with_ref(id, |u| u.origin()).unwrap_or_default();
            Some(RuntimeValue::String(s))
        }
        "scheme" => {
            let s = store()
                .with_ref(id, |u| u.scheme().to_string())
                .unwrap_or_default();
            Some(RuntimeValue::String(s))
        }
        "host" | "hostname" => {
            let s = store()
                .with_ref(id, |u| u.host().unwrap_or("").to_string())
                .unwrap_or_default();
            Some(RuntimeValue::String(s))
        }
        "port" => {
            let p = store()
                .with_ref(id, |u| u.effective_port().map(|p| p as i64).unwrap_or(0))
                .unwrap_or(0);
            Some(RuntimeValue::Int(p))
        }
        "path" => {
            let s = store()
                .with_ref(id, |u| u.path().to_string())
                .unwrap_or_default();
            Some(RuntimeValue::String(s))
        }
        "query" => {
            let s = store().with_ref(id, |u| u.query()).unwrap_or_default();
            Some(RuntimeValue::String(s))
        }
        "fragment" => {
            let s = store()
                .with_ref(id, |u| u.fragment().unwrap_or("").to_string())
                .unwrap_or_default();
            Some(RuntimeValue::String(s))
        }
        "resolve" | "join" => {
            let rel = args
                .first()
                .map(|v| match v {
                    RuntimeValue::String(s) => s.clone(),
                    other => other.as_string(),
                })
                .unwrap_or_default();
            let res = store().with_ref(id, |u| URL::parse_relative(&rel, u));
            match res {
                Some(Ok(resolved)) => {
                    let new_id = store().insert(resolved.clone());
                    Some(url_to_runtime_object(new_id, &resolved))
                }
                _ => Some(RuntimeValue::Null),
            }
        }
        "queryGet" => {
            let key = args.first().map(|v| v.as_string()).unwrap_or_default();
            let val = store()
                .with_ref(id, |u| u.query_params().get(&key).map(|s| s.to_string()))
                .flatten();
            Some(val.map(RuntimeValue::String).unwrap_or(RuntimeValue::Null))
        }
        "withQuery" | "setQueryParam" => {
            let key = args.first().map(|v| v.as_string()).unwrap_or_default();
            let val = args.get(1).map(|v| v.as_string()).unwrap_or_default();
            let updated = store().with_ref(id, |u| u.with_query_param(&key, &val));
            if let Some(u2) = updated {
                let new_id = store().insert(u2.clone());
                Some(url_to_runtime_object(new_id, &u2))
            } else {
                Some(RuntimeValue::Null)
            }
        }
        _ => None,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_url_parse(input_h: u64) -> i64 {
    ffi_i64(|| {
        let input = read_str(input_h);
        match URL::parse(&input) {
            Ok(u) => store().insert(u),
            Err(e) => {
                set_last_network_error(NetworkError::new(NetworkErrorKind::InvalidAddress, e));
                -1
            }
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_url_parse_obj(input_h: u64) -> u64 {
    let input = read_str(input_h);
    match URL::parse(&input) {
        Ok(u) => {
            let id = store().insert(u.clone());
            aot_store_value(url_to_runtime_object(id, &u))
        }
        Err(e) => {
            set_last_network_error(NetworkError::new(NetworkErrorKind::InvalidAddress, e));
            aot_store_value(RuntimeValue::Null)
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_url_resolve(base_h: i64, rel_h: u64) -> i64 {
    ffi_i64(|| {
        let rel = read_str(rel_h);
        match store().with_ref(base_h, |base| URL::parse_relative(&rel, base)) {
            Some(Ok(u)) => store().insert(u),
            Some(Err(e)) => {
                set_last_network_error(NetworkError::new(NetworkErrorKind::InvalidAddress, e));
                -1
            }
            None => -1,
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_url_is_valid(input_h: u64) -> i64 {
    ffi_i64(|| i64::from(URL::parse(&read_str(input_h)).is_ok()))
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_url_scheme(id: i64) -> i64 {
    ffi_i64(|| {
        write_str(
            store()
                .with_ref(id, |u| u.scheme().to_string())
                .unwrap_or_default(),
        )
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_url_host(id: i64) -> i64 {
    ffi_i64(|| {
        write_str(
            store()
                .with_ref(id, |u| u.host().unwrap_or("").to_string())
                .unwrap_or_default(),
        )
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_url_port(id: i64) -> i64 {
    ffi_i64(|| {
        store()
            .with_ref(id, |u| u.effective_port().map(|p| p as i64).unwrap_or(0))
            .unwrap_or(-1)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_url_path(id: i64) -> i64 {
    ffi_i64(|| {
        write_str(
            store()
                .with_ref(id, |u| u.path().to_string())
                .unwrap_or_default(),
        )
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_url_query(id: i64) -> i64 {
    ffi_i64(|| write_str(store().with_ref(id, |u| u.query()).unwrap_or_default()))
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_url_fragment(id: i64) -> i64 {
    ffi_i64(|| {
        write_str(
            store()
                .with_ref(id, |u| u.fragment().unwrap_or("").to_string())
                .unwrap_or_default(),
        )
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_url_origin(id: i64) -> i64 {
    ffi_i64(|| write_str(store().with_ref(id, |u| u.origin()).unwrap_or_default()))
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_url_redacted(id: i64) -> i64 {
    ffi_i64(|| write_str(store().with_ref(id, |u| u.redacted()).unwrap_or_default()))
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_url_to_string(id: i64) -> i64 {
    ffi_i64(|| write_str(store().with_ref(id, |u| u.to_string()).unwrap_or_default()))
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_url_query_get(id: i64, key_h: u64) -> i64 {
    ffi_i64(|| {
        let key = read_str(key_h);
        write_str(
            store()
                .with_ref(id, |u| u.query_params().get(&key).unwrap_or("").to_string())
                .unwrap_or_default(),
        )
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_url_query_set(id: i64, key_h: u64, val_h: u64) -> i64 {
    ffi_i64(|| {
        let key = read_str(key_h);
        let val = read_str(val_h);
        let updated = store().with_mut(id, |u| {
            *u = u.with_query_param(&key, &val);
            0i64
        });
        updated.unwrap_or(-1)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_url_encode(input_h: u64) -> i64 {
    ffi_i64(|| write_str(percent_encode(&read_str(input_h))))
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_url_decode(input_h: u64) -> i64 {
    ffi_i64(|| write_str(percent_decode(&read_str(input_h)).unwrap_or_default()))
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_url_form_encode(input_h: u64) -> i64 {
    ffi_i64(|| write_str(form_encode(&read_str(input_h))))
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_url_form_decode(input_h: u64) -> i64 {
    ffi_i64(|| write_str(form_decode(&read_str(input_h)).unwrap_or_default()))
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_url_free(id: i64) -> i64 {
    ffi_i64(|| if store().remove(id) { 0 } else { -1 })
}
