//! Native JIT Compiler Implementation
//!
//! This module implements the core Native JIT compiler using cranelift-jit.

use cranelift::prelude::*;
use cranelift_codegen::ir::InstructionData;
use cranelift_codegen::isa::CallConv;
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{DataDescription, Linkage, Module};
use std::collections::{HashMap, HashSet};

use super::context::NativeJitContext;
use crate::backends::aot::cranelift::AotValueType;
use crate::backends::aot::cranelift_impl::helpers::{
    make_bg_color_escape, make_fg_color_escape, parse_hex_color,
};
use crate::backends::aot::cranelift_impl::{arithmetic, comparisons, conversions};
// An untyped word return can carry a C string. Record all possible
// parameter sources and require each one to be a string at the call site.
fn string_sources(f: &LirFunction) -> Option<Vec<usize>> {
    let mut sources = Vec::new();
    let mut found = false;
    for block in &f.blocks {
        for inst in &block.instructions {
            let LirInst::Return(value) = inst else {
                continue;
            };
            let id = (*value)?;
            found = true;
            let source = block.instructions.iter().find_map(|def| match def {
                LirInst::ConstString(dst, _) if *dst == id => Some(None),
                LirInst::LoadVar(dst, name) if *dst == id => Some(Some(name)),
                _ => None,
            })?;
            if let Some(name) = source {
                let index = f.params.iter().position(|(p, _)| p == name)?;
                if f.params[index].1 != crate::backends::common::lir::LirType::Ptr {
                    // An untyped parameter receives strings as handles.
                    return None;
                }
                if f.blocks
                    .iter()
                    .flat_map(|b| &b.instructions)
                    .any(|i| matches!(i, LirInst::StoreVar(v, _) if v == name))
                {
                    return None;
                }
                sources.push(index);
            }
        }
    }
    found.then_some(sources)
}

use crate::backends::common::lir::{BlockId, CheckedOp, LirFunction, LirInst, LirModule, ValueId};
use crate::backends::common::stack_checks::CHECK_STACK;

/// The function with the code outside of all functions.
const TOP_LEVEL: &str = "__top_level_wrapper";

/// Variables and phis that hold differently represented values on different
/// paths, such as a raw integer and a runtime handle. They hold a handle on
/// every path.
///
/// Blocks are compiled in layout order, so the type of the most recent store
/// says nothing about the value a load sees at run time.
#[derive(Debug, Default)]
struct MixedValues {
    vars: HashSet<String>,
    phis: HashSet<ValueId>,
}

impl MixedValues {
    const NULL: u8 = 1;
    const HANDLE: u8 = 2;
    const INT: u8 = 4;
    const FLOAT: u8 = 8;
    const BOOL: u8 = 16;
    const STRING: u8 = 32;
    /// Representations that cannot be converted to a handle here.
    const OTHER: u8 = 64;

    fn kind(ty: Option<&AotValueType>, is_null: bool) -> u8 {
        if is_null {
            return Self::NULL;
        }
        match ty {
            Some(AotValueType::Handle | AotValueType::BigInt) => Self::HANDLE,
            Some(AotValueType::Float | AotValueType::F32 | AotValueType::F64) => Self::FLOAT,
            Some(AotValueType::Bool) => Self::BOOL,
            Some(AotValueType::String) => Self::STRING,
            Some(
                AotValueType::Int
                | AotValueType::I8
                | AotValueType::I16
                | AotValueType::I32
                | AotValueType::I64
                | AotValueType::U8
                | AotValueType::U16
                | AotValueType::U32
                | AotValueType::U64,
            ) => Self::INT,
            _ => Self::OTHER,
        }
    }

    fn is_mixed(kinds: u8) -> bool {
        kinds & Self::OTHER == 0 && kinds.count_ones() > 1
    }

    /// Add what the types found by a complete pass over `func` show to be
    /// mixed. Returns whether anything was added.
    fn extend(
        &mut self,
        func: &LirFunction,
        locals: &HashMap<String, (Variable, Variable)>,
        param_types: &HashMap<String, AotValueType>,
        value_types: &HashMap<ValueId, AotValueType>,
        const_nulls: &HashSet<ValueId>,
    ) -> bool {
        let mut kinds: HashMap<&str, u8> = param_types
            .iter()
            .map(|(name, ty)| (name.as_str(), Self::kind(Some(ty), false)))
            .collect();
        let before = self.vars.len() + self.phis.len();
        for inst in func.blocks.iter().flat_map(|b| &b.instructions) {
            match inst {
                LirInst::StoreVar(name, src) if locals.contains_key(name) => {
                    *kinds.entry(name).or_default() |=
                        Self::kind(value_types.get(src), const_nulls.contains(src));
                }
                LirInst::Phi(dst, sources) => {
                    // A null arm does not decide the type of the others.
                    let kinds = sources
                        .iter()
                        .filter(|(_, src)| !const_nulls.contains(src))
                        .fold(0, |k, (_, src)| k | Self::kind(value_types.get(src), false));
                    if Self::is_mixed(kinds) {
                        self.phis.insert(*dst);
                    }
                }
                _ => {}
            }
        }
        let mixed = kinds.into_iter().filter(|(_, k)| Self::is_mixed(*k));
        self.vars.extend(mixed.map(|(name, _)| name.to_string()));
        self.vars.len() + self.phis.len() > before
    }
}

/// Native JIT Compiler
///
/// Compiles LIR modules to native machine code at runtime using Cranelift.
pub struct NativeJitCompiler {
    /// Cranelift JIT module
    module: JITModule,
    /// Cranelift code generation context
    ctx: codegen::Context,
    /// Reusable Cranelift function builder context
    builder_ctx: FunctionBuilderContext,
    /// Function IDs for compiled functions
    functions: HashMap<String, cranelift_module::FuncId>,
    /// Data IDs for string constants
    string_data: HashMap<usize, cranelift_module::DataId>,
    /// String pool for string constants
    string_pool: Vec<String>,
    /// Data IDs for global variables
    global_vars: HashMap<String, cranelift_module::DataId>,
    /// Global variable types
    global_types: HashMap<String, crate::backends::common::lir::LirType>,
    /// Globals pre-bound from imported modules (name -> exported `Value`), made
    /// available to the compiled `main` natively.
    prebound_globals: HashMap<String, crate::parsing::ast::Value>,
    /// Cached extra string data IDs (format strings, ANSI codes, etc.)
    format_strings: HashMap<String, cranelift_module::DataId>,
    /// Map of function name -> return type (for correct call result typing)
    function_return_types:
        HashMap<String, (crate::backends::common::lir::LirType, Option<Vec<usize>>)>,
    /// Map of function name -> parameter LIR types (for boxing scalar args to Ptr params)
    function_param_types: HashMap<String, Vec<crate::backends::common::lir::LirType>>,
    /// Functions declared to return `int`. The result keeps the value's width.
    int_return_functions: std::collections::HashSet<String>,
}
#[allow(unused)]
#[derive(Debug, Clone, Default)]
struct JitPrintOptions {
    sep: Option<String>,
    end: Option<String>,
    color: Option<String>,
    background: Option<String>,
    bold: bool,
    italic: bool,
    underline: bool,
    strikethrough: bool,
    file: Option<String>,
    flush: bool,
    pretty: Option<String>,
}

#[allow(dead_code)]
impl NativeJitCompiler {
    /// Create a new Native JIT compiler
    pub fn new() -> Result<Self, String> {
        // Create Cranelift settings for the native target with optimizations
        let mut flag_builder = settings::builder();

        // Set optimization level to speed for maximum performance
        flag_builder
            .set("opt_level", "speed")
            .map_err(|e| format!("Failed to set opt_level: {}", e))?;

        // Disable position-independent code for better performance
        flag_builder
            .set("is_pic", "false")
            .map_err(|e| format!("Failed to set is_pic: {}", e))?;

        // Runtime symbols may be outside the range of a direct branch.
        let _ = flag_builder.set("use_colocated_libcalls", "false");

        // Enable SIMD / vector instructions when supported
        let _ = flag_builder.enable("enable_simd");

        // Enable verifier only when debug assertions are active
        #[cfg(debug_assertions)]
        {
            let _ = flag_builder.enable("enable_verifier");
        }

        // Build ISA with optimizations
        let isa_builder = cranelift_native::builder()
            .map_err(|e| format!("Failed to create ISA builder: {}", e))?;
        let isa = isa_builder
            .finish(settings::Flags::new(flag_builder))
            .map_err(|e| format!("Failed to create ISA: {}", e))?;

        // Create JIT builder with symbol resolution
        let mut builder = JITBuilder::with_isa(isa, cranelift_module::default_libcall_names());

        // Register external symbols (C runtime functions)
        builder.symbol("printf", libc::printf as *const u8);
        builder.symbol("malloc", libc::malloc as *const u8);
        builder.symbol("free", libc::free as *const u8);
        builder.symbol("memcpy", libc::memcpy as *const u8);
        builder.symbol("puts", libc::puts as *const u8);

        // Register our print helper functions
        // These are defined in print_helpers.c and compiled into the binary
        unsafe extern "C" {
            fn print_i64(value: i64);
            fn print_i64_nl(value: i64);
            fn print_str(s: *const u8);
            fn print_str_nl(s: *const u8);
            fn print_flush();
            fn file_write_str(path: *const u8, s: *const u8);
            fn file_write_i64(path: *const u8, value: i64);
        }

        use super::print_floats::{
            file_write_f64, print_f32, print_f32_nl, print_f64, print_f64_nl,
        };
        builder.symbol("print_i64", print_i64 as *const u8);
        builder.symbol("print_i64_nl", print_i64_nl as *const u8);
        builder.symbol("print_f64", print_f64 as *const u8);
        builder.symbol("print_f64_nl", print_f64_nl as *const u8);
        builder.symbol("print_f32", print_f32 as *const u8);
        builder.symbol("print_f32_nl", print_f32_nl as *const u8);
        builder.symbol("print_str", print_str as *const u8);
        builder.symbol("print_str_nl", print_str_nl as *const u8);
        builder.symbol("print_flush", print_flush as *const u8);
        builder.symbol("file_write_str", file_write_str as *const u8);
        builder.symbol("file_write_i64", file_write_i64 as *const u8);
        builder.symbol("file_write_f64", file_write_f64 as *const u8);

        // Register runtime bridge functions for complex value handling (cached once per process).
        static CACHED_RUNTIME_SYMBOLS: std::sync::OnceLock<Vec<(&'static str, usize)>> =
            std::sync::OnceLock::new();
        let runtime_syms = CACHED_RUNTIME_SYMBOLS.get_or_init(|| {
            super::runtime_bridge::get_runtime_symbols()
                .into_iter()
                .map(|(name, ptr)| (name, ptr as usize))
                .collect()
        });
        for &(name, addr) in runtime_syms {
            builder.symbol(name, addr as *const u8);
        }

        // Register ARC FFI functions for native JIT execution
        use crate::execution::arc_bridge::*;
        builder.symbol("adesh_rt_arc_new", adesh_rt_arc_new as *const u8);
        builder.symbol("adesh_rt_arc_clone", adesh_rt_arc_clone as *const u8);
        builder.symbol("adesh_rt_arc_drop", adesh_rt_arc_drop as *const u8);
        builder.symbol("adesh_rt_weak_new", adesh_rt_weak_new as *const u8);
        builder.symbol("adesh_rt_weak_drop", adesh_rt_weak_drop as *const u8);
        builder.symbol("adesh_rt_arc_get", adesh_rt_arc_get as *const u8);
        builder.symbol("adesh_rt_arc_set", adesh_rt_arc_set as *const u8);
        builder.symbol(
            "adesh_rt_arc_strong_count",
            adesh_rt_arc_strong_count as *const u8,
        );
        builder.symbol(
            "adesh_rt_arc_weak_count",
            adesh_rt_arc_weak_count as *const u8,
        );

        // Create the JIT module
        let module = JITModule::new(builder);

        Ok(NativeJitCompiler {
            module,
            ctx: codegen::Context::new(),
            builder_ctx: FunctionBuilderContext::new(),
            functions: HashMap::new(),
            string_data: HashMap::new(),
            string_pool: Vec::new(),
            global_vars: HashMap::new(),
            global_types: HashMap::new(),
            prebound_globals: HashMap::new(),
            format_strings: HashMap::new(),
            function_return_types: HashMap::new(),
            function_param_types: HashMap::new(),
            int_return_functions: std::collections::HashSet::new(),
        })
    }

    /// Register a global that was imported from another module, so the
    /// compiled `main` can reference it natively.
    pub fn bind_prebound_global(&mut self, name: String, value: crate::parsing::ast::Value) {
        self.prebound_globals.insert(name, value);
    }

    /// Compile a LIR module to native code
    pub fn compile_module(&mut self, lir_module: &LirModule) -> Result<NativeJitContext, String> {
        // Phase 0: Collect and declare all globals
        self.collect_globals(lir_module)?;

        // Phase 0: Collect and declare all strings
        self.collect_strings(lir_module)?;

        // Build function return type map for correct call result typing
        self.function_return_types = lir_module
            .functions
            .iter()
            .map(|f| (f.name.clone(), (f.ret_type, string_sources(f))))
            .collect();
        self.int_return_functions = lir_module
            .functions
            .iter()
            .filter(|f| f.int_return)
            .map(|f| f.name.clone())
            .collect();
        self.function_param_types = lir_module
            .functions
            .iter()
            .map(|f| (f.name.clone(), f.params.iter().map(|(_, t)| *t).collect()))
            .collect();

        // Phase 1: Declare all functions
        for func in &lir_module.functions {
            self.declare_function(func)?;
        }

        // Phase 2: Compile all function bodies
        for func in &lir_module.functions {
            if let Err(e) = self.compile_function(func) {
                return Err(format!("Failed to compile function {}: {}", func.name, e));
            }
        }

        let mut word_entries = Vec::new();
        for func in &lir_module.functions {
            word_entries.push((func.name.clone(), self.define_word_entry(func)?));
        }

        // Phase 3: Finalize the module
        self.module.finalize_definitions().unwrap();

        super::runtime_bridge::register_jit_narrow_fields(&lir_module.narrow_fields);
        for class in lir_module.class_names.iter() {
            let mut fields = Vec::new();
            let mut next = Some(class);
            // A class that extends itself is an error found elsewhere.
            for _ in 0..=lir_module.class_names.len() {
                let Some(name) = next else { break };
                fields.extend(
                    lir_module
                        .float_fields
                        .get(name)
                        .into_iter()
                        .flatten()
                        .cloned(),
                );
                next = lir_module.class_parents.get(name);
            }
            super::runtime_bridge::register_jit_float_fields(class.clone(), fields);
        }
        for (name, fields) in &lir_module.float_fields {
            if !lir_module.class_names.contains(name) {
                super::runtime_bridge::register_jit_float_fields(name.clone(), fields.clone());
            }
        }

        // Register compiled functions with runtime bridge
        for (name, entry) in word_entries {
            let code = self.module.get_finalized_function(self.functions[&name]);
            let function = super::runtime_bridge::JitFunction {
                code: code as usize,
                words: self.module.get_finalized_function(entry) as usize,
            };
            super::runtime_bridge::register_jit_function(name, function);
        }

        // Create execution context
        let context = NativeJitContext::new(self.functions.clone(), &self.module);

        // eprintln!("[Native JIT] Compilation complete");
        Ok(context)
    }

    /// The runtime calls a function that it finds by name through an entry of
    /// the type `WordEntry`, which gives the function its arguments in the
    /// registers and with the types that it expects.
    fn define_word_entry(
        &mut self,
        func: &LirFunction,
    ) -> Result<cranelift_module::FuncId, String> {
        use crate::backends::common::lir::LirType;
        let target = self.functions[&func.name];
        let mut sig = self.module.make_signature();
        sig.params = vec![AbiParam::new(types::I64); 2];
        sig.returns = vec![AbiParam::new(types::I64)];
        let entry = self
            .module
            .declare_anonymous_function(&sig)
            .map_err(|e| format!("Failed to declare the entry of {}: {e}", func.name))?;
        self.ctx.func.clear();
        self.ctx.func.signature = sig;
        self.ctx.func.name = cranelift_codegen::ir::UserFuncName::user(0, entry.as_u32());
        let mut builder = FunctionBuilder::new(&mut self.ctx.func, &mut self.builder_ctx);
        let block = builder.create_block();
        builder.append_block_params_for_function_params(block);
        builder.switch_to_block(block);
        let [words, count] = builder.block_params(block)[..] else {
            unreachable!("the entry has two parameters");
        };
        let mut args = Vec::with_capacity(func.params.len());
        for (at, (_, ty)) in func.params.iter().enumerate() {
            let given = builder.create_block();
            let missing = builder.create_block();
            let next = builder.create_block();
            let word = builder.append_block_param(next, types::I64);
            let at = at as i64;
            let is_given = builder
                .ins()
                .icmp_imm(IntCC::UnsignedGreaterThan, count, at);
            builder.ins().brif(is_given, given, &[], missing, &[]);
            builder.switch_to_block(given);
            let argument = builder
                .ins()
                .load(types::I64, MemFlags::new(), words, at as i32 * 8);
            builder.ins().jump(next, &[argument.into()]);
            builder.switch_to_block(missing);
            let nothing = if matches!(ty, LirType::Void | LirType::Ptr) {
                Self::call_wrap_null(&mut builder, &mut self.module)?
            } else {
                builder.ins().iconst(types::I64, 0)
            };
            builder.ins().jump(next, &[nothing.into()]);
            builder.switch_to_block(next);
            let module = &mut self.module;
            args.push(match ty {
                LirType::F64 | LirType::F32 => {
                    let number = Self::call_runtime_fn_1_ret_f64(
                        &mut builder,
                        module,
                        "jit_unwrap_f64",
                        word,
                    )?;
                    if *ty == LirType::F32 {
                        builder.ins().fdemote(types::F32, number)
                    } else {
                        number
                    }
                }
                LirType::Bool => {
                    Self::call_runtime_fn_1(&mut builder, module, "jit_is_truthy", word)?
                }
                LirType::Void => {
                    Self::call_runtime_fn_1(&mut builder, module, "jit_box_untyped_word", word)?
                }
                LirType::Ptr => word,
                _ => Self::call_runtime_fn_1(&mut builder, module, "jit_unwrap_if_int", word)?,
            });
        }
        let callee = self.module.declare_func_in_func(target, builder.func);
        let call = builder.ins().call(callee, &args);
        let result = builder.inst_results(call).first().copied();
        let result = match (result, func.ret_type) {
            (None, _) => Self::call_wrap_null(&mut builder, &mut self.module)?,
            // Every float is returned as an `f64`.
            (Some(number), LirType::F64 | LirType::F32) => {
                Self::call_wrap_f64(&mut builder, &mut self.module, number)?
            }
            (Some(value), LirType::Bool) => {
                Self::call_wrap_bool(&mut builder, &mut self.module, value)?
            }
            (Some(word), _) => word,
        };
        builder.ins().return_(&[result]);
        builder.seal_all_blocks();
        builder.finalize();
        self.module
            .define_function(entry, &mut self.ctx)
            .map_err(|e| format!("Failed to define the entry of {}: {e}", func.name))?;
        self.module.clear_context(&mut self.ctx);
        Ok(entry)
    }

    /// Collect all strings from the LIR module and declare them as data objects
    fn collect_strings(&mut self, lir_module: &LirModule) -> Result<(), String> {
        // Extract string pool from LIR module and deduplicate in O(N).
        self.string_pool = lir_module.string_pool.clone();
        let mut seen_strings: rustc_hash::FxHashSet<String> =
            self.string_pool.iter().cloned().collect();

        // Ensure all ConstString literals are present in the pool
        // (Some LIR producers may not populate string_pool.)
        for func in &lir_module.functions {
            for block in &func.blocks {
                for inst in &block.instructions {
                    if let LirInst::ConstString(_, s) = inst {
                        if seen_strings.insert(s.clone()) {
                            self.string_pool.push(s.clone());
                        }
                    }
                }
            }
        }

        // Declare each string as a data object
        for (index, string) in self.string_pool.iter().enumerate() {
            let data_name = format!("__string_{}", index);

            // Create data description for the string
            let mut data_desc = DataDescription::new();
            let mut string_bytes = string.as_bytes().to_vec();
            string_bytes.push(0); // Null terminator for C compatibility
            data_desc.define(string_bytes.into_boxed_slice());
            data_desc.set_align(1); // Byte alignment for strings

            // Declare the data in the module
            let data_id = self
                .module
                .declare_data(&data_name, Linkage::Local, true, false)
                .map_err(|e| format!("Failed to declare string data: {}", e))?;

            // Define the data content
            self.module
                .define_data(data_id, &data_desc)
                .map_err(|e| format!("Failed to define string data: {}", e))?;

            // Store the data ID for later reference
            self.string_data.insert(index, data_id);
        }

        Ok(())
    }

    /// Fixed width recorded while lowering, if `typeof` must not infer it again
    /// from the numeric value. Untyped integers keep their inferred width too.
    fn declared_scalar_type_name(func: &LirFunction, id: ValueId) -> Option<&'static str> {
        match func.static_types.get(&id)? {
            crate::backends::common::lir::LirType::U8 => Some("u8"),
            crate::backends::common::lir::LirType::U16 => Some("u16"),
            crate::backends::common::lir::LirType::U32 => Some("u32"),
            crate::backends::common::lir::LirType::U64 => Some("u64"),
            crate::backends::common::lir::LirType::U128 => Some("u128"),
            crate::backends::common::lir::LirType::I8 => Some("i8"),
            crate::backends::common::lir::LirType::I16 => Some("i16"),
            crate::backends::common::lir::LirType::I32 => Some("i32"),
            crate::backends::common::lir::LirType::I64 => Some("i64"),
            crate::backends::common::lir::LirType::I128 => Some("i128"),
            crate::backends::common::lir::LirType::F32 => Some("f32"),
            crate::backends::common::lir::LirType::Bool => Some("boolean"),
            _ => None,
        }
    }

    fn declared_scalar_size(func: &LirFunction, id: ValueId) -> Option<i64> {
        match func.static_types.get(&id)? {
            crate::backends::common::lir::LirType::U8
            | crate::backends::common::lir::LirType::I8
            | crate::backends::common::lir::LirType::Bool => Some(1),
            crate::backends::common::lir::LirType::U16
            | crate::backends::common::lir::LirType::I16 => Some(2),
            crate::backends::common::lir::LirType::U32
            | crate::backends::common::lir::LirType::I32
            | crate::backends::common::lir::LirType::F32 => Some(4),
            crate::backends::common::lir::LirType::U64
            | crate::backends::common::lir::LirType::I64 => Some(8),
            crate::backends::common::lir::LirType::U128
            | crate::backends::common::lir::LirType::I128 => Some(16),
            _ => None,
        }
    }

    #[allow(unused)]
    fn get_or_create_string_ptr(
        module: &mut JITModule,
        format_strings: &mut HashMap<String, cranelift_module::DataId>,
        builder: &mut FunctionBuilder,
        s: &str,
    ) -> Result<Value, String> {
        let data_id = if let Some(&id) = format_strings.get(s) {
            id
        } else {
            let mut data_desc = DataDescription::new();
            let mut bytes = s.as_bytes().to_vec();
            bytes.push(0);
            data_desc.define(bytes.into_boxed_slice());
            data_desc.set_align(1);

            let data_name = format!("__jit_str_{}", format_strings.len());
            let id = module
                .declare_data(&data_name, Linkage::Local, true, false)
                .map_err(|e| format!("Failed to declare string data: {}", e))?;
            module
                .define_data(id, &data_desc)
                .map_err(|e| format!("Failed to define string data: {}", e))?;

            format_strings.insert(s.to_string(), id);
            id
        };

        let gv = module.declare_data_in_func(data_id, builder.func);
        Ok(builder.ins().global_value(types::I64, gv))
    }

    /// Collect and declare all globals from the LIR module
    fn collect_globals(&mut self, lir_module: &LirModule) -> Result<(), String> {
        self.global_types = lir_module
            .globals
            .iter()
            .map(|(k, v)| (k.clone(), *v))
            .collect();

        // Variables that only the top level uses are locals of it.
        let mut shared: HashSet<&str> = HashSet::new();
        for func in &lir_module.functions {
            let is_top_level = func.name == TOP_LEVEL;
            for inst in func.blocks.iter().flat_map(|b| &b.instructions) {
                match inst {
                    LirInst::LoadVar(_, name) | LirInst::StoreVar(name, _) if !is_top_level => {
                        shared.insert(name);
                    }
                    LirInst::ConstFunc(_, _, captured, _) => {
                        shared.extend(captured.iter().map(String::as_str));
                    }
                    _ => {}
                }
            }
        }

        for (name, ty) in &lir_module.globals {
            if !shared.contains(name.as_str()) {
                continue;
            }
            let data_name = format!("__global_{}", name);
            let size = Self::global_type_size(*ty).max(8);
            let mut data_desc = DataDescription::new();
            let init_bytes = vec![0u8; size.max(1)];
            data_desc.define(init_bytes.into_boxed_slice());
            data_desc.set_align(8);

            let data_id = self
                .module
                .declare_data(&data_name, Linkage::Local, true, false)
                .map_err(|e| format!("Failed to declare global data {}: {}", name, e))?;

            self.module
                .define_data(data_id, &data_desc)
                .map_err(|e| format!("Failed to define global data {}: {}", name, e))?;

            self.global_vars.insert(name.clone(), data_id);
        }

        // Declare and initialize globals pre-bound from imported modules so the
        // compiled `main` can reference them natively. Each is stored as a
        // `RuntimeValue` handle (u64) produced by `store_value`, so that the
        // compiled code can pass it directly to runtime builtins such as
        // `jit_get_field` / `jit_call_method` instead of a raw `ast::Value`
        // pointer (which those builtins cannot interpret).
        for (name, value) in &self.prebound_globals {
            if self.global_vars.contains_key(name) {
                continue;
            }
            let data_name = format!("__global_{}", name);
            let mut data_desc = DataDescription::new();
            let handle = super::runtime_bridge::store_prebound_value(value);
            data_desc.define(handle.to_le_bytes().to_vec().into_boxed_slice());
            data_desc.set_align(8);

            let data_id = self
                .module
                .declare_data(&data_name, Linkage::Local, true, false)
                .map_err(|e| format!("Failed to declare imported global data {}: {}", name, e))?;

            self.module
                .define_data(data_id, &data_desc)
                .map_err(|e| format!("Failed to define imported global data {}: {}", name, e))?;

            self.global_vars.insert(name.clone(), data_id);
        }

        Ok(())
    }

    /// Declare a function signature
    fn declare_function(&mut self, func: &LirFunction) -> Result<(), String> {
        // Create function signature
        let mut sig = self.module.make_signature();

        // Add parameters using their LIR ABI types
        for (_, param_type) in &func.params {
            let abi_ty = match param_type {
                crate::backends::common::lir::LirType::F64 => types::F64,
                crate::backends::common::lir::LirType::F32 => types::F32,
                _ => types::I64,
            };
            sig.params.push(AbiParam::new(abi_ty));
        }

        // Add return type based on LIR type
        // Note: We always add a return type even if LIR says Void,
        // to handle cases where LIR has Return(Some(val)) with Void return type
        match func.ret_type {
            crate::backends::common::lir::LirType::Void => {
                // Check if function actually returns a value by looking at instructions
                let has_value_return = func.blocks.iter().any(|block| {
                    block
                        .instructions
                        .iter()
                        .any(|inst| matches!(inst, LirInst::Return(Some(_))))
                });

                if has_value_return {
                    // LIR says void but returns value - add i64 return type
                    sig.returns.push(AbiParam::new(types::I64));
                }
                // else: truly void, no return value
            }
            crate::backends::common::lir::LirType::I64
            | crate::backends::common::lir::LirType::I32
            | crate::backends::common::lir::LirType::U64
            | crate::backends::common::lir::LirType::U32
            | crate::backends::common::lir::LirType::U8
            | crate::backends::common::lir::LirType::I8 => {
                sig.returns.push(AbiParam::new(types::I64));
            }
            crate::backends::common::lir::LirType::F64
            | crate::backends::common::lir::LirType::F32 => {
                sig.returns.push(AbiParam::new(types::F64));
            }
            crate::backends::common::lir::LirType::Bool => {
                sig.returns.push(AbiParam::new(types::I8));
            }
            _ => {
                sig.returns.push(AbiParam::new(types::I64));
            }
        }

        // Declare the function
        let linkage = if func.is_exported || func.name == "main" {
            Linkage::Export
        } else {
            Linkage::Local
        };

        let func_id = self
            .module
            .declare_function(&func.name, linkage, &sig)
            .map_err(|e| format!("Failed to declare function {}: {}", func.name, e))?;

        self.functions.insert(func.name.clone(), func_id);

        Ok(())
    }

    /// Compile a single function
    fn compile_function(&mut self, func: &LirFunction) -> Result<(), String> {
        let func_id = *self
            .functions
            .get(&func.name)
            .ok_or_else(|| format!("Function {} not declared", func.name))?;

        let mut mixed = MixedValues::default();
        loop {
            // Clear the context for a new function
            self.ctx.func.clear();

            // Get the function signature
            self.ctx.func.signature = self
                .module
                .declarations()
                .get_function_decl(func_id)
                .signature
                .clone();

            // Set function name for debugging
            self.ctx.func.name = cranelift_codegen::ir::UserFuncName::user(0, func_id.as_u32());

            // Borrow module-level maps directly without cloning per function.
            let functions_ref = &self.functions;
            let string_data = &self.string_data;
            let string_pool = &self.string_pool;
            let global_vars = &self.global_vars;
            let global_types = &self.global_types;
            let function_return_types = &self.function_return_types;
            let function_param_types = &self.function_param_types;
            let int_return_functions = &self.int_return_functions;
            let module = &mut self.module;
            let format_strings = &mut self.format_strings;

            // Compile the function body
            let found_mixed = {
                let mut builder = FunctionBuilder::new(&mut self.ctx.func, &mut self.builder_ctx);

                // Track value mappings (LIR ValueId -> Cranelift Value)
                let total_insts: usize = func.blocks.iter().map(|b| b.instructions.len()).sum();
                let mut value_map: HashMap<ValueId, Value> = HashMap::with_capacity(total_insts);
                let mut value_types: HashMap<ValueId, AotValueType> =
                    HashMap::with_capacity(total_insts);
                let mut const_strings: HashMap<ValueId, String> = HashMap::new();
                let mut const_bools: HashMap<ValueId, bool> = HashMap::new();
                let mut const_nulls: HashSet<ValueId> = HashSet::new();
                let mut object_properties: HashMap<
                    ValueId,
                    HashMap<String, (ValueId, AotValueType)>,
                > = HashMap::new();
                let mut var_object_properties: HashMap<
                    String,
                    HashMap<String, (ValueId, AotValueType)>,
                > = HashMap::new();

                // Track variable namespace (variable name -> Cranelift Value)
                // This is separate from value_map and handles LoadVar/StoreVar
                let mut var_namespace: HashMap<String, Value> = HashMap::new();
                // Track variable types separately (var_name -> AotValueType)
                let mut var_types: HashMap<String, AotValueType> = HashMap::new();
                let mut var_nulls: HashSet<String> = HashSet::new();

                // Track block mappings (LIR BlockId -> Cranelift Block)
                let mut block_map: HashMap<BlockId, Block> =
                    HashMap::with_capacity(func.blocks.len());

                // Create Cranelift blocks for all LIR blocks
                for lir_block in &func.blocks {
                    let block = builder.create_block();
                    block_map.insert(lir_block.id, block);
                }

                // Declare Cranelift Variable for each local / global variable name to support SSA variable resolution
                let mut cranelift_vars: HashMap<String, (Variable, Variable)> =
                    HashMap::with_capacity(func.var_map.len() + func.params.len());

                // Collect all local variable names. Parameters and function-local
                // declarations shadow module globals with the same name.
                let mut all_var_names = HashSet::new();
                for param in &func.params {
                    all_var_names.insert(param.0.clone());
                }
                let is_top_level_wrapper = func.name == TOP_LEVEL;
                for (var_name, _) in &func.var_map {
                    if !is_top_level_wrapper || !global_vars.contains_key(var_name) {
                        all_var_names.insert(var_name.clone());
                    }
                }
                for block in &func.blocks {
                    for inst in &block.instructions {
                        match inst {
                            LirInst::LoadVar(_, name) | LirInst::StoreVar(name, _) => {
                                if !global_vars.contains_key(name) {
                                    all_var_names.insert(name.clone());
                                }
                            }
                            _ => {}
                        }
                    }
                }

                // Declare them in Cranelift JIT builder (0.123: declare_var returns Variable).
                for name in all_var_names {
                    let var_i64 = builder.declare_var(types::I64);
                    let var_f64 = builder.declare_var(types::F64);
                    cranelift_vars.insert(name, (var_i64, var_f64));
                }

                // Declare Cranelift Variable for each LIR Phi node destination value
                let mut phi_vars: HashMap<ValueId, (Variable, Variable)> = HashMap::new();
                for block in &func.blocks {
                    for inst in &block.instructions {
                        if let LirInst::Phi(dst, _) = inst {
                            let var_i64 = builder.declare_var(types::I64);
                            let var_f64 = builder.declare_var(types::F64);
                            phi_vars.insert(*dst, (var_i64, var_f64));
                        }
                    }
                }

                // Process the entry block
                let entry_block = *block_map
                    .get(&func.entry_block)
                    .ok_or_else(|| "Entry block not found".to_string())?;

                builder.append_block_params_for_function_params(entry_block);
                builder.switch_to_block(entry_block);

                let mut param_types: HashMap<String, AotValueType> = HashMap::new();
                // Map function parameters to LIR values based on var_map and define their Cranelift variables
                for (i, (param_name, param_type)) in func.params.iter().enumerate() {
                    let param_value = builder.block_params(entry_block)[i];
                    // Determine AotValueType from LirType
                    let aot_type = match param_type {
                        crate::backends::common::lir::LirType::I8 => AotValueType::I8,
                        crate::backends::common::lir::LirType::I16 => AotValueType::I16,
                        crate::backends::common::lir::LirType::I32 => AotValueType::I32,
                        crate::backends::common::lir::LirType::I64 => AotValueType::Int,
                        crate::backends::common::lir::LirType::U8 => AotValueType::U8,
                        crate::backends::common::lir::LirType::U16 => AotValueType::U16,
                        crate::backends::common::lir::LirType::U32 => AotValueType::U32,
                        crate::backends::common::lir::LirType::U64 => AotValueType::U64,
                        crate::backends::common::lir::LirType::F32 => AotValueType::F32,
                        crate::backends::common::lir::LirType::F64 => AotValueType::F64,
                        crate::backends::common::lir::LirType::Bool => AotValueType::Bool,
                        crate::backends::common::lir::LirType::Ptr => AotValueType::Handle, // Ptr params are objects/strings/pointers
                        // Untyped parameters receive a handle so the declared
                        // width of the argument survives `typeof` and `sizeof`.
                        crate::backends::common::lir::LirType::Void => AotValueType::Handle,
                        _ => AotValueType::Int,
                    };
                    // A caller that does not know the function passes a boolean as
                    // a handle.
                    let param_value = if aot_type == AotValueType::Bool {
                        Self::untyped_word_is_truthy(&mut builder, module, param_value)?
                    } else {
                        param_value
                    };
                    // Store in value_map using the variable's mapped value ID from var_map
                    if let Some(value_id) = func.get_var(param_name) {
                        value_map.insert(value_id, param_value);
                        value_types.insert(value_id, aot_type.clone());
                    }
                    // Also store in var_namespace for LoadVar/StoreVar
                    var_namespace.insert(param_name.clone(), param_value);
                    var_types.insert(param_name.clone(), aot_type.clone());
                    param_types.insert(param_name.clone(), aot_type.clone());
                    let (param_value, aot_type) = if mixed.vars.contains(param_name) {
                        let boxed =
                            Self::box_mixed(&mut builder, module, param_value, Some(&aot_type))?;
                        var_types.insert(param_name.clone(), AotValueType::Handle);
                        (boxed, AotValueType::Handle)
                    } else {
                        (param_value, aot_type)
                    };

                    // Define initial variable value in Cranelift variables
                    if let Some(&(v_i64, v_f64)) = cranelift_vars.get(param_name) {
                        if matches!(aot_type, AotValueType::F64 | AotValueType::F32) {
                            let f64_val = Self::to_f64(&mut builder, param_value);
                            builder.def_var(v_f64, f64_val);
                        } else {
                            let i64_val = Self::to_i64_unsigned(&mut builder, param_value);
                            builder.def_var(v_i64, i64_val);
                        }
                    }

                    // Constructors and methods name the receiver parameter `this` in LIR,
                    // while class bodies often access it via `self`. Alias `self` to `this`
                    // when `self` is not a separate explicit parameter.
                    if param_name == "this" && !func.params.iter().any(|(n, _)| n == "self") {
                        var_namespace.insert("self".to_string(), param_value);
                        var_types.insert("self".to_string(), aot_type.clone());
                        if let Some(&(v_i64, v_f64)) = cranelift_vars.get("self") {
                            if matches!(aot_type, AotValueType::F64 | AotValueType::F32) {
                                let f64_val = Self::to_f64(&mut builder, param_value);
                                builder.def_var(v_f64, f64_val);
                            } else {
                                let i64_val = Self::to_i64_unsigned(&mut builder, param_value);
                                builder.def_var(v_i64, i64_val);
                            }
                        }
                    }
                }

                // Compile all blocks
                for lir_block in &func.blocks {
                    let block = *block_map
                        .get(&lir_block.id)
                        .ok_or_else(|| format!("Block {} not found", lir_block.id))?;

                    // Skip entry block as it's already switched
                    if lir_block.id != func.entry_block {
                        builder.switch_to_block(block);
                    }

                    // Track if we've seen a terminator
                    let mut seen_terminator = false;

                    // Compile instructions in this block
                    for inst in &lir_block.instructions {
                        // Skip instructions after a terminator
                        if seen_terminator {
                            continue;
                        }

                        Self::compile_instruction_static(
                            &mut builder,
                            &mut value_map,
                            &mut value_types,
                            &mut const_strings,
                            &mut const_bools,
                            &mut const_nulls,
                            &mut object_properties,
                            &mut var_object_properties,
                            &mut var_namespace,
                            &mut var_types,
                            &mut var_nulls,
                            &cranelift_vars,
                            &phi_vars,
                            lir_block.id,
                            &block_map,
                            func,
                            inst,
                            &functions_ref,
                            string_data,
                            string_pool,
                            global_vars,
                            global_types,
                            module,
                            format_strings,
                            function_return_types,
                            function_param_types,
                            int_return_functions,
                            &mixed,
                        )?;

                        // Check if this was a terminator instruction
                        if matches!(
                            inst,
                            LirInst::Return(_)
                                | LirInst::Jump(_)
                                | LirInst::JumpIf(_, _, _)
                                | LirInst::TailCall(_, _)
                        ) {
                            seen_terminator = true;
                        }
                    }

                    // Ensure block has a terminator - add default return if missing
                    if !seen_terminator {
                        if let Some(ret_param) = builder.func.signature.returns.get(0) {
                            let ty = ret_param.value_type;
                            let zero = if ty == types::F64 {
                                builder.ins().f64const(0.0)
                            } else if ty == types::F32 {
                                builder.ins().f32const(0.0)
                            } else {
                                builder.ins().iconst(ty, 0)
                            };
                            builder.ins().return_(&[zero]);
                        } else {
                            // Void function - add empty return
                            builder.ins().return_(&[]);
                        }
                    }
                }

                // Seal all blocks after compilation
                for lir_block in &func.blocks {
                    let block = *block_map.get(&lir_block.id).unwrap();
                    builder.seal_block(block);
                }

                builder.finalize();
                mixed.extend(
                    func,
                    &cranelift_vars,
                    &param_types,
                    &value_types,
                    &const_nulls,
                )
            };
            if !found_mixed {
                break;
            }
            // Types changed for some variables, so compile the body again.
        }

        super::loop_opt::optimize(&mut self.ctx.func);

        // Define the function in the JIT module
        let define_result = self.module.define_function(func_id, &mut self.ctx);

        if let Err(e) = define_result {
            // Print the function for debugging
            if cfg!(debug_assertions) {
                eprintln!("Failed to compile function {}. Cranelift IR:", func.name);
                eprintln!("{}", self.ctx.func);
                eprintln!("Cranelift define_function error (debug): {:?}", e);
            }
            return Err(format!(
                "Failed to define function {}: {} | {:?}",
                func.name, e, e
            ));
        }

        // Clear the context
        self.module.clear_context(&mut self.ctx);

        Ok(())
    }

    /// Compile a single LIR instruction (static to avoid borrow issues)
    fn compile_instruction_static(
        builder: &mut FunctionBuilder,
        value_map: &mut HashMap<ValueId, Value>,
        value_types: &mut HashMap<ValueId, AotValueType>,
        const_strings: &mut HashMap<ValueId, String>,
        const_bools: &mut HashMap<ValueId, bool>,
        const_nulls: &mut HashSet<ValueId>,
        object_properties: &mut HashMap<ValueId, HashMap<String, (ValueId, AotValueType)>>,
        var_object_properties: &mut HashMap<String, HashMap<String, (ValueId, AotValueType)>>,
        var_namespace: &mut HashMap<String, Value>,
        var_types: &mut HashMap<String, AotValueType>,
        var_nulls: &mut HashSet<String>,
        cranelift_vars: &HashMap<String, (Variable, Variable)>,
        phi_vars: &HashMap<ValueId, (Variable, Variable)>,
        current_block_id: BlockId,
        block_map: &HashMap<BlockId, Block>,
        func: &LirFunction,
        inst: &LirInst,
        functions: &HashMap<String, cranelift_module::FuncId>,
        _string_data: &HashMap<usize, cranelift_module::DataId>,
        _string_pool: &Vec<String>,
        global_vars: &HashMap<String, cranelift_module::DataId>,
        global_types: &HashMap<String, crate::backends::common::lir::LirType>,
        module: &mut JITModule,
        format_strings: &mut HashMap<String, cranelift_module::DataId>,
        function_return_types: &HashMap<
            String,
            (crate::backends::common::lir::LirType, Option<Vec<usize>>),
        >,
        function_param_types: &HashMap<String, Vec<crate::backends::common::lir::LirType>>,
        int_return_functions: &std::collections::HashSet<String>,
        mixed: &MixedValues,
    ) -> Result<(), String> {
        // Managed runtime handles must be unwrapped into raw machine values
        // before the shared AOT arithmetic/comparison lowering runs: that
        // lowering operates on raw numbers and would otherwise consume raw
        // handle bits (silent wrong-code). Non-numeric handles raise a
        // pending exception that the next `__has_exception` check traps.
        // Dispatch arbitrary-precision BigInt arithmetic/comparison before
        // handle unwrapping so BigInt handles are never truncated to i64.
        if Self::try_lower_bigint_instruction(builder, module, value_map, value_types, inst)? {
            return Ok(());
        }

        // The unwrapped words exist only in this block, so other blocks must
        // keep seeing the handles.
        let handles = Self::unwrap_handle_operands(builder, module, value_map, value_types, inst)?;

        let result = Self::compile_unwrapped_instruction(
            builder,
            value_map,
            value_types,
            const_strings,
            const_bools,
            const_nulls,
            object_properties,
            var_object_properties,
            var_namespace,
            var_types,
            var_nulls,
            cranelift_vars,
            phi_vars,
            current_block_id,
            block_map,
            func,
            inst,
            functions,
            _string_data,
            _string_pool,
            global_vars,
            global_types,
            module,
            format_strings,
            function_return_types,
            function_param_types,
            int_return_functions,
            mixed,
        );
        for (id, handle, ty) in handles {
            value_map.insert(id, handle);
            value_types.insert(id, ty);
        }
        result
    }

    /// Compile an instruction whose numeric operands are raw machine values.
    fn compile_unwrapped_instruction(
        builder: &mut FunctionBuilder,
        value_map: &mut HashMap<ValueId, Value>,
        value_types: &mut HashMap<ValueId, AotValueType>,
        const_strings: &mut HashMap<ValueId, String>,
        const_bools: &mut HashMap<ValueId, bool>,
        const_nulls: &mut HashSet<ValueId>,
        object_properties: &mut HashMap<ValueId, HashMap<String, (ValueId, AotValueType)>>,
        var_object_properties: &mut HashMap<String, HashMap<String, (ValueId, AotValueType)>>,
        var_namespace: &mut HashMap<String, Value>,
        var_types: &mut HashMap<String, AotValueType>,
        var_nulls: &mut HashSet<String>,
        cranelift_vars: &HashMap<String, (Variable, Variable)>,
        phi_vars: &HashMap<ValueId, (Variable, Variable)>,
        current_block_id: BlockId,
        block_map: &HashMap<BlockId, Block>,
        func: &LirFunction,
        inst: &LirInst,
        functions: &HashMap<String, cranelift_module::FuncId>,
        _string_data: &HashMap<usize, cranelift_module::DataId>,
        _string_pool: &Vec<String>,
        global_vars: &HashMap<String, cranelift_module::DataId>,
        global_types: &HashMap<String, crate::backends::common::lir::LirType>,
        module: &mut JITModule,
        format_strings: &mut HashMap<String, cranelift_module::DataId>,
        function_return_types: &HashMap<
            String,
            (crate::backends::common::lir::LirType, Option<Vec<usize>>),
        >,
        function_param_types: &HashMap<String, Vec<crate::backends::common::lir::LirType>>,
        int_return_functions: &std::collections::HashSet<String>,
        mixed: &MixedValues,
    ) -> Result<(), String> {
        // Try arithmetic instructions
        if let LirInst::Not(dst, src) = inst {
            let value = value_map
                .get(src)
                .copied()
                .ok_or_else(|| format!("Value {src} not found"))?;
            let truth = Self::truth_of(builder, module, value, value_types.get(src).cloned())?;
            let result = builder.ins().icmp_imm(IntCC::Equal, truth, 0);
            value_map.insert(*dst, result);
            value_types.insert(*dst, AotValueType::Bool);
            return Ok(());
        }

        if arithmetic::lower_arithmetic_instruction(builder, value_map, value_types, inst)? {
            return Ok(());
        }

        // Try comparison instructions (doesn't need value_types)
        // Special case: optimize/handle string equality using runtime bridge (Handle/Ptr vs Handle/Ptr)
        if let LirInst::CmpEqI64(dst, a, b) | LirInst::CmpNeI64(dst, a, b) = inst {
            let type_a = value_types.get(a).cloned().unwrap_or(AotValueType::Unknown);
            let type_b = value_types.get(b).cloned().unwrap_or(AotValueType::Unknown);

            let is_str_type = |t: &AotValueType| {
                matches!(
                    t,
                    AotValueType::String | AotValueType::Ptr | AotValueType::Handle
                )
            };

            if is_str_type(&type_a) || is_str_type(&type_b) {
                // A runtime handle compared against a raw scalar must be
                // compared by value: wrap the scalar so both sides are
                // runtime values with the same equality semantics as the
                // interpreter (numeric-width aware, null, bool).
                let a_handle = matches!(&type_a, AotValueType::Handle);
                let b_handle = matches!(&type_b, AotValueType::Handle);
                let other = if a_handle && !b_handle {
                    Some((b, type_b.clone(), false))
                } else if b_handle && !a_handle {
                    Some((a, type_a.clone(), true))
                } else {
                    None
                };
                let value_eq_operands = if a_handle && b_handle {
                    match (value_map.get(a), value_map.get(b)) {
                        (Some(&va), Some(&vb)) => Some((va, vb)),
                        _ => None,
                    }
                } else if let Some((other_id, other_ty, other_is_a)) = other {
                    let handle_id = if other_is_a { b } else { a };
                    match (value_map.get(handle_id), value_map.get(other_id)) {
                        (Some(&vh), Some(&vo)) => {
                            let wrapped = if const_nulls.contains(handle_id)
                                && builder.func.dfg.value_type(vo).is_int()
                            {
                                // Untyped parameters use the integer ABI but may
                                // carry a tagged null. Boxing those bits as an
                                // integer would hide null from value equality.
                                Some(Self::to_i64_signed(builder, vo))
                            } else if const_nulls.contains(other_id) {
                                Some(Self::call_wrap_null(builder, module)?)
                            } else {
                                match other_ty {
                                    AotValueType::F64 | AotValueType::Float => {
                                        Some(Self::call_wrap_f64(builder, module, vo)?)
                                    }
                                    AotValueType::F32 => {
                                        Some(Self::call_wrap_f32(builder, module, vo)?)
                                    }
                                    AotValueType::Bool => {
                                        Some(Self::call_wrap_bool(builder, module, vo)?)
                                    }
                                    AotValueType::Char => Some(Self::call_runtime_fn_1(
                                        builder,
                                        module,
                                        "jit_wrap_char",
                                        vo,
                                    )?),
                                    AotValueType::Int
                                    | AotValueType::I8
                                    | AotValueType::I16
                                    | AotValueType::I32
                                    | AotValueType::I64
                                    | AotValueType::U8
                                    | AotValueType::U16
                                    | AotValueType::U32
                                    | AotValueType::U64 => {
                                        if builder.func.dfg.value_type(vo).is_float() {
                                            Some(Self::call_wrap_f64(builder, module, vo)?)
                                        } else {
                                            Some(Self::call_wrap_i64(builder, module, vo)?)
                                        }
                                    }
                                    _ => None,
                                }
                            };
                            wrapped.map(|w| if other_is_a { (w, vh) } else { (vh, w) })
                        }
                        _ => None,
                    }
                } else {
                    None
                };
                if let Some((va, vb)) = value_eq_operands {
                    let res = Self::call_runtime_fn_2(builder, module, "jit_value_eq", va, vb)?;
                    let final_res = if matches!(inst, LirInst::CmpEqI64(_, _, _)) {
                        builder.ins().icmp_imm(IntCC::NotEqual, res, 0)
                    } else {
                        builder.ins().icmp_imm(IntCC::Equal, res, 0)
                    };
                    value_map.insert(*dst, final_res);
                    value_types.insert(*dst, AotValueType::Bool);
                    return Ok(());
                }
                if let (Some(&va), Some(&vb)) = (value_map.get(a), value_map.get(b)) {
                    let res = Self::call_runtime_fn_2(builder, module, "jit_str_eq", va, vb)?;
                    let final_res = if matches!(inst, LirInst::CmpEqI64(_, _, _)) {
                        // Eq: returns 1 if eq, 0 if ne. Convert to bool (b1) by checking != 0
                        builder.ins().icmp_imm(IntCC::NotEqual, res, 0)
                    } else {
                        // Ne: returns 1 if eq, 0 if ne. Result is true if ne (res == 0)
                        builder.ins().icmp_imm(IntCC::Equal, res, 0)
                    };
                    value_map.insert(*dst, final_res);
                    value_types.insert(*dst, AotValueType::Bool);
                    return Ok(());
                }
            }
        }

        if comparisons::lower_comparison_instruction(module, builder, value_map, value_types, inst)?
        {
            return Ok(());
        }

        // Try conversion instructions
        if conversions::lower_conversion_instruction(builder, value_map, inst)? {
            match inst {
                LirInst::I64ToF64(dst, _) => {
                    value_types.insert(*dst, AotValueType::F64);
                }
                LirInst::FloatToInt(dst, _, ty) => {
                    value_types.insert(*dst, conversions::integer_result(*ty)?);
                }
                LirInst::F64ToI64(dst, _) => {
                    value_types.insert(*dst, AotValueType::I64);
                }
                _ => {}
            }
            return Ok(());
        }

        // Handle basic constant instructions manually for now
        match inst {
            LirInst::ConstI64(dst, val) => {
                let v = builder.ins().iconst(types::I64, *val);
                value_map.insert(*dst, v);
                // Untyped integer literals must stay width-64 (`Int`). Shrinking
                // to U8/U16 made `1 << 8` hit `trap_shift_overflow` (SIGILL) and
                // broke language-dynamic shift/bitwise semantics vs the interpreter.
                value_types.insert(*dst, AotValueType::Int);
                return Ok(());
            }
            LirInst::ConstI32(dst, val) => {
                let v = builder.ins().iconst(types::I64, *val as i64);
                value_map.insert(*dst, v);
                value_types.insert(*dst, AotValueType::I32);
                return Ok(());
            }
            LirInst::ConstI16(dst, val) => {
                let v = builder.ins().iconst(types::I64, *val as i64);
                value_map.insert(*dst, v);
                value_types.insert(*dst, AotValueType::I16);
                return Ok(());
            }
            LirInst::ConstI8(dst, val) => {
                let v = builder.ins().iconst(types::I64, *val as i64);
                value_map.insert(*dst, v);
                value_types.insert(*dst, AotValueType::I8);
                return Ok(());
            }
            LirInst::ConstU64(dst, val) => {
                let v = builder.ins().iconst(types::I64, *val as i64);
                value_map.insert(*dst, v);
                value_types.insert(*dst, AotValueType::U64);
                return Ok(());
            }
            LirInst::ConstU32(dst, val) => {
                let v = builder.ins().iconst(types::I64, *val as i64);
                value_map.insert(*dst, v);
                value_types.insert(*dst, AotValueType::U32);
                return Ok(());
            }
            LirInst::ConstU16(dst, val) => {
                let v = builder.ins().iconst(types::I64, *val as i64);
                value_map.insert(*dst, v);
                value_types.insert(*dst, AotValueType::U16);
                return Ok(());
            }
            LirInst::ConstU8(dst, val) => {
                let v = builder.ins().iconst(types::I64, *val as i64);
                value_map.insert(*dst, v);
                value_types.insert(*dst, AotValueType::U8);
                return Ok(());
            }
            LirInst::ConstF64(dst, val) => {
                let v = builder.ins().f64const(*val);
                value_map.insert(*dst, v);
                value_types.insert(*dst, AotValueType::F64);
                return Ok(());
            }
            LirInst::ConstF32(dst, val) => {
                let v = builder.ins().f32const(*val);
                value_map.insert(*dst, v);
                value_types.insert(*dst, AotValueType::F32);
                return Ok(());
            }
            LirInst::ConstBool(dst, val) => {
                let v = builder.ins().iconst(types::I8, if *val { 1 } else { 0 });
                value_map.insert(*dst, v);
                value_types.insert(*dst, AotValueType::Bool);
                const_bools.insert(*dst, *val);
                return Ok(());
            }
            LirInst::ConstNull(dst) => {
                // Real `null` must be a tagged Null handle so print/equality match
                // the interpreter (`return null` → "null", not "0").
                let v = Self::call_runtime_fn_0(builder, module, "jit_wrap_null")?;
                value_map.insert(*dst, v);
                value_types.insert(*dst, AotValueType::Handle);
                const_nulls.insert(*dst);
                return Ok(());
            }
            _ => {}
        }

        // Handle control flow instructions
        match inst {
            LirInst::Return(Some(value_id)) => {
                let ret_val = value_map
                    .get(value_id)
                    .copied()
                    .ok_or_else(|| format!("Return value {} not found", value_id))?;
                if !builder.func.signature.returns.is_empty()
                    && let Some(word) = Self::declared_bigint(
                        builder,
                        module,
                        ret_val,
                        value_types.get(value_id),
                        Some(func.ret_type),
                    )?
                {
                    builder.ins().return_(&[word]);
                } else if let Some(ret_abi) = builder.func.signature.returns.get(0) {
                    let expected_ty = ret_abi.value_type;
                    let actual_ty = builder.func.dfg.value_type(ret_val);
                    let is_scalar = MixedValues::kind(value_types.get(value_id), false)
                        & (MixedValues::INT | MixedValues::BOOL)
                        != 0;
                    // A value without a static type has the type `Int` too.
                    let may_be_handle = matches!(
                        value_types.get(value_id),
                        Some(AotValueType::Handle | AotValueType::Int)
                    ) && actual_ty == types::I64;
                    let final_val = if expected_ty == types::I64
                        && func.ret_type == crate::backends::common::lir::LirType::Ptr
                        && is_scalar
                    {
                        // Callers take the word for a handle.
                        Self::box_mixed(builder, module, ret_val, value_types.get(value_id))?
                    } else if expected_ty == types::I64
                        && matches!(value_types.get(value_id), Some(AotValueType::Handle))
                        && matches!(
                            func.ret_type,
                            crate::backends::common::lir::LirType::I64
                                | crate::backends::common::lir::LirType::I32
                                | crate::backends::common::lir::LirType::I16
                                | crate::backends::common::lir::LirType::I8
                        )
                    {
                        Self::call_runtime_fn_1(builder, module, "jit_unwrap_i64", ret_val)?
                    } else if expected_ty == types::I64
                        && func.ret_type == crate::backends::common::lir::LirType::Ptr
                        && actual_ty.is_float()
                    {
                        if actual_ty == types::F32 {
                            Self::call_wrap_f32(builder, module, ret_val)?
                        } else {
                            Self::call_wrap_f64(builder, module, ret_val)?
                        }
                    } else if expected_ty.is_float() && may_be_handle {
                        // A boxed number: read it, do not convert the handle.
                        let value = Self::call_runtime_fn_1_ret_f64(
                            builder,
                            module,
                            "jit_unwrap_f64",
                            ret_val,
                        )?;
                        if expected_ty == types::F32 {
                            builder.ins().fdemote(types::F32, value)
                        } else {
                            value
                        }
                    } else if actual_ty == expected_ty {
                        ret_val
                    } else if expected_ty == types::I64 {
                        Self::to_i64_signed(builder, ret_val)
                    } else if expected_ty == types::F64 {
                        Self::to_f64(builder, ret_val)
                    } else if expected_ty == types::I8 {
                        let i64_val = if may_be_handle {
                            Self::call_runtime_fn_1(builder, module, "jit_is_truthy", ret_val)?
                        } else {
                            Self::to_i64_signed(builder, ret_val)
                        };
                        builder.ins().ireduce(types::I8, i64_val)
                    } else {
                        ret_val
                    };
                    // Integer ABIs must not leak a managed handle. Field and
                    // index arithmetic lowers through `jit_call_builtin`, which
                    // returns a boxed integer; printing unwraps it, but the
                    // caller of an `: int` function treats the raw word as an
                    // integer and prints the handle bits.
                    let final_val = if expected_ty == types::I64
                        && matches!(
                            func.ret_type,
                            crate::backends::common::lir::LirType::I8
                                | crate::backends::common::lir::LirType::I16
                                | crate::backends::common::lir::LirType::I32
                                | crate::backends::common::lir::LirType::I64
                                | crate::backends::common::lir::LirType::U8
                                | crate::backends::common::lir::LirType::U16
                                | crate::backends::common::lir::LirType::U32
                                | crate::backends::common::lir::LirType::U64
                        )
                        && matches!(value_types.get(value_id), Some(AotValueType::Handle))
                    {
                        Self::call_runtime_fn_1(builder, module, "jit_unwrap_if_int", final_val)?
                    } else {
                        final_val
                    };
                    // An untyped result keeps the value's type. Returning the
                    // raw word would make `typeof(id(1u32))` report `u8`.
                    let final_val = if func.ret_type == crate::backends::common::lir::LirType::Void
                    {
                        Self::box_untyped_argument(
                            builder,
                            module,
                            func,
                            *value_id,
                            final_val,
                            value_types.get(value_id),
                        )?
                    } else {
                        final_val
                    };
                    builder.ins().return_(&[final_val]);
                } else {
                    builder.ins().return_(&[]);
                }
                Ok(())
            }
            LirInst::Return(None) => {
                // Check if function signature expects a return value
                if let Some(ret_param) = builder.func.signature.returns.get(0) {
                    let ty = ret_param.value_type;
                    let zero = if ty == types::F64 {
                        builder.ins().f64const(0.0)
                    } else if ty == types::F32 {
                        builder.ins().f32const(0.0)
                    } else {
                        builder.ins().iconst(ty, 0)
                    };
                    builder.ins().return_(&[zero]);
                } else {
                    builder.ins().return_(&[]);
                }
                Ok(())
            }
            LirInst::Jump(target_block) => {
                let target = block_map
                    .get(target_block)
                    .copied()
                    .ok_or_else(|| format!("Jump target block {} not found", target_block))?;
                Self::define_phi_incoming_vars(
                    builder,
                    module,
                    value_map,
                    value_types,
                    phi_vars,
                    mixed,
                    func,
                    current_block_id,
                    *target_block,
                )?;
                builder.ins().jump(target, &[]);
                Ok(())
            }
            LirInst::JumpIf(cond_id, true_block, false_block) => {
                let cond = value_map
                    .get(cond_id)
                    .copied()
                    .ok_or_else(|| format!("Condition value {} not found", cond_id))?;
                let ty = value_types.get(cond_id).cloned();
                let truth = Self::truth_of(builder, module, cond, ty)?;
                let cond_b1 = builder.ins().icmp_imm(IntCC::NotEqual, truth, 0);
                let then_block = block_map
                    .get(true_block)
                    .copied()
                    .ok_or_else(|| format!("True block {} not found", true_block))?;
                let else_block = block_map
                    .get(false_block)
                    .copied()
                    .ok_or_else(|| format!("False block {} not found", false_block))?;
                Self::define_phi_incoming_vars(
                    builder,
                    module,
                    value_map,
                    value_types,
                    phi_vars,
                    mixed,
                    func,
                    current_block_id,
                    *true_block,
                )?;
                Self::define_phi_incoming_vars(
                    builder,
                    module,
                    value_map,
                    value_types,
                    phi_vars,
                    mixed,
                    func,
                    current_block_id,
                    *false_block,
                )?;
                builder
                    .ins()
                    .brif(cond_b1, then_block, &[], else_block, &[]);
                Ok(())
            }
            LirInst::Call(dst, func_name, args) => {
                // Handle function-to-function calls
                if let Some(&target_func_id) = functions.get(func_name) {
                    // Declare function reference in current function and inspect expected param types
                    let func_ref = module.declare_func_in_func(target_func_id, builder.func);
                    let expected_params: Vec<types::Type> = {
                        let sig_ref = builder.func.dfg.ext_funcs[func_ref].signature;
                        builder.func.dfg.signatures[sig_ref]
                            .params
                            .iter()
                            .map(|p| p.value_type)
                            .collect()
                    };

                    // Coerce argument values to match callee ABI parameter types
                    let mut arg_vals: Vec<Value> = Vec::with_capacity(args.len());
                    for (idx, a) in args.iter().enumerate() {
                        let Some(&v) = value_map.get(a) else {
                            continue;
                        };
                        let expected = expected_params.get(idx).copied().unwrap_or(types::I64);
                        let declared = function_param_types
                            .get(func_name)
                            .and_then(|types| types.get(idx))
                            .copied();
                        if let Some(word) =
                            Self::declared_bigint(builder, module, v, value_types.get(a), declared)?
                        {
                            arg_vals.push(word);
                            continue;
                        }
                        let param_is_untyped = function_param_types
                            .get(func_name)
                            .and_then(|types| types.get(idx))
                            == Some(&crate::backends::common::lir::LirType::Void);
                        let param_is_ptr = function_param_types
                            .get(func_name)
                            .and_then(|ps| ps.get(idx))
                            .is_some_and(|t| {
                                matches!(
                                    t,
                                    crate::backends::common::lir::LirType::Ptr
                                        | crate::backends::common::lir::LirType::Void
                                )
                            });
                        // A value without a static type has the type `Int` too.
                        let may_be_handle = matches!(
                            value_types.get(a),
                            Some(AotValueType::Handle | AotValueType::Int)
                        ) && builder.func.dfg.value_type(v) == types::I64;
                        let coerced = if expected.is_float() && may_be_handle {
                            let value = Self::call_runtime_fn_1_ret_f64(
                                builder,
                                module,
                                "jit_unwrap_f64",
                                v,
                            )?;
                            if expected == types::F32 {
                                builder.ins().fdemote(types::F32, value)
                            } else {
                                value
                            }
                        } else if expected == types::F64 {
                            Self::to_f64(builder, v)
                        } else if expected == types::F32 {
                            let f64_v = Self::to_f64(builder, v);
                            builder.ins().fdemote(types::F32, f64_v)
                        } else if param_is_ptr {
                            let ty = builder.func.dfg.value_type(v);
                            match value_types.get(a).cloned().unwrap_or(AotValueType::Unknown) {
                                AotValueType::Bool => Self::call_wrap_bool(builder, module, v)?,
                                AotValueType::F64 | AotValueType::Float => {
                                    Self::call_wrap_f64(builder, module, v)?
                                }
                                AotValueType::F32 => Self::call_wrap_f32(builder, module, v)?,
                                // An untyped parameter: a raw pointer would look like
                                // an integer to the callee.
                                AotValueType::String if param_is_untyped => {
                                    Self::call_wrap_str(builder, module, v)?
                                }
                                // Keep the handle: unwrapping would drop a
                                // declared integer width (`1u32` became `u8`).
                                AotValueType::Handle | AotValueType::BigInt if param_is_untyped => {
                                    v
                                }
                                _ if param_is_untyped => Self::box_untyped_argument(
                                    builder,
                                    module,
                                    func,
                                    *a,
                                    v,
                                    value_types.get(a),
                                )?,
                                _ if ty == types::F64 => Self::call_wrap_f64(builder, module, v)?,
                                _ if ty == types::F32 => Self::call_wrap_f32(builder, module, v)?,
                                _ if ty.is_int() && ty != types::I64 => {
                                    Self::to_i64_unsigned(builder, v)
                                }
                                _ => v,
                            }
                        } else {
                            match value_types.get(a).cloned().unwrap_or(AotValueType::Unknown) {
                                AotValueType::Bool
                                | AotValueType::U8
                                | AotValueType::U16
                                | AotValueType::U32 => Self::to_i64_unsigned(builder, v),
                                AotValueType::I8 | AotValueType::I16 | AotValueType::I32 => {
                                    Self::to_i64_signed(builder, v)
                                }
                                // An untyped parameter: a raw pointer would look like
                                // an integer to the callee.
                                AotValueType::String if expected == types::I64 => {
                                    Self::call_wrap_str(builder, module, v)?
                                }
                                AotValueType::Handle if expected == types::I64 => {
                                    Self::call_runtime_fn_1(
                                        builder,
                                        module,
                                        "jit_untyped_argument",
                                        v,
                                    )?
                                }
                                _ => {
                                    let ty = builder.func.dfg.value_type(v);
                                    if ty == types::F64 {
                                        builder.ins().fcvt_to_sint(types::I64, v)
                                    } else if ty == types::F32 {
                                        let f64_v = builder.ins().fpromote(types::F64, v);
                                        builder.ins().fcvt_to_sint(types::I64, f64_v)
                                    } else if ty.is_int() && ty != types::I64 {
                                        Self::to_i64_unsigned(builder, v)
                                    } else {
                                        v
                                    }
                                }
                            }
                        };
                        arg_vals.push(coerced);
                    }

                    // Call the function
                    let call_inst = builder.ins().call(func_ref, &arg_vals);

                    // Get the result
                    let results = builder.inst_results(call_inst);
                    if !results.is_empty() {
                        let mut result = results[0];
                        if function_return_types.get(func_name).map(|s| s.0)
                            == Some(crate::backends::common::lir::LirType::F32)
                            && builder.func.dfg.value_type(result) == types::F64
                        {
                            // `f32` results travel as `f64`.
                            result = builder.ins().fdemote(types::F32, result);
                        }
                        value_map.insert(*dst, result);
                        // Track actual return type from the LIR function signature
                        let signature = function_return_types.get(func_name);
                        let ret_type = signature
                            .map(|s| s.0)
                            .unwrap_or(crate::backends::common::lir::LirType::I64);
                        let string_result =
                            signature.and_then(|s| s.1.as_ref()).is_some_and(|ids| {
                                ids.iter().all(|&i| {
                                    matches!(
                                        args.get(i).and_then(|a| value_types.get(a)),
                                        Some(AotValueType::String)
                                    )
                                })
                            });
                        let value_type = match ret_type {
                            _ if int_return_functions.contains(func_name) => AotValueType::Int,
                            _ if string_result => AotValueType::String,
                            crate::backends::common::lir::LirType::F32 => AotValueType::F32,
                            crate::backends::common::lir::LirType::F64 => AotValueType::F64,
                            crate::backends::common::lir::LirType::Bool => AotValueType::Bool,
                            crate::backends::common::lir::LirType::Ptr => AotValueType::Handle,
                            crate::backends::common::lir::LirType::Void => AotValueType::Handle,
                            crate::backends::common::lir::LirType::U8 => AotValueType::U8,
                            crate::backends::common::lir::LirType::U16 => AotValueType::U16,
                            crate::backends::common::lir::LirType::U32 => AotValueType::U32,
                            crate::backends::common::lir::LirType::U64 => AotValueType::U64,
                            crate::backends::common::lir::LirType::U128 => AotValueType::U128,
                            crate::backends::common::lir::LirType::I8 => AotValueType::I8,
                            crate::backends::common::lir::LirType::I16 => AotValueType::I16,
                            crate::backends::common::lir::LirType::I32 => AotValueType::I32,
                            crate::backends::common::lir::LirType::I64 => AotValueType::I64,
                            crate::backends::common::lir::LirType::I128 => AotValueType::I128,
                        };
                        value_types.insert(*dst, value_type);
                    } else {
                        // Function returned void, store 0
                        let zero = builder.ins().iconst(types::I64, 0);
                        value_map.insert(*dst, zero);
                    }
                } else {
                    // Never substitute a silent zero for an unresolved call.
                    return Err(format!(
                        "call to function '{}' cannot be resolved by the native JIT",
                        func_name
                    ));
                }
                Ok(())
            }
            LirInst::CallBuiltin(dst, builtin_name, args) => {
                // Handle different builtins
                match builtin_name.as_str() {
                    "strict_eq" | "strict_ne" => {
                        let mut handles = Vec::with_capacity(2);
                        for arg in args.iter().take(2) {
                            let val = *value_map.get(arg).ok_or("missing equality operand")?;
                            let ty = value_types
                                .get(arg)
                                .cloned()
                                .unwrap_or(AotValueType::Unknown);
                            handles.push(Self::box_equality_operand(
                                builder,
                                module,
                                val,
                                &ty,
                                const_nulls.contains(arg),
                            )?);
                        }
                        if handles.len() != 2 {
                            return Err("strict equality requires two operands".into());
                        }
                        let result = Self::call_runtime_fn_2(
                            builder,
                            module,
                            "jit_value_strict_eq",
                            handles[0],
                            handles[1],
                        )?;
                        let result = builder.ins().icmp_imm(
                            if builtin_name == "strict_eq" {
                                IntCC::NotEqual
                            } else {
                                IntCC::Equal
                            },
                            result,
                            0,
                        );
                        value_map.insert(*dst, result);
                        value_types.insert(*dst, AotValueType::Bool);
                    }
                    "make_object" => {
                        // Create object using runtime bridge
                        let mut handle =
                            Self::call_runtime_fn_0(builder, module, "jit_make_object")?;

                        // Track properties for compile-time print option detection
                        let mut new_props = HashMap::new();

                        // Process key-value pairs from arguments
                        for chunk in args.chunks(2) {
                            if chunk.len() == 2 {
                                let key_id = chunk[0];
                                let val_id = chunk[1];

                                // Track for compile-time optimization
                                if let Some(field_name) = const_strings.get(&key_id).cloned() {
                                    let val_type = value_types
                                        .get(&val_id)
                                        .cloned()
                                        .unwrap_or(AotValueType::Unknown);
                                    new_props
                                        .insert(field_name.clone(), (val_id, val_type.clone()));

                                    // Call runtime to set the field
                                    if let (Some(&field_ptr), Some(&val)) =
                                        (value_map.get(&key_id), value_map.get(&val_id))
                                    {
                                        let const_bool = const_bools.get(&val_id).copied();
                                        let is_const_string = const_strings.contains_key(&val_id);
                                        handle = match val_type {
                                            _ if is_const_string => Self::call_runtime_fn_3(
                                                builder,
                                                module,
                                                "jit_object_set_str",
                                                handle,
                                                field_ptr,
                                                val,
                                            )?,
                                            _ if const_bool.is_some() => {
                                                let bool_as_i64 = builder.ins().iconst(
                                                    types::I64,
                                                    if const_bool.unwrap_or(false) { 1 } else { 0 },
                                                );
                                                Self::call_runtime_fn_3(
                                                    builder,
                                                    module,
                                                    "jit_object_set_bool",
                                                    handle,
                                                    field_ptr,
                                                    bool_as_i64,
                                                )?
                                            }
                                            AotValueType::String => Self::call_runtime_fn_3(
                                                builder,
                                                module,
                                                "jit_object_set_str",
                                                handle,
                                                field_ptr,
                                                val,
                                            )?,
                                            AotValueType::F64
                                            | AotValueType::F32
                                            | AotValueType::Float => Self::call_runtime_fn_3_f64(
                                                builder,
                                                module,
                                                "jit_object_set_float",
                                                handle,
                                                field_ptr,
                                                val,
                                            )?,
                                            AotValueType::Bool => {
                                                let bool_as_i64 =
                                                    Self::to_i64_unsigned(builder, val);
                                                Self::call_runtime_fn_3(
                                                    builder,
                                                    module,
                                                    "jit_object_set_bool",
                                                    handle,
                                                    field_ptr,
                                                    bool_as_i64,
                                                )?
                                            }
                                            AotValueType::Handle => Self::call_runtime_fn_3(
                                                builder,
                                                module,
                                                "jit_object_set_handle",
                                                handle,
                                                field_ptr,
                                                val,
                                            )?,
                                            _ => {
                                                // Default: treat as integer
                                                Self::call_runtime_fn_3(
                                                    builder,
                                                    module,
                                                    "jit_object_set_int",
                                                    handle,
                                                    field_ptr,
                                                    val,
                                                )?
                                            }
                                        };
                                    }
                                }
                            }
                        }

                        value_map.insert(*dst, handle);
                        value_types.insert(*dst, AotValueType::Handle);
                        object_properties.insert(*dst, new_props);
                    }
                    "set_field" => {
                        // set_field(obj, field_name, value) -> new object
                        if args.len() >= 3 {
                            let obj_id = args[0];
                            let field_id = args[1];
                            let val_id = args[2];

                            // Track properties for compile-time print options
                            let mut new_props =
                                object_properties.get(&obj_id).cloned().unwrap_or_default();

                            if let Some(field_name) = const_strings.get(&field_id).cloned() {
                                let val_type = value_types
                                    .get(&val_id)
                                    .cloned()
                                    .unwrap_or(AotValueType::Unknown);
                                new_props.insert(field_name.clone(), (val_id, val_type.clone()));

                                // Call runtime to actually set the field
                                if let (Some(&obj_handle), Some(&field_ptr)) =
                                    (value_map.get(&obj_id), value_map.get(&field_id))
                                {
                                    let const_bool = const_bools.get(&val_id).copied();
                                    let is_const_null = const_nulls.contains(&val_id);
                                    let is_const_string = const_strings.contains_key(&val_id);
                                    let new_handle = match val_type {
                                        _ if is_const_null => {
                                            let null_handle = Self::call_runtime_fn_0(
                                                builder,
                                                module,
                                                "jit_wrap_null",
                                            )?;
                                            Self::call_runtime_fn_3(
                                                builder,
                                                module,
                                                "jit_object_set_handle",
                                                obj_handle,
                                                field_ptr,
                                                null_handle,
                                            )?
                                        }
                                        _ if is_const_string => {
                                            if let Some(&val) = value_map.get(&val_id) {
                                                Self::call_runtime_fn_3(
                                                    builder,
                                                    module,
                                                    "jit_object_set_str",
                                                    obj_handle,
                                                    field_ptr,
                                                    val,
                                                )?
                                            } else {
                                                obj_handle
                                            }
                                        }
                                        _ if const_bool.is_some() => {
                                            let bool_as_i64 = builder.ins().iconst(
                                                types::I64,
                                                if const_bool.unwrap_or(false) { 1 } else { 0 },
                                            );
                                            Self::call_runtime_fn_3(
                                                builder,
                                                module,
                                                "jit_object_set_bool",
                                                obj_handle,
                                                field_ptr,
                                                bool_as_i64,
                                            )?
                                        }
                                        AotValueType::String => {
                                            if let Some(&val) = value_map.get(&val_id) {
                                                Self::call_runtime_fn_3(
                                                    builder,
                                                    module,
                                                    "jit_object_set_str",
                                                    obj_handle,
                                                    field_ptr,
                                                    val,
                                                )?
                                            } else {
                                                obj_handle
                                            }
                                        }
                                        AotValueType::F64
                                        | AotValueType::F32
                                        | AotValueType::Float => {
                                            if let Some(&val) = value_map.get(&val_id) {
                                                Self::call_runtime_fn_3_f64(
                                                    builder,
                                                    module,
                                                    "jit_object_set_float",
                                                    obj_handle,
                                                    field_ptr,
                                                    val,
                                                )?
                                            } else {
                                                obj_handle
                                            }
                                        }
                                        AotValueType::Bool => {
                                            if let Some(&val) = value_map.get(&val_id) {
                                                let bool_as_i64 =
                                                    Self::to_i64_unsigned(builder, val);
                                                Self::call_runtime_fn_3(
                                                    builder,
                                                    module,
                                                    "jit_object_set_bool",
                                                    obj_handle,
                                                    field_ptr,
                                                    bool_as_i64,
                                                )?
                                            } else {
                                                obj_handle
                                            }
                                        }
                                        AotValueType::Handle | AotValueType::BigInt => {
                                            if let Some(&val) = value_map.get(&val_id) {
                                                Self::call_runtime_fn_3(
                                                    builder,
                                                    module,
                                                    "jit_object_set_handle",
                                                    obj_handle,
                                                    field_ptr,
                                                    val,
                                                )?
                                            } else {
                                                obj_handle
                                            }
                                        }
                                        _ => {
                                            // Default: treat as integer
                                            if let Some(&val) = value_map.get(&val_id) {
                                                Self::call_runtime_fn_3(
                                                    builder,
                                                    module,
                                                    "jit_set_literal_int",
                                                    obj_handle,
                                                    field_ptr,
                                                    val,
                                                )?
                                            } else {
                                                obj_handle
                                            }
                                        }
                                    };
                                    value_map.insert(*dst, new_handle);
                                    value_types.insert(*dst, AotValueType::Handle);
                                } else {
                                    let v = builder.ins().iconst(types::I64, 0);
                                    value_map.insert(*dst, v);
                                    value_types.insert(*dst, AotValueType::Handle);
                                }
                            } else {
                                let v = builder.ins().iconst(types::I64, 0);
                                value_map.insert(*dst, v);
                                value_types.insert(*dst, AotValueType::Handle);
                            }

                            object_properties.insert(*dst, new_props);
                        } else {
                            let v = builder.ins().iconst(types::I64, 0);
                            value_map.insert(*dst, v);
                            value_types.insert(*dst, AotValueType::Handle);
                        }
                    }
                    "spread_object" => {
                        if args.len() >= 2 {
                            let target = value_map
                                .get(&args[0])
                                .copied()
                                .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                            let source = value_map
                                .get(&args[1])
                                .copied()
                                .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                            let handle = Self::call_runtime_fn_2(
                                builder,
                                module,
                                "jit_object_spread",
                                target,
                                source,
                            )?;
                            let mut props =
                                object_properties.get(&args[0]).cloned().unwrap_or_default();
                            if let Some(source_props) = object_properties.get(&args[1]) {
                                props.extend(source_props.clone());
                            }
                            value_map.insert(*dst, handle);
                            value_types.insert(*dst, AotValueType::Handle);
                            object_properties.insert(*dst, props);
                        } else {
                            let zero = builder.ins().iconst(types::I64, 0);
                            value_map.insert(*dst, zero);
                            value_types.insert(*dst, AotValueType::Handle);
                        }
                    }
                    "get_field" => {
                        // get_field(obj, field_name) -> value handle
                        if args.len() >= 2 {
                            let obj_id = args[0];
                            let field_id = args[1];

                            // `object_properties` cannot answer this: a loop, an alias
                            // or a callee may have changed the field since.
                            if let (Some(&obj_handle), Some(&field_ptr)) =
                                (value_map.get(&obj_id), value_map.get(&field_id))
                            {
                                // In-register direct memory load optimization for non-null pointer handles
                                let value_handle = Self::call_runtime_fn_2(
                                    builder,
                                    module,
                                    if const_strings.contains_key(&field_id) {
                                        "jit_get_literal_field"
                                    } else {
                                        "jit_get_field"
                                    },
                                    obj_handle,
                                    field_ptr,
                                )?;
                                value_map.insert(*dst, value_handle);

                                // The receiver has no static type here: another type
                                // can have a field of the same name.
                                value_types.insert(*dst, AotValueType::Handle);
                            } else {
                                let zero = builder.ins().iconst(types::I64, 0);
                                value_map.insert(*dst, zero);
                                value_types.insert(*dst, AotValueType::Handle);
                            }
                        } else {
                            let zero = builder.ins().iconst(types::I64, 0);
                            value_map.insert(*dst, zero);
                            value_types.insert(*dst, AotValueType::Handle);
                        }
                    }
                    "hasKey" => {
                        // hasKey(obj, key) -> bool
                        if args.len() >= 2 {
                            if let (Some(&obj_handle), Some(&field_handle)) =
                                (value_map.get(&args[0]), value_map.get(&args[1]))
                            {
                                let result = Self::call_runtime_fn_2(
                                    builder,
                                    module,
                                    "jit_object_has_key",
                                    obj_handle,
                                    field_handle,
                                )?;
                                value_map.insert(*dst, result);
                                value_types.insert(*dst, AotValueType::Bool);
                            } else {
                                let zero = builder.ins().iconst(types::I64, 0);
                                value_map.insert(*dst, zero);
                                value_types.insert(*dst, AotValueType::Bool);
                            }
                        } else {
                            let zero = builder.ins().iconst(types::I64, 0);
                            value_map.insert(*dst, zero);
                            value_types.insert(*dst, AotValueType::Bool);
                        }
                    }
                    "jit_arc_cell_drop" | "aot_arc_cell_new" | "aot_arc_cell_store"
                    | "aot_arc_cell_copy" | "aot_arc_cell_load" => {
                        let arg = |index: usize| {
                            args.get(index)
                                .and_then(|id| value_map.get(id))
                                .copied()
                                .ok_or_else(|| format!("missing {builtin_name} operand {index}"))
                        };
                        let result = if builtin_name == "aot_arc_cell_load"
                            || builtin_name == "jit_arc_cell_drop"
                        {
                            Self::call_runtime_fn_1(builder, module, builtin_name, arg(0)?)?
                        } else {
                            Self::call_runtime_fn_2(
                                builder,
                                module,
                                builtin_name,
                                arg(0)?,
                                arg(1)?,
                            )?
                        };
                        value_map.insert(*dst, result);
                        value_types.insert(*dst, AotValueType::Handle);
                    }
                    "make_array" | "make_cell" => {
                        // Create array using runtime bridge
                        let handle = Self::call_runtime_fn_0(builder, module, "jit_make_array")?;

                        // Push each element
                        let mut current_handle = handle;
                        for arg_id in args.iter() {
                            let val_type = value_types
                                .get(arg_id)
                                .cloned()
                                .unwrap_or(AotValueType::Int);
                            let val = if let Some(s) = const_strings.get(arg_id) {
                                let ptr = Self::get_or_create_string_ptr(
                                    module,
                                    format_strings,
                                    builder,
                                    s,
                                )?;
                                Some(ptr)
                            } else {
                                value_map.get(arg_id).copied()
                            };
                            if let Some(val) = val {
                                current_handle = match val_type {
                                    AotValueType::String => Self::call_runtime_fn_2(
                                        builder,
                                        module,
                                        "jit_array_push_str",
                                        current_handle,
                                        val,
                                    )?,
                                    AotValueType::F64 | AotValueType::Float => {
                                        Self::call_runtime_fn_2_f64(
                                            builder,
                                            module,
                                            "jit_array_push_float",
                                            current_handle,
                                            val,
                                        )?
                                    }
                                    AotValueType::F32 => {
                                        let promoted = builder.ins().fpromote(types::F64, val);
                                        Self::call_runtime_fn_2_f64(
                                            builder,
                                            module,
                                            "jit_array_push_float",
                                            current_handle,
                                            promoted,
                                        )?
                                    }
                                    AotValueType::Bool => {
                                        let bool_as_i64 = Self::to_i64_unsigned(builder, val);
                                        Self::call_runtime_fn_2(
                                            builder,
                                            module,
                                            "jit_array_push_bool",
                                            current_handle,
                                            bool_as_i64,
                                        )?
                                    }
                                    AotValueType::Char => {
                                        let extended = Self::to_i64_unsigned(builder, val);
                                        Self::call_runtime_fn_2(
                                            builder,
                                            module,
                                            "jit_array_push_char",
                                            current_handle,
                                            extended,
                                        )?
                                    }
                                    AotValueType::U8 => {
                                        let extended = Self::to_i64_unsigned(builder, val);
                                        Self::call_runtime_fn_2(
                                            builder,
                                            module,
                                            "jit_array_push_u8",
                                            current_handle,
                                            extended,
                                        )?
                                    }
                                    AotValueType::U16 => {
                                        let extended = Self::to_i64_unsigned(builder, val);
                                        Self::call_runtime_fn_2(
                                            builder,
                                            module,
                                            "jit_array_push_u16",
                                            current_handle,
                                            extended,
                                        )?
                                    }
                                    AotValueType::U32 => {
                                        let extended = Self::to_i64_unsigned(builder, val);
                                        Self::call_runtime_fn_2(
                                            builder,
                                            module,
                                            "jit_array_push_u32",
                                            current_handle,
                                            extended,
                                        )?
                                    }
                                    AotValueType::U64 => Self::call_runtime_fn_2(
                                        builder,
                                        module,
                                        "jit_array_push_u64",
                                        current_handle,
                                        val,
                                    )?,
                                    AotValueType::I8 => {
                                        let extended = Self::to_i64_signed(builder, val);
                                        Self::call_runtime_fn_2(
                                            builder,
                                            module,
                                            "jit_array_push_i8",
                                            current_handle,
                                            extended,
                                        )?
                                    }
                                    AotValueType::I16 => {
                                        let extended = Self::to_i64_signed(builder, val);
                                        Self::call_runtime_fn_2(
                                            builder,
                                            module,
                                            "jit_array_push_i16",
                                            current_handle,
                                            extended,
                                        )?
                                    }
                                    AotValueType::I32 => {
                                        let extended = Self::to_i64_signed(builder, val);
                                        Self::call_runtime_fn_2(
                                            builder,
                                            module,
                                            "jit_array_push_i32",
                                            current_handle,
                                            extended,
                                        )?
                                    }
                                    AotValueType::I64 => Self::call_runtime_fn_2(
                                        builder,
                                        module,
                                        "jit_array_push_i64",
                                        current_handle,
                                        val,
                                    )?,
                                    AotValueType::Handle => Self::call_runtime_fn_2(
                                        builder,
                                        module,
                                        "jit_array_push_handle",
                                        current_handle,
                                        val,
                                    )?,
                                    AotValueType::Ptr => {
                                        // Null pointer
                                        Self::call_runtime_fn_1(
                                            builder,
                                            module,
                                            "jit_array_push_null",
                                            current_handle,
                                        )?
                                    }
                                    _ => {
                                        // Default: treat as integer
                                        Self::call_runtime_fn_2(
                                            builder,
                                            module,
                                            "jit_array_push_int",
                                            current_handle,
                                            val,
                                        )?
                                    }
                                };
                            }
                        }

                        if builtin_name == "make_cell" {
                            // A variable has no element type to check against.
                            current_handle = Self::call_runtime_fn_1(
                                builder,
                                module,
                                "jit_array_to_cell",
                                current_handle,
                            )?;
                        }
                        value_map.insert(*dst, current_handle);
                        value_types.insert(*dst, AotValueType::Handle);
                    }
                    "make_array_spread" => {
                        // Args are pairs: (value, is_spread_bool). Call the runtime
                        // bridge which flattens spread arrays and builds the result.
                        let zero = builder.ins().iconst(types::I64, 0);
                        // Padding uses an out-of-range flag so a real (0, false)
                        // pair remains a valid array element rather than looking
                        // like an unused argument slot.
                        let padding_flag = builder.ins().iconst(types::I64, 2);
                        let mut spread_args: Vec<Value> = Vec::new();
                        for arg_id in args.iter() {
                            let val = value_map.get(arg_id).copied().unwrap_or(zero);
                            spread_args.push(val);
                        }
                        // Pad to 10 args (5 pairs) with a reserved flag value.
                        while spread_args.len() < 10 {
                            spread_args.push(zero);
                            spread_args.push(padding_flag);
                        }
                        // Truncate if more than 10
                        spread_args.truncate(10);

                        let handle = Self::call_runtime_fn_10(
                            builder,
                            module,
                            "jit_make_array_spread",
                            spread_args[0],
                            spread_args[1],
                            spread_args[2],
                            spread_args[3],
                            spread_args[4],
                            spread_args[5],
                            spread_args[6],
                            spread_args[7],
                            spread_args[8],
                            spread_args[9],
                        )?;

                        value_map.insert(*dst, handle);
                        value_types.insert(*dst, AotValueType::Handle);
                    }
                    "make_tuple" => {
                        // Create tuple using runtime bridge
                        let handle = Self::call_runtime_fn_0(builder, module, "jit_make_tuple")?;

                        // Push each element
                        let mut current_handle = handle;
                        for arg_id in args.iter() {
                            if let Some(&val) = value_map.get(arg_id) {
                                let val_type = value_types
                                    .get(arg_id)
                                    .cloned()
                                    .unwrap_or(AotValueType::Int);
                                current_handle = match val_type {
                                    AotValueType::String => Self::call_runtime_fn_2(
                                        builder,
                                        module,
                                        "jit_tuple_push_str",
                                        current_handle,
                                        val,
                                    )?,
                                    AotValueType::U8 => {
                                        let extended = Self::to_i64_unsigned(builder, val);
                                        Self::call_runtime_fn_2(
                                            builder,
                                            module,
                                            "jit_tuple_push_u8",
                                            current_handle,
                                            extended,
                                        )?
                                    }
                                    AotValueType::U16 => {
                                        let extended = Self::to_i64_unsigned(builder, val);
                                        Self::call_runtime_fn_2(
                                            builder,
                                            module,
                                            "jit_tuple_push_u16",
                                            current_handle,
                                            extended,
                                        )?
                                    }
                                    AotValueType::U32 => {
                                        let extended = Self::to_i64_unsigned(builder, val);
                                        Self::call_runtime_fn_2(
                                            builder,
                                            module,
                                            "jit_tuple_push_u32",
                                            current_handle,
                                            extended,
                                        )?
                                    }
                                    AotValueType::U64 => Self::call_runtime_fn_2(
                                        builder,
                                        module,
                                        "jit_tuple_push_u64",
                                        current_handle,
                                        val,
                                    )?,
                                    AotValueType::I8 => {
                                        let extended = Self::to_i64_signed(builder, val);
                                        Self::call_runtime_fn_2(
                                            builder,
                                            module,
                                            "jit_tuple_push_i8",
                                            current_handle,
                                            extended,
                                        )?
                                    }
                                    AotValueType::I16 => {
                                        let extended = Self::to_i64_signed(builder, val);
                                        Self::call_runtime_fn_2(
                                            builder,
                                            module,
                                            "jit_tuple_push_i16",
                                            current_handle,
                                            extended,
                                        )?
                                    }
                                    AotValueType::I32 => {
                                        let extended = Self::to_i64_signed(builder, val);
                                        Self::call_runtime_fn_2(
                                            builder,
                                            module,
                                            "jit_tuple_push_i32",
                                            current_handle,
                                            extended,
                                        )?
                                    }
                                    AotValueType::I64 => Self::call_runtime_fn_2(
                                        builder,
                                        module,
                                        "jit_tuple_push_i64",
                                        current_handle,
                                        val,
                                    )?,
                                    AotValueType::F32 => {
                                        let f32_val =
                                            if builder.func.dfg.value_type(val) == types::F64 {
                                                builder.ins().fdemote(types::F32, val)
                                            } else {
                                                val
                                            };
                                        Self::call_runtime_fn_2_f32(
                                            builder,
                                            module,
                                            "jit_tuple_push_f32",
                                            current_handle,
                                            f32_val,
                                        )?
                                    }
                                    AotValueType::F64 | AotValueType::Float => {
                                        let f64_val = Self::to_f64(builder, val);
                                        Self::call_runtime_fn_2_f64(
                                            builder,
                                            module,
                                            "jit_tuple_push_float",
                                            current_handle,
                                            f64_val,
                                        )?
                                    }
                                    AotValueType::Bool => {
                                        let bool_as_i64 = Self::to_i64_unsigned(builder, val);
                                        Self::call_runtime_fn_2(
                                            builder,
                                            module,
                                            "jit_tuple_push_bool",
                                            current_handle,
                                            bool_as_i64,
                                        )?
                                    }
                                    AotValueType::Handle => Self::call_runtime_fn_2(
                                        builder,
                                        module,
                                        "jit_tuple_push_handle",
                                        current_handle,
                                        val,
                                    )?,
                                    AotValueType::Ptr => {
                                        // Null pointer
                                        Self::call_runtime_fn_1(
                                            builder,
                                            module,
                                            "jit_tuple_push_null",
                                            current_handle,
                                        )?
                                    }
                                    _ => {
                                        // Default: treat as integer
                                        Self::call_runtime_fn_2(
                                            builder,
                                            module,
                                            "jit_tuple_push_int",
                                            current_handle,
                                            val,
                                        )?
                                    }
                                };
                            }
                        }

                        value_map.insert(*dst, current_handle);
                        value_types.insert(*dst, AotValueType::Handle);
                    }
                    "array_from" => {
                        // `Array(existingArray)` — keep the array handle (or wrap
                        // a scalar as a one-element array via make_array path).
                        if args.len() == 1 {
                            if let Some(&h) = value_map.get(&args[0]) {
                                if matches!(
                                    value_types.get(&args[0]),
                                    Some(AotValueType::Handle)
                                        | Some(AotValueType::Array(_, _))
                                        | Some(AotValueType::Ptr)
                                ) {
                                    value_map.insert(*dst, h);
                                    value_types.insert(*dst, AotValueType::Handle);
                                } else {
                                    let arr =
                                        Self::call_runtime_fn_0(builder, module, "jit_make_array")?;
                                    let pushed = match value_types.get(&args[0]) {
                                        Some(AotValueType::String) => Self::call_runtime_fn_2(
                                            builder,
                                            module,
                                            "jit_array_push_str",
                                            arr,
                                            h,
                                        )?,
                                        Some(AotValueType::F64 | AotValueType::Float) => {
                                            Self::call_runtime_fn_2_f64(
                                                builder,
                                                module,
                                                "jit_array_push_float",
                                                arr,
                                                h,
                                            )?
                                        }
                                        _ => Self::call_runtime_fn_2(
                                            builder,
                                            module,
                                            "jit_array_push_int",
                                            arr,
                                            h,
                                        )?,
                                    };
                                    value_map.insert(*dst, pushed);
                                    value_types.insert(*dst, AotValueType::Handle);
                                }
                            } else {
                                let zero = builder.ins().iconst(types::I64, 0);
                                value_map.insert(*dst, zero);
                            }
                        } else {
                            let zero = builder.ins().iconst(types::I64, 0);
                            value_map.insert(*dst, zero);
                        }
                    }
                    "make_dict" | "makeDict" => {
                        let handle = Self::call_runtime_fn_0(builder, module, "jit_make_object")?;
                        value_map.insert(*dst, handle);
                        value_types.insert(*dst, AotValueType::Handle);
                    }
                    "make_set" | "makeSet" | "make_set_from" => {
                        let source_is_composite = args.len() == 1
                            && matches!(value_types.get(&args[0]), Some(AotValueType::Handle));
                        let mut current_handle = if source_is_composite {
                            value_map
                                .get(&args[0])
                                .copied()
                                .unwrap_or_else(|| builder.ins().iconst(types::I64, 0))
                        } else {
                            Self::call_runtime_fn_0(builder, module, "jit_make_array")?
                        };

                        if !source_is_composite {
                            for arg_id in args.iter() {
                                if let Some(&val) = value_map.get(arg_id) {
                                    let val_type = value_types
                                        .get(arg_id)
                                        .cloned()
                                        .unwrap_or(AotValueType::Int);
                                    current_handle = match val_type {
                                        AotValueType::String => Self::call_runtime_fn_2(
                                            builder,
                                            module,
                                            "jit_array_push_str",
                                            current_handle,
                                            val,
                                        )?,
                                        AotValueType::F64
                                        | AotValueType::F32
                                        | AotValueType::Float => Self::call_runtime_fn_2_f64(
                                            builder,
                                            module,
                                            "jit_array_push_float",
                                            current_handle,
                                            val,
                                        )?,
                                        AotValueType::Bool => {
                                            let bool_as_i64 = Self::to_i64_unsigned(builder, val);
                                            Self::call_runtime_fn_2(
                                                builder,
                                                module,
                                                "jit_array_push_bool",
                                                current_handle,
                                                bool_as_i64,
                                            )?
                                        }
                                        AotValueType::Handle => Self::call_runtime_fn_2(
                                            builder,
                                            module,
                                            "jit_array_push_handle",
                                            current_handle,
                                            val,
                                        )?,
                                        AotValueType::Ptr => Self::call_runtime_fn_1(
                                            builder,
                                            module,
                                            "jit_array_push_null",
                                            current_handle,
                                        )?,
                                        _ => Self::call_runtime_fn_2(
                                            builder,
                                            module,
                                            "jit_array_push_int",
                                            current_handle,
                                            val,
                                        )?,
                                    };
                                }
                            }
                        }

                        current_handle = Self::call_runtime_fn_1(
                            builder,
                            module,
                            "jit_make_set_from_array",
                            current_handle,
                        )?;

                        value_map.insert(*dst, current_handle);
                        value_types.insert(*dst, AotValueType::Handle);
                    }
                    "__call_method" => {
                        // args[0] = obj, args[1] = method_name, args[2..] = method args
                        if args.len() < 2 {
                            let zero = builder.ins().iconst(types::I64, 0);
                            value_map.insert(*dst, zero);
                            value_types.insert(*dst, AotValueType::Handle);
                        } else {
                            let mut words = Vec::with_capacity(args.len().max(6));
                            for id in args {
                                words.push(match value_map.get(id) {
                                    Some(&value) => {
                                        let ty = value_types.get(id);
                                        Self::bridge_word(builder, module, value, ty)?
                                    }
                                    None => builder.ins().iconst(types::I64, 0),
                                });
                            }
                            while words.len() < 6 {
                                words.push(builder.ins().iconst(types::I64, 0));
                            }
                            let [obj, method_name, a0, a1, a2, a3] = words[..6] else {
                                unreachable!("there are six words at least");
                            };
                            let argc = builder
                                .ins()
                                .iconst(types::I64, (args.len().saturating_sub(2)) as i64);

                            let res = if args.len() > 6 {
                                let slot = builder.create_sized_stack_slot(StackSlotData::new(
                                    StackSlotKind::ExplicitSlot,
                                    ((args.len() - 2) * 8) as u32,
                                    3,
                                ));
                                for (at, &word) in words[2..args.len()].iter().enumerate() {
                                    builder.ins().stack_store(word, slot, at as i32 * 8);
                                }
                                let address = builder.ins().stack_addr(types::I64, slot, 0);
                                Self::call_runtime_fn_4(
                                    builder,
                                    module,
                                    "jit_call_method_args",
                                    obj,
                                    method_name,
                                    address,
                                    argc,
                                )?
                            } else {
                                Self::call_runtime_fn_7(
                                    builder,
                                    module,
                                    "jit_call_method",
                                    obj,
                                    method_name,
                                    a0,
                                    a1,
                                    a2,
                                    a3,
                                    argc,
                                )?
                            };
                            value_map.insert(*dst, res);
                            value_types.insert(*dst, AotValueType::Handle);
                        }
                    }
                    "__make_class_object" => {
                        let result =
                            Self::call_runtime_fn_0(builder, module, "jit_make_class_object")?;
                        value_map.insert(*dst, result);
                        value_types.insert(*dst, AotValueType::Handle);
                    }
                    "sizeof" => {
                        // sizeof(value) -> size in bytes
                        if !args.is_empty() {
                            let arg_id = args[0];
                            if !matches!(
                                value_types.get(&arg_id),
                                Some(AotValueType::BigInt | AotValueType::Handle)
                            ) && let Some(size) = Self::declared_scalar_size(func, arg_id)
                            {
                                let v = builder.ins().iconst(types::I64, size);
                                value_map.insert(*dst, v);
                                value_types.insert(*dst, AotValueType::Int);
                                return Ok(());
                            }
                            if let Some(&AotValueType::Handle) = value_types.get(&arg_id) {
                                if let Some(&handle_val) = value_map.get(&arg_id) {
                                    let res = Self::call_runtime_fn_1(
                                        builder,
                                        module,
                                        "jit_sizeof_handle",
                                        handle_val,
                                    )?;
                                    value_map.insert(*dst, res);
                                    value_types.insert(*dst, AotValueType::Int);
                                } else {
                                    let v = builder.ins().iconst(types::I64, 8);
                                    value_map.insert(*dst, v);
                                    value_types.insert(*dst, AotValueType::Int);
                                }
                            } else if (matches!(
                                value_types.get(&arg_id),
                                Some(AotValueType::Int) | None
                            ) || (!func.static_types.contains_key(&arg_id)
                                && matches!(value_types.get(&arg_id), Some(AotValueType::I64))))
                                && value_map.contains_key(&arg_id)
                            {
                                let int_val = value_map[&arg_id];
                                let res = Self::call_runtime_fn_1(
                                    builder,
                                    module,
                                    "jit_int_sizeof",
                                    int_val,
                                )?;
                                value_map.insert(*dst, res);
                                value_types.insert(*dst, AotValueType::Int);
                            } else {
                                // ConstString literal: pass the raw string
                                // pointer to jit_sizeof_handle which resolves
                                // it via try_cstr_abi_string at runtime. This
                                // works across compilation units (imported
                                // modules) where const_strings entries may
                                // not be shared.
                                if let Some(&AotValueType::String) = value_types.get(&arg_id) {
                                    if let Some(&ptr) = value_map.get(&arg_id) {
                                        let res = Self::call_runtime_fn_1(
                                            builder,
                                            module,
                                            "jit_sizeof_handle",
                                            ptr,
                                        )?;
                                        value_map.insert(*dst, res);
                                        value_types.insert(*dst, AotValueType::Int);
                                    } else {
                                        let v = builder.ins().iconst(types::I64, 0);
                                        value_map.insert(*dst, v);
                                        value_types.insert(*dst, AotValueType::Int);
                                    }
                                } else {
                                    let size = match value_types.get(&arg_id) {
                                        Some(&AotValueType::U8)
                                        | Some(&AotValueType::I8)
                                        | Some(&AotValueType::Bool) => 1,
                                        Some(&AotValueType::U16) | Some(&AotValueType::I16) => 2,
                                        Some(&AotValueType::U32)
                                        | Some(&AotValueType::I32)
                                        | Some(&AotValueType::Char)
                                        | Some(&AotValueType::F32) => 4,
                                        Some(&AotValueType::U64)
                                        | Some(&AotValueType::I64)
                                        | Some(&AotValueType::F64)
                                        | Some(&AotValueType::Int)
                                        | Some(&AotValueType::Float)
                                        | Some(&AotValueType::Ptr) => 8,
                                        Some(&AotValueType::BigInt) => 16,
                                        Some(&AotValueType::Handle) => 8,
                                        Some(&AotValueType::U128) | Some(&AotValueType::I128) => 16,
                                        Some(AotValueType::Array(elem_type, len)) => {
                                            let elem_size = match **elem_type {
                                                AotValueType::U8
                                                | AotValueType::I8
                                                | AotValueType::Bool => 1,
                                                AotValueType::U16 | AotValueType::I16 => 2,
                                                AotValueType::U32
                                                | AotValueType::I32
                                                | AotValueType::F32 => 4,
                                                AotValueType::U64
                                                | AotValueType::I64
                                                | AotValueType::F64
                                                | AotValueType::Int
                                                | AotValueType::Float
                                                | AotValueType::Ptr
                                                | AotValueType::String
                                                | AotValueType::Handle => 8,
                                                AotValueType::U128 | AotValueType::I128 => 16,
                                                _ => 8,
                                            };
                                            (elem_size * (*len as i64)) + elem_type.metadata_size()
                                        }
                                        Some(AotValueType::RawArray(elem_type, len)) => {
                                            let elem_size = match **elem_type {
                                                AotValueType::U8
                                                | AotValueType::I8
                                                | AotValueType::Bool => 1,
                                                AotValueType::U16 | AotValueType::I16 => 2,
                                                AotValueType::U32
                                                | AotValueType::I32
                                                | AotValueType::F32 => 4,
                                                AotValueType::U64
                                                | AotValueType::I64
                                                | AotValueType::F64
                                                | AotValueType::Int
                                                | AotValueType::Float
                                                | AotValueType::Ptr
                                                | AotValueType::String
                                                | AotValueType::Handle => 8,
                                                AotValueType::U128 | AotValueType::I128 => 16,
                                                _ => 8,
                                            };
                                            elem_size * (*len as i64)
                                        }
                                        Some(AotValueType::Set(elem_type, len)) => {
                                            let elem_size = match **elem_type {
                                                AotValueType::U8
                                                | AotValueType::I8
                                                | AotValueType::Bool => 1,
                                                AotValueType::U16 | AotValueType::I16 => 2,
                                                AotValueType::U32
                                                | AotValueType::I32
                                                | AotValueType::F32 => 4,
                                                AotValueType::U64
                                                | AotValueType::I64
                                                | AotValueType::F64
                                                | AotValueType::Int
                                                | AotValueType::Float
                                                | AotValueType::Ptr
                                                | AotValueType::String
                                                | AotValueType::Handle => 8,
                                                AotValueType::U128 | AotValueType::I128 => 16,
                                                _ => 8,
                                            };
                                            (elem_size * (*len as i64)) + elem_type.metadata_size()
                                        }
                                        Some(AotValueType::Tuple(elem_types)) => {
                                            8 * (elem_types.len() as i64)
                                        }
                                        Some(&AotValueType::Unknown) | None => 0,
                                        Some(&AotValueType::String) => 0, // handled above
                                    };
                                    let v = builder.ins().iconst(types::I64, size);
                                    value_map.insert(*dst, v);
                                    value_types.insert(*dst, AotValueType::Int);
                                }
                            }
                        } else {
                            let v = builder.ins().iconst(types::I64, 0);
                            value_map.insert(*dst, v);
                            value_types.insert(*dst, AotValueType::Int);
                        }
                    }
                    "__set_class_name" => {
                        if args.len() >= 2 {
                            if let (Some(&cls), Some(&name)) =
                                (value_map.get(&args[0]), value_map.get(&args[1]))
                            {
                                let result = Self::call_runtime_fn_2(
                                    builder,
                                    module,
                                    "jit_set_class_name",
                                    cls,
                                    name,
                                )?;
                                value_map.insert(*dst, result);
                                value_types.insert(*dst, AotValueType::Handle);
                            } else {
                                let zero = builder.ins().iconst(types::I64, 0);
                                value_map.insert(*dst, zero);
                            }
                        } else {
                            let zero = builder.ins().iconst(types::I64, 0);
                            value_map.insert(*dst, zero);
                        }
                    }

                    "jit_finish_class"
                    | "jit_abort_class_if_exception"
                    | "jit_mark_parent_complete" => {
                        let handle = args
                            .first()
                            .and_then(|id| value_map.get(id).copied())
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let result =
                            Self::call_runtime_fn_1(builder, module, builtin_name, handle)?;
                        value_map.insert(*dst, result);
                        value_types.insert(*dst, AotValueType::Handle);
                    }
                    "__new_class" => {
                        if args.len() >= 1 {
                            if let Some(&cls) = value_map.get(&args[0]) {
                                let mut instance =
                                    Self::call_runtime_fn_1(builder, module, "jit_new_class", cls)?;
                                for (i, &arg_id) in args.iter().skip(1).enumerate() {
                                    if let Some(&val) = value_map.get(&arg_id) {
                                        let val_type = value_types
                                            .get(&arg_id)
                                            .cloned()
                                            .unwrap_or(AotValueType::Int);
                                        let (arg_val, tag) =
                                            Self::encode_typed_arg(builder, val, &val_type);
                                        let tag_val = builder.ins().iconst(types::I64, tag);
                                        let idx_val = builder.ins().iconst(types::I64, i as i64);
                                        instance = Self::call_runtime_fn_4(
                                            builder,
                                            module,
                                            "jit_new_class_arg",
                                            instance,
                                            idx_val,
                                            arg_val,
                                            tag_val,
                                        )?;
                                    }
                                }
                                value_map.insert(*dst, instance);
                                value_types.insert(*dst, AotValueType::Handle);
                            } else {
                                let zero = builder.ins().iconst(types::I64, 0);
                                value_map.insert(*dst, zero);
                            }
                        } else {
                            let zero = builder.ins().iconst(types::I64, 0);
                            value_map.insert(*dst, zero);
                        }
                    }
                    "__new_Date" => {
                        // Create a Date object with __date_ts set to current time
                        let timestamp = Self::call_runtime_fn_0(builder, module, "jit_date_now")?;
                        let obj_handle =
                            Self::call_runtime_fn_0(builder, module, "jit_make_object")?;
                        let date_ts_ptr = Self::get_or_create_string_ptr(
                            module,
                            format_strings,
                            builder,
                            "__date_ts",
                        )?;
                        let obj_handle = Self::call_runtime_fn_3(
                            builder,
                            module,
                            "jit_object_set_int",
                            obj_handle,
                            date_ts_ptr,
                            timestamp,
                        )?;
                        value_map.insert(*dst, obj_handle);
                        value_types.insert(*dst, AotValueType::Handle);
                    }
                    "type" | "typeof" => {
                        // Return a type name string pointer similar to interpreter/AOT behavior.
                        if !args.is_empty() {
                            let arg_id = args[0];
                            if !matches!(
                                value_types.get(&arg_id),
                                Some(AotValueType::BigInt | AotValueType::Handle)
                            ) && let Some(name) = Self::declared_scalar_type_name(func, arg_id)
                            {
                                let ptr = Self::get_or_create_string_ptr(
                                    module,
                                    format_strings,
                                    builder,
                                    name,
                                )?;
                                value_map.insert(*dst, ptr);
                                value_types.insert(*dst, AotValueType::String);
                                return Ok(());
                            }

                            if matches!(
                                value_types.get(&arg_id),
                                Some(AotValueType::Handle) | Some(AotValueType::Ptr)
                            ) {
                                if let Some(&h) = value_map.get(&arg_id) {
                                    let ptr =
                                        Self::call_runtime_fn_1(builder, module, "jit_typeof", h)?;
                                    value_map.insert(*dst, ptr);
                                    value_types.insert(*dst, AotValueType::String);
                                    return Ok(());
                                }
                            }

                            // An untyped sum has no static width. The add is
                            // still an i64 word, so `typeof` has to read 300
                            // as `u16` instead of the machine type `i64`.
                            let untyped_word = !func.static_types.contains_key(&arg_id)
                                && matches!(
                                    value_types.get(&arg_id),
                                    Some(AotValueType::Int | AotValueType::I64) | None
                                );
                            if (matches!(value_types.get(&arg_id), Some(AotValueType::Int) | None)
                                || untyped_word)
                                && !const_nulls.contains(&arg_id)
                                && !object_properties.contains_key(&arg_id)
                            {
                                if let Some(&int_val) = value_map.get(&arg_id) {
                                    let ptr = Self::call_runtime_fn_1(
                                        builder,
                                        module,
                                        "jit_int_typeof",
                                        int_val,
                                    )?;
                                    value_map.insert(*dst, ptr);
                                    value_types.insert(*dst, AotValueType::String);
                                    return Ok(());
                                }
                            }

                            let type_name = if const_nulls.contains(&arg_id) {
                                "null".to_string()
                            } else if let Some(props) = object_properties.get(&arg_id) {
                                if let Some((type_val_id, _)) = props.get("__type__") {
                                    if let Some(s) = const_strings.get(type_val_id) {
                                        s.clone()
                                    } else {
                                        "object".to_string()
                                    }
                                } else {
                                    "object".to_string()
                                }
                            } else {
                                match value_types.get(&arg_id) {
                                    Some(AotValueType::Array(_, _)) => "array".to_string(),
                                    Some(AotValueType::RawArray(_, _)) => "raw_array".to_string(),
                                    Some(AotValueType::Set(_, _)) => "set".to_string(),
                                    Some(AotValueType::Tuple(_)) => "tuple".to_string(),
                                    Some(AotValueType::Int) | Some(AotValueType::Float) => {
                                        "number".to_string()
                                    }
                                    Some(AotValueType::Bool) => "boolean".to_string(),
                                    Some(AotValueType::Char) => "char".to_string(),
                                    Some(AotValueType::String) => "string".to_string(),
                                    Some(AotValueType::Ptr) => "pointer".to_string(),
                                    Some(AotValueType::Handle) => "object".to_string(),
                                    Some(AotValueType::BigInt) => "bigint".to_string(),
                                    Some(AotValueType::U8) => "u8".to_string(),
                                    Some(AotValueType::U16) => "u16".to_string(),
                                    Some(AotValueType::U32) => "u32".to_string(),
                                    Some(AotValueType::U64) => "u64".to_string(),
                                    Some(AotValueType::U128) => "u128".to_string(),
                                    Some(AotValueType::I8) => "i8".to_string(),
                                    Some(AotValueType::I16) => "i16".to_string(),
                                    Some(AotValueType::I32) => "i32".to_string(),
                                    Some(AotValueType::I64) => "i64".to_string(),
                                    Some(AotValueType::I128) => "i128".to_string(),
                                    Some(AotValueType::F32) => "f32".to_string(),
                                    Some(AotValueType::F64) => "f64".to_string(),
                                    Some(AotValueType::Unknown) | None => "unknown".to_string(),
                                }
                            };

                            let ptr = Self::get_or_create_string_ptr(
                                module,
                                format_strings,
                                builder,
                                &type_name,
                            )?;
                            value_map.insert(*dst, ptr);
                            value_types.insert(*dst, AotValueType::String);
                        } else {
                            let ptr = Self::get_or_create_string_ptr(
                                module,
                                format_strings,
                                builder,
                                "unknown",
                            )?;
                            value_map.insert(*dst, ptr);
                            value_types.insert(*dst, AotValueType::String);
                        }
                    }
                    "print" | "println" => {
                        // Delegate all print behavior to the unified compiler path to keep
                        // option parsing and formatting consistent with interpreter semantics.
                        Self::compile_print_builtin(
                            builder,
                            module,
                            format_strings,
                            args,
                            value_map,
                            value_types,
                            const_strings,
                            const_bools,
                            const_nulls,
                            object_properties,
                            builtin_name == "println",
                        )?;

                        let zero = builder.ins().iconst(types::I64, 0);
                        value_map.insert(*dst, zero);
                        value_types.insert(*dst, AotValueType::Int);
                    }
                    CHECK_STACK => {
                        // See `adesh_runtime::stack`.
                        let bounds = adesh_runtime::stack::adesh_rt_stack_bounds.as_ptr();
                        let bounds = builder.ins().iconst(types::I64, bounds as i64);
                        let flags = MemFlags::trusted();
                        let low = builder.ins().load(types::I64, flags, bounds, 0);
                        let size = builder.ins().load(types::I64, flags, bounds, 8);
                        let here = builder.ins().get_stack_pointer(types::I64);
                        let above = builder.ins().isub(here, low);
                        let is_inside = builder.ins().icmp(IntCC::UnsignedLessThan, above, size);
                        let (ask, done) = (builder.create_block(), builder.create_block());
                        builder.set_cold_block(ask);
                        builder.append_block_param(done, types::I64);
                        let zero = builder.ins().iconst(types::I64, 0);
                        builder
                            .ins()
                            .brif(is_inside, done, &[zero.into()], ask, &[]);
                        builder.switch_to_block(ask);
                        builder.seal_block(ask);
                        let answer =
                            Self::call_runtime_fn_0(builder, module, "adesh_rt_stack_is_low")?;
                        builder.ins().jump(done, &[answer.into()]);
                        builder.switch_to_block(done);
                        builder.seal_block(done);
                        value_map.insert(*dst, builder.block_params(done)[0]);
                        value_types.insert(*dst, AotValueType::I64);
                    }
                    "__has_exception" => {
                        let result = Self::call_runtime_fn_0(builder, module, "jit_has_exception")?;
                        value_map.insert(*dst, result);
                        value_types.insert(*dst, AotValueType::I64);
                    }
                    "__get_exception" => {
                        let result = Self::call_runtime_fn_0(builder, module, "jit_get_exception")?;
                        value_map.insert(*dst, result);
                        value_types.insert(*dst, AotValueType::Handle);
                    }
                    "__clear_exception" => {
                        let result =
                            Self::call_runtime_fn_0(builder, module, "jit_clear_exception")?;
                        value_map.insert(*dst, result);
                        value_types.insert(*dst, AotValueType::I64);
                    }
                    "__throw" => {
                        let thrown = args.first().filter(|id| !const_nulls.contains(id));
                        let val = match thrown.and_then(|id| value_map.get(id).zip(Some(id))) {
                            Some((val, id)) => {
                                Self::box_mixed(builder, module, *val, value_types.get(id))?
                            }
                            None => Self::call_wrap_null(builder, module)?,
                        };
                        let result = Self::call_runtime_fn_1(builder, module, "jit_throw", val)?;
                        value_map.insert(*dst, result);
                        value_types.insert(*dst, AotValueType::I64);
                    }
                    name @ ("__explicit_int_op" | "__explicit_u64_op") => {
                        let mut words = Vec::with_capacity(3);
                        for id in args {
                            let value = *value_map
                                .get(id)
                                .ok_or_else(|| format!("Value {} not found", id))?;
                            words.push(match value_types.get(id) {
                                Some(
                                    AotValueType::U8
                                    | AotValueType::U16
                                    | AotValueType::U32
                                    | AotValueType::Bool,
                                ) => Self::to_i64_unsigned(builder, value),
                                _ => Self::to_i64_signed(builder, value),
                            });
                        }
                        let [a, b, code] = words[..] else {
                            return Err("malformed explicit integer operation".to_string());
                        };
                        let result = Self::call_runtime_fn_3(
                            builder,
                            module,
                            "aot_explicit_int_op",
                            a,
                            b,
                            code,
                        )?;
                        value_map.insert(*dst, result);
                        let ty = match name {
                            "__explicit_u64_op" => AotValueType::U64,
                            _ => AotValueType::I64,
                        };
                        value_types.insert(*dst, ty);
                    }
                    "clock" => {
                        let mut sig = module.make_signature();
                        sig.returns.push(AbiParam::new(types::F64));
                        let func_id = module
                            .declare_function("jit_clock", Linkage::Import, &sig)
                            .map_err(|e| format!("Failed to declare jit_clock: {}", e))?;
                        let local_func = module.declare_func_in_func(func_id, &mut builder.func);
                        let call = builder.ins().call(local_func, &[]);
                        let result = builder.inst_results(call)[0];
                        value_map.insert(*dst, result);
                        value_types.insert(*dst, AotValueType::F64);
                    }
                    "char" => {
                        // char(x): produce a runtime Char handle.
                        let handle = if let Some(&arg_id) = args.first() {
                            if let Some(s) = const_strings.get(&arg_id) {
                                let cp = s.chars().next().unwrap_or('\0') as i64;
                                let cp_val = builder.ins().iconst(types::I64, cp);
                                Self::call_runtime_fn_1(builder, module, "jit_wrap_char", cp_val)?
                            } else if let Some(&arg_val) = value_map.get(&arg_id) {
                                let arg_ty = value_types
                                    .get(&arg_id)
                                    .cloned()
                                    .unwrap_or(AotValueType::Unknown);
                                match arg_ty {
                                    AotValueType::String | AotValueType::Ptr => {
                                        Self::call_runtime_fn_1(
                                            builder,
                                            module,
                                            "jit_char_from_str",
                                            arg_val,
                                        )?
                                    }
                                    _ => Self::call_runtime_fn_1(
                                        builder,
                                        module,
                                        "jit_wrap_char",
                                        arg_val,
                                    )?,
                                }
                            } else {
                                let zero = builder.ins().iconst(types::I64, 0);
                                Self::call_runtime_fn_1(builder, module, "jit_wrap_char", zero)?
                            }
                        } else {
                            let zero = builder.ins().iconst(types::I64, 0);
                            Self::call_runtime_fn_1(builder, module, "jit_wrap_char", zero)?
                        };

                        value_map.insert(*dst, handle);
                        value_types.insert(*dst, AotValueType::Handle);
                    }
                    // Type conversion builtins - just pass through the value
                    "str" | "string" | "String" => {
                        let arg_id = args.get(0).copied();
                        if let Some(aid) = arg_id {
                            if let Some(arg_val) = value_map.get(&aid).copied() {
                                let arg_type =
                                    value_types.get(&aid).cloned().unwrap_or(AotValueType::Int);
                                let (arg_enc, type_tag) =
                                    Self::encode_typed_arg(builder, arg_val, &arg_type);
                                let tag_val = builder.ins().iconst(types::I64, type_tag);
                                let res = Self::call_runtime_fn_2(
                                    builder,
                                    module,
                                    "jit_to_string_typed",
                                    arg_enc,
                                    tag_val,
                                )?;
                                value_map.insert(*dst, res);
                                value_types.insert(*dst, AotValueType::Handle);
                            } else {
                                let zero = builder.ins().iconst(types::I64, 0);
                                value_map.insert(*dst, zero);
                                value_types.insert(*dst, AotValueType::Handle);
                            }
                        } else {
                            let zero = builder.ins().iconst(types::I64, 0);
                            value_map.insert(*dst, zero);
                            value_types.insert(*dst, AotValueType::Handle);
                        }
                    }
                    "i8" | "i16" | "i32" | "i64" | "i128" | "u8" | "u16" | "u32" | "u64"
                    | "u128" | "f32" | "f64" | "bool" => {
                        // Type conversion/cast: just use the input value
                        if !args.is_empty() {
                            if let Some(&arg_val) = value_map.get(&args[0]) {
                                // Boxed values carry handle bits, not IEEE bits.
                                let arg_val = if matches!(
                                    value_types.get(&args[0]),
                                    Some(AotValueType::Handle)
                                ) && matches!(builtin_name.as_str(), "f64" | "f32")
                                {
                                    let unboxed = Self::call_runtime_fn_1_ret_f64(
                                        builder,
                                        module,
                                        "jit_unwrap_f64",
                                        arg_val,
                                    )?;
                                    if builtin_name == "f32" {
                                        builder.ins().fdemote(types::F32, unboxed)
                                    } else {
                                        unboxed
                                    }
                                } else if matches!(
                                    value_types.get(&args[0]),
                                    Some(AotValueType::Handle)
                                ) && matches!(
                                    builtin_name.as_str(),
                                    "i8" | "i16" | "i32" | "i64" | "u8" | "u16" | "u32" | "u64"
                                ) {
                                    Self::call_runtime_fn_1(
                                        builder,
                                        module,
                                        "jit_unwrap_i64",
                                        arg_val,
                                    )?
                                } else {
                                    arg_val
                                };
                                value_map.insert(*dst, arg_val);
                                // Update type based on conversion
                                let new_type = match builtin_name.as_str() {
                                    "i8" => AotValueType::I8,
                                    "i16" => AotValueType::I16,
                                    "i32" => AotValueType::I32,
                                    "i64" => AotValueType::I64,
                                    "i128" => AotValueType::I128,
                                    "u8" => AotValueType::U8,
                                    "u16" => AotValueType::U16,
                                    "u32" => AotValueType::U32,
                                    "u64" => AotValueType::U64,
                                    "u128" => AotValueType::U128,
                                    "f64" => AotValueType::F64,
                                    "f32" => AotValueType::F32,
                                    "bool" => AotValueType::Bool,
                                    _ => AotValueType::Int,
                                };
                                value_types.insert(*dst, new_type);
                            } else {
                                // Argument not found, use 0
                                let result = builder.ins().iconst(types::I64, 0);
                                value_map.insert(*dst, result);
                            }
                        } else {
                            // No arguments, use 0
                            let result = builder.ins().iconst(types::I64, 0);
                            value_map.insert(*dst, result);
                        }
                    }
                    // Command-line argument builtins
                    "argc" => {
                        // Call jit_argc() which returns i64
                        let result = Self::call_runtime_fn_0(builder, module, "jit_argc")?;
                        value_map.insert(*dst, result);
                        value_types.insert(*dst, AotValueType::I64);
                    }
                    "argv" => {
                        // Call jit_argv() which returns a handle to an array
                        let result = Self::call_runtime_fn_0(builder, module, "jit_argv")?;
                        value_map.insert(*dst, result);
                        value_types.insert(*dst, AotValueType::Handle);
                    }
                    "arg" => {
                        // Call jit_arg(index) - takes one i64 argument, returns handle
                        if !args.is_empty() {
                            if let Some(&arg_val) = value_map.get(&args[0]) {
                                let result =
                                    Self::call_runtime_fn_1(builder, module, "jit_arg", arg_val)?;
                                value_map.insert(*dst, result);
                                value_types.insert(*dst, AotValueType::Handle);
                            } else {
                                let zero = builder.ins().iconst(types::I64, 0);
                                let result =
                                    Self::call_runtime_fn_1(builder, module, "jit_arg", zero)?;
                                value_map.insert(*dst, result);
                                value_types.insert(*dst, AotValueType::Handle);
                            }
                        } else {
                            // No arguments, get first arg (index 0)
                            let zero = builder.ins().iconst(types::I64, 0);
                            let result = Self::call_runtime_fn_1(builder, module, "jit_arg", zero)?;
                            value_map.insert(*dst, result);
                            value_types.insert(*dst, AotValueType::Handle);
                        }
                    }
                    "execName" => {
                        // Call jit_exec_name() which returns a handle to a string
                        let result = Self::call_runtime_fn_0(builder, module, "jit_exec_name")?;
                        value_map.insert(*dst, result);
                        value_types.insert(*dst, AotValueType::Handle);
                    }
                    "argsCount" => {
                        // Call jit_args_count() which returns i64
                        let result = Self::call_runtime_fn_0(builder, module, "jit_args_count")?;
                        value_map.insert(*dst, result);
                        value_types.insert(*dst, AotValueType::I64);
                    }
                    // Environment variable builtins
                    "env" => {
                        if !args.is_empty() {
                            if let Some(&arg_val) = value_map.get(&args[0]) {
                                let result =
                                    Self::call_runtime_fn_1(builder, module, "jit_env", arg_val)?;
                                value_map.insert(*dst, result);
                                value_types.insert(*dst, AotValueType::Handle);
                            } else {
                                let zero = builder.ins().iconst(types::I64, 0);
                                value_map.insert(*dst, zero);
                                value_types.insert(*dst, AotValueType::Handle);
                            }
                        } else {
                            let zero = builder.ins().iconst(types::I64, 0);
                            value_map.insert(*dst, zero);
                            value_types.insert(*dst, AotValueType::Handle);
                        }
                    }
                    "envGet" => {
                        let name_val = args.first().and_then(|id| value_map.get(id)).copied();
                        let default_val = args.get(1).and_then(|id| value_map.get(id)).copied();

                        if let Some(name) = name_val {
                            let res = Self::call_runtime_fn_1(builder, module, "jit_env", name)?;

                            if let Some(def) = default_val {
                                let is_zero = builder.ins().icmp_imm(IntCC::Equal, res, 0);
                                let final_res = builder.ins().select(is_zero, def, res);
                                value_map.insert(*dst, final_res);
                            } else {
                                value_map.insert(*dst, res);
                            }
                            value_types.insert(*dst, AotValueType::Handle);
                        } else {
                            let zero = builder.ins().iconst(types::I64, 0);
                            value_map.insert(*dst, zero);
                            value_types.insert(*dst, AotValueType::Handle);
                        }
                    }
                    "envHas" => {
                        if let Some(&name_val) = args.first().and_then(|id| value_map.get(id)) {
                            let res =
                                Self::call_runtime_fn_1(builder, module, "jit_env_has", name_val)?;
                            value_map.insert(*dst, res);
                            value_types.insert(*dst, AotValueType::Bool);
                        } else {
                            let zero = builder.ins().iconst(types::I64, 0);
                            value_map.insert(*dst, zero);
                            value_types.insert(*dst, AotValueType::Bool);
                        }
                    }
                    "envAll" => {
                        let res = Self::call_runtime_fn_0(builder, module, "jit_env_all")?;
                        value_map.insert(*dst, res);
                        value_types.insert(*dst, AotValueType::Handle);
                    }
                    "envFromFile" => {
                        let path_val = args.first().and_then(|id| value_map.get(id)).copied();
                        let res = if let Some(path) = path_val {
                            Self::call_runtime_fn_1(builder, module, "jit_env_from_file", path)?
                        } else {
                            let zero = builder.ins().iconst(types::I64, 0);
                            Self::call_runtime_fn_1(builder, module, "jit_env_from_file", zero)?
                        };
                        value_map.insert(*dst, res);
                        value_types.insert(*dst, AotValueType::Handle);
                    }
                    "envRuntimeGet" => {
                        if let Some(&name_val) = args.first().and_then(|id| value_map.get(id)) {
                            let res = Self::call_runtime_fn_1(
                                builder,
                                module,
                                "jit_env_runtime_get",
                                name_val,
                            )?;
                            value_map.insert(*dst, res);
                            value_types.insert(*dst, AotValueType::Handle);
                        } else {
                            let zero = builder.ins().iconst(types::I64, 0);
                            value_map.insert(*dst, zero);
                            value_types.insert(*dst, AotValueType::Handle);
                        }
                    }
                    "envRuntimeHas" => {
                        if let Some(&name_val) = args.first().and_then(|id| value_map.get(id)) {
                            let res = Self::call_runtime_fn_1(
                                builder,
                                module,
                                "jit_env_runtime_has",
                                name_val,
                            )?;
                            value_map.insert(*dst, res);
                            value_types.insert(*dst, AotValueType::Bool);
                        } else {
                            let zero = builder.ins().iconst(types::I64, 0);
                            value_map.insert(*dst, zero);
                            value_types.insert(*dst, AotValueType::Bool);
                        }
                    }
                    "envRuntimeAll" => {
                        let res = Self::call_runtime_fn_0(builder, module, "jit_env_runtime_all")?;
                        value_map.insert(*dst, res);
                        value_types.insert(*dst, AotValueType::Handle);
                    }
                    "envRuntimeLoad" => {
                        let obj_val = args.first().and_then(|id| value_map.get(id)).copied();
                        let overwrite_val = args.get(1).and_then(|id| value_map.get(id)).copied();

                        if let Some(obj) = obj_val {
                            let overwrite = overwrite_val
                                .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                            let res = Self::call_runtime_fn_2(
                                builder,
                                module,
                                "jit_env_runtime_load",
                                obj,
                                overwrite,
                            )?;
                            value_map.insert(*dst, res);
                            value_types.insert(*dst, AotValueType::Int);
                        } else {
                            let zero = builder.ins().iconst(types::I64, 0);
                            value_map.insert(*dst, zero);
                            value_types.insert(*dst, AotValueType::Int);
                        }
                    }
                    "parseArgs" => {
                        let res = Self::call_runtime_fn_0(builder, module, "jit_parse_args")?;
                        value_map.insert(*dst, res);
                        value_types.insert(*dst, AotValueType::Handle);
                    }
                    "argGet" => {
                        let name_val = args.first().and_then(|id| value_map.get(id)).copied();
                        let default_val = args.get(1).and_then(|id| value_map.get(id)).copied();

                        if let Some(name) = name_val {
                            let res =
                                Self::call_runtime_fn_1(builder, module, "jit_arg_get", name)?;
                            if let Some(def) = default_val {
                                let is_zero = builder.ins().icmp_imm(IntCC::Equal, res, 0);
                                let final_res = builder.ins().select(is_zero, def, res);
                                value_map.insert(*dst, final_res);
                            } else {
                                value_map.insert(*dst, res);
                            }
                        } else {
                            let zero = builder.ins().iconst(types::I64, 0);
                            value_map.insert(*dst, zero);
                        }
                        value_types.insert(*dst, AotValueType::Handle);
                    }
                    "argHas" => {
                        let name_val = args.first().and_then(|id| value_map.get(id)).copied();
                        if let Some(name) = name_val {
                            let res =
                                Self::call_runtime_fn_1(builder, module, "jit_arg_has", name)?;
                            value_map.insert(*dst, res);
                        } else {
                            let zero = builder.ins().iconst(types::I64, 0);
                            value_map.insert(*dst, zero);
                        }
                        value_types.insert(*dst, AotValueType::Bool);
                    }
                    "argsSlice" => {
                        let start_val = args.first().and_then(|id| value_map.get(id)).copied();
                        if let Some(start) = start_val {
                            let res =
                                Self::call_runtime_fn_1(builder, module, "jit_args_slice", start)?;
                            value_map.insert(*dst, res);
                        } else {
                            let zero = builder.ins().iconst(types::I64, 0);
                            let res =
                                Self::call_runtime_fn_1(builder, module, "jit_args_slice", zero)?;
                            value_map.insert(*dst, res);
                        }
                        value_types.insert(*dst, AotValueType::Handle);
                    }
                    "argsJoin" => {
                        let sep_val = args.first().and_then(|id| value_map.get(id)).copied();
                        if let Some(sep) = sep_val {
                            let res =
                                Self::call_runtime_fn_1(builder, module, "jit_args_join", sep)?;
                            value_map.insert(*dst, res);
                        } else {
                            let zero = builder.ins().iconst(types::I64, 0);
                            let res =
                                Self::call_runtime_fn_1(builder, module, "jit_args_join", zero)?;
                            value_map.insert(*dst, res);
                        }
                        value_types.insert(*dst, AotValueType::Handle);
                    }
                    "strong_count" => {
                        let handle_val = args
                            .first()
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let sc = Self::call_runtime_fn_1(
                            builder,
                            module,
                            "adesh_rt_arc_strong_count",
                            handle_val,
                        )?;
                        value_map.insert(*dst, sc);
                        value_types.insert(*dst, AotValueType::I64);
                    }
                    "weak_count" => {
                        let handle_val = args
                            .first()
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let wc = Self::call_runtime_fn_1(
                            builder,
                            module,
                            "adesh_rt_arc_weak_count",
                            handle_val,
                        )?;
                        value_map.insert(*dst, wc);
                        value_types.insert(*dst, AotValueType::I64);
                    }
                    "is_alive" => {
                        let handle_val = args
                            .first()
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let sc = Self::call_runtime_fn_1(
                            builder,
                            module,
                            "adesh_rt_arc_strong_count",
                            handle_val,
                        )?;
                        let is_gt_zero = builder.ins().icmp_imm(IntCC::SignedGreaterThan, sc, 0);
                        let res = builder.ins().uextend(types::I64, is_gt_zero);
                        value_map.insert(*dst, res);
                        value_types.insert(*dst, AotValueType::Bool);
                    }
                    "upgrade" => {
                        let handle_val = args
                            .first()
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let final_res = Self::emit_arc_clone_if_alive(builder, module, handle_val)?;
                        value_map.insert(*dst, final_res);
                        value_types.insert(*dst, AotValueType::Handle);
                    }

                    "argsIndexOf" => {
                        let val = args.first().and_then(|id| value_map.get(id)).copied();
                        if let Some(v) = val {
                            let res =
                                Self::call_runtime_fn_1(builder, module, "jit_args_index_of", v)?;
                            value_map.insert(*dst, res);
                        } else {
                            let res = builder.ins().iconst(types::I64, -1);
                            value_map.insert(*dst, res);
                        }
                        value_types.insert(*dst, AotValueType::I64);
                    }

                    "str_concat" | "concat" => {
                        // String concatenation for template literals
                        // Pass type tags so the runtime knows how to interpret each value
                        // Type tags: 0=int, 1=float, 2=string/ptr, 3=bool, 4=handle
                        let type_tag = |t: &AotValueType| -> i64 {
                            match t {
                                AotValueType::F64 | AotValueType::F32 | AotValueType::Float => 1,
                                AotValueType::String | AotValueType::Ptr => 2,
                                AotValueType::Bool => 3,
                                AotValueType::Handle => 4,
                                _ => 0, // int/unknown
                            }
                        };

                        if args.is_empty() {
                            // Empty string
                            let zero = builder.ins().iconst(types::I64, 0);
                            let tag_str = builder.ins().iconst(types::I64, 2);
                            let mut sig = module.make_signature();
                            sig.params.push(AbiParam::new(types::I64));
                            sig.params.push(AbiParam::new(types::I64));
                            sig.returns.push(AbiParam::new(types::I64));
                            let func_id = module
                                .declare_function(
                                    "jit_to_string_typed",
                                    cranelift_module::Linkage::Import,
                                    &sig,
                                )
                                .map_err(|e| {
                                    format!("Failed to declare jit_to_string_typed: {}", e)
                                })?;
                            let func_ref = module.declare_func_in_func(func_id, builder.func);
                            let call = builder.ins().call(func_ref, &[zero, tag_str]);
                            let res = builder.inst_results(call)[0];
                            value_map.insert(*dst, res);
                            value_types.insert(*dst, AotValueType::Handle);
                        } else if args.len() == 1 {
                            let arg_id = args[0];
                            if let Some(arg_val) = value_map.get(&arg_id).copied() {
                                let arg_type = value_types
                                    .get(&arg_id)
                                    .cloned()
                                    .unwrap_or(AotValueType::Int);
                                let arg_ty = builder.func.dfg.value_type(arg_val);
                                let arg_val_converted = if arg_ty == types::F64
                                    || arg_ty == types::F32
                                    || matches!(
                                        arg_type,
                                        AotValueType::F64 | AotValueType::F32 | AotValueType::Float
                                    ) {
                                    let f64_val = Self::to_f64(builder, arg_val);
                                    let slot = builder.create_sized_stack_slot(StackSlotData::new(
                                        StackSlotKind::ExplicitSlot,
                                        8,
                                        8,
                                    ));
                                    builder.ins().stack_store(f64_val, slot, 0);
                                    builder.ins().stack_load(types::I64, slot, 0)
                                } else {
                                    Self::to_i64_unsigned(builder, arg_val)
                                };

                                let tag_val = builder.ins().iconst(types::I64, type_tag(&arg_type));
                                let mut sig = module.make_signature();
                                sig.params.push(AbiParam::new(types::I64));
                                sig.params.push(AbiParam::new(types::I64));
                                sig.returns.push(AbiParam::new(types::I64));
                                let func_id = module
                                    .declare_function(
                                        "jit_to_string_typed",
                                        cranelift_module::Linkage::Import,
                                        &sig,
                                    )
                                    .map_err(|e| {
                                        format!("Failed to declare jit_to_string_typed: {}", e)
                                    })?;
                                let func_ref = module.declare_func_in_func(func_id, builder.func);
                                let call =
                                    builder.ins().call(func_ref, &[arg_val_converted, tag_val]);
                                let res = builder.inst_results(call)[0];
                                value_map.insert(*dst, res);
                                value_types.insert(*dst, AotValueType::Handle);
                            } else {
                                let zero = builder.ins().iconst(types::I64, 0);
                                value_map.insert(*dst, zero);
                            }
                        } else {
                            // Multiple arguments: chain pairwise
                            let cur_val = value_map.get(&args[0]).copied();
                            let mut cur_tag = type_tag(
                                &value_types
                                    .get(&args[0])
                                    .cloned()
                                    .unwrap_or(AotValueType::Int),
                            );

                            let mut sig = module.make_signature();
                            sig.params.push(AbiParam::new(types::I64)); // left value
                            sig.params.push(AbiParam::new(types::I64)); // left type tag
                            sig.params.push(AbiParam::new(types::I64)); // right value
                            sig.params.push(AbiParam::new(types::I64)); // right type tag
                            sig.returns.push(AbiParam::new(types::I64)); // result handle

                            let func_id = module
                                .declare_function(
                                    "jit_str_concat_typed",
                                    cranelift_module::Linkage::Import,
                                    &sig,
                                )
                                .map_err(|e| {
                                    format!("Failed to declare jit_str_concat_typed: {}", e)
                                })?;
                            let func_ref = module.declare_func_in_func(func_id, builder.func);

                            let mut success = true;
                            if let Some(mut acc_val) = cur_val {
                                for next_id in &args[1..] {
                                    if let Some(next_val) = value_map.get(next_id).copied() {
                                        let next_type = value_types
                                            .get(next_id)
                                            .cloned()
                                            .unwrap_or(AotValueType::Int);
                                        let next_tag = type_tag(&next_type);

                                        let next_ty = builder.func.dfg.value_type(next_val);
                                        let next_val_converted = if next_ty == types::F64
                                            || next_ty == types::F32
                                            || matches!(
                                                next_type,
                                                AotValueType::F64
                                                    | AotValueType::F32
                                                    | AotValueType::Float
                                            ) {
                                            let f64_val = Self::to_f64(builder, next_val);
                                            let slot = builder.create_sized_stack_slot(
                                                StackSlotData::new(
                                                    StackSlotKind::ExplicitSlot,
                                                    8,
                                                    8,
                                                ),
                                            );
                                            builder.ins().stack_store(f64_val, slot, 0);
                                            builder.ins().stack_load(types::I64, slot, 0)
                                        } else {
                                            Self::to_i64_unsigned(builder, next_val)
                                        };

                                        let acc_ty = builder.func.dfg.value_type(acc_val);
                                        let acc_val_converted =
                                            if acc_ty == types::F64 || acc_ty == types::F32 {
                                                let f64_val = Self::to_f64(builder, acc_val);
                                                let slot = builder.create_sized_stack_slot(
                                                    StackSlotData::new(
                                                        StackSlotKind::ExplicitSlot,
                                                        8,
                                                        8,
                                                    ),
                                                );
                                                builder.ins().stack_store(f64_val, slot, 0);
                                                builder.ins().stack_load(types::I64, slot, 0)
                                            } else {
                                                Self::to_i64_unsigned(builder, acc_val)
                                            };

                                        let l_tag = builder.ins().iconst(types::I64, cur_tag);
                                        let r_tag = builder.ins().iconst(types::I64, next_tag);
                                        let call = builder.ins().call(
                                            func_ref,
                                            &[acc_val_converted, l_tag, next_val_converted, r_tag],
                                        );
                                        acc_val = builder.inst_results(call)[0];
                                        cur_tag = 4; // Subsequent intermediate results are handles
                                    } else {
                                        success = false;
                                        break;
                                    }
                                }
                                if success {
                                    value_map.insert(*dst, acc_val);
                                    value_types.insert(*dst, AotValueType::Handle);
                                } else {
                                    let zero = builder.ins().iconst(types::I64, 0);
                                    value_map.insert(*dst, zero);
                                }
                            } else {
                                let zero = builder.ins().iconst(types::I64, 0);
                                value_map.insert(*dst, zero);
                            }
                        }
                    }
                    "format" => {
                        // Format value with format spec (for template literals like ${val:spec})
                        if args.len() >= 2 {
                            let value_id = args[0];
                            let spec_id = args[1];
                            let value_val = value_map.get(&value_id).copied();
                            let spec_val = value_map.get(&spec_id).copied();

                            if let (Some(val), Some(spec)) = (value_val, spec_val) {
                                let val_type = value_types
                                    .get(&value_id)
                                    .cloned()
                                    .unwrap_or(AotValueType::Int);
                                let (val_arg, type_tag) =
                                    Self::encode_typed_arg(builder, val, &val_type);
                                let tag_val = builder.ins().iconst(types::I64, type_tag);

                                let mut sig = module.make_signature();
                                sig.params.push(AbiParam::new(types::I64)); // value
                                sig.params.push(AbiParam::new(types::I64)); // type tag
                                sig.params.push(AbiParam::new(types::I64)); // spec (ptr/handle)
                                sig.returns.push(AbiParam::new(types::I64)); // result handle

                                let func_id = module
                                    .declare_function(
                                        "jit_format_value_typed",
                                        cranelift_module::Linkage::Import,
                                        &sig,
                                    )
                                    .map_err(|e| {
                                        format!("Failed to declare jit_format_value_typed: {}", e)
                                    })?;
                                let func_ref = module.declare_func_in_func(func_id, builder.func);
                                let call = builder.ins().call(func_ref, &[val_arg, tag_val, spec]);
                                let res = builder.inst_results(call)[0];
                                value_map.insert(*dst, res);
                                value_types.insert(*dst, AotValueType::Handle);
                            } else {
                                let zero = builder.ins().iconst(types::I64, 0);
                                value_map.insert(*dst, zero);
                            }
                        } else {
                            let zero = builder.ins().iconst(types::I64, 0);
                            value_map.insert(*dst, zero);
                        }
                    }
                    "assert" => {
                        if !args.is_empty() {
                            let cond_id = args[0];
                            if let Some(c_val) = value_map.get(&cond_id).copied() {
                                let cond_type = value_types
                                    .get(&cond_id)
                                    .cloned()
                                    .unwrap_or(AotValueType::Bool);
                                let (c_arg, c_tag) =
                                    Self::encode_typed_arg(builder, c_val, &cond_type);
                                let (m_arg, m_tag) = if args.len() > 1 {
                                    let msg_id = args[1];
                                    if let Some(mv) = value_map.get(&msg_id).copied() {
                                        let msg_type = value_types
                                            .get(&msg_id)
                                            .cloned()
                                            .unwrap_or(AotValueType::String);
                                        Self::encode_typed_arg(builder, mv, &msg_type)
                                    } else {
                                        (builder.ins().iconst(types::I64, 0), 0i64)
                                    }
                                } else {
                                    (builder.ins().iconst(types::I64, 0), 0i64)
                                };

                                let c_tag_val = builder.ins().iconst(types::I64, c_tag);
                                let m_tag_val = builder.ins().iconst(types::I64, m_tag);
                                let res = Self::call_runtime_fn_4(
                                    builder,
                                    module,
                                    "jit_assert",
                                    c_arg,
                                    c_tag_val,
                                    m_arg,
                                    m_tag_val,
                                )?;
                                value_map.insert(*dst, res);
                                value_types.insert(*dst, AotValueType::Handle);
                            } else {
                                let zero = builder.ins().iconst(types::I64, 0);
                                value_map.insert(*dst, zero);
                            }
                        } else {
                            let zero = builder.ins().iconst(types::I64, 0);
                            value_map.insert(*dst, zero);
                        }
                    }
                    "assert_eq" | "assert_ne" => {
                        let fn_name = if builtin_name == "assert_eq" {
                            "jit_assert_eq"
                        } else {
                            "jit_assert_ne"
                        };
                        if args.len() >= 2 {
                            let l_id = args[0];
                            let r_id = args[1];
                            let l_val = value_map.get(&l_id).copied();
                            let r_val = value_map.get(&r_id).copied();
                            if let (Some(lv), Some(rv)) = (l_val, r_val) {
                                let l_type =
                                    value_types.get(&l_id).cloned().unwrap_or(AotValueType::Int);
                                let r_type =
                                    value_types.get(&r_id).cloned().unwrap_or(AotValueType::Int);

                                let (l_arg, l_tag) = Self::encode_typed_arg(builder, lv, &l_type);
                                let (r_arg, r_tag) = Self::encode_typed_arg(builder, rv, &r_type);

                                let l_tag_val = builder.ins().iconst(types::I64, l_tag);
                                let r_tag_val = builder.ins().iconst(types::I64, r_tag);
                                let res = Self::call_runtime_fn_4(
                                    builder, module, fn_name, l_arg, l_tag_val, r_arg, r_tag_val,
                                )?;
                                value_map.insert(*dst, res);
                                value_types.insert(*dst, AotValueType::Handle);
                            } else {
                                let zero = builder.ins().iconst(types::I64, 0);
                                value_map.insert(*dst, zero);
                            }
                        } else {
                            let zero = builder.ins().iconst(types::I64, 0);
                            value_map.insert(*dst, zero);
                        }
                    }
                    "div" => {
                        // Polymorphic division - returns float
                        if args.len() >= 2 {
                            if let (Some(&left), Some(&right)) =
                                (value_map.get(&args[0]), value_map.get(&args[1]))
                            {
                                // Convert both operands to f64 (unboxing runtime handles first)
                                let left_f64 = if matches!(
                                    value_types.get(&args[0]),
                                    Some(AotValueType::Handle)
                                ) {
                                    Self::call_runtime_fn_1_ret_f64(
                                        builder,
                                        module,
                                        "jit_unwrap_f64",
                                        left,
                                    )?
                                } else {
                                    Self::to_f64(builder, left)
                                };
                                let right_f64 = if matches!(
                                    value_types.get(&args[1]),
                                    Some(AotValueType::Handle)
                                ) {
                                    Self::call_runtime_fn_1_ret_f64(
                                        builder,
                                        module,
                                        "jit_unwrap_f64",
                                        right,
                                    )?
                                } else {
                                    Self::to_f64(builder, right)
                                };
                                // Perform float division
                                let result = builder.ins().fdiv(left_f64, right_f64);
                                value_map.insert(*dst, result);
                                value_types.insert(*dst, AotValueType::F64);
                            } else {
                                let result = builder.ins().f64const(0.0);
                                value_map.insert(*dst, result);
                                value_types.insert(*dst, AotValueType::F64);
                            }
                        } else {
                            let result = builder.ins().f64const(0.0);
                            value_map.insert(*dst, result);
                            value_types.insert(*dst, AotValueType::F64);
                        }
                    }
                    "__float_mod" => {
                        let mut bits = Vec::with_capacity(2);
                        for arg in args {
                            let value = *value_map
                                .get(arg)
                                .ok_or_else(|| format!("Value {arg} not found"))?;
                            let value =
                                if matches!(value_types.get(arg), Some(AotValueType::Handle)) {
                                    Self::call_runtime_fn_1_ret_f64(
                                        builder,
                                        module,
                                        "jit_unwrap_f64",
                                        value,
                                    )?
                                } else {
                                    Self::to_f64(builder, value)
                                };
                            bits.push(builder.ins().bitcast(types::I64, MemFlags::new(), value));
                        }
                        let result = Self::call_runtime_fn_2(
                            builder,
                            module,
                            "aot_float_mod_bits",
                            bits[0],
                            bits[1],
                        )?;
                        let result = builder.ins().bitcast(types::F64, MemFlags::new(), result);
                        value_map.insert(*dst, result);
                        value_types.insert(*dst, AotValueType::F64);
                    }
                    "int_div" => {
                        // Integer division - returns int (floor of division)
                        if args.len() >= 2 {
                            if let (Some(&left), Some(&right)) =
                                (value_map.get(&args[0]), value_map.get(&args[1]))
                            {
                                let left_i64 = Self::to_i64_signed(builder, left);
                                let right_i64 = Self::to_i64_signed(builder, right);
                                // Perform signed integer division
                                let result = builder.ins().sdiv(left_i64, right_i64);
                                value_map.insert(*dst, result);
                                value_types.insert(*dst, AotValueType::I64);
                            } else {
                                let result = builder.ins().iconst(types::I64, 0);
                                value_map.insert(*dst, result);
                                value_types.insert(*dst, AotValueType::I64);
                            }
                        } else {
                            let result = builder.ins().iconst(types::I64, 0);
                            value_map.insert(*dst, result);
                            value_types.insert(*dst, AotValueType::I64);
                        }
                    }
                    name if name.starts_with("input.") || name == "input" => {
                        let name_c_str = format!("{}\0", name);
                        let name_sym = format!("__jit_bname_{}", name.replace('.', "_"));
                        let name_data_id = module
                            .declare_data(&name_sym, cranelift_module::Linkage::Local, true, false)
                            .map_err(|e| format!("Failed to declare builtin name data: {}", e))?;
                        let mut data_desc = DataDescription::new();
                        data_desc.define(name_c_str.into_bytes().into_boxed_slice());
                        let _ = module.define_data(name_data_id, &data_desc);
                        let name_global = module.declare_data_in_func(name_data_id, builder.func);
                        let name_ptr = builder.ins().global_value(types::I64, name_global);

                        let a0 = args
                            .get(0)
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let a1 = args
                            .get(1)
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let a2 = args
                            .get(2)
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let a3 = args
                            .get(3)
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let a4 = args
                            .get(4)
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let argc = builder.ins().iconst(types::I64, args.len() as i64);

                        let handle = Self::call_runtime_fn_7(
                            builder,
                            module,
                            "jit_runtime_call_input_builtin",
                            name_ptr,
                            a0,
                            a1,
                            a2,
                            a3,
                            a4,
                            argc,
                        )?;
                        value_map.insert(*dst, handle);
                        value_types.insert(*dst, AotValueType::Handle);
                    }
                    "array_to_dynamic" => {
                        let arr = args
                            .get(0)
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let ty = args
                            .get(1)
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let cap = args
                            .get(2)
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let handle = Self::call_runtime_fn_3(
                            builder,
                            module,
                            "jit_array_to_dynamic",
                            arr,
                            ty,
                            cap,
                        )?;
                        value_map.insert(*dst, handle);
                        value_types.insert(*dst, AotValueType::Handle);
                    }
                    "array_to_fixed" => {
                        let arr = args
                            .get(0)
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let ty = args
                            .get(1)
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let cap = args
                            .get(2)
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let handle = Self::call_runtime_fn_3(
                            builder,
                            module,
                            "jit_array_to_fixed",
                            arr,
                            ty,
                            cap,
                        )?;
                        value_map.insert(*dst, handle);
                        value_types.insert(*dst, AotValueType::Handle);
                    }
                    "array_to_fixed_raw" => {
                        let arr = args
                            .get(0)
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let ty = args
                            .get(1)
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let cap = args
                            .get(2)
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let handle = Self::call_runtime_fn_3(
                            builder,
                            module,
                            "jit_array_to_fixed_raw",
                            arr,
                            ty,
                            cap,
                        )?;
                        value_map.insert(*dst, handle);
                        value_types.insert(*dst, AotValueType::Handle);
                    }
                    "array_to_raw" => {
                        let arr = args
                            .get(0)
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let ty = args
                            .get(1)
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let handle =
                            Self::call_runtime_fn_2(builder, module, "jit_array_to_raw", arr, ty)?;
                        value_map.insert(*dst, handle);
                        value_types.insert(*dst, AotValueType::Handle);
                    }
                    "set_index" => {
                        // Pointer fast path: raw pointers index the
                        // validated shared heap with element semantics,
                        // mirroring the interpreter and the Cranelift JIT.
                        // Managed values (arrays/objects) keep the generic
                        // bridge path below.
                        if args.len() >= 3
                            && matches!(value_types.get(&args[0]), Some(AotValueType::Ptr))
                        {
                            let ptr = value_map.get(&args[0]).copied().ok_or_else(|| {
                                format!("set_index pointer value {} missing", args[0])
                            })?;
                            let idx = value_map.get(&args[1]).copied().ok_or_else(|| {
                                format!("set_index index value {} missing", args[1])
                            })?;
                            let val = value_map
                                .get(&args[2])
                                .copied()
                                .ok_or_else(|| format!("set_index value {} missing", args[2]))?;
                            let res = Self::call_runtime_fn_3(
                                builder,
                                module,
                                "jit_ptr_set_index",
                                ptr,
                                idx,
                                val,
                            )?;
                            value_map.insert(*dst, res);
                            value_types.insert(*dst, AotValueType::Ptr);
                            return Ok(());
                        }
                        let arr = args
                            .get(0)
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let idx = args
                            .get(1)
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let val = args
                            .get(2)
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let val_type = args.get(2).and_then(|id| value_types.get(id));
                        let val = Self::bridge_word(builder, module, val, val_type)?;
                        let handle = Self::call_runtime_fn_3(
                            builder,
                            module,
                            "jit_set_index",
                            arr,
                            idx,
                            val,
                        )?;
                        value_map.insert(*dst, handle);
                        value_types.insert(*dst, AotValueType::Handle);
                    }
                    "get_index" | "array_get" => {
                        // Pointer fast path (see "set_index"): raw pointers
                        // load elements from the validated shared heap. The
                        // result is a managed handle so downstream builtins
                        // keep working in the managed-value world; raw
                        // arithmetic unwraps it via `jit_unwrap_i64`.
                        if args.len() >= 2
                            && matches!(value_types.get(&args[0]), Some(AotValueType::Ptr))
                        {
                            let ptr = value_map.get(&args[0]).copied().ok_or_else(|| {
                                format!("get_index pointer value {} missing", args[0])
                            })?;
                            let idx = value_map.get(&args[1]).copied().ok_or_else(|| {
                                format!("get_index index value {} missing", args[1])
                            })?;
                            let handle = Self::call_runtime_fn_2(
                                builder,
                                module,
                                "jit_ptr_get_index",
                                ptr,
                                idx,
                            )?;
                            value_map.insert(*dst, handle);
                            value_types.insert(*dst, AotValueType::Handle);
                            return Ok(());
                        }
                        let arr = args
                            .get(0)
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let idx = args
                            .get(1)
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let handle =
                            Self::call_runtime_fn_2(builder, module, "jit_get_index", arr, idx)?;
                        value_map.insert(*dst, handle);
                        value_types.insert(*dst, AotValueType::Handle);
                    }
                    "__to_integer" | "__to_float" => {
                        let is_float = builtin_name == "__to_float";
                        let mut operand = |index: usize| {
                            let known = args.get(index).and_then(|id| value_map.get(id)).copied();
                            known.unwrap_or_else(|| builder.ins().iconst(types::I64, 0))
                        };
                        let (value, how) = (operand(0), operand(1));
                        let ty = args.first().and_then(|id| value_types.get(id));
                        let is_number = builder.func.dfg.value_type(value).is_float();
                        // The conversion of a number follows.
                        let number = match ty {
                            _ if is_number && is_float => value,
                            _ if is_number => {
                                let wide = Self::to_f64(builder, value);
                                builder.ins().fcvt_to_sint_sat(types::I64, wide)
                            }
                            Some(
                                AotValueType::Handle
                                | AotValueType::BigInt
                                | AotValueType::U128
                                | AotValueType::I128,
                            )
                            | None => {
                                let word = Self::call_runtime_fn_2(
                                    builder,
                                    module,
                                    "jit_to_number",
                                    value,
                                    how,
                                )?;
                                if is_float {
                                    builder.ins().bitcast(types::F64, MemFlags::new(), word)
                                } else {
                                    word
                                }
                            }
                            // The word of a parameter without annotation may
                            // be a handle all the same.
                            Some(AotValueType::Int) => {
                                Self::integer_or_number(builder, module, value, how, is_float)?
                            }
                            Some(_) if is_float => {
                                let word = Self::to_i64_unsigned(builder, value);
                                builder.ins().fcvt_from_sint(types::F64, word)
                            }
                            Some(_) => value,
                        };
                        value_map.insert(*dst, number);
                        let ty = if is_float {
                            AotValueType::Float
                        } else {
                            AotValueType::Int
                        };
                        value_types.insert(*dst, ty);
                    }
                    "__bigint_low_word" => {
                        // Explicit casts wrap. The low word of a BigInt is the
                        // two's-complement bits a later mask narrows.
                        let value = args
                            .first()
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let word =
                            Self::call_runtime_fn_1(builder, module, "jit_bigint_low_word", value)?;
                        value_map.insert(*dst, word);
                        value_types.insert(*dst, AotValueType::Int);
                    }
                    "count_or_field" => {
                        let mut operand = |index: usize| {
                            let known = args.get(index).and_then(|id| value_map.get(id)).copied();
                            known.unwrap_or_else(|| builder.ins().iconst(types::I64, 0))
                        };
                        let (target, name, query) = (operand(0), operand(1), operand(2));
                        let word = Self::call_runtime_fn_3(
                            builder,
                            module,
                            "jit_count_or_field",
                            target,
                            name,
                            query,
                        )?;
                        value_map.insert(*dst, word);
                        value_types.insert(*dst, AotValueType::Handle);
                    }
                    "unwrap_i64" => {
                        let handle = args
                            .get(0)
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let raw =
                            Self::call_runtime_fn_1(builder, module, "jit_unwrap_i64", handle)?;
                        value_map.insert(*dst, raw);
                        value_types.insert(*dst, AotValueType::Int);
                    }
                    "unwrap_f64" => {
                        let handle = args
                            .get(0)
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let raw = Self::call_runtime_fn_1_ret_f64(
                            builder,
                            module,
                            "jit_unwrap_f64",
                            handle,
                        )?;
                        value_map.insert(*dst, raw);
                        value_types.insert(*dst, AotValueType::F64);
                    }
                    "first" => {
                        let arr = args
                            .get(0)
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let handle = Self::call_runtime_fn_1(builder, module, "jit_first", arr)?;
                        value_map.insert(*dst, handle);
                        value_types.insert(*dst, AotValueType::Handle);
                    }
                    "last" => {
                        let arr = args
                            .get(0)
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let handle = Self::call_runtime_fn_1(builder, module, "jit_last", arr)?;
                        value_map.insert(*dst, handle);
                        value_types.insert(*dst, AotValueType::Handle);
                    }
                    "len" | "length" => {
                        let arr = args
                            .get(0)
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let symbol = if builtin_name == "len" {
                            "jit_len"
                        } else {
                            "jit_length"
                        };
                        let res = Self::call_runtime_fn_1(builder, module, symbol, arr)?;
                        value_map.insert(*dst, res);
                        value_types.insert(*dst, AotValueType::Int);
                    }
                    "capacity" => {
                        let arr = args
                            .get(0)
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let res = Self::call_runtime_fn_1(builder, module, "jit_capacity", arr)?;
                        value_map.insert(*dst, res);
                        value_types.insert(*dst, AotValueType::Int);
                    }
                    "metadata_size" => {
                        let arr = args
                            .get(0)
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let res =
                            Self::call_runtime_fn_1(builder, module, "jit_metadata_size", arr)?;
                        value_map.insert(*dst, res);
                        value_types.insert(*dst, AotValueType::Int);
                    }
                    "push" | "append" => {
                        let arr = args
                            .get(0)
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let val = args
                            .get(1)
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let val_type = args.get(1).and_then(|id| value_types.get(id));
                        let val = Self::bridge_word(builder, module, val, val_type)?;
                        let handle =
                            Self::call_runtime_fn_2(builder, module, "jit_push", arr, val)?;
                        value_map.insert(*dst, handle);
                        value_types.insert(*dst, AotValueType::Handle);
                    }
                    "pop" => {
                        let arr = args
                            .get(0)
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let handle = Self::call_runtime_fn_1(builder, module, "jit_pop", arr)?;
                        value_map.insert(*dst, handle);
                        value_types.insert(*dst, AotValueType::Handle);
                    }
                    "is_null" => {
                        let arg_val = args
                            .get(0)
                            .and_then(|id| value_map.get(id))
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let is_null_val =
                            Self::call_runtime_fn_1(builder, module, "jit_is_null", arg_val)?;
                        value_map.insert(*dst, is_null_val);
                        value_types.insert(*dst, AotValueType::Bool);
                    }
                    "null_coalesce" => {
                        // null_coalesce(left, right): return left if not null, otherwise right.
                        // Must distinguish null (Ptr=0 or Handle->Null) from other falsy values
                        // like false (Bool=0) or 0 (Int=0).
                        if args.len() >= 2 {
                            let left_id = args[0];
                            let right_id = args[1];

                            let left_val = value_map
                                .get(&left_id)
                                .copied()
                                .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                            let right_val = value_map
                                .get(&right_id)
                                .copied()
                                .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                            let left_type = value_types
                                .get(&left_id)
                                .cloned()
                                .unwrap_or(AotValueType::Int);

                            // A word without a known type may be null, and the
                            // two sides may be of different types.
                            if matches!(left_type, AotValueType::Int | AotValueType::Handle) {
                                let left = Self::box_mixed(
                                    builder,
                                    module,
                                    left_val,
                                    value_types.get(&left_id),
                                )?;
                                let is_null =
                                    Self::call_runtime_fn_1(builder, module, "jit_is_null", left)?;
                                let right = if MixedValues::kind(
                                    value_types.get(&right_id),
                                    const_nulls.contains(&right_id),
                                ) == MixedValues::OTHER
                                {
                                    Self::to_i64_unsigned(builder, right_val)
                                } else {
                                    Self::box_mixed(
                                        builder,
                                        module,
                                        right_val,
                                        value_types.get(&right_id),
                                    )?
                                };
                                let result = builder.ins().select(is_null, right, left);
                                value_map.insert(*dst, result);
                                value_types.insert(*dst, AotValueType::Handle);
                                return Ok(());
                            }

                            let is_null = match left_type {
                                AotValueType::Ptr => {
                                    // Ptr type: value 0 means null
                                    builder.ins().icmp_imm(IntCC::Equal, left_val, 0)
                                }
                                AotValueType::Handle => {
                                    // Handle type: call jit_is_null to check for Null handle
                                    let is_null_val = Self::call_runtime_fn_1(
                                        builder,
                                        module,
                                        "jit_is_null",
                                        left_val,
                                    )?;
                                    builder.ins().icmp_imm(IntCC::NotEqual, is_null_val, 0)
                                }
                                _ => {
                                    // Other types (Int, Bool, etc.): never null,
                                    // even if the raw value is 0 (e.g. false or integer 0)
                                    builder.ins().iconst(types::I8, 0)
                                }
                            };

                            let result = builder.ins().select(is_null, right_val, left_val);
                            value_map.insert(*dst, result);

                            // Result type: prefer right side type (conservative fallback)
                            let right_type = value_types
                                .get(&right_id)
                                .cloned()
                                .unwrap_or(AotValueType::Int);
                            value_types.insert(*dst, right_type);
                        } else {
                            let zero = builder.ins().iconst(types::I64, 0);
                            value_map.insert(*dst, zero);
                            value_types.insert(*dst, AotValueType::Ptr);
                        }
                    }
                    "call_indirect" => {
                        // Indirect function / closure call: args[0] is either a closure
                        // handle from jit_make_closure or a CStr function name pointer.
                        if args.is_empty() {
                            let zero = builder.ins().iconst(types::I64, 0);
                            value_map.insert(*dst, zero);
                            value_types.insert(*dst, AotValueType::Ptr);
                        } else {
                            let callee_val = value_map
                                .get(&args[0])
                                .copied()
                                .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                            let mut packed_args: Vec<Value> = Vec::with_capacity(args.len() - 1);
                            for id in args.iter().skip(1) {
                                let raw = value_map
                                    .get(id)
                                    .copied()
                                    .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                                let packed = match value_types.get(id) {
                                    // The address of a text looks like a number.
                                    Some(AotValueType::String) => {
                                        Self::call_wrap_str(builder, module, raw)?
                                    }
                                    ty => {
                                        let word = Self::bridge_word(builder, module, raw, ty)?;
                                        Self::to_i64_unsigned(builder, word)
                                    }
                                };
                                packed_args.push(packed);
                            }

                            let args_ptr = if packed_args.is_empty() {
                                builder.ins().iconst(types::I64, 0)
                            } else {
                                let slot = builder.create_sized_stack_slot(StackSlotData::new(
                                    StackSlotKind::ExplicitSlot,
                                    (packed_args.len() * 8) as u32,
                                    8,
                                ));
                                let ptr = builder.ins().stack_addr(types::I64, slot, 0);
                                for (i, arg_i64) in packed_args.iter().enumerate() {
                                    builder.ins().store(
                                        MemFlags::new(),
                                        *arg_i64,
                                        ptr,
                                        (i * 8) as i32,
                                    );
                                }
                                ptr
                            };
                            let arg_count =
                                builder.ins().iconst(types::I64, packed_args.len() as i64);
                            let res = Self::call_runtime_fn_3(
                                builder,
                                module,
                                "jit_call_closure",
                                callee_val,
                                args_ptr,
                                arg_count,
                            )?;
                            value_map.insert(*dst, res);
                            value_types.insert(*dst, AotValueType::Handle);
                        }
                    }
                    crate::backends::native::struct_params::COPY => {
                        let argument = args.first().copied().unwrap_or(*dst);
                        let value = value_map
                            .get(&argument)
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let ty = value_types.get(&argument).cloned();
                        // A float in a register is no struct.
                        let result = if builder.func.dfg.value_type(value) == types::I64 {
                            Self::call_runtime_fn_1(builder, module, "jit_struct_copy", value)?
                        } else {
                            value
                        };
                        value_map.insert(*dst, result);
                        if let Some(ty) = ty {
                            value_types.insert(*dst, ty);
                        }
                    }
                    "add" | "sub" | "mul" | "lt" | "le" | "gt" | "ge" | "eq" | "ne"
                    | "__dynamic_div" | "__dynamic_mod"
                        if args.len() == 2 =>
                    {
                        let mut operands = Vec::with_capacity(2);
                        for argument in args {
                            let value = match value_map.get(argument) {
                                Some(value) => *value,
                                None => builder.ins().iconst(types::I64, 0),
                            };
                            let ty = value_types.get(argument);
                            let word = Self::bridge_word(builder, module, value, ty)?;
                            operands.push((Self::to_i64_unsigned(builder, word), ty.cloned()));
                        }
                        let (result, ty) =
                            Self::untyped_operation(builder, module, builtin_name, &operands)?;
                        value_map.insert(*dst, result);
                        value_types.insert(*dst, ty);
                    }
                    "aot_retain_instance" | "aot_release_instance" => {
                        let value = args.first().and_then(|id| value_map.get(id).copied());
                        // A number in a register is no instance.
                        if let Some(value) = value
                            && builder.func.dfg.value_type(value) == types::I64
                        {
                            let symbol = match builtin_name.as_str() {
                                "aot_retain_instance" => "jit_retain_instance",
                                _ => "jit_release_instance",
                            };
                            Self::call_runtime_fn_1(builder, module, symbol, value)?;
                        }
                        let zero = builder.ins().iconst(types::I64, 0);
                        value_map.insert(*dst, zero);
                        value_types.insert(*dst, AotValueType::Int);
                    }
                    "aot_release_upgraded" | "aot_release_weak" => {
                        let handle = args
                            .first()
                            .and_then(|id| value_map.get(id).copied())
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let symbol = if builtin_name == "aot_release_upgraded" {
                            "jit_release_upgraded"
                        } else {
                            "jit_release_weak"
                        };
                        let _ = Self::call_runtime_fn_1(builder, module, symbol, handle)?;
                        let zero = builder.ins().iconst(types::I64, 0);
                        value_map.insert(*dst, zero);
                        value_types.insert(*dst, AotValueType::Int);
                    }
                    "aot_release_handle" | "value_drop" => {
                        // Owned aggregate / string handle teardown. `value_drop`
                        // is kept as an alias for older LIR fixtures.
                        let handle = args
                            .first()
                            .and_then(|id| value_map.get(id).copied())
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                        let _ =
                            Self::call_runtime_fn_1(builder, module, "jit_release_handle", handle)?;
                        let zero = builder.ins().iconst(types::I64, 0);
                        value_map.insert(*dst, zero);
                        value_types.insert(*dst, AotValueType::Int);
                    }
                    _ => {
                        // Fallback to jit_call_builtin
                        let name_c_str = format!("{}\0", builtin_name);
                        let name_sym =
                            format!("__jit_bname_{}", builtin_name.replace(['.', '-'], "_"));
                        let name_data_id = module
                            .declare_data(&name_sym, cranelift_module::Linkage::Local, true, false)
                            .map_err(|e| format!("Failed to declare builtin name data: {}", e))?;
                        let mut data_desc = DataDescription::new();
                        data_desc.define(name_c_str.into_bytes().into_boxed_slice());
                        let _ = module.define_data(name_data_id, &data_desc);
                        let name_global = module.declare_data_in_func(name_data_id, builder.func);
                        let name_ptr = builder.ins().global_value(types::I64, name_global);

                        let zero = builder.ins().iconst(types::I64, 0);
                        let mut runtime_args = Vec::with_capacity(5);
                        for arg_id in args.iter().take(5) {
                            let val = value_map.get(arg_id).copied().unwrap_or(zero);
                            let runtime_val = match value_types.get(arg_id) {
                                Some(AotValueType::Bool) => {
                                    Self::call_wrap_bool(builder, module, val)?
                                }
                                Some(AotValueType::F64 | AotValueType::Float) => {
                                    Self::call_wrap_f64(builder, module, val)?
                                }
                                Some(AotValueType::F32) => {
                                    Self::call_wrap_f32(builder, module, val)?
                                }
                                _ => val,
                            };
                            runtime_args.push(runtime_val);
                        }
                        runtime_args.resize(5, zero);
                        let argc = builder.ins().iconst(types::I64, args.len() as i64);

                        let handle = Self::call_runtime_fn_7(
                            builder,
                            module,
                            "jit_call_builtin",
                            name_ptr,
                            runtime_args[0],
                            runtime_args[1],
                            runtime_args[2],
                            runtime_args[3],
                            runtime_args[4],
                            argc,
                        )?;
                        value_map.insert(*dst, handle);
                        value_types.insert(*dst, AotValueType::Handle);
                    }
                }
                Ok(())
            }
            LirInst::CallBuiltinGeneric(dst, builtin_name, args, _generic_type) => {
                if builtin_name == "input" {
                    let prompt_val = if let Some(arg0) = args.first() {
                        value_map
                            .get(arg0)
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0))
                    } else {
                        builder.ins().iconst(types::I64, 0)
                    };
                    let opts_val = if let Some(arg1) = args.get(1) {
                        value_map
                            .get(arg1)
                            .copied()
                            .unwrap_or_else(|| builder.ins().iconst(types::I64, 0))
                    } else {
                        builder.ins().iconst(types::I64, 0)
                    };

                    let handle = Self::call_runtime_fn_2(
                        builder,
                        module,
                        "jit_runtime_input",
                        prompt_val,
                        opts_val,
                    )?;
                    value_map.insert(*dst, handle);
                    value_types.insert(*dst, AotValueType::Handle);
                } else {
                    let result = match builtin_name.as_str() {
                        "len" => builder.ins().iconst(types::I64, 0),
                        _ => builder.ins().iconst(types::I64, 0),
                    };
                    value_map.insert(*dst, result);
                }
                Ok(())
            }
            LirInst::ArcNew(dst, value) => {
                let val_input = if let Some(&val) = value_map.get(value) {
                    val
                } else {
                    builder.ins().iconst(types::I64, 0)
                };
                let handle =
                    Self::call_runtime_fn_1(builder, module, "adesh_rt_arc_new", val_input)?;
                value_map.insert(*dst, handle);
                value_types.insert(*dst, AotValueType::Handle);
                Ok(())
            }
            LirInst::ArcClone(dst, arc_id) => {
                let handle_input = if let Some(&val) = value_map.get(arc_id) {
                    val
                } else {
                    builder.ins().iconst(types::I64, 0)
                };
                let handle = Self::emit_arc_clone_if_alive(builder, module, handle_input)?;
                value_map.insert(*dst, handle);
                value_types.insert(*dst, AotValueType::Handle);
                Ok(())
            }
            LirInst::ArcDrop(arc_id) => {
                if let Some(&handle_input) = value_map.get(arc_id) {
                    Self::call_runtime_fn_1(builder, module, "adesh_rt_arc_drop", handle_input)?;
                }
                Ok(())
            }
            LirInst::WeakNew(dst, arc_id) => {
                let handle_input = if let Some(&val) = value_map.get(arc_id) {
                    val
                } else {
                    builder.ins().iconst(types::I64, 0)
                };
                let weak_handle =
                    Self::call_runtime_fn_1(builder, module, "adesh_rt_weak_new", handle_input)?;
                value_map.insert(*dst, weak_handle);
                value_types.insert(*dst, AotValueType::Handle);
                Ok(())
            }
            LirInst::WeakDrop(weak_id) => {
                if let Some(&handle_input) = value_map.get(weak_id) {
                    Self::call_runtime_fn_1(builder, module, "adesh_rt_weak_drop", handle_input)?;
                }
                Ok(())
            }
            LirInst::ArcGet(dst, arc_id) => {
                let handle_input = if let Some(&val) = value_map.get(arc_id) {
                    val
                } else {
                    builder.ins().iconst(types::I64, 0)
                };
                let val =
                    Self::call_runtime_fn_1(builder, module, "adesh_rt_arc_get", handle_input)?;
                value_map.insert(*dst, val);
                value_types.insert(*dst, AotValueType::I64);
                Ok(())
            }
            LirInst::ArcSet(arc_id, value) => {
                let handle_input = if let Some(&val) = value_map.get(arc_id) {
                    val
                } else {
                    builder.ins().iconst(types::I64, 0)
                };
                let val_input = if let Some(&val) = value_map.get(value) {
                    val
                } else {
                    builder.ins().iconst(types::I64, 0)
                };
                Self::call_runtime_fn_2(
                    builder,
                    module,
                    "adesh_rt_arc_set",
                    handle_input,
                    val_input,
                )?;
                Ok(())
            }
            LirInst::LoadVar(dst, var_name) => {
                let infer_type = |var_name: &str| -> AotValueType {
                    if mixed.vars.contains(var_name) {
                        return AotValueType::Handle;
                    }
                    if let Some(vt) = var_types.get(var_name) {
                        return vt.clone();
                    }
                    if let Some(&lir_type) = global_types.get(var_name) {
                        use crate::backends::common::lir::LirType;
                        match lir_type {
                            LirType::I8 => AotValueType::I8,
                            LirType::I16 => AotValueType::I16,
                            LirType::I32 => AotValueType::I32,
                            LirType::I64 => AotValueType::I64,
                            LirType::I128 => AotValueType::I128,
                            LirType::U8 => AotValueType::U8,
                            LirType::U16 => AotValueType::U16,
                            LirType::U32 => AotValueType::U32,
                            LirType::U64 => AotValueType::U64,
                            LirType::U128 => AotValueType::U128,
                            LirType::F64 => AotValueType::F64,
                            LirType::F32 => AotValueType::F32,
                            LirType::Bool => AotValueType::Bool,
                            LirType::Ptr => AotValueType::Ptr,
                            _ => AotValueType::Int,
                        }
                    } else {
                        AotValueType::Int
                    }
                };

                let aot_type = infer_type(var_name);
                value_types.insert(*dst, aot_type.clone());

                if var_nulls.contains(var_name) && !mixed.vars.contains(var_name) {
                    const_nulls.insert(*dst);
                } else {
                    const_nulls.remove(dst);
                }

                if let Some(props) = var_object_properties.get(var_name).cloned() {
                    object_properties.insert(*dst, props);
                }

                // Stdlib namespaces must resolve before cranelift locals: any
                // LoadVar of `Encoding`/`JSON`/… was previously declared as an
                // uninitialized Cranelift variable (default 0), which shadowed
                // `jit_get_stdlib_module` and made method dispatch see a null
                // receiver.
                if (var_name.starts_with("__std_")
                    || matches!(
                        var_name.as_str(),
                        "Math"
                            | "cmath"
                            | "JSON"
                            | "Regex"
                            | "Random"
                            | "Encoding"
                            | "Compression"
                            | "Crypto"
                            | "Path"
                            | "path"
                            | "Process"
                            | "process"
                            | "Env"
                            | "env"
                            | "System"
                            | "Time"
                            | "Date"
                            | "FS"
                            | "fs"
                            | "HTTP"
                            | "http"
                            | "IO"
                            | "io"
                            | "std"
                            | "Std"
                            | "STD"
                            | "Collections"
                            | "collections"
                            | "Parallel"
                            | "parallel"
                            | "Simd"
                            | "simd"
                            | "Net"
                            | "net"
                            | "DNS"
                            | "dns"
                            | "TLS"
                            | "tls"
                            | "WebSocket"
                            | "websocket"
                            | "URL"
                            | "url"
                            | "ATP"
                            | "atp"
                            | "Channel"
                            | "channel"
                            | "Async"
                            | "async"
                            | "Sync"
                            | "sync"
                            | "Thread"
                            | "thread"
                    ))
                    && !var_types.contains_key(var_name)
                {
                    let name_ptr =
                        Self::get_or_create_string_ptr(module, format_strings, builder, var_name)?;
                    let handle = Self::call_runtime_fn_1(
                        builder,
                        module,
                        "jit_get_stdlib_module",
                        name_ptr,
                    )?;
                    value_map.insert(*dst, handle);
                    value_types.insert(*dst, AotValueType::Handle);
                    if let Some(&(v_i64, _)) = cranelift_vars.get(var_name) {
                        builder.def_var(v_i64, handle);
                    }
                } else if let Some(data_id) = global_vars
                    .get(var_name)
                    .filter(|_| !cranelift_vars.contains_key(var_name))
                {
                    let gv = module.declare_data_in_func(*data_id, builder.func);
                    let ptr = builder.ins().global_value(types::I64, gv);
                    let ty = match aot_type {
                        AotValueType::F64 | AotValueType::Float => types::F64,
                        AotValueType::F32 => types::F32,
                        AotValueType::I8 | AotValueType::U8 | AotValueType::Bool => types::I8,
                        AotValueType::I16 | AotValueType::U16 => types::I16,
                        AotValueType::I32 | AotValueType::U32 => types::I32,
                        AotValueType::Handle
                        | AotValueType::String
                        | AotValueType::Ptr
                        | AotValueType::Array(_, _)
                        | AotValueType::RawArray(_, _)
                        | AotValueType::Set(_, _)
                        | AotValueType::Tuple(_)
                        | AotValueType::I64
                        | AotValueType::U64
                        | AotValueType::Int => types::I64,
                        _ => global_types
                            .get(var_name)
                            .copied()
                            .map(Self::global_clif_type)
                            .unwrap_or(types::I64),
                    };
                    let loaded = builder.ins().load(ty, MemFlags::new(), ptr, 0);
                    value_map.insert(*dst, loaded);
                } else if let Some(&(v_i64, v_f64)) = cranelift_vars.get(var_name) {
                    let is_float = matches!(
                        aot_type,
                        AotValueType::Float | AotValueType::F64 | AotValueType::F32
                    );
                    let var = if is_float { v_f64 } else { v_i64 };
                    let mut val = builder.use_var(var);
                    if matches!(aot_type, AotValueType::F32) {
                        val = builder.ins().fdemote(types::F32, val);
                    }
                    value_map.insert(*dst, val);
                } else {
                    // Fallback to default zero if not found
                    let val = if matches!(aot_type, AotValueType::Float | AotValueType::F64) {
                        builder.ins().f64const(0.0)
                    } else if matches!(aot_type, AotValueType::F32) {
                        builder.ins().f32const(0.0)
                    } else {
                        builder.ins().iconst(types::I64, 0)
                    };
                    value_map.insert(*dst, val);
                }
                Ok(())
            }
            LirInst::StoreVar(var_name, src) => {
                // Conversion helpers return an `f32` in an `f64` register.
                if matches!(value_types.get(src), Some(AotValueType::F32))
                    && let Some(&value) = value_map.get(src)
                    && builder.func.dfg.value_type(value) == types::F64
                {
                    let single = builder.ins().fdemote(types::F32, value);
                    value_map.insert(*src, single);
                }
                // Every function reads a shared float as a float.
                if !cranelift_vars.contains_key(var_name)
                    && global_vars.contains_key(var_name)
                    && (matches!(
                        global_types.get(var_name),
                        Some(crate::backends::common::lir::LirType::F64)
                    ) || matches!(
                        var_types.get(var_name),
                        Some(AotValueType::Float | AotValueType::F64)
                    ))
                    && let Some(&value) = value_map.get(src)
                    && builder.func.dfg.value_type(value).is_int()
                {
                    let number = match value_types.get(src) {
                        Some(AotValueType::Handle) => Self::call_runtime_fn_1_ret_f64(
                            builder,
                            module,
                            "jit_unwrap_f64",
                            value,
                        )?,
                        _ => Self::to_f64(builder, value),
                    };
                    value_map.insert(*src, number);
                    value_types.insert(*src, AotValueType::F64);
                }
                if mixed.vars.contains(var_name)
                    && let Some(&src_val) = value_map.get(src)
                    && let Some(&(v_i64, _)) = cranelift_vars.get(var_name)
                {
                    let handle = Self::box_mixed(builder, module, src_val, value_types.get(src))?;
                    builder.def_var(v_i64, handle);
                    var_namespace.insert(var_name.clone(), handle);
                    var_types.insert(var_name.clone(), AotValueType::Handle);
                    var_object_properties.remove(var_name);
                    var_nulls.remove(var_name);
                    return Ok(());
                }
                if let Some(&src_val) = value_map.get(src) {
                    let prev_was_float = matches!(
                        var_types.get(var_name),
                        Some(AotValueType::Float | AotValueType::F64 | AotValueType::F32)
                    );
                    var_namespace.insert(var_name.clone(), src_val);
                    if let Some(src_type) = value_types.get(src).cloned() {
                        var_types.insert(var_name.clone(), src_type);
                    }
                    if let Some(props) = object_properties.get(src).cloned() {
                        var_object_properties.insert(var_name.clone(), props);
                    } else {
                        var_object_properties.remove(var_name);
                    }
                    if const_nulls.contains(src) {
                        var_nulls.insert(var_name.clone());
                    } else {
                        var_nulls.remove(var_name);
                    }
                    if let Some(data_id) = global_vars
                        .get(var_name)
                        .filter(|_| !cranelift_vars.contains_key(var_name))
                    {
                        let gv = module.declare_data_in_func(*data_id, builder.func);
                        let ptr = builder.ins().global_value(types::I64, gv);
                        builder.ins().store(MemFlags::new(), src_val, ptr, 0);
                    } else if let Some(&(v_i64, v_f64)) = cranelift_vars.get(var_name) {
                        // Store into Cranelift Variable
                        let ty = builder.func.dfg.value_type(src_val);
                        if ty == types::F64 || ty == types::F32 {
                            let src_val_converted = Self::to_f64(builder, src_val);
                            builder.def_var(v_f64, src_val_converted);
                        } else {
                            let src_val_converted = Self::to_i64_unsigned(builder, src_val);
                            builder.def_var(v_i64, src_val_converted);
                            if prev_was_float {
                                let unboxed = Self::call_runtime_fn_1_ret_f64(
                                    builder,
                                    module,
                                    "jit_unbox_f64",
                                    src_val_converted,
                                )?;
                                builder.def_var(v_f64, unboxed);
                            }
                        }
                    }
                } else {
                    if cfg!(debug_assertions) {
                        eprintln!(
                            "Warning: StoreVar '{}' source value {} not found in value_map",
                            var_name, src
                        );
                    }
                }
                Ok(())
            }
            LirInst::Copy(dst, src) => {
                // Copy instruction - just copy the Cranelift value
                if let Some(&src_val) = value_map.get(src) {
                    value_map.insert(*dst, src_val);
                    if let Some(ty) = value_types.get(src).cloned() {
                        value_types.insert(*dst, ty);
                    }
                    if let Some(props) = object_properties.get(src).cloned() {
                        object_properties.insert(*dst, props);
                    } else {
                        object_properties.remove(dst);
                    }
                    if const_nulls.contains(src) {
                        const_nulls.insert(*dst);
                    } else {
                        const_nulls.remove(dst);
                    }
                }
                Ok(())
            }
            LirInst::Phi(dst, sources) => {
                if mixed.phis.contains(dst)
                    && let Some(&(v_i64, _)) = phi_vars.get(dst)
                {
                    let val = builder.use_var(v_i64);
                    value_map.insert(*dst, val);
                    value_types.insert(*dst, AotValueType::Handle);
                    const_nulls.remove(dst);
                    return Ok(());
                }
                if let Some(&(v_i64, v_f64)) = phi_vars.get(dst) {
                    let is_float = sources.iter().any(|(_, src)| {
                        if let Some(ty) = value_types.get(src) {
                            matches!(ty, AotValueType::F64 | AotValueType::F32)
                        } else {
                            false
                        }
                    });
                    let var = if is_float { v_f64 } else { v_i64 };
                    let val = builder.use_var(var);
                    value_map.insert(*dst, val);

                    // Propagate type, const nulls, etc.
                    let mut inferred_type = AotValueType::Int;
                    let mut all_null = !sources.is_empty();
                    for (_, src) in sources {
                        if const_nulls.contains(src) {
                            // A synthetic/explicit null source (e.g. the
                            // no-arm-matched fallback of `match`) must not
                            // override the type of the real value sources.
                            continue;
                        }
                        all_null = false;
                        if let Some(ty) = value_types.get(src).cloned() {
                            inferred_type = ty;
                        }
                    }
                    value_types.insert(*dst, inferred_type.clone());
                    // Only a phi whose every source is null is a constant null;
                    // a mixed (value | null) phi must keep its value type.
                    if all_null {
                        const_nulls.insert(*dst);
                        if matches!(inferred_type, AotValueType::Int | AotValueType::Unknown) {
                            value_types.insert(*dst, AotValueType::Ptr);
                        }
                    } else {
                        const_nulls.remove(dst);
                    }
                } else {
                    // Fallback stub
                    if let Some((_, val)) = sources.first() {
                        if let Some(&v) = value_map.get(val) {
                            value_map.insert(*dst, v);
                            if let Some(ty) = value_types.get(val).cloned() {
                                value_types.insert(*dst, ty);
                            }
                            if const_nulls.contains(val) {
                                const_nulls.insert(*dst);
                                value_types.insert(*dst, AotValueType::Ptr);
                            } else {
                                const_nulls.remove(dst);
                            }
                        } else {
                            let zero = builder.ins().iconst(types::I64, 0);
                            value_map.insert(*dst, zero);
                            value_types.insert(*dst, AotValueType::Int);
                            const_nulls.remove(dst);
                        }
                    } else {
                        let zero = builder.ins().iconst(types::I64, 0);
                        value_map.insert(*dst, zero);
                        value_types.insert(*dst, AotValueType::Int);
                        const_nulls.remove(dst);
                    }
                }
                Ok(())
            }
            LirInst::ConstString(dst, string_value) => {
                const_strings.insert(*dst, string_value.clone());
                let string_ptr =
                    Self::get_or_create_string_ptr(module, format_strings, builder, string_value)?;
                value_map.insert(*dst, string_ptr);
                value_types.insert(*dst, AotValueType::String);
                const_nulls.remove(dst);
                Ok(())
            }
            // Memory operations
            LirInst::Alloc(dst, size_id) => {
                // Allocate on the validated shared heap (byte elements) —
                // the same heap the interpreter and the other JIT paths
                // use — so bounds, double-free and use-after-free
                // violations are detected loudly instead of corrupting
                // raw malloc memory.
                let size_val = *value_map
                    .get(size_id)
                    .ok_or_else(|| format!("Alloc size value {} missing", size_id))?;
                let ptr = Self::call_runtime_fn_1(builder, module, "jit_alloc", size_val)?;
                value_map.insert(*dst, ptr);
                value_types.insert(*dst, AotValueType::Ptr);
                Ok(())
            }
            LirInst::AllocTyped(dst, size_id, elem_size) => {
                if *elem_size <= 0 {
                    return Err("AllocTyped requires elem_size > 0".to_string());
                }
                let size_val = *value_map
                    .get(size_id)
                    .ok_or_else(|| format!("AllocTyped size value {} missing", size_id))?;
                let elem_val = builder.ins().iconst(types::I64, *elem_size);
                let ptr = Self::call_runtime_fn_2(
                    builder,
                    module,
                    "jit_alloc_typed",
                    size_val,
                    elem_val,
                )?;
                value_map.insert(*dst, ptr);
                value_types.insert(*dst, AotValueType::Ptr);
                Ok(())
            }
            LirInst::Free(ptr_id) => {
                // Free through the validated heap: double-free and
                // use-after-free raise loud pending exceptions that the
                // next `__has_exception` check traps.
                let ptr_val = *value_map
                    .get(ptr_id)
                    .ok_or_else(|| format!("Free pointer value {} missing", ptr_id))?;
                Self::call_runtime_fn_1(builder, module, "jit_free", ptr_val)?;
                Ok(())
            }
            LirInst::PtrLoad(dst, ptr_id, index_id) => {
                // Element-based validated load: address = base + index *
                // elem_size, with elem_size taken from pointer metadata
                // (no hardcoded stride, no unchecked raw loads).
                let ptr_val = *value_map
                    .get(ptr_id)
                    .ok_or_else(|| format!("PtrLoad pointer value {} missing", ptr_id))?;
                let index_val = *value_map
                    .get(index_id)
                    .ok_or_else(|| format!("PtrLoad index value {} missing", index_id))?;
                let loaded =
                    Self::call_runtime_fn_2(builder, module, "jit_load_typed", ptr_val, index_val)?;
                value_map.insert(*dst, loaded);
                value_types.insert(*dst, AotValueType::I64);
                Ok(())
            }
            LirInst::PtrStore(ptr_id, value_id, index_id) => {
                // Element-based validated store; value is stored
                // little-endian truncated to the pointer's elem_size.
                let ptr_val = *value_map
                    .get(ptr_id)
                    .ok_or_else(|| format!("PtrStore pointer value {} missing", ptr_id))?;
                let value_val = *value_map
                    .get(value_id)
                    .ok_or_else(|| format!("PtrStore value {} missing", value_id))?;
                let index_val = *value_map
                    .get(index_id)
                    .ok_or_else(|| format!("PtrStore index value {} missing", index_id))?;
                Self::call_runtime_fn_3(
                    builder,
                    module,
                    "jit_store_typed",
                    ptr_val,
                    index_val,
                    value_val,
                )?;
                Ok(())
            }
            // Additional constant types
            LirInst::ConstBigInt(dst, bigint) => {
                let text_raw = bigint.to_string();
                let sym = format!("__jit_bigint_{}", text_raw.replace('-', "neg"));
                let text = format!("{}\0", text_raw);
                let data_id = module
                    .declare_data(&sym, cranelift_module::Linkage::Local, false, false)
                    .map_err(|e| format!("Failed to declare bigint data: {}", e))?;
                let mut data_desc = DataDescription::new();
                data_desc.define(text.into_bytes().into_boxed_slice());
                let _ = module.define_data(data_id, &data_desc);
                let global = module.declare_data_in_func(data_id, builder.func);
                let ptr = builder.ins().global_value(types::I64, global);
                let handle = Self::call_runtime_fn_1(builder, module, "jit_bigint_from_str", ptr)?;
                value_map.insert(*dst, handle);
                value_types.insert(*dst, AotValueType::BigInt);
                Ok(())
            }
            LirInst::ConstU128(dst, val) => {
                // Keep both words. Truncating to i64 made `2^64` print as 0.
                let lo = builder.ins().iconst(types::I64, *val as u64 as i64);
                let hi = builder.ins().iconst(types::I64, (*val >> 64) as i64);
                let handle = Self::call_runtime_fn_2(builder, module, "jit_make_u128", lo, hi)?;
                value_map.insert(*dst, handle);
                value_types.insert(*dst, AotValueType::U128);
                Ok(())
            }
            LirInst::ConstI128(dst, val) => {
                let bits = *val as u128;
                let lo = builder.ins().iconst(types::I64, bits as u64 as i64);
                let hi = builder.ins().iconst(types::I64, (bits >> 64) as i64);
                let handle = Self::call_runtime_fn_2(builder, module, "jit_make_i128", lo, hi)?;
                value_map.insert(*dst, handle);
                value_types.insert(*dst, AotValueType::I128);
                Ok(())
            }
            LirInst::ConstFunc(dst, func_name, captured, _is_async) => {
                let func_ptr =
                    Self::get_or_create_string_ptr(module, format_strings, builder, func_name)?;
                if captured.is_empty() {
                    let closure =
                        Self::call_runtime_fn_1(builder, module, "jit_function_value", func_ptr)?;
                    value_map.insert(*dst, closure);
                    value_types.insert(*dst, AotValueType::Handle);
                } else {
                    let mut cap_vals: Vec<Value> = Vec::with_capacity(captured.len());
                    for cap_name in captured {
                        let cap_i64 = if let Some(&(v_i64, v_f64)) = cranelift_vars.get(cap_name) {
                            match var_types.get(cap_name) {
                                Some(AotValueType::F64 | AotValueType::Float) => {
                                    let fval = builder.use_var(v_f64);
                                    Self::call_wrap_f64(builder, module, fval)?
                                }
                                Some(AotValueType::F32) => {
                                    let fval = builder.use_var(v_f64);
                                    Self::call_wrap_f32(builder, module, fval)?
                                }
                                _ => builder.use_var(v_i64),
                            }
                        } else if let Some(data_id) = global_vars.get(cap_name) {
                            let gv = module.declare_data_in_func(*data_id, builder.func);
                            let ptr = builder.ins().global_value(types::I64, gv);
                            match var_types.get(cap_name) {
                                Some(AotValueType::F64 | AotValueType::Float) => {
                                    let fval =
                                        builder.ins().load(types::F64, MemFlags::new(), ptr, 0);
                                    Self::call_wrap_f64(builder, module, fval)?
                                }
                                Some(AotValueType::F32) => {
                                    let fval =
                                        builder.ins().load(types::F32, MemFlags::new(), ptr, 0);
                                    Self::call_wrap_f32(builder, module, fval)?
                                }
                                _ => builder.ins().load(types::I64, MemFlags::new(), ptr, 0),
                            }
                        } else if let Some(&raw) = var_namespace.get(cap_name) {
                            Self::to_i64_unsigned(builder, raw)
                        } else {
                            builder.ins().iconst(types::I64, 0)
                        };
                        cap_vals.push(cap_i64);
                    }
                    let slot = builder.create_sized_stack_slot(StackSlotData::new(
                        StackSlotKind::ExplicitSlot,
                        (cap_vals.len() * 8) as u32,
                        8,
                    ));
                    let caps_ptr = builder.ins().stack_addr(types::I64, slot, 0);
                    for (i, cap_val) in cap_vals.iter().enumerate() {
                        builder
                            .ins()
                            .store(MemFlags::new(), *cap_val, caps_ptr, (i * 8) as i32);
                    }
                    let cap_count = builder.ins().iconst(types::I64, cap_vals.len() as i64);
                    let closure_handle = Self::call_runtime_fn_3(
                        builder,
                        module,
                        "jit_make_closure",
                        func_ptr,
                        caps_ptr,
                        cap_count,
                    )?;
                    if let Some(owners) = func.arc_captures.get(dst) {
                        for &(index, kind) in owners {
                            let index = builder.ins().iconst(types::I64, index as i64);
                            let kind = builder.ins().iconst(types::I64, kind as i64);
                            Self::call_runtime_fn_3(
                                builder,
                                module,
                                "jit_own_capture",
                                closure_handle,
                                index,
                                kind,
                            )?;
                        }
                    }
                    value_map.insert(*dst, closure_handle);
                    value_types.insert(*dst, AotValueType::Handle);
                }
                Ok(())
            }
            LirInst::ArcStrongCount(dst, arc_id) => {
                let handle_input = if let Some(&val) = value_map.get(arc_id) {
                    val
                } else {
                    builder.ins().iconst(types::I64, 0)
                };
                let count = Self::call_runtime_fn_1(
                    builder,
                    module,
                    "adesh_rt_arc_strong_count",
                    handle_input,
                )?;
                value_map.insert(*dst, count);
                value_types.insert(*dst, AotValueType::I64);
                Ok(())
            }
            LirInst::ArcWeakCount(dst, arc_id) => {
                let handle_input = if let Some(&val) = value_map.get(arc_id) {
                    val
                } else {
                    builder.ins().iconst(types::I64, 0)
                };
                let count = Self::call_runtime_fn_1(
                    builder,
                    module,
                    "adesh_rt_arc_weak_count",
                    handle_input,
                )?;
                value_map.insert(*dst, count);
                value_types.insert(*dst, AotValueType::I64);
                Ok(())
            }
            LirInst::LoadModule(_dst, module_name) => {
                // Imported modules are not linked into this backend's
                // compile-time unit; failing loudly beats silently handing
                // the program a null namespace.
                return Err(format!(
                    "import of module '{}' is not supported by --jit-native \
                     (use --jit or adesh build)",
                    module_name
                ));
            }
            LirInst::TailCall(func_name, args) => {
                // Tail call optimization: compile as call + return.
                // Cranelift may further optimize this into a true tail call at the IR level.
                if let Some(&target_func_id) = functions.get(func_name) {
                    let arg_vals: Vec<Value> = args
                        .iter()
                        .filter_map(|a| {
                            value_map.get(a).copied().map(|v| {
                                match value_types.get(a).cloned().unwrap_or(AotValueType::Unknown) {
                                    AotValueType::Bool
                                    | AotValueType::U8
                                    | AotValueType::U16
                                    | AotValueType::U32 => Self::to_i64_unsigned(builder, v),
                                    AotValueType::I8 | AotValueType::I16 | AotValueType::I32 => {
                                        Self::to_i64_signed(builder, v)
                                    }
                                    _ => {
                                        let ty = builder.func.dfg.value_type(v);
                                        if ty.is_int() && ty != types::I64 {
                                            Self::to_i64_unsigned(builder, v)
                                        } else {
                                            v
                                        }
                                    }
                                }
                            })
                        })
                        .collect();

                    let func_ref = module.declare_func_in_func(target_func_id, builder.func);
                    let call_inst = builder.ins().call(func_ref, &arg_vals);

                    // Copy result before returning to avoid borrow conflict
                    let ret_results: Vec<Value> = builder.inst_results(call_inst).to_vec();
                    if !ret_results.is_empty() {
                        builder.ins().return_(&[ret_results[0]]);
                    } else {
                        builder.ins().return_(&[]);
                    }
                } else {
                    // Unknown function: fail loudly (see LirInst::Call).
                    return Err(format!(
                        "tail call to function '{}' cannot be resolved by the native JIT",
                        func_name
                    ));
                }
                Ok(())
            }
            // Loud catch-all: do not silently skip. Constants / arithmetic /
            // comparison / conversion are handled above; anything that still
            // reaches here (or a brand-new LirInst variant) must fail loudly.
            _ => Err(format!(
                "unsupported LIR instruction in native JIT: {:?}",
                inst
            )),
        }
    }

    fn to_i64_unsigned(builder: &mut FunctionBuilder, value: Value) -> Value {
        let ty = builder.func.dfg.value_type(value);
        if ty == types::I64 {
            value
        } else if ty.is_int() {
            builder.ins().uextend(types::I64, value)
        } else if ty == types::F64 || ty == types::F32 {
            let f64_val = if ty == types::F32 {
                builder.ins().fpromote(types::F64, value)
            } else {
                value
            };
            builder.ins().fcvt_to_sint(types::I64, f64_val)
        } else {
            value
        }
    }

    fn to_i64_signed(builder: &mut FunctionBuilder, value: Value) -> Value {
        let ty = builder.func.dfg.value_type(value);
        if ty == types::I64 {
            value
        } else if ty.is_int() {
            builder.ins().sextend(types::I64, value)
        } else if ty == types::F64 || ty == types::F32 {
            let f64_val = if ty == types::F32 {
                builder.ins().fpromote(types::F64, value)
            } else {
                value
            };
            builder.ins().fcvt_to_sint(types::I64, f64_val)
        } else {
            value
        }
    }

    fn to_f64(builder: &mut FunctionBuilder, value: Value) -> Value {
        let ty = builder.func.dfg.value_type(value);
        if ty == types::F64 {
            value
        } else if ty == types::F32 {
            builder.ins().fpromote(types::F64, value)
        } else if ty.is_int() {
            let i64_val = Self::to_i64_signed(builder, value);
            builder.ins().fcvt_from_sint(types::F64, i64_val)
        } else {
            value
        }
    }

    /// Compile print builtin by calling printf
    #[allow(unused)]
    fn compile_print_builtin(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        format_strings: &mut HashMap<String, cranelift_module::DataId>,
        args: &[ValueId],
        value_map: &HashMap<ValueId, Value>,
        value_types: &HashMap<ValueId, crate::backends::aot::AotValueType>,
        const_strings: &HashMap<ValueId, String>,
        const_bools: &HashMap<ValueId, bool>,
        const_nulls: &HashSet<ValueId>,
        object_properties: &HashMap<ValueId, HashMap<String, (ValueId, AotValueType)>>,
        add_newline: bool,
    ) -> Result<(), String> {
        use crate::backends::aot::AotValueType;
        let mut print_args = args;
        let mut opts = JitPrintOptions::default();
        let mut options_handle: Option<Value> = None;

        if let Some(&last_arg) = args.last() {
            if let Some(props) = object_properties.get(&last_arg) {
                let is_options = !props.is_empty()
                    && props.keys().all(|k| {
                        matches!(
                            k.as_str(),
                            "sep"
                                | "end"
                                | "file"
                                | "color"
                                | "background"
                                | "bold"
                                | "italic"
                                | "underline"
                                | "strikethrough"
                                | "flush"
                                | "pretty"
                        )
                    });

                if is_options {
                    options_handle = value_map.get(&last_arg).copied();
                    for (key, (val_id, _val_type)) in props {
                        match key.as_str() {
                            "sep" => {
                                if let Some(s) = const_strings.get(val_id) {
                                    opts.sep = Some(s.clone());
                                }
                            }
                            "end" => {
                                if let Some(s) = const_strings.get(val_id) {
                                    opts.end = Some(s.clone());
                                }
                            }
                            "file" => {
                                if let Some(s) = const_strings.get(val_id) {
                                    opts.file = Some(s.clone());
                                }
                            }
                            "color" => {
                                if let Some(s) = const_strings.get(val_id) {
                                    opts.color = Some(s.clone());
                                }
                            }
                            "background" => {
                                if let Some(s) = const_strings.get(val_id) {
                                    opts.background = Some(s.clone());
                                }
                            }
                            "bold" => {
                                if let Some(&b) = const_bools.get(val_id) {
                                    opts.bold = b;
                                }
                            }
                            "italic" => {
                                if let Some(&b) = const_bools.get(val_id) {
                                    opts.italic = b;
                                }
                            }
                            "underline" => {
                                if let Some(&b) = const_bools.get(val_id) {
                                    opts.underline = b;
                                }
                            }
                            "strikethrough" => {
                                if let Some(&b) = const_bools.get(val_id) {
                                    opts.strikethrough = b;
                                }
                            }
                            "flush" => {
                                if let Some(&b) = const_bools.get(val_id) {
                                    opts.flush = b;
                                }
                            }
                            "pretty" => {
                                if let Some(s) = const_strings.get(val_id) {
                                    opts.pretty = Some(s.clone());
                                } else if let Some(&b) = const_bools.get(val_id) {
                                    opts.pretty = Some(if b {
                                        "full".to_string()
                                    } else {
                                        "none".to_string()
                                    });
                                }
                            }
                            _ => {}
                        }
                    }
                    print_args = &args[..args.len() - 1];
                }
            }
        }

        let null_ptr = Self::get_or_create_string_ptr(module, format_strings, builder, "null")?;

        if let Some(opts_handle) = options_handle {
            let mut wrapped_handles: Vec<Value> = Vec::new();
            for arg_id in print_args.iter() {
                let val = if let Some(s) = const_strings.get(arg_id) {
                    Self::get_or_create_string_ptr(module, format_strings, builder, s)?
                } else {
                    value_map
                        .get(arg_id)
                        .copied()
                        .unwrap_or_else(|| builder.ins().iconst(types::I64, 0))
                };
                let val_type = value_types
                    .get(arg_id)
                    .cloned()
                    .unwrap_or(AotValueType::Int);
                let is_known_null = const_nulls.contains(arg_id);

                let handle = if is_known_null {
                    Self::call_wrap_null(builder, module)?
                } else {
                    match val_type {
                        AotValueType::Handle => val,
                        AotValueType::Bool => Self::call_wrap_bool(builder, module, val)?,
                        AotValueType::Char => {
                            let extended = Self::to_i64_unsigned(builder, val);
                            Self::call_runtime_fn_1(builder, module, "jit_wrap_char", extended)?
                        }
                        AotValueType::F64 | AotValueType::Float => {
                            Self::call_wrap_f64(builder, module, val)?
                        }
                        AotValueType::F32 => Self::call_wrap_f32(builder, module, val)?,
                        AotValueType::String => Self::call_wrap_str(builder, module, val)?,
                        AotValueType::Ptr => {
                            let is_null = builder.ins().icmp_imm(IntCC::Equal, val, 0);
                            let string_ptr = builder.ins().select(is_null, null_ptr, val);
                            Self::call_wrap_str(builder, module, string_ptr)?
                        }
                        AotValueType::U8 => {
                            let extended = Self::to_i64_unsigned(builder, val);
                            Self::call_runtime_fn_1(builder, module, "jit_wrap_u8", extended)?
                        }
                        AotValueType::U16 => {
                            let extended = Self::to_i64_unsigned(builder, val);
                            Self::call_runtime_fn_1(builder, module, "jit_wrap_u16", extended)?
                        }
                        AotValueType::U32 => {
                            let extended = Self::to_i64_unsigned(builder, val);
                            Self::call_runtime_fn_1(builder, module, "jit_wrap_u32", extended)?
                        }
                        AotValueType::U64 => {
                            Self::call_runtime_fn_1(builder, module, "jit_wrap_u64", val)?
                        }
                        AotValueType::I8 => {
                            let extended = Self::to_i64_signed(builder, val);
                            Self::call_runtime_fn_1(builder, module, "jit_wrap_i8", extended)?
                        }
                        AotValueType::I16 => {
                            let extended = Self::to_i64_signed(builder, val);
                            Self::call_runtime_fn_1(builder, module, "jit_wrap_i16", extended)?
                        }
                        AotValueType::I32 => {
                            let extended = Self::to_i64_signed(builder, val);
                            Self::call_runtime_fn_1(builder, module, "jit_wrap_i32", extended)?
                        }
                        _ => Self::call_wrap_i64(builder, module, val)?,
                    }
                };

                wrapped_handles.push(handle);
            }

            let slot = builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                ((wrapped_handles.len().max(1)) * 8) as u32,
                8,
            ));
            let ptr = builder.ins().stack_addr(types::I64, slot, 0);

            for (i, handle) in wrapped_handles.iter().enumerate() {
                let off = (i * 8) as i32;
                builder.ins().store(MemFlags::new(), *handle, ptr, off);
            }

            let count = builder
                .ins()
                .iconst(types::I64, wrapped_handles.len() as i64);
            Self::call_runtime_fn_3(
                builder,
                module,
                "jit_print_values_with_options",
                ptr,
                count,
                opts_handle,
            )?;
            return Ok(());
        }

        let _ = add_newline;
        let sep = opts.sep.as_deref().unwrap_or(" ");
        let end = opts.end.as_deref().unwrap_or("\n");
        let pretty_enabled = match opts.pretty.as_deref() {
            Some("none") => false,
            Some(_) => true,
            None => false,
        };

        let mut sig_f64 = module.make_signature();
        sig_f64.call_conv = CallConv::triple_default(module.isa().triple());
        sig_f64.params.push(AbiParam::new(types::F64));

        let mut sig_str = module.make_signature();
        sig_str.call_conv = CallConv::triple_default(module.isa().triple());
        sig_str.params.push(AbiParam::new(types::I64));

        let mut sig_flush = module.make_signature();
        sig_flush.call_conv = CallConv::triple_default(module.isa().triple());

        let mut sig_file_str = module.make_signature();
        sig_file_str.call_conv = CallConv::triple_default(module.isa().triple());
        sig_file_str.params.push(AbiParam::new(types::I64));
        sig_file_str.params.push(AbiParam::new(types::I64));

        let mut sig_file_i64 = module.make_signature();
        sig_file_i64.call_conv = CallConv::triple_default(module.isa().triple());
        sig_file_i64.params.push(AbiParam::new(types::I64));
        sig_file_i64.params.push(AbiParam::new(types::I64));

        let mut sig_file_f64 = module.make_signature();
        sig_file_f64.call_conv = CallConv::triple_default(module.isa().triple());
        sig_file_f64.params.push(AbiParam::new(types::I64));
        sig_file_f64.params.push(AbiParam::new(types::F64));

        // Integer prints go through `jit_print_i64`, which unboxes a tagged
        // handle when the Cranelift value is still a boxed integer.
        let print_newline = builder.ins().iconst(types::I64, 0);

        let mut sig_f32 = module.make_signature();
        sig_f32.call_conv = CallConv::triple_default(module.isa().triple());
        sig_f32.params.push(AbiParam::new(types::F32));

        let print_f64_id = module
            .declare_function("print_f64", Linkage::Import, &sig_f64)
            .map_err(|e| format!("Failed to declare print_f64: {}", e))?;
        let print_f64_ref = module.declare_func_in_func(print_f64_id, builder.func);

        let print_f32_id = module
            .declare_function("print_f32", Linkage::Import, &sig_f32)
            .map_err(|e| format!("Failed to declare print_f32: {}", e))?;
        let print_f32_ref = module.declare_func_in_func(print_f32_id, builder.func);

        let print_str_id = module
            .declare_function("print_str", Linkage::Import, &sig_str)
            .map_err(|e| format!("Failed to declare print_str: {}", e))?;
        let print_str_ref = module.declare_func_in_func(print_str_id, builder.func);

        let print_flush_id = module
            .declare_function("print_flush", Linkage::Import, &sig_flush)
            .map_err(|e| format!("Failed to declare print_flush: {}", e))?;
        let print_flush_ref = module.declare_func_in_func(print_flush_id, builder.func);

        let file_write_str_id = module
            .declare_function("file_write_str", Linkage::Import, &sig_file_str)
            .map_err(|e| format!("Failed to declare file_write_str: {}", e))?;
        let file_write_str_ref = module.declare_func_in_func(file_write_str_id, builder.func);

        let file_write_i64_id = module
            .declare_function("file_write_i64", Linkage::Import, &sig_file_i64)
            .map_err(|e| format!("Failed to declare file_write_i64: {}", e))?;
        let file_write_i64_ref = module.declare_func_in_func(file_write_i64_id, builder.func);

        let file_write_f64_id = module
            .declare_function("file_write_f64", Linkage::Import, &sig_file_f64)
            .map_err(|e| format!("Failed to declare file_write_f64: {}", e))?;
        let file_write_f64_ref = module.declare_func_in_func(file_write_f64_id, builder.func);

        let true_ptr = Self::get_or_create_string_ptr(module, format_strings, builder, "true")?;
        let false_ptr = Self::get_or_create_string_ptr(module, format_strings, builder, "false")?;

        if let Some(file_path) = opts.file.as_deref() {
            let file_path_ptr =
                Self::get_or_create_string_ptr(module, format_strings, builder, file_path)?;

            if print_args.is_empty() {
                let end_ptr = Self::get_or_create_string_ptr(module, format_strings, builder, end)?;
                builder
                    .ins()
                    .call(file_write_str_ref, &[file_path_ptr, end_ptr]);
                return Ok(());
            }

            for (i, arg_id) in print_args.iter().enumerate() {
                if i > 0 {
                    let sep_ptr =
                        Self::get_or_create_string_ptr(module, format_strings, builder, sep)?;
                    builder
                        .ins()
                        .call(file_write_str_ref, &[file_path_ptr, sep_ptr]);
                }

                let val = value_map
                    .get(arg_id)
                    .copied()
                    .unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
                let val_type = value_types
                    .get(arg_id)
                    .cloned()
                    .unwrap_or(AotValueType::Int);

                let hint = if pretty_enabled {
                    match val_type {
                        AotValueType::Bool => Some(" <bool>"),
                        AotValueType::String => Some(" <string>"),
                        AotValueType::F64 | AotValueType::F32 | AotValueType::Float => {
                            Some(" <number>")
                        }
                        _ => Some(" <int>"),
                    }
                } else {
                    None
                };

                match val_type {
                    AotValueType::Bool => {
                        let cond = builder.ins().icmp_imm(IntCC::NotEqual, val, 0);
                        let ptr = builder.ins().select(cond, true_ptr, false_ptr);
                        builder
                            .ins()
                            .call(file_write_str_ref, &[file_path_ptr, ptr]);
                    }
                    AotValueType::F64 | AotValueType::Float => {
                        builder
                            .ins()
                            .call(file_write_f64_ref, &[file_path_ptr, val]);
                    }
                    AotValueType::F32 => {
                        let promoted = builder.ins().fpromote(types::F64, val);
                        builder
                            .ins()
                            .call(file_write_f64_ref, &[file_path_ptr, promoted]);
                    }
                    AotValueType::String => {
                        builder
                            .ins()
                            .call(file_write_str_ref, &[file_path_ptr, val]);
                    }
                    AotValueType::Ptr => {
                        builder
                            .ins()
                            .call(file_write_str_ref, &[file_path_ptr, null_ptr]);
                    }
                    _ => {
                        builder
                            .ins()
                            .call(file_write_i64_ref, &[file_path_ptr, val]);
                    }
                }

                if let Some(h) = hint {
                    let hint_ptr =
                        Self::get_or_create_string_ptr(module, format_strings, builder, h)?;
                    builder
                        .ins()
                        .call(file_write_str_ref, &[file_path_ptr, hint_ptr]);
                }
            }

            let end_ptr = Self::get_or_create_string_ptr(module, format_strings, builder, end)?;
            builder
                .ins()
                .call(file_write_str_ref, &[file_path_ptr, end_ptr]);
            return Ok(());
        }

        let has_styling = opts.bold
            || opts.italic
            || opts.underline
            || opts.strikethrough
            || opts.color.is_some()
            || opts.background.is_some();

        if has_styling {
            let mut codes: Vec<String> = Vec::with_capacity(6);
            if opts.bold {
                codes.push("1".to_string());
            }
            if opts.italic {
                codes.push("3".to_string());
            }
            if opts.underline {
                codes.push("4".to_string());
            }
            if opts.strikethrough {
                codes.push("9".to_string());
            }
            if let Some(hex) = opts.color.as_deref() {
                if let Some((r, g, b)) = parse_hex_color(hex) {
                    codes.push(
                        make_fg_color_escape(r, g, b)
                            .trim_start_matches("\x1b[")
                            .trim_end_matches('m')
                            .to_string(),
                    );
                }
            }
            if let Some(hex) = opts.background.as_deref() {
                if let Some((r, g, b)) = parse_hex_color(hex) {
                    codes.push(
                        make_bg_color_escape(r, g, b)
                            .trim_start_matches("\x1b[")
                            .trim_end_matches('m')
                            .to_string(),
                    );
                }
            }
            if !codes.is_empty() {
                let style = format!("\x1b[{}m", codes.join(";"));
                let style_ptr =
                    Self::get_or_create_string_ptr(module, format_strings, builder, &style)?;
                builder.ins().call(print_str_ref, &[style_ptr]);
            }
        }

        if print_args.is_empty() {
            let end_ptr = Self::get_or_create_string_ptr(module, format_strings, builder, end)?;
            builder.ins().call(print_str_ref, &[end_ptr]);
        } else {
            // Determine pretty print mode for handles
            let pretty_mode: i64 = match opts.pretty.as_deref() {
                Some("compact") => 2,
                Some("simple") => 3,
                Some("full") | Some("true") => 1,
                Some(_) if pretty_enabled => 1,
                _ => 0,
            };

            for (i, arg_id) in print_args.iter().enumerate() {
                if i > 0 {
                    let sep_ptr =
                        Self::get_or_create_string_ptr(module, format_strings, builder, sep)?;
                    builder.ins().call(print_str_ref, &[sep_ptr]);
                }

                let val = if let Some(s) = const_strings.get(arg_id) {
                    Self::get_or_create_string_ptr(module, format_strings, builder, s)?
                } else {
                    value_map
                        .get(arg_id)
                        .copied()
                        .unwrap_or_else(|| builder.ins().iconst(types::I64, 0))
                };
                let val_type = value_types
                    .get(arg_id)
                    .cloned()
                    .unwrap_or(AotValueType::Int);
                let is_known_null = const_nulls.contains(arg_id);

                // If pretty printing is enabled, wrap all values and use unified print
                if pretty_enabled {
                    let wrapped_handle = if is_known_null {
                        Self::call_wrap_null(builder, module)?
                    } else {
                        match val_type {
                            AotValueType::Handle => val, // Already a handle
                            AotValueType::Bool => Self::call_wrap_bool(builder, module, val)?,
                            AotValueType::Char => {
                                let extended = Self::to_i64_unsigned(builder, val);
                                Self::call_runtime_fn_1(builder, module, "jit_wrap_char", extended)?
                            }
                            AotValueType::F64 | AotValueType::Float => {
                                Self::call_wrap_f64(builder, module, val)?
                            }
                            AotValueType::F32 => Self::call_wrap_f32(builder, module, val)?,
                            AotValueType::String => Self::call_wrap_str(builder, module, val)?,
                            AotValueType::Ptr => Self::call_wrap_null(builder, module)?,
                            AotValueType::U8 => {
                                let extended = Self::to_i64_unsigned(builder, val);
                                Self::call_runtime_fn_1(builder, module, "jit_wrap_u8", extended)?
                            }
                            AotValueType::U16 => {
                                let extended = Self::to_i64_unsigned(builder, val);
                                Self::call_runtime_fn_1(builder, module, "jit_wrap_u16", extended)?
                            }
                            AotValueType::U32 => {
                                let extended = Self::to_i64_unsigned(builder, val);
                                Self::call_runtime_fn_1(builder, module, "jit_wrap_u32", extended)?
                            }
                            AotValueType::U64 => {
                                Self::call_runtime_fn_1(builder, module, "jit_wrap_u64", val)?
                            }
                            AotValueType::I8 => {
                                let extended = Self::to_i64_signed(builder, val);
                                Self::call_runtime_fn_1(builder, module, "jit_wrap_i8", extended)?
                            }
                            AotValueType::I16 => {
                                let extended = Self::to_i64_signed(builder, val);
                                Self::call_runtime_fn_1(builder, module, "jit_wrap_i16", extended)?
                            }
                            AotValueType::I32 => {
                                let extended = Self::to_i64_signed(builder, val);
                                Self::call_runtime_fn_1(builder, module, "jit_wrap_i32", extended)?
                            }
                            _ => Self::call_wrap_i64(builder, module, val)?,
                        }
                    };
                    Self::call_print_value(builder, module, wrapped_handle, pretty_mode)?;
                    continue;
                }

                // Non-pretty path: print values directly without wrapping
                match val_type {
                    AotValueType::Handle => {
                        Self::call_print_value(builder, module, val, 0)?;
                    }
                    AotValueType::Bool => {
                        let cond = builder.ins().icmp_imm(IntCC::NotEqual, val, 0);
                        let ptr = builder.ins().select(cond, true_ptr, false_ptr);
                        builder.ins().call(print_str_ref, &[ptr]);
                    }
                    AotValueType::F64 | AotValueType::Float => {
                        builder.ins().call(print_f64_ref, &[val]);
                    }
                    AotValueType::F32 => {
                        builder.ins().call(print_f32_ref, &[val]);
                    }
                    AotValueType::String => {
                        Self::call_print_value(builder, module, val, 0)?;
                    }
                    AotValueType::Ptr => {
                        let is_null = builder.ins().icmp_imm(IntCC::Equal, val, 0);
                        let string_ptr = builder.ins().select(is_null, null_ptr, val);
                        let text = Self::call_wrap_str(builder, module, string_ptr)?;
                        Self::call_print_value(builder, module, text, 0)?;
                    }
                    // Smaller unsigned integer types - zero extend to I64
                    AotValueType::U8 => {
                        let extended = Self::to_i64_unsigned(builder, val);
                        Self::call_print_i64(builder, module, extended, print_newline)?;
                    }
                    AotValueType::U16 => {
                        let extended = Self::to_i64_unsigned(builder, val);
                        Self::call_print_i64(builder, module, extended, print_newline)?;
                    }
                    AotValueType::U32 => {
                        let extended = Self::to_i64_unsigned(builder, val);
                        Self::call_print_i64(builder, module, extended, print_newline)?;
                    }
                    // Smaller signed integer types - sign extend to I64
                    AotValueType::I8 => {
                        let extended = Self::to_i64_signed(builder, val);
                        Self::call_print_i64(builder, module, extended, print_newline)?;
                    }
                    AotValueType::I16 => {
                        let extended = Self::to_i64_signed(builder, val);
                        Self::call_print_i64(builder, module, extended, print_newline)?;
                    }
                    AotValueType::I32 => {
                        let extended = Self::to_i64_signed(builder, val);
                        Self::call_print_i64(builder, module, extended, print_newline)?;
                    }
                    AotValueType::U64 => {
                        Self::call_print_u64(builder, module, val, print_newline)?;
                    }
                    // I64, Int, Unknown, and mistyped boxed integers.
                    _ => {
                        Self::call_print_i64(builder, module, val, print_newline)?;
                    }
                }
            }

            let end_ptr = Self::get_or_create_string_ptr(module, format_strings, builder, end)?;
            builder.ins().call(print_str_ref, &[end_ptr]);
        }

        if has_styling {
            let reset_ptr =
                Self::get_or_create_string_ptr(module, format_strings, builder, "\x1b[0m")?;
            builder.ins().call(print_str_ref, &[reset_ptr]);
        }

        if opts.flush {
            builder.ins().call(print_flush_ref, &[]);
        }

        Ok(())
    }

    fn global_type_size(ty: crate::backends::common::lir::LirType) -> usize {
        use crate::backends::common::lir::LirType;
        match ty {
            LirType::I8 | LirType::U8 | LirType::Bool => 1,
            LirType::I16 | LirType::U16 => 2,
            LirType::I32 | LirType::U32 | LirType::F32 => 4,
            LirType::I64 | LirType::U64 | LirType::F64 | LirType::Ptr => 8,
            LirType::I128 | LirType::U128 => 16,
            LirType::Void => 0,
        }
    }

    fn global_clif_type(ty: crate::backends::common::lir::LirType) -> types::Type {
        use crate::backends::common::lir::LirType;
        match ty {
            LirType::I8 | LirType::U8 | LirType::Bool => types::I8,
            LirType::I16 | LirType::U16 => types::I16,
            LirType::I32 | LirType::U32 => types::I32,
            LirType::I64 | LirType::U64 | LirType::Ptr => types::I64,
            LirType::I128 | LirType::U128 => types::I128,
            LirType::F32 => types::F32,
            LirType::F64 => types::F64,
            LirType::Void => types::I64,
        }
    }

    // ========================================================================
    // Runtime bridge call helpers
    // ========================================================================

    /// Call a runtime function with no arguments, returns u64
    /// Unwrap `Handle`-typed operands of raw-number instructions into raw
    /// machine values via the runtime bridge.
    ///
    /// Covers exactly the arithmetic, comparison and conversion
    /// instructions delegated to the shared AOT lowering, which consumes
    /// raw numbers. `CmpEqI64`/`CmpNeI64` are intentionally excluded:
    /// handle equality routes through `jit_str_eq`, which compares the
    /// underlying runtime values. The unwrap overwrites the operand's
    /// entry in `value_map`/`value_types` so every later consumer of the
    /// same ValueId sees the raw value; non-numeric handles raise a loud
    /// pending exception inside the bridge instead of silently producing
    /// garbage.
    fn try_lower_bigint_instruction(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        value_map: &mut HashMap<ValueId, Value>,
        value_types: &mut HashMap<ValueId, AotValueType>,
        inst: &LirInst,
    ) -> Result<bool, String> {
        let is_bigint = |id: &ValueId| matches!(value_types.get(id), Some(AotValueType::BigInt));
        let as_handle = |builder: &mut FunctionBuilder,
                         module: &mut JITModule,
                         value_map: &HashMap<ValueId, Value>,
                         value_types: &HashMap<ValueId, AotValueType>,
                         id: &ValueId|
         -> Result<Value, String> {
            let v = value_map
                .get(id)
                .copied()
                .ok_or_else(|| format!("Value {} not found", id))?;
            match value_types.get(id) {
                Some(
                    AotValueType::BigInt
                    | AotValueType::Handle
                    | AotValueType::U128
                    | AotValueType::I128,
                ) => Ok(v),
                _ => Self::call_runtime_fn_1(builder, module, "jit_wrap_i64", v),
            }
        };

        let is_wide = |id: &ValueId| {
            matches!(
                value_types.get(id),
                Some(AotValueType::U128 | AotValueType::I128)
            )
        };
        match inst {
            LirInst::CheckedInt {
                op,
                dst,
                overflow,
                a,
                b,
                ..
            } if is_wide(a) || is_wide(b) => {
                let op_fn = match op {
                    CheckedOp::Add => "jit_wide_add",
                    CheckedOp::Sub => "jit_wide_sub",
                    CheckedOp::Mul => "jit_wide_mul",
                    CheckedOp::UDiv | CheckedOp::URem => return Ok(false),
                };
                let lhs = as_handle(builder, module, value_map, value_types, a)?;
                let rhs = as_handle(builder, module, value_map, value_types, b)?;
                let res = Self::call_runtime_fn_2(builder, module, op_fn, lhs, rhs)?;
                let no = builder.ins().iconst(types::I8, 0);
                value_map.insert(*overflow, no);
                value_types.insert(*overflow, AotValueType::Bool);
                value_map.insert(*dst, res);
                let result_ty = if matches!(value_types.get(a), Some(AotValueType::I128))
                    || matches!(value_types.get(b), Some(AotValueType::I128))
                {
                    AotValueType::I128
                } else {
                    AotValueType::U128
                };
                value_types.insert(*dst, result_ty);
                Ok(true)
            }
            LirInst::CheckedInt {
                op,
                dst,
                overflow,
                a,
                b,
                ..
            } if is_bigint(a) || is_bigint(b) => {
                let unchecked = match op {
                    CheckedOp::Add => LirInst::AddI64(*dst, *a, *b),
                    CheckedOp::Sub => LirInst::SubI64(*dst, *a, *b),
                    CheckedOp::Mul => LirInst::MulI64(*dst, *a, *b),
                    CheckedOp::UDiv => LirInst::DivI64(*dst, *a, *b),
                    CheckedOp::URem => LirInst::ModI64(*dst, *a, *b),
                };
                let no = builder.ins().iconst(types::I8, 0);
                value_map.insert(*overflow, no);
                value_types.insert(*overflow, AotValueType::Bool);
                Self::try_lower_bigint_instruction(
                    builder,
                    module,
                    value_map,
                    value_types,
                    &unchecked,
                )
            }
            LirInst::IntOutOfRange {
                overflow,
                value,
                ty,
            } if is_bigint(value) => {
                let big = as_handle(builder, module, value_map, value_types, value)?;
                let Some(kind) = Self::number_kind(*ty) else {
                    return Ok(false);
                };
                let kind = builder.ins().iconst(types::I64, kind as i64);
                let failed =
                    Self::call_runtime_fn_2(builder, module, "jit_bigint_misfits", big, kind)?;
                let failed = builder.ins().ireduce(types::I8, failed);
                value_map.insert(*overflow, failed);
                value_types.insert(*overflow, AotValueType::Bool);
                // The destination, which comes after the check, holds a word.
                let word = Self::call_runtime_fn_2(builder, module, "jit_bigint_word", big, kind)?;
                value_map.insert(*value, word);
                value_types.insert(*value, AotValueType::Int);
                Ok(true)
            }
            LirInst::AddI64(dst, a, b)
            | LirInst::SubI64(dst, a, b)
            | LirInst::MulI64(dst, a, b)
            | LirInst::DivI64(dst, a, b)
            | LirInst::ModI64(dst, a, b)
                if is_bigint(a) || is_bigint(b) =>
            {
                let op_fn = match inst {
                    LirInst::AddI64(..) => "jit_bigint_add",
                    LirInst::SubI64(..) => "jit_bigint_sub",
                    LirInst::MulI64(..) => "jit_bigint_mul",
                    LirInst::DivI64(..) => "jit_bigint_div",
                    LirInst::ModI64(..) => "jit_bigint_mod",
                    _ => unreachable!(),
                };
                let lhs = as_handle(builder, module, value_map, value_types, a)?;
                let rhs = as_handle(builder, module, value_map, value_types, b)?;
                let res = Self::call_runtime_fn_2(builder, module, op_fn, lhs, rhs)?;
                value_map.insert(*dst, res);
                value_types.insert(*dst, AotValueType::BigInt);
                Ok(true)
            }
            LirInst::I64ToF64(dst, a) if is_bigint(a) => {
                let big = as_handle(builder, module, value_map, value_types, a)?;
                let kind = builder
                    .ins()
                    .iconst(types::I64, adesh_runtime::words::kind::F64 as i64);
                let bits = Self::call_runtime_fn_2(builder, module, "jit_bigint_word", big, kind)?;
                let number = builder.ins().bitcast(types::F64, MemFlags::new(), bits);
                value_map.insert(*dst, number);
                value_types.insert(*dst, AotValueType::F64);
                Ok(true)
            }
            LirInst::NegI64(dst, a) if is_bigint(a) => {
                let lhs = as_handle(builder, module, value_map, value_types, a)?;
                let res = Self::call_runtime_fn_1(builder, module, "jit_bigint_neg", lhs)?;
                value_map.insert(*dst, res);
                value_types.insert(*dst, AotValueType::BigInt);
                Ok(true)
            }
            LirInst::CmpEqI64(dst, a, b)
            | LirInst::CmpNeI64(dst, a, b)
            | LirInst::CmpLtI64(dst, a, b)
            | LirInst::CmpLeI64(dst, a, b)
            | LirInst::CmpGtI64(dst, a, b)
            | LirInst::CmpGeI64(dst, a, b)
                if is_bigint(a) || is_bigint(b) =>
            {
                let lhs = as_handle(builder, module, value_map, value_types, a)?;
                let rhs = as_handle(builder, module, value_map, value_types, b)?;
                let ord = Self::call_runtime_fn_2(builder, module, "jit_bigint_cmp", lhs, rhs)?;
                let zero = builder.ins().iconst(types::I64, 0);
                let cc = match inst {
                    LirInst::CmpEqI64(..) => IntCC::Equal,
                    LirInst::CmpNeI64(..) => IntCC::NotEqual,
                    LirInst::CmpLtI64(..) => IntCC::SignedLessThan,
                    LirInst::CmpLeI64(..) => IntCC::SignedLessThanOrEqual,
                    LirInst::CmpGtI64(..) => IntCC::SignedGreaterThan,
                    LirInst::CmpGeI64(..) => IntCC::SignedGreaterThanOrEqual,
                    _ => unreachable!(),
                };
                let cmp_i1 = builder.ins().icmp(cc, ord, zero);
                let res = builder.ins().uextend(types::I64, cmp_i1);
                value_map.insert(*dst, res);
                value_types.insert(*dst, AotValueType::Bool);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn unwrap_handle_operands(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        value_map: &mut HashMap<ValueId, Value>,
        value_types: &mut HashMap<ValueId, AotValueType>,
        inst: &LirInst,
    ) -> Result<Vec<(ValueId, Value, AotValueType)>, String> {
        let mut is_float = false;
        let mut operands: Vec<&ValueId> = Vec::with_capacity(2);
        match inst {
            // Integer-domain binary operations
            LirInst::AddI64(_, a, b)
            | LirInst::SubI64(_, a, b)
            | LirInst::MulI64(_, a, b)
            | LirInst::CheckedInt { a, b, .. }
            | LirInst::DivI64(_, a, b)
            | LirInst::ModI64(_, a, b)
            | LirInst::And(_, a, b)
            | LirInst::Or(_, a, b)
            | LirInst::BitAnd(_, a, b)
            | LirInst::BitOr(_, a, b)
            | LirInst::BitXor(_, a, b)
            | LirInst::Shl(_, a, b)
            | LirInst::Shr(_, a, b)
            | LirInst::CmpLtI64(_, a, b)
            | LirInst::CmpLeI64(_, a, b)
            | LirInst::CmpGtI64(_, a, b)
            | LirInst::CmpGeI64(_, a, b) => {
                operands.push(a);
                operands.push(b);
            }
            // Float-domain binary operations
            LirInst::AddF64(_, a, b)
            | LirInst::SubF64(_, a, b)
            | LirInst::MulF64(_, a, b)
            | LirInst::DivF64(_, a, b)
            | LirInst::CmpLtF64(_, a, b)
            | LirInst::CmpLeF64(_, a, b)
            | LirInst::CmpGtF64(_, a, b)
            | LirInst::CmpGeF64(_, a, b)
            | LirInst::CmpEqF64(_, a, b)
            | LirInst::CmpNeF64(_, a, b) => {
                operands.push(a);
                operands.push(b);
                is_float = true;
            }
            // Integer-domain unary operations
            LirInst::NegI64(_, a)
            | LirInst::Not(_, a)
            | LirInst::IntOutOfRange { value: a, .. } => {
                operands.push(a);
            }
            // Float-domain unary operations and conversions
            LirInst::FloatToInt(_, a, _) | LirInst::NegF64(_, a) | LirInst::F64ToI64(_, a) => {
                operands.push(a);
                is_float = true;
            }
            LirInst::I64ToF64(_, a) => {
                operands.push(a);
            }
            _ => return Ok(Vec::new()),
        }

        let mut handles = Vec::new();
        for id in operands {
            let Some(ty) = value_types.get(id).cloned() else {
                continue;
            };
            // u128 and i128 constants are boxed so both words survive. Integer
            // casts mask the low word, which is the number only after unboxing.
            let wide = matches!(
                ty,
                AotValueType::U128 | AotValueType::I128 | AotValueType::BigInt
            );
            if !matches!(ty, AotValueType::Handle) && !wide {
                continue;
            }
            let Some(&v) = value_map.get(id) else {
                continue;
            };
            let unwrapped = if is_float {
                Self::call_runtime_fn_1_ret_f64(builder, module, "jit_unwrap_f64", v)?
            } else if wide {
                Self::call_runtime_fn_1(builder, module, "jit_unwrap_low64", v)?
            } else {
                Self::call_runtime_fn_1(builder, module, "jit_unwrap_i64", v)?
            };
            handles.push((*id, v, ty));
            value_map.insert(*id, unwrapped);
            value_types.insert(
                *id,
                if is_float {
                    AotValueType::F64
                } else {
                    AotValueType::Int
                },
            );
        }
        Ok(handles)
    }

    fn call_runtime_fn_0(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        fn_name: &str,
    ) -> Result<Value, String> {
        let mut sig = module.make_signature();
        sig.call_conv = CallConv::triple_default(module.isa().triple());
        sig.returns.push(AbiParam::new(types::I64));

        let func_id = module
            .declare_function(fn_name, Linkage::Import, &sig)
            .map_err(|e| format!("Failed to declare {}: {}", fn_name, e))?;
        let func_ref = module.declare_func_in_func(func_id, builder.func);

        let call_inst = builder.ins().call(func_ref, &[]);
        let results = builder.inst_results(call_inst);
        Ok(results[0])
    }

    /// Call a runtime function with one u64 argument, returns u64
    fn call_runtime_fn_1(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        fn_name: &str,
        arg0: Value,
    ) -> Result<Value, String> {
        let mut sig = module.make_signature();
        sig.call_conv = CallConv::triple_default(module.isa().triple());
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));

        let func_id = module
            .declare_function(fn_name, Linkage::Import, &sig)
            .map_err(|e| format!("Failed to declare {}: {}", fn_name, e))?;
        let func_ref = module.declare_func_in_func(func_id, builder.func);

        let arg0 = Self::to_i64_unsigned(builder, arg0);
        let call_inst = builder.ins().call(func_ref, &[arg0]);
        let results = builder.inst_results(call_inst);
        Ok(results[0])
    }

    /// Call a runtime function with one u64 argument, returns f64
    fn call_runtime_fn_1_ret_f64(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        fn_name: &str,
        arg0: Value,
    ) -> Result<Value, String> {
        let mut sig = module.make_signature();
        sig.call_conv = CallConv::triple_default(module.isa().triple());
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::F64));

        let func_id = module
            .declare_function(fn_name, Linkage::Import, &sig)
            .map_err(|e| format!("Failed to declare {}: {}", fn_name, e))?;
        let func_ref = module.declare_func_in_func(func_id, builder.func);

        let arg0 = Self::to_i64_unsigned(builder, arg0);
        let call_inst = builder.ins().call(func_ref, &[arg0]);
        let results = builder.inst_results(call_inst);
        Ok(results[0])
    }

    /// Call a runtime function with two u64 arguments, returns u64
    fn call_runtime_fn_2(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        fn_name: &str,
        arg0: Value,
        arg1: Value,
    ) -> Result<Value, String> {
        let mut sig = module.make_signature();
        sig.call_conv = CallConv::triple_default(module.isa().triple());
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));

        let func_id = module
            .declare_function(fn_name, Linkage::Import, &sig)
            .map_err(|e| format!("Failed to declare {}: {}", fn_name, e))?;
        let func_ref = module.declare_func_in_func(func_id, builder.func);

        let arg0 = Self::to_i64_unsigned(builder, arg0);
        let arg1 = Self::to_i64_unsigned(builder, arg1);
        let call_inst = builder.ins().call(func_ref, &[arg0, arg1]);
        let results = builder.inst_results(call_inst);
        Ok(results[0])
    }

    /// Call a runtime function with 1 i64 argument, returning f64
    fn call_runtime_fn_1_f64(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        fn_name: &str,
        arg0: Value,
    ) -> Result<Value, String> {
        let mut sig = module.make_signature();
        sig.call_conv = CallConv::triple_default(module.isa().triple());
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::F64));

        let func_id = module
            .declare_function(fn_name, Linkage::Import, &sig)
            .map_err(|e| format!("Failed to declare {}: {}", fn_name, e))?;
        let func_ref = module.declare_func_in_func(func_id, builder.func);
        let call_inst = builder.ins().call(func_ref, &[arg0]);
        let results = builder.inst_results(call_inst);
        Ok(results[0])
    }

    /// Call a runtime function with u64, f64 arguments, returns u64
    fn call_runtime_fn_2_f64(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        fn_name: &str,
        arg0: Value,
        arg1: Value,
    ) -> Result<Value, String> {
        let mut sig = module.make_signature();
        sig.call_conv = CallConv::triple_default(module.isa().triple());
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::F64));
        sig.returns.push(AbiParam::new(types::I64));

        let func_id = module
            .declare_function(fn_name, Linkage::Import, &sig)
            .map_err(|e| format!("Failed to declare {}: {}", fn_name, e))?;
        let func_ref = module.declare_func_in_func(func_id, builder.func);

        let arg0 = Self::to_i64_unsigned(builder, arg0);
        let call_inst = builder.ins().call(func_ref, &[arg0, arg1]);
        let results = builder.inst_results(call_inst);
        Ok(results[0])
    }

    /// Call a runtime function with u64, f32 arguments, returns u64
    fn call_runtime_fn_2_f32(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        fn_name: &str,
        arg0: Value,
        arg1: Value,
    ) -> Result<Value, String> {
        let mut sig = module.make_signature();
        sig.call_conv = CallConv::triple_default(module.isa().triple());
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::F32));
        sig.returns.push(AbiParam::new(types::I64));

        let func_id = module
            .declare_function(fn_name, Linkage::Import, &sig)
            .map_err(|e| format!("Failed to declare {}: {}", fn_name, e))?;
        let func_ref = module.declare_func_in_func(func_id, builder.func);

        let arg0 = Self::to_i64_unsigned(builder, arg0);
        let call_inst = builder.ins().call(func_ref, &[arg0, arg1]);
        let results = builder.inst_results(call_inst);
        Ok(results[0])
    }

    /// Call print function with f64 value and i64 newline flag
    #[allow(dead_code)]
    fn call_print_f64(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        value: Value,
        newline: Value,
    ) -> Result<Value, String> {
        let mut sig = module.make_signature();
        sig.call_conv = CallConv::triple_default(module.isa().triple());
        sig.params.push(AbiParam::new(types::F64));
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));

        // Use a unique name to avoid conflicts
        let fn_name = "jit_print_f64";
        let func_id = module
            .declare_function(fn_name, Linkage::Import, &sig)
            .map_err(|e| format!("Failed to declare {}: {}", fn_name, e))?;
        let func_ref = module.declare_func_in_func(func_id, builder.func);

        let value = Self::to_i64_unsigned(builder, value);
        let newline = Self::to_i64_unsigned(builder, newline);
        let call_inst = builder.ins().call(func_ref, &[value, newline]);
        let results = builder.inst_results(call_inst);
        Ok(results[0])
    }

    /// Call print function with i64 value and i64 newline flag
    #[allow(dead_code)]
    fn call_print_i64(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        value: Value,
        newline: Value,
    ) -> Result<Value, String> {
        let mut sig = module.make_signature();
        sig.call_conv = CallConv::triple_default(module.isa().triple());
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));

        // Use a unique name to avoid conflicts
        let fn_name = "jit_print_i64";
        let func_id = module
            .declare_function(fn_name, Linkage::Import, &sig)
            .map_err(|e| format!("Failed to declare {}: {}", fn_name, e))?;
        let func_ref = module.declare_func_in_func(func_id, builder.func);

        let value = Self::to_i64_unsigned(builder, value);
        let newline = Self::to_i64_unsigned(builder, newline);
        let call_inst = builder.ins().call(func_ref, &[value, newline]);
        let results = builder.inst_results(call_inst);
        Ok(results[0])
    }

    /// Call print function with u64 value bits and i64 newline flag
    #[allow(dead_code)]
    fn call_print_u64(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        value: Value,
        newline: Value,
    ) -> Result<Value, String> {
        let mut sig = module.make_signature();
        sig.call_conv = CallConv::triple_default(module.isa().triple());
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));

        let fn_name = "jit_print_u64";
        let func_id = module
            .declare_function(fn_name, Linkage::Import, &sig)
            .map_err(|e| format!("Failed to declare {}: {}", fn_name, e))?;
        let func_ref = module.declare_func_in_func(func_id, builder.func);

        let value = Self::to_i64_unsigned(builder, value);
        let newline = Self::to_i64_unsigned(builder, newline);
        let call_inst = builder.ins().call(func_ref, &[value, newline]);
        let results = builder.inst_results(call_inst);
        Ok(results[0])
    }

    /// Call print function with bool value and i64 newline flag
    #[allow(dead_code)]
    fn call_print_bool(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        value: Value,
        newline: Value,
    ) -> Result<Value, String> {
        let mut sig = module.make_signature();
        sig.call_conv = CallConv::triple_default(module.isa().triple());
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));

        let fn_name = "jit_print_bool";
        let func_id = module
            .declare_function(fn_name, Linkage::Import, &sig)
            .map_err(|e| format!("Failed to declare {}: {}", fn_name, e))?;
        let func_ref = module.declare_func_in_func(func_id, builder.func);

        let call_inst = builder.ins().call(func_ref, &[value, newline]);
        let results = builder.inst_results(call_inst);
        Ok(results[0])
    }

    /// Call print function with string pointer and i64 newline flag
    #[allow(dead_code)]
    fn call_print_str(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        str_ptr: Value,
        newline: Value,
    ) -> Result<Value, String> {
        let mut sig = module.make_signature();
        sig.call_conv = CallConv::triple_default(module.isa().triple());
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));

        // Use a unique name to avoid conflicts
        let fn_name = "jit_print_str_raw";
        let func_id = module
            .declare_function(fn_name, Linkage::Import, &sig)
            .map_err(|e| format!("Failed to declare {}: {}", fn_name, e))?;
        let func_ref = module.declare_func_in_func(func_id, builder.func);

        let str_ptr = Self::to_i64_unsigned(builder, str_ptr);
        let newline = Self::to_i64_unsigned(builder, newline);
        let call_inst = builder.ins().call(func_ref, &[str_ptr, newline]);
        let results = builder.inst_results(call_inst);
        Ok(results[0])
    }

    /// Call print function with object handle and i64 newline flag
    #[allow(dead_code)]
    fn call_print_object(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        handle: Value,
        newline: Value,
    ) -> Result<Value, String> {
        let mut sig = module.make_signature();
        sig.call_conv = CallConv::triple_default(module.isa().triple());
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));

        // Use a unique name to avoid conflicts
        let fn_name = "jit_print_object";
        let func_id = module
            .declare_function(fn_name, Linkage::Import, &sig)
            .map_err(|e| format!("Failed to declare {}: {}", fn_name, e))?;
        let func_ref = module.declare_func_in_func(func_id, builder.func);

        let handle = Self::to_i64_unsigned(builder, handle);
        let newline = Self::to_i64_unsigned(builder, newline);
        let call_inst = builder.ins().call(func_ref, &[handle, newline]);
        let results = builder.inst_results(call_inst);
        Ok(results[0])
    }

    /// Call a runtime function with three u64 arguments, returns u64
    fn call_runtime_fn_3(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        fn_name: &str,
        arg0: Value,
        arg1: Value,
        arg2: Value,
    ) -> Result<Value, String> {
        let mut sig = module.make_signature();
        sig.call_conv = CallConv::triple_default(module.isa().triple());
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));

        let func_id = module
            .declare_function(fn_name, Linkage::Import, &sig)
            .map_err(|e| format!("Failed to declare {}: {}", fn_name, e))?;
        let func_ref = module.declare_func_in_func(func_id, builder.func);

        let arg0 = Self::to_i64_unsigned(builder, arg0);
        let arg1 = Self::to_i64_unsigned(builder, arg1);
        let arg2 = Self::to_i64_unsigned(builder, arg2);
        let call_inst = builder.ins().call(func_ref, &[arg0, arg1, arg2]);
        let results = builder.inst_results(call_inst);
        Ok(results[0])
    }

    /// Call a runtime function with u64, u64, f64 arguments, returns u64
    fn call_runtime_fn_3_f64(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        fn_name: &str,
        arg0: Value,
        arg1: Value,
        arg2: Value,
    ) -> Result<Value, String> {
        let mut sig = module.make_signature();
        sig.call_conv = CallConv::triple_default(module.isa().triple());
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::F64));
        sig.returns.push(AbiParam::new(types::I64));

        let func_id = module
            .declare_function(fn_name, Linkage::Import, &sig)
            .map_err(|e| format!("Failed to declare {}: {}", fn_name, e))?;
        let func_ref = module.declare_func_in_func(func_id, builder.func);

        let arg0 = Self::to_i64_unsigned(builder, arg0);
        let arg1 = Self::to_i64_unsigned(builder, arg1);
        let call_inst = builder.ins().call(func_ref, &[arg0, arg1, arg2]);
        let results = builder.inst_results(call_inst);
        Ok(results[0])
    }

    /// Call a runtime function with 4 u64 arguments, returns u64
    fn call_runtime_fn_4(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        fn_name: &str,
        arg0: Value,
        arg1: Value,
        arg2: Value,
        arg3: Value,
    ) -> Result<Value, String> {
        let mut sig = module.make_signature();
        sig.call_conv = CallConv::triple_default(module.isa().triple());
        for _ in 0..4 {
            sig.params.push(AbiParam::new(types::I64));
        }
        sig.returns.push(AbiParam::new(types::I64));

        let func_id = module
            .declare_function(fn_name, Linkage::Import, &sig)
            .map_err(|e| format!("Failed to declare {}: {}", fn_name, e))?;
        let func_ref = module.declare_func_in_func(func_id, builder.func);

        let a0 = Self::to_i64_unsigned(builder, arg0);
        let a1 = Self::to_i64_unsigned(builder, arg1);
        let a2 = Self::to_i64_unsigned(builder, arg2);
        let a3 = Self::to_i64_unsigned(builder, arg3);
        let call_inst = builder.ins().call(func_ref, &[a0, a1, a2, a3]);
        let results = builder.inst_results(call_inst);
        Ok(results[0])
    }

    /// Encode a value for typed runtime calls (passes float bits directly as i64)
    fn encode_typed_arg(
        builder: &mut FunctionBuilder,
        val: Value,
        val_type: &AotValueType,
    ) -> (Value, i64) {
        let val_ty = builder.func.dfg.value_type(val);
        if val_ty == types::F64
            || val_ty == types::F32
            || matches!(
                val_type,
                AotValueType::F64 | AotValueType::F32 | AotValueType::Float
            )
        {
            let f64_val = Self::to_f64(builder, val);
            let slot = builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                8,
                8,
            ));
            builder.ins().stack_store(f64_val, slot, 0);
            let i64_val = builder.ins().stack_load(types::I64, slot, 0);
            (i64_val, 1i64)
        } else if *val_type == AotValueType::String || *val_type == AotValueType::Ptr {
            (Self::to_i64_unsigned(builder, val), 2i64)
        } else if *val_type == AotValueType::Bool {
            (Self::to_i64_unsigned(builder, val), 3i64)
        } else if *val_type == AotValueType::Handle {
            (Self::to_i64_unsigned(builder, val), 4i64)
        } else {
            (Self::to_i64_unsigned(builder, val), 0i64)
        }
    }

    /// Call a runtime function with 7 u64 arguments, returns u64
    fn call_runtime_fn_7(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        fn_name: &str,
        arg0: Value,
        arg1: Value,
        arg2: Value,
        arg3: Value,
        arg4: Value,
        arg5: Value,
        arg6: Value,
    ) -> Result<Value, String> {
        let mut sig = module.make_signature();
        sig.call_conv = CallConv::triple_default(module.isa().triple());
        for _ in 0..7 {
            sig.params.push(AbiParam::new(types::I64));
        }
        sig.returns.push(AbiParam::new(types::I64));

        let func_id = module
            .declare_function(fn_name, Linkage::Import, &sig)
            .map_err(|e| format!("Failed to declare {}: {}", fn_name, e))?;
        let func_ref = module.declare_func_in_func(func_id, builder.func);

        let a0 = Self::to_i64_unsigned(builder, arg0);
        let a1 = Self::to_i64_unsigned(builder, arg1);
        let a2 = Self::to_i64_unsigned(builder, arg2);
        let a3 = Self::to_i64_unsigned(builder, arg3);
        let a4 = Self::to_i64_unsigned(builder, arg4);
        let a5 = Self::to_i64_unsigned(builder, arg5);
        let a6 = Self::to_i64_unsigned(builder, arg6);
        let call_inst = builder.ins().call(func_ref, &[a0, a1, a2, a3, a4, a5, a6]);
        let results = builder.inst_results(call_inst);
        Ok(results[0])
    }

    /// Call a runtime function with 10 u64 arguments, returns u64
    fn call_runtime_fn_10(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        fn_name: &str,
        arg0: Value,
        arg1: Value,
        arg2: Value,
        arg3: Value,
        arg4: Value,
        arg5: Value,
        arg6: Value,
        arg7: Value,
        arg8: Value,
        arg9: Value,
    ) -> Result<Value, String> {
        let mut sig = module.make_signature();
        sig.call_conv = CallConv::triple_default(module.isa().triple());
        for _ in 0..10 {
            sig.params.push(AbiParam::new(types::I64));
        }
        sig.returns.push(AbiParam::new(types::I64));

        let func_id = module
            .declare_function(fn_name, Linkage::Import, &sig)
            .map_err(|e| format!("Failed to declare {}: {}", fn_name, e))?;
        let func_ref = module.declare_func_in_func(func_id, builder.func);

        let a0 = Self::to_i64_unsigned(builder, arg0);
        let a1 = Self::to_i64_unsigned(builder, arg1);
        let a2 = Self::to_i64_unsigned(builder, arg2);
        let a3 = Self::to_i64_unsigned(builder, arg3);
        let a4 = Self::to_i64_unsigned(builder, arg4);
        let a5 = Self::to_i64_unsigned(builder, arg5);
        let a6 = Self::to_i64_unsigned(builder, arg6);
        let a7 = Self::to_i64_unsigned(builder, arg7);
        let a8 = Self::to_i64_unsigned(builder, arg8);
        let a9 = Self::to_i64_unsigned(builder, arg9);
        let call_inst = builder
            .ins()
            .call(func_ref, &[a0, a1, a2, a3, a4, a5, a6, a7, a8, a9]);
        let results = builder.inst_results(call_inst);
        Ok(results[0])
    }

    /// Call jit_print_value to print a handle with pretty mode
    fn call_print_value(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        handle: Value,
        mode: i64,
    ) -> Result<(), String> {
        let mut sig = module.make_signature();
        sig.call_conv = CallConv::triple_default(module.isa().triple());
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));

        let func_id = module
            .declare_function("jit_print_value", Linkage::Import, &sig)
            .map_err(|e| format!("Failed to declare jit_print_value: {}", e))?;
        let func_ref = module.declare_func_in_func(func_id, builder.func);

        let mode_val = builder.ins().iconst(types::I64, mode);
        builder.ins().call(func_ref, &[handle, mode_val]);
        Ok(())
    }

    /// Call jit_print_with_options to print a handle using runtime options object
    #[allow(dead_code)]
    fn call_print_with_options(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        handle: Value,
        options_handle: Value,
    ) -> Result<(), String> {
        let mut sig = module.make_signature();
        sig.call_conv = CallConv::triple_default(module.isa().triple());
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));

        let func_id = module
            .declare_function("jit_print_with_options", Linkage::Import, &sig)
            .map_err(|e| format!("Failed to declare jit_print_with_options: {}", e))?;
        let func_ref = module.declare_func_in_func(func_id, builder.func);

        let handle = Self::to_i64_unsigned(builder, handle);
        let options_handle = Self::to_i64_unsigned(builder, options_handle);
        builder.ins().call(func_ref, &[handle, options_handle]);
        Ok(())
    }

    /// Box `value` for an untyped parameter or return, keeping a declared width.
    fn box_untyped_argument(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        func: &LirFunction,
        id: ValueId,
        value: Value,
        ty: Option<&AotValueType>,
    ) -> Result<Value, String> {
        if matches!(ty, Some(AotValueType::Handle | AotValueType::BigInt)) {
            return Ok(value);
        }
        let declared = match func.static_types.get(&id) {
            Some(crate::backends::common::lir::LirType::U8) => Some(AotValueType::U8),
            Some(crate::backends::common::lir::LirType::U16) => Some(AotValueType::U16),
            Some(crate::backends::common::lir::LirType::U32) => Some(AotValueType::U32),
            Some(crate::backends::common::lir::LirType::U64) => Some(AotValueType::U64),
            Some(crate::backends::common::lir::LirType::I8) => Some(AotValueType::I8),
            Some(crate::backends::common::lir::LirType::I16) => Some(AotValueType::I16),
            Some(crate::backends::common::lir::LirType::I32) => Some(AotValueType::I32),
            Some(crate::backends::common::lir::LirType::I64) => Some(AotValueType::I64),
            Some(crate::backends::common::lir::LirType::U128) => Some(AotValueType::U128),
            Some(crate::backends::common::lir::LirType::I128) => Some(AotValueType::I128),
            Some(crate::backends::common::lir::LirType::Bool) => Some(AotValueType::Bool),
            Some(crate::backends::common::lir::LirType::F32) => Some(AotValueType::F32),
            Some(crate::backends::common::lir::LirType::F64) => Some(AotValueType::F64),
            _ => None,
        };
        // Untyped integer literals are compiled as `Int`, while lowering still
        // records the width the value fits. Prefer that width over `Int`.
        let chosen = match (ty, declared.as_ref()) {
            (Some(AotValueType::Int) | None, Some(declared)) => declared,
            (Some(ty), _) => ty,
            (None, None) => &AotValueType::Int,
        };
        if matches!(chosen, AotValueType::Int) {
            let word = Self::to_i64_signed(builder, value);
            return Self::call_runtime_fn_1(builder, module, "jit_box_untyped_word", word);
        }
        if matches!(chosen, AotValueType::Handle | AotValueType::BigInt) {
            return Ok(value);
        }
        Self::box_equality_operand(builder, module, value, chosen, false)
    }

    fn box_equality_operand(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        val: Value,
        ty: &AotValueType,
        is_null: bool,
    ) -> Result<Value, String> {
        if is_null {
            return Self::call_wrap_null(builder, module);
        }
        match ty {
            AotValueType::Handle | AotValueType::Unknown => Ok(val),
            AotValueType::String | AotValueType::Ptr => Self::call_wrap_str(builder, module, val),
            AotValueType::Bool => Self::call_wrap_bool(builder, module, val),
            AotValueType::Float | AotValueType::F64 => Self::call_wrap_f64(builder, module, val),
            AotValueType::F32 => Self::call_wrap_f32(builder, module, val),
            AotValueType::U8
            | AotValueType::U16
            | AotValueType::U32
            | AotValueType::U64
            | AotValueType::Char => {
                let val = Self::to_i64_unsigned(builder, val);
                let helper = match ty {
                    AotValueType::U8 => "jit_wrap_u8",
                    AotValueType::U16 => "jit_wrap_u16",
                    AotValueType::U32 => "jit_wrap_u32",
                    AotValueType::U64 => "jit_wrap_u64",
                    _ => "jit_wrap_char",
                };
                Self::call_runtime_fn_1(builder, module, helper, val)
            }
            AotValueType::U128 | AotValueType::I128 => {
                // Constants and locals already hold the boxed 128-bit value.
                let helper = if matches!(ty, AotValueType::U128) {
                    "jit_wrap_u128"
                } else {
                    "jit_wrap_i128"
                };
                Self::call_runtime_fn_1(builder, module, helper, val)
            }
            AotValueType::I8 | AotValueType::I16 | AotValueType::I32 | AotValueType::I64 => {
                let val = Self::to_i64_signed(builder, val);
                let helper = match ty {
                    AotValueType::I8 => "jit_wrap_i8",
                    AotValueType::I16 => "jit_wrap_i16",
                    AotValueType::I32 => "jit_wrap_i32",
                    _ => "jit_wrap_fixed_i64",
                };
                Self::call_runtime_fn_1(builder, module, helper, val)
            }
            _ => Self::call_wrap_i64(builder, module, val),
        }
    }

    /// Whether a value of type `ty` counts as true, as zero or not zero.
    fn truth_of(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        value: Value,
        ty: Option<AotValueType>,
    ) -> Result<Value, String> {
        let class = builder.func.dfg.value_type(value);
        Ok(match ty {
            Some(AotValueType::Handle) => {
                Self::call_runtime_fn_1(builder, module, "jit_is_truthy", value)?
            }
            Some(AotValueType::Int) | None if class == types::I64 => {
                Self::untyped_word_is_truthy(builder, module, value)?
            }
            _ if class.is_float() => {
                // NaN is false.
                let zero = builder.ins().f64const(0.0);
                let number = Self::to_f64(builder, value);
                builder.ins().fcmp(FloatCC::OrderedNotEqual, number, zero)
            }
            Some(AotValueType::String) => {
                let handle = Self::call_wrap_str(builder, module, value)?;
                Self::call_runtime_fn_1(builder, module, "jit_is_truthy", handle)?
            }
            _ => value,
        })
    }

    /// Condition on a word of unknown type: an integer or a runtime handle.
    /// Only words with the handle tag need the runtime.
    fn untyped_word_is_truthy(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        word: Value,
    ) -> Result<Value, String> {
        let ask = builder.create_block();
        let done = builder.create_block();
        builder.append_block_param(done, types::I64);
        builder.set_cold_block(ask);
        let tag = builder.ins().ushr_imm(word, 62);
        let is_tagged = builder.ins().icmp_imm(IntCC::Equal, tag, 1);
        builder
            .ins()
            .brif(is_tagged, ask, &[], done, &[word.into()]);
        builder.switch_to_block(ask);
        builder.seal_block(ask);
        let truth = Self::call_runtime_fn_1(builder, module, "jit_is_truthy", word)?;
        builder.ins().jump(done, &[truth.into()]);
        builder.switch_to_block(done);
        builder.seal_block(done);
        Ok(builder.block_params(done)[0])
    }

    /// The number in a word of unknown type, converted to `how`. Only words with
    /// the handle tag need the runtime.
    fn integer_or_number(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        word: Value,
        how: Value,
        is_float: bool,
    ) -> Result<Value, String> {
        let word = Self::to_i64_signed(builder, word);
        let ask = builder.create_block();
        let done = builder.create_block();
        builder.append_block_param(done, types::I64);
        builder.set_cold_block(ask);
        let known = if is_float {
            let number = builder.ins().fcvt_from_sint(types::F64, word);
            builder.ins().bitcast(types::I64, MemFlags::new(), number)
        } else {
            word
        };
        let tag = builder.ins().ushr_imm(word, 62);
        let is_tagged = builder.ins().icmp_imm(IntCC::Equal, tag, 1);
        builder
            .ins()
            .brif(is_tagged, ask, &[], done, &[known.into()]);
        builder.switch_to_block(ask);
        builder.seal_block(ask);
        let converted = Self::call_runtime_fn_2(builder, module, "jit_to_number", word, how)?;
        builder.ins().jump(done, &[converted.into()]);
        builder.switch_to_block(done);
        builder.seal_block(done);
        let number = builder.block_params(done)[0];
        Ok(if is_float {
            builder.ins().bitcast(types::F64, MemFlags::new(), number)
        } else {
            number
        })
    }

    /// How the bridge names a number type. `f32` travels as `f64`.
    fn number_kind(ty: crate::backends::common::lir::LirType) -> Option<u64> {
        use crate::backends::common::lir::LirType;
        use adesh_runtime::words::kind;
        Some(match ty {
            LirType::I64 => kind::I64,
            LirType::I32 => kind::I32,
            LirType::I16 => kind::I16,
            LirType::I8 => kind::I8,
            LirType::U64 => kind::U64,
            LirType::U32 => kind::U32,
            LirType::U16 => kind::U16,
            LirType::U8 => kind::U8,
            LirType::F64 | LirType::F32 => kind::F64,
            _ => return None,
        })
    }

    /// The word of a BigInt for a parameter or result declared as a number, in
    /// the register class of that type. `None` for anything else.
    fn declared_bigint(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        value: Value,
        ty: Option<&AotValueType>,
        declared: Option<crate::backends::common::lir::LirType>,
    ) -> Result<Option<Value>, String> {
        use crate::backends::common::lir::LirType;
        if !matches!(ty, Some(AotValueType::BigInt)) {
            return Ok(None);
        }
        let Some(kind) = declared.and_then(Self::number_kind) else {
            return Ok(None);
        };
        let kind = builder.ins().iconst(types::I64, kind as i64);
        let word = Self::call_runtime_fn_2(builder, module, "jit_bigint_word", value, kind)?;
        Ok(Some(match declared {
            Some(LirType::F64) => builder.ins().bitcast(types::F64, MemFlags::new(), word),
            Some(LirType::F32) => {
                let wide = builder.ins().bitcast(types::F64, MemFlags::new(), word);
                builder.ins().fdemote(types::F32, wide)
            }
            _ => word,
        }))
    }

    /// Box one of several differently represented values, see [`MixedValues`].
    fn box_mixed(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        value: Value,
        ty: Option<&AotValueType>,
    ) -> Result<Value, String> {
        match ty {
            Some(AotValueType::BigInt) => Ok(value),
            None | Some(AotValueType::Int) => {
                let word = Self::to_i64_signed(builder, value);
                Self::call_runtime_fn_1(builder, module, "jit_box_word", word)
            }
            Some(ty) => Self::box_equality_operand(builder, module, value, ty, false),
        }
    }

    /// Call jit_wrap_i64 to wrap an i64 value in a RuntimeValue handle
    fn call_wrap_i64(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        value: Value,
    ) -> Result<Value, String> {
        let mut sig = module.make_signature();
        sig.call_conv = CallConv::triple_default(module.isa().triple());
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));

        let func_id = module
            .declare_function("jit_wrap_i64", Linkage::Import, &sig)
            .map_err(|e| format!("Failed to declare jit_wrap_i64: {}", e))?;
        let func_ref = module.declare_func_in_func(func_id, builder.func);

        let value = Self::to_i64_unsigned(builder, value);
        let call_inst = builder.ins().call(func_ref, &[value]);
        let results = builder.inst_results(call_inst);
        Ok(results[0])
    }

    /// Call jit_wrap_f64 to wrap an f64 value in a RuntimeValue handle
    fn call_wrap_f64(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        value: Value,
    ) -> Result<Value, String> {
        let mut sig = module.make_signature();
        sig.call_conv = CallConv::triple_default(module.isa().triple());
        sig.params.push(AbiParam::new(types::F64));
        sig.returns.push(AbiParam::new(types::I64));

        let func_id = module
            .declare_function("jit_wrap_f64", Linkage::Import, &sig)
            .map_err(|e| format!("Failed to declare jit_wrap_f64: {}", e))?;
        let func_ref = module.declare_func_in_func(func_id, builder.func);

        let val_f64 = if builder.func.dfg.value_type(value) == types::F64 {
            value
        } else if builder.func.dfg.value_type(value) == types::F32 {
            builder.ins().fpromote(types::F64, value)
        } else if builder.func.dfg.value_type(value).is_int() {
            builder.ins().bitcast(types::F64, MemFlags::new(), value)
        } else {
            builder.ins().f64const(0.0)
        };

        let call_inst = builder.ins().call(func_ref, &[val_f64]);
        let results = builder.inst_results(call_inst);
        Ok(results[0])
    }

    /// Call jit_wrap_f32 to wrap an f32 value in a RuntimeValue handle
    fn call_wrap_f32(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        value: Value,
    ) -> Result<Value, String> {
        let mut sig = module.make_signature();
        sig.call_conv = CallConv::triple_default(module.isa().triple());
        sig.params.push(AbiParam::new(types::F64));
        sig.returns.push(AbiParam::new(types::I64));

        let func_id = module
            .declare_function("jit_wrap_f32", Linkage::Import, &sig)
            .map_err(|e| format!("Failed to declare jit_wrap_f32: {}", e))?;
        let func_ref = module.declare_func_in_func(func_id, builder.func);

        let val_f64 = if builder.func.dfg.value_type(value) == types::F64 {
            value
        } else if builder.func.dfg.value_type(value) == types::F32 {
            builder.ins().fpromote(types::F64, value)
        } else if builder.func.dfg.value_type(value).is_int() {
            builder.ins().bitcast(types::F64, MemFlags::new(), value)
        } else {
            builder.ins().f64const(0.0)
        };

        let call_inst = builder.ins().call(func_ref, &[val_f64]);
        let results = builder.inst_results(call_inst);
        Ok(results[0])
    }

    /// Call jit_wrap_bool to wrap a bool value in a RuntimeValue handle
    /// The word that the runtime bridge takes for a value of any type. It reads
    /// other words as integers, so floats and booleans are passed as handles.
    /// Lower an operator whose operands can hold any value. Small integers are
    /// computed here; the runtime does the rest.
    fn untyped_operation(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        operator: &str,
        operands: &[(Value, Option<AotValueType>)],
    ) -> Result<(Value, AotValueType), String> {
        let comparison = match operator {
            "lt" => Some(IntCC::SignedLessThan),
            "le" => Some(IntCC::SignedLessThanOrEqual),
            "gt" => Some(IntCC::SignedGreaterThan),
            "ge" => Some(IntCC::SignedGreaterThanOrEqual),
            "eq" => Some(IntCC::Equal),
            "ne" => Some(IntCC::NotEqual),
            _ => None,
        };
        let ty = match comparison {
            Some(_) => AotValueType::Bool,
            None => AotValueType::Handle,
        };
        let symbol = format!("jit_untyped_{}", operator.trim_start_matches("__dynamic_"));
        let (left, right) = (operands[0].0, operands[1].0);
        let may_be_integer = |ty: &Option<AotValueType>| {
            matches!(
                ty,
                None | Some(
                    AotValueType::Int
                        | AotValueType::I64
                        | AotValueType::Ptr
                        | AotValueType::Unknown
                        | AotValueType::Handle
                )
            )
        };
        let is_inline =
            !operator.starts_with("__") && operands.iter().all(|o| may_be_integer(&o.1));
        if !is_inline {
            let result = Self::call_runtime_fn_2(builder, module, &symbol, left, right)?;
            return Ok((result, ty));
        }

        // No system maps pages below this address, so that a smaller word is no
        // handle and no text. Negative words are neither.
        const LOWEST_ADDRESS: i64 = 0x1_0000;
        let mut fits = builder.ins().iconst(types::I8, 1);
        for (word, _) in operands {
            // The recorded type is no proof: untyped parameters have `Int`.
            let constant =
                builder.func.dfg.value_def(*word).inst().and_then(|inst| {
                    match builder.func.dfg.insts[inst] {
                        InstructionData::UnaryImm { imm, .. } => Some(imm.bits()),
                        _ => None,
                    }
                });
            if constant.is_none_or(|number| number >= LOWEST_ADDRESS) {
                let is_small =
                    (builder.ins()).icmp_imm(IntCC::SignedLessThan, *word, LOWEST_ADDRESS);
                fits = builder.ins().band(fits, is_small);
            }
        }
        let result = match (comparison, operator) {
            (Some(condition), _) => {
                let holds = builder.ins().icmp(condition, left, right);
                builder.ins().uextend(types::I64, holds)
            }
            (None, operator) => {
                let (number, overflows) = match operator {
                    "add" => builder.ins().sadd_overflow(left, right),
                    "sub" => builder.ins().ssub_overflow(left, right),
                    _ => builder.ins().smul_overflow(left, right),
                };
                // The largest integers look like handles and need one.
                let tag = adesh_runtime::HANDLE_TAG as i64;
                let is_word = builder.ins().icmp_imm(IntCC::SignedLessThan, number, tag);
                let is_exact = builder.ins().icmp_imm(IntCC::Equal, overflows, 0);
                fits = builder.ins().band(fits, is_word);
                fits = builder.ins().band(fits, is_exact);
                number
            }
        };
        let ask = builder.create_block();
        let done = builder.create_block();
        builder.set_cold_block(ask);
        builder.append_block_param(done, types::I64);
        builder.ins().brif(fits, done, &[result.into()], ask, &[]);
        builder.switch_to_block(ask);
        builder.seal_block(ask);
        let asked = Self::call_runtime_fn_2(builder, module, &symbol, left, right)?;
        builder.ins().jump(done, &[asked.into()]);
        builder.switch_to_block(done);
        builder.seal_block(done);
        Ok((builder.block_params(done)[0], ty))
    }

    fn bridge_word(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        value: Value,
        ty: Option<&AotValueType>,
    ) -> Result<Value, String> {
        match builder.func.dfg.value_type(value) {
            types::F64 => Self::call_wrap_f64(builder, module, value),
            types::F32 => Self::call_wrap_f32(builder, module, value),
            _ if matches!(ty, Some(AotValueType::Bool)) => {
                Self::call_wrap_bool(builder, module, value)
            }
            _ => Ok(value),
        }
    }

    fn call_wrap_bool(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        value: Value,
    ) -> Result<Value, String> {
        let mut sig = module.make_signature();
        sig.call_conv = CallConv::triple_default(module.isa().triple());
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));

        let func_id = module
            .declare_function("jit_wrap_bool", Linkage::Import, &sig)
            .map_err(|e| format!("Failed to declare jit_wrap_bool: {}", e))?;
        let func_ref = module.declare_func_in_func(func_id, builder.func);

        let value = Self::to_i64_unsigned(builder, value);
        let call_inst = builder.ins().call(func_ref, &[value]);
        let results = builder.inst_results(call_inst);
        Ok(results[0])
    }

    /// Call jit_wrap_null to create a RuntimeValue::Null handle
    fn call_wrap_null(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
    ) -> Result<Value, String> {
        let mut sig = module.make_signature();
        sig.call_conv = CallConv::triple_default(module.isa().triple());
        sig.returns.push(AbiParam::new(types::I64));

        let func_id = module
            .declare_function("jit_wrap_null", Linkage::Import, &sig)
            .map_err(|e| format!("Failed to declare jit_wrap_null: {}", e))?;
        let func_ref = module.declare_func_in_func(func_id, builder.func);

        let call_inst = builder.ins().call(func_ref, &[]);
        let results = builder.inst_results(call_inst);
        Ok(results[0])
    }

    /// Call jit_wrap_str to wrap a string pointer in a RuntimeValue handle
    fn call_wrap_str(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        value: Value,
    ) -> Result<Value, String> {
        let mut sig = module.make_signature();
        sig.call_conv = CallConv::triple_default(module.isa().triple());
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));

        let func_id = module
            .declare_function("jit_wrap_str", Linkage::Import, &sig)
            .map_err(|e| format!("Failed to declare jit_wrap_str: {}", e))?;
        let func_ref = module.declare_func_in_func(func_id, builder.func);

        let value = Self::to_i64_unsigned(builder, value);
        let call_inst = builder.ins().call(func_ref, &[value]);
        let results = builder.inst_results(call_inst);
        Ok(results[0])
    }

    /// Clone an ARC handle if `strong_count > 0`, otherwise return a tagged `null` handle.
    fn emit_arc_clone_if_alive(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        handle_val: Value,
    ) -> Result<Value, String> {
        let sc = Self::call_runtime_fn_1(builder, module, "adesh_rt_arc_strong_count", handle_val)?;
        let is_gt_zero = builder.ins().icmp_imm(IntCC::SignedGreaterThan, sc, 0);

        let alive_block = builder.create_block();
        let dead_block = builder.create_block();
        let merge_block = builder.create_block();
        let final_res = builder.append_block_param(merge_block, types::I64);
        builder
            .ins()
            .brif(is_gt_zero, alive_block, &[], dead_block, &[]);

        builder.switch_to_block(alive_block);
        builder.seal_block(alive_block);
        let cloned_handle =
            Self::call_runtime_fn_1(builder, module, "adesh_rt_arc_clone", handle_val)?;
        builder.ins().jump(merge_block, &[cloned_handle.into()]);

        builder.switch_to_block(dead_block);
        builder.seal_block(dead_block);
        let null_handle = Self::call_runtime_fn_0(builder, module, "jit_wrap_null")?;
        builder.ins().jump(merge_block, &[null_handle.into()]);

        builder.switch_to_block(merge_block);
        builder.seal_block(merge_block);
        Ok(final_res)
    }

    /// Define Phi incoming variables for block control transitions
    fn define_phi_incoming_vars(
        builder: &mut FunctionBuilder,
        module: &mut JITModule,
        value_map: &HashMap<ValueId, Value>,
        value_types: &HashMap<ValueId, AotValueType>,
        phi_vars: &HashMap<ValueId, (Variable, Variable)>,
        mixed: &MixedValues,
        func: &LirFunction,
        current_block_id: BlockId,
        target_block_id: BlockId,
    ) -> Result<(), String> {
        if let Some(target_lir_block) = func.blocks.iter().find(|b| b.id == target_block_id) {
            for inst in &target_lir_block.instructions {
                if let LirInst::Phi(dst, sources) = inst {
                    if let Some(&(_, src_val_id)) = sources
                        .iter()
                        .find(|(pred_id, _)| *pred_id == current_block_id)
                    {
                        if let Some(&src_val) = value_map.get(&src_val_id) {
                            if let Some(&(v_i64, v_f64)) = phi_vars.get(dst) {
                                if mixed.phis.contains(dst) {
                                    let handle = Self::box_mixed(
                                        builder,
                                        module,
                                        src_val,
                                        value_types.get(&src_val_id),
                                    )?;
                                    builder.def_var(v_i64, handle);
                                    continue;
                                }
                                let ty = builder.func.dfg.value_type(src_val);
                                if ty == types::F64 || ty == types::F32 {
                                    let src_val_converted = if ty == types::F32 {
                                        builder.ins().fpromote(types::F64, src_val)
                                    } else {
                                        src_val
                                    };
                                    builder.def_var(v_f64, src_val_converted);
                                } else {
                                    let src_val_converted = Self::to_i64_unsigned(builder, src_val);
                                    builder.def_var(v_i64, src_val_converted);
                                    let f64_val = Self::call_runtime_fn_1_f64(
                                        builder,
                                        module,
                                        "jit_unbox_f64",
                                        src_val_converted,
                                    )?;
                                    builder.def_var(v_f64, f64_val);
                                }
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
