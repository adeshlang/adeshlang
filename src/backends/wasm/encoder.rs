use std::vec::Vec;

pub fn write_u32_leb(mut v: u32, out: &mut Vec<u8>) {
    loop {
        let mut b = (v & 0x7F) as u8;
        v >>= 7;
        if v != 0 {
            b |= 0x80;
        }
        out.push(b);
        if v == 0 {
            break;
        }
    }
}

pub fn write_i32_leb(mut v: i32, out: &mut Vec<u8>) {
    loop {
        let byte = (v & 0x7F) as u8;
        v >>= 7;
        let sign_bit = (byte & 0x40) != 0;
        if (v == 0 && !sign_bit) || (v == -1 && sign_bit) {
            out.push(byte);
            break;
        } else {
            out.push(byte | 0x80);
        }
    }
}

pub fn encode_type_section(func_sigs: &[(Vec<u8>, Option<u8>)]) -> Vec<u8> {
    let mut payload = Vec::new();
    write_u32_leb(func_sigs.len() as u32, &mut payload);
    for (params, ret) in func_sigs {
        payload.push(0x60);
        write_u32_leb(params.len() as u32, &mut payload);
        for p in params {
            payload.push(*p);
        }
        match ret {
            Some(t) => {
                payload.push(0x01);
                payload.push(*t);
            }
            None => payload.push(0x00),
        }
    }
    let mut sec = Vec::new();
    sec.push(0x01);
    write_u32_leb(payload.len() as u32, &mut sec);
    sec.extend(payload);
    sec
}

pub fn encode_import_section(uses_dates: bool) -> Vec<u8> {
    encode_import_section_ex(uses_dates, false)
}

fn push_env_import(payload: &mut Vec<u8>, name: &[u8], type_idx: u32) {
    let module = b"env";
    write_u32_leb(module.len() as u32, payload);
    payload.extend(module);
    write_u32_leb(name.len() as u32, payload);
    payload.extend(name);
    payload.push(0x00);
    write_u32_leb(type_idx, payload);
}

fn push_net_host_imports(payload: &mut Vec<u8>) {
    use super::net_host::{
        NET_IMPORT_NAMES, TYPE_HTTP_REQUEST, TYPE_I32_I32, TYPE_I32_VOID, TYPE_I32X2_I32,
        TYPE_I32X2_VOID, TYPE_I32X3_I32, TYPE_I32X4_I32, TYPE_I32X5_I32,
    };
    // Order must match net_host::NET_IMPORT_NAMES / NetHostIndices::from_base.
    let types = [
        TYPE_HTTP_REQUEST, // request
        TYPE_I32_I32,      // status
        TYPE_I32_I32,      // body_len
        TYPE_I32X4_I32,    // read_body
        TYPE_I32X5_I32,    // header_get
        TYPE_I32_VOID,     // free
        TYPE_I32_VOID,     // cancel
        TYPE_I32X2_I32,    // ws_connect
        TYPE_I32X4_I32,    // ws_send_text (handle,ptr,len,flags)->i32 — use 4xi32
        TYPE_I32X4_I32,    // ws_recv_text (handle,out,cap,flags)->i32
        TYPE_I32X2_VOID,   // ws_close
        TYPE_HTTP_REQUEST, // request_start
        TYPE_I32_I32,      // poll
        TYPE_I32X3_I32,    // read_chunk
    ];
    debug_assert_eq!(types.len(), NET_IMPORT_NAMES.len());
    for (name, ty) in NET_IMPORT_NAMES.iter().zip(types.iter()) {
        push_env_import(payload, name.as_bytes(), *ty);
    }
}

pub fn encode_import_section_ex(uses_dates: bool, uses_http_host: bool) -> Vec<u8> {
    let mut payload = Vec::new();
    // Import count: print_f64, print_str, alloc, concat2, file_write_str
    // + optional date_op + optional net host ABI (11 imports)
    let mut n = 5u32;
    if uses_dates {
        n += 1;
    }
    if uses_http_host {
        n += super::net_host::NET_IMPORT_COUNT;
    }
    write_u32_leb(n, &mut payload);
    push_env_import(&mut payload, b"print_f64", 0);
    push_env_import(&mut payload, b"print_str", 1);
    push_env_import(&mut payload, b"alloc", 3);
    push_env_import(&mut payload, b"concat2", 4);
    push_env_import(&mut payload, b"file_write_str", 6);
    if uses_dates {
        push_env_import(&mut payload, b"date_op", 8);
    }
    if uses_http_host {
        push_net_host_imports(&mut payload);
    }
    let mut sec = Vec::new();
    sec.push(0x02);
    write_u32_leb(payload.len() as u32, &mut sec);
    sec.extend(payload);
    sec
}

/// Import section for a module that runs on a WASI Preview 1 host.
///
/// `fd_write` is always imported. When `uses_http_host` is set, the Phase 21.x
/// `env.*` networking ABI is imported alongside WASI so Fetch/WebSocket work
/// under a host that provides them (Node/wasmtime test harness).
pub fn encode_wasi_import_section() -> Vec<u8> {
    encode_wasi_import_section_ex(false)
}

pub fn encode_wasi_import_section_ex(uses_http_host: bool) -> Vec<u8> {
    encode_wasi_import_section_full(uses_http_host, false, false, false)
}

pub fn encode_wasi_import_section_full(
    uses_http_host: bool,
    uses_clock: bool,
    uses_random: bool,
    uses_exit: bool,
) -> Vec<u8> {
    encode_wasi_import_section_p23(
        uses_http_host,
        uses_clock,
        uses_random,
        uses_exit,
        false,
        false,
        false,
    )
}

pub fn encode_wasi_import_section_p23(
    uses_http_host: bool,
    uses_clock: bool,
    uses_random: bool,
    uses_exit: bool,
    uses_args: bool,
    uses_environ: bool,
    uses_fs: bool,
) -> Vec<u8> {
    let mut payload = Vec::new();
    let n = 1u32
        + u32::from(uses_clock)
        + u32::from(uses_random)
        + u32::from(uses_exit)
        + if uses_args { 2 } else { 0 }
        + if uses_environ { 2 } else { 0 }
        + if uses_fs { 6 } else { 0 }
        + if uses_http_host {
            super::net_host::NET_IMPORT_COUNT
        } else {
            0
        };
    write_u32_leb(n, &mut payload);
    let push_wasi = |payload: &mut Vec<u8>, name: &[u8], ty: u32| {
        let module = b"wasi_snapshot_preview1";
        write_u32_leb(module.len() as u32, payload);
        payload.extend(module);
        write_u32_leb(name.len() as u32, payload);
        payload.extend(name);
        payload.push(0x00); // function
        write_u32_leb(ty, payload);
    };
    push_wasi(&mut payload, b"fd_write", 4); // (i32,i32,i32,i32)->i32
    if uses_clock {
        push_wasi(&mut payload, b"clock_time_get", 14); // (i32,i64,i32)->i32
    }
    if uses_random {
        push_wasi(&mut payload, b"random_get", 5); // (i32,i32)->i32
    }
    if uses_exit {
        push_wasi(&mut payload, b"proc_exit", 10); // (i32)->()
    }
    if uses_args {
        push_wasi(&mut payload, b"args_sizes_get", 5); // (i32,i32)->i32
        push_wasi(&mut payload, b"args_get", 5); // (i32,i32)->i32
    }
    if uses_environ {
        push_wasi(&mut payload, b"environ_sizes_get", 5); // (i32,i32)->i32
        push_wasi(&mut payload, b"environ_get", 5); // (i32,i32)->i32
    }
    if uses_fs {
        push_wasi(&mut payload, b"fd_read", 4); // (i32,i32,i32,i32)->i32
        push_wasi(&mut payload, b"path_open", 15); // (i32,i32,i32,i32,i32,i64,i64,i32,i32)->i32
        push_wasi(&mut payload, b"fd_close", 3); // (i32)->i32
        push_wasi(&mut payload, b"fd_seek", 16); // (i32,i64,i32,i32)->i32
        push_wasi(&mut payload, b"fd_filestat_get", 5); // (i32,i32)->i32
        push_wasi(&mut payload, b"fd_readdir", 17); // (i32,i32,i32,i64,i32)->i32
    }
    if uses_http_host {
        push_net_host_imports(&mut payload);
    }
    let mut sec = Vec::new();
    sec.push(0x02);
    write_u32_leb(payload.len() as u32, &mut sec);
    sec.extend(payload);
    sec
}

pub fn encode_function_section(func_types: &[u32]) -> Vec<u8> {
    let mut payload = Vec::new();
    write_u32_leb(func_types.len() as u32, &mut payload);
    for t in func_types {
        write_u32_leb(*t, &mut payload);
    }
    let mut sec = Vec::new();
    sec.push(0x03);
    write_u32_leb(payload.len() as u32, &mut sec);
    sec.extend(payload);
    sec
}

pub fn encode_export_section(main_index: u32, malloc_index: u32, export_memory: bool) -> Vec<u8> {
    encode_export_section_ex(main_index, malloc_index, None, export_memory)
}

pub fn encode_export_section_ex(
    main_index: u32,
    malloc_index: u32,
    cabi_realloc_index: Option<u32>,
    export_memory: bool,
) -> Vec<u8> {
    let mut payload = Vec::new();
    // Exports: main, malloc, [cabi_realloc], [memory], __heap
    let count =
        3 + if cabi_realloc_index.is_some() { 1 } else { 0 } + if export_memory { 1 } else { 0 };
    write_u32_leb(count, &mut payload);

    // export function "main"
    let name = b"main";
    write_u32_leb(name.len() as u32, &mut payload);
    payload.extend(name);
    payload.push(0x00); // func kind
    write_u32_leb(main_index, &mut payload);

    // export function "malloc" (the allocator behind the ABI's `alloc`)
    let mname = b"malloc";
    write_u32_leb(mname.len() as u32, &mut payload);
    payload.extend(mname);
    payload.push(0x00); // func kind
    write_u32_leb(malloc_index, &mut payload);

    if let Some(cabi_idx) = cabi_realloc_index {
        let cname = b"cabi_realloc";
        write_u32_leb(cname.len() as u32, &mut payload);
        payload.extend(cname);
        payload.push(0x00); // func kind
        write_u32_leb(cabi_idx, &mut payload);
    }

    if export_memory {
        let mem_name = b"memory";
        write_u32_leb(mem_name.len() as u32, &mut payload);
        payload.extend(mem_name);
        payload.push(0x02); // memory kind
        write_u32_leb(0, &mut payload); // memory 0
    }

    // Mutable bump pointer. The Node loader must start JS alloc/concat here so
    // heap writes cannot overwrite string data that extends past 2048.
    let heap_name = b"__heap";
    write_u32_leb(heap_name.len() as u32, &mut payload);
    payload.extend(heap_name);
    payload.push(0x03); // global kind
    write_u32_leb(0, &mut payload); // global 0
    let mut sec = Vec::new();
    sec.push(0x07);
    write_u32_leb(payload.len() as u32, &mut sec);
    sec.extend(payload);
    sec
}

/// Encode a code section.
///
/// Each entry is `(i32_locals, i64_locals, f64_locals, body)`. Locals are
/// declared in that order, so local indices continue after the parameters.
pub fn encode_code_section(funcs: &[(u32, u32, u32, Vec<u8>)]) -> Vec<u8> {
    let mut payload = Vec::new();
    write_u32_leb(funcs.len() as u32, &mut payload);
    for (local_i32_count, local_i64_count, local_f64_count, body) in funcs {
        let mut func = Vec::new();
        let mut group_count = 0u32;
        let mut locals = Vec::new();
        if *local_i32_count > 0 {
            group_count += 1;
        }
        if *local_i64_count > 0 {
            group_count += 1;
        }
        if *local_f64_count > 0 {
            group_count += 1;
        }
        if group_count == 0 {
            func.push(0x00);
        } else {
            write_u32_leb(group_count, &mut locals);
            if *local_i32_count > 0 {
                write_u32_leb(*local_i32_count, &mut locals);
                locals.push(0x7F);
            }
            if *local_i64_count > 0 {
                write_u32_leb(*local_i64_count, &mut locals);
                locals.push(0x7E);
            }
            if *local_f64_count > 0 {
                write_u32_leb(*local_f64_count, &mut locals);
                locals.push(0x7C);
            }
            func.extend(locals);
        }
        func.extend(body.iter());
        func.push(0x0B);
        let mut body_buf = Vec::new();
        write_u32_leb(func.len() as u32, &mut body_buf);
        body_buf.extend(func);
        payload.extend(body_buf);
    }
    let mut sec = Vec::new();
    sec.push(0x0A);
    write_u32_leb(payload.len() as u32, &mut sec);
    sec.extend(payload);
    sec
}

pub fn encode_memory_section(min_pages: u32) -> Vec<u8> {
    encode_memory_section_ex(min_pages, None, false)
}

/// Encode the memory section.
///
/// When `shared` is true, WebAssembly threads require a declared maximum
/// (`limits` flag `0x02` or `0x03`). Callers must supply `max_pages`.
pub fn encode_memory_section_ex(min_pages: u32, max_pages: Option<u32>, shared: bool) -> Vec<u8> {
    let mut payload = Vec::new();
    write_u32_leb(1, &mut payload); // one memory
    if shared {
        let max = max_pages.unwrap_or(min_pages.max(256));
        // flags: has_max | shared  => 0x03
        payload.push(0x03);
        write_u32_leb(min_pages, &mut payload);
        write_u32_leb(max.max(min_pages), &mut payload);
    } else if let Some(max) = max_pages {
        payload.push(0x01); // has max, not shared
        write_u32_leb(min_pages, &mut payload);
        write_u32_leb(max.max(min_pages), &mut payload);
    } else {
        payload.push(0x00); // min only
        write_u32_leb(min_pages, &mut payload);
    }
    let mut sec = Vec::new();
    sec.push(0x05);
    write_u32_leb(payload.len() as u32, &mut sec);
    sec.extend(payload);
    sec
}

/// Two mutable `i32` globals:
/// - global 0: `__heap` (bump pointer)
/// - global 1: `__free_head` (free-list head, 0 = empty)
pub fn encode_global_section(heap_start: u32) -> Vec<u8> {
    let mut payload = Vec::new();
    write_u32_leb(2, &mut payload);
    // global 0: __heap
    payload.push(0x7F); // i32
    payload.push(0x01); // mutable
    payload.push(0x41); // i32.const
    write_i32_leb(heap_start as i32, &mut payload);
    payload.push(0x0B); // end
    // global 1: __free_head = 0
    payload.push(0x7F); // i32
    payload.push(0x01); // mutable
    payload.push(0x41); // i32.const
    write_i32_leb(0, &mut payload);
    payload.push(0x0B); // end
    let mut sec = Vec::new();
    sec.push(0x06);
    write_u32_leb(payload.len() as u32, &mut sec);
    sec.extend(payload);
    sec
}

pub fn encode_data_section(segments: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut payload = Vec::new();
    write_u32_leb(segments.len() as u32, &mut payload);
    for (offset, bytes) in segments {
        write_u32_leb(0, &mut payload); // memory index 0
        // offset expr: i32.const <offset>; end
        payload.push(0x41);
        write_u32_leb(*offset, &mut payload);
        payload.push(0x0B);
        write_u32_leb(bytes.len() as u32, &mut payload);
        payload.extend(bytes);
    }
    let mut sec = Vec::new();
    sec.push(0x0B);
    write_u32_leb(payload.len() as u32, &mut sec);
    sec.extend(payload);
    sec
}
