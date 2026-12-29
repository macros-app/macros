//! Compact 12-byte terminal grid cell, interned grapheme cluster table, and OSC 8 hyperlink table.

use std::collections::HashMap;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use crate::flags::define_flags;

/// Copy-on-write `Arc`-backed table wrapper.
///
/// Snapshots call [`CowTable::share`] in O(1) (atomic refcount increment, zero cloning).
/// Mutations go through [`DerefMut`] -> [`Arc::make_mut`], mutating in place when no external
/// snapshot holds a reference and cloning lazily only if a snapshot is still live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CowTable<T>(Arc<T>);

impl<T> CowTable<T> {
    #[inline(always)]
    pub fn new(value: T) -> Self {
        Self(Arc::new(value))
    }

    #[inline(always)]
    pub fn share(&self) -> Arc<T> {
        Arc::clone(&self.0)
    }
}

impl<T: Default> Default for CowTable<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

impl<T> Deref for CowTable<T> {
    type Target = T;

    #[inline(always)]
    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: Clone> DerefMut for CowTable<T> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut T {
        Arc::make_mut(&mut self.0)
    }
}

define_flags! {
    /// Per-cell layout and content metadata flags.
    pub struct CellFlags(u16) {
        /// Leading cell of a double-width character (CJK / emoji).
        const WIDE = 1 << 0;
        /// Trailing spacer cell immediately following a `WIDE` cell.
        const WIDE_SPACER = 1 << 1;
        /// `Cell::codepoint` indexes into `GraphemeTable` for multi-scalar clusters (ZWJ / combining marks).
        const HAS_GRAPHEME = 1 << 2;
        /// Cell belongs to an OSC 8 hyperlink identified by `Cell::hyperlink_id`.
        const HAS_HYPERLINK = 1 << 3;
        /// Protected cell (`DECSCA`) ignored by selective erase (`DECSED`/`DECSEL`).
        const PROTECTED = 1 << 4;
        /// Anchor (top-left) cell of an `OSC 66` scaled text block; `codepoint` indexes `ScaledTextTable`.
        const SCALED_LEAD = 1 << 5;
        /// Continuation cell covered by an `OSC 66` scaled text block.
        const SCALED_SPACER = 1 << 6;
    }
}

/// Compact 12-byte terminal grid cell inspired by Ghostty's and Swiftty's packed `Cell`.
///
/// Storing a 32-bit `style_id` instead of inline RGB/attribute fields shrinks each cell from ~40
/// bytes to 12 bytes, packing >5 cells per 64-byte L1 cache line for high-throughput scroll and
/// snapshot performance.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Cell {
    /// Unicode scalar value (`0` = empty space), or `GraphemeTable` index if `HAS_GRAPHEME` is set.
    pub codepoint: u32,
    /// Interned index into `StyleTable` (`0` = default style).
    pub style_id: u32,
    pub flags: CellFlags,
    /// Interned index into `HyperlinkTable` (`0` = no hyperlink).
    pub hyperlink_id: u16,
}

// Compile-time guarantee that Cell remains tightly packed at 12 bytes.
const _: () = assert!(std::mem::size_of::<Cell>() == 12);

impl Cell {
    pub const EMPTY: Self = Self {
        codepoint: 0,
        style_id: 0,
        flags: CellFlags::EMPTY,
        hyperlink_id: 0,
    };

    #[inline(always)]
    pub const fn new(codepoint: u32, style_id: u32, flags: CellFlags, hyperlink_id: u16) -> Self {
        Self {
            codepoint,
            style_id,
            flags,
            hyperlink_id,
        }
    }

    #[inline(always)]
    pub const fn is_empty(self) -> bool {
        self.codepoint == 0
            && !self.flags.contains(CellFlags::WIDE_SPACER)
            && !self.flags.contains(CellFlags::SCALED_SPACER)
    }

    #[inline(always)]
    pub const fn is_wide(self) -> bool {
        self.flags.contains(CellFlags::WIDE)
    }

    #[inline(always)]
    pub const fn is_wide_spacer(self) -> bool {
        self.flags.contains(CellFlags::WIDE_SPACER)
    }

    #[inline(always)]
    pub const fn is_scaled_lead(self) -> bool {
        self.flags.contains(CellFlags::SCALED_LEAD)
    }

    #[inline(always)]
    pub const fn is_scaled_spacer(self) -> bool {
        self.flags.contains(CellFlags::SCALED_SPACER)
    }
}

/// Stores multi-scalar Unicode grapheme clusters (base scalar + combining marks / ZWJ emoji
/// sequences) so the primary [`Cell`] struct stays fixed at 12 bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphemeTable {
    entries: Vec<String>,
}

impl Default for GraphemeTable {
    fn default() -> Self {
        Self::new()
    }
}

impl GraphemeTable {
    pub fn new() -> Self {
        Self {
            entries: vec![String::new()],
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.len() <= 1
    }

    pub fn store(&mut self, text: String) -> u32 {
        let id = self.entries.len() as u32;
        self.entries.push(text);
        id
    }

    pub fn append(&mut self, ch: char, id: u32) {
        let idx = id as usize;
        if idx > 0
            && let Some(entry) = self.entries.get_mut(idx)
        {
            entry.push(ch);
        }
    }

    #[inline(always)]
    pub fn get(&self, id: u32) -> &str {
        let idx = id as usize;
        if idx > 0 {
            self.entries.get(idx).map(String::as_str).unwrap_or("")
        } else {
            ""
        }
    }
}

/// An OSC 8 terminal hyperlink (`ESC ] 8 ; params ; URI ST`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Hyperlink {
    pub id: Option<String>,
    pub uri: String,
}

impl Hyperlink {
    pub fn new(id: Option<String>, uri: impl Into<String>) -> Self {
        Self {
            id,
            uri: uri.into(),
        }
    }
}

/// Interned OSC 8 hyperlink table (`0` = none).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HyperlinkTable {
    links: Vec<Option<Hyperlink>>,
    index_map: HashMap<Hyperlink, u16>,
}

impl Default for HyperlinkTable {
    fn default() -> Self {
        Self::new()
    }
}

impl HyperlinkTable {
    pub fn new() -> Self {
        Self {
            links: vec![None],
            index_map: HashMap::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.links.len()
    }

    pub fn is_empty(&self) -> bool {
        self.links.len() <= 1
    }

    /// Read-only lookup for an already-interned [`Hyperlink`], avoiding `CowTable` cloning when
    /// the link is already present.
    #[inline(always)]
    pub fn lookup(&self, link: &Hyperlink) -> Option<u16> {
        self.index_map.get(link).copied()
    }

    pub fn intern(&mut self, link: Hyperlink) -> u16 {
        if let Some(&existing) = self.index_map.get(&link) {
            return existing;
        }
        if self.links.len() >= u16::MAX as usize {
            return 0;
        }
        let id = self.links.len() as u16;
        self.links.push(Some(link.clone()));
        self.index_map.insert(link, id);
        id
    }

    #[inline(always)]
    pub fn get(&self, id: u16) -> Option<&Hyperlink> {
        let idx = id as usize;
        if idx > 0 {
            self.links.get(idx).and_then(|l| l.as_ref())
        } else {
            None
        }
    }
}
