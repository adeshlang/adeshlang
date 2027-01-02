fn main() {
    // The standalone C output object targets native AOT binaries only.
    // wasm32-unknown-unknown has no libc/POSIX headers (unistd.h), and the
    // aot_* symbols are consumed exclusively by the native codegen path
    // (symbol names emitted into generated assembly), so the object is
    // neither compilable nor needed for WebAssembly builds.
    if std::env::var("CARGO_CFG_TARGET_FAMILY").as_deref() == Ok("wasm") {
        println!("cargo:rerun-if-changed=build.rs");
        return;
    }

    println!("cargo:rerun-if-changed=src/native_output.c");
    let mut build = cc::Build::new();
    build.file("src/native_output.c").warnings(true);
    println!("cargo:rerun-if-changed=src/native_arrays.c");
    build.file("src/native_arrays.c");
    if build.get_compiler().is_like_msvc() {
        // This standalone runtime object is linked without the MSVC CRT that
        // normally supplies __security_cookie and __security_check_cookie.
        build.flag("/GS-");
    } else {
        build.flag_if_supported("-fno-stack-protector");
        build.flag_if_supported("-fno-tree-loop-distribute-patterns");
        if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("x86") {
            build.flag_if_supported("-fno-pic");
        }
    }
    // GNU link scripts pull pthread_atfork from libc_nonshared.a. The
    // standalone ELF linker consumes runtime archives without the target
    // compiler's link script, so include the target's support archive.
    if matches!(
        std::env::var("TARGET").as_deref(),
        Ok("aarch64-unknown-linux-gnu" | "riscv64gc-unknown-linux-gnu")
    ) {
        let output = build
            .get_compiler()
            .to_command()
            .arg("-print-file-name=libc_nonshared.a")
            .output()
            .expect("query target libc support archive");
        let path = std::path::PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
        if output.status.success() && path.is_absolute() && path.is_file() {
            println!("cargo:rerun-if-changed={}", path.display());
            println!(
                "cargo:rustc-link-search=native={}",
                path.parent().unwrap().display()
            );
            println!("cargo:rustc-link-lib=static=c_nonshared");
        } else {
            println!(
                "cargo:warning=target libc_nonshared.a unavailable; standalone GNU ELF links may lack pthread_atfork"
            );
        }
    }
    build.compile("adesh_native_output");
}
