use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::frontend::{SchemeError, SchemeResult};

use super::bigint::BigInt;
use super::heap_objects::*;
use super::rational::Rational;
use super::value::{HeapObjectKind, Value};

/// Unboxed 16-byte cons cell stored in `Heap::pair_cells`.
/// `#[repr(C)]` guarantees offset 0 = `car`, offset 8 = `cdr` for the ARM64 Guarded-Value JIT!
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct PairCell {
    pub car: Value,
    pub cdr: Value,
}

/// Snapshot of GC heap usage statistics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeapStatistics {
    pub live_objects: usize,
    pub estimated_bytes: usize,
    pub collections_count: u64,
    pub gc_threshold_bytes: usize,
}

struct HeapSlot {
    object: HeapObject,
    estimated_bytes: u32,
    marked: bool,
}

/// Tracing mark-and-sweep GC heap with unboxed flat `Pair` (16B) & `Box` (8B) pools,
/// 1-bit `u64` bitset sweeping (64 cells/word), memory caps, and thread-safe host GC root release.
pub struct Heap {
    // Unboxed flat Pair pool
    pub pair_cells: Vec<PairCell>,
    pair_alive: Vec<u64>,
    pair_marked: Vec<u64>,
    pair_free_list: Vec<u32>,
    live_pairs: usize,

    // Unboxed flat Box pool
    box_cells: Vec<Value>,
    box_alive: Vec<u64>,
    box_marked: Vec<u64>,
    box_free_list: Vec<u32>,
    live_boxes: usize,

    // General heap objects
    objects: Vec<Option<HeapSlot>>,
    free_list: Vec<u32>,
    live_general_objects: usize,

    // GC accounting & controls
    pub estimated_bytes: usize,
    pub gc_threshold_bytes: usize,
    pub max_heap_bytes: Option<usize>,
    pub collections_count: u64,
    gc_disabled_depth: usize,
    gc_requested: bool,

    // Roots
    temp_roots: Vec<Value>,
    host_roots: HashMap<u64, Value>,
    next_host_root_id: u64,
    pub released_host_roots: Arc<Mutex<Vec<u64>>>,
    mark_stack: Vec<Value>,
}

impl Default for Heap {
    fn default() -> Self {
        Self::new(None)
    }
}

impl Heap {
    pub fn new(max_heap_bytes: Option<usize>) -> Self {
        Self {
            pair_cells: Vec::with_capacity(1024),
            pair_alive: Vec::with_capacity(16),
            pair_marked: Vec::with_capacity(16),
            pair_free_list: Vec::new(),
            live_pairs: 0,

            box_cells: Vec::with_capacity(256),
            box_alive: Vec::with_capacity(4),
            box_marked: Vec::with_capacity(4),
            box_free_list: Vec::new(),
            live_boxes: 0,

            objects: Vec::with_capacity(512),
            free_list: Vec::new(),
            live_general_objects: 0,

            estimated_bytes: 0,
            gc_threshold_bytes: 4 * 1024 * 1024,
            max_heap_bytes,
            collections_count: 0,
            gc_disabled_depth: 0,
            gc_requested: false,

            temp_roots: Vec::new(),
            host_roots: HashMap::new(),
            next_host_root_id: 1,
            released_host_roots: Arc::new(Mutex::new(Vec::new())),
            mark_stack: Vec::with_capacity(256),
        }
    }

    pub fn statistics(&self) -> HeapStatistics {
        HeapStatistics {
            live_objects: self.live_pairs + self.live_boxes + self.live_general_objects,
            estimated_bytes: self.estimated_bytes,
            collections_count: self.collections_count,
            gc_threshold_bytes: self.gc_threshold_bytes,
        }
    }

    #[inline]
    pub fn needs_gc(&self) -> bool {
        self.gc_requested && self.gc_disabled_depth == 0
    }

    pub fn disable_gc(&mut self) {
        self.gc_disabled_depth += 1;
    }

    pub fn enable_gc(&mut self) {
        debug_assert!(self.gc_disabled_depth > 0);
        self.gc_disabled_depth = self.gc_disabled_depth.saturating_sub(1);
    }

    pub fn push_temp_root(&mut self, value: Value) {
        self.temp_roots.push(value);
    }

    pub fn pop_temp_root(&mut self) {
        self.temp_roots.pop();
    }

    pub fn reset_transient_gc_state(&mut self) {
        self.temp_roots.clear();
        self.gc_disabled_depth = 0;
    }

    pub fn retain_host_root(&mut self, value: Value) -> u64 {
        let id = self.next_host_root_id;
        self.next_host_root_id += 1;
        self.host_roots.insert(id, value);
        id
    }

    pub fn host_root_value(&self, id: u64) -> Option<Value> {
        self.host_roots.get(&id).copied()
    }

    pub fn drain_released_host_roots(&mut self) {
        if let Ok(mut list) = self.released_host_roots.lock() {
            for id in list.drain(..) {
                self.host_roots.remove(&id);
            }
        }
    }

    pub fn check_memory_budget(&mut self, additional: usize) -> SchemeResult<()> {
        if let Some(limit) = self.max_heap_bytes
            && self.estimated_bytes.saturating_add(additional) > limit
        {
            return Err(SchemeError::MemoryLimitExceeded {
                limit_bytes: limit,
                requested_bytes: self.estimated_bytes.saturating_add(additional),
            });
        }
        if self.estimated_bytes.saturating_add(additional) >= self.gc_threshold_bytes {
            self.gc_requested = true;
        }
        Ok(())
    }

    // --- Unboxed Pair Pool ---

    #[inline]
    pub fn make_pair(&mut self, car: Value, cdr: Value) -> SchemeResult<Value> {
        self.check_memory_budget(16)?;
        let idx = if let Some(reused) = self.pair_free_list.pop() {
            self.pair_cells[reused as usize] = PairCell { car, cdr };
            reused
        } else {
            let new_idx = self.pair_cells.len() as u32;
            self.pair_cells.push(PairCell { car, cdr });
            let word = (new_idx as usize) >> 6;
            if word >= self.pair_alive.len() {
                self.pair_alive.push(0);
                self.pair_marked.push(0);
            }
            new_idx
        };
        let word = (idx as usize) >> 6;
        let bit = 1u64 << ((idx as usize) & 63);
        self.pair_alive[word] |= bit;
        self.live_pairs += 1;
        self.estimated_bytes += 16;
        Ok(Value::heap_handle(HeapObjectKind::Pair, idx))
    }

    #[inline(always)]
    pub fn pair_car(&self, v: Value) -> Value {
        self.pair_cells[v.heap_index() as usize].car
    }

    #[inline(always)]
    pub fn pair_cdr(&self, v: Value) -> Value {
        self.pair_cells[v.heap_index() as usize].cdr
    }

    #[inline(always)]
    pub fn set_pair_car(&mut self, v: Value, car: Value) {
        self.pair_cells[v.heap_index() as usize].car = car;
    }

    #[inline(always)]
    pub fn set_pair_cdr(&mut self, v: Value, cdr: Value) {
        self.pair_cells[v.heap_index() as usize].cdr = cdr;
    }

    pub fn make_list(&mut self, items: &[Value]) -> SchemeResult<Value> {
        let mut cur = Value::NIL;
        for &item in items.iter().rev() {
            cur = self.make_pair(item, cur)?;
        }
        Ok(cur)
    }

    // --- Unboxed Box Pool ---

    #[inline]
    pub fn make_box(&mut self, value: Value) -> SchemeResult<Value> {
        self.check_memory_budget(8)?;
        let idx = if let Some(reused) = self.box_free_list.pop() {
            self.box_cells[reused as usize] = value;
            reused
        } else {
            let new_idx = self.box_cells.len() as u32;
            self.box_cells.push(value);
            let word = (new_idx as usize) >> 6;
            if word >= self.box_alive.len() {
                self.box_alive.push(0);
                self.box_marked.push(0);
            }
            new_idx
        };
        let word = (idx as usize) >> 6;
        let bit = 1u64 << ((idx as usize) & 63);
        self.box_alive[word] |= bit;
        self.live_boxes += 1;
        self.estimated_bytes += 8;
        Ok(Value::heap_handle(HeapObjectKind::Box, idx))
    }

    #[inline(always)]
    pub fn box_value(&self, v: Value) -> Value {
        self.box_cells[v.heap_index() as usize]
    }

    #[inline(always)]
    pub fn set_box_value(&mut self, v: Value, new_val: Value) {
        self.box_cells[v.heap_index() as usize] = new_val;
    }

    // --- General Heap Object Allocation ---

    pub fn allocate(&mut self, object: HeapObject) -> SchemeResult<Value> {
        let bytes = object.estimated_bytes();
        self.check_memory_budget(bytes)?;
        let kind = object.kind();
        let slot = HeapSlot {
            object,
            estimated_bytes: bytes.min(u32::MAX as usize) as u32,
            marked: false,
        };
        let idx = if let Some(reused) = self.free_list.pop() {
            self.objects[reused as usize] = Some(slot);
            reused
        } else {
            let new_idx = self.objects.len() as u32;
            self.objects.push(Some(slot));
            new_idx
        };
        self.live_general_objects += 1;
        self.estimated_bytes += bytes;
        Ok(Value::heap_handle(kind, idx))
    }

    pub fn adjust_slot_bytes(&mut self, v: Value, new_bytes: usize) -> SchemeResult<()> {
        if !v.is_heap_object() || v.is_pair() || v.is_box() {
            return Ok(());
        }
        let idx = v.heap_index() as usize;
        if let Some(Some(slot)) = self.objects.get_mut(idx) {
            let old = slot.estimated_bytes as usize;
            if new_bytes > old {
                let delta = new_bytes - old;
                if let Some(limit) = self.max_heap_bytes
                    && self.estimated_bytes.saturating_add(delta) > limit
                {
                    return Err(SchemeError::MemoryLimitExceeded {
                        limit_bytes: limit,
                        requested_bytes: self.estimated_bytes.saturating_add(delta),
                    });
                }
                self.estimated_bytes += delta;
            } else {
                self.estimated_bytes = self.estimated_bytes.saturating_sub(old - new_bytes);
            }
            slot.estimated_bytes = new_bytes.min(u32::MAX as usize) as u32;
        }
        Ok(())
    }

    // --- Numeric & Convenience Constructors ---

    #[inline]
    pub fn make_int(&mut self, value: i64) -> SchemeResult<Value> {
        if let Some(fix) = Value::from_fixnum(value) {
            return Ok(fix);
        }
        self.allocate(HeapObject::BoxedInt(value))
    }

    pub fn make_bigint(&mut self, value: BigInt) -> SchemeResult<Value> {
        if let Some(i) = value.to_i64() {
            return self.make_int(i);
        }
        self.allocate(HeapObject::BigInt(Box::new(value)))
    }

    pub fn make_rational(&mut self, r: Rational) -> SchemeResult<Value> {
        if r.is_integer() {
            return self.make_bigint(r.numerator);
        }
        self.allocate(HeapObject::Rational(Box::new(r)))
    }

    pub fn make_rational_parts(&mut self, num: BigInt, den: BigInt) -> SchemeResult<Value> {
        self.make_rational(Rational::new(num, den))
    }

    pub fn make_string(&mut self, s: impl Into<String>) -> SchemeResult<Value> {
        self.allocate(HeapObject::String(s.into()))
    }

    pub fn make_vector(&mut self, items: Vec<Value>) -> SchemeResult<Value> {
        self.allocate(HeapObject::Vector(items))
    }

    pub fn make_bytevector(&mut self, bytes: Vec<u8>) -> SchemeResult<Value> {
        self.allocate(HeapObject::Bytevector(bytes))
    }

    // --- Typed Accessors ---

    #[inline]
    pub fn get(&self, v: Value) -> Option<&HeapObject> {
        if !v.is_heap_object() || v.is_pair() || v.is_box() {
            return None;
        }
        self.objects
            .get(v.heap_index() as usize)
            .and_then(|s| s.as_ref())
            .map(|s| &s.object)
    }

    #[inline]
    pub fn get_mut(&mut self, v: Value) -> Option<&mut HeapObject> {
        if !v.is_heap_object() || v.is_pair() || v.is_box() {
            return None;
        }
        self.objects
            .get_mut(v.heap_index() as usize)
            .and_then(|s| s.as_mut())
            .map(|s| &mut s.object)
    }

    #[inline]
    pub fn int_value(&self, v: Value) -> Option<i64> {
        if let Some(n) = v.as_fixnum() {
            return Some(n);
        }
        if v.is_boxed_int()
            && let Some(HeapObject::BoxedInt(n)) = self.get(v)
        {
            return Some(*n);
        }
        if v.is_big_int()
            && let Some(HeapObject::BigInt(b)) = self.get(v)
        {
            return b.to_i64();
        }
        None
    }

    pub fn bigint_value(&self, v: Value) -> Option<BigInt> {
        if let Some(n) = v.as_fixnum() {
            return Some(BigInt::from_i64(n));
        }
        match self.get(v)? {
            HeapObject::BoxedInt(n) => Some(BigInt::from_i64(*n)),
            HeapObject::BigInt(b) => Some((**b).clone()),
            _ => None,
        }
    }

    pub fn rational_value(&self, v: Value) -> Option<Rational> {
        if let Some(b) = self.bigint_value(v) {
            return Some(Rational::from_bigint(b));
        }
        if let Some(HeapObject::Rational(r)) = self.get(v) {
            return Some((**r).clone());
        }
        None
    }

    pub fn double_value(&self, v: Value) -> Option<f64> {
        if let Some(f) = v.as_float() {
            return Some(f);
        }
        if let Some(n) = v.as_fixnum() {
            return Some(n as f64);
        }
        match self.get(v)? {
            HeapObject::BoxedInt(n) => Some(*n as f64),
            HeapObject::BigInt(b) => Some(b.to_f64()),
            HeapObject::Rational(r) => Some(r.to_f64()),
            _ => None,
        }
    }

    #[inline]
    pub fn as_string(&self, v: Value) -> Option<&str> {
        if let Some(HeapObject::String(s)) = self.get(v) {
            Some(s.as_str())
        } else {
            None
        }
    }

    #[inline]
    pub fn as_vector(&self, v: Value) -> Option<&Vec<Value>> {
        if let Some(HeapObject::Vector(vec)) = self.get(v) {
            Some(vec)
        } else {
            None
        }
    }

    #[inline]
    pub fn as_vector_mut(&mut self, v: Value) -> Option<&mut Vec<Value>> {
        if let Some(HeapObject::Vector(vec)) = self.get_mut(v) {
            Some(vec)
        } else {
            None
        }
    }

    #[inline]
    pub fn as_bytevector(&self, v: Value) -> Option<&Vec<u8>> {
        if let Some(HeapObject::Bytevector(bv)) = self.get(v) {
            Some(bv)
        } else {
            None
        }
    }

    #[inline]
    pub fn as_bytevector_mut(&mut self, v: Value) -> Option<&mut Vec<u8>> {
        if let Some(HeapObject::Bytevector(bv)) = self.get_mut(v) {
            Some(bv)
        } else {
            None
        }
    }

    #[inline]
    pub fn as_hash_map(&self, v: Value) -> Option<&HashMapObject> {
        if let Some(HeapObject::HashMap(hm)) = self.get(v) {
            Some(hm)
        } else {
            None
        }
    }

    #[inline]
    pub fn as_hash_map_mut(&mut self, v: Value) -> Option<&mut HashMapObject> {
        if let Some(HeapObject::HashMap(hm)) = self.get_mut(v) {
            Some(hm)
        } else {
            None
        }
    }

    #[inline]
    pub fn as_closure(&self, v: Value) -> Option<&ClosureObject> {
        if let Some(HeapObject::Closure(cl)) = self.get(v) {
            Some(cl)
        } else {
            None
        }
    }

    #[inline]
    pub fn as_native_function(&self, v: Value) -> Option<&NativeFunctionObject> {
        if let Some(HeapObject::NativeFunction(nf)) = self.get(v) {
            Some(nf)
        } else {
            None
        }
    }

    #[inline]
    pub fn as_struct_type(&self, v: Value) -> Option<&StructTypeObject> {
        if let Some(HeapObject::StructType(st)) = self.get(v) {
            Some(st)
        } else {
            None
        }
    }

    #[inline]
    pub fn as_struct_instance(&self, v: Value) -> Option<&StructInstanceObject> {
        if let Some(HeapObject::StructInstance(si)) = self.get(v) {
            Some(si)
        } else {
            None
        }
    }

    #[inline]
    pub fn as_struct_instance_mut(&mut self, v: Value) -> Option<&mut StructInstanceObject> {
        if let Some(HeapObject::StructInstance(si)) = self.get_mut(v) {
            Some(si)
        } else {
            None
        }
    }

    #[inline]
    pub fn as_continuation(&self, v: Value) -> Option<&ContinuationObject> {
        if let Some(HeapObject::Continuation(c)) = self.get(v) {
            Some(c)
        } else {
            None
        }
    }

    #[inline]
    pub fn as_port(&self, v: Value) -> Option<&PortObject> {
        if let Some(HeapObject::Port(p)) = self.get(v) {
            Some(p)
        } else {
            None
        }
    }

    #[inline]
    pub fn as_port_mut(&mut self, v: Value) -> Option<&mut PortObject> {
        if let Some(HeapObject::Port(p)) = self.get_mut(v) {
            Some(p)
        } else {
            None
        }
    }

    #[inline]
    pub fn as_custom(&self, v: Value) -> Option<&UserDataBox> {
        if let Some(HeapObject::CustomObject(c)) = self.get(v) {
            Some(c)
        } else {
            None
        }
    }

    #[inline]
    pub fn as_module(&self, v: Value) -> Option<&ModuleObject> {
        if let Some(HeapObject::Module(m)) = self.get(v) {
            Some(m)
        } else {
            None
        }
    }

    #[inline]
    pub fn as_promise(&self, v: Value) -> Option<&PromiseObject> {
        if let Some(HeapObject::Promise(p)) = self.get(v) {
            Some(p)
        } else {
            None
        }
    }

    #[inline]
    pub fn as_promise_mut(&mut self, v: Value) -> Option<&mut PromiseObject> {
        if let Some(HeapObject::Promise(p)) = self.get_mut(v) {
            Some(p)
        } else {
            None
        }
    }

    #[inline]
    pub fn as_parameter(&self, v: Value) -> Option<&ParameterObject> {
        if let Some(HeapObject::Parameter(p)) = self.get(v) {
            Some(p)
        } else {
            None
        }
    }

    #[inline]
    pub fn as_parameter_mut(&mut self, v: Value) -> Option<&mut ParameterObject> {
        if let Some(HeapObject::Parameter(p)) = self.get_mut(v) {
            Some(p)
        } else {
            None
        }
    }

    #[inline]
    pub fn as_multi_values(&self, v: Value) -> Option<&Vec<Value>> {
        if let Some(HeapObject::MultiValues(mv)) = self.get(v) {
            Some(mv)
        } else {
            None
        }
    }

    #[inline]
    pub fn as_bigint(&self, v: Value) -> Option<&BigInt> {
        if let Some(HeapObject::BigInt(b)) = self.get(v) {
            Some(b)
        } else {
            None
        }
    }

    #[inline]
    pub fn as_rational(&self, v: Value) -> Option<&Rational> {
        if let Some(HeapObject::Rational(r)) = self.get(v) {
            Some(r)
        } else {
            None
        }
    }

    #[inline]
    pub fn hash_key_ref(&self, v: Value) -> HashMapKeyRef<'_> {
        if let Some(s) = self.as_string(v) {
            return HashMapKeyRef::String(s);
        }
        if let Some(n) = self.int_value(v) {
            return HashMapKeyRef::Int(n);
        }
        if let Some(b) = self.as_bigint(v) {
            return HashMapKeyRef::BigInt(b);
        }
        if let Some(r) = self.as_rational(v) {
            return HashMapKeyRef::Rational(r);
        }
        if let Some(f) = v.as_float() {
            let normalized = if f == 0.0 { 0.0f64 } else { f };
            return HashMapKeyRef::FloatBits(normalized.to_bits());
        }
        HashMapKeyRef::RawBits(v.raw_bits)
    }

    pub fn hash_key(&self, v: Value) -> HashMapKey {
        if let Some(s) = self.as_string(v) {
            return HashMapKey::String(s.to_string());
        }
        if let Some(n) = self.int_value(v) {
            return HashMapKey::Int(n);
        }
        if let Some(b) = self.as_bigint(v) {
            return HashMapKey::BigInt(b.clone());
        }
        if let Some(r) = self.as_rational(v) {
            return HashMapKey::Rational(r.clone());
        }
        if let Some(f) = v.as_float() {
            let normalized = if f == 0.0 { 0.0f64 } else { f };
            return HashMapKey::FloatBits(normalized.to_bits());
        }
        HashMapKey::RawBits(v.raw_bits)
    }

    // --- Tracing Mark-and-Sweep Garbage Collection ---

    pub fn collect_garbage(&mut self, roots: &[Value]) {
        if self.gc_disabled_depth > 0 {
            return;
        }
        self.drain_released_host_roots();
        self.gc_requested = false;
        self.mark_stack.clear();

        // Seed mark stack from VM roots, temp roots, and host roots
        for &v in roots {
            if v.is_heap_object() {
                self.mark_stack.push(v);
            }
        }
        for i in 0..self.temp_roots.len() {
            let v = self.temp_roots[i];
            if v.is_heap_object() {
                self.mark_stack.push(v);
            }
        }
        for &v in self.host_roots.values() {
            if v.is_heap_object() {
                self.mark_stack.push(v);
            }
        }

        // Iterative mark phase
        while let Some(v) = self.mark_stack.pop() {
            if !v.is_heap_object() {
                continue;
            }
            let idx = v.heap_index() as usize;
            if v.is_pair() {
                let word = idx >> 6;
                let bit = 1u64 << (idx & 63);
                if word < self.pair_marked.len() && (self.pair_marked[word] & bit) == 0 {
                    self.pair_marked[word] |= bit;
                    let cell = self.pair_cells[idx];
                    if cell.car.is_heap_object() {
                        self.mark_stack.push(cell.car);
                    }
                    if cell.cdr.is_heap_object() {
                        self.mark_stack.push(cell.cdr);
                    }
                }
            } else if v.is_box() {
                let word = idx >> 6;
                let bit = 1u64 << (idx & 63);
                if word < self.box_marked.len() && (self.box_marked[word] & bit) == 0 {
                    self.box_marked[word] |= bit;
                    let inner = self.box_cells[idx];
                    if inner.is_heap_object() {
                        self.mark_stack.push(inner);
                    }
                }
            } else if let Some(Some(slot)) = self.objects.get_mut(idx) {
                if slot.marked {
                    continue;
                }
                slot.marked = true;
                match &slot.object {
                    HeapObject::Vector(elems) | HeapObject::MultiValues(elems) => {
                        for &e in elems {
                            if e.is_heap_object() {
                                self.mark_stack.push(e);
                            }
                        }
                    }
                    HeapObject::HashMap(hm) => {
                        for &(k, val) in hm.entries.values() {
                            if k.is_heap_object() {
                                self.mark_stack.push(k);
                            }
                            if val.is_heap_object() {
                                self.mark_stack.push(val);
                            }
                        }
                    }
                    HeapObject::Closure(cl) => {
                        if let Some(caps) = &cl.captures {
                            for &c in caps.iter() {
                                if c.is_heap_object() {
                                    self.mark_stack.push(c);
                                }
                            }
                        }
                        cl.prototype.collect_constants(&mut self.mark_stack);
                    }
                    HeapObject::StructInstance(si) => {
                        if si.struct_type.is_heap_object() {
                            self.mark_stack.push(si.struct_type);
                        }
                        for &f in &si.fields {
                            if f.is_heap_object() {
                                self.mark_stack.push(f);
                            }
                        }
                    }
                    HeapObject::Continuation(cont) => {
                        if let ContinuationKind::Delimited { prompt_tag } = cont.kind
                            && prompt_tag.is_heap_object()
                        {
                            self.mark_stack.push(prompt_tag);
                        }
                        for &sv in &cont.stack {
                            if sv.is_heap_object() {
                                self.mark_stack.push(sv);
                            }
                        }
                        for fr in &cont.frames {
                            if fr.closure.is_heap_object() {
                                self.mark_stack.push(fr.closure);
                            }
                            if let Some(pt) = fr.prompt_tag
                                && pt.is_heap_object()
                            {
                                self.mark_stack.push(pt);
                            }
                        }
                        for w in &cont.winders {
                            if w.before.is_heap_object() {
                                self.mark_stack.push(w.before);
                            }
                            if w.after.is_heap_object() {
                                self.mark_stack.push(w.after);
                            }
                        }
                        for &h in &cont.handlers {
                            if h.is_heap_object() {
                                self.mark_stack.push(h);
                            }
                        }
                    }
                    HeapObject::Module(m) => {
                        for &val in m.exports.values() {
                            if val.is_heap_object() {
                                self.mark_stack.push(val);
                            }
                        }
                    }
                    HeapObject::Promise(p) => {
                        if p.thunk.is_heap_object() {
                            self.mark_stack.push(p.thunk);
                        }
                        if let Some(fv) = p.forced_value
                            && fv.is_heap_object()
                        {
                            self.mark_stack.push(fv);
                        }
                    }
                    HeapObject::Parameter(p) => {
                        if p.value.is_heap_object() {
                            self.mark_stack.push(p.value);
                        }
                        if let Some(c) = p.converter
                            && c.is_heap_object()
                        {
                            self.mark_stack.push(c);
                        }
                    }
                    HeapObject::String(_)
                    | HeapObject::Bytevector(_)
                    | HeapObject::BoxedInt(_)
                    | HeapObject::NativeFunction(_)
                    | HeapObject::StructType(_)
                    | HeapObject::Port(_)
                    | HeapObject::CustomObject(_)
                    | HeapObject::PromptTag(_)
                    | HeapObject::BigInt(_)
                    | HeapObject::Rational(_) => {}
                }
            }
        }

        // Sweep bitset-tracked Pair pool (64 cells per u64 word!)
        let mut swept_pairs = 0usize;
        for w in 0..self.pair_alive.len() {
            let mut dead = self.pair_alive[w] & !self.pair_marked[w];
            self.pair_alive[w] &= self.pair_marked[w];
            self.pair_marked[w] = 0;
            while dead != 0 {
                let tz = dead.trailing_zeros() as usize;
                let idx = (w << 6) + tz;
                self.pair_cells[idx] = PairCell {
                    car: Value::NIL,
                    cdr: Value::NIL,
                };
                self.pair_free_list.push(idx as u32);
                swept_pairs += 1;
                dead &= dead - 1;
            }
        }
        self.live_pairs = self.live_pairs.saturating_sub(swept_pairs);

        // Sweep bitset-tracked Box pool
        let mut swept_boxes = 0usize;
        for w in 0..self.box_alive.len() {
            let mut dead = self.box_alive[w] & !self.box_marked[w];
            self.box_alive[w] &= self.box_marked[w];
            self.box_marked[w] = 0;
            while dead != 0 {
                let tz = dead.trailing_zeros() as usize;
                let idx = (w << 6) + tz;
                self.box_cells[idx] = Value::NIL;
                self.box_free_list.push(idx as u32);
                swept_boxes += 1;
                dead &= dead - 1;
            }
        }
        self.live_boxes = self.live_boxes.saturating_sub(swept_boxes);

        // Sweep general heap objects
        let mut live_general_bytes = 0usize;
        let mut live_general = 0usize;
        for idx in 0..self.objects.len() {
            if let Some(slot) = &mut self.objects[idx] {
                if slot.marked {
                    slot.marked = false;
                    live_general += 1;
                    live_general_bytes += slot.estimated_bytes as usize;
                } else {
                    self.objects[idx] = None;
                    self.free_list.push(idx as u32);
                }
            }
        }
        self.live_general_objects = live_general;
        self.estimated_bytes = self.live_pairs * 16 + self.live_boxes * 8 + live_general_bytes;
        self.collections_count += 1;
        self.gc_threshold_bytes = (self.estimated_bytes * 2).max(2 * 1024 * 1024);
    }
}
