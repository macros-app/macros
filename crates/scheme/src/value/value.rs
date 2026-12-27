/// Identifies the runtime type of a heap-allocated Scheme object.
/// Stored directly in bits 32..39 of a NaN-boxed `Value` handle for O(1) type checks
/// without dereferencing the GC heap.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HeapObjectKind {
    Pair = 1,
    String = 2,
    Vector = 3,
    Bytevector = 4,
    HashMap = 5,
    Box = 6,
    BoxedInt = 7,
    Closure = 8,
    NativeFunction = 9,
    StructType = 10,
    StructInstance = 11,
    Continuation = 12,
    Port = 13,
    CustomObject = 14,
    PromptTag = 15,
    Module = 16,
    Promise = 17,
    BigInt = 18,
    Rational = 19,
    MultiValues = 20,
    Parameter = 21,
}

impl HeapObjectKind {
    #[inline(always)]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            1 => Some(Self::Pair),
            2 => Some(Self::String),
            3 => Some(Self::Vector),
            4 => Some(Self::Bytevector),
            5 => Some(Self::HashMap),
            6 => Some(Self::Box),
            7 => Some(Self::BoxedInt),
            8 => Some(Self::Closure),
            9 => Some(Self::NativeFunction),
            10 => Some(Self::StructType),
            11 => Some(Self::StructInstance),
            12 => Some(Self::Continuation),
            13 => Some(Self::Port),
            14 => Some(Self::CustomObject),
            15 => Some(Self::PromptTag),
            16 => Some(Self::Module),
            17 => Some(Self::Promise),
            18 => Some(Self::BigInt),
            19 => Some(Self::Rational),
            20 => Some(Self::MultiValues),
            21 => Some(Self::Parameter),
            _ => None,
        }
    }
}

/// A 64-bit NaN-boxed Scheme runtime value.
///
/// Layout (IEEE-754 binary64):
/// - Any bit pattern where `(bits & 0xFFF8_0000_0000_0000) != 0xFFF8_0000_0000_0000`
///   is an unboxed IEEE-754 `f64` (all NaNs are canonicalized to positive qNaN `0x7FF8_0000_0000_0000`).
/// - Tagged values occupy the negative quiet-NaN space (`0xFFF9..0xFFFD` in top 16 bits):
///   - `0xFFF9`: Immediate singletons (`nil`, `void`, `#f`, `#t`, `eof`, `undefined`)
///   - `0xFFFA`: Signed 48-bit fixnum integer (`-2^47 .. 2^47 - 1`)
///   - `0xFFFB`: Unicode scalar character (`u32` code point)
///   - `0xFFFC`: Interned symbol (`u32` ID)
///   - `0xFFFD`: GC heap handle (`bits 39..32 = HeapObjectKind`, `bits 31..0 = u32 slot index`)
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Value {
    pub raw_bits: u64,
}

impl Value {
    pub const CANONICAL_NAN_BITS: u64 = 0x7FF8_0000_0000_0000;
    pub const BOXED_PREFIX_MASK: u64 = 0xFFF8_0000_0000_0000;
    pub const TAG_MASK: u64 = 0xFFFF_0000_0000_0000;
    pub const PAYLOAD_48_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;
    pub const PAYLOAD_32_MASK: u64 = 0x0000_0000_FFFF_FFFF;

    pub const TAG_SINGLETON: u64 = 0xFFF9_0000_0000_0000;
    pub const TAG_FIXNUM: u64 = 0xFFFA_0000_0000_0000;
    pub const TAG_CHAR: u64 = 0xFFFB_0000_0000_0000;
    pub const TAG_SYMBOL: u64 = 0xFFFC_0000_0000_0000;
    pub const TAG_HEAP: u64 = 0xFFFD_0000_0000_0000;

    pub const MIN_FIXNUM: i64 = -(1i64 << 47);
    pub const MAX_FIXNUM: i64 = (1i64 << 47) - 1;

    pub const NIL: Self = Self {
        raw_bits: Self::TAG_SINGLETON,
    };
    pub const VOID: Self = Self {
        raw_bits: Self::TAG_SINGLETON | 1,
    };
    pub const FALSE: Self = Self {
        raw_bits: Self::TAG_SINGLETON | 2,
    };
    pub const TRUE: Self = Self {
        raw_bits: Self::TAG_SINGLETON | 3,
    };
    pub const EOF: Self = Self {
        raw_bits: Self::TAG_SINGLETON | 4,
    };
    pub const UNDEFINED: Self = Self {
        raw_bits: Self::TAG_SINGLETON | 5,
    };

    #[inline(always)]
    pub const fn from_raw(raw_bits: u64) -> Self {
        Self { raw_bits }
    }

    #[inline(always)]
    pub const fn from_bool(value: bool) -> Self {
        if value { Self::TRUE } else { Self::FALSE }
    }

    #[inline(always)]
    pub fn from_float(value: f64) -> Self {
        if value.is_nan() {
            Self {
                raw_bits: Self::CANONICAL_NAN_BITS,
            }
        } else {
            Self {
                raw_bits: value.to_bits(),
            }
        }
    }

    #[inline(always)]
    pub const fn from_fixnum(value: i64) -> Option<Self> {
        if value < Self::MIN_FIXNUM || value > Self::MAX_FIXNUM {
            return None;
        }
        Some(Self::from_fixnum_unchecked(value))
    }

    /// Creates a fixnum without bounds checking. Caller must ensure `value` fits in 48-bit signed range.
    #[inline(always)]
    pub const fn from_fixnum_unchecked(value: i64) -> Self {
        Self {
            raw_bits: Self::TAG_FIXNUM | ((value as u64) & Self::PAYLOAD_48_MASK),
        }
    }

    #[inline(always)]
    pub const fn from_char(c: char) -> Self {
        Self {
            raw_bits: Self::TAG_CHAR | (c as u32 as u64),
        }
    }

    #[inline(always)]
    pub const fn from_symbol(id: u32) -> Self {
        Self {
            raw_bits: Self::TAG_SYMBOL | (id as u64),
        }
    }

    #[inline(always)]
    pub const fn heap_handle(kind: HeapObjectKind, index: u32) -> Self {
        Self {
            raw_bits: Self::TAG_HEAP | ((kind as u64) << 32) | (index as u64),
        }
    }

    // --- Fast Predicates ---

    #[inline(always)]
    pub const fn is_float(self) -> bool {
        (self.raw_bits & Self::BOXED_PREFIX_MASK) != Self::BOXED_PREFIX_MASK
    }

    #[inline(always)]
    pub const fn is_fixnum(self) -> bool {
        (self.raw_bits & Self::TAG_MASK) == Self::TAG_FIXNUM
    }

    #[inline(always)]
    pub const fn is_bool(self) -> bool {
        self.raw_bits == Self::FALSE.raw_bits || self.raw_bits == Self::TRUE.raw_bits
    }

    /// In Scheme, only `#f` is falsy; everything else (including `'()`, `0`, `""`) is truthy.
    #[inline(always)]
    pub const fn is_truthy(self) -> bool {
        self.raw_bits != Self::FALSE.raw_bits
    }

    #[inline(always)]
    pub const fn is_nil(self) -> bool {
        self.raw_bits == Self::NIL.raw_bits
    }

    #[inline(always)]
    pub const fn is_void(self) -> bool {
        self.raw_bits == Self::VOID.raw_bits
    }

    #[inline(always)]
    pub const fn is_eof(self) -> bool {
        self.raw_bits == Self::EOF.raw_bits
    }

    #[inline(always)]
    pub const fn is_undefined(self) -> bool {
        self.raw_bits == Self::UNDEFINED.raw_bits
    }

    #[inline(always)]
    pub const fn is_char(self) -> bool {
        (self.raw_bits & Self::TAG_MASK) == Self::TAG_CHAR
    }

    #[inline(always)]
    pub const fn is_symbol(self) -> bool {
        (self.raw_bits & Self::TAG_MASK) == Self::TAG_SYMBOL
    }

    #[inline(always)]
    pub const fn is_heap_object(self) -> bool {
        (self.raw_bits & Self::TAG_MASK) == Self::TAG_HEAP
    }

    #[inline(always)]
    pub const fn is_heap_kind(self, kind: HeapObjectKind) -> bool {
        self.is_heap_object() && self.heap_kind_raw() == (kind as u8)
    }

    #[inline(always)]
    pub const fn is_pair(self) -> bool {
        self.is_heap_kind(HeapObjectKind::Pair)
    }

    #[inline(always)]
    pub const fn is_string(self) -> bool {
        self.is_heap_kind(HeapObjectKind::String)
    }

    #[inline(always)]
    pub const fn is_vector(self) -> bool {
        self.is_heap_kind(HeapObjectKind::Vector)
    }

    #[inline(always)]
    pub const fn is_bytevector(self) -> bool {
        self.is_heap_kind(HeapObjectKind::Bytevector)
    }

    #[inline(always)]
    pub const fn is_hash_map(self) -> bool {
        self.is_heap_kind(HeapObjectKind::HashMap)
    }

    #[inline(always)]
    pub const fn is_box(self) -> bool {
        self.is_heap_kind(HeapObjectKind::Box)
    }

    #[inline(always)]
    pub const fn is_boxed_int(self) -> bool {
        self.is_heap_kind(HeapObjectKind::BoxedInt)
    }

    #[inline(always)]
    pub const fn is_closure(self) -> bool {
        self.is_heap_kind(HeapObjectKind::Closure)
    }

    #[inline(always)]
    pub const fn is_native_function(self) -> bool {
        self.is_heap_kind(HeapObjectKind::NativeFunction)
    }

    #[inline(always)]
    pub const fn is_struct_type(self) -> bool {
        self.is_heap_kind(HeapObjectKind::StructType)
    }

    #[inline(always)]
    pub const fn is_struct_instance(self) -> bool {
        self.is_heap_kind(HeapObjectKind::StructInstance)
    }

    #[inline(always)]
    pub const fn is_continuation(self) -> bool {
        self.is_heap_kind(HeapObjectKind::Continuation)
    }

    #[inline(always)]
    pub const fn is_port(self) -> bool {
        self.is_heap_kind(HeapObjectKind::Port)
    }

    #[inline(always)]
    pub const fn is_custom_object(self) -> bool {
        self.is_heap_kind(HeapObjectKind::CustomObject)
    }

    #[inline(always)]
    pub const fn is_prompt_tag(self) -> bool {
        self.is_heap_kind(HeapObjectKind::PromptTag)
    }

    #[inline(always)]
    pub const fn is_module(self) -> bool {
        self.is_heap_kind(HeapObjectKind::Module)
    }

    #[inline(always)]
    pub const fn is_promise(self) -> bool {
        self.is_heap_kind(HeapObjectKind::Promise)
    }

    #[inline(always)]
    pub const fn is_big_int(self) -> bool {
        self.is_heap_kind(HeapObjectKind::BigInt)
    }

    #[inline(always)]
    pub const fn is_rational_object(self) -> bool {
        self.is_heap_kind(HeapObjectKind::Rational)
    }

    #[inline(always)]
    pub const fn is_multi_values(self) -> bool {
        self.is_heap_kind(HeapObjectKind::MultiValues)
    }

    #[inline(always)]
    pub const fn is_parameter(self) -> bool {
        self.is_heap_kind(HeapObjectKind::Parameter)
    }

    #[inline(always)]
    pub const fn is_exact_integer(self) -> bool {
        self.is_fixnum() || self.is_boxed_int() || self.is_big_int()
    }

    #[inline(always)]
    pub const fn is_exact(self) -> bool {
        self.is_exact_integer() || self.is_rational_object()
    }

    #[inline(always)]
    pub const fn is_number(self) -> bool {
        self.is_exact() || self.is_float()
    }

    #[inline(always)]
    pub const fn is_callable(self) -> bool {
        self.is_closure()
            || self.is_native_function()
            || self.is_continuation()
            || self.is_parameter()
    }

    // --- Unpacking ---

    #[inline(always)]
    pub fn as_float(self) -> Option<f64> {
        if self.is_float() {
            Some(f64::from_bits(self.raw_bits))
        } else {
            None
        }
    }

    #[inline(always)]
    pub const fn as_fixnum(self) -> Option<i64> {
        if self.is_fixnum() {
            Some(((self.raw_bits << 16) as i64) >> 16)
        } else {
            None
        }
    }

    #[inline(always)]
    pub const fn as_bool(self) -> Option<bool> {
        if self.raw_bits == Self::TRUE.raw_bits {
            Some(true)
        } else if self.raw_bits == Self::FALSE.raw_bits {
            Some(false)
        } else {
            None
        }
    }

    #[inline(always)]
    pub fn as_char(self) -> Option<char> {
        if self.is_char() {
            char::from_u32((self.raw_bits & Self::PAYLOAD_32_MASK) as u32)
        } else {
            None
        }
    }

    #[inline(always)]
    pub const fn as_symbol_id(self) -> Option<u32> {
        if self.is_symbol() {
            Some((self.raw_bits & Self::PAYLOAD_32_MASK) as u32)
        } else {
            None
        }
    }

    #[inline(always)]
    pub const fn heap_kind_raw(self) -> u8 {
        ((self.raw_bits >> 32) & 0xFF) as u8
    }

    #[inline(always)]
    pub const fn heap_kind(self) -> Option<HeapObjectKind> {
        if self.is_heap_object() {
            HeapObjectKind::from_u8(self.heap_kind_raw())
        } else {
            None
        }
    }

    #[inline(always)]
    pub const fn heap_index(self) -> u32 {
        (self.raw_bits & Self::PAYLOAD_32_MASK) as u32
    }
}
