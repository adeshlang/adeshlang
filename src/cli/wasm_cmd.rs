//! `adesh wasm [inspect|validate|benchmark|report]` commands (Phases 24–26).

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::Instant;

use crate::backends::wasm::bulk_memory::module_contains_bulk_memory;
use crate::backends::wasm::compiler::LAST_WASM_OPT_REPORT;
use crate::backends::wasm::simd::module_contains_simd;
use crate::backends::wasm::tail_call::module_contains_tail_call;
use crate::backends::wasm::{WasmCompileOptions, WasmFeatureSet, WasmTargetProfile};

pub fn run_wasm_subcommand(args: &[String]) -> Result<(), String> {
    let sub = args.get(2).map(|s| s.as_str()).unwrap_or("help");
    match sub {
        "inspect" => {
            let path = args
                .get(3)
                .ok_or_else(|| "Usage: adesh wasm inspect <file.wasm>".to_string())?;
            println!("{}", inspect_wasm(path)?);
        }
        "validate" => {
            let path = args
                .get(3)
                .ok_or_else(|| "Usage: adesh wasm validate <file.wasm>".to_string())?;
            println!("{}", validate_wasm(path)?);
        }
        "benchmark" => {
            let path = args
                .get(3)
                .ok_or_else(|| "Usage: adesh wasm benchmark <file.adesh> [--target TRIPLE] [-O3]".to_string())?;
            let rest: Vec<String> = args[4..].to_vec();
            println!("{}", benchmark_adesh(path, &rest)?);
        }
        "report" => {
            if let Some(path) = args.get(3) {
                println!("{}", inspect_wasm(path)?);
            } else if let Ok(guard) = LAST_WASM_OPT_REPORT.lock() {
                match guard.as_ref() {
                    Some(text) => println!("{}", text),
                    None => {
                        return Err(
                            "No WASM optimization report available yet. Build with `--wasm-opt-report` first."
                                .into(),
                        );
                    }
                }
            }
        }
        "features" => {
            let triple = args
                .get(3)
                .map(|s| s.as_str())
                .unwrap_or("wasm32-wasip2");
            let profile = WasmTargetProfile::for_triple(triple);
            let enabled = WasmFeatureSet::default();
            print!("{}", profile.render_features_report(&enabled));
        }
        "help" | "-h" | "--help" => {
            println!(
                "adesh wasm — WebAssembly tooling\n\n\
                 Usage:\n\
                   adesh wasm inspect <file.wasm>\n\
                   adesh wasm validate <file.wasm>\n\
                   adesh wasm benchmark <file.adesh> [--target TRIPLE] [-O0|-O1|-O2|-O3|-Os|-Oz] [--features LIST]\n\
                   adesh wasm report [file.wasm]\n\
                   adesh wasm features [TRIPLE]\n"
            );
        }
        other => {
            return Err(format!(
                "Unknown wasm subcommand `{other}`\nUsage: adesh wasm [inspect|validate|benchmark|report|features]"
            ));
        }
    }
    Ok(())
}

pub fn inspect_wasm(path: &str) -> Result<String, String> {
    let bytes = fs::read(path).map_err(|e| format!("read {path}: {e}"))?;
    if bytes.len() < 8 || &bytes[0..4] != b"\0asm" {
        return Err(format!("{path}: not a WebAssembly binary"));
    }
    let version = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
    let mut out = String::new();
    out.push_str(&format!("WASM Inspect: {}\n", path));
    out.push_str(&format!("  magic:   \\0asm\n"));
    out.push_str(&format!("  version: {}\n", version));
    out.push_str(&format!("  size:    {} bytes\n", bytes.len()));
    out.push_str(&format!(
        "  simd128: {}\n",
        if module_contains_simd(&bytes) {
            "present"
        } else {
            "absent"
        }
    ));
    out.push_str(&format!(
        "  bulk-memory ops: {}\n",
        if module_contains_bulk_memory(&bytes) {
            "present"
        } else {
            "absent"
        }
    ));
    out.push_str(&format!(
        "  atomics prefix: {}\n",
        if crate::backends::wasm::atomics::module_contains_atomics(&bytes) {
            "present"
        } else {
            "absent"
        }
    ));
    out.push_str(&format!(
        "  tail-call ops: {}\n",
        if module_contains_tail_call(&bytes) {
            "present"
        } else {
            "absent"
        }
    ));
    out.push_str(&format!("  sections:\n"));
    let mut i = 8usize;
    while i + 1 < bytes.len() {
        let id = bytes[i];
        i += 1;
        let (size, n) = read_uleb(&bytes[i..]).map_err(|_| "truncated section size".to_string())?;
        i += n;
        let name = section_name(id);
        out.push_str(&format!("    - id={id} ({name}) size={size}\n"));
        i += size as usize;
        if i > bytes.len() {
            break;
        }
    }
    Ok(out)
}

pub fn validate_wasm(path: &str) -> Result<String, String> {
    let bytes = fs::read(path).map_err(|e| format!("read {path}: {e}"))?;
    if bytes.len() < 8 || &bytes[0..4] != b"\0asm" {
        return Err(format!("VALIDATE: FAIL — {path} is not a WASM binary"));
    }
    // Prefer external wasm-tools when available (independent validator).
    if let Ok(output) = Command::new("wasm-tools").args(["validate", path]).output() {
        if output.status.success() {
            return Ok(format!(
                "VALIDATE: PASS — {path} (wasm-tools)\n{}",
                String::from_utf8_lossy(&output.stdout)
            ));
        }
        return Err(format!(
            "VALIDATE: FAIL — wasm-tools:\n{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    // Fallback: structural header + section walk.
    let mut i = 8usize;
    while i + 1 < bytes.len() {
        i += 1;
        let (size, n) = read_uleb(&bytes[i..]).map_err(|_| {
            format!("VALIDATE: FAIL — truncated section at offset {i}")
        })?;
        i += n + size as usize;
        if i > bytes.len() {
            return Err("VALIDATE: FAIL — section extends past end of module".into());
        }
    }
    Ok(format!(
        "VALIDATE: PASS — {path} (structural; install wasm-tools for full validation)"
    ))
}

fn benchmark_adesh(src: &str, extra: &[String]) -> Result<String, String> {
    let mut target = "wasm32-unknown-wasi".to_string();
    let mut opt = "-O2".to_string();
    let mut features = String::new();
    let mut i = 0;
    while i < extra.len() {
        match extra[i].as_str() {
            "--target" => {
                target = extra
                    .get(i + 1)
                    .cloned()
                    .ok_or_else(|| "`--target` requires a triple".to_string())?;
                i += 2;
            }
            "-O0" | "-O1" | "-O2" | "-O3" | "-Os" | "-Oz" => {
                opt = extra[i].clone();
                i += 1;
            }
            "--features" => {
                features = extra
                    .get(i + 1)
                    .cloned()
                    .ok_or_else(|| "`--features` requires a list".to_string())?;
                i += 2;
            }
            other if other.starts_with("--features=") => {
                features = other["--features=".len()..].to_string();
                i += 1;
            }
            _ => i += 1,
        }
    }

    let tmp = tempfile_dir()?;
    let wasm = tmp.join("bench.wasm");
    let adesh = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("adesh"));
    let mut cmd = Command::new(&adesh);
    cmd.args(["build", "--target", &target, &opt, "--quiet", src, "-o"])
        .arg(&wasm);
    if !features.is_empty() {
        cmd.arg("--features").arg(&features);
    }
    let t0 = Instant::now();
    let out = cmd.output().map_err(|e| format!("spawn adesh: {e}"))?;
    let compile_ms = t0.elapsed().as_secs_f64() * 1000.0;
    if !out.status.success() {
        return Err(format!(
            "benchmark compile failed:\n{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let size = fs::metadata(&wasm).map(|m| m.len()).unwrap_or(0);
    let mut report = String::new();
    report.push_str("AdeshLang WASM Benchmark\n");
    report.push_str(&format!("  source:     {src}\n"));
    report.push_str(&format!("  target:     {target}\n"));
    report.push_str(&format!("  opt:        {opt}\n"));
    report.push_str(&format!("  features:   {}\n", if features.is_empty() { "(none)" } else { &features }));
    report.push_str(&format!("  compile_ms: {compile_ms:.3}\n"));
    report.push_str(&format!("  binary_bytes: {size}\n"));

    // Optional wasmtime run for execution time.
    if let Ok(wt) = Command::new("wasmtime").arg(&wasm).output() {
        if wt.status.success() {
            report.push_str("  execution:  PASS (wasmtime)\n");
        } else {
            report.push_str(&format!(
                "  execution:  FAIL\n{}",
                String::from_utf8_lossy(&wt.stderr)
            ));
        }
    } else {
        report.push_str("  execution:  SKIPPED_WITH_REASON (wasmtime not on PATH)\n");
    }

    let _ = WasmCompileOptions::default();
    Ok(report)
}

fn tempfile_dir() -> Result<PathBuf, String> {
    let dir = std::env::temp_dir().join(format!(
        "adesh-wasm-bench-{}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

fn section_name(id: u8) -> &'static str {
    match id {
        0 => "custom",
        1 => "type",
        2 => "import",
        3 => "function",
        4 => "table",
        5 => "memory",
        6 => "global",
        7 => "export",
        8 => "start",
        9 => "element",
        10 => "code",
        11 => "data",
        12 => "data_count",
        _ => "unknown",
    }
}

fn read_uleb(buf: &[u8]) -> Result<(u32, usize), ()> {
    let mut result = 0u32;
    let mut shift = 0;
    for (idx, b) in buf.iter().enumerate() {
        if idx > 5 {
            return Err(());
        }
        result |= ((*b as u32) & 0x7F) << shift;
        if *b & 0x80 == 0 {
            return Ok((result, idx + 1));
        }
        shift += 7;
    }
    Err(())
}
