//! Canonical ABI & WIT integration for AdeshLang WASI Preview 2 Components.
//!
//! Implements Component Model Canonical ABI layout, flattening, type mapping,
//! WIT package discovery/resolution, interface version compatibility checks,
//! and resource handle metadata.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use wit_parser::{
    Function, InterfaceId, PackageId, Resolve, Type, TypeDefKind, WorldId, WorldItem,
};

/// Component Model Canonical ABI limits.
pub const MAX_FLAT_PARAMS: usize = 16;
pub const MAX_FLAT_RESULTS: usize = 1;

/// Core WebAssembly value types used in Canonical ABI flattening.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlatType {
    I32,
    I64,
    F32,
    F64,
}

impl FlatType {
    pub fn to_wasm_valtype(self) -> wasm_encoder::ValType {
        match self {
            Self::I32 => wasm_encoder::ValType::I32,
            Self::I64 => wasm_encoder::ValType::I64,
            Self::F32 => wasm_encoder::ValType::F32,
            Self::F64 => wasm_encoder::ValType::F64,
        }
    }

    pub fn join(self, other: Self) -> Self {
        if self == other {
            return self;
        }
        match (self, other) {
            (Self::I32, Self::F32) | (Self::F32, Self::I32) => Self::I32,
            _ => Self::I64,
        }
    }
}

/// Memory layout of a Canonical ABI type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AbiLayout {
    pub size: u32,
    pub align: u32,
}

impl AbiLayout {
    pub const ZERO: Self = Self { size: 0, align: 1 };

    pub fn new(size: u32, align: u32) -> Self {
        Self {
            size,
            align: align.max(1),
        }
    }
}

#[inline]
pub fn align_to(offset: u32, align: u32) -> u32 {
    if align <= 1 {
        return offset;
    }
    (offset + align - 1) & !(align - 1)
}

/// Discriminant byte size for a variant/enum/option/result with `n` cases.
pub fn discriminant_size(cases: usize) -> AbiLayout {
    if cases <= 0x100 {
        AbiLayout::new(1, 1)
    } else if cases <= 0x1_0000 {
        AbiLayout::new(2, 2)
    } else {
        AbiLayout::new(4, 4)
    }
}

/// Bitmask byte size for `flags` with `n` flags.
pub fn flags_layout(num_flags: usize) -> AbiLayout {
    if num_flags == 0 {
        AbiLayout::ZERO
    } else if num_flags <= 8 {
        AbiLayout::new(1, 1)
    } else if num_flags <= 16 {
        AbiLayout::new(2, 2)
    } else {
        let words = num_flags.div_ceil(32) as u32;
        AbiLayout::new(words * 4, 4)
    }
}

/// Compute Canonical ABI size & alignment for any `wit_parser::Type`.
pub fn type_layout(resolve: &Resolve, ty: &Type) -> AbiLayout {
    match ty {
        Type::Bool | Type::U8 | Type::S8 => AbiLayout::new(1, 1),
        Type::U16 | Type::S16 => AbiLayout::new(2, 2),
        Type::U32 | Type::S32 | Type::Char | Type::ErrorContext => AbiLayout::new(4, 4),
        Type::U64 | Type::S64 => AbiLayout::new(8, 8),
        Type::F32 => AbiLayout::new(4, 4),
        Type::F64 => AbiLayout::new(8, 8),
        Type::String => AbiLayout::new(8, 4),
        Type::Id(id) => {
            let td = &resolve.types[*id];
            match &td.kind {
                TypeDefKind::Type(inner) => type_layout(resolve, inner),
                TypeDefKind::List(_) => AbiLayout::new(8, 4),
                TypeDefKind::Record(r) => {
                    let mut size = 0u32;
                    let mut max_align = 1u32;
                    for f in &r.fields {
                        let fl = type_layout(resolve, &f.ty);
                        size = align_to(size, fl.align);
                        size += fl.size;
                        max_align = max_align.max(fl.align);
                    }
                    AbiLayout::new(align_to(size, max_align), max_align)
                }
                TypeDefKind::Tuple(t) => {
                    let mut size = 0u32;
                    let mut max_align = 1u32;
                    for ty in &t.types {
                        let fl = type_layout(resolve, ty);
                        size = align_to(size, fl.align);
                        size += fl.size;
                        max_align = max_align.max(fl.align);
                    }
                    AbiLayout::new(align_to(size, max_align), max_align)
                }
                TypeDefKind::Flags(f) => flags_layout(f.flags.len()),
                TypeDefKind::Enum(e) => discriminant_size(e.cases.len()),
                TypeDefKind::Option(inner) => {
                    let disc = discriminant_size(2);
                    let payload = type_layout(resolve, inner);
                    let max_align = disc.align.max(payload.align);
                    let off = align_to(disc.size, payload.align);
                    AbiLayout::new(align_to(off + payload.size, max_align), max_align)
                }
                TypeDefKind::Result(r) => {
                    let disc = discriminant_size(2);
                    let ok_l =
                        r.ok.as_ref()
                            .map(|t| type_layout(resolve, t))
                            .unwrap_or(AbiLayout::ZERO);
                    let err_l = r
                        .err
                        .as_ref()
                        .map(|t| type_layout(resolve, t))
                        .unwrap_or(AbiLayout::ZERO);
                    let payload_align = ok_l.align.max(err_l.align);
                    let payload_size = ok_l.size.max(err_l.size);
                    let max_align = disc.align.max(payload_align);
                    let off = align_to(disc.size, payload_align);
                    AbiLayout::new(align_to(off + payload_size, max_align), max_align)
                }
                TypeDefKind::Variant(v) => {
                    let disc = discriminant_size(v.cases.len());
                    let mut payload_align = 1u32;
                    let mut payload_size = 0u32;
                    for c in &v.cases {
                        if let Some(cty) = &c.ty {
                            let cl = type_layout(resolve, cty);
                            payload_align = payload_align.max(cl.align);
                            payload_size = payload_size.max(cl.size);
                        }
                    }
                    let max_align = disc.align.max(payload_align);
                    let off = align_to(disc.size, payload_align);
                    AbiLayout::new(align_to(off + payload_size, max_align), max_align)
                }
                TypeDefKind::Handle(_) | TypeDefKind::Resource => AbiLayout::new(4, 4),
                TypeDefKind::Future(_) | TypeDefKind::Stream(_) => AbiLayout::new(4, 4),
                TypeDefKind::FixedSizeList(inner, len) => {
                    let il = type_layout(resolve, inner);
                    AbiLayout::new(il.size * (*len), il.align)
                }
                TypeDefKind::Unknown => AbiLayout::ZERO,
            }
        }
    }
}

/// Flatten a `wit_parser::Type` into core WASM register types per Canonical ABI.
pub fn flatten_type(resolve: &Resolve, ty: &Type) -> Vec<FlatType> {
    match ty {
        Type::Bool
        | Type::U8
        | Type::S8
        | Type::U16
        | Type::S16
        | Type::U32
        | Type::S32
        | Type::Char
        | Type::ErrorContext => {
            vec![FlatType::I32]
        }
        Type::U64 | Type::S64 => vec![FlatType::I64],
        Type::F32 => vec![FlatType::F32],
        Type::F64 => vec![FlatType::F64],
        Type::String => vec![FlatType::I32, FlatType::I32],
        Type::Id(id) => {
            let td = &resolve.types[*id];
            match &td.kind {
                TypeDefKind::Type(inner) => flatten_type(resolve, inner),
                TypeDefKind::List(_) => vec![FlatType::I32, FlatType::I32],
                TypeDefKind::Record(r) => r
                    .fields
                    .iter()
                    .flat_map(|f| flatten_type(resolve, &f.ty))
                    .collect(),
                TypeDefKind::Tuple(t) => t
                    .types
                    .iter()
                    .flat_map(|ty| flatten_type(resolve, ty))
                    .collect(),
                TypeDefKind::Flags(f) => {
                    if f.flags.is_empty() {
                        vec![]
                    } else {
                        let words = f.flags.len().div_ceil(32);
                        vec![FlatType::I32; words]
                    }
                }
                TypeDefKind::Enum(_) => vec![FlatType::I32],
                TypeDefKind::Option(inner) => {
                    let mut out = vec![FlatType::I32];
                    out.extend(flatten_type(resolve, inner));
                    out
                }
                TypeDefKind::Result(r) => {
                    let ok_f =
                        r.ok.as_ref()
                            .map(|t| flatten_type(resolve, t))
                            .unwrap_or_default();
                    let err_f = r
                        .err
                        .as_ref()
                        .map(|t| flatten_type(resolve, t))
                        .unwrap_or_default();
                    let max_len = ok_f.len().max(err_f.len());
                    let mut out = vec![FlatType::I32];
                    for i in 0..max_len {
                        let joined = match (ok_f.get(i), err_f.get(i)) {
                            (Some(a), Some(b)) => a.join(*b),
                            (Some(a), None) => *a,
                            (None, Some(b)) => *b,
                            (None, None) => unreachable!(),
                        };
                        out.push(joined);
                    }
                    out
                }
                TypeDefKind::Variant(v) => {
                    let mut payload: Vec<FlatType> = Vec::new();
                    for c in &v.cases {
                        if let Some(cty) = &c.ty {
                            let cf = flatten_type(resolve, cty);
                            for (i, ft) in cf.into_iter().enumerate() {
                                if i < payload.len() {
                                    payload[i] = payload[i].join(ft);
                                } else {
                                    payload.push(ft);
                                }
                            }
                        }
                    }
                    let mut out = vec![FlatType::I32];
                    out.extend(payload);
                    out
                }
                TypeDefKind::Handle(_) | TypeDefKind::Resource => vec![FlatType::I32],
                TypeDefKind::Future(_) | TypeDefKind::Stream(_) => vec![FlatType::I32],
                TypeDefKind::FixedSizeList(inner, len) => {
                    let f = flatten_type(resolve, inner);
                    let mut out = Vec::with_capacity(f.len() * (*len as usize));
                    for _ in 0..*len {
                        out.extend_from_slice(&f);
                    }
                    out
                }
                TypeDefKind::Unknown => vec![],
            }
        }
    }
}

/// Flattened Core WASM signature for a WIT function under Canonical ABI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CanonicalSignature {
    pub params: Vec<FlatType>,
    pub results: Vec<FlatType>,
    pub params_spilled_to_memory: bool,
    pub results_spilled_to_memory: bool,
}

/// Compute the lowered/lifted Core WASM signature for a WIT function.
pub fn canonical_signature(
    resolve: &Resolve,
    func: &Function,
    is_import: bool,
) -> CanonicalSignature {
    let mut flat_params = Vec::new();
    for (_, ty) in &func.params {
        flat_params.extend(flatten_type(resolve, ty));
    }
    let params_spilled = flat_params.len() > MAX_FLAT_PARAMS;
    let mut params = if params_spilled {
        vec![FlatType::I32]
    } else {
        flat_params
    };

    let mut flat_results = Vec::new();
    if let Some(ty) = &func.result {
        flat_results.extend(flatten_type(resolve, ty));
    }
    let results_spilled = flat_results.len() > MAX_FLAT_RESULTS;
    let results = if results_spilled {
        if is_import {
            // Lowered imports take a `retptr: i32` parameter and return `()`.
            params.push(FlatType::I32);
            vec![]
        } else {
            // Lifted exports return a single `i32` pointer to linear memory.
            vec![FlatType::I32]
        }
    } else {
        flat_results
    };

    CanonicalSignature {
        params,
        results,
        params_spilled_to_memory: params_spilled,
        results_spilled_to_memory: results_spilled,
    }
}

/// Map a WIT type to its corresponding AdeshLang type name.
pub fn wit_to_adesh_type(resolve: &Resolve, ty: &Type) -> String {
    match ty {
        Type::Bool => "bool".to_string(),
        Type::U8 | Type::S8 | Type::U16 | Type::S16 | Type::U32 | Type::S32 => "i32".to_string(),
        Type::U64 | Type::S64 => "i64".to_string(),
        Type::F32 => "f32".to_string(),
        Type::F64 => "f64".to_string(),
        Type::Char => "char".to_string(),
        Type::String => "string".to_string(),
        Type::ErrorContext => "Error".to_string(),
        Type::Id(id) => {
            let td = &resolve.types[*id];
            if let Some(name) = &td.name {
                return name.clone();
            }
            match &td.kind {
                TypeDefKind::Type(inner) => wit_to_adesh_type(resolve, inner),
                TypeDefKind::List(inner) => format!("Array<{}>", wit_to_adesh_type(resolve, inner)),
                TypeDefKind::Option(inner) => format!("{}?", wit_to_adesh_type(resolve, inner)),
                TypeDefKind::Result(r) => {
                    let ok =
                        r.ok.as_ref()
                            .map(|t| wit_to_adesh_type(resolve, t))
                            .unwrap_or_else(|| "void".to_string());
                    let err = r
                        .err
                        .as_ref()
                        .map(|t| wit_to_adesh_type(resolve, t))
                        .unwrap_or_else(|| "void".to_string());
                    format!("Result<{ok}, {err}>")
                }
                TypeDefKind::Tuple(t) => {
                    let parts: Vec<String> = t
                        .types
                        .iter()
                        .map(|x| wit_to_adesh_type(resolve, x))
                        .collect();
                    format!("({})", parts.join(", "))
                }
                TypeDefKind::Handle(_) => "ResourceHandle".to_string(),
                TypeDefKind::Resource => "Resource".to_string(),
                _ => "any".to_string(),
            }
        }
    }
}

/// Map an AdeshLang type name to a WIT type description string.
pub fn adesh_to_wit_type(adesh_ty: &str) -> Result<&'static str, String> {
    let norm = adesh_ty.trim().to_ascii_lowercase();
    match norm.as_str() {
        "bool" | "boolean" => Ok("bool"),
        "i8" => Ok("s8"),
        "u8" => Ok("u8"),
        "i16" => Ok("s16"),
        "u16" => Ok("u16"),
        "i32" | "int" => Ok("s32"),
        "u32" => Ok("u32"),
        "i64" => Ok("s64"),
        "u64" => Ok("u64"),
        "f32" => Ok("f32"),
        "f64" | "float" | "number" => Ok("f64"),
        "str" | "string" => Ok("string"),
        "char" => Ok("char"),
        "bytes" | "uint8array" => Ok("list<u8>"),
        "void" | "null" => Ok("_"),
        _ => Err(format!(
            "no direct WIT mapping for AdeshLang type `{adesh_ty}`"
        )),
    }
}

/// Parsed and validated WIT world bundle.
pub struct WitBundle {
    pub resolve: Resolve,
    pub package_id: PackageId,
    pub world_id: WorldId,
}

impl WitBundle {
    /// Discover and load WIT packages from a directory or `.wit` file.
    pub fn load(path: &Path, world_name: Option<&str>) -> Result<Self, String> {
        let mut resolve = Resolve::default();
        let (package_id, _sources) = resolve
            .push_path(path)
            .map_err(|e| format!("WIT-E001: failed to parse WIT at `{}`: {e}", path.display()))?;
        let world_id = resolve.select_world(package_id, world_name).map_err(|e| {
            format!(
                "WIT-E002: failed to select world {:?} in `{}`: {e}",
                world_name,
                path.display()
            )
        })?;
        Ok(Self {
            resolve,
            package_id,
            world_id,
        })
    }

    /// Parse inline WIT source text.
    pub fn from_str(
        name: &str,
        wit_source: &str,
        world_name: Option<&str>,
    ) -> Result<Self, String> {
        let mut resolve = Resolve::default();
        let package_id = resolve
            .push_str(name, wit_source)
            .map_err(|e| format!("WIT-E001: failed to parse inline WIT `{name}`: {e}"))?;
        let world_id = resolve.select_world(package_id, world_name).map_err(|e| {
            format!(
                "WIT-E002: failed to select world {:?} in `{name}`: {e}",
                world_name
            )
        })?;
        Ok(Self {
            resolve,
            package_id,
            world_id,
        })
    }

    /// List imported interfaces and standalone functions in the selected world.
    pub fn imported_interfaces(&self) -> Vec<(String, InterfaceId)> {
        let world = &self.resolve.worlds[self.world_id];
        let mut out = Vec::new();
        for (key, item) in &world.imports {
            if let WorldItem::Interface { id, .. } = item {
                let name = self.resolve.name_world_key(key);
                out.push((name, *id));
            }
        }
        out
    }

    /// List exported interfaces and standalone functions in the selected world.
    pub fn exported_functions(&self) -> Vec<(String, Function)> {
        let world = &self.resolve.worlds[self.world_id];
        let mut out = Vec::new();
        for (key, item) in &world.exports {
            if let WorldItem::Function(f) = item {
                let name = self.resolve.name_world_key(key);
                out.push((name, f.clone()));
            }
        }
        out
    }

    /// List resource types declared across imported/exported interfaces.
    pub fn resources(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for (_, iface_id) in self.imported_interfaces() {
            let iface = &self.resolve.interfaces[iface_id];
            let iface_name = iface.name.clone().unwrap_or_default();
            for (rname, tid) in &iface.types {
                if matches!(self.resolve.types[*tid].kind, TypeDefKind::Resource) {
                    out.push((iface_name.clone(), rname.clone()));
                }
            }
        }
        out
    }
}

/// Check semantic version compatibility between an expected WIT interface version
/// and an available version (semver: major must match if >=1; if 0.x, minor must match).
pub fn check_version_compatible(expected: &str, actual: &str) -> Result<(), String> {
    let parse = |v: &str| -> Result<(u64, u64, u64), String> {
        let parts: Vec<&str> = v.trim().split('.').collect();
        if parts.len() != 3 {
            return Err(format!("WIT-VER-E001: invalid semver `{v}`"));
        }
        Ok((
            parts[0]
                .parse()
                .map_err(|_| format!("invalid major `{v}`"))?,
            parts[1]
                .parse()
                .map_err(|_| format!("invalid minor `{v}`"))?,
            parts[2]
                .split('-')
                .next()
                .unwrap_or("0")
                .parse()
                .map_err(|_| format!("invalid patch `{v}`"))?,
        ))
    };
    let (emaj, emin, epatch) = parse(expected)?;
    let (amaj, amin, apatch) = parse(actual)?;
    if emaj != amaj {
        return Err(format!(
            "WIT-VER-E002: incompatible major version: expected {expected}, found {actual}"
        ));
    }
    if emaj == 0 && emin != amin {
        return Err(format!(
            "WIT-VER-E002: incompatible 0.x minor version: expected {expected}, found {actual}"
        ));
    }
    if amin < emin || (amin == emin && apatch < epatch) {
        return Err(format!(
            "WIT-VER-E003: interface version {actual} is older than required {expected}"
        ));
    }
    Ok(())
}

/// Discover `.wit` files in a workspace or project directory.
pub fn discover_wit_packages(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                if p.file_name().and_then(|n| n.to_str()) != Some("target")
                    && p.file_name().and_then(|n| n.to_str()) != Some("node_modules")
                {
                    stack.push(p);
                }
            } else if p.extension().and_then(|e| e.to_str()) == Some("wit") {
                found.push(p);
            }
        }
    }
    found.sort();
    found
}

/// Canonical ABI linear-memory writer/reader for host/component boundary tests
/// and runtime marshaling.
pub struct CanonicalMemory<'a> {
    pub bytes: &'a mut [u8],
}

impl<'a> CanonicalMemory<'a> {
    pub fn write_u8(&mut self, off: usize, v: u8) -> Result<(), String> {
        *self
            .bytes
            .get_mut(off)
            .ok_or_else(|| format!("Canonical ABI OOB write_u8 at {off}"))? = v;
        Ok(())
    }

    pub fn write_u32(&mut self, off: usize, v: u32) -> Result<(), String> {
        let slice = self
            .bytes
            .get_mut(off..off + 4)
            .ok_or_else(|| format!("Canonical ABI OOB write_u32 at {off}"))?;
        slice.copy_from_slice(&v.to_le_bytes());
        Ok(())
    }

    pub fn read_u32(&self, off: usize) -> Result<u32, String> {
        let slice = self
            .bytes
            .get(off..off + 4)
            .ok_or_else(|| format!("Canonical ABI OOB read_u32 at {off}"))?;
        Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
    }

    pub fn write_str(&mut self, ptr: usize, s: &str) -> Result<(u32, u32), String> {
        let b = s.as_bytes();
        let slice = self
            .bytes
            .get_mut(ptr..ptr + b.len())
            .ok_or_else(|| format!("Canonical ABI OOB write_str at {ptr}..{}", ptr + b.len()))?;
        slice.copy_from_slice(b);
        Ok((ptr as u32, b.len() as u32))
    }

    pub fn read_str(&self, ptr: usize, len: usize) -> Result<String, String> {
        let slice = self
            .bytes
            .get(ptr..ptr + len)
            .ok_or_else(|| format!("Canonical ABI OOB read_str at {ptr}..{}", ptr + len))?;
        std::str::from_utf8(slice)
            .map(|s| s.to_string())
            .map_err(|e| format!("Canonical ABI invalid UTF-8 string: {e}"))
    }

    pub fn write_option_u32(&mut self, off: usize, val: Option<u32>) -> Result<(), String> {
        match val {
            None => {
                self.write_u8(off, 0)?;
                self.write_u32(off + 4, 0)
            }
            Some(v) => {
                self.write_u8(off, 1)?;
                self.write_u32(off + 4, v)
            }
        }
    }

    pub fn read_option_u32(&self, off: usize) -> Result<Option<u32>, String> {
        let tag = *self
            .bytes
            .get(off)
            .ok_or_else(|| format!("Canonical ABI OOB read_option at {off}"))?;
        match tag {
            0 => Ok(None),
            1 => Ok(Some(self.read_u32(off + 4)?)),
            other => Err(format!("Canonical ABI invalid option discriminant {other}")),
        }
    }

    pub fn write_result_u32_u32(
        &mut self,
        off: usize,
        res: Result<u32, u32>,
    ) -> Result<(), String> {
        match res {
            Ok(v) => {
                self.write_u8(off, 0)?;
                self.write_u32(off + 4, v)
            }
            Err(e) => {
                self.write_u8(off, 1)?;
                self.write_u32(off + 4, e)
            }
        }
    }

    pub fn read_result_u32_u32(&self, off: usize) -> Result<Result<u32, u32>, String> {
        let tag = *self
            .bytes
            .get(off)
            .ok_or_else(|| format!("Canonical ABI OOB read_result at {off}"))?;
        match tag {
            0 => Ok(Ok(self.read_u32(off + 4)?)),
            1 => Ok(Err(self.read_u32(off + 4)?)),
            other => Err(format!("Canonical ABI invalid result discriminant {other}")),
        }
    }
}

/// Resource handle table with generational validation for Canonical ABI `own<T>` / `borrow<T>`.
#[derive(Debug, Default)]
pub struct ResourceTable<T> {
    slots: BTreeMap<u32, ResourceSlot<T>>,
    next_id: u32,
}

#[derive(Debug)]
struct ResourceSlot<T> {
    value: T,
    borrows: u32,
}

impl<T> ResourceTable<T> {
    pub fn new() -> Self {
        Self {
            slots: BTreeMap::new(),
            next_id: 1,
        }
    }

    pub fn insert(&mut self, value: T) -> u32 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.slots.insert(id, ResourceSlot { value, borrows: 0 });
        id
    }

    pub fn borrow(&mut self, id: u32) -> Result<&T, String> {
        let slot = self
            .slots
            .get_mut(&id)
            .ok_or_else(|| format!("WIT-RES-E001: invalid or dropped resource handle {id}"))?;
        slot.borrows += 1;
        Ok(&slot.value)
    }

    pub fn end_borrow(&mut self, id: u32) -> Result<(), String> {
        let slot = self
            .slots
            .get_mut(&id)
            .ok_or_else(|| format!("WIT-RES-E001: invalid resource handle {id} on end_borrow"))?;
        if slot.borrows == 0 {
            return Err(format!(
                "WIT-RES-E002: borrow count underflow on handle {id}"
            ));
        }
        slot.borrows -= 1;
        Ok(())
    }

    pub fn drop_owned(&mut self, id: u32) -> Result<T, String> {
        let Some(slot) = self.slots.get(&id) else {
            return Err(format!(
                "WIT-RES-E001: double-drop or unknown resource handle {id}"
            ));
        };
        if slot.borrows > 0 {
            return Err(format!(
                "WIT-RES-E003: cannot drop resource handle {id} while {} borrow(s) are active",
                slot.borrows
            ));
        }
        Ok(self.slots.remove(&id).unwrap().value)
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }
}
