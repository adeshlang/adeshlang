//! OS API Router — automatically routes undefined symbols to the correct system DLL
//! for each target platform, based on the actual symbol databases for each OS.
//!
//! This is the single authoritative source for DLL/library routing in the linker.
//! Replaces all ad-hoc prefix-heuristic checks scattered across resolver.rs,
//! linker.rs, and pe/import.rs.
//!
//! Design:
//!  1. After all archives are resolved, call `OsApiRouter::classify()` on each remaining
//!     undefined symbol.
//!  2. `classify()` returns `SymbolRoute` — either a DLL import, a CRT stub, an intrinsic,
//!     or a hard undefined error.
//!  3. The PE emitter consumes the `DllImport` routes directly for the import table.

use crate::target::{ObjectFormat, Target};
use std::collections::HashSet;
use std::sync::LazyLock;

/// O(1) membership test for one exact DLL export table.
///
/// `clean` has its leading underscores stripped; `raw` keeps them (several
/// tables also list `__`-prefixed MSVC specials). Building the set once per
/// table removes the two linear scans per symbol the previous implementation
/// performed.
fn in_set(table: &HashSet<&'static str>, clean: &str, raw: &str) -> bool {
    table.contains(clean) || (raw != clean && table.contains(raw))
}

/// Where to route an unresolved symbol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SymbolRoute {
    /// Symbol lives in a system shared library — add to the import set.
    /// `is_data` marks data objects (ELF: no function stub may be
    /// synthesized for them; see `is_libc_data_symbol`).
    DllImport {
        dll: &'static str,
        name: String,
        is_data: bool,
    },
    /// Symbol is a compiler intrinsic — emit inline code.
    Intrinsic,
    /// Symbol is an internal Rust/Adesh runtime detail — skip (dead code).
    InternalRuntime,
    /// Symbol is an MSVC/PE linker special symbol — synthesize stub.
    LinkerSynthesized,
    /// Symbol is a CRT startup special — synthesize startup thunk.
    CrtStartup,
    /// Truly undefined — should be a link error.
    Undefined,
}

/// OS API Router — classifies an unresolved symbol for a given target.
pub struct OsApiRouter;

impl OsApiRouter {
    /// Classify an unresolved symbol for the given target.
    /// Returns the `SymbolRoute` that the linker should follow.
    pub fn classify(raw_name: &str, target: &Target) -> SymbolRoute {
        match target.format {
            ObjectFormat::Pe => Self::classify_windows(raw_name),
            ObjectFormat::Elf => Self::classify_elf(raw_name, target),
            ObjectFormat::MachO => Self::classify_macho(raw_name),
            _ => SymbolRoute::Undefined,
        }
    }

    /// Returns true if this symbol is an internal Rust/Adesh runtime detail
    /// that should never appear in a DLL import table.
    pub fn is_internal(name: &str) -> bool {
        if Self::is_adesh_runtime_symbol(name) {
            return false;
        }
        // Rust mangled symbols: legacy (_ZN... / ZN...) and v0 RFC 2603 (_R... / R_...)
        if name.starts_with("_ZN")
            || name.starts_with("ZN")
            || name.starts_with("_R")
            || name.starts_with("R_")
        {
            return true;
        }
        // MSVC mangled (starts with ??)
        if name.starts_with("??") {
            // ??_7type_info@@6B@ is synthesized as an .rdata vtable on PE, not dead internal
            if name == "??_7type_info@@6B@" {
                return false;
            }
            return true;
        }
        // Rust/adesh internal prefixes and compiler alloc shims
        if name.starts_with("__rust")
            || name.starts_with("___rust")
            || name.starts_with("rust_")
            || name.starts_with("_rust_")
            || name.contains("__rust_")
            || name.contains("___rust")
            || name.contains("rust_eh_")
            || name.contains("rust_begin_unwind")
            || name.contains("rust_panic")
            || name.starts_with("anon.")
        {
            return true;
        }
        // Rust closure/const name-mangling markers
        if name.contains("$u7b$")
            || name.contains("$LT$")
            || name.contains("$GT$")
            || name.contains("..")
        {
            return true;
        }
        // Linker-generated, Mach-O section, or object-file private symbols
        if name.starts_with('$')
            || name.starts_with('.')
            || name.starts_with("__func__")
            || name.starts_with("__apple_")
            || name.starts_with("__debug_")
            || name.starts_with("__eh_frame")
            || name.starts_with("__literal")
            || name.starts_with("__text")
            || name.starts_with("__data")
            || name.starts_with("__cstring")
            || name.starts_with("__cmdline")
            || name.starts_with("_tlv_")
            || name.starts_with("__tlv_")
        {
            // dyld's TLV bootstrap accessor and thread-local destructor
            // registrar are real libSystem exports, not linker-private
            // `__tlv_*` section symbols. Carving them out lets classify_macho
            // route them as DllImports so descriptor thunks and Rust std
            // `thread_local!` bind under real dyld (Phase 16/20 TLV host gates).
            if matches!(
                name,
                "__tlv_bootstrap"
                    | "_tlv_bootstrap"
                    | "tlv_bootstrap"
                    | "__tlv_atexit"
                    | "_tlv_atexit"
                    | "tlv_atexit"
            ) {
                return false;
            }
            return true;
        }
        false
    }

    /// Returns true if an *undefined* symbol is a toolchain-internal detail that
    /// may be stubbed without changing program behaviour (mangled Rust/MSVC
    /// names, RTTI/EH tables and object-private symbols that are only ever
    /// address-taken from dead code).
    ///
    /// Adesh runtime entry points (`aot_*`, `adesh_*`) are deliberately excluded.
    /// They are required application symbols: when the runtime library does not
    /// define one, the link must fail instead of silently producing a binary
    /// that faults on the first call.
    pub fn is_stubbable_internal(name: &str) -> bool {
        if Self::is_adesh_runtime_symbol(name) {
            return false;
        }
        Self::is_internal(name)
    }

    /// Strictly anchored internal-name test: Rust and MSVC/Adesh mangled
    /// identities only.
    ///
    /// Unlike [`Self::is_internal`], this never matches on a loose substring
    /// (for example `..`), so a genuinely unknown application symbol is not
    /// misclassified as toolchain-internal and silently stubbed.
    pub fn is_mangled_internal(name: &str) -> bool {
        let n = name
            .strip_prefix("__imp_")
            .or_else(|| name.strip_prefix("_imp_"))
            .unwrap_or(name);
        // Rust legacy (_ZN.../ZN...) and v0 (R_.../_R...) mangling.
        if n.starts_with("_ZN") || n.starts_with("ZN") || n.starts_with("_R") || n.starts_with("R_")
        {
            return true;
        }
        // MSVC C++ mangling.
        if n.starts_with("??") {
            return true;
        }
        // Rust/Adesh runtime internals and compiler-local labels.
        n.starts_with("__rust")
            || n.starts_with("___rust")
            || n.starts_with("rust_")
            || n.starts_with("_rust_")
            || n.starts_with("anon.")
            || n.starts_with("__func__")
            || n.starts_with('$')
            || n.starts_with('.')
    }

    /// Returns true for Adesh compiler/runtime ABI entry points.
    pub fn is_adesh_runtime_symbol(name: &str) -> bool {
        let clean = name
            .strip_prefix("__imp_")
            .or_else(|| name.strip_prefix("_imp_"))
            .unwrap_or(name);
        clean.starts_with("aot_") || clean.starts_with("adesh_") || clean.starts_with("__adesh_")
    }

    // ─── Windows / PE ──────────────────────────────────────────────────────────

    fn classify_windows(raw: &str) -> SymbolRoute {
        // Strip import prefixes to get the base symbol name
        let name = raw
            .strip_prefix("__imp_")
            .or_else(|| raw.strip_prefix("_imp_"))
            .unwrap_or(raw);
        let clean = name.trim_start_matches('_');

        // ── 0. MSVC RTTI type_info vftable: synthesized in .rdata on PE ──────
        if name == "??_7type_info@@6B@" || raw == "??_7type_info@@6B@" {
            return SymbolRoute::LinkerSynthesized;
        }

        // ── 1. Internal / dead-code symbols — never become imports ──────────
        if Self::is_internal(raw) || Self::is_internal(name) || Self::is_internal(clean) {
            return SymbolRoute::InternalRuntime;
        }

        // ── 2. Compiler intrinsics ───────────────────────────────────────────
        if crate::intrinsics::IntrinsicsEngine::is_intrinsic(raw)
            || crate::intrinsics::IntrinsicsEngine::is_intrinsic(name)
            || crate::intrinsics::IntrinsicsEngine::is_intrinsic(clean)
        {
            return SymbolRoute::Intrinsic;
        }

        // ── 3. PE/MSVC/ELF linker-synthesized specials ───────────────────────
        if matches!(
            clean,
            "fltused"
                | "tls_index"
                | "tls_used"
                | "load_config_used"
                | "ImageBase"
                | "dso_handle"
                | "ehdr_start"
        ) || matches!(
            name,
            "_fltused"
                | "_tls_index"
                | "_tls_used"
                | "_load_config_used"
                | "__ImageBase"
                | "__dso_handle"
                | "__ehdr_start"
                | "_GLOBAL_OFFSET_TABLE_"
        ) {
            return SymbolRoute::LinkerSynthesized;
        }

        // ── 4. CRT startup thunks ────────────────────────────────────────────
        if matches!(
            clean,
            "mainCRTStartup" | "WinMainCRTStartup" | "wmainCRTStartup" | "wWinMainCRTStartup"
        ) || matches!(name, "mainCRTStartup" | "_mainCRTStartup")
        {
            return SymbolRoute::CrtStartup;
        }

        // ── 5. Windows system DLLs — route by actual symbol database ─────────
        if let Some(dll) = Self::windows_dll_for(name) {
            return SymbolRoute::DllImport {
                dll,
                name: name.to_string(),
                is_data: false,
            };
        }
        if let Some(dll) = Self::windows_dll_for(clean) {
            return SymbolRoute::DllImport {
                dll,
                name: clean.to_string(),
                is_data: false,
            };
        }

        SymbolRoute::Undefined
    }

    /// Maps a symbol name (with or without leading `_`, or `__imp_`) to the Windows DLL
    /// that exports it. Returns `None` if the symbol is not a known Windows API / CRT export.
    ///
    /// Priority: exact match tables first, then prefix rules, then CRT fallback.
    pub fn windows_dll_for(sym: &str) -> Option<&'static str> {
        let raw = sym
            .strip_prefix("__imp_")
            .or_else(|| sym.strip_prefix("_imp_"))
            .unwrap_or(sym);
        let clean = raw.trim_start_matches('_');

        if clean.is_empty() || Self::is_internal(raw) || Self::is_internal(clean) {
            return None;
        }

        // ── Exact-match: ntdll.dll ──────────────────────────────────────────
        const NTDLL_EXACT: &[&str] = &[
            "NtReadFile",
            "NtWriteFile",
            "NtCreateNamedPipeFile",
            "NtOpenFile",
            "RtlNtStatusToDosError",
            "NtClose",
            "NtSetInformationFile",
            "NtQueryInformationFile",
            "NtCreateFile",
            "NtDeviceIoControlFile",
            "NtCancelIoFileEx",
            "NtQueryVolumeInformationFile",
        ];
        static NTDLL_SET: LazyLock<HashSet<&'static str>> =
            LazyLock::new(|| NTDLL_EXACT.iter().copied().collect());
        if in_set(&NTDLL_SET, clean, raw) {
            return Some("ntdll.dll");
        }

        // ── Exact-match: kernelbase.dll ──────────────────────────────────────
        const KERNELBASE_EXACT: &[&str] =
            &["WaitOnAddress", "WakeByAddressAll", "WakeByAddressSingle"];
        static KERNELBASE_SET: LazyLock<HashSet<&'static str>> =
            LazyLock::new(|| KERNELBASE_EXACT.iter().copied().collect());
        if in_set(&KERNELBASE_SET, clean, raw) {
            return Some("kernelbase.dll");
        }

        // ── Exact-match: userenv.dll ─────────────────────────────────────────
        if clean == "GetUserProfileDirectoryW" || raw == "GetUserProfileDirectoryW" {
            return Some("userenv.dll");
        }

        // ── Exact-match: bcryptprimitives.dll ────────────────────────────────
        if clean == "ProcessPrng" || raw == "ProcessPrng" {
            return Some("bcryptprimitives.dll");
        }

        // ── Exact-match: crypt32.dll — cert store / PFX / ASN.1 (rustls-native-certs, schannel) ─
        // CSP CryptoAPI (`CryptAcquireContext*`, `CryptGenKey`, …) stays on
        // advapi32 via the prefix rule below; these exact names + the crypt32
        // prefix family must win first so schannel does not import them from
        // the wrong DLL (STATUS_ENTRYPOINT_NOT_FOUND).
        const CRYPT32_EXACT: &[&str] = &[
            "CertOpenSystemStoreW",
            "CertOpenSystemStoreA",
            "CertOpenStore",
            "CertCloseStore",
            "CertEnumCertificatesInStore",
            "CertFreeCertificateContext",
            "CertDuplicateCertificateContext",
            "CertGetEnhancedKeyUsage",
            "CertGetCertificateContextProperty",
            "CertSetCertificateContextProperty",
            "CertVerifyCertificateChainPolicy",
            "CertVerifyTimeValidity",
            "CertGetCertificateChain",
            "CertFreeCertificateChain",
            "CertDuplicateCertificateChain",
            "CertCreateCertificateContext",
            "CertAddCertificateContextToStore",
            "CertAddEncodedCertificateToStore",
            "CertAddEncodedCTLToStore",
            "CertCreateCTLEntryFromCertificateContextProperties",
            "CertDeleteCertificateFromStore",
            "CertDuplicateStore",
            "CertFreeCTLContext",
            "CryptQueryObject",
            "CryptEncodeObject",
            "CryptEncodeObjectEx",
            "CryptDecodeObject",
            "CryptDecodeObjectEx",
            "CryptStringToBinaryA",
            "CryptStringToBinaryW",
            "CryptBinaryToStringA",
            "CryptBinaryToStringW",
            "CryptAcquireCertificatePrivateKey",
            "CryptFindCertificateKeyProvInfo",
            "CryptImportPublicKeyInfo",
            "CryptImportPublicKeyInfoEx",
            "CryptExportPublicKeyInfo",
            "CryptExportPublicKeyInfoEx",
            "CryptHashCertificate",
            "CryptHashCertificate2",
            "CryptVerifyCertificateSignature",
            "CryptVerifyCertificateSignatureEx",
            "CryptProtectData",
            "CryptUnprotectData",
            "CryptProtectMemory",
            "CryptUnprotectMemory",
            "CryptMemAlloc",
            "CryptMemFree",
            "CryptMemRealloc",
            "CryptFormatObject",
            "CryptFindLocalizedName",
            "PFXImportCertStore",
            "PFXExportCertStore",
            "PFXExportCertStoreEx",
            "PFXIsPFXBlob",
            "PFXVerifyPassword",
        ];
        static CRYPT32_SET: LazyLock<HashSet<&'static str>> =
            LazyLock::new(|| CRYPT32_EXACT.iter().copied().collect());
        if in_set(&CRYPT32_SET, clean, raw) {
            return Some("crypt32.dll");
        }

        // ── Exact-match: secur32.dll — SSPI / schannel credential & context APIs ─
        const SECUR32_EXACT: &[&str] = &[
            "AcquireCredentialsHandleA",
            "AcquireCredentialsHandleW",
            "FreeCredentialsHandle",
            "InitializeSecurityContextA",
            "InitializeSecurityContextW",
            "AcceptSecurityContext",
            "CompleteAuthToken",
            "DeleteSecurityContext",
            "QueryContextAttributesA",
            "QueryContextAttributesW",
            "QueryCredentialsAttributesA",
            "QueryCredentialsAttributesW",
            "FreeContextBuffer",
            "EncryptMessage",
            "DecryptMessage",
            "MakeSignature",
            "VerifySignature",
            "ApplyControlToken",
            "ImpersonateSecurityContext",
            "RevertSecurityContext",
            "ExportSecurityContext",
            "ImportSecurityContextA",
            "ImportSecurityContextW",
        ];
        static SECUR32_SET: LazyLock<HashSet<&'static str>> =
            LazyLock::new(|| SECUR32_EXACT.iter().copied().collect());
        if in_set(&SECUR32_SET, clean, raw) {
            return Some("secur32.dll");
        }

        // ── Exact-match: ncrypt.dll — CNG key storage (schannel private keys) ─
        const NCRYPT_EXACT: &[&str] = &[
            "NCryptFreeObject",
            "NCryptOpenStorageProvider",
            "NCryptOpenKey",
            "NCryptCreatePersistedKey",
            "NCryptFinalizeKey",
            "NCryptDeleteKey",
            "NCryptEncrypt",
            "NCryptDecrypt",
            "NCryptSignHash",
            "NCryptVerifySignature",
            "NCryptImportKey",
            "NCryptExportKey",
            "NCryptSetProperty",
            "NCryptGetProperty",
            "NCryptIsKeyHandle",
            "NCryptFreeBuffer",
        ];
        static NCRYPT_SET: LazyLock<HashSet<&'static str>> =
            LazyLock::new(|| NCRYPT_EXACT.iter().copied().collect());
        if in_set(&NCRYPT_SET, clean, raw) {
            return Some("ncrypt.dll");
        }

        // ── Exact-match: ws2_32.dll — socket functions ───────────────────────
        const WS2_EXACT: &[&str] = &[
            "socket",
            "connect",
            "bind",
            "listen",
            "accept",
            "send",
            "recv",
            "sendto",
            "recvfrom",
            "closesocket",
            "shutdown",
            "getaddrinfo",
            "freeaddrinfo",
            "getnameinfo",
            "getpeername",
            "getsockname",
            "select",
            "ioctlsocket",
            "setsockopt",
            "getsockopt",
            "htons",
            "ntohs",
            "htonl",
            "ntohl",
            "inet_ntop",
            "inet_pton",
            "inet_addr",
            "inet_ntoa",
            "gethostname",
            "GetHostNameW",
        ];
        static WS2_SET: LazyLock<HashSet<&'static str>> =
            LazyLock::new(|| WS2_EXACT.iter().copied().collect());
        if in_set(&WS2_SET, clean, raw) {
            return Some("ws2_32.dll");
        }

        // ── Exact-match: KERNEL32.dll — misc ────────────────────────────────
        const KERNEL32_EXACT: &[&str] = &[
            "ExitProcess",
            "Sleep",
            "SwitchToThread",
            "DeviceIoControl",
            "CancelIo",
            "CancelIoEx",
            "WideCharToMultiByte",
            "MultiByteToWideChar",
            "FormatMessageW",
            "FormatMessageA",
            "CompareStringOrdinal",
            "CompareStringW",
            "CopyFileExW",
            "CopyFileW",
            "CopyFileA",
            "UpdateProcThreadAttribute",
            "DeleteProcThreadAttributeList",
            "InitializeProcThreadAttributeList",
            "GetModuleHandleA",
            "GetModuleHandleW",
            "LoadLibraryA",
            "LoadLibraryW",
            "LoadLibraryExA",
            "LoadLibraryExW",
            "FreeLibrary",
            "GetProcAddress",
            "GetCommandLineA",
            "GetCommandLineW",
            "GetProcessId",
            "GetCurrentProcess",
            "GetCurrentThread",
            "GetCurrentProcessId",
            "GetCurrentThreadId",
            "GetLastError",
            "SetLastError",
            "GetSystemInfo",
            "GetNativeSystemInfo",
            "GetSystemTimePreciseAsFileTime",
            "GetSystemTimeAsFileTime",
            "CreateThread",
            "SuspendThread",
            "ResumeThread",
            "WaitForSingleObject",
            "WaitForSingleObjectEx",
            "WaitForMultipleObjects",
            "WaitForMultipleObjectsEx",
            "CreateMutexA",
            "CreateMutexW",
            "ReleaseMutex",
            "CreateEventA",
            "CreateEventW",
            "SetEvent",
            "ResetEvent",
            "CreateWaitableTimerExW",
            "SetWaitableTimer",
            "CreatePipe",
            "CreateNamedPipeW",
            "WriteFileEx",
            "ReadFileEx",
            "FlushFileBuffers",
            "SetThreadStackGuarantee",
            "AddVectoredExceptionHandler",
            "RemoveVectoredExceptionHandler",
            "RtlCaptureContext",
            "RtlLookupFunctionEntry",
            "RtlVirtualUnwind",
            "UnhandledExceptionFilter",
            "SetUnhandledExceptionFilter",
            "SetErrorMode",
            "RaiseException",
            "RtlUnwindEx",
            "RtlRestoreContext",
            "GetWindowsDirectoryW",
            "GetSystemDirectoryW",
            "GetTempPathW",
            "GetEnvironmentStringsW",
            "FreeEnvironmentStringsW",
            "GetEnvironmentVariableW",
            "SetEnvironmentVariableW",
            "HeapReAlloc",
            "HeapSize",
            "TlsAlloc",
            "TlsFree",
            "TlsGetValue",
            "TlsSetValue",
            "FlsAlloc",
            "FlsFree",
            "FlsGetValue",
            "FlsSetValue",
            "IsThreadAFiber",
            "ConvertFiberToThread",
            "ConvertThreadToFiber",
            "CreateFiber",
            "CreateFiberEx",
            "DeleteFiber",
            "SwitchToFiber",
            "GetSystemTimeAdjustment",
            "SetSystemTimeAdjustment",
            "SetThreadErrorMode",
            "GetThreadErrorMode",
            "LocalAlloc",
            "LocalFree",
            "LocalReAlloc",
            "GlobalAlloc",
            "GlobalFree",
            "VirtualAllocEx",
            "VirtualFreeEx",
            "VirtualProtect",
            "VirtualQuery",
            "FlushInstructionCache",
            "CreateSymbolicLinkW",
            "CreateHardLinkW",
            "GetFileInformationByHandle",
            "GetFileInformationByHandleEx",
            "SetFileInformationByHandle",
            "GetFinalPathNameByHandleW",
            "GetFullPathNameW",
            "GetFileAttributesW",
            "SetFileAttributesW",
            "GetFileSizeEx",
            "SetFilePointerEx",
            "MoveFileExW",
            "DeleteFileW",
            "RemoveDirectoryW",
            "FindFirstFileExW",
            "FindNextFileW",
            "FindClose",
            "CreateDirectoryW",
            "GetCurrentDirectoryW",
            "SetCurrentDirectoryW",
            "GetModuleFileNameW",
            "GetOverlappedResult",
            "GetOverlappedResultEx",
            "DuplicateHandle",
            "GetConsoleMode",
            "SetConsoleMode",
            "GetConsoleOutputCP",
            "WriteConsoleW",
            "WriteConsoleA",
            "ReadConsoleW",
            "ReadConsoleA",
            "GetStdHandle",
            "SetStdHandle",
            "GetFileType",
            "QueryPerformanceCounter",
            "QueryPerformanceFrequency",
            "CreateProcessW",
            "CreateProcessA",
            "GetExitCodeProcess",
            "TerminateProcess",
            "SetHandleInformation",
            "GetHandleInformation",
            "SleepEx",
            "lstrlenW",
            "lstrlenA",
            "LockFileEx",
            "UnlockFile",
            "LockFile",
            // Common APIs that the previous broad verb prefixes used to catch.
            // Prefix routing was removed (it turned user symbols such as
            // `GetValue` into bogus KERNEL32 imports), so the well-known names
            // must be listed explicitly.
            "GetFileSize",
            "GetFileTime",
            "GetVersion",
            "GetVersionExA",
            "GetVersionExW",
            "GetSystemTime",
            "GetLocalTime",
            "GetTickCount",
            "GetTickCount64",
            "GetTimeZoneInformation",
            "GetTimeZoneInformationForYear",
            "GetDynamicTimeZoneInformation",
            "SystemTimeToTzSpecificLocalTime",
            "SystemTimeToTzSpecificLocalTimeEx",
            "TzSpecificLocalTimeToSystemTime",
            "TzSpecificLocalTimeToSystemTimeEx",
            "SystemTimeToFileTime",
            "FileTimeToSystemTime",
            "GetACP",
            "GetOEMCP",
            "GetCPInfo",
            "GetStartupInfoA",
            "GetStartupInfoW",
            "GetThreadContext",
            "GetModuleHandleExA",
            "GetModuleHandleExW",
            "GetModuleFileNameA",
            "GetFileAttributesA",
            "GetFileAttributesExA",
            "GetFileAttributesExW",
            "GetSystemWindowsDirectoryW",
            "GetComputerNameW",
            "GetUserNameW",
            "GetActiveProcessorCount",
            "GetCurrentThreadStackLimits",
            "GetThreadDescription",
            "GetEnvironmentStringsA",
            "GetEnvironmentVariableA",
            "GetStringTypeW",
            "GetLocaleInfoW",
            "GetLocaleInfoEx",
            "GetProcessHeap",
            "GetProcessTimes",
            "GetThreadTimes",
            "GetConsoleCP",
            "GetConsoleWindow",
            "GetConsoleScreenBufferInfo",
            "GetExitCodeThread",
            "GetThreadPriority",
            "GetTempFileNameW",
            "GetTempPathA",
            "GetVolumeInformationW",
            "GetDiskFreeSpaceExW",
            // Rust std `std::sys::fs` / drive enumeration (pulled in when
            // host-linking `libadesh_runtime` into PE Phase 18 e2e).
            "GetLogicalDrives",
            "QueryDosDeviceA",
            "QueryDosDeviceW",
            "GetUserDefaultLocaleName",
            "GetSystemDefaultLocaleName",
            "CreateFileA",
            "CreateFileW",
            "CreateFileMappingA",
            "CreateFileMappingW",
            "OpenFileMappingW",
            "CreateIoCompletionPort",
            "GetQueuedCompletionStatus",
            "GetQueuedCompletionStatusEx",
            "PostQueuedCompletionStatus",
            "CreateSemaphoreW",
            "CreateTimerQueueTimer",
            "CreateToolhelp32Snapshot",
            "ReadFile",
            "ReadDirectoryChangesW",
            "WriteFile",
            "CloseHandle",
            "DeleteCriticalSection",
            "DeleteFileA",
            "MoveFileA",
            "MoveFileW",
            "MoveFileExA",
            "FindFirstFileA",
            "FindFirstFileW",
            "FindNextFileA",
            "FindFirstFileExA",
            "GlobalLock",
            "GlobalUnlock",
            "GlobalHandle",
            "GlobalFlags",
            "GlobalReAlloc",
            "GlobalSize",
            "FreeLibraryAndExitThread",
            "HeapAlloc",
            "HeapFree",
            "HeapCreate",
            "HeapDestroy",
            "HeapValidate",
            "HeapLock",
            "HeapUnlock",
            "HeapSetInformation",
            "HeapQueryInformation",
            "HeapSummary",
            "HeapCompact",
            "VirtualAlloc",
            "VirtualFree",
            "VirtualLock",
            "VirtualUnlock",
            "VirtualProtectEx",
            "QueryFullProcessImageNameW",
            "QueryThreadCycleTime",
            "QueryProcessCycleTime",
            "AddVectoredContinueHandler",
            "RemoveVectoredContinueHandler",
            "AddDllDirectory",
            "RemoveDllDirectory",
            "InitializeCriticalSection",
            "InitializeCriticalSectionEx",
            "InitializeCriticalSectionAndSpinCount",
            "InitializeSListHead",
            "InitializeConditionVariable",
            "InitializeSRWLock",
            "EnterCriticalSection",
            "TryEnterCriticalSection",
            "LeaveCriticalSection",
            "DeleteTimerQueueTimer",
            "ReleaseSemaphore",
            "SleepConditionVariableCS",
            "WakeConditionVariable",
            "WakeAllConditionVariable",
            "SetFilePointer",
            "SetFileTime",
            "SetEndOfFile",
            "SetErrorMode",
            "SetPriorityClass",
            "SetThreadPriority",
            "SetProcessAffinityMask",
            "SetConsoleCtrlHandler",
            "SetConsoleTextAttribute",
            "SetConsoleTitleW",
            "SetDefaultDllDirectories",
            "SetDllDirectoryW",
            "SetThreadLocale",
            "SetEnvironmentVariableA",
            "SetNamedPipeHandleState",
            "SetFileValidData",
            "SetFileCompletionNotificationModes",
            "Process32FirstW",
            "Process32NextW",
            "Module32FirstW",
            "Module32NextW",
            "OpenProcess",
            "OpenThread",
            "CancelSynchronousIo",
            "MapViewOfFile",
            "UnmapViewOfFile",
            "FlushViewOfFile",
            "CompareStringA",
            "LCMapStringW",
            "TerminateThread",
            "SetThreadContext",
            "GetSystemFirmwareTable",
        ];
        static KERNEL32_SET: LazyLock<HashSet<&'static str>> =
            LazyLock::new(|| KERNEL32_EXACT.iter().copied().collect());
        if in_set(&KERNEL32_SET, clean, raw) {
            return Some("KERNEL32.dll");
        }

        // ── Exact-match: advapi32.dll ────────────────────────────────────────
        const ADVAPI32_EXACT: &[&str] = &[
            "ProcessPrng",
            "OpenProcessToken",
            "GetTokenInformation",
            "SetTokenInformation",
            "AdjustTokenPrivileges",
            "LookupPrivilegeValueW",
            "SystemFunction036",
        ];
        static ADVAPI32_SET: LazyLock<HashSet<&'static str>> =
            LazyLock::new(|| ADVAPI32_EXACT.iter().copied().collect());
        if in_set(&ADVAPI32_SET, clean, raw) {
            return Some("advapi32.dll");
        }

        // ── Exact-match: user32.dll ──────────────────────────────────────────
        const USER32_EXACT: &[&str] = &[
            "MessageBoxW",
            "MessageBoxA",
            "MessageBoxExW",
            "GetDesktopWindow",
            "GetForegroundWindow",
            "ShowWindow",
            "UpdateWindow",
            "DestroyWindow",
            "CreateWindowExW",
            "CreateWindowExA",
            "DefWindowProcW",
            "DefWindowProcA",
            "RegisterClassExW",
            "RegisterClassExA",
            "LoadCursorW",
            "LoadIconW",
            "TranslateMessage",
            "DispatchMessageW",
            "DispatchMessageA",
            "PeekMessageW",
            "PeekMessageA",
            "GetMessageW",
            "PostQuitMessage",
            "PostMessageW",
            "BeginPaint",
            "EndPaint",
            "GetClientRect",
            "GetWindowRect",
        ];
        static USER32_SET: LazyLock<HashSet<&'static str>> =
            LazyLock::new(|| USER32_EXACT.iter().copied().collect());
        if in_set(&USER32_SET, clean, raw) {
            return Some("user32.dll");
        }

        // ── Exact-match: bcrypt.dll ──────────────────────────────────────────
        const BCRYPT_EXACT: &[&str] = &[
            "BCryptGenRandom",
            "BCryptOpenAlgorithmProvider",
            "BCryptCloseAlgorithmProvider",
            "BCryptCreateHash",
            "BCryptDestroyHash",
            "BCryptHashData",
            "BCryptFinishHash",
        ];
        static BCRYPT_SET: LazyLock<HashSet<&'static str>> =
            LazyLock::new(|| BCRYPT_EXACT.iter().copied().collect());
        if in_set(&BCRYPT_SET, clean, raw) {
            return Some("bcrypt.dll");
        }

        // ── Exact-match: dbghelp.dll ─────────────────────────────────────────
        const DBGHELP_EXACT: &[&str] = &[
            "SymInitialize",
            "SymCleanup",
            "SymFromAddr",
            "StackWalk64",
            "MiniDumpWriteDump",
        ];
        static DBGHELP_SET: LazyLock<HashSet<&'static str>> =
            LazyLock::new(|| DBGHELP_EXACT.iter().copied().collect());
        if in_set(&DBGHELP_SET, clean, raw) {
            return Some("dbghelp.dll");
        }

        // ── Prefix rules: unambiguous API namespaces only ────────────────────
        //
        // Only families whose names cannot plausibly be user symbols are routed
        // by prefix. The previous implementation also routed the broad English
        // verb families (`Get*`, `Set*`, `Create*`, `Read*`, `Write*`, ...),
        // which turned any undefined application symbol such as `GetValue`
        // into a bogus KERNEL32.dll import: the image still linked, but the
        // Windows loader then refused to start it. Everything else must be in
        // the exact tables above, otherwise the symbol stays Undefined and the
        // link fails with a clear, actionable error.
        if clean.starts_with("Nt") || clean.starts_with("Zw") || clean.starts_with("RtlNtStatus") {
            return Some("ntdll.dll");
        }
        if clean.starts_with("Rtl") {
            return Some("KERNEL32.dll");
        }
        if clean.starts_with("WSA") {
            return Some("ws2_32.dll");
        }
        if clean.starts_with("BCrypt") {
            return Some("bcrypt.dll");
        }
        // Cert*/PFX* and crypt32 `Crypt*` families (ASN.1 encode/decode, string
        // conversion, cert private-key helpers, CryptMsg*, DPAPI) live in
        // crypt32. Must be checked before the broad `Crypt*` → advapi32 CSP
        // rule below so schannel imports resolve correctly.
        if clean.starts_with("Cert") || clean.starts_with("PFX") {
            return Some("crypt32.dll");
        }
        if clean.starts_with("CryptEncode")
            || clean.starts_with("CryptDecode")
            || clean.starts_with("CryptString")
            || clean.starts_with("CryptBinary")
            || clean.starts_with("CryptMsg")
            || clean.starts_with("CryptProtect")
            || clean.starts_with("CryptUnprotect")
            || clean.starts_with("CryptAcquireCertificate")
            || clean.starts_with("CryptFindCertificate")
            || clean.starts_with("CryptImportPublicKey")
            || clean.starts_with("CryptExportPublicKey")
            || clean.starts_with("CryptHashCertificate")
            || clean.starts_with("CryptVerifyCertificate")
            || clean.starts_with("CryptMem")
            || clean.starts_with("CryptFormat")
            || clean.starts_with("CryptFindLocalized")
            || clean.starts_with("CryptQuery")
            || clean.starts_with("CryptSIP")
            || clean.starts_with("CryptRegisterOID")
            || clean.starts_with("CryptUnregisterOID")
            || clean.starts_with("CryptEnumOID")
            || clean.starts_with("CryptGetOID")
            || clean.starts_with("CryptFindOID")
            || clean.starts_with("CryptInitOID")
        {
            return Some("crypt32.dll");
        }
        if clean.starts_with("NCrypt") {
            return Some("ncrypt.dll");
        }
        // Remaining `Crypt*` are CryptoAPI CSP entry points on advapi32
        // (`CryptAcquireContext*`, `CryptGenKey`, `CryptEncrypt`, …).
        if clean.starts_with("Reg")
            || clean.starts_with("Crypt")
            || clean.starts_with("SystemFunction")
        {
            return Some("advapi32.dll");
        }
        if clean.starts_with("MessageBox") {
            return Some("user32.dll");
        }

        // ── Universal CRT internals → ucrtbase.dll ───────────────────────────
        // msvcrt.dll does not export these symbols; routing them there produced
        // an image the loader refuses to start (STATUS_ENTRYPOINT_NOT_FOUND).
        static UCRT_SET: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
            HashSet::from([
                "cbrt",
                "cbrtf",
                "log1p",
                "log1pf",
                "expm1",
                "expm1f",
                "__acrt_iob_func",
                "acrt_iob_func",
                "__stdio_common_vfprintf",
                "stdio_common_vfprintf",
                "__stdio_common_vsprintf",
                "stdio_common_vsprintf",
                "__stdio_common_vsscanf",
                "stdio_common_vsscanf",
                "__stdio_common_vfwprintf",
                "__stdio_common_vswprintf",
                "_get_osfhandle",
                "_open_osfhandle",
                "_fileno",
                "_isatty",
                "_setmode",
            ])
        });
        if in_set(&UCRT_SET, clean, raw)
            || clean.starts_with("acrt")
            || clean.starts_with("stdio")
            || clean.starts_with("ucrt")
            || raw.starts_with("__acrt")
            || raw.starts_with("__stdio")
            || raw.starts_with("__ucrt")
            || raw.starts_with("__crt")
        {
            return Some("ucrtbase.dll");
        }

        // ── CRT functions → msvcrt.dll ───────────────────────────────────────
        static MSVCRT_SET: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
            HashSet::from([
                // stdio
                "printf",
                "fprintf",
                "sprintf",
                "snprintf",
                "vprintf",
                "vfprintf",
                "vsprintf",
                "vsnprintf",
                "puts",
                "putchar",
                "putchar_unlocked",
                "gets",
                "getchar",
                "fopen",
                "fclose",
                "fread",
                "fwrite",
                "fseek",
                "ftell",
                "fflush",
                "feof",
                "ferror",
                "clearerr",
                "fgetc",
                "fputc",
                "fgets",
                "fputs",
                "freopen",
                "tmpfile",
                "tmpnam",
                "scanf",
                "fscanf",
                "sscanf",
                "perror",
                // stdlib
                "malloc",
                "calloc",
                "realloc",
                "free",
                "exit",
                "abort",
                "_exit",
                "atexit",
                "at_quick_exit",
                "getenv",
                "system",
                "atoi",
                "atol",
                "atoll",
                "atof",
                "strtol",
                "strtoul",
                "strtoll",
                "strtoull",
                "strtod",
                "strtof",
                "qsort",
                "bsearch",
                "abs",
                "labs",
                // <stdlib.h> integer division returning a struct
                "div",
                "ldiv",
                "lldiv",
                "imaxdiv",
                "llabs",
                "rand",
                "srand",
                // string
                "strlen",
                "strcpy",
                "strncpy",
                "strcat",
                "strncat",
                "strcmp",
                "strncmp",
                "strcasecmp",
                "strncasecmp",
                "strchr",
                "strrchr",
                "strstr",
                "strtok",
                "strtok_r",
                "strdup",
                "strndup",
                // wide string
                "wcslen",
                "wcscpy",
                "wcsncpy",
                "wcscat",
                "wcsncat",
                "wcscmp",
                "wcsncmp",
                "wcschr",
                "wcsrchr",
                "wcsstr",
                "wcstok",
                "wcsdup",
                "towlower",
                "towupper",
                "iswalpha",
                "iswdigit",
                "iswspace",
                "iswpunct",
                "_wcsicmp",
                "_wcsnicmp",
                "wmemchr",
                "wmemcmp",
                "wmemcpy",
                "wmemmove",
                "wmemset",
                // memory
                "memcpy",
                "memmove",
                "memset",
                "memcmp",
                "memchr",
                // math
                "sin",
                "cos",
                "tan",
                "asin",
                "acos",
                "atan",
                "atan2",
                "sinh",
                "cosh",
                "tanh",
                "asinh",
                "acosh",
                "atanh",
                "exp",
                "exp2",
                "log",
                "log2",
                "log10",
                "log1p",
                "expm1",
                "pow",
                "cbrt",
                "sqrt",
                "hypot",
                "floor",
                "ceil",
                "round",
                "trunc",
                "fabs",
                "fmod",
                "remainder",
                "fmin",
                "fmax",
                "fma",
                "copysign",
                "ldexp",
                "frexp",
                "modf",
                "scalbn",
                "sinf",
                "cosf",
                "tanf",
                "asinf",
                "acosf",
                "atanf",
                "atan2f",
                "sinhf",
                "coshf",
                "tanhf",
                "expf",
                "exp2f",
                "logf",
                "log2f",
                "log10f",
                "log1pf",
                "expm1f",
                "powf",
                "cbrtf",
                "sqrtf",
                "hypotf",
                "floorf",
                "ceilf",
                "roundf",
                "truncf",
                "fabsf",
                "fmodf",
                "fminf",
                "fmaxf",
                "copysignf",
                // time
                "time",
                "clock",
                "difftime",
                "mktime",
                "gmtime",
                "localtime",
                "strftime",
                "asctime",
                "ctime",
                // io / locale
                "setlocale",
                "islower",
                "isupper",
                "isdigit",
                "isalpha",
                "isalnum",
                "isspace",
                "ispunct",
                "tolower",
                "toupper",
                // MSVC CRT specials
                "__chkstk",
                "___chkstk_ms",
                "__CxxFrameHandler3",
                "__CxxFrameHandler4",
                "_CxxThrowException",
                "CxxThrowException",
                "_purecall",
                "purecall",
                "__p__argc",
                "__p__argv",
                "__p__wenviron",
                "chkstk",
                "CxxFrameHandler3",
                "CxxFrameHandler4",
            ])
        });

        // ── MSVC C++ / CRT specials → msvcrt.dll ─────────────────────────────
        if MSVCRT_SET.contains(clean)
            || MSVCRT_SET.contains(raw)
            || clean.starts_with("Cxx")
            || clean.starts_with("chkstk")
            || clean.starts_with("crt")
            || raw.starts_with("__Cxx")
            || raw.starts_with("_Cxx")
            || raw.starts_with("__chkstk")
        {
            return Some("msvcrt.dll");
        }

        None
    }

    /// Returns true if a symbol is a standard C runtime / libc / libm function.
    pub fn is_libc_symbol(sym: &str) -> bool {
        let raw = sym
            .strip_prefix("__imp_")
            .or_else(|| sym.strip_prefix("_imp_"))
            .unwrap_or(sym);
        let clean = raw.trim_start_matches('_');
        if clean.is_empty() || Self::is_internal(raw) || Self::is_internal(clean) {
            return false;
        }
        Self::windows_dll_for(sym).is_some_and(|dll| dll == "msvcrt.dll" || dll == "ucrtbase.dll")
    }

    /// Returns true for the standard libm function names supported by the
    /// cross-platform C-runtime allowlist.
    pub fn is_libm_symbol(sym: &str) -> bool {
        let raw = sym
            .strip_prefix("__imp_")
            .or_else(|| sym.strip_prefix("_imp_"))
            .unwrap_or(sym);
        let clean = raw.trim_start_matches('_');
        matches!(
            clean,
            "sin"
                | "cos"
                | "tan"
                | "asin"
                | "acos"
                | "atan"
                | "atan2"
                | "sinh"
                | "cosh"
                | "tanh"
                | "asinh"
                | "acosh"
                | "atanh"
                | "exp"
                | "exp2"
                | "log"
                | "log2"
                | "log10"
                | "log1p"
                | "expm1"
                | "pow"
                | "cbrt"
                | "sqrt"
                | "hypot"
                | "floor"
                | "ceil"
                | "round"
                | "trunc"
                | "fabs"
                | "fmod"
                | "remainder"
                | "fmin"
                | "fmax"
                | "fma"
                | "copysign"
                | "ldexp"
                | "frexp"
                | "modf"
                | "scalbn"
                | "sinf"
                | "cosf"
                | "tanf"
                | "asinf"
                | "acosf"
                | "atanf"
                | "atan2f"
                | "sinhf"
                | "coshf"
                | "tanhf"
                | "expf"
                | "exp2f"
                | "logf"
                | "log2f"
                | "log10f"
                | "log1pf"
                | "expm1f"
                | "powf"
                | "cbrtf"
                | "sqrtf"
                | "hypotf"
                | "floorf"
                | "ceilf"
                | "roundf"
                | "truncf"
                | "fabsf"
                | "fmodf"
                | "fminf"
                | "fmaxf"
                | "copysignf"
        )
    }

    /// Returns true if a symbol is a standard C library, math, POSIX, or Linux/Unix runtime symbol.
    pub fn is_libc_or_posix_symbol(sym: &str) -> bool {
        let raw = sym
            .strip_prefix("__imp_")
            .or_else(|| sym.strip_prefix("_imp_"))
            .unwrap_or(sym);
        let clean = raw.trim_start_matches('_');
        if clean.is_empty() || Self::is_internal(raw) || Self::is_internal(clean) {
            return false;
        }
        if Self::is_libc_symbol(sym)
            || Self::is_libc_symbol(clean)
            || Self::is_libc_data_symbol(sym)
            || Self::is_libc_data_symbol(clean)
            || Self::is_libm_symbol(sym)
            || Self::is_libm_symbol(clean)
        {
            return true;
        }

        const POSIX_EXACT: &[&str] = &[
            // POSIX pthreads
            "pthread_self",
            "pthread_create",
            "pthread_join",
            "pthread_detach",
            "pthread_exit",
            "pthread_equal",
            "pthread_once",
            "pthread_cancel",
            "pthread_setcancelstate",
            "pthread_setcanceltype",
            "pthread_testcancel",
            "pthread_mutex_init",
            "pthread_mutex_lock",
            "pthread_mutex_trylock",
            "pthread_mutex_timedlock",
            "pthread_mutex_unlock",
            "pthread_mutex_destroy",
            "pthread_rwlock_init",
            "pthread_rwlock_rdlock",
            "pthread_rwlock_tryrdlock",
            "pthread_rwlock_timedrdlock",
            "pthread_rwlock_wrlock",
            "pthread_rwlock_trywrlock",
            "pthread_rwlock_timedwrlock",
            "pthread_rwlock_unlock",
            "pthread_rwlock_destroy",
            "pthread_cond_init",
            "pthread_cond_wait",
            "pthread_cond_timedwait",
            "pthread_cond_signal",
            "pthread_cond_broadcast",
            "pthread_cond_destroy",
            "pthread_key_create",
            "pthread_key_delete",
            "pthread_getspecific",
            "pthread_setspecific",
            "pthread_attr_init",
            "pthread_attr_destroy",
            "pthread_attr_setstacksize",
            "pthread_attr_getstacksize",
            "pthread_attr_setstack",
            "pthread_attr_getstack",
            "pthread_attr_setguardsize",
            "pthread_attr_getguardsize",
            "pthread_attr_setdetachstate",
            "pthread_attr_getdetachstate",
            "pthread_getattr_np",
            "pthread_setname_np",
            "pthread_getname_np",
            "pthread_sigmask",
            "pthread_kill",
            "sem_init",
            "sem_destroy",
            "sem_open",
            "sem_close",
            "sem_unlink",
            "sem_wait",
            "sem_trywait",
            "sem_timedwait",
            "sem_post",
            "sem_getvalue",
            // POSIX I/O & Filesystem
            "open",
            "open64",
            "openat",
            "openat64",
            "creat",
            "creat64",
            "close",
            "read",
            "write",
            "pread",
            "pread64",
            "pwrite",
            "pwrite64",
            "readv",
            "writev",
            "preadv",
            "pwritev",
            "preadv64",
            "pwritev64",
            "lseek",
            "lseek64",
            "dup",
            "dup2",
            "dup3",
            "pipe",
            "pipe2",
            "fcntl",
            "ioctl",
            "stat",
            "stat64",
            "fstat",
            "fstat64",
            "lstat",
            "lstat64",
            "fstatat",
            "fstatat64",
            "newfstatat",
            "access",
            "faccessat",
            "faccessat2",
            "chmod",
            "fchmod",
            "fchmodat",
            "chown",
            "fchown",
            "lchown",
            "fchownat",
            "truncate",
            "truncate64",
            "ftruncate",
            "ftruncate64",
            "mkdir",
            "mkdirat",
            "rmdir",
            "unlink",
            "unlinkat",
            "rename",
            "renameat",
            "renameat2",
            "link",
            "linkat",
            "symlink",
            "symlinkat",
            "readlink",
            "readlinkat",
            "statvfs",
            "statvfs64",
            "fstatvfs",
            "fstatvfs64",
            "sync",
            "fsync",
            "fdatasync",
            "syncfs",
            "opendir",
            "fdopendir",
            "closedir",
            "readdir",
            "readdir_r",
            "rewinddir",
            "seekdir",
            "telldir",
            "scandir",
            "alphasort",
            "versionsort",
            "getcwd",
            "chdir",
            "fchdir",
            "chroot",
            // POSIX Process, Signal & Memory
            "fork",
            "vfork",
            "execv",
            "execve",
            "execvp",
            "execvpe",
            "execl",
            "execlp",
            "execle",
            "posix_spawn",
            "posix_spawnp",
            "wait",
            "waitpid",
            "wait3",
            "wait4",
            "waitid",
            "getpid",
            "getppid",
            "gettid",
            "getuid",
            "geteuid",
            "getgid",
            "getegid",
            "setuid",
            "seteuid",
            "setgid",
            "setegid",
            "kill",
            "killpg",
            "raise",
            "signal",
            "sigaction",
            "sigprocmask",
            "sigpending",
            "sigsuspend",
            "sigemptyset",
            "sigfillset",
            "sigaddset",
            "sigdelset",
            "sigwait",
            "sigwaitinfo",
            "sigtimedwait",
            "sigaltstack",
            "alarm",
            "pause",
            "sleep",
            "usleep",
            "nanosleep",
            "clock_nanosleep",
            "clock_gettime",
            "clock_getres",
            "clock_settime",
            "gettimeofday",
            "settimeofday",
            "times",
            "sched_yield",
            "sched_getaffinity",
            "sched_setaffinity",
            "prctl",
            "sysconf",
            "pathconf",
            "fpathconf",
            "getrlimit",
            "setrlimit",
            "getrlimit64",
            "setrlimit64",
            "getrusage",
            "mmap",
            "mmap64",
            "munmap",
            "mprotect",
            "msync",
            "madvise",
            "posix_madvise",
            "mlock",
            "munlock",
            "posix_memalign",
            "aligned_alloc",
            // Sockets & Network
            "socket",
            "socketpair",
            "bind",
            "listen",
            "accept",
            "accept4",
            "connect",
            "send",
            "sendto",
            "sendmsg",
            "recv",
            "recvfrom",
            "recvmsg",
            "shutdown",
            "getsockname",
            "getpeername",
            "getsockopt",
            "setsockopt",
            "gethostbyname",
            "gethostbyaddr",
            "getaddrinfo",
            "freeaddrinfo",
            "getnameinfo",
            "inet_ntop",
            "inet_pton",
            "inet_addr",
            "inet_ntoa",
            // Interface enumeration (BSD / Darwin libSystem; also glibc)
            "getifaddrs",
            "freeifaddrs",
            "if_nametoindex",
            "if_indextoname",
            "poll",
            "ppoll",
            "select",
            "pselect",
            "epoll_create",
            "epoll_create1",
            "epoll_ctl",
            "epoll_wait",
            "epoll_pwait",
            "kqueue",
            "kevent",
            "kevent64",
            "eventfd",
            "timerfd_create",
            "timerfd_settime",
            "timerfd_gettime",
            "signalfd",
            "inotify_init",
            "inotify_init1",
            "inotify_add_watch",
            "inotify_rm_watch",
            // Darwin libSystem pattern fills (miniz_oxide / clang)
            "memset_pattern4",
            "memset_pattern8",
            "memset_pattern16",
            // stdio helpers referenced by security-framework on Darwin
            "fileno",
            // File timestamp & modern Linux syscalls
            "utimensat",
            "futimens",
            "futimes",
            "utimes",
            "lutimes",
            "utime",
            "statx",
            "copy_file_range",
            "getrandom",
            "getentropy",
            "memfd_create",
            "sync_file_range",
            "fallocate",
            "posix_fallocate",
            "splice",
            "vmsplice",
            "tee",
            "name_to_handle_at",
            "open_by_handle_at",
            // Unwind & Runtime ABI
            "_Unwind_Resume",
            "_Unwind_RaiseException",
            "_Unwind_DeleteException",
            "_Unwind_GetGR",
            "_Unwind_SetGR",
            "_Unwind_GetIP",
            "_Unwind_GetIPInfo",
            "_Unwind_SetIP",
            "_Unwind_GetLanguageSpecificData",
            "_Unwind_GetRegionStart",
            "_Unwind_GetTextRelBase",
            "_Unwind_GetDataRelBase",
            "_Unwind_FindEnclosingFunction",
            "_Unwind_Backtrace",
            "_Unwind_ForcedUnwind",
            "__cxa_atexit",
            "__cxa_finalize",
            "__cxa_thread_atexit_impl",
            "__tls_get_addr",
            "__libc_start_main",
            // Dynamic linking & Error
            "dlopen",
            "dlsym",
            "dlclose",
            "dlerror",
            "dladdr",
            "dl_iterate_phdr",
            "__errno_location",
            "__error",
            "errno",
            "backtrace",
            "backtrace_symbols",
            "backtrace_symbols_fd",
            "syscall",
            "environ",
            "__environ",
            // glibc-runtime & utility surface referenced by glibc-target
            // Rust `std` codegen units bundled into runtime static libraries.
            // These are genuine libc exports (glibc extensions where noted),
            // so dynamic links import them and static links report them by
            // name instead of failing on an arbitrary first one.
            "bcmp",
            "strnlen",
            "gai_strerror",
            "dirfd",
            "flock",
            "mkfifo",
            "realpath",
            "sendfile",
            "sendfile64",
            "gethostname",
            "getpwuid_r",
            "setpgid",
            "setsid",
            "setgroups",
            "setenv",
            "unsetenv",
            "getauxval",            // glibc
            "gnu_get_libc_version", // glibc
            "__res_init",           // glibc
            "__xpg_strerror_r",     // glibc
        ];
        static POSIX_SET: LazyLock<HashSet<&'static str>> =
            LazyLock::new(|| POSIX_EXACT.iter().copied().collect());

        if POSIX_SET.contains(clean)
            || POSIX_SET.contains(raw)
            || POSIX_SET.contains(sym)
            || clean.starts_with("pthread_")
            || clean.starts_with("posix_")
            || clean.starts_with("clock_")
            || clean.starts_with("epoll_")
            || clean.starts_with("timerfd_")
            || clean.starts_with("eventfd_")
            || clean.starts_with("signalfd")
            || clean.starts_with("inotify_")
            || clean.starts_with("sem_")
            || clean.starts_with("sched_")
            || clean.starts_with("utime")
            || clean.starts_with("futime")
            || clean.starts_with("lutime")
            || clean.starts_with("stat")
            || clean.starts_with("fstat")
            || clean.starts_with("lstat")
            || raw.starts_with("_Unwind_")
            || clean.starts_with("Unwind_")
            || raw.starts_with("__cxa_")
            || clean.starts_with("cxa_")
            || raw.starts_with("__gxx_")
            || raw.starts_with("__gcc_")
            || raw.starts_with("__libc_")
            || raw.starts_with("_NSGet")
            || clean.starts_with("NSGet")
            || raw.starts_with("_dyld_")
            || clean.starts_with("dyld_")
            || clean.starts_with("dispatch_")
            || clean.starts_with("mach_")
            || clean.starts_with("copyfile")
            || clean.starts_with("fcopyfile")
            || clean.starts_with("fclonefile")
            || clean.starts_with("CCRandom")
            || clean.starts_with("CC_")
            || clean.starts_with("sysctl")
            || clean.starts_with("memset_pattern")
            || clean.contains("$DARWIN_")
            || matches!(
                clean,
                "bzero" | "confstr" | "getpeereid" | "fsetattrlist" | "setattrlist" | "strerror_r"
            )
        {
            return true;
        }

        if let Some(stripped) = clean.strip_suffix("64")
            && POSIX_SET.contains(stripped)
        {
            return true;
        }

        false
    }

    // ─── Linux / ELF ───────────────────────────────────────────────────────────

    fn classify_elf(raw: &str, target: &Target) -> SymbolRoute {
        let sym_name = raw
            .strip_prefix("__imp_")
            .or_else(|| raw.strip_prefix("_imp_"))
            .unwrap_or(raw);
        let clean = sym_name.trim_start_matches('_');

        if raw.is_empty() || sym_name.is_empty() || clean.is_empty() {
            return SymbolRoute::Undefined;
        }

        if matches!(
            sym_name,
            "_GLOBAL_OFFSET_TABLE_" | "__dso_handle" | "__ehdr_start"
        ) {
            return SymbolRoute::LinkerSynthesized;
        }

        if Self::is_internal(raw) || Self::is_internal(sym_name) {
            return SymbolRoute::InternalRuntime;
        }
        if crate::intrinsics::IntrinsicsEngine::is_intrinsic(raw)
            || crate::intrinsics::IntrinsicsEngine::is_intrinsic(sym_name)
            || crate::intrinsics::IntrinsicsEngine::is_intrinsic(clean)
        {
            return SymbolRoute::Intrinsic;
        }

        // Required Adesh runtime symbols must not be silently treated as dynamic libc imports
        if Self::is_adesh_runtime_symbol(raw) || Self::is_adesh_runtime_symbol(sym_name) {
            return SymbolRoute::Undefined;
        }

        // Only genuine C library / POSIX symbols may be imported from the
        // system C library. Previously EVERY unknown symbol was routed to
        // `DllImport { libc.so.6 }`, which silently turned a typo or a
        // missing module into a runtime loader error (or worse). An
        // arbitrary undefined name must fail the link.
        // GNU libc_nonshared supplies pthread_atfork and calls this entry
        // with the linked image's __dso_handle.
        let gnu_atfork =
            sym_name == "__register_atfork" && target.libc_flavor == crate::target::LibcFlavor::Gnu;
        if !gnu_atfork && !Self::is_libc_or_posix_symbol(raw) {
            return SymbolRoute::Undefined;
        }

        // Data objects must be recorded as objects: a function stub
        // synthesizer must never produce code for a symbol whose address
        // carries data (e.g. `stdout`), and the layout stage must reject
        // absolute relocations against imported data (no COPY-relocation
        // support yet).
        if Self::is_libc_data_symbol(raw) {
            return SymbolRoute::DllImport {
                dll: "libc.so.6",
                name: sym_name.to_string(),
                is_data: true,
            };
        }

        let dll = if raw.starts_with("_Unwind_") || sym_name.starts_with("_Unwind_") {
            "libgcc_s.so.1"
        } else if Self::is_libm_symbol(raw) && target.libc_flavor == crate::target::LibcFlavor::Gnu
        {
            "libm.so.6"
        } else {
            "libc.so.6"
        };
        SymbolRoute::DllImport {
            dll,
            name: sym_name.to_string(),
            is_data: false,
        }
    }

    /// True for libc/POSIX *data objects* that may be imported on ELF.
    /// Address-of-imported-data is not supported in Adesh links yet (no
    /// COPY relocations, no GOT-indirect loads), so these must be diagnosed
    /// rather than resolved through a function stub.
    fn is_libc_data_symbol(sym: &str) -> bool {
        let raw = sym
            .strip_prefix("__imp_")
            .or_else(|| sym.strip_prefix("_imp_"))
            .unwrap_or(sym);
        matches!(
            raw,
            "stdout"
                | "stderr"
                | "stdin"
                | "environ"
                | "__environ"
                | "optarg"
                | "optind"
                | "opterr"
                | "optopt"
        )
    }

    // ─── macOS / Mach-O ────────────────────────────────────────────────────────

    /// Absolute install names for the Apple frameworks the Adesh / Rust
    /// runtime actually imports on Darwin. Paths match what `clang
    /// -framework …` embeds so dyld's two-level namespace resolves
    /// identically to system-linked binaries.
    pub const MACHO_LIBSYSTEM: &'static str = "/usr/lib/libSystem.B.dylib";
    pub const MACHO_COREFOUNDATION: &'static str =
        "/System/Library/Frameworks/CoreFoundation.framework/Versions/A/CoreFoundation";
    pub const MACHO_SECURITY: &'static str =
        "/System/Library/Frameworks/Security.framework/Versions/A/Security";
    pub const MACHO_SYSTEMCONFIGURATION: &'static str =
        "/System/Library/Frameworks/SystemConfiguration.framework/Versions/A/SystemConfiguration";

    /// Map a cleaned C symbol to an Apple framework install name when it is
    /// not a libSystem export. Prefixes mirror the AOT driver's
    /// `-framework CoreFoundation/Security/SystemConfiguration` set.
    fn macho_framework_for(clean: &str) -> Option<&'static str> {
        // CoreFoundation: CFRelease, CFString*, kCFAllocatorDefault, …
        if clean.starts_with("CF") || clean.starts_with("kCF") {
            return Some(Self::MACHO_COREFOUNDATION);
        }
        // Security.framework: SecRandomCopyBytes, SecKeychain*, SecTrust*, kSec*,
        // AuthorizationCreate / AuthorizationExecuteWithPrivileges (security-framework crate), …
        if clean.starts_with("Sec")
            || clean.starts_with("kSec")
            || clean.starts_with("Authorization")
            || clean.starts_with("kAuthorization")
        {
            return Some(Self::MACHO_SECURITY);
        }
        // SystemConfiguration: SCDynamicStoreCopyProxies, SCNetworkReachability*,
        // kSC* CFString constants, …
        if clean.starts_with("SC") || clean.starts_with("kSC") {
            return Some(Self::MACHO_SYSTEMCONFIGURATION);
        }
        None
    }

    /// Apple CFString / framework data constants use a leading `k` plus a
    /// capital letter (`kSec*`, `kCF*`, `kSC*`, `kAuthorization*`, …). Function
    /// exports (`Sec*`, `CF*`, `SC*`, `Authorization*`) are not data.
    fn macho_is_framework_data_constant(logical: &str) -> bool {
        let mut chars = logical.chars();
        matches!(
            (chars.next(), chars.next()),
            (Some('k'), Some(c)) if c.is_ascii_uppercase()
        )
    }

    /// Strip Darwin versioned-symbol suffixes (`$NOCANCEL`, `$INODE64`,
    /// `$UNIX2003`, …) for allow-list membership. The bind name dyld looks
    /// up must keep the suffix — only the classifier's libc/framework
    /// lookup uses the logical base.
    fn macho_logical_name(clean: &str) -> &str {
        match clean.split_once('$') {
            Some((base, _)) if !base.is_empty() => base,
            _ => clean,
        }
    }

    fn classify_macho(raw: &str) -> SymbolRoute {
        let sym_name = raw
            .strip_prefix("__imp_")
            .or_else(|| raw.strip_prefix("_imp_"))
            .unwrap_or(raw);
        let clean = sym_name.trim_start_matches('_');

        if raw.is_empty() || sym_name.is_empty() || clean.is_empty() {
            return SymbolRoute::Undefined;
        }

        if Self::is_internal(raw) || Self::is_internal(sym_name) {
            return SymbolRoute::InternalRuntime;
        }
        if crate::intrinsics::IntrinsicsEngine::is_intrinsic(raw)
            || crate::intrinsics::IntrinsicsEngine::is_intrinsic(sym_name)
            || crate::intrinsics::IntrinsicsEngine::is_intrinsic(clean)
        {
            return SymbolRoute::Intrinsic;
        }

        // Required Adesh runtime symbols must not be silently treated as dynamic libSystem imports
        if Self::is_adesh_runtime_symbol(raw) || Self::is_adesh_runtime_symbol(sym_name) {
            return SymbolRoute::Undefined;
        }

        // dyld TLV bootstrap & destructor registration: real libSystem exports
        // (not InternalRuntime).
        if clean == "tlv_bootstrap" || sym_name == "__tlv_bootstrap" || sym_name == "tlv_bootstrap"
        {
            return SymbolRoute::DllImport {
                dll: Self::MACHO_LIBSYSTEM,
                name: "__tlv_bootstrap".to_string(),
                is_data: true,
            };
        }
        if clean == "tlv_atexit" || sym_name == "__tlv_atexit" || sym_name == "tlv_atexit" {
            return SymbolRoute::DllImport {
                dll: Self::MACHO_LIBSYSTEM,
                name: "__tlv_atexit".to_string(),
                is_data: false,
            };
        }

        // Linker-internal symbol names are *logical* C names: the Mach-O
        // object reader strips the ABI underscore from every external symbol
        // (`_puts` -> `puts`, `__NSGetArgc` -> `_NSGetArgc`). The bind name
        // dyld looks up in the dylib's export trie must carry exactly that
        // one underscore back, so prepend it unconditionally. A conditional
        // "add `_` unless one is already there" rule turns the libSystem
        // export `__NSGetArgc` into `_NSGetArgc`, which dyld reports as
        // `Symbol not found`. Versioned Darwin symbols keep their `$…`
        // suffix here (`_close$NOCANCEL`).
        let name = format!("_{}", sym_name);
        let logical = Self::macho_logical_name(clean);

        // Apple frameworks the Rust std / Adesh runtime pull in (mirrors the
        // AOT `-framework` set). Checked before the libSystem allow-list so
        // CFRelease et al. are not rejected as undefined. CFString constants
        // (`kSec*`, `kCF*`, `kSC*`, …) are data binds; function exports are not.
        if let Some(dll) = Self::macho_framework_for(logical) {
            return SymbolRoute::DllImport {
                dll,
                name,
                is_data: Self::macho_is_framework_data_constant(logical),
            };
        }

        // Only genuine C library / POSIX symbols may be imported from libSystem.
        // Versioned names (`close$NOCANCEL`) must match via their logical base.
        if !Self::is_libc_or_posix_symbol(raw)
            && !Self::is_libc_or_posix_symbol(sym_name)
            && !Self::is_libc_or_posix_symbol(logical)
        {
            return SymbolRoute::Undefined;
        }

        let is_data = Self::is_libc_data_symbol(raw)
            || Self::is_libc_data_symbol(sym_name)
            || Self::is_libc_data_symbol(logical);
        SymbolRoute::DllImport {
            dll: Self::MACHO_LIBSYSTEM,
            name,
            is_data,
        }
    }
}

#[cfg(test)]
mod windows_kernel32_routing_tests {
    use super::*;

    #[test]
    fn routes_rust_std_drive_apis_to_kernel32() {
        for sym in [
            "GetLogicalDrives",
            "QueryDosDeviceW",
            "QueryDosDeviceA",
            "__imp_GetLogicalDrives",
            "__imp_QueryDosDeviceW",
            "CreateIoCompletionPort",
            "GetQueuedCompletionStatus",
            "GetQueuedCompletionStatusEx",
            "PostQueuedCompletionStatus",
            "__imp_GetQueuedCompletionStatus",
            "__imp_PostQueuedCompletionStatus",
        ] {
            assert_eq!(
                OsApiRouter::windows_dll_for(sym),
                Some("KERNEL32.dll"),
                "{sym} must route to KERNEL32 for PE + libadesh_runtime links"
            );
        }
        assert_eq!(
            OsApiRouter::windows_dll_for("WSAPoll"),
            Some("ws2_32.dll"),
            "WSAPoll must route to ws2_32.dll"
        );
    }
}

#[cfg(test)]
mod macho_framework_routing_tests {
    use super::*;
    use crate::target::Target;

    fn macho_target() -> Target {
        Target::from_triple("aarch64-apple-darwin").expect("darwin target")
    }

    #[test]
    fn routes_cf_release_to_corefoundation() {
        let route = OsApiRouter::classify("CFRelease", &macho_target());
        assert_eq!(
            route,
            SymbolRoute::DllImport {
                dll: OsApiRouter::MACHO_COREFOUNDATION,
                name: "_CFRelease".to_string(),
                is_data: false,
            }
        );
    }

    #[test]
    fn routes_kqueue_and_kevent_to_libsystem() {
        for sym in ["kqueue", "kevent", "kevent64"] {
            let route = OsApiRouter::classify(sym, &macho_target());
            assert_eq!(
                route,
                SymbolRoute::DllImport {
                    dll: OsApiRouter::MACHO_LIBSYSTEM,
                    name: format!("_{sym}"),
                    is_data: false,
                }
            );
        }
    }

    #[test]
    fn routes_sec_random_to_security() {
        let route = OsApiRouter::classify("SecRandomCopyBytes", &macho_target());
        assert_eq!(
            route,
            SymbolRoute::DllImport {
                dll: OsApiRouter::MACHO_SECURITY,
                name: "_SecRandomCopyBytes".to_string(),
                is_data: false,
            }
        );
    }

    #[test]
    fn routes_ksec_constants_to_security_as_data() {
        let target = macho_target();
        for sym in [
            "kSecKeyAlgorithmRSASignatureMessagePSSSHA512",
            "kSecClass",
            "kSecMatchLimit",
            "kSecAttrKeyType",
        ] {
            let route = OsApiRouter::classify(sym, &target);
            assert_eq!(
                route,
                SymbolRoute::DllImport {
                    dll: OsApiRouter::MACHO_SECURITY,
                    name: format!("_{sym}"),
                    is_data: true,
                },
                "{sym} must be a Security.framework data bind (not libSystem / not a stub)"
            );
        }
    }

    #[test]
    fn routes_kcf_and_ksc_constants_as_framework_data() {
        let target = macho_target();
        let route = OsApiRouter::classify("kCFAllocatorDefault", &target);
        assert_eq!(
            route,
            SymbolRoute::DllImport {
                dll: OsApiRouter::MACHO_COREFOUNDATION,
                name: "_kCFAllocatorDefault".to_string(),
                is_data: true,
            }
        );
        let route = OsApiRouter::classify("kSCPropNetProxiesHTTPEnable", &target);
        assert_eq!(
            route,
            SymbolRoute::DllImport {
                dll: OsApiRouter::MACHO_SYSTEMCONFIGURATION,
                name: "_kSCPropNetProxiesHTTPEnable".to_string(),
                is_data: true,
            }
        );
    }

    #[test]
    fn routes_sc_dynamic_store_to_systemconfiguration() {
        let route = OsApiRouter::classify("SCDynamicStoreCopyProxies", &macho_target());
        assert_eq!(
            route,
            SymbolRoute::DllImport {
                dll: OsApiRouter::MACHO_SYSTEMCONFIGURATION,
                name: "_SCDynamicStoreCopyProxies".to_string(),
                is_data: false,
            }
        );
    }

    #[test]
    fn still_routes_puts_to_libsystem() {
        let route = OsApiRouter::classify("puts", &macho_target());
        assert_eq!(
            route,
            SymbolRoute::DllImport {
                dll: OsApiRouter::MACHO_LIBSYSTEM,
                name: "_puts".to_string(),
                is_data: false,
            }
        );
    }

    #[test]
    fn routes_darwin_versioned_symbols_keeping_bind_suffix() {
        let target = macho_target();
        for (raw, bind) in [
            ("close$NOCANCEL", "_close$NOCANCEL"),
            ("opendir$INODE64", "_opendir$INODE64"),
            ("readdir$INODE64", "_readdir$INODE64"),
            ("fdopendir$INODE64", "_fdopendir$INODE64"),
        ] {
            let route = OsApiRouter::classify(raw, &target);
            assert_eq!(
                route,
                SymbolRoute::DllImport {
                    dll: OsApiRouter::MACHO_LIBSYSTEM,
                    name: bind.to_string(),
                    is_data: false,
                },
                "versioned Darwin symbol {raw}"
            );
        }
    }

    #[test]
    fn routes_tlv_bootstrap_to_libsystem_not_internal() {
        assert!(
            !OsApiRouter::is_internal("__tlv_bootstrap"),
            "__tlv_bootstrap must not be classified as linker-internal"
        );
        let route = OsApiRouter::classify("__tlv_bootstrap", &macho_target());
        assert_eq!(
            route,
            SymbolRoute::DllImport {
                dll: OsApiRouter::MACHO_LIBSYSTEM,
                name: "__tlv_bootstrap".to_string(),
                is_data: true,
            }
        );
    }

    #[test]
    fn routes_tlv_atexit_to_libsystem_not_internal() {
        for sym in ["_tlv_atexit", "__tlv_atexit", "tlv_atexit"] {
            assert!(
                !OsApiRouter::is_internal(sym),
                "{sym} must not be classified as linker-internal"
            );
            let route = OsApiRouter::classify(sym, &macho_target());
            assert_eq!(
                route,
                SymbolRoute::DllImport {
                    dll: OsApiRouter::MACHO_LIBSYSTEM,
                    name: "__tlv_atexit".to_string(),
                    is_data: false,
                },
                "{sym} must route to libSystem __tlv_atexit"
            );
        }
    }

    #[test]
    fn routes_authorization_apis_to_security_framework() {
        let target = macho_target();
        // Object reader strips the ABI underscore; classify sees the logical
        // C name and re-adds exactly one `_` for the dyld bind name.
        for sym in [
            "AuthorizationCreate",
            "AuthorizationCreateFromExternalForm",
            "AuthorizationExecuteWithPrivileges",
            "AuthorizationMakeExternalForm",
        ] {
            let route = OsApiRouter::classify(sym, &target);
            assert_eq!(
                route,
                SymbolRoute::DllImport {
                    dll: OsApiRouter::MACHO_SECURITY,
                    name: format!("_{sym}"),
                    is_data: false,
                },
                "{sym} must route to Security.framework"
            );
        }
    }

    #[test]
    fn routes_ifaddrs_and_memset_pattern_to_libsystem() {
        let target = macho_target();
        for sym in [
            "getifaddrs",
            "freeifaddrs",
            "if_nametoindex",
            "if_indextoname",
            "memset_pattern4",
            "memset_pattern8",
            "memset_pattern16",
            "fileno",
        ] {
            let route = OsApiRouter::classify(sym, &target);
            assert_eq!(
                route,
                SymbolRoute::DllImport {
                    dll: OsApiRouter::MACHO_LIBSYSTEM,
                    name: format!("_{sym}"),
                    is_data: false,
                },
                "{sym} must route to libSystem"
            );
        }
    }
}

#[cfg(test)]
mod windows_schannel_and_gs_routing_tests {
    use super::*;
    use crate::target::Target;

    fn pe_target() -> Target {
        Target::from_triple("x86_64-pc-windows-msvc").expect("windows target")
    }

    #[test]
    fn routes_schannel_imports_to_secur32_crypt32_ncrypt() {
        for (sym, dll) in [
            ("AcquireCredentialsHandleA", "secur32.dll"),
            ("__imp_AcquireCredentialsHandleA", "secur32.dll"),
            ("InitializeSecurityContextW", "secur32.dll"),
            ("__imp_InitializeSecurityContextW", "secur32.dll"),
            ("DeleteSecurityContext", "secur32.dll"),
            ("FreeContextBuffer", "secur32.dll"),
            ("FreeCredentialsHandle", "secur32.dll"),
            ("QueryContextAttributesW", "secur32.dll"),
            ("CertCreateCertificateContext", "crypt32.dll"),
            ("__imp_CertAddCertificateContextToStore", "crypt32.dll"),
            ("CertSetCertificateContextProperty", "crypt32.dll"),
            ("CertVerifyTimeValidity", "crypt32.dll"),
            ("PFXImportCertStore", "crypt32.dll"),
            ("__imp_PFXExportCertStore", "crypt32.dll"),
            ("CryptEncodeObjectEx", "crypt32.dll"),
            ("CryptDecodeObjectEx", "crypt32.dll"),
            ("CryptStringToBinaryA", "crypt32.dll"),
            ("CryptStringToBinaryW", "crypt32.dll"),
            ("CryptBinaryToStringW", "crypt32.dll"),
            ("CryptAcquireCertificatePrivateKey", "crypt32.dll"),
            ("CryptFindCertificateKeyProvInfo", "crypt32.dll"),
            ("__imp_CryptAcquireCertificatePrivateKey", "crypt32.dll"),
            ("CryptAcquireContextA", "advapi32.dll"),
            ("CryptAcquireContextW", "advapi32.dll"),
            ("CryptGenKey", "advapi32.dll"),
            ("CryptReleaseContext", "advapi32.dll"),
            ("NCryptFreeObject", "ncrypt.dll"),
            ("__imp_NCryptFreeObject", "ncrypt.dll"),
            ("NCryptOpenKey", "ncrypt.dll"),
        ] {
            assert_eq!(
                OsApiRouter::windows_dll_for(sym),
                Some(dll),
                "{sym} must route to {dll}"
            );
            let route = OsApiRouter::classify(sym, &pe_target());
            match route {
                SymbolRoute::DllImport {
                    dll: got,
                    is_data: false,
                    ..
                } => assert_eq!(got, dll, "{sym}"),
                other => panic!("{sym} expected DllImport({dll}), got {other:?}"),
            }
        }
    }

    #[test]
    fn routes_gs_symbols_as_intrinsics() {
        let target = pe_target();
        for sym in [
            "__GSHandlerCheck",
            "__security_cookie",
            "__security_check_cookie",
        ] {
            assert!(
                crate::intrinsics::IntrinsicsEngine::is_intrinsic(sym),
                "{sym} must be a synthesizable intrinsic"
            );
            assert_eq!(
                OsApiRouter::classify(sym, &target),
                SymbolRoute::Intrinsic,
                "{sym}"
            );
        }

        let gs =
            crate::intrinsics::IntrinsicsEngine::emit_intrinsic_code("__GSHandlerCheck", &target);
        assert_eq!(gs, vec![0xb8, 0x01, 0x00, 0x00, 0x00, 0xc3]);

        let cookie =
            crate::intrinsics::IntrinsicsEngine::emit_intrinsic_code("__security_cookie", &target);
        assert_eq!(cookie, vec![0x32, 0xa2, 0xdf, 0x2d, 0x99, 0x2b, 0x00, 0x00]);

        let check = crate::intrinsics::IntrinsicsEngine::emit_intrinsic_code(
            "__security_check_cookie",
            &target,
        );
        assert_eq!(check, vec![0xc3]);
    }
}

#[cfg(test)]
mod gnu_routing_tests {
    use super::*;

    #[test]
    fn gnu_atfork_registration_is_a_libc_function() {
        let target = Target::x86_64_linux();
        assert!(matches!(
            OsApiRouter::classify("__register_atfork", &target),
            SymbolRoute::DllImport {
                dll: "libc.so.6",
                is_data: false,
                ..
            }
        ));
        assert_eq!(
            OsApiRouter::classify("__register_atfork_typo", &target),
            SymbolRoute::Undefined
        );
    }
}
