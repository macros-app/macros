use std::any::Any;
use std::collections::HashMap;
use std::fs::File;
use std::sync::Arc;

use crate::bytecode::Prototype;
use crate::frontend::SchemeResult;
use crate::runtime::VM;

use super::bigint::BigInt;
use super::rational::Rational;
use super::value::Value;

/// Trait implemented by custom Rust types exposed to Scheme scripts (Steel's `CustomType` / Alloy's `AlloyUserData`).
pub trait UserData: Any + Send + Sync + 'static {
    fn type_name() -> &'static str
    where
        Self: Sized;

    fn scheme_type_name(&self) -> &'static str;

    fn scheme_display(&self) -> String {
        format!("#<{}>", self.scheme_type_name())
    }
}

struct UserDataVTable {
    type_name_fn: fn() -> &'static str,
    display_fn: fn(&(dyn Any + Send + Sync)) -> String,
}

/// Type-erased, `Send + Sync + Clone` box for a custom Rust object stored in `SchemeValue` and the VM heap.
/// Compact 24-byte layout (`Arc<dyn Any>` + static vtable reference) to keep `HeapObject` <= 32 bytes.
#[derive(Clone)]
pub struct UserDataBox {
    inner: Arc<dyn Any + Send + Sync>,
    vtable: &'static UserDataVTable,
}

impl UserDataBox {
    fn vtable_for<T: UserData>() -> &'static UserDataVTable {
        fn name_of<T: UserData>() -> &'static str {
            T::type_name()
        }
        fn render<T: UserData>(any: &(dyn Any + Send + Sync)) -> String {
            any.downcast_ref::<T>()
                .map(UserData::scheme_display)
                .unwrap_or_else(|| format!("#<{}>", T::type_name()))
        }
        trait HasVTable {
            const VTABLE: UserDataVTable;
        }
        impl<U: UserData> HasVTable for U {
            const VTABLE: UserDataVTable = UserDataVTable {
                type_name_fn: name_of::<U>,
                display_fn: render::<U>,
            };
        }
        &<T as HasVTable>::VTABLE
    }

    pub fn new<T: UserData>(value: T) -> Self {
        Self {
            inner: Arc::new(value),
            vtable: Self::vtable_for::<T>(),
        }
    }

    pub fn from_arc<T: UserData>(arc: Arc<T>) -> Self {
        Self {
            inner: arc,
            vtable: Self::vtable_for::<T>(),
        }
    }

    pub fn type_name(&self) -> &'static str {
        (self.vtable.type_name_fn)()
    }

    pub fn display_string(&self) -> String {
        (self.vtable.display_fn)(self.inner.as_ref())
    }

    pub fn downcast_ref<T: UserData>(&self) -> Option<&T> {
        self.inner.downcast_ref::<T>()
    }

    pub fn is<T: UserData>(&self) -> bool {
        self.inner.is::<T>()
    }

    pub fn ptr_id(&self) -> usize {
        Arc::as_ptr(&self.inner) as *const () as usize
    }
}

impl PartialEq for UserDataBox {
    fn eq(&self, other: &Self) -> bool {
        self.ptr_id() == other.ptr_id()
    }
}

impl Eq for UserDataBox {}

impl std::hash::Hash for UserDataBox {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.ptr_id().hash(state);
    }
}

impl std::fmt::Debug for UserDataBox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.display_string())
    }
}

/// Arity specification for native Scheme primitives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeArity {
    Exact(usize),
    AtLeast(usize),
    Range(usize, usize),
}

impl NativeArity {
    pub fn matches(self, count: usize) -> bool {
        match self {
            Self::Exact(n) => count == n,
            Self::AtLeast(min) => count >= min,
            Self::Range(min, max) => count >= min && count <= max,
        }
    }

    pub fn description(self) -> String {
        match self {
            Self::Exact(n) => n.to_string(),
            Self::AtLeast(min) => format!("at least {min}"),
            Self::Range(min, max) => format!("{min}..{max}"),
        }
    }
}

/// Control primitives handled directly by the VM dispatcher (for stack/continuation manipulation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlPrimitiveKind {
    None,
    Apply,
    CallCC,
    CallWithPrompt,
    ShiftToPrompt,
    RaiseContinuable,
    CallWithValues,
}

pub type NativeFn = Arc<dyn Fn(&mut VM, &[Value]) -> SchemeResult<Value> + Send + Sync>;

pub struct NativeFunctionObject {
    pub name: String,
    pub arity: NativeArity,
    pub docstring: Option<String>,
    pub control_kind: ControlPrimitiveKind,
    pub func: NativeFn,
}

pub struct ClosureObject {
    pub prototype: Arc<Prototype>,
    pub captures: Option<Arc<[Value]>>,
}

pub struct StructTypeObject {
    pub type_id: u64,
    pub name: String,
    pub field_names: Vec<String>,
    pub is_transparent: bool,
    pub is_mutable: bool,
}

pub struct StructInstanceObject {
    pub struct_type: Value,
    pub type_id: u64,
    pub fields: Vec<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Winder {
    pub id: u64,
    pub before: Value,
    pub after: Value,
}

#[derive(Debug, Clone)]
pub struct CallFrameSnapshot {
    pub closure: Value,
    pub ip: usize,
    pub base_slot: usize,
    pub prompt_tag: Option<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContinuationKind {
    Full,
    Delimited { prompt_tag: Value },
}

pub struct ContinuationObject {
    pub kind: ContinuationKind,
    pub stack: Vec<Value>,
    pub frames: Vec<CallFrameSnapshot>,
    pub winders: Vec<Winder>,
    pub handlers: Vec<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortDirection {
    Input,
    Output,
}

pub enum PortBacking {
    StringInput {
        buf: String,
        byte_offset: usize,
    },
    StringOutput(String),
    BytevectorInput {
        bytes: Vec<u8>,
        pos: usize,
    },
    BytevectorOutput(Vec<u8>),
    FileInput {
        file: File,
        path: String,
        buf: Vec<u8>,
        pos: usize,
    },
    FileOutput {
        file: File,
        path: String,
    },
    StandardInput,
    StandardOutput,
    StandardError,
}

pub struct PortObject {
    pub direction: PortDirection,
    pub backing: PortBacking,
    pub is_binary: bool,
    pub is_closed: bool,
}

impl PortObject {
    pub fn close(&mut self) {
        if !self.is_closed {
            // Dropping File closes the OS descriptor; replace with empty backing if file.
            match &mut self.backing {
                PortBacking::FileInput { .. } => {
                    self.backing = PortBacking::BytevectorInput {
                        bytes: Vec::new(),
                        pos: 0,
                    };
                }
                PortBacking::FileOutput { .. } => {
                    self.backing = PortBacking::BytevectorOutput(Vec::new());
                }
                _ => {}
            }
            self.is_closed = true;
        }
    }
}

pub struct PromptTagObject {
    pub name: String,
}

pub struct ModuleObject {
    pub name: String,
    pub exports: HashMap<u32, Value>,
}

pub struct PromiseObject {
    pub thunk: Value,
    pub forced_value: Option<Value>,
}

pub struct ParameterObject {
    pub value: Value,
    pub converter: Option<Value>,
}

/// Structural hash key for Scheme `hash` maps (`equal?`-consistent across strings, numbers, symbols, booleans).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HashMapKey {
    RawBits(u64),
    String(String),
    Int(i64),
    BigInt(BigInt),
    Rational(Rational),
    FloatBits(u64),
}

/// Zero-allocation borrowed lookup key matching `HashMapKey`'s `Eq` and `Hash` exactly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HashMapKeyRef<'a> {
    RawBits(u64),
    String(&'a str),
    Int(i64),
    BigInt(&'a BigInt),
    Rational(&'a Rational),
    FloatBits(u64),
}

pub trait HashKeyBorrow {
    fn as_key_ref(&self) -> HashMapKeyRef<'_>;
}

impl HashKeyBorrow for HashMapKey {
    #[inline]
    fn as_key_ref(&self) -> HashMapKeyRef<'_> {
        match self {
            Self::RawBits(b) => HashMapKeyRef::RawBits(*b),
            Self::String(s) => HashMapKeyRef::String(s.as_str()),
            Self::Int(i) => HashMapKeyRef::Int(*i),
            Self::BigInt(b) => HashMapKeyRef::BigInt(b),
            Self::Rational(r) => HashMapKeyRef::Rational(r),
            Self::FloatBits(f) => HashMapKeyRef::FloatBits(*f),
        }
    }
}

impl HashKeyBorrow for HashMapKeyRef<'_> {
    #[inline]
    fn as_key_ref(&self) -> HashMapKeyRef<'_> {
        *self
    }
}

impl std::hash::Hash for HashMapKey {
    #[inline]
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.as_key_ref().hash(state);
    }
}

impl<'a> std::borrow::Borrow<dyn HashKeyBorrow + 'a> for HashMapKey {
    #[inline]
    fn borrow(&self) -> &(dyn HashKeyBorrow + 'a) {
        self
    }
}

impl PartialEq for dyn HashKeyBorrow + '_ {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_key_ref() == other.as_key_ref()
    }
}

impl Eq for dyn HashKeyBorrow + '_ {}

impl std::hash::Hash for dyn HashKeyBorrow + '_ {
    #[inline]
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.as_key_ref().hash(state);
    }
}

pub struct HashMapObject {
    pub entries: HashMap<HashMapKey, (Value, Value)>,
}

impl HashMapObject {
    #[inline]
    pub fn get_by_ref(&self, key: HashMapKeyRef<'_>) -> Option<&(Value, Value)> {
        self.entries.get(&key as &dyn HashKeyBorrow)
    }

    #[inline]
    pub fn contains_by_ref(&self, key: HashMapKeyRef<'_>) -> bool {
        self.entries.contains_key(&key as &dyn HashKeyBorrow)
    }

    #[inline]
    pub fn remove_by_ref(&mut self, key: HashMapKeyRef<'_>) -> Option<(Value, Value)> {
        self.entries.remove(&key as &dyn HashKeyBorrow)
    }
}

/// General GC-managed heap object (Pair and Box live in dedicated flat unboxed pools in `Heap`).
/// Large/rare variants are boxed so `size_of::<HeapObject>() <= 32` bytes for dense GC heap slots.
pub enum HeapObject {
    String(String),
    Vector(Vec<Value>),
    Bytevector(Vec<u8>),
    HashMap(Box<HashMapObject>),
    BoxedInt(i64),
    Closure(ClosureObject),
    NativeFunction(Box<NativeFunctionObject>),
    StructType(Box<StructTypeObject>),
    StructInstance(Box<StructInstanceObject>),
    Continuation(Box<ContinuationObject>),
    Port(Box<PortObject>),
    CustomObject(UserDataBox),
    PromptTag(PromptTagObject),
    Module(Box<ModuleObject>),
    Promise(PromiseObject),
    BigInt(Box<BigInt>),
    Rational(Box<Rational>),
    MultiValues(Vec<Value>),
    Parameter(ParameterObject),
}

impl HeapObject {
    pub fn kind(&self) -> super::value::HeapObjectKind {
        use super::value::HeapObjectKind;
        match self {
            Self::String(_) => HeapObjectKind::String,
            Self::Vector(_) => HeapObjectKind::Vector,
            Self::Bytevector(_) => HeapObjectKind::Bytevector,
            Self::HashMap(_) => HeapObjectKind::HashMap,
            Self::BoxedInt(_) => HeapObjectKind::BoxedInt,
            Self::Closure(_) => HeapObjectKind::Closure,
            Self::NativeFunction(_) => HeapObjectKind::NativeFunction,
            Self::StructType(_) => HeapObjectKind::StructType,
            Self::StructInstance(_) => HeapObjectKind::StructInstance,
            Self::Continuation(_) => HeapObjectKind::Continuation,
            Self::Port(_) => HeapObjectKind::Port,
            Self::CustomObject(_) => HeapObjectKind::CustomObject,
            Self::PromptTag(_) => HeapObjectKind::PromptTag,
            Self::Module(_) => HeapObjectKind::Module,
            Self::Promise(_) => HeapObjectKind::Promise,
            Self::BigInt(_) => HeapObjectKind::BigInt,
            Self::Rational(_) => HeapObjectKind::Rational,
            Self::MultiValues(_) => HeapObjectKind::MultiValues,
            Self::Parameter(_) => HeapObjectKind::Parameter,
        }
    }

    pub fn estimated_bytes(&self) -> usize {
        match self {
            Self::String(s) => 32 + s.len(),
            Self::Vector(v) => 32 + v.len() * 8,
            Self::Bytevector(b) => 32 + b.len(),
            Self::HashMap(hm) => 64 + hm.entries.len() * 48,
            Self::BoxedInt(_) => 24,
            Self::Closure(c) => 48 + c.captures.as_ref().map_or(0, |caps| caps.len() * 8),
            Self::NativeFunction(_) => 64,
            Self::StructType(st) => 64 + st.field_names.len() * 24,
            Self::StructInstance(si) => 40 + si.fields.len() * 8,
            Self::Continuation(c) => {
                96 + c.stack.len() * 8
                    + c.frames.len() * 32
                    + c.winders.len() * 24
                    + c.handlers.len() * 8
            }
            Self::Port(_) => 96,
            Self::CustomObject(_) => 64,
            Self::PromptTag(p) => 32 + p.name.len(),
            Self::Module(m) => 64 + m.exports.len() * 16,
            Self::Promise(_) => 32,
            Self::BigInt(b) => 32 + b.limb_count() * 4,
            Self::Rational(r) => 48 + (r.numerator.limb_count() + r.denominator.limb_count()) * 4,
            Self::MultiValues(vs) => 32 + vs.len() * 8,
            Self::Parameter(_) => 32,
        }
    }
}
