//! Phase 23 — WASI Platform Integration Tests:
//! 1. Dynamic string parameters, concatenation, and string returns in WASM functions
//! 2. WASI CLI args, environment variables, stdin, and exit codes
//! 3. Capability-safe WASI filesystem (open/write/seek/read/stat/readdir + traversal protection)

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use tempfile::tempdir;
use wasmtime::{Caller, Engine, Extern, Linker, Module, Store};

fn adesh_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_adesh"))
}

#[derive(Default)]
struct WasiHostState {
    stdout: Vec<u8>,
    stdin_data: Vec<u8>,
    stdin_pos: usize,
    args: Vec<String>,
    env: Vec<String>,
    #[allow(dead_code)]
    root_dir: PathBuf,
    // fd -> (rel_path, pos, is_dir, can_write)
    fds: BTreeMap<i32, (PathBuf, u64, bool, bool)>,
    next_fd: i32,
    exit_code: Option<i32>,
}

fn sanitize_rel_path(raw: &str) -> Result<PathBuf, i32> {
    if raw.starts_with('/') || raw.starts_with('\\') || raw.contains(':') {
        return Err(76); // ENOTCAPABLE
    }
    let mut clean = PathBuf::new();
    for comp in std::path::Path::new(raw).components() {
        match comp {
            std::path::Component::Normal(p) => clean.push(p),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_) => return Err(76), // ENOTCAPABLE
        }
    }
    Ok(clean)
}

fn attach_wasi_host(linker: &mut Linker<Arc<Mutex<WasiHostState>>>) {
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "fd_write",
            |mut caller: Caller<'_, Arc<Mutex<WasiHostState>>>,
             fd: i32,
             iovs: i32,
             iovs_len: i32,
             nwritten: i32|
             -> i32 {
                let Some(Extern::Memory(mem)) = caller.get_export("memory") else {
                    return 8;
                };
                let mut payload = Vec::new();
                for i in 0..iovs_len.max(0) as usize {
                    let base = iovs.max(0) as usize + i * 8;
                    let mut pb = [0u8; 4];
                    let mut lb = [0u8; 4];
                    if mem.read(&caller, base, &mut pb).is_err()
                        || mem.read(&caller, base + 4, &mut lb).is_err()
                    {
                        return 8;
                    }
                    let ptr = u32::from_le_bytes(pb) as usize;
                    let len = u32::from_le_bytes(lb) as usize;
                    let mut buf = vec![0u8; len];
                    if mem.read(&caller, ptr, &mut buf).is_err() {
                        return 8;
                    }
                    payload.extend_from_slice(&buf);
                }
                let state_arc = caller.data().clone();
                let mut st = state_arc.lock().unwrap();
                if fd == 1 || fd == 2 {
                    st.stdout.extend_from_slice(&payload);
                } else if let Some((path, pos, is_dir, can_write)) = st.fds.get_mut(&fd) {
                    if *is_dir || !*can_write {
                        return 8;
                    }
                    let mut file_bytes = fs::read(&*path).unwrap_or_default();
                    let p = *pos as usize;
                    if p + payload.len() > file_bytes.len() {
                        file_bytes.resize(p + payload.len(), 0);
                    }
                    file_bytes[p..p + payload.len()].copy_from_slice(&payload);
                    if fs::write(&*path, &file_bytes).is_err() {
                        return 29;
                    }
                    *pos += payload.len() as u64;
                } else {
                    return 8;
                }
                let written = payload.len() as u32;
                let _ = mem.write(&mut caller, nwritten as usize, &written.to_le_bytes());
                0
            },
        )
        .unwrap();

    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "fd_read",
            |mut caller: Caller<'_, Arc<Mutex<WasiHostState>>>,
             fd: i32,
             iovs: i32,
             iovs_len: i32,
             nread: i32|
             -> i32 {
                let Some(Extern::Memory(mem)) = caller.get_export("memory") else {
                    return 8;
                };
                let state_arc = caller.data().clone();
                let mut total_read = 0usize;
                for i in 0..iovs_len.max(0) as usize {
                    let base = iovs.max(0) as usize + i * 8;
                    let mut pb = [0u8; 4];
                    let mut lb = [0u8; 4];
                    if mem.read(&caller, base, &mut pb).is_err()
                        || mem.read(&caller, base + 4, &mut lb).is_err()
                    {
                        return 8;
                    }
                    let ptr = u32::from_le_bytes(pb) as usize;
                    let len = u32::from_le_bytes(lb) as usize;
                    let chunk = {
                        let mut st = state_arc.lock().unwrap();
                        if fd == 0 {
                            let avail = &st.stdin_data[st.stdin_pos..];
                            let n = avail.len().min(len);
                            let out = avail[..n].to_vec();
                            st.stdin_pos += n;
                            out
                        } else if let Some((path, pos, is_dir, _)) = st.fds.get_mut(&fd) {
                            if *is_dir {
                                return 31;
                            }
                            let bytes = fs::read(&*path).unwrap_or_default();
                            let p = (*pos as usize).min(bytes.len());
                            let n = (bytes.len() - p).min(len);
                            let out = bytes[p..p + n].to_vec();
                            *pos += n as u64;
                            out
                        } else {
                            return 8;
                        }
                    };
                    if mem.write(&mut caller, ptr, &chunk).is_err() {
                        return 29;
                    }
                    total_read += chunk.len();
                }
                let _ = mem.write(
                    &mut caller,
                    nread as usize,
                    &(total_read as u32).to_le_bytes(),
                );
                0
            },
        )
        .unwrap();

    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "args_sizes_get",
            |mut caller: Caller<'_, Arc<Mutex<WasiHostState>>>,
             argc_ptr: i32,
             buf_sz_ptr: i32|
             -> i32 {
                let Some(Extern::Memory(mem)) = caller.get_export("memory") else {
                    return 8;
                };
                let state_arc = caller.data().clone();
                let st = state_arc.lock().unwrap();
                let argc = st.args.len() as u32;
                let buf_sz: u32 = st.args.iter().map(|a| a.len() as u32 + 1).sum();
                let _ = mem.write(&mut caller, argc_ptr as usize, &argc.to_le_bytes());
                let _ = mem.write(&mut caller, buf_sz_ptr as usize, &buf_sz.to_le_bytes());
                0
            },
        )
        .unwrap();

    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "args_get",
            |mut caller: Caller<'_, Arc<Mutex<WasiHostState>>>,
             argv_ptr: i32,
             buf_ptr: i32|
             -> i32 {
                let Some(Extern::Memory(mem)) = caller.get_export("memory") else {
                    return 8;
                };
                let state_arc = caller.data().clone();
                let args = state_arc.lock().unwrap().args.clone();
                let mut cur_buf = buf_ptr as u32;
                for (i, a) in args.iter().enumerate() {
                    let _ = mem.write(
                        &mut caller,
                        (argv_ptr as usize) + i * 4,
                        &cur_buf.to_le_bytes(),
                    );
                    let mut bytes = a.as_bytes().to_vec();
                    bytes.push(0);
                    let _ = mem.write(&mut caller, cur_buf as usize, &bytes);
                    cur_buf += bytes.len() as u32;
                }
                0
            },
        )
        .unwrap();

    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "environ_sizes_get",
            |mut caller: Caller<'_, Arc<Mutex<WasiHostState>>>,
             cnt_ptr: i32,
             buf_sz_ptr: i32|
             -> i32 {
                let Some(Extern::Memory(mem)) = caller.get_export("memory") else {
                    return 8;
                };
                let state_arc = caller.data().clone();
                let st = state_arc.lock().unwrap();
                let cnt = st.env.len() as u32;
                let buf_sz: u32 = st.env.iter().map(|e| e.len() as u32 + 1).sum();
                let _ = mem.write(&mut caller, cnt_ptr as usize, &cnt.to_le_bytes());
                let _ = mem.write(&mut caller, buf_sz_ptr as usize, &buf_sz.to_le_bytes());
                0
            },
        )
        .unwrap();

    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "environ_get",
            |mut caller: Caller<'_, Arc<Mutex<WasiHostState>>>,
             env_ptr: i32,
             buf_ptr: i32|
             -> i32 {
                let Some(Extern::Memory(mem)) = caller.get_export("memory") else {
                    return 8;
                };
                let state_arc = caller.data().clone();
                let env = state_arc.lock().unwrap().env.clone();
                let mut cur_buf = buf_ptr as u32;
                for (i, e) in env.iter().enumerate() {
                    let _ = mem.write(
                        &mut caller,
                        (env_ptr as usize) + i * 4,
                        &cur_buf.to_le_bytes(),
                    );
                    let mut bytes = e.as_bytes().to_vec();
                    bytes.push(0);
                    let _ = mem.write(&mut caller, cur_buf as usize, &bytes);
                    cur_buf += bytes.len() as u32;
                }
                0
            },
        )
        .unwrap();

    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "path_open",
            |mut caller: Caller<'_, Arc<Mutex<WasiHostState>>>,
             dirfd: i32,
             _dirflags: i32,
             path_ptr: i32,
             path_len: i32,
             oflags: i32,
             _rights_base: i64,
             _rights_inh: i64,
             _fdflags: i32,
             out_fd_ptr: i32|
             -> i32 {
                let Some(Extern::Memory(mem)) = caller.get_export("memory") else {
                    return 8;
                };
                let mut path_buf = vec![0u8; path_len.max(0) as usize];
                if mem.read(&caller, path_ptr as usize, &mut path_buf).is_err() {
                    return 29;
                }
                let Ok(path_str) = std::str::from_utf8(&path_buf) else {
                    return 28;
                };
                let rel = match sanitize_rel_path(path_str) {
                    Ok(p) => p,
                    Err(errno) => return errno,
                };
                let state_arc = caller.data().clone();
                let mut st = state_arc.lock().unwrap();
                let Some((base_dir, _, is_dir, _)) = st.fds.get(&dirfd).cloned() else {
                    return 8; // EBADF
                };
                if !is_dir {
                    return 54; // ENOTDIR
                }
                let full = base_dir.join(rel);
                let create = (oflags & 1) != 0;
                if create && !full.exists() {
                    if fs::write(&full, b"").is_err() {
                        return 29;
                    }
                } else if !full.exists() {
                    return 44; // ENOENT
                }
                let fd = st.next_fd;
                st.next_fd += 1;
                st.fds.insert(fd, (full, 0, false, true));
                let _ = mem.write(&mut caller, out_fd_ptr as usize, &fd.to_le_bytes());
                0
            },
        )
        .unwrap();

    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "fd_close",
            |caller: Caller<'_, Arc<Mutex<WasiHostState>>>, fd: i32| -> i32 {
                let state_arc = caller.data().clone();
                let mut st = state_arc.lock().unwrap();
                if fd <= 3 || st.fds.remove(&fd).is_none() {
                    return 8;
                }
                0
            },
        )
        .unwrap();

    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "fd_seek",
            |mut caller: Caller<'_, Arc<Mutex<WasiHostState>>>,
             fd: i32,
             offset: i64,
             whence: i32,
             newoffset_ptr: i32|
             -> i32 {
                let Some(Extern::Memory(mem)) = caller.get_export("memory") else {
                    return 8;
                };
                let state_arc = caller.data().clone();
                let mut st = state_arc.lock().unwrap();
                let Some((path, pos, is_dir, _)) = st.fds.get_mut(&fd) else {
                    return 8;
                };
                if *is_dir {
                    return 31;
                }
                let len = fs::metadata(&*path).map(|m| m.len()).unwrap_or(0) as i64;
                let new_pos = match whence {
                    0 => offset,
                    1 => (*pos as i64) + offset,
                    2 => len + offset,
                    _ => return 28,
                }
                .max(0) as u64;
                *pos = new_pos;
                let _ = mem.write(&mut caller, newoffset_ptr as usize, &new_pos.to_le_bytes());
                0
            },
        )
        .unwrap();

    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "fd_filestat_get",
            |mut caller: Caller<'_, Arc<Mutex<WasiHostState>>>, fd: i32, buf_ptr: i32| -> i32 {
                let Some(Extern::Memory(mem)) = caller.get_export("memory") else {
                    return 8;
                };
                let state_arc = caller.data().clone();
                let st = state_arc.lock().unwrap();
                let Some((path, _, _, _)) = st.fds.get(&fd) else {
                    return 8;
                };
                let size = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
                let mut buf = [0u8; 64];
                buf[32..40].copy_from_slice(&size.to_le_bytes());
                let _ = mem.write(&mut caller, buf_ptr as usize, &buf);
                0
            },
        )
        .unwrap();

    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "fd_readdir",
            |mut caller: Caller<'_, Arc<Mutex<WasiHostState>>>,
             fd: i32,
             buf_ptr: i32,
             buf_len: i32,
             _cookie: i64,
             bufused_ptr: i32|
             -> i32 {
                let Some(Extern::Memory(mem)) = caller.get_export("memory") else {
                    return 8;
                };
                let state_arc = caller.data().clone();
                let st = state_arc.lock().unwrap();
                let Some((path, _, is_dir, _)) = st.fds.get(&fd) else {
                    return 8;
                };
                if !*is_dir {
                    return 54;
                }
                let mut names = Vec::new();
                if let Ok(rd) = fs::read_dir(path) {
                    for e in rd.flatten() {
                        if let Some(n) = e.file_name().to_str() {
                            names.push(n.to_string());
                        }
                    }
                }
                names.sort();
                let joined = names.join(",");
                let bytes = joined.as_bytes();
                let n = bytes.len().min(buf_len.max(0) as usize);
                let _ = mem.write(&mut caller, buf_ptr as usize, &bytes[..n]);
                let _ = mem.write(&mut caller, bufused_ptr as usize, &(n as u32).to_le_bytes());
                0
            },
        )
        .unwrap();

    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "proc_exit",
            |caller: Caller<'_, Arc<Mutex<WasiHostState>>>, code: i32| {
                let state_arc = caller.data().clone();
                state_arc.lock().unwrap().exit_code = Some(code);
            },
        )
        .unwrap();
}

fn compile_and_run_wasi(src: &str, state: WasiHostState) -> WasiHostState {
    let dir = tempdir().unwrap();
    let src_path = dir.path().join("main.adesh");
    let wasm_path = dir.path().join("main.wasm");
    fs::write(&src_path, src).unwrap();
    let out = Command::new(adesh_bin())
        .args(["build", "--target", "wasm32-unknown-wasi", "--quiet"])
        .arg(&src_path)
        .arg("-o")
        .arg(&wasm_path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "build failed:\n{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let engine = Engine::default();
    let module = Module::from_file(&engine, &wasm_path).unwrap();
    let mut linker = Linker::new(&engine);
    attach_wasi_host(&mut linker);
    let shared = Arc::new(Mutex::new(state));
    let mut store = Store::new(&engine, shared.clone());
    let inst = linker.instantiate(&mut store, &module).unwrap();
    inst.get_typed_func::<(), ()>(&mut store, "main")
        .unwrap()
        .call(&mut store, ())
        .unwrap();
    let guard = shared.lock().unwrap();
    WasiHostState {
        stdout: guard.stdout.clone(),
        exit_code: guard.exit_code,
        ..Default::default()
    }
}

#[test]
fn wasi_dynamic_string_params_concat_and_returns() {
    let src = r#"
fn make_greeting(prefix: string, target: string) -> string {
  return prefix + "-" + target;
}
fn echo_pair(a: string, b: string) {
  print(a);
  print(":");
  print(b);
}
fn main() {
  let g: string = make_greeting("hello", "phase23");
  echo_pair(g, "ok");
}
"#;
    let res = compile_and_run_wasi(src, WasiHostState::default());
    let stdout = String::from_utf8(res.stdout).unwrap().replace('\n', "");
    assert_eq!(stdout, "hello-phase23:ok");
}

#[test]
fn wasi_cli_args_environ_stdin_and_exit() {
    let src = r#"
fn main() {
  let argc = __wasi_args_count();
  let a0 = __wasi_arg_get(0);
  let a1 = __wasi_arg_get(1);
  let ec = __wasi_environ_count();
  let e0 = __wasi_environ_get(0);
  let inp = __wasi_stdin_read(32);
  print("argc=");
  print(argc);
  print(" a0=");
  print(a0);
  print(" a1=");
  print(a1);
  print(" ec=");
  print(ec);
  print(" e0=");
  print(e0);
  print(" in=");
  print(inp);
  __wasi_exit(0);
}
"#;
    let state = WasiHostState {
        args: vec!["adesh-app".into(), "--flag".into()],
        env: vec!["ADESH_ENV=prod".into()],
        stdin_data: b"stdin-ok".to_vec(),
        next_fd: 4,
        ..Default::default()
    };
    let res = compile_and_run_wasi(src, state);
    let stdout = String::from_utf8(res.stdout).unwrap().replace('\n', "");
    assert!(stdout.contains("argc=2"), "{stdout}");
    assert!(stdout.contains("a0=adesh-app"), "{stdout}");
    assert!(stdout.contains("a1=--flag"), "{stdout}");
    assert!(stdout.contains("ec=1"), "{stdout}");
    assert!(stdout.contains("e0=ADESH_ENV=prod"), "{stdout}");
    assert!(stdout.contains("in=stdin-ok"), "{stdout}");
    assert_eq!(res.exit_code, Some(0));
}

#[test]
fn wasi_filesystem_capabilities_and_traversal_protection() {
    let sandbox = tempdir().unwrap();
    let mut fds = BTreeMap::new();
    fds.insert(3, (sandbox.path().to_path_buf(), 0, true, false));

    let src = r#"
fn main() {
  let fd = __wasi_fs_open(3, "note.txt", 1);
  let nw = __wasi_fs_write(fd, "hello-wasi-fs");
  let _sk = __wasi_fs_seek(fd, 0, 0);
  let content = __wasi_fs_read(fd, 64);
  let sz = __wasi_fs_size(fd);
  let cl = __wasi_fs_close(fd);
  let ls = __wasi_fs_readdir(3);
  let esc = __wasi_fs_open(3, "../escape.txt", 0);
  let abs = __wasi_fs_open(3, "/etc/passwd", 0);
  print("nw=");
  print(nw);
  print(" body=");
  print(content);
  print(" sz=");
  print(sz);
  print(" cl=");
  print(cl);
  print(" ls=");
  print(ls);
  print(" esc=");
  print(esc);
  print(" abs=");
  print(abs);
}
"#;
    let state = WasiHostState {
        root_dir: sandbox.path().to_path_buf(),
        fds,
        next_fd: 4,
        ..Default::default()
    };
    let res = compile_and_run_wasi(src, state);
    let stdout = String::from_utf8(res.stdout).unwrap().replace('\n', "");
    assert!(stdout.contains("nw=13"), "{stdout}");
    assert!(stdout.contains("body=hello-wasi-fs"), "{stdout}");
    assert!(stdout.contains("sz=13"), "{stdout}");
    assert!(stdout.contains("cl=0"), "{stdout}");
    assert!(stdout.contains("ls=note.txt"), "{stdout}");
    assert!(stdout.contains("esc=-76"), "{stdout}");
    assert!(stdout.contains("abs=-76"), "{stdout}");
}
