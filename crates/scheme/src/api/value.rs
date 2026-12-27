use std::collections::HashMap;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};

use crate::frontend::{SchemeError, SchemeResult, SourceSpan};
use crate::runtime::VM;
use crate::value::heap_objects::{HashMapObject, HeapObject, UserData, UserDataBox};
use crate::value::{BigInt, Rational, Value};

/// First-class, GC-rooted, `Clone + Send + Sync` handle to a Scheme closure, primitive, or parameter.
///
/// Allows Rust hosts (such as keymaps, hooks, and timers in the Macros editor) to store anonymous
/// Scheme lambdas and invoke them later via `engine.call_fn(&func, &args)` or
/// `async_engine.call_async(&func, &args)`. The underlying GC root is automatically queued for
/// release when the last clone of `SchemeFunction` is dropped.
#[derive(Clone)]
pub struct SchemeFunction {
    inner: Arc<SchemeFunctionInner>,
}

struct SchemeFunctionInner {
    pub(crate) root_id: u64,
    pub(crate) released_roots: Arc<Mutex<Vec<u64>>>,
    pub name: String,
    pub docstring: Option<String>,
    pub source_span: Option<SourceSpan>,
}

impl Drop for SchemeFunctionInner {
    fn drop(&mut self) {
        if let Ok(mut list) = self.released_roots.lock() {
            list.push(self.root_id);
        }
    }
}

impl SchemeFunction {
    pub(crate) fn new(
        root_id: u64,
        released_roots: Arc<Mutex<Vec<u64>>>,
        name: String,
        docstring: Option<String>,
        source_span: Option<SourceSpan>,
    ) -> Self {
        Self {
            inner: Arc::new(SchemeFunctionInner {
                root_id,
                released_roots,
                name,
                docstring,
                source_span,
            }),
        }
    }

    pub(crate) fn root_id(&self) -> u64 {
        self.inner.root_id
    }

    pub(crate) fn same_heap(&self, released_roots: &Arc<Mutex<Vec<u64>>>) -> bool {
        Arc::ptr_eq(&self.inner.released_roots, released_roots)
    }

    pub fn name(&self) -> &str {
        &self.inner.name
    }

    pub fn docstring(&self) -> Option<&str> {
        self.inner.docstring.as_deref()
    }

    pub fn source_span(&self) -> Option<&SourceSpan> {
        self.inner.source_span.as_ref()
    }
}

impl PartialEq for SchemeFunction {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }
}

impl Eq for SchemeFunction {}

impl Hash for SchemeFunction {
    fn hash<H: Hasher>(&self, state: &mut H) {
        (Arc::as_ptr(&self.inner) as usize).hash(state);
    }
}

impl fmt::Display for SchemeFunction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#<procedure:{}>", self.inner.name)
    }
}

impl fmt::Debug for SchemeFunction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#<procedure:{}>", self.inner.name)
    }
}

/// Metadata returned by `Engine::describe` for self-documenting editor help (`C-h f`, `C-h v`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolInfo {
    pub name: String,
    pub kind: String,
    pub docstring: Option<String>,
    pub source_span: Option<SourceSpan>,
}

/// Safe, `Send + Sync + Clone` host-facing representation of a Scheme value.
#[derive(Clone)]
pub enum SchemeValue {
    Nil,
    Void,
    Eof,
    Bool(bool),
    Int(i64),
    BigInt(BigInt),
    Rational(Rational),
    Float(f64),
    Char(char),
    Symbol(String),
    String(String),
    List(Vec<SchemeValue>),
    DottedList(Vec<SchemeValue>, Box<SchemeValue>),
    Vector(Vec<SchemeValue>),
    Bytevector(Vec<u8>),
    HashMap(HashMap<SchemeValue, SchemeValue>),
    Struct {
        name: String,
        fields: Vec<SchemeValue>,
    },
    Function(SchemeFunction),
    Procedure(String),
    Custom(UserDataBox),
    Opaque(String),
}

fn canonical_f64_bits(f: f64) -> u64 {
    if f.is_nan() {
        Value::CANONICAL_NAN_BITS
    } else if f == 0.0 {
        0.0f64.to_bits()
    } else {
        f.to_bits()
    }
}

impl PartialEq for SchemeValue {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Nil, Self::Nil) | (Self::Void, Self::Void) | (Self::Eof, Self::Eof) => true,
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::Int(a), Self::Int(b)) => a == b,
            (Self::BigInt(a), Self::BigInt(b)) => a == b,
            (Self::Rational(a), Self::Rational(b)) => a == b,
            (Self::Float(a), Self::Float(b)) => canonical_f64_bits(*a) == canonical_f64_bits(*b),
            (Self::Char(a), Self::Char(b)) => a == b,
            (Self::Symbol(a), Self::Symbol(b)) | (Self::String(a), Self::String(b)) => a == b,
            (Self::List(a), Self::List(b)) | (Self::Vector(a), Self::Vector(b)) => a == b,
            (Self::DottedList(ah, at), Self::DottedList(bh, bt)) => ah == bh && at == bt,
            (Self::Bytevector(a), Self::Bytevector(b)) => a == b,
            (Self::HashMap(a), Self::HashMap(b)) => a == b,
            (
                Self::Struct {
                    name: an,
                    fields: af,
                },
                Self::Struct {
                    name: bn,
                    fields: bf,
                },
            ) => an == bn && af == bf,
            (Self::Function(a), Self::Function(b)) => a == b,
            (Self::Procedure(a), Self::Procedure(b)) | (Self::Opaque(a), Self::Opaque(b)) => a == b,
            (Self::Custom(a), Self::Custom(b)) => a == b,
            _ => false,
        }
    }
}

impl Eq for SchemeValue {}

impl Hash for SchemeValue {
    fn hash<H: Hasher>(&self, state: &mut H) {
        std::mem::discriminant(self).hash(state);
        match self {
            Self::Nil | Self::Void | Self::Eof => {}
            Self::Bool(b) => b.hash(state),
            Self::Int(i) => i.hash(state),
            Self::BigInt(b) => b.hash(state),
            Self::Rational(r) => r.hash(state),
            Self::Float(f) => canonical_f64_bits(*f).hash(state),
            Self::Char(c) => c.hash(state),
            Self::Symbol(s) | Self::String(s) | Self::Procedure(s) | Self::Opaque(s) => {
                s.hash(state)
            }
            Self::List(v) | Self::Vector(v) => v.hash(state),
            Self::DottedList(h, t) => {
                h.hash(state);
                t.hash(state);
            }
            Self::Bytevector(b) => b.hash(state),
            Self::HashMap(m) => {
                // Order-independent hash
                let mut acc: u64 = m.len() as u64;
                for (k, v) in m {
                    let mut h = std::collections::hash_map::DefaultHasher::new();
                    k.hash(&mut h);
                    v.hash(&mut h);
                    acc ^= h.finish();
                }
                acc.hash(state);
            }
            Self::Struct { name, fields } => {
                name.hash(state);
                fields.hash(state);
            }
            Self::Function(f) => f.hash(state),
            Self::Custom(c) => c.hash(state),
        }
    }
}

impl fmt::Display for SchemeValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Nil => f.write_str("()"),
            Self::Void => f.write_str("#<void>"),
            Self::Eof => f.write_str("#<eof>"),
            Self::Bool(b) => f.write_str(if *b { "#t" } else { "#f" }),
            Self::Int(i) => write!(f, "{i}"),
            Self::BigInt(b) => write!(f, "{b}"),
            Self::Rational(r) => write!(f, "{r}"),
            Self::Float(d) => {
                if d.is_nan() {
                    f.write_str("+nan.0")
                } else if d.is_infinite() {
                    f.write_str(if d.is_sign_positive() {
                        "+inf.0"
                    } else {
                        "-inf.0"
                    })
                } else {
                    let s = d.to_string();
                    if !s.contains('.') && !s.contains('e') && !s.contains('E') {
                        write!(f, "{s}.0")
                    } else {
                        f.write_str(&s)
                    }
                }
            }
            Self::Char(c) => write!(f, "#\\{c}"),
            Self::Symbol(s) => f.write_str(s),
            Self::String(s) => write!(f, "{s:?}"),
            Self::List(items) => {
                let parts: Vec<String> = items.iter().map(ToString::to_string).collect();
                write!(f, "({})", parts.join(" "))
            }
            Self::DottedList(head, tail) => {
                let parts: Vec<String> = head.iter().map(ToString::to_string).collect();
                write!(f, "({} . {tail})", parts.join(" "))
            }
            Self::Vector(items) => {
                let parts: Vec<String> = items.iter().map(ToString::to_string).collect();
                write!(f, "#({})", parts.join(" "))
            }
            Self::Bytevector(bytes) => {
                let parts: Vec<String> = bytes.iter().map(|b| b.to_string()).collect();
                write!(f, "#u8({})", parts.join(" "))
            }
            Self::HashMap(map) => {
                let mut pairs: Vec<String> = map.iter().map(|(k, v)| format!("{k} {v}")).collect();
                pairs.sort();
                write!(f, "#hash({})", pairs.join(" "))
            }
            Self::Struct { name, fields } => {
                if fields.is_empty() {
                    write!(f, "({name})")
                } else {
                    let parts: Vec<String> = fields.iter().map(ToString::to_string).collect();
                    write!(f, "({name} {})", parts.join(" "))
                }
            }
            Self::Function(func) => write!(f, "{func}"),
            Self::Procedure(name) => write!(f, "#<procedure:{name}>"),
            Self::Custom(bx) => f.write_str(&bx.display_string()),
            Self::Opaque(desc) => f.write_str(desc),
        }
    }
}

impl fmt::Debug for SchemeValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl SchemeValue {
    pub fn as_int(&self) -> Option<i64> {
        if let Self::Int(i) = self {
            Some(*i)
        } else {
            None
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Float(d) => Some(*d),
            Self::Int(i) => Some(*i as f64),
            Self::BigInt(b) => Some(b.to_f64()),
            Self::Rational(r) => Some(r.to_f64()),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        if let Self::Bool(b) = self {
            Some(*b)
        } else {
            None
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        if let Self::String(s) = self {
            Some(s.as_str())
        } else {
            None
        }
    }

    pub fn as_symbol(&self) -> Option<&str> {
        if let Self::Symbol(s) = self {
            Some(s.as_str())
        } else {
            None
        }
    }

    pub fn as_list(&self) -> Option<&[SchemeValue]> {
        match self {
            Self::Nil => Some(&[]),
            Self::List(items) => Some(items.as_slice()),
            _ => None,
        }
    }

    pub fn as_function(&self) -> Option<&SchemeFunction> {
        if let Self::Function(f) = self {
            Some(f)
        } else {
            None
        }
    }

    pub fn as_custom<T: UserData>(&self) -> Option<&T> {
        if let Self::Custom(bx) = self {
            bx.downcast_ref::<T>()
        } else {
            None
        }
    }

    pub fn custom<T: UserData>(value: T) -> Self {
        Self::Custom(UserDataBox::new(value))
    }
}

// ============================================================================
// Bidirectional Rust <-> Scheme Conversion Traits
// ============================================================================

pub trait FromSchemeVal: Sized {
    fn from_scheme_val(val: &SchemeValue) -> SchemeResult<Self>;

    /// Fast-path direct conversion from an internal VM `Value` without constructing an intermediate `SchemeValue`.
    #[doc(hidden)]
    fn from_vm_val(vm: &mut VM, val: Value) -> SchemeResult<Self> {
        let exported = vm.export_value(val);
        Self::from_scheme_val(&exported)
    }
}

pub trait IntoSchemeVal: Sized {
    fn into_scheme_val(self) -> SchemeValue;

    /// Fast-path direct conversion into an internal VM `Value` without constructing an intermediate `SchemeValue`.
    #[doc(hidden)]
    fn into_vm_val(self, vm: &mut VM) -> SchemeResult<Value> {
        let sv = self.into_scheme_val();
        vm.import_value(&sv)
    }
}

pub trait IntoSchemeResult {
    fn into_scheme_result(self) -> SchemeResult<SchemeValue>;

    #[doc(hidden)]
    fn into_vm_result(self, vm: &mut VM) -> SchemeResult<Value>;
}

impl<T: IntoSchemeVal> IntoSchemeResult for T {
    fn into_scheme_result(self) -> SchemeResult<SchemeValue> {
        Ok(self.into_scheme_val())
    }

    fn into_vm_result(self, vm: &mut VM) -> SchemeResult<Value> {
        self.into_vm_val(vm)
    }
}

impl<T: IntoSchemeVal, E: Into<SchemeError>> IntoSchemeResult for Result<T, E> {
    fn into_scheme_result(self) -> SchemeResult<SchemeValue> {
        match self {
            Ok(v) => Ok(v.into_scheme_val()),
            Err(e) => Err(e.into()),
        }
    }

    fn into_vm_result(self, vm: &mut VM) -> SchemeResult<Value> {
        match self {
            Ok(v) => v.into_vm_val(vm),
            Err(e) => Err(e.into()),
        }
    }
}

impl FromSchemeVal for SchemeValue {
    fn from_scheme_val(val: &SchemeValue) -> SchemeResult<Self> {
        Ok(val.clone())
    }

    fn from_vm_val(vm: &mut VM, val: Value) -> SchemeResult<Self> {
        Ok(vm.export_value(val))
    }
}
impl IntoSchemeVal for SchemeValue {
    fn into_scheme_val(self) -> SchemeValue {
        self
    }

    fn into_vm_val(self, vm: &mut VM) -> SchemeResult<Value> {
        vm.import_value(&self)
    }
}

impl FromSchemeVal for () {
    fn from_scheme_val(_: &SchemeValue) -> SchemeResult<Self> {
        Ok(())
    }

    fn from_vm_val(_: &mut VM, _: Value) -> SchemeResult<Self> {
        Ok(())
    }
}
impl IntoSchemeVal for () {
    fn into_scheme_val(self) -> SchemeValue {
        SchemeValue::Void
    }

    fn into_vm_val(self, _: &mut VM) -> SchemeResult<Value> {
        Ok(Value::VOID)
    }
}

impl FromSchemeVal for bool {
    fn from_scheme_val(val: &SchemeValue) -> SchemeResult<Self> {
        match val {
            SchemeValue::Bool(b) => Ok(*b),
            _ => Err(SchemeError::ffi(format!("Expected bool, got {val}"))),
        }
    }

    #[inline]
    fn from_vm_val(vm: &mut VM, val: Value) -> SchemeResult<Self> {
        val.as_bool().ok_or_else(|| {
            SchemeError::ffi(format!("Expected bool, got {}", vm.format_value(val, true)))
        })
    }
}
impl IntoSchemeVal for bool {
    fn into_scheme_val(self) -> SchemeValue {
        SchemeValue::Bool(self)
    }

    #[inline]
    fn into_vm_val(self, _: &mut VM) -> SchemeResult<Value> {
        Ok(Value::from_bool(self))
    }
}

impl FromSchemeVal for i64 {
    fn from_scheme_val(val: &SchemeValue) -> SchemeResult<Self> {
        match val {
            SchemeValue::Int(i) => Ok(*i),
            _ => Err(SchemeError::ffi(format!("Expected i64, got {val}"))),
        }
    }

    #[inline]
    fn from_vm_val(vm: &mut VM, val: Value) -> SchemeResult<Self> {
        vm.heap.int_value(val).ok_or_else(|| {
            SchemeError::ffi(format!("Expected i64, got {}", vm.format_value(val, true)))
        })
    }
}
impl IntoSchemeVal for i64 {
    fn into_scheme_val(self) -> SchemeValue {
        SchemeValue::Int(self)
    }

    #[inline]
    fn into_vm_val(self, vm: &mut VM) -> SchemeResult<Value> {
        if let Some(fix) = Value::from_fixnum(self) {
            return Ok(fix);
        }
        vm.alloc_with_gc(|h| h.make_int(self))
    }
}

macro_rules! impl_int_conv {
    ($($t:ty),*) => {
        $(
            impl FromSchemeVal for $t {
                fn from_scheme_val(val: &SchemeValue) -> SchemeResult<Self> {
                    let i = i64::from_scheme_val(val)?;
                    <$t>::try_from(i).map_err(|_| {
                        SchemeError::ffi(format!(
                            "Integer {i} out of range for {}",
                            stringify!($t)
                        ))
                    })
                }

                #[inline]
                fn from_vm_val(vm: &mut VM, val: Value) -> SchemeResult<Self> {
                    let i = i64::from_vm_val(vm, val)?;
                    <$t>::try_from(i).map_err(|_| {
                        SchemeError::ffi(format!(
                            "Integer {i} out of range for {}",
                            stringify!($t)
                        ))
                    })
                }
            }
            impl IntoSchemeVal for $t {
                fn into_scheme_val(self) -> SchemeValue {
                    SchemeValue::Int(self as i64)
                }

                #[inline]
                fn into_vm_val(self, vm: &mut VM) -> SchemeResult<Value> {
                    (self as i64).into_vm_val(vm)
                }
            }
        )*
    };
}
impl_int_conv!(i8, i16, i32, isize, u8, u16, u32, usize);

impl FromSchemeVal for u64 {
    fn from_scheme_val(val: &SchemeValue) -> SchemeResult<Self> {
        match val {
            SchemeValue::Int(i) if *i >= 0 => Ok(*i as u64),
            _ => Err(SchemeError::ffi(format!(
                "Expected non-negative u64, got {val}"
            ))),
        }
    }

    #[inline]
    fn from_vm_val(vm: &mut VM, val: Value) -> SchemeResult<Self> {
        match vm.heap.int_value(val) {
            Some(i) if i >= 0 => Ok(i as u64),
            _ => Err(SchemeError::ffi(format!(
                "Expected non-negative u64, got {}",
                vm.format_value(val, true)
            ))),
        }
    }
}
impl IntoSchemeVal for u64 {
    fn into_scheme_val(self) -> SchemeValue {
        if let Ok(i) = i64::try_from(self) {
            SchemeValue::Int(i)
        } else {
            SchemeValue::BigInt(BigInt::from_u64(self))
        }
    }

    #[inline]
    fn into_vm_val(self, vm: &mut VM) -> SchemeResult<Value> {
        if let Ok(i) = i64::try_from(self) {
            i.into_vm_val(vm)
        } else {
            let big = BigInt::from_u64(self);
            vm.alloc_heap_object(HeapObject::BigInt(Box::new(big)))
        }
    }
}

impl FromSchemeVal for f64 {
    fn from_scheme_val(val: &SchemeValue) -> SchemeResult<Self> {
        val.as_f64()
            .ok_or_else(|| SchemeError::ffi(format!("Expected f64, got {val}")))
    }

    #[inline]
    fn from_vm_val(vm: &mut VM, val: Value) -> SchemeResult<Self> {
        vm.heap.double_value(val).ok_or_else(|| {
            SchemeError::ffi(format!("Expected f64, got {}", vm.format_value(val, true)))
        })
    }
}
impl IntoSchemeVal for f64 {
    fn into_scheme_val(self) -> SchemeValue {
        SchemeValue::Float(self)
    }

    #[inline]
    fn into_vm_val(self, _: &mut VM) -> SchemeResult<Value> {
        Ok(Value::from_float(self))
    }
}

impl FromSchemeVal for f32 {
    fn from_scheme_val(val: &SchemeValue) -> SchemeResult<Self> {
        Ok(f64::from_scheme_val(val)? as f32)
    }

    #[inline]
    fn from_vm_val(vm: &mut VM, val: Value) -> SchemeResult<Self> {
        Ok(f64::from_vm_val(vm, val)? as f32)
    }
}
impl IntoSchemeVal for f32 {
    fn into_scheme_val(self) -> SchemeValue {
        SchemeValue::Float(self as f64)
    }

    #[inline]
    fn into_vm_val(self, _: &mut VM) -> SchemeResult<Value> {
        Ok(Value::from_float(self as f64))
    }
}

impl FromSchemeVal for char {
    fn from_scheme_val(val: &SchemeValue) -> SchemeResult<Self> {
        match val {
            SchemeValue::Char(c) => Ok(*c),
            _ => Err(SchemeError::ffi(format!("Expected char, got {val}"))),
        }
    }

    #[inline]
    fn from_vm_val(vm: &mut VM, val: Value) -> SchemeResult<Self> {
        val.as_char().ok_or_else(|| {
            SchemeError::ffi(format!("Expected char, got {}", vm.format_value(val, true)))
        })
    }
}
impl IntoSchemeVal for char {
    fn into_scheme_val(self) -> SchemeValue {
        SchemeValue::Char(self)
    }

    #[inline]
    fn into_vm_val(self, _: &mut VM) -> SchemeResult<Value> {
        Ok(Value::from_char(self))
    }
}

impl FromSchemeVal for String {
    fn from_scheme_val(val: &SchemeValue) -> SchemeResult<Self> {
        match val {
            SchemeValue::String(s) => Ok(s.clone()),
            _ => Err(SchemeError::ffi(format!("Expected String, got {val}"))),
        }
    }

    #[inline]
    fn from_vm_val(vm: &mut VM, val: Value) -> SchemeResult<Self> {
        vm.heap.as_string(val).map(str::to_string).ok_or_else(|| {
            SchemeError::ffi(format!(
                "Expected String, got {}",
                vm.format_value(val, true)
            ))
        })
    }
}
impl IntoSchemeVal for String {
    fn into_scheme_val(self) -> SchemeValue {
        SchemeValue::String(self)
    }

    #[inline]
    fn into_vm_val(self, vm: &mut VM) -> SchemeResult<Value> {
        vm.alloc_heap_object(HeapObject::String(self))
    }
}
impl IntoSchemeVal for &str {
    fn into_scheme_val(self) -> SchemeValue {
        SchemeValue::String(self.to_string())
    }

    #[inline]
    fn into_vm_val(self, vm: &mut VM) -> SchemeResult<Value> {
        vm.alloc_heap_object(HeapObject::String(self.to_string()))
    }
}

impl FromSchemeVal for BigInt {
    fn from_scheme_val(val: &SchemeValue) -> SchemeResult<Self> {
        match val {
            SchemeValue::Int(i) => Ok(BigInt::from_i64(*i)),
            SchemeValue::BigInt(b) => Ok(b.clone()),
            _ => Err(SchemeError::ffi(format!("Expected BigInt, got {val}"))),
        }
    }
}
impl IntoSchemeVal for BigInt {
    fn into_scheme_val(self) -> SchemeValue {
        if let Some(i) = self.to_i64() {
            SchemeValue::Int(i)
        } else {
            SchemeValue::BigInt(self)
        }
    }
}

impl FromSchemeVal for Rational {
    fn from_scheme_val(val: &SchemeValue) -> SchemeResult<Self> {
        match val {
            SchemeValue::Int(i) => Ok(Rational::from_i64(*i)),
            SchemeValue::BigInt(b) => Ok(Rational::from_bigint(b.clone())),
            SchemeValue::Rational(r) => Ok(r.clone()),
            _ => Err(SchemeError::ffi(format!("Expected Rational, got {val}"))),
        }
    }
}
impl IntoSchemeVal for Rational {
    fn into_scheme_val(self) -> SchemeValue {
        SchemeValue::Rational(self)
    }
}

impl FromSchemeVal for SchemeFunction {
    fn from_scheme_val(val: &SchemeValue) -> SchemeResult<Self> {
        match val {
            SchemeValue::Function(f) => Ok(f.clone()),
            _ => Err(SchemeError::ffi(format!(
                "Expected SchemeFunction, got {val}"
            ))),
        }
    }
}
impl IntoSchemeVal for SchemeFunction {
    fn into_scheme_val(self) -> SchemeValue {
        SchemeValue::Function(self)
    }
}

impl FromSchemeVal for UserDataBox {
    fn from_scheme_val(val: &SchemeValue) -> SchemeResult<Self> {
        match val {
            SchemeValue::Custom(b) => Ok(b.clone()),
            _ => Err(SchemeError::ffi(format!(
                "Expected custom UserData, got {val}"
            ))),
        }
    }

    #[inline]
    fn from_vm_val(vm: &mut VM, val: Value) -> SchemeResult<Self> {
        vm.heap.as_custom(val).cloned().ok_or_else(|| {
            SchemeError::ffi(format!(
                "Expected custom UserData, got {}",
                vm.format_value(val, true)
            ))
        })
    }
}
impl IntoSchemeVal for UserDataBox {
    fn into_scheme_val(self) -> SchemeValue {
        SchemeValue::Custom(self)
    }

    #[inline]
    fn into_vm_val(self, vm: &mut VM) -> SchemeResult<Value> {
        vm.alloc_heap_object(HeapObject::CustomObject(self))
    }
}

impl<T: FromSchemeVal> FromSchemeVal for Vec<T> {
    fn from_scheme_val(val: &SchemeValue) -> SchemeResult<Self> {
        match val {
            SchemeValue::Nil => Ok(Vec::new()),
            SchemeValue::List(items) | SchemeValue::Vector(items) => {
                items.iter().map(T::from_scheme_val).collect()
            }
            _ => Err(SchemeError::ffi(format!(
                "Expected list or vector, got {val}"
            ))),
        }
    }

    fn from_vm_val(vm: &mut VM, val: Value) -> SchemeResult<Self> {
        if val.is_nil() {
            return Ok(Vec::new());
        }
        if val.is_pair() {
            let mut raw = Vec::new();
            let mut cur = val;
            while cur.is_pair() {
                raw.push(vm.heap.pair_car(cur));
                cur = vm.heap.pair_cdr(cur);
            }
            if !cur.is_nil() {
                return Err(SchemeError::ffi(format!(
                    "Expected proper list or vector, got {}",
                    vm.format_value(val, true)
                )));
            }
            return raw.into_iter().map(|v| T::from_vm_val(vm, v)).collect();
        }
        if let Some(elems) = vm.heap.as_vector(val).cloned() {
            return elems.into_iter().map(|v| T::from_vm_val(vm, v)).collect();
        }
        Err(SchemeError::ffi(format!(
            "Expected list or vector, got {}",
            vm.format_value(val, true)
        )))
    }
}
impl<T: IntoSchemeVal> IntoSchemeVal for Vec<T> {
    fn into_scheme_val(self) -> SchemeValue {
        SchemeValue::List(
            self.into_iter()
                .map(IntoSchemeVal::into_scheme_val)
                .collect(),
        )
    }

    fn into_vm_val(self, vm: &mut VM) -> SchemeResult<Value> {
        vm.heap.disable_gc();
        let res = (|| {
            let mut raw = Vec::with_capacity(self.len());
            for item in self {
                raw.push(item.into_vm_val(vm)?);
            }
            vm.heap.make_list(&raw)
        })();
        vm.heap.enable_gc();
        res
    }
}

impl<V: FromSchemeVal> FromSchemeVal for HashMap<String, V> {
    fn from_scheme_val(val: &SchemeValue) -> SchemeResult<Self> {
        let SchemeValue::HashMap(map) = val else {
            return Err(SchemeError::ffi(format!("Expected hash-map, got {val}")));
        };
        let mut out = HashMap::with_capacity(map.len());
        for (k, v) in map {
            let key_str = match k {
                SchemeValue::String(s) | SchemeValue::Symbol(s) => s.clone(),
                _ => {
                    return Err(SchemeError::ffi(format!(
                        "Expected string or symbol key, got {k}"
                    )));
                }
            };
            out.insert(key_str, V::from_scheme_val(v)?);
        }
        Ok(out)
    }
}
impl<V: IntoSchemeVal> IntoSchemeVal for HashMap<String, V> {
    #[allow(clippy::mutable_key_type)]
    fn into_scheme_val(self) -> SchemeValue {
        let map = self
            .into_iter()
            .map(|(k, v)| (SchemeValue::String(k), v.into_scheme_val()))
            .collect();
        SchemeValue::HashMap(map)
    }
}

impl<T: FromSchemeVal> FromSchemeVal for Option<T> {
    fn from_scheme_val(val: &SchemeValue) -> SchemeResult<Self> {
        match val {
            SchemeValue::Bool(false) | SchemeValue::Nil => Ok(None),
            other => Ok(Some(T::from_scheme_val(other)?)),
        }
    }

    #[inline]
    fn from_vm_val(vm: &mut VM, val: Value) -> SchemeResult<Self> {
        if val == Value::FALSE || val.is_nil() {
            Ok(None)
        } else {
            Ok(Some(T::from_vm_val(vm, val)?))
        }
    }
}
impl<T: IntoSchemeVal> IntoSchemeVal for Option<T> {
    fn into_scheme_val(self) -> SchemeValue {
        match self {
            Some(v) => v.into_scheme_val(),
            None => SchemeValue::Bool(false),
        }
    }

    #[inline]
    fn into_vm_val(self, vm: &mut VM) -> SchemeResult<Value> {
        match self {
            Some(v) => v.into_vm_val(vm),
            None => Ok(Value::FALSE),
        }
    }
}

// ============================================================================
// Internal VM Value <-> SchemeValue Bridge
// ============================================================================

impl VM {
    pub fn export_value(&mut self, value: Value) -> SchemeValue {
        self.export_value_depth(value, 0)
    }

    fn export_value_depth(&mut self, value: Value, depth: usize) -> SchemeValue {
        if depth >= 128 {
            return SchemeValue::Opaque("...".to_string());
        }
        if value.is_nil() {
            return SchemeValue::Nil;
        }
        if value.is_void() {
            return SchemeValue::Void;
        }
        if value.is_eof() {
            return SchemeValue::Eof;
        }
        if let Some(b) = value.as_bool() {
            return SchemeValue::Bool(b);
        }
        if let Some(i) = self.heap.int_value(value) {
            return SchemeValue::Int(i);
        }
        if let Some(b) = self.heap.as_bigint(value).cloned() {
            return SchemeValue::BigInt(b);
        }
        if let Some(r) = self.heap.as_rational(value).cloned() {
            return SchemeValue::Rational(r);
        }
        if let Some(f) = value.as_float() {
            return SchemeValue::Float(f);
        }
        if let Some(c) = value.as_char() {
            return SchemeValue::Char(c);
        }
        if let Some(id) = value.as_symbol_id() {
            return SchemeValue::Symbol(self.interner.name(id).to_string());
        }
        if let Some(s) = self.heap.as_string(value) {
            return SchemeValue::String(s.to_string());
        }
        if value.is_pair() {
            let mut elems = Vec::new();
            let mut cur = value;
            let mut count = 0;
            while cur.is_pair() && count < 100_000 {
                let car = self.heap.pair_car(cur);
                let cdr = self.heap.pair_cdr(cur);
                elems.push(self.export_value_depth(car, depth + 1));
                cur = cdr;
                count += 1;
            }
            if cur.is_nil() {
                return SchemeValue::List(elems);
            }
            let tail = self.export_value_depth(cur, depth + 1);
            return SchemeValue::DottedList(elems, Box::new(tail));
        }
        if let Some(vec) = self.heap.as_vector(value).cloned() {
            return SchemeValue::Vector(
                vec.into_iter()
                    .map(|e| self.export_value_depth(e, depth + 1))
                    .collect(),
            );
        }
        if let Some(bv) = self.heap.as_bytevector(value).cloned() {
            return SchemeValue::Bytevector(bv);
        }
        if let Some(hm) = self.heap.as_hash_map(value).map(|h| h.entries.clone()) {
            #[allow(clippy::mutable_key_type)]
            let mut dict = HashMap::with_capacity(hm.len());
            for (_, (k, v)) in hm {
                let ek = self.export_value_depth(k, depth + 1);
                let ev = self.export_value_depth(v, depth + 1);
                dict.insert(ek, ev);
            }
            return SchemeValue::HashMap(dict);
        }
        if let Some((st_val, fields)) = self
            .heap
            .as_struct_instance(value)
            .map(|inst| (inst.struct_type, inst.fields.clone()))
            && let Some(st_name) = self.heap.as_struct_type(st_val).map(|st| st.name.clone())
        {
            let exported_fields = fields
                .into_iter()
                .map(|f| self.export_value_depth(f, depth + 1))
                .collect();
            return SchemeValue::Struct {
                name: st_name,
                fields: exported_fields,
            };
        }
        if let Some((name, doc, span)) = self.heap.as_closure(value).map(|cl| {
            (
                cl.prototype.name.clone(),
                cl.prototype.docstring.clone(),
                cl.prototype.definition_span.clone(),
            )
        }) {
            return self.export_callable(value, name, doc, span);
        }
        if let Some((name, doc)) = self
            .heap
            .as_native_function(value)
            .map(|nf| (nf.name.clone(), nf.docstring.clone()))
        {
            return self.export_callable(value, name, doc, None);
        }
        if self.heap.as_parameter(value).is_some() {
            return self.export_callable(value, "<parameter>".to_string(), None, None);
        }
        if let Some(custom) = self.heap.as_custom(value).cloned() {
            return SchemeValue::Custom(custom);
        }
        SchemeValue::Opaque(self.format_value(value, true))
    }

    fn export_callable(
        &mut self,
        value: Value,
        name: String,
        docstring: Option<String>,
        source_span: Option<SourceSpan>,
    ) -> SchemeValue {
        let root_id = self.heap.retain_host_root(value);
        let released = Arc::clone(&self.heap.released_host_roots);
        SchemeValue::Function(SchemeFunction::new(
            root_id,
            released,
            name,
            docstring,
            source_span,
        ))
    }

    pub fn import_value(&mut self, value: &SchemeValue) -> SchemeResult<Value> {
        self.heap.disable_gc();
        let res = self.import_value_inner(value);
        self.heap.enable_gc();
        res
    }

    fn import_value_inner(&mut self, value: &SchemeValue) -> SchemeResult<Value> {
        match value {
            SchemeValue::Nil => Ok(Value::NIL),
            SchemeValue::Void => Ok(Value::VOID),
            SchemeValue::Eof => Ok(Value::EOF),
            SchemeValue::Bool(b) => Ok(Value::from_bool(*b)),
            SchemeValue::Int(i) => self.heap.make_int(*i),
            SchemeValue::BigInt(b) => self.heap.make_bigint(b.clone()),
            SchemeValue::Rational(r) => self.heap.make_rational(r.clone()),
            SchemeValue::Float(f) => Ok(Value::from_float(*f)),
            SchemeValue::Char(c) => Ok(Value::from_char(*c)),
            SchemeValue::Symbol(s) => Ok(self.interner.symbol_value(s)),
            SchemeValue::String(s) => self.heap.make_string(s.clone()),
            SchemeValue::List(items) => {
                let mut vals = Vec::with_capacity(items.len());
                for item in items {
                    vals.push(self.import_value_inner(item)?);
                }
                self.heap.make_list(&vals)
            }
            SchemeValue::DottedList(head, tail) => {
                let mut cur = self.import_value_inner(tail)?;
                for item in head.iter().rev() {
                    let v = self.import_value_inner(item)?;
                    cur = self.heap.make_pair(v, cur)?;
                }
                Ok(cur)
            }
            SchemeValue::Vector(items) => {
                let mut vals = Vec::with_capacity(items.len());
                for item in items {
                    vals.push(self.import_value_inner(item)?);
                }
                self.heap.make_vector(vals)
            }
            SchemeValue::Bytevector(bytes) => self.heap.make_bytevector(bytes.clone()),
            SchemeValue::HashMap(dict) => {
                let mut entries = HashMap::with_capacity(dict.len());
                for (k, v) in dict {
                    let kv = self.import_value_inner(k)?;
                    let vv = self.import_value_inner(v)?;
                    entries.insert(self.heap.hash_key(kv), (kv, vv));
                }
                self.heap
                    .allocate(HeapObject::HashMap(Box::new(HashMapObject { entries })))
            }
            SchemeValue::Function(func) => {
                if !func.same_heap(&self.heap.released_host_roots) {
                    return Err(SchemeError::ffi(format!(
                        "Cannot import SchemeFunction '{}' into a different engine",
                        func.name()
                    )));
                }
                self.heap.host_root_value(func.root_id()).ok_or_else(|| {
                    SchemeError::ffi(format!(
                        "Cannot import SchemeFunction '{}': GC root was released",
                        func.name()
                    ))
                })
            }
            SchemeValue::Custom(bx) => self.heap.allocate(HeapObject::CustomObject(bx.clone())),
            SchemeValue::Struct { .. } | SchemeValue::Procedure(_) | SchemeValue::Opaque(_) => {
                Err(SchemeError::ffi(format!(
                    "Cannot import opaque/procedure SchemeValue '{value}' directly into VM"
                )))
            }
        }
    }
}
