//! Calls that leave out the last arguments of a function.
//!
//! A parameter without an argument has its default value, or `null`. Compiled
//! code passes as many arguments as the function has parameters, so this pass
//! adds the missing ones to each call. That is possible where the call names a
//! function and the default value means the same there.
//!
//! Otherwise the function gets a second version for calls with so many
//! arguments. It has only these parameters, and declares the others as
//! variables. Methods always do it that way: which class the object has, and so
//! which default value is meant, is known when the program runs.

use crate::parsing::hir::{
    HirClass, HirExpr, HirFunction, HirLiteral, HirMethod, HirModule, HirPattern, HirStmt, HirType,
};
use crate::parsing::hir_lower::literal_of_type;
use crate::parsing::inherited_constructors::CONSTRUCTOR;
use crate::parsing::kept_values::{children, expressions_of, names_in, statements_of};
use crate::parsing::overloads::COUNT;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub(super) type Parameter = (String, Option<HirType>, Option<HirExpr>);

/// Methods of built-in values, separated by spaces. A call of one of them is
/// left alone unless the object is known to be an instance of a class.
const BUILT_IN_METHODS: &str = "\
abs accept acceptTimeout acos acosh add address addresses allow allowIPv4 allowIPv6 \
allowLoopback allowPrivate allowPrivateIps allowRequest allowTcp allowUdp allowed alpn \
alpnProtocol any append appendPath appendPathSegment argument asUtf8 asin asinh atan \
atan2 atanh atp authorization auto background base64 bindServer body bold bool boolean \
broadcast build bytesReceived caFile caPem canonical capacity capitalize captures \
capturesAll capturesIter catch cause cbrt ceil charAt chars check checkbox cipherSuite \
clamp clear close code color comb compact concat config conjugate connect connectTimeout \
connectionId contains containsKey contains_key cookie copysign cos cosh count darwin \
data degToRad degrees delay delete denyLoopback desktop dev difference dispatch dist \
distinct dns documentation documents domain downloads end endsWith entries equals erf \
erfc error event every exe exec exedir exp exp2 expm1 extend f32 f64 fabs factorial file \
filter find findAll findIndex findIter first flags flat float floor flush fma fmod \
followRedirects forEach formatDecimal fract fragment frexp fromFile fromPem fsum full \
fullMatch gamma gcd get getDate getDay getFullYear getHours getMilliseconds getMinutes \
getMonth getOr getSeconds getState getTime getTimezoneOffset getUTCDate getUTCFullYear \
getUTCHours getUTCMilliseconds getUTCMinutes getUTCMonth getUTCSeconds get_index global \
group handle has hasQuery head header headers home host hostname href html http http1 \
http1Only http2 http2Only http3 http3Only http3Preferred httponly https hypot i128 i16 \
i32 i64 i8 id idleTimeout imag imaginary includes index indexOf insecure insert \
interfaces intersection ip isAllowed isAlphabetic isAlphanumeric isAscii isBase64 \
isBenchmark isBroadcast isCa isConnected isEmpty isErr isError isEven isFinite isGlobal \
isHttp isHttps isInf isInfinite isInteger isLinkLocal isLoopback isMatch isMulticast \
isNaN isNone isNumeric isOdd isOk isPrivate isSome isSubsetOf isSupersetOf isUp isV4 \
isV6 isValid is_alive is_alphabetic is_alphanumeric is_ascii is_empty is_even is_integer \
is_numeric is_odd is_subset_of is_superset_of isclose isfinite isinf isnan isqrt issuer \
italic join json keys kind last lastIndexOf lcm ldexp leave len length lerp lgamma lines \
linux listen listenFiles listenPem ln localAddr localPort local_port log log10 log1p \
log2 lookup loopback lower macAddress macos magnitude map match matchStart matched max \
maxPacketSize maxStreams members merge message messageId metadata metadata_size min \
mname mock modf multicast music name names negotiatedProtocol net nextafter noDelay \
number object ok opcode options origin padEnd padStart params parseIP password patch \
path pattern payload peer peerAddr peerCert peerCertificates perm permissive phase \
pictures pin ping polar pop port post pow pretty priority private prod protocolVersion \
public push put query queryGet queryParam radToDeg radians radio random randomInt \
randomRange range read readBytes readText readTimeout real reason receive \
receiveBufferSize recordFailure recordSuccess rect recv recvFrom recvText redacted \
reduce remainder remotePort remove repeat replace replaceAll request resolve retry \
retryable reuseAddress reverse rname round route samesite scheme secure seed send \
sendBinary sendBufferSize sendPing sendText sendTo sep serial serialHex set setNodelay \
setQueryParam set_index shift shutdown sign simple sin sinh size sleep slice socket some \
sort split splitN sqrt start startEcho startsWith status str streamId strict \
strikethrough string strong_count subject substr substring sum sumprod \
symmetricDifference symmetric_difference systemAndWebpki tag tan tanh target temp test \
text text_body text_data then timeout timeoutMs tls tls13Only toArray toFixed \
toISOString toLocaleDateString toLocaleString toLocaleTimeString toLowerCase toSet \
toString toTuple toUpperCase trace trim trimEnd trimLeft trimRight trimStart true trunc \
ttl type u128 u16 u32 u64 u8 ulp underline union unshift unspecified unwrap unwrapOr \
upgrade upper url use username validate value values vary verified verifyCertificates \
verifyHostname version videos wasm weak_count websocket weight when windows withCaFile \
withCaPem withPin withQuery wrap write writeBytes writeText writeTimeout ws wss zone";

thread_local! {
    /// The default values of the parameters of closures, which have no place in
    /// the HIR, by the address of the body.
    static CLOSURE_DEFAULTS: RefCell<HashMap<usize, Vec<Option<HirExpr>>>> =
        RefCell::new(HashMap::new());
}

/// Forget the closures of the last module.
pub(super) fn start_module() {
    CLOSURE_DEFAULTS.with(|closures| closures.borrow_mut().clear());
}

pub(super) fn note_closure(body: &Arc<Vec<HirStmt>>, defaults: Vec<Option<HirExpr>>) {
    let address = Arc::as_ptr(body) as usize;
    CLOSURE_DEFAULTS.with(|closures| closures.borrow_mut().insert(address, defaults));
}

/// The name of the version of a function for calls with `count` arguments.
pub(super) fn short_name(name: &str, count: usize) -> String {
    format!("{name}${count}")
}

/// Add the missing arguments to every call of `module`.
/// `separated` are the methods whose overloads have names of their own.
pub(super) fn complete(module: &mut HirModule, separated: HashSet<String>) -> Result<(), String> {
    let mut pass = Complete {
        separated,
        ..Default::default()
    };
    pass.scan(module);
    // Variables of the module are visible in all of it.
    for statement in &module.statements {
        if let HirStmt::Let { name, ty, init, .. } = statement {
            pass.bind(name, known(ty.as_ref(), init.as_ref()));
        }
    }
    pass.module_variables = pass.variables.len();
    pass.block(&mut module.statements);
    for function in &mut module.functions {
        pass.function(&mut function.params, &mut function.body);
    }
    for class in &mut module.classes {
        pass.class(class);
    }
    pass.add_versions(module);
    pass.error.map_or(Ok(()), Err)
}

/// What is known about the value of a variable.
#[derive(Clone)]
enum Known {
    Instance(String),
    Function(Vec<Parameter>),
    Nothing,
}

fn known(ty: Option<&HirType>, init: Option<&HirExpr>) -> Known {
    match (ty, init) {
        (_, Some(HirExpr::NewInstance(class, _)))
        | (Some(HirType::Class(class) | HirType::Instance(class)), _) => {
            Known::Instance(class.clone())
        }
        (_, Some(HirExpr::Lambda(params, body, _))) => {
            let address = Arc::as_ptr(body) as usize;
            let defaults =
                CLOSURE_DEFAULTS.with(|closures| closures.borrow().get(&address).cloned());
            let mut defaults = defaults.unwrap_or_default().into_iter();
            let params = params
                .iter()
                .map(|(name, ty)| (name.clone(), ty.clone(), defaults.next().flatten()));
            Known::Function(params.collect())
        }
        _ => Known::Nothing,
    }
}

struct Class {
    parent: Option<String>,
    methods: Vec<(String, Vec<Parameter>)>,
    /// The names of the static ones.
    statics: HashSet<String>,
}

#[derive(Default)]
struct Complete {
    functions: HashMap<String, Vec<Parameter>>,
    /// Functions with a decorator: the name means what the decorator returned.
    decorated: HashMap<String, Vec<Parameter>>,
    classes: HashMap<String, Class>,
    /// Names of fields and keys, which can hold a function, and of the methods
    /// of classes that are declared in a function.
    other_members: HashSet<String>,
    overloaded: HashSet<String>,
    separated: HashSet<String>,
    /// The first call that means one of several methods, but not which one.
    error: Option<String>,
    variables: Vec<(String, Known)>,
    /// How many of the variables belong to the module.
    module_variables: usize,
    current_class: Option<String>,
    /// Versions of functions, methods and constructors (by class) that calls
    /// need, and those that exist.
    wanted_functions: Vec<(String, usize)>,
    wanted_methods: Vec<(String, usize)>,
    wanted_constructors: Vec<(String, usize)>,
    made: HashSet<(char, String, usize)>,
}

/// The parameters that a call must have an argument for. A rest parameter takes
/// what is left.
fn required(params: &[Parameter]) -> usize {
    let is_rest = |param: &&Parameter| param.0.starts_with("...");
    params.len() - params.iter().filter(is_rest).count()
}

pub(super) fn parameters(method: &HirMethod) -> Vec<Parameter> {
    let defaults = method
        .defaults
        .iter()
        .cloned()
        .chain(std::iter::repeat(None));
    let params = method.params.iter().zip(defaults);
    params
        .map(|((name, ty), default)| (name.clone(), ty.clone(), default))
        .collect()
}

/// The name of a type that has no `null`.
fn type_without_null(ty: Option<&HirType>) -> Option<&'static str> {
    Some(match ty? {
        HirType::Int => "int",
        HirType::Float => "float",
        HirType::Bool => "bool",
        HirType::String => "string",
        HirType::Char => "char",
        HirType::U8 => "u8",
        HirType::U16 => "u16",
        HirType::U32 => "u32",
        HirType::U64 => "u64",
        HirType::U128 => "u128",
        HirType::I8 => "i8",
        HirType::I16 => "i16",
        HirType::I32 => "i32",
        HirType::I64 => "i64",
        HirType::I128 => "i128",
        HirType::F32 => "f32",
        HirType::F64 => "f64",
        _ => return None,
    })
}

/// The error for the first parameter after `count` that needs an argument.
fn missing_argument(params: &[Parameter], count: usize) -> Option<HirStmt> {
    let mut missing = params.iter().enumerate().skip(count);
    let text = missing.find_map(|(i, (name, ty, default))| {
        let ty = type_without_null(ty.as_ref()).filter(|_| default.is_none())?;
        let position = i + 1;
        Some(format!(
            "argument {position} ('{name}') expected {ty}, found null"
        ))
    })?;
    let text = HirExpr::Literal(HirLiteral::String(text));
    Some(HirStmt::Throw(text))
}

/// Declares the parameters after the first `count` as variables.
fn declarations(params: &[Parameter], count: usize) -> Vec<HirStmt> {
    let missing = params.iter().skip(count);
    let declared = missing.map(|(name, ty, default)| {
        let rest = name.strip_prefix("...");
        let init = match default {
            _ if rest.is_some() => HirExpr::ArrayLiteral(Vec::new()),
            Some(default) => literal_of_type(ty.as_ref(), default.clone()),
            None => HirExpr::Literal(HirLiteral::Null),
        };
        HirStmt::Let {
            name: rest.unwrap_or(name).to_string(),
            ty: ty.clone(),
            init: Some(init),
            is_const: false,
            is_borrowed: None,
            is_atomic: false,
        }
    });
    declared.collect()
}

/// The body of the version of a function for calls with `count` arguments.
pub(super) fn short_body(
    params: &[Parameter],
    count: usize,
    body: &[HirStmt],
) -> Arc<Vec<HirStmt>> {
    if let Some(error) = missing_argument(params, count) {
        return Arc::new(vec![error]);
    }
    let mut statements = declarations(params, count);
    // The function may declare a variable with the name of a parameter.
    let hides = |statement: &HirStmt| {
        matches!(statement, HirStmt::Let { name, .. }
            if params.iter().skip(count).any(|param| param.0 == *name))
    };
    if body.iter().any(hides) {
        statements.push(HirStmt::Block(body.to_vec()));
    } else {
        statements.extend(body.iter().cloned());
    }
    Arc::new(statements)
}

impl Complete {
    fn scan(&mut self, module: &HirModule) {
        for function in &module.functions {
            let params = function.params.clone();
            match function.name.strip_prefix("__decorated_original_") {
                Some(name) => self.decorated.insert(name.to_string(), params),
                None => self.functions.insert(function.name.clone(), params),
            };
            function.body.iter().for_each(|s| self.scan_statement(s));
        }
        for class in &module.classes {
            self.scan_class(class);
        }
        for statement in &module.statements {
            match statement {
                HirStmt::ClassDef(class) => self.scan_class(class),
                _ => self.scan_statement(statement),
            }
        }
    }

    fn scan_class(&mut self, class: &HirClass) {
        let methods = class.methods.iter().chain(&class.static_methods);
        let methods = methods.map(|method| (method.name.clone(), parameters(method)));
        let methods: Vec<_> = methods.collect();
        // Which of several methods with one name a call means depends on the
        // arguments that it has.
        for (i, (name, _)) in methods.iter().enumerate() {
            if methods[..i].iter().any(|(other, _)| other == name) {
                self.overloaded.insert(name.clone());
            }
        }
        let declared = Class {
            parent: class.extends.clone(),
            methods,
            statics: class
                .static_methods
                .iter()
                .map(|m| m.name.clone())
                .collect(),
        };
        self.classes.insert(class.name.clone(), declared);
        self.scan_members(class);
    }

    fn scan_members(&mut self, class: &HirClass) {
        for (name, default) in &class.fields {
            self.other_members.insert(name.clone());
            default
                .iter()
                .for_each(|default| self.scan_expression(default));
        }
        for method in class.methods.iter().chain(&class.static_methods) {
            method.body.iter().for_each(|s| self.scan_statement(s));
        }
    }

    fn scan_statement(&mut self, statement: &HirStmt) {
        match statement {
            HirStmt::ClassDef(class) => {
                let methods = class.methods.iter().chain(&class.static_methods);
                let names = methods.map(|method| method.name.clone());
                self.other_members.extend(names);
                self.scan_members(class);
            }
            HirStmt::Extend { methods, .. } => {
                for method in methods {
                    self.other_members.insert(method.name.clone());
                    method.body.iter().for_each(|s| self.scan_statement(s));
                }
            }
            _ => {}
        }
        for expression in expressions_of(statement) {
            self.scan_expression(expression);
        }
        for inner in statements_of(statement) {
            self.scan_statement(inner);
        }
    }

    fn scan_expression(&mut self, expression: &HirExpr) {
        match expression {
            HirExpr::ObjectLiteral(fields) | HirExpr::StructLiteral(_, fields) => {
                let names = fields.iter().map(|(name, _)| name.clone());
                self.other_members.extend(names);
            }
            HirExpr::DictLiteral(entries) => {
                for (key, _) in entries {
                    if let HirExpr::Literal(HirLiteral::String(name)) = key {
                        self.other_members.insert(name.clone());
                    }
                }
            }
            HirExpr::SetMember(_, name, _) => {
                self.other_members.insert(name.clone());
            }
            HirExpr::Lambda(_, body, _) => body.iter().for_each(|s| self.scan_statement(s)),
            _ => {}
        }
        for child in children(expression) {
            self.scan_expression(child);
        }
    }

    /// The method `name` of `class` or one that it extends.
    fn method_of(&self, class: &str, name: &str) -> Option<&Vec<Parameter>> {
        let mut class = self.classes.get(class);
        // A class can extend itself by mistake.
        for _ in 0..=self.classes.len() {
            let declared = class?;
            let mut found = declared.methods.iter().filter(|(n, _)| n == name);
            if let Some((_, params)) = found.next() {
                // Of several, the arguments of the call select one.
                return found.next().is_none().then_some(params);
            }
            class = self.classes.get(declared.parent.as_ref()?);
        }
        None
    }

    /// The class of an object, or the class that `target` names.
    fn class_of<'a>(&'a self, target: &'a HirExpr) -> Option<&'a str> {
        match target {
            HirExpr::This | HirExpr::Super => self.current_class.as_deref(),
            HirExpr::NewInstance(class, _) => Some(class),
            HirExpr::LoadVar(name) if name == "this" || name == "super" => {
                self.current_class.as_deref()
            }
            HirExpr::LoadVar(name) => match self.variable(name) {
                Some(Known::Instance(class)) => Some(class),
                Some(_) => None,
                None => self.classes.contains_key(name).then_some(name),
            },
            _ => None,
        }
    }

    fn variable(&self, name: &str) -> Option<&Known> {
        let mut variables = self.variables.iter().rev();
        variables.find(|(n, _)| n == name).map(|(_, known)| known)
    }

    fn bind(&mut self, name: &str, known: Known) {
        self.variables.push((name.to_string(), known));
    }

    fn assign(&mut self, name: &str, value: &HirExpr) {
        let mut variables = self.variables.iter_mut().rev();
        if let Some((_, slot)) = variables.find(|(n, _)| n == name) {
            *slot = known(None, Some(value));
        }
    }

    /// Whether `default` means the same where the function is called.
    fn is_same_here(&self, default: &HirExpr, params: &[Parameter]) -> bool {
        let mut names = HashSet::new();
        names_in(default, &mut names);
        let is_local = |name: &String| {
            let mut locals = self.variables.iter().skip(self.module_variables);
            locals.any(|(n, _)| n == name) || params.iter().any(|param| param.0 == *name)
        };
        !names.iter().any(is_local)
    }

    /// Add what `args` lacks. Returns false if the call needs a version of the
    /// function, and leaves `args` alone then.
    fn add_arguments(&self, params: &[Parameter], args: &mut Vec<HirExpr>) -> bool {
        let missing = &params[args.len()..required(params)];
        let mut added = Vec::new();
        for (_, ty, default) in missing {
            added.push(match default {
                Some(default) if self.is_same_here(default, params) => {
                    literal_of_type(ty.as_ref(), default.clone())
                }
                None if type_without_null(ty.as_ref()).is_none() => {
                    HirExpr::Literal(HirLiteral::Null)
                }
                _ => return false,
            });
        }
        args.extend(added);
        true
    }

    /// Whether `params` belong to a constructor that stands for several. If so,
    /// `args` get the number of arguments, and a value for each that is left out.
    fn choose_constructor(&mut self, params: &[Parameter], args: &mut Vec<HirExpr>) {
        let is_count = |arg: &HirExpr| matches!(arg, HirExpr::LoadVar(name) if name == COUNT);
        if params.first().is_none_or(|param| param.0 != COUNT) || args.first().is_some_and(is_count)
        {
            return;
        }
        if args.iter().any(|arg| matches!(arg, HirExpr::Spread(_))) {
            self.fail("a constructor with overloads cannot be called with `...`".to_string());
            return;
        }
        let count = args.len();
        // Nothing reads the values.
        let left_out = params.iter().skip(count + 1);
        args.extend(left_out.map(|(_, ty, _)| {
            HirExpr::Literal(match type_without_null(ty.as_ref()) {
                None => HirLiteral::Null,
                Some("bool") => HirLiteral::Bool(false),
                Some("string") => HirLiteral::String(String::new()),
                Some("char") => HirLiteral::Char(' '),
                Some("float" | "f32" | "f64") => HirLiteral::Float(0.0),
                Some(_) => HirLiteral::Int(0),
            })
        }));
        args.truncate(params.len() - 1);
        args.insert(0, HirExpr::Literal(HirLiteral::Int(count as i64)));
    }

    fn fail(&mut self, error: String) {
        self.error.get_or_insert(error);
    }

    /// Complete a call. Returns the name of the method of the parent that it has
    /// to call instead, if it is one of `super(...)`.
    fn call(&mut self, callee: &mut HirExpr, args: &mut Vec<HirExpr>) -> Option<String> {
        let name = match callee {
            HirExpr::Super => "super",
            HirExpr::LoadVar(name) => name.as_str(),
            _ => return None,
        };
        if name == "super" {
            let class = self.current_class.as_ref();
            let parent = class.and_then(|class| self.classes.get(class)?.parent.as_ref());
            let params = parent.and_then(|parent| self.method_of(parent, CONSTRUCTOR));
            let params = params.cloned();
            if let Some(params) = &params {
                self.choose_constructor(params, args);
            }
            if args.iter().any(|arg| matches!(arg, HirExpr::Spread(_))) {
                return None;
            }
            if let Some(params) = &params
                && args.len() < required(params)
                && !self.add_arguments(params, args)
            {
                // A version of the constructor is a method like any other.
                let name = short_name(CONSTRUCTOR, args.len());
                self.wanted_methods
                    .push((CONSTRUCTOR.to_string(), args.len()));
                return Some(name);
            }
            return None;
        }
        let is_plain = self.variable(name).is_none();
        let params = match self.variable(name) {
            Some(Known::Function(params)) => Some(params),
            _ => {
                let params = self.functions.get(name).filter(|_| is_plain);
                params.or_else(|| self.decorated.get(name))
            }
        };
        let params = params.filter(|params| args.len() < required(params))?;
        if !self.add_arguments(params, args) && is_plain && self.functions.contains_key(name) {
            let short = short_name(name, args.len());
            self.wanted_functions.push((name.to_string(), args.len()));
            *callee = HirExpr::LoadVar(short);
        }
        None
    }

    /// A class has the static methods of the one that it extends. Call them by
    /// the name of the class that declares them.
    fn resolve_static(&self, target: &mut HirExpr, method: &str) {
        let HirExpr::LoadVar(name) = target else {
            return;
        };
        if self.variable(name).is_some() {
            return;
        }
        let mut class = &*name;
        for _ in 0..=self.classes.len() {
            let Some(declared) = self.classes.get(class) else {
                return;
            };
            if declared.statics.contains(method) {
                *name = class.clone();
                return;
            }
            let Some(parent) = &declared.parent else {
                return;
            };
            class = parent;
        }
    }

    fn method_call(&mut self, target: &mut HirExpr, name: &mut String, args: &[HirExpr]) {
        self.resolve_static(target, name);
        let is_short = |params: &Vec<Parameter>| args.len() < required(params);
        let mut versions = self.classes.values().flat_map(|class| &class.methods);
        if self.overloaded.contains(name) {
            return;
        }
        if name == CONSTRUCTOR || !versions.any(|(n, params)| n == name && is_short(params)) {
            return;
        }
        let is_method = match self.class_of(target) {
            Some(class) => self.method_of(class, name).is_some(),
            None => {
                !self.other_members.contains(name) && BUILT_IN_METHODS.split(' ').all(|n| n != name)
            }
        };
        if is_method {
            let short = short_name(name, args.len());
            self.wanted_methods.push((name.clone(), args.len()));
            *name = short;
        } else if self.separated.contains(name) && self.class_of(target).is_none() {
            self.fail(format!(
                "a call of `{name}` with {} arguments can mean an overload or something else: \
                 declare the class of the object",
                args.len()
            ));
        }
    }

    fn statement(&mut self, statement: &mut HirStmt) {
        match statement {
            HirStmt::Let { name, ty, init, .. } => {
                if let Some(init) = init {
                    self.expression(init);
                }
                self.bind(name, known(ty.as_ref(), init.as_ref()));
            }
            HirStmt::LetTuple { names, init, .. } => {
                if let Some(init) = init {
                    self.expression(init);
                }
                names
                    .iter()
                    .for_each(|name| self.bind(name, Known::Nothing));
            }
            HirStmt::Assign { target, value, .. } => {
                self.expression(target);
                self.expression(value);
                if let HirExpr::LoadVar(name) = target {
                    self.assign(name, value);
                }
            }
            HirStmt::Expr(e) | HirStmt::Return(Some(e)) | HirStmt::Jump(e) | HirStmt::Throw(e) => {
                self.expression(e);
            }
            HirStmt::If {
                cond,
                then_branch,
                else_branch,
            } => {
                self.expression(cond);
                self.scoped(then_branch);
                if let Some(else_branch) = else_branch {
                    self.scoped(else_branch);
                }
            }
            HirStmt::While { cond, body } => {
                self.expression(cond);
                self.scoped(body);
            }
            HirStmt::ForIn { var, iter, body } => {
                self.expression(iter);
                let mark = self.variables.len();
                self.bind(var, Known::Nothing);
                self.scoped(body);
                self.variables.truncate(mark);
            }
            HirStmt::Block(statements) => self.block(statements),
            HirStmt::FunctionDef {
                name,
                params,
                body,
                decorators,
                ..
            } => {
                let known = if decorators.is_empty() {
                    Known::Function(params.clone())
                } else {
                    Known::Nothing
                };
                self.bind(name, known);
                self.function(params, body);
            }
            HirStmt::ClassDef(class) => self.class(class),
            HirStmt::TryCatch {
                try_block,
                error_name,
                catch_block,
            } => {
                self.scoped(try_block);
                let mark = self.variables.len();
                self.bind(error_name, Known::Nothing);
                self.scoped(catch_block);
                self.variables.truncate(mark);
            }
            HirStmt::Extend { methods, .. } => {
                let class = self.current_class.take();
                for method in methods {
                    self.function(&mut method.params, &mut method.body);
                }
                self.current_class = class;
            }
            HirStmt::Region { body, .. } | HirStmt::Defer(body) | HirStmt::Unsafe(body) => {
                self.scoped(body);
            }
            HirStmt::Return(None)
            | HirStmt::Break
            | HirStmt::Continue
            | HirStmt::Import { .. }
            | HirStmt::ImportDefault { .. }
            | HirStmt::ImportNames { .. } => {}
        }
    }

    fn block(&mut self, statements: &mut [HirStmt]) {
        let mark = self.variables.len();
        for statement in statements {
            self.statement(statement);
        }
        self.variables.truncate(mark);
    }

    /// A statement that is a scope of its own.
    fn scoped(&mut self, statement: &mut HirStmt) {
        self.block(std::slice::from_mut(statement));
    }

    fn function(&mut self, params: &mut [Parameter], body: &mut Arc<Vec<HirStmt>>) {
        for (_, _, default) in params.iter_mut() {
            if let Some(default) = default {
                self.expression(default);
            }
        }
        let params: Vec<_> = params.iter().map(|(name, ty, _)| (name, ty)).collect();
        self.body(&params, body);
    }

    fn body(&mut self, params: &[(&String, &Option<HirType>)], body: &mut Arc<Vec<HirStmt>>) {
        let mark = self.variables.len();
        for (name, ty) in params {
            let name = name.strip_prefix("...").unwrap_or(name);
            self.bind(name, known(ty.as_ref(), None));
        }
        // The address of the body of a closure stays the same.
        self.block(Arc::make_mut(body).as_mut_slice());
        self.variables.truncate(mark);
    }

    fn class(&mut self, class: &mut HirClass) {
        let outer = self.current_class.replace(class.name.clone());
        for (_, default) in &mut class.fields {
            if let Some(default) = default {
                self.expression(default);
            }
        }
        for method in class.methods.iter_mut().chain(&mut class.static_methods) {
            self.method(method);
        }
        self.current_class = outer;
    }

    fn method(&mut self, method: &mut HirMethod) {
        for default in method.defaults.iter_mut().flatten() {
            self.expression(default);
        }
        let params: Vec<_> = method.params.iter().map(|(name, ty)| (name, ty)).collect();
        self.body(&params, &mut method.body);
    }

    fn expressions(&mut self, expressions: &mut [HirExpr]) {
        for expression in expressions {
            self.expression(expression);
        }
    }

    fn expression(&mut self, expression: &mut HirExpr) {
        match expression {
            HirExpr::Literal(_) | HirExpr::LoadVar(_) | HirExpr::This | HirExpr::Super => {}
            HirExpr::Call(callee, args, _) => {
                self.expression(callee);
                self.expressions(args);
                let has_spread = args.iter().any(|arg| matches!(arg, HirExpr::Spread(_)));
                let is_super = matches!(&**callee, HirExpr::Super)
                    || matches!(&**callee, HirExpr::LoadVar(name) if name == "super");
                if (!has_spread || is_super)
                    && let Some(method) = self.call(callee, args)
                {
                    *expression = HirExpr::MethodCall(
                        Box::new(HirExpr::LoadVar("super".to_string())),
                        method,
                        std::mem::take(args),
                    );
                }
            }
            HirExpr::MethodCall(target, name, args) => {
                self.expression(target);
                self.expressions(args);
                if !args.iter().any(|arg| matches!(arg, HirExpr::Spread(_))) {
                    self.method_call(target, name, args);
                } else if self.separated.contains(name) {
                    self.fail(format!(
                        "`{name}` has overloads and cannot be called with `...`"
                    ));
                }
            }
            HirExpr::NewInstance(class, args) => {
                self.expressions(args);
                if let Some(params) = self.method_of(class, CONSTRUCTOR).cloned() {
                    self.choose_constructor(&params, args);
                }
                let has_spread = args.iter().any(|arg| matches!(arg, HirExpr::Spread(_)));
                let params = self.method_of(class, CONSTRUCTOR);
                let params = params.filter(|params| !has_spread && args.len() < required(params));
                if let Some(params) = params
                    && !self.add_arguments(params, args)
                {
                    let (class, args) = (std::mem::take(class), std::mem::take(args));
                    self.wanted_constructors.push((class.clone(), args.len()));
                    let name = short_name("new", args.len());
                    let class = Box::new(HirExpr::LoadVar(class));
                    *expression = HirExpr::MethodCall(class, name, args);
                }
            }
            HirExpr::StoreVar(name, value) => {
                self.expression(value);
                self.assign(name, value);
            }
            HirExpr::Lambda(params, body, _) => {
                let params: Vec<_> = params.iter().map(|(name, ty)| (name, ty)).collect();
                self.body(&params, body);
            }
            HirExpr::Match(target, arms) => {
                self.expression(target);
                for (pattern, arm) in arms {
                    let mark = self.variables.len();
                    self.pattern(pattern);
                    self.expression(arm);
                    self.variables.truncate(mark);
                }
            }
            HirExpr::BinaryOp(a, _, b)
            | HirExpr::Index(a, b)
            | HirExpr::Range(a, b, _)
            | HirExpr::SetMember(a, _, b) => {
                self.expression(a);
                self.expression(b);
            }
            HirExpr::Conditional(a, b, c) => {
                self.expression(a);
                self.expression(b);
                self.expression(c);
            }
            HirExpr::ArrayLiteral(items)
            | HirExpr::SetLiteral(items)
            | HirExpr::TupleLiteral(items) => self.expressions(items),
            HirExpr::DictLiteral(entries) => {
                for (key, value) in entries {
                    self.expression(key);
                    self.expression(value);
                }
            }
            HirExpr::ObjectLiteral(fields) | HirExpr::StructLiteral(_, fields) => {
                for (_, value) in fields {
                    self.expression(value);
                }
            }
            HirExpr::UnaryOp(_, e)
            | HirExpr::AssignTuple(_, e)
            | HirExpr::AssignObject(_, e)
            | HirExpr::MemberAccess(e, _)
            | HirExpr::Await(e)
            | HirExpr::Spawn(e)
            | HirExpr::Spread(e)
            | HirExpr::OptionalGet(e, _)
            | HirExpr::NonNull(e)
            | HirExpr::Update(e, ..)
            | HirExpr::Format(e, _)
            | HirExpr::Borrow(e, _)
            | HirExpr::BorrowImmut(e)
            | HirExpr::BorrowMut(e)
            | HirExpr::Deref(e)
            | HirExpr::Share(e)
            | HirExpr::Downgrade(e)
            | HirExpr::Alloc(_, e)
            | HirExpr::Free(e)
            | HirExpr::Move(e)
            | HirExpr::Cast(e, _) => self.expression(e),
        }
    }

    fn pattern(&mut self, pattern: &HirPattern) {
        match pattern {
            HirPattern::Variable(name) => self.bind(name, Known::Nothing),
            HirPattern::EnumVariant(_, parts) => parts.iter().for_each(|part| self.pattern(part)),
            HirPattern::Or(a, b) => {
                self.pattern(a);
                self.pattern(b);
            }
            HirPattern::Literal(_) | HirPattern::Wildcard => {}
        }
    }

    /// Make the versions that calls need. A new one can need others.
    fn add_versions(&mut self, module: &mut HirModule) {
        loop {
            let functions = std::mem::take(&mut self.wanted_functions);
            let methods = std::mem::take(&mut self.wanted_methods);
            let constructors = std::mem::take(&mut self.wanted_constructors);
            if functions.is_empty() && methods.is_empty() && constructors.is_empty() {
                return;
            }
            for (name, count) in functions {
                if self.made.insert(('f', name.clone(), count)) {
                    let made = module.functions.iter().find(|f| f.name == name);
                    if let Some(mut made) = made.map(|f| short_function(f, count)) {
                        self.function(&mut made.params, &mut made.body);
                        module.functions.push(made);
                    }
                }
            }
            let nested = module.statements.iter_mut().filter_map(|s| match s {
                HirStmt::ClassDef(class) => Some(class),
                _ => None,
            });
            let mut classes: Vec<_> = module.classes.iter_mut().chain(nested).collect();
            for (name, count) in methods {
                if !self.made.insert(('m', name.clone(), count)) {
                    continue;
                }
                for class in &mut classes {
                    self.current_class = Some(class.name.clone());
                    for list in [&mut class.methods, &mut class.static_methods] {
                        // An overload has the name of the version already.
                        let short = short_name(&name, count);
                        if list.iter().any(|method| method.name == short) {
                            continue;
                        }
                        let made = list.iter().filter(|method| method.name == name);
                        let mut made: Vec<_> = made.map(|m| short_method(m, count)).collect();
                        made.iter_mut().for_each(|method| self.method(method));
                        list.extend(made);
                    }
                }
            }
            for (name, count) in constructors {
                if !self.made.insert(('c', name.clone(), count)) {
                    continue;
                }
                let Some(params) = self.method_of(&name, CONSTRUCTOR).cloned() else {
                    continue;
                };
                for class in classes.iter_mut().filter(|class| class.name == name) {
                    let mut made = short_constructor(&name, &params, count);
                    self.current_class = Some(name.clone());
                    self.method(&mut made);
                    class.static_methods.push(made);
                }
            }
            self.current_class = None;
        }
    }
}

fn short_function(function: &HirFunction, count: usize) -> HirFunction {
    let mut made = function.clone();
    made.name = short_name(&function.name, count);
    made.is_exported = false;
    made.body = short_body(&function.params, count, &function.body);
    made.params.truncate(count);
    if let Some(generic) = &mut made.generic {
        Arc::make_mut(generic).params.truncate(count);
    }
    made
}

fn short_method(method: &HirMethod, count: usize) -> HirMethod {
    let mut made = method.clone();
    made.name = short_name(&method.name, count);
    made.body = short_body(&parameters(method), count, &method.body);
    made.params.truncate(count);
    made.defaults.truncate(count);
    made
}

/// A static method that makes an instance.
fn short_constructor(class: &str, params: &[Parameter], count: usize) -> HirMethod {
    let args = params[..required(params)].iter();
    let args = args.map(|(name, ..)| HirExpr::LoadVar(name.clone()));
    let instance = HirExpr::NewInstance(class.to_string(), args.collect());
    let given = params[..count].iter();
    HirMethod {
        name: short_name("new", count),
        params: given
            .map(|(name, ty, _)| (name.clone(), ty.clone()))
            .collect(),
        defaults: Vec::new(),
        body: short_body(params, count, &[HirStmt::Return(Some(instance))]),
        ret_type: None,
        is_static: true,
        is_async: false,
        is_unsafe: false,
    }
}
