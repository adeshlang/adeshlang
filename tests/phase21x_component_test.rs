//! Prove `wasm32-wasi-preview2` emits a real Component Model binary and that
//! the embedded guest's HTTP host ABI works under wasmtime.

use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read_leb128(buf: &[u8], mut pos: usize) -> Option<(u32, usize)> {
    let mut result: u32 = 0;
    let mut shift = 0;
    while pos < buf.len() {
        let byte = buf[pos];
        pos += 1;
        result |= u32::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some((result, pos));
        }
        shift += 7;
        if shift > 28 {
            return None;
        }
    }
    None
}

fn extract_core_module(component: &[u8]) -> Result<Vec<u8>, String> {
    if component.len() < 8 || &component[0..4] != b"\0asm" {
        return Err("missing magic".into());
    }
    if component[4] != 0x0d {
        return Err(format!("not a component: version {:?}", &component[4..8]));
    }
    let mut off = 8usize;
    while off < component.len() {
        let id = component[off];
        off += 1;
        let (size, next) = read_leb128(component, off).ok_or("bad leb")?;
        off = next;
        if id == 1 {
            let end = off
                .checked_add(size as usize)
                .ok_or_else(|| "overflow".to_string())?;
            let core = component[off..end].to_vec();
            if core.len() < 8 || core[4] != 0x01 {
                return Err("module section is not core wasm".into());
            }
            return Ok(core);
        }
        off += size as usize;
    }
    Err("no core module section".into())
}

#[test]
fn preview2_emits_component_and_http_works() {
    let exe = if cfg!(windows) { "adesh.exe" } else { "adesh" };
    let adesh = repo_root().join("target/debug").join(exe);
    assert!(
        adesh.exists(),
        "adesh binary not built at {}; run `cargo build --bin adesh`",
        adesh.display()
    );
    let src = repo_root().join("examples/phase-21x-wasi/host-http-p2/main.adesh");
    if !src.exists() {
        // Fallback: minimal Preview2 HTTP source.
        let tmp = std::env::temp_dir().join("p21x_component_http.adesh");
        std::fs::write(
            &tmp,
            r#"async fn main() {
  let h = await __host_http_request_start("GET", "data:text/plain,component-ok");
  print("status=");
  print(__host_http_status(h));
  print(" body=");
  print(__host_http_body(h));
}
"#,
        )
        .unwrap();
        run_component_http_case(&adesh, &tmp);
        return;
    }
    run_component_http_case(&adesh, &src);
}

fn run_component_http_case(adesh: &std::path::Path, src: &std::path::Path) {
    let out = std::env::temp_dir().join("p21x_component_http.wasm");
    let compiled = Command::new(adesh)
        .args([
            "build",
            "--target",
            "wasm32-wasi-preview2",
            src.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
        ])
        .output()
        .expect("adesh build");
    assert!(
        compiled.status.success(),
        "preview2 build failed:\n{}{}",
        String::from_utf8_lossy(&compiled.stdout),
        String::from_utf8_lossy(&compiled.stderr)
    );
    let bytes = std::fs::read(&out).expect("read wasm");
    assert!(
        adeshlang::backends::wasm::component::is_component_binary(&bytes),
        "expected Component Model binary (\\0asm version 0x0d), got {:?}",
        bytes.get(0..8)
    );

    // wasmtime must accept it as a Component.
    let mut config = wasmtime::Config::new();
    config.wasm_component_model(true);
    let engine = wasmtime::Engine::new(&config).expect("engine");
    let component = wasmtime::component::Component::from_binary(&engine, &bytes)
        .expect("Component::from_binary must succeed for Preview2 output");
    let _exports = component.component_type().exports(&engine).count();

    // HTTP works via the embedded core module + host net ABI (mock Fetch).
    let core = extract_core_module(&bytes).expect("extract core");
    let stdout = run_core_with_mock_http(&engine, &core);
    assert!(
        stdout.contains("status=")
            && (stdout.contains("200")
                || stdout.contains("component-ok")
                || stdout.contains("hello")),
        "HTTP guest stdout unexpected: {stdout:?}"
    );
}

fn run_core_with_mock_http(engine: &wasmtime::Engine, core: &[u8]) -> String {
    let module = wasmtime::Module::from_binary(engine, core).expect("core module");
    let mut store = wasmtime::Store::new(engine, ());
    let stdout = Arc::new(Mutex::new(String::new()));
    let stdout_fd = stdout.clone();
    let memory_export: Arc<Mutex<Option<wasmtime::Memory>>> = Arc::new(Mutex::new(None));

    // Handle table for mock HTTP.
    #[derive(Default)]
    struct Handles {
        next: i32,
        // handle -> (status, body)
        map: std::collections::HashMap<i32, (i32, Vec<u8>)>,
    }
    let handles = Arc::new(Mutex::new(Handles {
        next: 1,
        map: Default::default(),
    }));

    let mut linker = wasmtime::Linker::new(engine);

    // wasi_snapshot_preview1.fd_write — capture stdout
    {
        let stdout_fd = stdout_fd.clone();
        let memory_export = memory_export.clone();
        linker
            .func_wrap(
                "wasi_snapshot_preview1",
                "fd_write",
                move |mut caller: wasmtime::Caller<'_, ()>,
                      fd: i32,
                      iovs: i32,
                      iovs_len: i32,
                      nwritten: i32|
                      -> i32 {
                    let mem = match *memory_export.lock().unwrap() {
                        Some(m) => m,
                        None => return 29,
                    };
                    let mut written = 0u32;
                    for i in 0..iovs_len {
                        let base = (iovs as usize) + (i as usize) * 8;
                        let mut ptr_buf = [0u8; 4];
                        let mut len_buf = [0u8; 4];
                        mem.read(&caller, base, &mut ptr_buf).ok();
                        mem.read(&caller, base + 4, &mut len_buf).ok();
                        let ptr = u32::from_le_bytes(ptr_buf) as usize;
                        let len = u32::from_le_bytes(len_buf) as usize;
                        if len > 0 && (fd == 1 || fd == 2) {
                            let mut buf = vec![0u8; len];
                            if mem.read(&caller, ptr, &mut buf).is_ok()
                                && let Ok(s) = std::str::from_utf8(&buf)
                            {
                                stdout_fd.lock().unwrap().push_str(s);
                            }
                        }
                        written += len as u32;
                    }
                    let _ = mem.write(&mut caller, nwritten as usize, &written.to_le_bytes());
                    0
                },
            )
            .unwrap();
    }

    // env.adesh_http_* mock — data: URLs and any GET return 200 + body.
    let mk_request = {
        let handles = handles.clone();
        let memory_export = memory_export.clone();
        move |caller: wasmtime::Caller<'_, ()>,
              _mp: i32,
              _ml: i32,
              url_ptr: i32,
              url_len: i32,
              _hp: i32,
              _hl: i32,
              _bp: i32,
              _bl: i32,
              _timeout: i32|
              -> i32 {
            let mem = (*memory_export.lock().unwrap()).expect("memory");
            let mut url_buf = vec![0u8; url_len.max(0) as usize];
            let _ = mem.read(&caller, url_ptr as usize, &mut url_buf);
            let url = String::from_utf8_lossy(&url_buf);
            let body = if let Some(rest) = url.strip_prefix("data:text/plain,") {
                rest.as_bytes().to_vec()
            } else {
                b"hello-adesh".to_vec()
            };
            let mut h = handles.lock().unwrap();
            let id = h.next;
            h.next += 1;
            h.map.insert(id, (200, body));
            id
        }
    };
    linker
        .func_wrap("env", "adesh_http_request", mk_request.clone())
        .ok();
    linker
        .func_wrap("env", "adesh_http_request_start", mk_request)
        .ok();
    {
        let handles = handles.clone();
        linker
            .func_wrap("env", "adesh_http_poll", move |h: i32| -> i32 {
                if handles.lock().unwrap().map.contains_key(&h) {
                    1
                } else {
                    -1
                }
            })
            .ok();
    }
    {
        let handles = handles.clone();
        linker
            .func_wrap("env", "adesh_http_status", move |h: i32| -> i32 {
                handles
                    .lock()
                    .unwrap()
                    .map
                    .get(&h)
                    .map(|(s, _)| *s)
                    .unwrap_or(-1)
            })
            .ok();
    }
    {
        let handles = handles.clone();
        linker
            .func_wrap("env", "adesh_http_body_len", move |h: i32| -> i32 {
                handles
                    .lock()
                    .unwrap()
                    .map
                    .get(&h)
                    .map(|(_, b)| b.len() as i32)
                    .unwrap_or(-1)
            })
            .ok();
    }
    {
        let handles = handles.clone();
        let memory_export = memory_export.clone();
        linker
            .func_wrap(
                "env",
                "adesh_http_read_body",
                move |mut caller: wasmtime::Caller<'_, ()>,
                      h: i32,
                      out_ptr: i32,
                      out_cap: i32,
                      offset: i32|
                      -> i32 {
                    let mem = (*memory_export.lock().unwrap()).expect("memory");
                    let guard = handles.lock().unwrap();
                    let Some((_, body)) = guard.map.get(&h) else {
                        return -1;
                    };
                    let off = offset.max(0) as usize;
                    if off >= body.len() {
                        return 0;
                    }
                    let n = (out_cap.max(0) as usize).min(body.len() - off);
                    let _ = mem.write(&mut caller, out_ptr as usize, &body[off..off + n]);
                    n as i32
                },
            )
            .ok();
    }
    linker
        .func_wrap("env", "adesh_http_free", |_h: i32| {})
        .ok();
    linker
        .func_wrap("env", "adesh_http_cancel", |_h: i32| {})
        .ok();
    linker
        .func_wrap(
            "env",
            "adesh_http_read_chunk",
            |_c: wasmtime::Caller<'_, ()>, _h: i32, _p: i32, _cap: i32| -> i32 { 0 },
        )
        .ok();
    linker
        .func_wrap(
            "env",
            "adesh_http_header_get",
            |_c: wasmtime::Caller<'_, ()>,
             _h: i32,
             _np: i32,
             _nl: i32,
             _op: i32,
             _oc: i32|
             -> i32 { 0 },
        )
        .ok();

    // Optional print helpers some hybrids import.
    {
        let stdout_fd = stdout.clone();
        linker
            .func_wrap("env", "print_f64", move |x: f64| {
                stdout_fd.lock().unwrap().push_str(&format!("{x}"));
            })
            .ok();
    }
    {
        let stdout_fd = stdout.clone();
        let memory_export = memory_export.clone();
        linker
            .func_wrap(
                "env",
                "print_str",
                move |caller: wasmtime::Caller<'_, ()>, ptr: i32, len: i32| {
                    let mem = (*memory_export.lock().unwrap()).expect("memory");
                    let mut buf = vec![0u8; len.max(0) as usize];
                    let _ = mem.read(&caller, ptr as usize, &mut buf);
                    if let Ok(s) = std::str::from_utf8(&buf) {
                        stdout_fd.lock().unwrap().push_str(s);
                    }
                },
            )
            .ok();
    }
    linker
        .func_wrap("env", "alloc", |size: i32| -> i32 {
            // Bump via a high address; guest also has its own heap global under WASI.
            0x10000 + size
        })
        .ok();

    // Define any remaining imports as traps-avoiding stubs.
    for import in module.imports() {
        let module_name = import.module();
        let name = import.name();
        if linker.get(&mut store, module_name, name).is_some() {
            continue;
        }
        if let wasmtime::ExternType::Func(ft) = import.ty() {
            let results: Vec<_> = ft.results().collect();
            let _ = linker.func_new(
                module_name,
                name,
                ft.clone(),
                move |_caller, _params, results_out| {
                    for (i, ty) in results.iter().enumerate() {
                        results_out[i] = match ty {
                            wasmtime::ValType::I32 => wasmtime::Val::I32(0),
                            wasmtime::ValType::I64 => wasmtime::Val::I64(0),
                            wasmtime::ValType::F32 => wasmtime::Val::F32(0),
                            wasmtime::ValType::F64 => wasmtime::Val::F64(0),
                            _ => wasmtime::Val::I32(0),
                        };
                    }
                    Ok(())
                },
            );
        }
    }

    let instance = linker
        .instantiate(&mut store, &module)
        .expect("instantiate core");
    if let Some(ext) = instance.get_export(&mut store, "memory")
        && let Some(mem) = ext.into_memory()
    {
        *memory_export.lock().unwrap() = Some(mem);
    }
    if let Ok(func) = instance.get_typed_func::<(), ()>(&mut store, "main") {
        func.call(&mut store, ()).expect("call main");
    } else if let Ok(func) = instance.get_typed_func::<(), ()>(&mut store, "run") {
        func.call(&mut store, ()).expect("call run");
    } else {
        panic!("no main/run export");
    }
    stdout.lock().unwrap().clone()
}
