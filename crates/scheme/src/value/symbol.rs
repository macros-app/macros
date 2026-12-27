use std::collections::HashMap;
use std::sync::Arc;

use super::value::Value;

/// Interns symbol names into compact `u32` IDs so `eq?` on symbols is a single 64-bit compare.
/// Uses `Arc<str>` to avoid storing each symbol string twice.
#[derive(Debug, Default)]
pub struct SymbolInterner {
    name_to_id: HashMap<Arc<str>, u32>,
    id_to_name: Vec<Arc<str>>,
}

impl SymbolInterner {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn intern(&mut self, name: &str) -> u32 {
        if let Some(&id) = self.name_to_id.get(name) {
            return id;
        }
        let id = self.id_to_name.len() as u32;
        let shared: Arc<str> = Arc::from(name);
        self.id_to_name.push(Arc::clone(&shared));
        self.name_to_id.insert(shared, id);
        id
    }

    #[inline]
    pub fn lookup(&self, name: &str) -> Option<u32> {
        self.name_to_id.get(name).copied()
    }

    #[inline]
    pub fn symbol_value(&mut self, name: &str) -> Value {
        Value::from_symbol(self.intern(name))
    }

    #[inline]
    pub fn name(&self, id: u32) -> &str {
        self.id_to_name
            .get(id as usize)
            .map(|s| s.as_ref())
            .unwrap_or("<invalid-symbol>")
    }

    pub fn len(&self) -> usize {
        self.id_to_name.len()
    }

    pub fn is_empty(&self) -> bool {
        self.id_to_name.is_empty()
    }
}
