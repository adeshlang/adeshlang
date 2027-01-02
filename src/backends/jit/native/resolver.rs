//! Unified Host Symbol Resolution for Native JIT.
//!
//! Maps external runtime function names (builtins, ARC, print helpers, C library functions)
//! to their physical host memory addresses.

use crate::backends::common::builtins::RuntimeValue;
use adesh_runtime::native_abi::assertions;
use rustc_hash::FxHashMap;
use std::sync::OnceLock;

/// Universal symbol resolver interface for in-memory JIT execution.
pub trait HostSymbolResolver {
    /// Look up an absolute host memory address by symbol name.
    fn resolve(&self, symbol: &str) -> Option<*const u8>;
}

static BASE_HOST_SYMBOLS: OnceLock<FxHashMap<String, usize>> = OnceLock::new();

/// Standard Host Symbol Resolver populated with Adesh runtime bridges,
/// ARC FFI, and C runtime symbols.
pub struct StandardHostSymbolResolver {
    base: &'static FxHashMap<String, usize>,
    custom: FxHashMap<String, usize>,
}

unsafe impl Send for StandardHostSymbolResolver {}
unsafe impl Sync for StandardHostSymbolResolver {}

impl Default for StandardHostSymbolResolver {
    fn default() -> Self {
        Self::new()
    }
}

impl StandardHostSymbolResolver {
    /// Create a new host symbol resolver backed by the process-wide cached
    /// runtime symbol table (zero per-run allocations).
    pub fn new() -> Self {
        Self {
            base: BASE_HOST_SYMBOLS.get_or_init(Self::build_base_symbols),
            custom: FxHashMap::default(),
        }
    }

    fn build_base_symbols() -> FxHashMap<String, usize> {
        let mut symbols: FxHashMap<String, *const u8> = FxHashMap::default();

        // Keep this list aligned with the symbols emitted by native/lower.rs.
        // The former resolver registered printing and composite helpers but
        // omitted scalar boxing helpers (notably `aot_make_i64`).  As a
        // result, a program containing an object literal could print its
        // first string and then fail during loading before any code ran.
        macro_rules! register_aot {
            ($($symbol:ident),+ $(,)?) => {
                $(
                    symbols.insert(
                        stringify!($symbol).to_string(),
                        crate::backends::aot::runtime_bridge::$symbol as *const u8,
                    );
                )+
            };
        }

        // Versioned ABI exports share the runtime implementation with AOT.
        macro_rules! register_v2 {
            ($($symbol:ident),+ $(,)?) => {
                $(symbols.insert(stringify!($symbol).to_string(),
                    adesh_runtime::abi_v2::$symbol as *const u8);)+
            };
        }
        register_v2!(
            adesh_v2_negotiate,
            adesh_v2_validate,
            adesh_v2_release,
            adesh_v2_transfer,
            adesh_v2_index,
            adesh_v2_append,
            adesh_v2_string_new,
            adesh_v2_array_new
        );
        // 1. Standard C library functions
        symbols.insert("printf".to_string(), libc::printf as *const u8);
        symbols.insert("malloc".to_string(), libc::malloc as *const u8);
        symbols.insert("free".to_string(), libc::free as *const u8);
        symbols.insert("memcpy".to_string(), libc::memcpy as *const u8);
        symbols.insert("puts".to_string(), libc::puts as *const u8);
        symbols.insert("aot_abort_str".to_string(), jit_aot_abort_str as *const u8);
        // These adapters deliberately use the AOT bridge value table, which
        // is also used by the scalar/container boxing entries below.
        symbols.insert("aot_typeof".to_string(), jit_aot_typeof as *const u8);
        symbols.insert("aot_sizeof".to_string(), jit_aot_sizeof as *const u8);
        symbols.insert("aot_clock".to_string(), jit_aot_clock as *const u8);
        // `Date.now` lowers to `aot_date_now`; keep it in the host table so
        // Adesh NJIT does not depend on dlsym pulling a DCE'd runtime symbol.
        symbols.insert(
            "aot_date_now".to_string(),
            adesh_runtime::aot_date_now as *const u8,
        );
        symbols.insert(
            "aot_alloc".to_string(),
            adesh_runtime::aot_alloc as *const u8,
        );
        symbols.insert("aot_free".to_string(), adesh_runtime::aot_free as *const u8);
        symbols.insert(
            "aot_get_index_handle".to_string(),
            crate::backends::aot::runtime_bridge::aot_get_index as *const u8,
        );
        symbols.insert(
            "aot_make_error".to_string(),
            crate::backends::aot::runtime_bridge::aot_make_error as *const u8,
        );
        symbols.insert(
            "aot_make_set_from".to_string(),
            crate::backends::aot::runtime_bridge::aot_make_set_from as *const u8,
        );
        symbols.insert(
            "aot_slice_array".to_string(),
            crate::backends::aot::runtime_bridge::aot_slice_array as *const u8,
        );
        symbols.insert(
            "aot_array_init".to_string(),
            crate::backends::aot::runtime_bridge::aot_array_init as *const u8,
        );
        symbols.insert("aot_input".to_string(), jit_aot_input as *const u8);
        symbols.insert(
            "aot_input_mock".to_string(),
            crate::backends::aot::runtime_bridge::aot_input_mock as *const u8,
        );
        symbols.insert(
            "aot_input_confirm".to_string(),
            crate::backends::aot::runtime_bridge::aot_input_confirm as *const u8,
        );
        symbols.insert(
            "aot_input_password".to_string(),
            crate::backends::aot::runtime_bridge::aot_input_password as *const u8,
        );
        symbols.insert(
            "aot_input_select".to_string(),
            crate::backends::aot::runtime_bridge::aot_input_select as *const u8,
        );
        symbols.insert(
            "aot_input_select_enum".to_string(),
            crate::backends::aot::runtime_bridge::aot_input_select_enum as *const u8,
        );
        symbols.insert(
            "aot_input_select_key".to_string(),
            crate::backends::aot::runtime_bridge::aot_input_select_key as *const u8,
        );
        symbols.insert(
            "aot_input_checkbox".to_string(),
            crate::backends::aot::runtime_bridge::aot_input_checkbox as *const u8,
        );
        symbols.insert(
            "aot_input_radio".to_string(),
            crate::backends::aot::runtime_bridge::aot_input_radio as *const u8,
        );
        symbols.insert(
            "aot_input_fuzzy".to_string(),
            crate::backends::aot::runtime_bridge::aot_input_fuzzy as *const u8,
        );
        symbols.insert(
            "aot_input_slider".to_string(),
            crate::backends::aot::runtime_bridge::aot_input_slider as *const u8,
        );
        symbols.insert(
            "aot_input_tree".to_string(),
            crate::backends::aot::runtime_bridge::aot_input_tree as *const u8,
        );
        symbols.insert(
            "aot_input_table".to_string(),
            crate::backends::aot::runtime_bridge::aot_input_table as *const u8,
        );
        symbols.insert(
            "aot_input_datepicker".to_string(),
            crate::backends::aot::runtime_bridge::aot_input_datepicker as *const u8,
        );
        symbols.insert(
            "aot_input_datetime".to_string(),
            crate::backends::aot::runtime_bridge::aot_input_datetime as *const u8,
        );
        symbols.insert(
            "aot_input_timepicker".to_string(),
            crate::backends::aot::runtime_bridge::aot_input_timepicker as *const u8,
        );
        symbols.insert(
            "aot_input_color".to_string(),
            crate::backends::aot::runtime_bridge::aot_input_color as *const u8,
        );
        symbols.insert(
            "aot_input_pin".to_string(),
            crate::backends::aot::runtime_bridge::aot_input_pin as *const u8,
        );
        symbols.insert(
            "aot_input_diff".to_string(),
            crate::backends::aot::runtime_bridge::aot_input_diff as *const u8,
        );
        symbols.insert(
            "aot_input_hotkey".to_string(),
            crate::backends::aot::runtime_bridge::aot_input_hotkey as *const u8,
        );
        symbols.insert(
            "aot_input_form".to_string(),
            crate::backends::aot::runtime_bridge::aot_input_form as *const u8,
        );
        symbols.insert(
            "aot_input_method".to_string(),
            crate::backends::aot::runtime_bridge::aot_input_method as *const u8,
        );
        symbols.insert(
            "aot_string_concat_cstr".to_string(),
            jit_aot_string_concat_cstr as *const u8,
        );
        symbols.insert(
            "aot_value_to_string_cstr".to_string(),
            jit_aot_value_to_string_cstr as *const u8,
        );
        symbols.insert(
            "aot_to_int".to_string(),
            crate::backends::aot::runtime_bridge::aot_to_int as *const u8,
        );
        symbols.insert(
            "aot_to_float".to_string(),
            crate::backends::aot::runtime_bridge::aot_to_float as *const u8,
        );
        symbols.insert(
            "aot_to_bool".to_string(),
            crate::backends::aot::runtime_bridge::aot_to_bool as *const u8,
        );
        symbols.insert(
            "aot_to_string".to_string(),
            crate::backends::aot::runtime_bridge::aot_to_string as *const u8,
        );
        symbols.insert(
            "aot_format_value".to_string(),
            jit_aot_format_value as *const u8,
        );
        symbols.insert("aot_assert".to_string(), jit_aot_assert as *const u8);
        symbols.insert("aot_assert_eq".to_string(), jit_aot_assert_eq as *const u8);
        symbols.insert("aot_assert_ne".to_string(), jit_aot_assert_ne as *const u8);
        symbols.insert(
            "aot_print_string".to_string(),
            jit_aot_print_string as *const u8,
        );
        symbols.insert(
            "aot_make_array_spread".to_string(),
            jit_aot_make_array_spread as *const u8,
        );
        symbols.insert("aot_unbox".to_string(), jit_aot_unbox as *const u8);
        symbols.insert(
            "aot_float_mod_bits".to_string(),
            adesh_runtime::native_abi::aot_float_mod_bits as *const u8,
        );
        symbols.insert(
            "aot_unbox_int".to_string(),
            crate::backends::aot::runtime_bridge::aot_unbox_int as *const u8,
        );
        symbols.insert(
            "aot_unbox_f64_bits".to_string(),
            crate::backends::aot::runtime_bridge::aot_unbox_f64_bits as *const u8,
        );
        symbols.insert(
            "aot_wide_lo".to_string(),
            crate::backends::aot::runtime_bridge::aot_wide_lo as *const u8,
        );
        symbols.insert(
            "aot_wide_hi".to_string(),
            crate::backends::aot::runtime_bridge::aot_wide_hi as *const u8,
        );
        symbols.insert(
            "aot_check_wide_arith".to_string(),
            crate::backends::aot::runtime_bridge::aot_check_wide_arith as *const u8,
        );

        // Scalar values, containers, object access, and the generic runtime
        // operations used by the direct HIR -> Machine IR lowering path.
        register_aot!(
            aot_make_i8,
            aot_make_i16,
            aot_make_i32,
            aot_make_i64,
            aot_make_int,
            aot_make_u8,
            aot_make_u16,
            aot_make_u32,
            aot_make_u64,
            aot_make_u128,
            aot_make_i128,
            aot_make_f32,
            aot_make_f64,
            aot_make_bool,
            aot_make_char,
            aot_make_null,
            aot_make_tuple,
            aot_make_set,
            aot_make_range,
            aot_get_index,
            aot_get_index_i64_unboxed,
            aot_get_index_f64_bits,
            aot_get_index_int,
            aot_pointer_load,
            aot_pointer_store,
            aot_get_index_f32_bits,
            aot_unbox_f32_bits,
            aot_set_index,
            aot_set_index_i64,
            aot_len,
            aot_length,
            aot_capacity,
            aot_metadata_size,
            aot_first,
            aot_last,
            aot_push,
            aot_pop,
            aot_insert,
            aot_remove,
            aot_reverse,
            aot_extend,
            aot_call_method,
            aot_collections_new,
            aot_parallel_for_each,
            aot_array_for_each,
            aot_array_filter,
            aot_array_map,
            aot_array_reduce,
            aot_array_query,
            aot_promise_from_executor,
            aot_call_indirect,
            aot_closure_of,
            aot_register_closure,
            aot_contains,
            aot_has_exception,
            aot_get_exception,
            aot_clear_exception,
            aot_throw_exception,
            aot_value_eq,
            aot_value_compare,
            aot_value_strict_eq,
            aot_spread,
            aot_print_i8,
            aot_print_i16,
            aot_print_i32,
            aot_print_null,
        );

        // Free-function aliases emitted by some call sites / LIR leftovers.
        symbols.insert(
            "first".to_string(),
            crate::backends::aot::runtime_bridge::aot_first as *const u8,
        );
        symbols.insert(
            "last".to_string(),
            crate::backends::aot::runtime_bridge::aot_last as *const u8,
        );
        // Lambda / closure boxing used by lower_to_handle(HirExpr::Lambda).
        symbols.insert(
            "aot_make_function".to_string(),
            adesh_runtime::aot_make_function as *const u8,
        );

        // Native lowering uses `release` terminology while the shared AOT
        // bridge exposes the same operation as `aot_free_handle`.  It is
        // important to use this bridge (rather than the similarly named
        // function in a separate runtime crate), because all boxing helpers
        // above allocate handles in this bridge's table.
        symbols.insert(
            "aot_struct_copy".to_string(),
            crate::backends::aot::runtime_bridge::aot_struct_copy as *const u8,
        );
        symbols.insert(
            "aot_release_handle".to_string(),
            crate::backends::aot::runtime_bridge::aot_free_handle as *const u8,
        );
        symbols.insert(
            "aot_release_upgraded".to_string(),
            crate::backends::aot::runtime_bridge::aot_release_upgraded as *const u8,
        );
        symbols.insert(
            "aot_release_weak".to_string(),
            crate::backends::aot::runtime_bridge::aot_release_weak as *const u8,
        );
        symbols.insert(
            "aot_copy_of_field".to_string(),
            crate::backends::aot::runtime_bridge::aot_copy_of_field as *const u8,
        );
        symbols.insert(
            "aot_retain_instance".to_string(),
            crate::backends::aot::runtime_bridge::aot_retain_instance as *const u8,
        );
        symbols.insert(
            "aot_release_instance".to_string(),
            crate::backends::aot::runtime_bridge::aot_release_instance as *const u8,
        );
        symbols.insert(
            "aot_finish_class_object".to_string(),
            crate::backends::aot::runtime_bridge::aot_finish_class_object as *const u8,
        );
        symbols.insert(
            "aot_finish_struct".to_string(),
            adesh_runtime::aot_finish_struct as *const u8,
        );
        symbols.insert(
            "aot_abort_class_if_exception".to_string(),
            crate::backends::aot::runtime_bridge::aot_abort_class_if_exception as *const u8,
        );
        symbols.insert(
            "aot_mark_parent_complete".to_string(),
            crate::backends::aot::runtime_bridge::aot_mark_parent_complete as *const u8,
        );
        symbols.insert(
            "aot_register_class_drop".to_string(),
            crate::backends::aot::runtime_bridge::aot_register_class_drop as *const u8,
        );

        // 2. AOT / Runtime bridge print functions
        symbols.insert(
            "aot_print_i64".to_string(),
            crate::backends::aot::runtime_bridge::aot_print_i64 as *const u8,
        );
        symbols.insert(
            "aot_print_u8".to_string(),
            crate::backends::aot::runtime_bridge::aot_print_u8 as *const u8,
        );
        symbols.insert(
            "aot_print_u16".to_string(),
            crate::backends::aot::runtime_bridge::aot_print_u16 as *const u8,
        );
        symbols.insert(
            "aot_print_u32".to_string(),
            crate::backends::aot::runtime_bridge::aot_print_u32 as *const u8,
        );
        symbols.insert(
            "aot_print_u64".to_string(),
            crate::backends::aot::runtime_bridge::aot_print_u64 as *const u8,
        );
        symbols.insert(
            "aot_print_f32".to_string(),
            crate::backends::aot::runtime_bridge::aot_print_f32 as *const u8,
        );
        symbols.insert(
            "aot_print_f64".to_string(),
            crate::backends::aot::runtime_bridge::aot_print_f64 as *const u8,
        );
        symbols.insert(
            "aot_math_f64".to_string(),
            crate::backends::aot::runtime_bridge::aot_math_f64 as *const u8,
        );
        symbols.insert(
            "aot_math_gcd".to_string(),
            crate::backends::aot::runtime_bridge::aot_math_gcd as *const u8,
        );
        symbols.insert(
            "aot_math_lcm".to_string(),
            crate::backends::aot::runtime_bridge::aot_math_lcm as *const u8,
        );
        symbols.insert(
            "aot_math_factorial".to_string(),
            crate::backends::aot::runtime_bridge::aot_math_factorial as *const u8,
        );
        symbols.insert(
            "aot_math_isqrt".to_string(),
            crate::backends::aot::runtime_bridge::aot_math_isqrt as *const u8,
        );
        symbols.insert(
            "aot_print_bool".to_string(),
            crate::backends::aot::runtime_bridge::aot_print_bool as *const u8,
        );
        symbols.insert(
            "aot_print_str".to_string(),
            crate::backends::aot::runtime_bridge::aot_print_str as *const u8,
        );
        symbols.insert(
            "aot_print_cstr".to_string(),
            jit_aot_print_cstr as *const u8,
        );
        symbols.insert(
            "aot_make_string".to_string(),
            crate::backends::aot::runtime_bridge::aot_make_string as *const u8,
        );
        symbols.insert(
            "aot_wrap_ptr".to_string(),
            crate::backends::aot::runtime_bridge::aot_wrap_ptr as *const u8,
        );
        symbols.insert(
            "aot_make_object".to_string(),
            crate::backends::aot::runtime_bridge::aot_make_object as *const u8,
        );
        symbols.insert(
            "aot_object_spread".to_string(),
            crate::backends::aot::runtime_bridge::aot_object_spread as *const u8,
        );
        symbols.insert(
            "aot_make_enum_object".to_string(),
            crate::backends::aot::runtime_bridge::aot_make_enum_object as *const u8,
        );
        symbols.insert(
            "aot_enum_tag_eq".to_string(),
            crate::backends::aot::runtime_bridge::aot_enum_tag_eq as *const u8,
        );
        symbols.insert(
            "aot_enum_payload".to_string(),
            crate::backends::aot::runtime_bridge::aot_enum_payload as *const u8,
        );
        symbols.insert(
            "aot_std_call".to_string(),
            crate::backends::aot::runtime_bridge::aot_std_call as *const u8,
        );
        symbols.insert(
            "adesh_std_math_module".to_string(),
            crate::backends::aot::runtime_bridge::adesh_std_math_module as *const u8,
        );
        symbols.insert(
            "adesh_std_simd_module".to_string(),
            crate::backends::aot::runtime_bridge::adesh_std_simd_module as *const u8,
        );
        symbols.insert(
            "adesh_std_cmath_module".to_string(),
            crate::backends::aot::runtime_bridge::adesh_std_cmath_module as *const u8,
        );
        symbols.insert(
            "adesh_std_json_module".to_string(),
            crate::backends::aot::runtime_bridge::adesh_std_json_module as *const u8,
        );
        symbols.insert(
            "adesh_std_regex_module".to_string(),
            crate::backends::aot::runtime_bridge::adesh_std_regex_module as *const u8,
        );
        symbols.insert(
            "adesh_std_random_module".to_string(),
            crate::backends::aot::runtime_bridge::adesh_std_random_module as *const u8,
        );
        symbols.insert(
            "adesh_std_encoding_module".to_string(),
            crate::backends::aot::runtime_bridge::adesh_std_encoding_module as *const u8,
        );
        symbols.insert(
            "adesh_std_compression_module".to_string(),
            crate::backends::aot::runtime_bridge::adesh_std_compression_module as *const u8,
        );
        symbols.insert(
            "adesh_std_crypto_module".to_string(),
            crate::backends::aot::runtime_bridge::adesh_std_crypto_module as *const u8,
        );
        symbols.insert(
            "adesh_std_fs_module".to_string(),
            crate::backends::aot::runtime_bridge::adesh_std_fs_module as *const u8,
        );
        symbols.insert(
            "adesh_std_thread_module".to_string(),
            crate::backends::aot::runtime_bridge::adesh_std_thread_module as *const u8,
        );
        symbols.insert(
            "adesh_std_collections_module".to_string(),
            crate::backends::aot::runtime_bridge::adesh_std_collections_module as *const u8,
        );
        symbols.insert(
            "adesh_std_io_module".to_string(),
            crate::backends::aot::runtime_bridge::adesh_std_io_module as *const u8,
        );
        symbols.insert(
            "adesh_std_path_module".to_string(),
            crate::backends::aot::runtime_bridge::adesh_std_path_module as *const u8,
        );
        symbols.insert(
            "adesh_std_env_module".to_string(),
            crate::backends::aot::runtime_bridge::adesh_std_env_module as *const u8,
        );
        symbols.insert(
            "adesh_std_process_module".to_string(),
            crate::backends::aot::runtime_bridge::adesh_std_process_module as *const u8,
        );
        symbols.insert(
            "adesh_std_time_module".to_string(),
            crate::backends::aot::runtime_bridge::adesh_std_time_module as *const u8,
        );
        symbols.insert(
            "adesh_std_parallel_module".to_string(),
            crate::backends::aot::runtime_bridge::adesh_std_parallel_module as *const u8,
        );
        symbols.insert(
            "aot_stdlib_builtin_call".to_string(),
            crate::backends::aot::runtime_bridge::aot_stdlib_builtin_call as *const u8,
        );
        for (name, ptr) in [
            ("envGet", adesh_runtime::envGet as *const u8),
            ("envHas", adesh_runtime::envHas as *const u8),
            ("envSet", adesh_runtime::envSet as *const u8),
            ("envRemove", adesh_runtime::envRemove as *const u8),
            ("envUnset", adesh_runtime::envUnset as *const u8),
            ("path_sep", adesh_runtime::path_sep as *const u8),
            (
                "path_is_windows",
                adesh_runtime::path_is_windows as *const u8,
            ),
            ("path_current", adesh_runtime::path_current as *const u8),
            ("path_home", adesh_runtime::path_home as *const u8),
            ("path_temp", adesh_runtime::path_temp as *const u8),
            (
                "path_executable",
                adesh_runtime::path_executable as *const u8,
            ),
            (
                "path_canonicalize",
                adesh_runtime::path_canonicalize as *const u8,
            ),
            (
                "io_stdout_write",
                adesh_runtime::io_stdout_write as *const u8,
            ),
            (
                "io_stderr_write",
                adesh_runtime::io_stderr_write as *const u8,
            ),
            (
                "io_stdin_readline",
                adesh_runtime::io_stdin_readline as *const u8,
            ),
            (
                "io_stdin_readchar",
                adesh_runtime::io_stdin_readchar as *const u8,
            ),
            ("io_pack_number", adesh_runtime::io_pack_number as *const u8),
            (
                "io_unpack_number",
                adesh_runtime::io_unpack_number as *const u8,
            ),
            (
                "io_bytes_concat",
                adesh_runtime::io_bytes_concat as *const u8,
            ),
            ("io_slice_bytes", adesh_runtime::io_slice_bytes as *const u8),
            ("io_utf8_encode", adesh_runtime::io_utf8_encode as *const u8),
            ("io_utf8_decode", adesh_runtime::io_utf8_decode as *const u8),
            ("args", adesh_runtime::args as *const u8),
            ("argc", adesh_runtime::argc as *const u8),
            ("env", adesh_runtime::envGet as *const u8),
        ] {
            symbols.insert(name.to_string(), ptr);
        }
        // Phase 28 / memory-engineering: native lowerer emits direct C ABI calls.
        symbols.insert(
            "fileOpen".to_string(),
            crate::backends::aot::runtime_bridge::jit_file_open as *const u8,
        );
        symbols.insert(
            "fileRelease".to_string(),
            adesh_runtime::fileRelease as *const u8,
        );
        symbols.insert(
            "aot_make_plain_array".to_string(),
            crate::backends::aot::runtime_bridge::aot_make_plain_array as *const u8,
        );
        symbols.insert(
            "aot_make_dict".to_string(),
            crate::backends::aot::runtime_bridge::aot_make_dict as *const u8,
        );
        symbols.insert(
            "aot_make_array".to_string(),
            crate::backends::aot::runtime_bridge::aot_make_array as *const u8,
        );
        symbols.insert(
            "aot_array_to_fixed".to_string(),
            crate::backends::aot::runtime_bridge::aot_array_to_fixed as *const u8,
        );
        symbols.insert(
            "aot_array_to_fixed_raw".to_string(),
            crate::backends::aot::runtime_bridge::aot_array_to_fixed_raw as *const u8,
        );
        symbols.insert(
            "aot_array_to_raw".to_string(),
            crate::backends::aot::runtime_bridge::aot_array_to_raw as *const u8,
        );
        symbols.insert(
            "aot_array_to_dynamic".to_string(),
            crate::backends::aot::runtime_bridge::aot_array_to_dynamic as *const u8,
        );
        symbols.insert(
            "aot_string_concat".to_string(),
            crate::backends::aot::runtime_bridge::aot_string_concat as *const u8,
        );
        symbols.insert(
            "aot_value_add".to_string(),
            crate::backends::aot::runtime_bridge::aot_value_add as *const u8,
        );
        symbols.insert(
            "aot_value_sub".to_string(),
            crate::backends::aot::runtime_bridge::aot_value_sub as *const u8,
        );
        symbols.insert(
            "aot_value_mul".to_string(),
            crate::backends::aot::runtime_bridge::aot_value_mul as *const u8,
        );
        symbols.insert(
            "aot_value_div".to_string(),
            crate::backends::aot::runtime_bridge::aot_value_div as *const u8,
        );
        symbols.insert(
            "aot_explicit_int_op".to_string(),
            adesh_runtime::explicit_int::aot_explicit_int_op as *const u8,
        );
        symbols.insert(
            "aot_value_mod".to_string(),
            crate::backends::aot::runtime_bridge::aot_value_mod as *const u8,
        );
        symbols.insert(
            "aot_register_interface".to_string(),
            crate::backends::aot::runtime_bridge::aot_register_interface as *const u8,
        );
        symbols.insert(
            "aot_iter_items".to_string(),
            crate::backends::aot::runtime_bridge::aot_iter_items as *const u8,
        );
        symbols.insert(
            "aot_store_narrow_field".to_string(),
            crate::backends::aot::runtime_bridge::aot_store_narrow_field as *const u8,
        );
        symbols.insert(
            "aot_declared_word".to_string(),
            crate::backends::aot::runtime_bridge::aot_declared_word as *const u8,
        );
        symbols.insert(
            "aot_operand_to_float".to_string(),
            crate::backends::aot::runtime_bridge::aot_operand_to_float as *const u8,
        );
        symbols.insert(
            "aot_to_number".to_string(),
            crate::backends::aot::runtime_bridge::aot_to_number as *const u8,
        );
        symbols.insert(
            "aot_count_of".to_string(),
            crate::backends::aot::runtime_bridge::aot_count_of as *const u8,
        );
        symbols.insert(
            "aot_operand_to_int".to_string(),
            crate::backends::aot::runtime_bridge::aot_operand_to_int as *const u8,
        );
        symbols.insert(
            "aot_value_bitwise".to_string(),
            crate::backends::aot::runtime_bridge::aot_value_bitwise as *const u8,
        );
        symbols.insert(
            "aot_word_of_kind".to_string(),
            crate::backends::aot::runtime_bridge::aot_word_of_kind as *const u8,
        );
        symbols.insert(
            "aot_keep_typed_word".to_string(),
            crate::backends::aot::runtime_bridge::aot_keep_typed_word as *const u8,
        );
        symbols.insert(
            "aot_bigint_from_str".to_string(),
            crate::backends::aot::runtime_bridge::aot_bigint_from_str as *const u8,
        );
        symbols.insert(
            "aot_bigint_add".to_string(),
            crate::backends::aot::runtime_bridge::aot_bigint_add as *const u8,
        );
        symbols.insert(
            "aot_bigint_sub".to_string(),
            crate::backends::aot::runtime_bridge::aot_bigint_sub as *const u8,
        );
        symbols.insert(
            "aot_bigint_mul".to_string(),
            crate::backends::aot::runtime_bridge::aot_bigint_mul as *const u8,
        );
        symbols.insert(
            "aot_bigint_div".to_string(),
            crate::backends::aot::runtime_bridge::aot_bigint_div as *const u8,
        );
        symbols.insert(
            "aot_bigint_mod".to_string(),
            crate::backends::aot::runtime_bridge::aot_bigint_mod as *const u8,
        );
        symbols.insert(
            "aot_bigint_neg".to_string(),
            crate::backends::aot::runtime_bridge::aot_bigint_neg as *const u8,
        );
        symbols.insert(
            "aot_bigint_cmp".to_string(),
            crate::backends::aot::runtime_bridge::aot_bigint_cmp as *const u8,
        );
        symbols.insert(
            "aot_set_field".to_string(),
            crate::backends::aot::runtime_bridge::aot_set_field as *const u8,
        );
        symbols.insert(
            "aot_get_field".to_string(),
            crate::backends::aot::runtime_bridge::aot_get_field as *const u8,
        );
        symbols.insert(
            "aot_set_field_i64".to_string(),
            crate::backends::aot::runtime_bridge::aot_set_field_i64 as *const u8,
        );
        symbols.insert(
            "aot_write_back_field".to_string(),
            crate::backends::aot::runtime_bridge::aot_write_back_field as *const u8,
        );
        symbols.insert(
            "aot_set_field_str".to_string(),
            crate::backends::aot::runtime_bridge::aot_set_field_str as *const u8,
        );
        symbols.insert(
            "aot_get_field_str".to_string(),
            crate::backends::aot::runtime_bridge::aot_get_field_str as *const u8,
        );
        symbols.insert(
            "aot_set_class_tag".to_string(),
            crate::backends::aot::runtime_bridge::aot_set_class_tag as *const u8,
        );
        symbols.insert(
            "aot_instanceof".to_string(),
            crate::backends::aot::runtime_bridge::aot_instanceof as *const u8,
        );
        // Inheritance registry used by HirStmt::ClassDef when `extends` is set.
        symbols.insert(
            "aot_register_class".to_string(),
            adesh_runtime::native_abi::aot_register_class as *const u8,
        );
        symbols.insert(
            "aot_print_value_pretty".to_string(),
            crate::backends::aot::runtime_bridge::aot_print_value_pretty as *const u8,
        );
        symbols.insert(
            "aot_print_newline".to_string(),
            crate::backends::aot::runtime_bridge::aot_print_newline as *const u8,
        );
        symbols.insert(
            "aot_print_space".to_string(),
            crate::backends::aot::runtime_bridge::aot_print_space as *const u8,
        );
        symbols.insert(
            "aot_print_with_options".to_string(),
            crate::backends::aot::runtime_bridge::aot_print_with_options as *const u8,
        );

        // 3. JIT runtime bridge symbols
        for (name, ptr) in crate::backends::jit::native::runtime_bridge::get_runtime_symbols() {
            symbols.insert(name.to_string(), ptr);
        }

        // 4. ARC memory management runtime functions
        symbols.insert(
            "aot_arc_cell_new".to_string(),
            super::runtime_bridge::jit_arc_cell_new as *const u8,
        );
        symbols.insert(
            "aot_arc_cell_load".to_string(),
            adesh_runtime::arc_cell::aot_arc_cell_load as *const u8,
        );
        symbols.insert(
            "aot_arc_cell_store".to_string(),
            adesh_runtime::arc_cell::aot_arc_cell_store as *const u8,
        );
        symbols.insert(
            "aot_cell_store".to_string(),
            adesh_runtime::words::aot_cell_store as *const u8,
        );
        symbols.insert(
            "jit_arc_cell_keep".into(),
            super::runtime_bridge::jit_arc_cell_keep as *const u8,
        );
        symbols.insert(
            "jit_arc_cell_drop".into(),
            super::runtime_bridge::jit_arc_cell_drop as *const u8,
        );
        use crate::execution::arc_bridge::*;
        symbols.insert(
            "adesh_rt_arc_new".to_string(),
            adesh_rt_arc_new as *const u8,
        );
        symbols.insert(
            "adesh_rt_arc_clone".to_string(),
            adesh_rt_arc_clone as *const u8,
        );
        symbols.insert(
            "adesh_rt_arc_drop".to_string(),
            adesh_rt_arc_drop as *const u8,
        );
        symbols.insert(
            "adesh_rt_weak_new".to_string(),
            adesh_rt_weak_new as *const u8,
        );
        symbols.insert(
            "adesh_rt_weak_clone".to_string(),
            adesh_rt_weak_clone as *const u8,
        );
        symbols.insert(
            "adesh_rt_weak_drop".to_string(),
            adesh_rt_weak_drop as *const u8,
        );
        symbols.insert(
            "adesh_rt_arc_get".to_string(),
            adesh_rt_arc_get as *const u8,
        );
        symbols.insert(
            "adesh_rt_arc_set".to_string(),
            adesh_rt_arc_set as *const u8,
        );
        symbols.insert(
            "adesh_rt_arc_strong_count".to_string(),
            adesh_rt_arc_strong_count as *const u8,
        );
        symbols.insert(
            "adesh_rt_arc_weak_count".to_string(),
            adesh_rt_arc_weak_count as *const u8,
        );

        // 5. Scope-tracked allocation runtime. Native lowering brackets every function
        // with scope enter/exit and routes tracked allocations through these.
        symbols.insert(
            "adesh_rt_scope_enter".to_string(),
            adesh_runtime::adesh_rt_scope_enter as *const u8,
        );
        symbols.insert(
            "adesh_rt_scope_exit".to_string(),
            adesh_runtime::adesh_rt_scope_exit as *const u8,
        );
        symbols.insert(
            "adesh_rt_keep_tracked".to_string(),
            adesh_runtime::raw_memory::adesh_rt_keep_tracked as *const u8,
        );
        symbols.insert(
            "adesh_rt_alloc_tracked".to_string(),
            adesh_runtime::adesh_rt_alloc_tracked as *const u8,
        );
        symbols.insert(
            "adesh_rt_alloc_raw".to_string(),
            adesh_runtime::adesh_rt_alloc_raw as *const u8,
        );
        symbols.insert(
            "adesh_rt_alloc_elements".to_string(),
            adesh_runtime::adesh_rt_alloc_elements as *const u8,
        );
        symbols.insert(
            "adesh_rt_alloc_closure".to_string(),
            adesh_runtime::adesh_rt_alloc_closure as *const u8,
        );
        symbols.insert(
            "adesh_rt_alloc_scoped_closure".to_string(),
            adesh_runtime::adesh_rt_alloc_scoped_closure as *const u8,
        );
        symbols.insert(
            "adesh_rt_alloc_enum".to_string(),
            adesh_runtime::adesh_rt_alloc_enum as *const u8,
        );
        symbols.insert(
            "adesh_rt_register_enum".to_string(),
            adesh_runtime::adesh_rt_register_enum as *const u8,
        );
        symbols.insert(
            "adesh_rt_tracked_count".to_string(),
            adesh_runtime::adesh_rt_tracked_count as *const u8,
        );
        symbols.insert(
            "adesh_rt_free_tracked".to_string(),
            adesh_runtime::adesh_rt_free_tracked as *const u8,
        );
        symbols.insert(
            "adesh_rt_validate_ptr".to_string(),
            adesh_runtime::adesh_rt_validate_ptr as *const u8,
        );
        symbols.insert(
            "adesh_rt_f64_to_i64".to_string(),
            adesh_runtime::adesh_rt_f64_to_i64 as *const u8,
        );
        symbols.insert(
            "adesh_rt_f64_to_u64".to_string(),
            adesh_runtime::adesh_rt_f64_to_u64 as *const u8,
        );
        symbols.insert(
            "adesh_rt_f32_to_i64".to_string(),
            adesh_runtime::adesh_rt_f32_to_i64 as *const u8,
        );
        symbols.insert(
            "adesh_rt_f32_to_u64".to_string(),
            adesh_runtime::adesh_rt_f32_to_u64 as *const u8,
        );
        symbols.insert(
            "adesh_rt_enum_check_tag".to_string(),
            adesh_runtime::adesh_rt_enum_check_tag as *const u8,
        );
        symbols.insert(
            "adesh_rt_unwind_throw_pending".to_string(),
            adesh_runtime::adesh_rt_unwind_throw_pending as *const u8,
        );
        symbols.insert(
            "adesh_rt_unwind_throw".to_string(),
            adesh_runtime::adesh_rt_unwind_throw as *const u8,
        );
        symbols.insert(
            "adesh_rt_unwind_rethrow".to_string(),
            adesh_runtime::adesh_rt_unwind_rethrow as *const u8,
        );
        symbols.insert(
            "adesh_rt_unwind_catch_enter".to_string(),
            adesh_runtime::adesh_rt_unwind_catch_enter as *const u8,
        );
        symbols.insert(
            "adesh_rt_unwind_cleanup_enter".to_string(),
            adesh_runtime::adesh_rt_unwind_cleanup_enter as *const u8,
        );
        symbols.insert(
            "adesh_rt_unwind_cleanup_exit".to_string(),
            adesh_runtime::adesh_rt_unwind_cleanup_exit as *const u8,
        );
        symbols.insert(
            "adesh_rt_unwind_resume".to_string(),
            adesh_runtime::adesh_rt_unwind_resume as *const u8,
        );

        // 6. Phase 20: Native Async Runtime & Stdlib C-ABI symbols
        {
            use adesh_runtime::async_rt::c_abi::*;
            macro_rules! register_async {
                ($($sym:ident),+ $(,)?) => {
                    $(
                        symbols.insert(stringify!($sym).to_string(), $sym as *const u8);
                    )+
                };
            }
            register_async!(
                adesh_async_frame_alloc,
                adesh_async_frame_free,
                adesh_async_future_from_frame,
                adesh_async_future_ready,
                adesh_async_future_poll,
                adesh_async_future_take_result,
                adesh_async_future_drop,
                adesh_async_block_on,
                adesh_async_spawn,
                adesh_async_yield_now,
                adesh_async_sleep_ms,
                adesh_async_timeout_ms,
                adesh_async_cancel_token_new,
                adesh_async_cancel_token_child,
                adesh_async_cancel_token_cancel,
                adesh_async_cancel_token_is_cancelled,
                adesh_async_cancel_token_drop,
                adesh_async_scope_new,
                adesh_async_scope_spawn,
                adesh_async_scope_cancel,
                adesh_async_scope_join_all,
                adesh_async_scope_drop,
                adesh_async_channel_bounded,
                adesh_async_channel_send,
                adesh_async_channel_try_send,
                adesh_async_channel_recv,
                adesh_async_channel_try_recv,
                adesh_async_channel_close,
                adesh_async_channel_drop,
                adesh_async_oneshot_new,
                adesh_async_oneshot_send,
                adesh_async_oneshot_recv,
                adesh_async_oneshot_drop,
                adesh_async_mutex_new,
                adesh_async_mutex_lock,
                adesh_async_mutex_unlock,
                adesh_async_mutex_drop,
                adesh_async_semaphore_new,
                adesh_async_semaphore_acquire,
                adesh_async_semaphore_release,
                adesh_async_semaphore_drop,
                adesh_async_notify_new,
                adesh_async_notify_one,
                adesh_async_notify_all,
                adesh_async_notify_wait,
                adesh_async_notify_drop,
                adesh_async_task_id,
                adesh_async_task_local_set,
                adesh_async_task_local_get,
                adesh_async_tcp_listen,
                adesh_async_tcp_listen_port,
                adesh_async_tcp_local_port,
                adesh_async_tcp_accept,
                adesh_async_tcp_connect,
                adesh_async_tcp_connect_loopback,
                adesh_async_tcp_write_handle,
                adesh_async_tcp_read_str,
                adesh_async_tcp_read_handle,
                adesh_async_tcp_close,
                adesh_async_udp_bind,
                adesh_async_udp_bind_loopback,
                adesh_async_udp_local_port,
                adesh_async_udp_send_loopback,
                adesh_async_udp_recv_len,
                adesh_async_udp_close,
                adesh_async_stats_spawned,
                adesh_async_stats_completed,
                adesh_async_stats_failed,
                adesh_async_stats_cancelled,
                adesh_async_stats_polls,
                adesh_async_stats_wakeups,
                adesh_async_stats_print,
                adesh_async_set_trace,
                adesh_async_poll_cancelled_code,
            );

            // Direct stdlib archive symbol bindings for in-memory NJIT execution
            // (matches `crates/adesh-codegen/src/stdlib_builder.rs`).
            let stdlib_async_aliases: &[(&str, *const u8)] = &[
                (
                    "adesh_std_async_sleep_ms",
                    adesh_async_sleep_ms as *const u8,
                ),
                (
                    "adesh_std_async_yield_now",
                    adesh_async_yield_now as *const u8,
                ),
                (
                    "adesh_std_async_timeout_ms",
                    adesh_async_timeout_ms as *const u8,
                ),
                ("adesh_std_async_spawn", adesh_async_spawn as *const u8),
                (
                    "adesh_std_async_block_on",
                    adesh_async_block_on as *const u8,
                ),
                (
                    "adesh_std_async_ready",
                    adesh_async_future_ready as *const u8,
                ),
                (
                    "adesh_std_async_cancel_token_new",
                    adesh_async_cancel_token_new as *const u8,
                ),
                (
                    "adesh_std_async_cancel_token_child",
                    adesh_async_cancel_token_child as *const u8,
                ),
                (
                    "adesh_std_async_cancel_token_cancel",
                    adesh_async_cancel_token_cancel as *const u8,
                ),
                (
                    "adesh_std_async_cancel_token_is_cancelled",
                    adesh_async_cancel_token_is_cancelled as *const u8,
                ),
                (
                    "adesh_std_async_cancel_token_drop",
                    adesh_async_cancel_token_drop as *const u8,
                ),
                (
                    "adesh_std_async_scope_new",
                    adesh_async_scope_new as *const u8,
                ),
                (
                    "adesh_std_async_scope_spawn",
                    adesh_async_scope_spawn as *const u8,
                ),
                (
                    "adesh_std_async_scope_cancel",
                    adesh_async_scope_cancel as *const u8,
                ),
                (
                    "adesh_std_async_scope_join_all",
                    adesh_async_scope_join_all as *const u8,
                ),
                (
                    "adesh_std_async_scope_drop",
                    adesh_async_scope_drop as *const u8,
                ),
                ("adesh_std_async_task_id", adesh_async_task_id as *const u8),
                (
                    "adesh_std_async_task_local_set",
                    adesh_async_task_local_set as *const u8,
                ),
                (
                    "adesh_std_async_task_local_get",
                    adesh_async_task_local_get as *const u8,
                ),
                (
                    "adesh_std_async_stats_spawned",
                    adesh_async_stats_spawned as *const u8,
                ),
                (
                    "adesh_std_async_stats_completed",
                    adesh_async_stats_completed as *const u8,
                ),
                (
                    "adesh_std_async_stats_polls",
                    adesh_async_stats_polls as *const u8,
                ),
                (
                    "adesh_std_async_stats_print",
                    adesh_async_stats_print as *const u8,
                ),
                (
                    "adesh_std_sync_mutex_new",
                    adesh_async_mutex_new as *const u8,
                ),
                (
                    "adesh_std_sync_mutex_lock",
                    adesh_async_mutex_lock as *const u8,
                ),
                (
                    "adesh_std_sync_mutex_unlock",
                    adesh_async_mutex_unlock as *const u8,
                ),
                (
                    "adesh_std_sync_mutex_drop",
                    adesh_async_mutex_drop as *const u8,
                ),
                (
                    "adesh_std_sync_semaphore_new",
                    adesh_async_semaphore_new as *const u8,
                ),
                (
                    "adesh_std_sync_semaphore_acquire",
                    adesh_async_semaphore_acquire as *const u8,
                ),
                (
                    "adesh_std_sync_semaphore_release",
                    adesh_async_semaphore_release as *const u8,
                ),
                (
                    "adesh_std_sync_semaphore_drop",
                    adesh_async_semaphore_drop as *const u8,
                ),
                (
                    "adesh_std_sync_notify_new",
                    adesh_async_notify_new as *const u8,
                ),
                (
                    "adesh_std_sync_notify_one",
                    adesh_async_notify_one as *const u8,
                ),
                (
                    "adesh_std_sync_notify_all",
                    adesh_async_notify_all as *const u8,
                ),
                (
                    "adesh_std_sync_notify_wait",
                    adesh_async_notify_wait as *const u8,
                ),
                (
                    "adesh_std_sync_notify_drop",
                    adesh_async_notify_drop as *const u8,
                ),
                (
                    "adesh_std_channel_bounded",
                    adesh_async_channel_bounded as *const u8,
                ),
                (
                    "adesh_std_channel_send",
                    adesh_async_channel_send as *const u8,
                ),
                (
                    "adesh_std_channel_try_send",
                    adesh_async_channel_try_send as *const u8,
                ),
                (
                    "adesh_std_channel_recv",
                    adesh_async_channel_recv as *const u8,
                ),
                (
                    "adesh_std_channel_try_recv",
                    adesh_async_channel_try_recv as *const u8,
                ),
                (
                    "adesh_std_channel_close",
                    adesh_async_channel_close as *const u8,
                ),
                (
                    "adesh_std_channel_drop",
                    adesh_async_channel_drop as *const u8,
                ),
                (
                    "adesh_std_channel_oneshot",
                    adesh_async_oneshot_new as *const u8,
                ),
                (
                    "adesh_std_channel_oneshot_send",
                    adesh_async_oneshot_send as *const u8,
                ),
                (
                    "adesh_std_channel_oneshot_recv",
                    adesh_async_oneshot_recv as *const u8,
                ),
                (
                    "adesh_std_channel_oneshot_drop",
                    adesh_async_oneshot_drop as *const u8,
                ),
                (
                    "adesh_std_net_tcp_listen",
                    adesh_async_tcp_listen_port as *const u8,
                ),
                (
                    "adesh_std_net_tcp_local_port",
                    adesh_async_tcp_local_port as *const u8,
                ),
                (
                    "adesh_std_net_tcp_accept",
                    adesh_async_tcp_accept as *const u8,
                ),
                (
                    "adesh_std_net_tcp_connect",
                    adesh_async_tcp_connect_loopback as *const u8,
                ),
                (
                    "adesh_std_net_tcp_write",
                    jit_std_net_tcp_write as *const u8,
                ),
                (
                    "adesh_std_net_tcp_read",
                    adesh_async_tcp_read_handle as *const u8,
                ),
                (
                    "adesh_std_net_tcp_close",
                    adesh_async_tcp_close as *const u8,
                ),
                (
                    "adesh_std_net_udp_bind",
                    adesh_async_udp_bind_loopback as *const u8,
                ),
                (
                    "adesh_std_net_udp_local_port",
                    adesh_async_udp_local_port as *const u8,
                ),
                ("adesh_std_net_udp_send", jit_std_net_udp_send as *const u8),
                (
                    "adesh_std_net_udp_recv_len",
                    adesh_async_udp_recv_len as *const u8,
                ),
                (
                    "adesh_std_net_udp_close",
                    adesh_async_udp_close as *const u8,
                ),
            ];
            for &(name, ptr) in stdlib_async_aliases {
                symbols.insert(name.to_string(), ptr);
            }
            symbols.insert(
                "adesh_thread_spawn".to_string(),
                crate::backends::aot::runtime_bridge::aot_thread_spawn as *const u8,
            );
            symbols.insert(
                "adesh_rt_stack_bounds".to_string(),
                adesh_runtime::stack::adesh_rt_stack_bounds.as_ptr() as *const u8,
            );
            symbols.insert(
                "adesh_rt_stack_is_low".to_string(),
                adesh_runtime::stack::adesh_rt_stack_is_low as *const u8,
            );
            symbols.insert(
                "adesh_thread_join".to_string(),
                adesh_runtime::adesh_thread_join as *const u8,
            );
            symbols.insert(
                "adesh_thread_watchdog".to_string(),
                adesh_runtime::adesh_thread_watchdog as *const u8,
            );
            symbols.insert(
                "adesh_thread_disarm_watchdog".to_string(),
                adesh_runtime::adesh_thread_disarm_watchdog as *const u8,
            );

            // Phase 21: Connect `adesh_runtime`'s string/value handle readers to NJIT's
            // `runtime_bridge` table so literals, objects, and closures created by NJIT
            // seamlessly pass into Phase 21 C-ABI & unified OOP networking functions.
            adesh_runtime::register_external_string_resolver(jit_external_string_resolver);
            adesh_runtime::register_external_value_resolver(jit_external_value_resolver);
            adesh_runtime::register_external_handle_releaser(jit_release_channel_handle);

            use adesh_runtime::net::c_abi::*;
            let phase21_net_symbols: &[(&str, *const u8)] = &[
                // std:net extended
                ("adesh_net_last_error", adesh_net_last_error as *const u8),
                (
                    "adesh_std_net_last_error",
                    adesh_net_last_error as *const u8,
                ),
                ("adesh_net_clear_error", adesh_net_clear_error as *const u8),
                (
                    "adesh_std_net_clear_error",
                    adesh_net_clear_error as *const u8,
                ),
                (
                    "adesh_net_tcp_connect_addr",
                    adesh_net_tcp_connect_addr as *const u8,
                ),
                (
                    "adesh_std_net_tcp_connect_addr",
                    adesh_net_tcp_connect_addr as *const u8,
                ),
                (
                    "adesh_net_tcp_listen_addr",
                    adesh_net_tcp_listen_addr as *const u8,
                ),
                (
                    "adesh_std_net_tcp_listen_addr",
                    adesh_net_tcp_listen_addr as *const u8,
                ),
                (
                    "adesh_net_tcp_server_port",
                    adesh_net_tcp_server_port as *const u8,
                ),
                (
                    "adesh_std_net_tcp_server_port",
                    adesh_net_tcp_server_port as *const u8,
                ),
                (
                    "adesh_net_tcp_accept_timeout",
                    adesh_net_tcp_accept_timeout as *const u8,
                ),
                (
                    "adesh_std_net_tcp_accept_timeout",
                    adesh_net_tcp_accept_timeout as *const u8,
                ),
                (
                    "adesh_net_tcp_read_timeout",
                    adesh_net_tcp_read_timeout as *const u8,
                ),
                (
                    "adesh_std_net_tcp_read_timeout",
                    adesh_net_tcp_read_timeout as *const u8,
                ),
                (
                    "adesh_net_tcp_write_timeout",
                    adesh_net_tcp_write_timeout as *const u8,
                ),
                (
                    "adesh_std_net_tcp_write_timeout",
                    adesh_net_tcp_write_timeout as *const u8,
                ),
                (
                    "adesh_net_tcp_set_nodelay",
                    adesh_net_tcp_set_nodelay as *const u8,
                ),
                (
                    "adesh_std_net_tcp_set_nodelay",
                    adesh_net_tcp_set_nodelay as *const u8,
                ),
                (
                    "adesh_net_tcp_peer_addr",
                    adesh_net_tcp_peer_addr as *const u8,
                ),
                (
                    "adesh_std_net_tcp_peer_addr",
                    adesh_net_tcp_peer_addr as *const u8,
                ),
                (
                    "adesh_net_tcp_local_addr",
                    adesh_net_tcp_local_addr as *const u8,
                ),
                (
                    "adesh_std_net_tcp_local_addr",
                    adesh_net_tcp_local_addr as *const u8,
                ),
                (
                    "adesh_net_tcp_shutdown",
                    adesh_net_tcp_shutdown as *const u8,
                ),
                (
                    "adesh_std_net_tcp_shutdown",
                    adesh_net_tcp_shutdown as *const u8,
                ),
                (
                    "adesh_net_tcp_server_shutdown",
                    adesh_net_tcp_server_shutdown as *const u8,
                ),
                (
                    "adesh_std_net_tcp_server_shutdown",
                    adesh_net_tcp_server_shutdown as *const u8,
                ),
                (
                    "adesh_net_udp_bind_addr",
                    adesh_net_udp_bind_addr as *const u8,
                ),
                (
                    "adesh_std_net_udp_bind_addr",
                    adesh_net_udp_bind_addr as *const u8,
                ),
                ("adesh_net_udp_ep_port", adesh_net_udp_ep_port as *const u8),
                (
                    "adesh_std_net_udp_ep_port",
                    adesh_net_udp_ep_port as *const u8,
                ),
                ("adesh_net_udp_send_to", adesh_net_udp_send_to as *const u8),
                (
                    "adesh_std_net_udp_send_to",
                    adesh_net_udp_send_to as *const u8,
                ),
                (
                    "adesh_net_udp_recv_from",
                    adesh_net_udp_recv_from as *const u8,
                ),
                (
                    "adesh_std_net_udp_recv_from",
                    adesh_net_udp_recv_from as *const u8,
                ),
                (
                    "adesh_net_udp_set_broadcast",
                    adesh_net_udp_set_broadcast as *const u8,
                ),
                (
                    "adesh_std_net_udp_set_broadcast",
                    adesh_net_udp_set_broadcast as *const u8,
                ),
                (
                    "adesh_net_udp_ep_close",
                    adesh_net_udp_ep_close as *const u8,
                ),
                (
                    "adesh_std_net_udp_ep_close",
                    adesh_net_udp_ep_close as *const u8,
                ),
                // std:net:dns
                ("adesh_dns_lookup", adesh_dns_lookup as *const u8),
                ("adesh_std_dns_lookup", adesh_dns_lookup as *const u8),
                (
                    "adesh_dns_lookup_timeout",
                    adesh_dns_lookup_timeout as *const u8,
                ),
                (
                    "adesh_std_dns_lookup_timeout",
                    adesh_dns_lookup_timeout as *const u8,
                ),
                ("adesh_dns_lookup_v4", adesh_dns_lookup_v4 as *const u8),
                ("adesh_std_dns_lookup_v4", adesh_dns_lookup_v4 as *const u8),
                ("adesh_dns_lookup_v6", adesh_dns_lookup_v6 as *const u8),
                ("adesh_std_dns_lookup_v6", adesh_dns_lookup_v6 as *const u8),
                (
                    "adesh_dns_validate_hostname",
                    adesh_dns_validate_hostname as *const u8,
                ),
                (
                    "adesh_std_dns_validate_hostname",
                    adesh_dns_validate_hostname as *const u8,
                ),
                ("adesh_dns_cache_len", adesh_dns_cache_len as *const u8),
                ("adesh_std_dns_cache_len", adesh_dns_cache_len as *const u8),
                (
                    "adesh_dns_cache_invalidate",
                    adesh_dns_cache_invalidate as *const u8,
                ),
                (
                    "adesh_std_dns_cache_invalidate",
                    adesh_dns_cache_invalidate as *const u8,
                ),
                ("adesh_dns_cache_clear", adesh_dns_cache_clear as *const u8),
                (
                    "adesh_std_dns_cache_clear",
                    adesh_dns_cache_clear as *const u8,
                ),
                // std:crypto:tls
                (
                    "adesh_tls_client_config_new",
                    adesh_tls_client_config_new as *const u8,
                ),
                (
                    "adesh_std_tls_client_config_new",
                    adesh_tls_client_config_new as *const u8,
                ),
                (
                    "adesh_tls_client_config_add_ca_pem",
                    adesh_tls_client_config_add_ca_pem as *const u8,
                ),
                (
                    "adesh_std_tls_client_config_add_ca_pem",
                    adesh_tls_client_config_add_ca_pem as *const u8,
                ),
                (
                    "adesh_tls_client_config_add_ca_file",
                    adesh_tls_client_config_add_ca_file as *const u8,
                ),
                (
                    "adesh_std_tls_client_config_add_ca_file",
                    adesh_tls_client_config_add_ca_file as *const u8,
                ),
                (
                    "adesh_tls_client_config_set_alpn",
                    adesh_tls_client_config_set_alpn as *const u8,
                ),
                (
                    "adesh_std_tls_client_config_set_alpn",
                    adesh_tls_client_config_set_alpn as *const u8,
                ),
                (
                    "adesh_tls_client_config_set_timeout",
                    adesh_tls_client_config_set_timeout as *const u8,
                ),
                (
                    "adesh_std_tls_client_config_set_timeout",
                    adesh_tls_client_config_set_timeout as *const u8,
                ),
                (
                    "adesh_tls_client_config_drop",
                    adesh_tls_client_config_drop as *const u8,
                ),
                (
                    "adesh_std_tls_client_config_drop",
                    adesh_tls_client_config_drop as *const u8,
                ),
                ("adesh_tls_connect", adesh_tls_connect as *const u8),
                ("adesh_std_tls_connect", adesh_tls_connect as *const u8),
                ("adesh_tls_write", adesh_tls_write as *const u8),
                ("adesh_std_tls_write", adesh_tls_write as *const u8),
                ("adesh_tls_read", adesh_tls_read as *const u8),
                ("adesh_std_tls_read", adesh_tls_read as *const u8),
                (
                    "adesh_tls_alpn_protocol",
                    adesh_tls_alpn_protocol as *const u8,
                ),
                (
                    "adesh_std_tls_alpn_protocol",
                    adesh_tls_alpn_protocol as *const u8,
                ),
                (
                    "adesh_tls_protocol_version",
                    adesh_tls_protocol_version as *const u8,
                ),
                (
                    "adesh_std_tls_protocol_version",
                    adesh_tls_protocol_version as *const u8,
                ),
                ("adesh_tls_shutdown", adesh_tls_shutdown as *const u8),
                ("adesh_std_tls_shutdown", adesh_tls_shutdown as *const u8),
                ("adesh_tls_close", adesh_tls_close as *const u8),
                ("adesh_std_tls_close", adesh_tls_close as *const u8),
                ("adesh_tls_listen_pem", adesh_tls_listen_pem as *const u8),
                (
                    "adesh_std_tls_listen_pem",
                    adesh_tls_listen_pem as *const u8,
                ),
                (
                    "adesh_tls_listen_files",
                    adesh_tls_listen_files as *const u8,
                ),
                (
                    "adesh_std_tls_listen_files",
                    adesh_tls_listen_files as *const u8,
                ),
                (
                    "adesh_tls_listener_port",
                    adesh_tls_listener_port as *const u8,
                ),
                (
                    "adesh_std_tls_listener_port",
                    adesh_tls_listener_port as *const u8,
                ),
                ("adesh_tls_accept", adesh_tls_accept as *const u8),
                ("adesh_std_tls_accept", adesh_tls_accept as *const u8),
                (
                    "adesh_tls_listener_close",
                    adesh_tls_listener_close as *const u8,
                ),
                (
                    "adesh_std_tls_listener_close",
                    adesh_tls_listener_close as *const u8,
                ),
                // std:http (HTTP/1.1 + HTTP/2)
                ("adesh_http_client_new", adesh_http_client_new as *const u8),
                (
                    "adesh_std_http_client_new",
                    adesh_http_client_new as *const u8,
                ),
                (
                    "adesh_http_client_with_ca_pem",
                    adesh_http_client_with_ca_pem as *const u8,
                ),
                (
                    "adesh_std_http_client_with_ca_pem",
                    adesh_http_client_with_ca_pem as *const u8,
                ),
                (
                    "adesh_http_client_with_ca_file",
                    adesh_http_client_with_ca_file as *const u8,
                ),
                (
                    "adesh_std_http_client_with_ca_file",
                    adesh_http_client_with_ca_file as *const u8,
                ),
                (
                    "adesh_http_client_configured",
                    adesh_http_client_configured as *const u8,
                ),
                (
                    "adesh_std_http_client_configured",
                    adesh_http_client_configured as *const u8,
                ),
                (
                    "adesh_http_client_pool_idle",
                    adesh_http_client_pool_idle as *const u8,
                ),
                (
                    "adesh_std_http_client_pool_idle",
                    adesh_http_client_pool_idle as *const u8,
                ),
                (
                    "adesh_http_client_pool_active",
                    adesh_http_client_pool_active as *const u8,
                ),
                (
                    "adesh_std_http_client_pool_active",
                    adesh_http_client_pool_active as *const u8,
                ),
                (
                    "adesh_http_client_pool_cleanup",
                    adesh_http_client_pool_cleanup as *const u8,
                ),
                (
                    "adesh_std_http_client_pool_cleanup",
                    adesh_http_client_pool_cleanup as *const u8,
                ),
                (
                    "adesh_http_client_close",
                    adesh_http_client_close as *const u8,
                ),
                (
                    "adesh_std_http_client_close",
                    adesh_http_client_close as *const u8,
                ),
                (
                    "adesh_http_request_new",
                    adesh_http_request_new as *const u8,
                ),
                (
                    "adesh_std_http_request_new",
                    adesh_http_request_new as *const u8,
                ),
                (
                    "adesh_http_request_header",
                    adesh_http_request_header as *const u8,
                ),
                (
                    "adesh_std_http_request_header",
                    adesh_http_request_header as *const u8,
                ),
                (
                    "adesh_http_request_query",
                    adesh_http_request_query as *const u8,
                ),
                (
                    "adesh_std_http_request_query",
                    adesh_http_request_query as *const u8,
                ),
                (
                    "adesh_http_request_body",
                    adesh_http_request_body as *const u8,
                ),
                (
                    "adesh_std_http_request_body",
                    adesh_http_request_body as *const u8,
                ),
                (
                    "adesh_http_request_json",
                    adesh_http_request_json as *const u8,
                ),
                (
                    "adesh_std_http_request_json",
                    adesh_http_request_json as *const u8,
                ),
                (
                    "adesh_http_request_timeout",
                    adesh_http_request_timeout as *const u8,
                ),
                (
                    "adesh_std_http_request_timeout",
                    adesh_http_request_timeout as *const u8,
                ),
                (
                    "adesh_http_request_send",
                    adesh_http_request_send as *const u8,
                ),
                (
                    "adesh_std_http_request_send",
                    adesh_http_request_send as *const u8,
                ),
                (
                    "adesh_http_request_send_streaming",
                    adesh_http_request_send_streaming as *const u8,
                ),
                (
                    "adesh_std_http_request_send_streaming",
                    adesh_http_request_send_streaming as *const u8,
                ),
                (
                    "adesh_http_request_send_chunked",
                    adesh_http_request_send_chunked as *const u8,
                ),
                (
                    "adesh_std_http_request_send_chunked",
                    adesh_http_request_send_chunked as *const u8,
                ),
                ("adesh_http_get", adesh_http_get as *const u8),
                ("adesh_std_http_get", adesh_http_get as *const u8),
                ("adesh_http_post", adesh_http_post as *const u8),
                ("adesh_std_http_post", adesh_http_post as *const u8),
                ("adesh_http_post_json", adesh_http_post_json as *const u8),
                (
                    "adesh_std_http_post_json",
                    adesh_http_post_json as *const u8,
                ),
                (
                    "adesh_http_response_status",
                    adesh_http_response_status as *const u8,
                ),
                (
                    "adesh_std_http_response_status",
                    adesh_http_response_status as *const u8,
                ),
                (
                    "adesh_http_response_body",
                    adesh_http_response_body as *const u8,
                ),
                (
                    "adesh_std_http_response_body",
                    adesh_http_response_body as *const u8,
                ),
                (
                    "adesh_http_response_header",
                    adesh_http_response_header as *const u8,
                ),
                (
                    "adesh_std_http_response_header",
                    adesh_http_response_header as *const u8,
                ),
                (
                    "adesh_http_response_final_url",
                    adesh_http_response_final_url as *const u8,
                ),
                (
                    "adesh_std_http_response_final_url",
                    adesh_http_response_final_url as *const u8,
                ),
                (
                    "adesh_http_response_duration_ms",
                    adesh_http_response_duration_ms as *const u8,
                ),
                (
                    "adesh_std_http_response_duration_ms",
                    adesh_http_response_duration_ms as *const u8,
                ),
                (
                    "adesh_http_response_close",
                    adesh_http_response_close as *const u8,
                ),
                (
                    "adesh_std_http_response_close",
                    adesh_http_response_close as *const u8,
                ),
                (
                    "adesh_http_stream_status",
                    adesh_http_stream_status as *const u8,
                ),
                (
                    "adesh_std_http_stream_status",
                    adesh_http_stream_status as *const u8,
                ),
                (
                    "adesh_http_stream_read_chunk",
                    adesh_http_stream_read_chunk as *const u8,
                ),
                (
                    "adesh_std_http_stream_read_chunk",
                    adesh_http_stream_read_chunk as *const u8,
                ),
                (
                    "adesh_http_stream_close",
                    adesh_http_stream_close as *const u8,
                ),
                (
                    "adesh_std_http_stream_close",
                    adesh_http_stream_close as *const u8,
                ),
                ("adesh_http_server_new", adesh_http_server_new as *const u8),
                (
                    "adesh_std_http_server_new",
                    adesh_http_server_new as *const u8,
                ),
                (
                    "adesh_http_server_route_text",
                    adesh_http_server_route_text as *const u8,
                ),
                (
                    "adesh_std_http_server_route_text",
                    adesh_http_server_route_text as *const u8,
                ),
                (
                    "adesh_http_server_route_json",
                    adesh_http_server_route_json as *const u8,
                ),
                (
                    "adesh_std_http_server_route_json",
                    adesh_http_server_route_json as *const u8,
                ),
                (
                    "adesh_http_server_route_echo",
                    adesh_http_server_route_echo as *const u8,
                ),
                (
                    "adesh_std_http_server_route_echo",
                    adesh_http_server_route_echo as *const u8,
                ),
                (
                    "adesh_http_server_route_delay",
                    adesh_http_server_route_delay as *const u8,
                ),
                (
                    "adesh_std_http_server_route_delay",
                    adesh_http_server_route_delay as *const u8,
                ),
                (
                    "adesh_http_server_start",
                    adesh_http_server_start as *const u8,
                ),
                (
                    "adesh_std_http_server_start",
                    adesh_http_server_start as *const u8,
                ),
                (
                    "adesh_http_server_start_tls_files",
                    adesh_http_server_start_tls_files as *const u8,
                ),
                (
                    "adesh_std_http_server_start_tls_files",
                    adesh_http_server_start_tls_files as *const u8,
                ),
                (
                    "adesh_http_server_port",
                    adesh_http_server_port as *const u8,
                ),
                (
                    "adesh_std_http_server_port",
                    adesh_http_server_port as *const u8,
                ),
                (
                    "adesh_http_server_shutdown",
                    adesh_http_server_shutdown as *const u8,
                ),
                (
                    "adesh_std_http_server_shutdown",
                    adesh_http_server_shutdown as *const u8,
                ),
                ("adesh_h2_connect_h2c", adesh_h2_connect_h2c as *const u8),
                (
                    "adesh_std_h2_connect_h2c",
                    adesh_h2_connect_h2c as *const u8,
                ),
                (
                    "adesh_h2_connect_tls_file",
                    adesh_h2_connect_tls_file as *const u8,
                ),
                (
                    "adesh_std_h2_connect_tls_file",
                    adesh_h2_connect_tls_file as *const u8,
                ),
                ("adesh_h2_request", adesh_h2_request as *const u8),
                ("adesh_std_h2_request", adesh_h2_request as *const u8),
                (
                    "adesh_h2_request_cancel",
                    adesh_h2_request_cancel as *const u8,
                ),
                (
                    "adesh_std_h2_request_cancel",
                    adesh_h2_request_cancel as *const u8,
                ),
                ("adesh_h2_ping", adesh_h2_ping as *const u8),
                ("adesh_std_h2_ping", adesh_h2_ping as *const u8),
                ("adesh_h2_close", adesh_h2_close as *const u8),
                ("adesh_std_h2_close", adesh_h2_close as *const u8),
                (
                    "adesh_h2_server_start_h2c",
                    adesh_h2_server_start_h2c as *const u8,
                ),
                (
                    "adesh_std_h2_server_start_h2c",
                    adesh_h2_server_start_h2c as *const u8,
                ),
                (
                    "adesh_h2_server_start_tls_files",
                    adesh_h2_server_start_tls_files as *const u8,
                ),
                (
                    "adesh_std_h2_server_start_tls_files",
                    adesh_h2_server_start_tls_files as *const u8,
                ),
                ("adesh_h2_server_port", adesh_h2_server_port as *const u8),
                (
                    "adesh_std_h2_server_port",
                    adesh_h2_server_port as *const u8,
                ),
                (
                    "adesh_h2_server_shutdown",
                    adesh_h2_server_shutdown as *const u8,
                ),
                (
                    "adesh_std_h2_server_shutdown",
                    adesh_h2_server_shutdown as *const u8,
                ),
                // std:http HTTP/3
                ("adesh_h3_alpn", adesh_h3_alpn as *const u8),
                ("adesh_std_h3_alpn", adesh_h3_alpn as *const u8),
                (
                    "adesh_h3_qpack_static_only",
                    adesh_h3_qpack_static_only as *const u8,
                ),
                (
                    "adesh_std_h3_qpack_static_only",
                    adesh_h3_qpack_static_only as *const u8,
                ),
                ("adesh_h3_request", adesh_h3_request as *const u8),
                ("adesh_std_h3_request", adesh_h3_request as *const u8),
                (
                    "adesh_h3_server_start_tls_files",
                    adesh_h3_server_start_tls_files as *const u8,
                ),
                (
                    "adesh_std_h3_server_start_tls_files",
                    adesh_h3_server_start_tls_files as *const u8,
                ),
                (
                    "adesh_h3_server_start_tls_pem",
                    adesh_h3_server_start_tls_pem as *const u8,
                ),
                (
                    "adesh_std_h3_server_start_tls_pem",
                    adesh_h3_server_start_tls_pem as *const u8,
                ),
                ("adesh_h3_server_port", adesh_h3_server_port as *const u8),
                (
                    "adesh_std_h3_server_port",
                    adesh_h3_server_port as *const u8,
                ),
                (
                    "adesh_h3_server_shutdown",
                    adesh_h3_server_shutdown as *const u8,
                ),
                (
                    "adesh_std_h3_server_shutdown",
                    adesh_h3_server_shutdown as *const u8,
                ),
                // std:atp
                ("adesh_atp_listen", adesh_atp_listen as *const u8),
                ("adesh_std_atp_listen", adesh_atp_listen as *const u8),
                (
                    "adesh_atp_listen_host_port",
                    adesh_atp_listen_host_port as *const u8,
                ),
                (
                    "adesh_std_atp_listen_host_port",
                    adesh_atp_listen_host_port as *const u8,
                ),
                ("adesh_atp_connect", adesh_atp_connect as *const u8),
                ("adesh_std_atp_connect", adesh_atp_connect as *const u8),
                (
                    "adesh_atp_connect_host_port",
                    adesh_atp_connect_host_port as *const u8,
                ),
                (
                    "adesh_std_atp_connect_host_port",
                    adesh_atp_connect_host_port as *const u8,
                ),
                ("adesh_atp_accept", adesh_atp_accept as *const u8),
                ("adesh_std_atp_accept", adesh_atp_accept as *const u8),
                ("adesh_atp_local_port", adesh_atp_local_port as *const u8),
                (
                    "adesh_std_atp_local_port",
                    adesh_atp_local_port as *const u8,
                ),
                ("adesh_atp_send", adesh_atp_send as *const u8),
                ("adesh_atp_send2", adesh_atp_send2 as *const u8),
                ("adesh_std_atp_send", adesh_atp_send2 as *const u8),
                ("adesh_std_atp_send_ex", adesh_atp_send as *const u8),
                ("adesh_atp_recv", adesh_atp_recv as *const u8),
                ("adesh_std_atp_recv", adesh_atp_recv as *const u8),
                ("adesh_atp_poll", adesh_atp_poll as *const u8),
                ("adesh_std_atp_poll", adesh_atp_poll as *const u8),
                ("adesh_atp_close", adesh_atp_close as *const u8),
                ("adesh_std_atp_close", adesh_atp_close as *const u8),
                ("adesh_atp_module", adesh_atp_module as *const u8),
                ("adesh_std_atp_module", adesh_atp_module as *const u8),
                // std:websocket
                ("adesh_ws_connect", adesh_ws_connect as *const u8),
                ("adesh_std_ws_connect", adesh_ws_connect as *const u8),
                (
                    "adesh_ws_connect_tls_file",
                    adesh_ws_connect_tls_file as *const u8,
                ),
                (
                    "adesh_std_ws_connect_tls_file",
                    adesh_ws_connect_tls_file as *const u8,
                ),
                ("adesh_ws_send_text", adesh_ws_send_text as *const u8),
                ("adesh_std_ws_send_text", adesh_ws_send_text as *const u8),
                ("adesh_ws_send_ping", adesh_ws_send_ping as *const u8),
                ("adesh_std_ws_send_ping", adesh_ws_send_ping as *const u8),
                ("adesh_ws_recv_text", adesh_ws_recv_text as *const u8),
                ("adesh_std_ws_recv_text", adesh_ws_recv_text as *const u8),
                ("adesh_ws_close", adesh_ws_close as *const u8),
                ("adesh_std_ws_close", adesh_ws_close as *const u8),
                ("adesh_ws_server_bind", adesh_ws_server_bind as *const u8),
                (
                    "adesh_std_ws_server_bind",
                    adesh_ws_server_bind as *const u8,
                ),
                (
                    "adesh_ws_server_bind_tls_files",
                    adesh_ws_server_bind_tls_files as *const u8,
                ),
                (
                    "adesh_std_ws_server_bind_tls_files",
                    adesh_ws_server_bind_tls_files as *const u8,
                ),
                ("adesh_ws_server_port", adesh_ws_server_port as *const u8),
                (
                    "adesh_std_ws_server_port",
                    adesh_ws_server_port as *const u8,
                ),
                (
                    "adesh_ws_server_accept",
                    adesh_ws_server_accept as *const u8,
                ),
                (
                    "adesh_std_ws_server_accept",
                    adesh_ws_server_accept as *const u8,
                ),
                (
                    "adesh_ws_server_shutdown",
                    adesh_ws_server_shutdown as *const u8,
                ),
                (
                    "adesh_std_ws_server_shutdown",
                    adesh_ws_server_shutdown as *const u8,
                ),
                // std:net:diagnostics
                (
                    "adesh_net_diag_snapshot_json",
                    adesh_net_diag_snapshot_json as *const u8,
                ),
                (
                    "adesh_std_net_diag_snapshot_json",
                    adesh_net_diag_snapshot_json as *const u8,
                ),
                (
                    "adesh_net_diag_active_connections",
                    adesh_net_diag_active_connections as *const u8,
                ),
                (
                    "adesh_std_net_diag_active_connections",
                    adesh_net_diag_active_connections as *const u8,
                ),
                (
                    "adesh_net_diag_open_tcp",
                    adesh_net_diag_open_tcp as *const u8,
                ),
                (
                    "adesh_std_net_diag_open_tcp",
                    adesh_net_diag_open_tcp as *const u8,
                ),
                (
                    "adesh_net_diag_total_requests",
                    adesh_net_diag_total_requests as *const u8,
                ),
                (
                    "adesh_std_net_diag_total_requests",
                    adesh_net_diag_total_requests as *const u8,
                ),
                (
                    "adesh_net_diag_bytes_tx",
                    adesh_net_diag_bytes_tx as *const u8,
                ),
                (
                    "adesh_std_net_diag_bytes_tx",
                    adesh_net_diag_bytes_tx as *const u8,
                ),
                (
                    "adesh_net_diag_bytes_rx",
                    adesh_net_diag_bytes_rx as *const u8,
                ),
                (
                    "adesh_std_net_diag_bytes_rx",
                    adesh_net_diag_bytes_rx as *const u8,
                ),
                (
                    "adesh_net_diag_dns_hits",
                    adesh_net_diag_dns_hits as *const u8,
                ),
                (
                    "adesh_std_net_diag_dns_hits",
                    adesh_net_diag_dns_hits as *const u8,
                ),
                (
                    "adesh_net_diag_dns_misses",
                    adesh_net_diag_dns_misses as *const u8,
                ),
                (
                    "adesh_std_net_diag_dns_misses",
                    adesh_net_diag_dns_misses as *const u8,
                ),
                (
                    "adesh_net_diag_pool_hits",
                    adesh_net_diag_pool_hits as *const u8,
                ),
                (
                    "adesh_std_net_diag_pool_hits",
                    adesh_net_diag_pool_hits as *const u8,
                ),
                (
                    "adesh_net_diag_pool_misses",
                    adesh_net_diag_pool_misses as *const u8,
                ),
                (
                    "adesh_std_net_diag_pool_misses",
                    adesh_net_diag_pool_misses as *const u8,
                ),
                (
                    "adesh_net_diag_tls_handshakes",
                    adesh_net_diag_tls_handshakes as *const u8,
                ),
                (
                    "adesh_std_net_diag_tls_handshakes",
                    adesh_net_diag_tls_handshakes as *const u8,
                ),
                (
                    "adesh_net_diag_active_ws",
                    adesh_net_diag_active_ws as *const u8,
                ),
                (
                    "adesh_std_net_diag_active_ws",
                    adesh_net_diag_active_ws as *const u8,
                ),
                ("adesh_net_diag_errors", adesh_net_diag_errors as *const u8),
                (
                    "adesh_std_net_diag_errors",
                    adesh_net_diag_errors as *const u8,
                ),
                (
                    "adesh_net_diag_timeouts",
                    adesh_net_diag_timeouts as *const u8,
                ),
                (
                    "adesh_std_net_diag_timeouts",
                    adesh_net_diag_timeouts as *const u8,
                ),
                (
                    "adesh_net_diag_cancelled",
                    adesh_net_diag_cancelled as *const u8,
                ),
                (
                    "adesh_std_net_diag_cancelled",
                    adesh_net_diag_cancelled as *const u8,
                ),
                (
                    "adesh_net_diag_set_tracing",
                    adesh_net_diag_set_tracing as *const u8,
                ),
                (
                    "adesh_std_net_diag_set_tracing",
                    adesh_net_diag_set_tracing as *const u8,
                ),
                (
                    "adesh_net_diag_trace_count",
                    adesh_net_diag_trace_count as *const u8,
                ),
                (
                    "adesh_std_net_diag_trace_count",
                    adesh_net_diag_trace_count as *const u8,
                ),
                ("adesh_net_module", adesh_net_module as *const u8),
                ("adesh_std_net_module", adesh_net_module as *const u8),
                ("adesh_dns_module", adesh_dns_module as *const u8),
                ("adesh_std_dns_module", adesh_dns_module as *const u8),
                ("adesh_tls_module", adesh_tls_module as *const u8),
                ("adesh_std_tls_module", adesh_tls_module as *const u8),
                ("adesh_http_module", adesh_http_module as *const u8),
                ("adesh_std_http_module", adesh_http_module as *const u8),
                ("adesh_ws_module", adesh_ws_module as *const u8),
                ("adesh_std_ws_module", adesh_ws_module as *const u8),
                ("adesh_url_module", adesh_url_module as *const u8),
                ("adesh_std_url_module", adesh_url_module as *const u8),
                ("adesh_net_construct", adesh_net_construct as *const u8),
                ("adesh_std_net_construct", adesh_net_construct as *const u8),
                (
                    "adesh_net_invoke_callable",
                    adesh_net_invoke_callable as *const u8,
                ),
                (
                    "adesh_std_net_invoke_callable",
                    adesh_net_invoke_callable as *const u8,
                ),
                (
                    "adesh_net_interfaces_json",
                    adesh_net_interfaces_json as *const u8,
                ),
                (
                    "adesh_std_net_interfaces_json",
                    adesh_net_interfaces_json as *const u8,
                ),
                (
                    "adesh_dns_query_records_json",
                    adesh_dns_query_records_json as *const u8,
                ),
                (
                    "adesh_std_dns_query_records_json",
                    adesh_dns_query_records_json as *const u8,
                ),
                (
                    "adesh_dns_happy_eyeballs",
                    adesh_dns_happy_eyeballs as *const u8,
                ),
                (
                    "adesh_std_dns_happy_eyeballs",
                    adesh_dns_happy_eyeballs as *const u8,
                ),
                (
                    "adesh_tls_generate_self_signed_json",
                    adesh_tls_generate_self_signed_json as *const u8,
                ),
                (
                    "adesh_std_tls_generate_self_signed_json",
                    adesh_tls_generate_self_signed_json as *const u8,
                ),
                (
                    "adesh_http_gzip_compress",
                    adesh_http_gzip_compress as *const u8,
                ),
                (
                    "adesh_std_http_gzip_compress",
                    adesh_http_gzip_compress as *const u8,
                ),
            ];
            for &(name, ptr) in phase21_net_symbols {
                symbols.insert(name.to_string(), ptr);
            }
        }

        symbols.into_iter().map(|(k, v)| (k, v as usize)).collect()
    }

    /// Register a custom host symbol address.
    pub fn register(&mut self, name: impl Into<String>, ptr: *const u8) {
        self.custom.insert(name.into(), ptr as usize);
    }
}

fn jit_external_string_resolver(handle: u64) -> Option<Vec<u8>> {
    crate::backends::aot::runtime_bridge::aot_get_value(handle).map(|v| match v {
        crate::backends::common::builtins::RuntimeValue::String(s) => s.into_bytes(),
        other => format!("{other:?}").into_bytes(),
    })
}

fn jit_external_value_resolver(handle: u64) -> Option<adesh_runtime::RuntimeValue> {
    crate::backends::aot::runtime_bridge::aot_get_value(handle)
        .map(|v| crate::backends::aot::runtime_bridge::bridge_rv_to_adesh_rv(&v))
}

fn jit_release_channel_handle(handle: u64) {
    let _ = crate::backends::jit::native::runtime_bridge::jit_release_handle(handle);
}

/// Extract UTF-8 bytes from a string handle that may live in either
/// `adesh_runtime`'s global handle table, NJIT's `runtime_bridge` table,
/// or a raw NUL-terminated C string pointer.
fn jit_resolve_string_bytes(handle: u64) -> Vec<u8> {
    if handle == 0 {
        return Vec::new();
    }
    if let Some(s) = adesh_runtime::aot_value_as_string(handle) {
        return s.into_bytes();
    }
    if let Some(v) = crate::backends::aot::runtime_bridge::aot_get_value(handle) {
        return match v {
            crate::backends::common::builtins::RuntimeValue::String(s) => s.into_bytes(),
            other => format!("{other:?}").into_bytes(),
        };
    }
    adesh_runtime::try_cstr_abi_string(handle)
        .map(String::into_bytes)
        .unwrap_or_default()
}

extern "C" fn jit_std_net_tcp_write(stream_handle: i64, str_handle: u64) -> i64 {
    let bytes = jit_resolve_string_bytes(str_handle);
    // SAFETY: `bytes` slice lives for the duration of `adesh_async_tcp_write_bytes`,
    // which copies the bytes into an owned `Vec<u8>` immediately.
    unsafe {
        adesh_runtime::async_rt::c_abi::adesh_async_tcp_write_bytes(
            stream_handle,
            bytes.as_ptr(),
            bytes.len(),
        )
    }
}

extern "C" fn jit_std_net_udp_send(sock_handle: i64, port: i64, str_handle: u64) -> i64 {
    let bytes = jit_resolve_string_bytes(str_handle);
    // SAFETY: `bytes` slice lives for the duration of `adesh_async_udp_send_bytes`,
    // which copies the bytes into an owned `Vec<u8>` immediately.
    unsafe {
        adesh_runtime::async_rt::c_abi::adesh_async_udp_send_bytes(
            sock_handle,
            port,
            bytes.as_ptr(),
            bytes.len(),
        )
    }
}

impl HostSymbolResolver for StandardHostSymbolResolver {
    fn resolve(&self, symbol: &str) -> Option<*const u8> {
        self.custom
            .get(symbol)
            .or_else(|| self.base.get(symbol))
            .map(|&addr| addr as *const u8)
    }
}

impl adesh_codegen::jit::HostSymbolResolver for StandardHostSymbolResolver {
    fn resolve_symbol(&self, name: &str) -> Option<usize> {
        self.custom
            .get(name)
            .or_else(|| self.base.get(name))
            .copied()
    }
}

pub extern "C" fn jit_aot_print_cstr(text: *const std::os::raw::c_char, newline: i64) -> u64 {
    if text.is_null() {
        if newline != 0 {
            println!();
        }
        return 0;
    }
    unsafe {
        let c_str = std::ffi::CStr::from_ptr(text);
        let s = c_str.to_string_lossy();
        if newline != 0 {
            println!("{}", s);
        } else {
            print!("{}", s);
            use std::io::Write;
            let _ = std::io::stdout().flush();
        }
    }
    0
}

/// Native-JIT equivalent of the C runtime's `aot_abort_str`.
///
/// Keeping it here avoids forcing the static AOT runtime archive member that
/// exports legacy `adesh_*_to_string` helpers; on Windows that member collides
/// with the Rust runtime crate during the final executable link.
pub extern "C" fn jit_aot_abort_str(message: *const std::os::raw::c_char) -> ! {
    let message = if message.is_null() {
        "native JIT aborted".to_string()
    } else {
        unsafe { std::ffi::CStr::from_ptr(message) }
            .to_string_lossy()
            .into_owned()
    };
    eprintln!("Native JIT runtime error: {message}");
    std::process::exit(1)
}

pub extern "C" fn jit_aot_print_string(handle: u64, newline: i64) -> u64 {
    use std::io::Write;
    let s = if let Some(val) = crate::backends::aot::runtime_bridge::aot_get_value(handle) {
        val.as_string()
    } else if let Some(s) = crate::backends::aot::runtime_bridge::get_string_val(handle) {
        s
    } else if let Some(s) = adesh_runtime::try_cstr_abi_string(handle) {
        s
    } else {
        crate::backends::aot::runtime_bridge::unpack_aot_arg(handle).as_string()
    };
    if newline != 0 {
        println!("{}", s);
    } else {
        print!("{}", s);
        let _ = std::io::stdout().flush();
    }
    0
}

/// Flatten an array literal containing spread elements. The generated code
/// passes parallel arrays of handles and 0/1 spread flags.
pub unsafe extern "C" fn jit_aot_make_array_spread(
    values: *const u64,
    spread_flags: *const u64,
    count: i64,
) -> u64 {
    use crate::backends::common::builtins::RuntimeValue;

    if values.is_null() || count <= 0 {
        return crate::backends::aot::runtime_bridge::aot_store_value(RuntimeValue::Array(vec![]));
    }
    let count = count as usize;
    let values = unsafe { std::slice::from_raw_parts(values, count) };
    let flags = if spread_flags.is_null() {
        None
    } else {
        Some(unsafe { std::slice::from_raw_parts(spread_flags, count) })
    };

    let mut result = Vec::new();
    for (index, handle) in values.iter().copied().enumerate() {
        let value = crate::backends::aot::runtime_bridge::aot_get_value(handle)
            .unwrap_or(RuntimeValue::Null);
        if flags.is_some_and(|flags| flags[index] != 0) {
            match value {
                RuntimeValue::Array(items)
                | RuntimeValue::Set(items)
                | RuntimeValue::Tuple(items)
                | RuntimeValue::RawArray(_, items) => result.extend(items),
                RuntimeValue::DynArray { data, .. } => result.extend(data),
                other => result.push(other),
            }
        } else {
            result.push(value);
        }
    }
    crate::backends::aot::runtime_bridge::aot_store_value(RuntimeValue::Array(result))
}

/// Unbox primitive results returned by the AOT-bridge method dispatcher.
/// Integers become raw words; Bool/Float/Object stay boxed handles so print
/// and `Math.sin` stay correct (use `aot_unbox_int` when only ints should unwrap).
pub extern "C" fn jit_aot_unbox(handle: u64) -> u64 {
    crate::backends::aot::runtime_bridge::aot_unbox(handle)
}

/// `typeof` adapter for code generated by the direct native lowering path.
/// It must read the AOT bridge's handle table, not the standalone runtime's
/// table, because this JIT uses the former for all boxed values.
pub extern "C" fn jit_aot_typeof(handle: u64) -> *const std::os::raw::c_char {
    let value = crate::backends::aot::runtime_bridge::unpack_aot_arg(handle);
    let type_str = match crate::backends::common::builtins::conversion::runtime_type(&[value]) {
        crate::backends::common::builtins::RuntimeValue::String(s) => s,
        other => other.as_string(),
    };
    std::ffi::CString::new(type_str)
        .unwrap_or_default()
        .into_raw()
}

/// A compared value as the text of a failed assertion shows it.
fn compared(value: &RuntimeValue) -> String {
    match value {
        RuntimeValue::String(text) => format!("\"{text}\""),
        _ => value.as_string(),
    }
}

/// The assertion with the message of `message_handle` failed. Returns the word
/// that makes the caller look for the exception.
fn fail_assertion(message_handle: u64, text: impl FnOnce(Option<&str>) -> String) -> i64 {
    let message = (message_handle != 0)
        .then(|| crate::backends::aot::runtime_bridge::unpack_aot_arg(message_handle).as_string());
    let text = text(message.as_deref());
    crate::backends::common::builtins::CURRENT_EXCEPTION.with(|exc| {
        exc.borrow_mut().get_or_insert(RuntimeValue::String(text));
    });
    adesh_runtime::INDEX_ERROR_WORD as i64
}

pub extern "C" fn jit_aot_assert(condition_handle: u64, message_handle: u64) -> i64 {
    let condition = crate::backends::aot::runtime_bridge::unpack_aot_arg(condition_handle);
    if !condition.as_bool().unwrap_or(false) {
        return fail_assertion(message_handle, assertions::failed);
    }
    0
}

fn runtime_values_eq(left: &RuntimeValue, right: &RuntimeValue) -> bool {
    if left == right {
        return true;
    }
    // Coerce numeric variants so Int(42) == I32(42) == U64(42), matching
    // interpreter assert_eq looseness for untyped literals / match payloads.
    match (left.as_int(), right.as_int()) {
        (Some(a), Some(b)) if a == b => return true,
        _ => {}
    }
    match (left.as_float(), right.as_float()) {
        (Some(a), Some(b)) if a == b => return true,
        _ => {}
    }
    left.as_string() == right.as_string()
        && !matches!(left, RuntimeValue::Null)
        && !matches!(right, RuntimeValue::Null)
}

pub extern "C" fn jit_aot_assert_eq(
    left_handle: u64,
    right_handle: u64,
    message_handle: u64,
) -> i64 {
    let left = crate::backends::aot::runtime_bridge::unpack_aot_arg(left_handle);
    let right = crate::backends::aot::runtime_bridge::unpack_aot_arg(right_handle);
    if !runtime_values_eq(&left, &right) {
        return fail_assertion(message_handle, |message| {
            assertions::not_equal(message, &compared(&left), &compared(&right))
        });
    }
    0
}

pub extern "C" fn jit_aot_assert_ne(
    left_handle: u64,
    right_handle: u64,
    message_handle: u64,
) -> i64 {
    let left = crate::backends::aot::runtime_bridge::unpack_aot_arg(left_handle);
    let right = crate::backends::aot::runtime_bridge::unpack_aot_arg(right_handle);
    if left == right {
        return fail_assertion(message_handle, |message| {
            assertions::equal(message, &compared(&left))
        });
    }
    0
}

pub extern "C" fn jit_aot_sizeof(handle: u64) -> i64 {
    let rv = crate::backends::aot::runtime_bridge::unpack_aot_arg(handle);
    crate::backends::common::builtins::conversion::sizeof_value(&rv) as i64
}

pub extern "C" fn jit_aot_clock() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub extern "C" fn jit_aot_input(prompt_handle: u64) -> u64 {
    crate::backends::aot::runtime_bridge::aot_input(prompt_handle, 0)
}

pub extern "C" fn jit_aot_string_concat_cstr(l_h: u64, r_h: u64) -> *const std::os::raw::c_char {
    let l_val = crate::backends::aot::runtime_bridge::unpack_aot_arg(l_h);
    let r_val = crate::backends::aot::runtime_bridge::unpack_aot_arg(r_h);
    let combined = format!("{}{}", l_val.as_string(), r_val.as_string());
    std::ffi::CString::new(combined)
        .unwrap_or_default()
        .into_raw()
}

pub extern "C" fn jit_aot_value_to_string_cstr(handle: u64) -> *const std::os::raw::c_char {
    let val = crate::backends::aot::runtime_bridge::unpack_aot_arg(handle);
    std::ffi::CString::new(val.as_string())
        .unwrap_or_default()
        .into_raw()
}

pub extern "C" fn jit_aot_format_value(
    val_handle: u64,
    spec_cstr: *const std::os::raw::c_char,
) -> *const std::os::raw::c_char {
    let val = crate::backends::aot::runtime_bridge::unpack_aot_arg(val_handle);
    let formatted = if spec_cstr.is_null() {
        val.as_string()
    } else {
        let spec = unsafe { std::ffi::CStr::from_ptr(spec_cstr).to_string_lossy() };
        let ast_val = crate::backends::aot::runtime_bridge::runtime_value_to_ast_value(&val);
        let fmt_val = crate::execution::runtime_core::format::ast_value_to_format_value(&ast_val);
        adesh_format::format_value(&fmt_val, &spec).unwrap_or_else(|_| val.as_string())
    };
    std::ffi::CString::new(formatted)
        .unwrap_or_default()
        .into_raw()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_host_symbol_resolution() {
        let resolver = StandardHostSymbolResolver::new();
        assert!(resolver.resolve("printf").is_some());
        assert!(resolver.resolve("malloc").is_some());
        assert!(resolver.resolve("aot_print_i64").is_some());
        assert!(resolver.resolve("aot_make_i64").is_some());
        assert!(resolver.resolve("aot_make_bool").is_some());
        assert!(resolver.resolve("aot_release_handle").is_some());
        assert!(resolver.resolve("aot_typeof").is_some());
        assert!(resolver.resolve("aot_assert_eq").is_some());
        assert!(resolver.resolve("adesh_rt_arc_new").is_some());
        assert!(resolver.resolve("non_existent_symbol_123").is_none());
    }
}
