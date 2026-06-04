use core::fmt;
use std::convert::TryFrom;

pub type Price = u32;
pub type Qty = u32;

const NONE_IDX: u32 = 0;
const NONE_LEVEL: usize = usize::MAX;
const MAX_BITMAP_LAYERS: usize = 16;

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Side {
    #[default]
    Buy = 0,
    Sell = 1,
}

impl Side {
    #[inline(always)]
    pub const fn opposite(self) -> Self {
        match self {
            Self::Buy => Self::Sell,
            Self::Sell => Self::Buy,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct OrderHandle(u64);

impl OrderHandle {
    #[inline(always)]
    pub const fn new(index: u32, generation: u32) -> Self {
        Self(((generation as u64) << 32) | index as u64)
    }

    #[inline(always)]
    pub const fn index(self) -> u32 {
        self.0 as u32
    }

    #[inline(always)]
    pub const fn generation(self) -> u32 {
        (self.0 >> 32) as u32
    }
}

impl fmt::Debug for OrderHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "OrderHandle({:#x})", self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BookConfig {
    pub min_price: Price,
    pub max_price: Price,
    pub max_orders: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Trade {
    pub price: Price,
    pub qty: Qty,
    pub maker: OrderHandle,
    pub aggressor: Side,
}

pub trait TradeSink {
    fn record(&mut self, trade: Trade);
}

impl TradeSink for Vec<Trade> {
    #[inline(always)]
    fn record(&mut self, trade: Trade) {
        self.push(trade);
    }
}

#[derive(Default)]
pub struct NoopSink;

impl TradeSink for NoopSink {
    #[inline(always)]
    fn record(&mut self, _trade: Trade) {}
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MatchResult {
    pub filled_qty: Qty,
    pub traded_count: u32,
    pub resting: Option<OrderHandle>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CancelResult {
    pub price: Price,
    pub qty: Qty,
    pub side: Side,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BookError {
    InvalidConfig,
    PriceOutOfRange,
    ZeroQuantity,
    PoolExhausted,
    InvalidHandle,
    StaleHandle,
}

impl fmt::Display for BookError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::InvalidConfig => "invalid book configuration",
            Self::PriceOutOfRange => "price outside configured tick range",
            Self::ZeroQuantity => "quantity must be greater than zero",
            Self::PoolExhausted => "order pool exhausted",
            Self::InvalidHandle => "invalid order handle",
            Self::StaleHandle => "stale order handle",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for BookError {}

#[repr(C)]
#[derive(Clone, Debug)]
struct OrderNode {
    next: u32,
    prev: u32,
    level: u32,
    price: Price,
    qty: Qty,
    side: Side,
}

impl OrderNode {
    #[inline(always)]
    fn sentinel() -> Self {
        Self {
            next: NONE_IDX,
            prev: NONE_IDX,
            level: 0,
            price: 0,
            qty: 0,
            side: Side::Buy,
        }
    }

    #[inline(always)]
    fn free(next: u32) -> Self {
        Self {
            next,
            prev: NONE_IDX,
            level: 0,
            price: 0,
            qty: 0,
            side: Side::Buy,
        }
    }
}

#[repr(C)]
#[derive(Clone, Debug)]
struct Level {
    head: u32,
    tail: u32,
}

impl Level {
    #[inline(always)]
    fn new() -> Self {
        Self {
            head: NONE_IDX,
            tail: NONE_IDX,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct LayerMeta {
    start: usize,
    words: usize,
}

#[derive(Debug)]
// Layer 0 stores per-level occupancy; higher layers summarize non-empty words.
struct LevelBitmap {
    words: Box<[u64]>,
    layers: [LayerMeta; MAX_BITMAP_LAYERS],
    layer_count: usize,
}

impl LevelBitmap {
    fn new(bit_count: usize) -> Self {
        let mut layer_words = [0usize; MAX_BITMAP_LAYERS];
        let mut layer_count = 0usize;
        let mut words = bit_count.div_ceil(64).max(1);

        loop {
            debug_assert!(layer_count < MAX_BITMAP_LAYERS);
            layer_words[layer_count] = words;
            layer_count += 1;
            if words == 1 {
                break;
            }
            words = words.div_ceil(64);
        }

        let total_words = layer_words[..layer_count].iter().sum();
        let mut layers = [LayerMeta::default(); MAX_BITMAP_LAYERS];
        let mut start = 0usize;
        for level in 0..layer_count {
            let words = layer_words[level];
            layers[level] = LayerMeta { start, words };
            start += words;
        }

        Self {
            words: vec![0u64; total_words].into_boxed_slice(),
            layers,
            layer_count,
        }
    }

    #[inline(always)]
    fn clear(&mut self, bit_idx: usize) {
        let base = self.words.as_mut_ptr();
        let mut idx = bit_idx;

        match self.layer_count {
            1 => {
                let meta = self.layers[0];
                let word_idx = idx >> 6;
                let bit = idx & 63;
                debug_assert!(word_idx < meta.words);
                unsafe {
                    let word = base.add(meta.start + word_idx);
                    debug_assert!(*word & (1u64 << bit) != 0);
                    *word &= !(1u64 << bit);
                }
            }
            2 => {
                let meta0 = self.layers[0];
                let word_idx0 = idx >> 6;
                let bit0 = idx & 63;
                debug_assert!(word_idx0 < meta0.words);
                unsafe {
                    let word0 = base.add(meta0.start + word_idx0);
                    debug_assert!(*word0 & (1u64 << bit0) != 0);
                    *word0 &= !(1u64 << bit0);
                    if *word0 != 0 {
                        return;
                    }
                }

                idx = word_idx0;
                let meta1 = self.layers[1];
                let word_idx1 = idx >> 6;
                let bit1 = idx & 63;
                debug_assert!(word_idx1 < meta1.words);
                unsafe {
                    let word1 = base.add(meta1.start + word_idx1);
                    *word1 &= !(1u64 << bit1);
                }
            }
            3 => {
                let meta0 = self.layers[0];
                let word_idx0 = idx >> 6;
                let bit0 = idx & 63;
                debug_assert!(word_idx0 < meta0.words);
                unsafe {
                    let word0 = base.add(meta0.start + word_idx0);
                    debug_assert!(*word0 & (1u64 << bit0) != 0);
                    *word0 &= !(1u64 << bit0);
                    if *word0 != 0 {
                        return;
                    }
                }

                idx = word_idx0;
                let meta1 = self.layers[1];
                let word_idx1 = idx >> 6;
                let bit1 = idx & 63;
                debug_assert!(word_idx1 < meta1.words);
                unsafe {
                    let word1 = base.add(meta1.start + word_idx1);
                    *word1 &= !(1u64 << bit1);
                    if *word1 != 0 {
                        return;
                    }
                }

                idx = word_idx1;
                let meta2 = self.layers[2];
                let word_idx2 = idx >> 6;
                let bit2 = idx & 63;
                debug_assert!(word_idx2 < meta2.words);
                unsafe {
                    let word2 = base.add(meta2.start + word_idx2);
                    *word2 &= !(1u64 << bit2);
                }
            }
            4 => {
                let meta0 = self.layers[0];
                let word_idx0 = idx >> 6;
                let bit0 = idx & 63;
                debug_assert!(word_idx0 < meta0.words);
                unsafe {
                    let word0 = base.add(meta0.start + word_idx0);
                    debug_assert!(*word0 & (1u64 << bit0) != 0);
                    *word0 &= !(1u64 << bit0);
                    if *word0 != 0 {
                        return;
                    }
                }

                idx = word_idx0;
                let meta1 = self.layers[1];
                let word_idx1 = idx >> 6;
                let bit1 = idx & 63;
                debug_assert!(word_idx1 < meta1.words);
                unsafe {
                    let word1 = base.add(meta1.start + word_idx1);
                    *word1 &= !(1u64 << bit1);
                    if *word1 != 0 {
                        return;
                    }
                }

                idx = word_idx1;
                let meta2 = self.layers[2];
                let word_idx2 = idx >> 6;
                let bit2 = idx & 63;
                debug_assert!(word_idx2 < meta2.words);
                unsafe {
                    let word2 = base.add(meta2.start + word_idx2);
                    *word2 &= !(1u64 << bit2);
                    if *word2 != 0 {
                        return;
                    }
                }

                idx = word_idx2;
                let meta3 = self.layers[3];
                let word_idx3 = idx >> 6;
                let bit3 = idx & 63;
                debug_assert!(word_idx3 < meta3.words);
                unsafe {
                    let word3 = base.add(meta3.start + word_idx3);
                    *word3 &= !(1u64 << bit3);
                }
            }
            _ => {
                let mut level = 0usize;
                loop {
                    let meta = self.layers[level];
                    let word_idx = idx >> 6;
                    let bit = idx & 63;
                    debug_assert!(word_idx < meta.words);
                    unsafe {
                        let word = base.add(meta.start + word_idx);
                        debug_assert!(*word & (1u64 << bit) != 0);
                        *word &= !(1u64 << bit);
                        if *word != 0 || level + 1 == self.layer_count {
                            break;
                        }
                    }

                    idx = word_idx;
                    level += 1;
                }
            }
        }
    }

    #[inline(always)]
    fn set_from_empty(&mut self, bit_idx: usize) {
        let base = self.words.as_mut_ptr();
        let mut idx = bit_idx;

        match self.layer_count {
            1 => {
                let meta = self.layers[0];
                let word_idx = idx >> 6;
                let bit = idx & 63;
                debug_assert!(word_idx < meta.words);
                unsafe {
                    *base.add(meta.start + word_idx) |= 1u64 << bit;
                }
            }
            2 => {
                let meta0 = self.layers[0];
                let word_idx0 = idx >> 6;
                let bit0 = idx & 63;
                debug_assert!(word_idx0 < meta0.words);
                unsafe {
                    *base.add(meta0.start + word_idx0) |= 1u64 << bit0;
                }

                idx = word_idx0;
                let meta1 = self.layers[1];
                let word_idx1 = idx >> 6;
                let bit1 = idx & 63;
                debug_assert!(word_idx1 < meta1.words);
                unsafe {
                    *base.add(meta1.start + word_idx1) |= 1u64 << bit1;
                }
            }
            3 => {
                let meta0 = self.layers[0];
                let word_idx0 = idx >> 6;
                let bit0 = idx & 63;
                debug_assert!(word_idx0 < meta0.words);
                unsafe {
                    *base.add(meta0.start + word_idx0) |= 1u64 << bit0;
                }

                idx = word_idx0;
                let meta1 = self.layers[1];
                let word_idx1 = idx >> 6;
                let bit1 = idx & 63;
                debug_assert!(word_idx1 < meta1.words);
                unsafe {
                    *base.add(meta1.start + word_idx1) |= 1u64 << bit1;
                }

                idx = word_idx1;
                let meta2 = self.layers[2];
                let word_idx2 = idx >> 6;
                let bit2 = idx & 63;
                debug_assert!(word_idx2 < meta2.words);
                unsafe {
                    *base.add(meta2.start + word_idx2) |= 1u64 << bit2;
                }
            }
            4 => {
                let meta0 = self.layers[0];
                let word_idx0 = idx >> 6;
                let bit0 = idx & 63;
                debug_assert!(word_idx0 < meta0.words);
                unsafe {
                    *base.add(meta0.start + word_idx0) |= 1u64 << bit0;
                }

                idx = word_idx0;
                let meta1 = self.layers[1];
                let word_idx1 = idx >> 6;
                let bit1 = idx & 63;
                debug_assert!(word_idx1 < meta1.words);
                unsafe {
                    *base.add(meta1.start + word_idx1) |= 1u64 << bit1;
                }

                idx = word_idx1;
                let meta2 = self.layers[2];
                let word_idx2 = idx >> 6;
                let bit2 = idx & 63;
                debug_assert!(word_idx2 < meta2.words);
                unsafe {
                    *base.add(meta2.start + word_idx2) |= 1u64 << bit2;
                }

                idx = word_idx2;
                let meta3 = self.layers[3];
                let word_idx3 = idx >> 6;
                let bit3 = idx & 63;
                debug_assert!(word_idx3 < meta3.words);
                unsafe {
                    *base.add(meta3.start + word_idx3) |= 1u64 << bit3;
                }
            }
            _ => {
                let mut level = 0usize;
                loop {
                    let meta = self.layers[level];
                    let word_idx = idx >> 6;
                    let bit = idx & 63;
                    debug_assert!(word_idx < meta.words);
                    unsafe {
                        *base.add(meta.start + word_idx) |= 1u64 << bit;
                    }

                    if level + 1 == self.layer_count {
                        break;
                    }

                    idx = word_idx;
                    level += 1;
                }
            }
        }
    }

    #[inline(always)]
    fn clear_to_empty(&mut self, bit_idx: usize) {
        let base = self.words.as_mut_ptr();
        let mut idx = bit_idx;

        match self.layer_count {
            1 => {
                let meta = self.layers[0];
                let word_idx = idx >> 6;
                let bit = idx & 63;
                debug_assert!(word_idx < meta.words);
                unsafe {
                    *base.add(meta.start + word_idx) &= !(1u64 << bit);
                }
            }
            2 => {
                let meta0 = self.layers[0];
                let word_idx0 = idx >> 6;
                let bit0 = idx & 63;
                debug_assert!(word_idx0 < meta0.words);
                unsafe {
                    *base.add(meta0.start + word_idx0) &= !(1u64 << bit0);
                }

                idx = word_idx0;
                let meta1 = self.layers[1];
                let word_idx1 = idx >> 6;
                let bit1 = idx & 63;
                debug_assert!(word_idx1 < meta1.words);
                unsafe {
                    *base.add(meta1.start + word_idx1) &= !(1u64 << bit1);
                }
            }
            3 => {
                let meta0 = self.layers[0];
                let word_idx0 = idx >> 6;
                let bit0 = idx & 63;
                debug_assert!(word_idx0 < meta0.words);
                unsafe {
                    *base.add(meta0.start + word_idx0) &= !(1u64 << bit0);
                }

                idx = word_idx0;
                let meta1 = self.layers[1];
                let word_idx1 = idx >> 6;
                let bit1 = idx & 63;
                debug_assert!(word_idx1 < meta1.words);
                unsafe {
                    *base.add(meta1.start + word_idx1) &= !(1u64 << bit1);
                }

                idx = word_idx1;
                let meta2 = self.layers[2];
                let word_idx2 = idx >> 6;
                let bit2 = idx & 63;
                debug_assert!(word_idx2 < meta2.words);
                unsafe {
                    *base.add(meta2.start + word_idx2) &= !(1u64 << bit2);
                }
            }
            4 => {
                let meta0 = self.layers[0];
                let word_idx0 = idx >> 6;
                let bit0 = idx & 63;
                debug_assert!(word_idx0 < meta0.words);
                unsafe {
                    *base.add(meta0.start + word_idx0) &= !(1u64 << bit0);
                }

                idx = word_idx0;
                let meta1 = self.layers[1];
                let word_idx1 = idx >> 6;
                let bit1 = idx & 63;
                debug_assert!(word_idx1 < meta1.words);
                unsafe {
                    *base.add(meta1.start + word_idx1) &= !(1u64 << bit1);
                }

                idx = word_idx1;
                let meta2 = self.layers[2];
                let word_idx2 = idx >> 6;
                let bit2 = idx & 63;
                debug_assert!(word_idx2 < meta2.words);
                unsafe {
                    *base.add(meta2.start + word_idx2) &= !(1u64 << bit2);
                }

                idx = word_idx2;
                let meta3 = self.layers[3];
                let word_idx3 = idx >> 6;
                let bit3 = idx & 63;
                debug_assert!(word_idx3 < meta3.words);
                unsafe {
                    *base.add(meta3.start + word_idx3) &= !(1u64 << bit3);
                }
            }
            _ => {
                let mut level = 0usize;
                loop {
                    let meta = self.layers[level];
                    let word_idx = idx >> 6;
                    let bit = idx & 63;
                    debug_assert!(word_idx < meta.words);
                    unsafe {
                        *base.add(meta.start + word_idx) &= !(1u64 << bit);
                    }

                    if level + 1 == self.layer_count {
                        break;
                    }

                    idx = word_idx;
                    level += 1;
                }
            }
        }
    }

    #[inline(always)]
    fn move_singleton(&mut self, from_idx: usize, to_idx: usize) {
        if from_idx == to_idx {
            return;
        }

        let base = self.words.as_mut_ptr();
        let mut from = from_idx;
        let mut to = to_idx;

        match self.layer_count {
            1 => {
                let meta = self.layers[0];
                let from_word_idx = from >> 6;
                let to_word_idx = to >> 6;
                let from_bit = from & 63;
                let to_bit = to & 63;
                debug_assert!(from_word_idx < meta.words);
                debug_assert!(to_word_idx < meta.words);
                unsafe {
                    *base.add(meta.start + from_word_idx) &= !(1u64 << from_bit);
                    *base.add(meta.start + to_word_idx) |= 1u64 << to_bit;
                }
            }
            2 => {
                let meta0 = self.layers[0];
                let from_word_idx0 = from >> 6;
                let to_word_idx0 = to >> 6;
                let from_bit0 = from & 63;
                let to_bit0 = to & 63;
                debug_assert!(from_word_idx0 < meta0.words);
                debug_assert!(to_word_idx0 < meta0.words);
                unsafe {
                    *base.add(meta0.start + from_word_idx0) &= !(1u64 << from_bit0);
                    *base.add(meta0.start + to_word_idx0) |= 1u64 << to_bit0;
                }

                from = from_word_idx0;
                to = to_word_idx0;

                let meta1 = self.layers[1];
                let from_word_idx1 = from >> 6;
                let to_word_idx1 = to >> 6;
                let from_bit1 = from & 63;
                let to_bit1 = to & 63;
                debug_assert!(from_word_idx1 < meta1.words);
                debug_assert!(to_word_idx1 < meta1.words);
                unsafe {
                    *base.add(meta1.start + from_word_idx1) &= !(1u64 << from_bit1);
                    *base.add(meta1.start + to_word_idx1) |= 1u64 << to_bit1;
                }
            }
            3 => {
                let meta0 = self.layers[0];
                let from_word_idx0 = from >> 6;
                let to_word_idx0 = to >> 6;
                let from_bit0 = from & 63;
                let to_bit0 = to & 63;
                debug_assert!(from_word_idx0 < meta0.words);
                debug_assert!(to_word_idx0 < meta0.words);
                unsafe {
                    *base.add(meta0.start + from_word_idx0) &= !(1u64 << from_bit0);
                    *base.add(meta0.start + to_word_idx0) |= 1u64 << to_bit0;
                }

                from = from_word_idx0;
                to = to_word_idx0;

                let meta1 = self.layers[1];
                let from_word_idx1 = from >> 6;
                let to_word_idx1 = to >> 6;
                let from_bit1 = from & 63;
                let to_bit1 = to & 63;
                debug_assert!(from_word_idx1 < meta1.words);
                debug_assert!(to_word_idx1 < meta1.words);
                unsafe {
                    *base.add(meta1.start + from_word_idx1) &= !(1u64 << from_bit1);
                    *base.add(meta1.start + to_word_idx1) |= 1u64 << to_bit1;
                }

                from = from_word_idx1;
                to = to_word_idx1;

                let meta2 = self.layers[2];
                let from_word_idx2 = from >> 6;
                let to_word_idx2 = to >> 6;
                let from_bit2 = from & 63;
                let to_bit2 = to & 63;
                debug_assert!(from_word_idx2 < meta2.words);
                debug_assert!(to_word_idx2 < meta2.words);
                unsafe {
                    *base.add(meta2.start + from_word_idx2) &= !(1u64 << from_bit2);
                    *base.add(meta2.start + to_word_idx2) |= 1u64 << to_bit2;
                }
            }
            4 => {
                let meta0 = self.layers[0];
                let from_word_idx0 = from >> 6;
                let to_word_idx0 = to >> 6;
                let from_bit0 = from & 63;
                let to_bit0 = to & 63;
                debug_assert!(from_word_idx0 < meta0.words);
                debug_assert!(to_word_idx0 < meta0.words);
                unsafe {
                    *base.add(meta0.start + from_word_idx0) &= !(1u64 << from_bit0);
                    *base.add(meta0.start + to_word_idx0) |= 1u64 << to_bit0;
                }

                from = from_word_idx0;
                to = to_word_idx0;

                let meta1 = self.layers[1];
                let from_word_idx1 = from >> 6;
                let to_word_idx1 = to >> 6;
                let from_bit1 = from & 63;
                let to_bit1 = to & 63;
                debug_assert!(from_word_idx1 < meta1.words);
                debug_assert!(to_word_idx1 < meta1.words);
                unsafe {
                    *base.add(meta1.start + from_word_idx1) &= !(1u64 << from_bit1);
                    *base.add(meta1.start + to_word_idx1) |= 1u64 << to_bit1;
                }

                from = from_word_idx1;
                to = to_word_idx1;

                let meta2 = self.layers[2];
                let from_word_idx2 = from >> 6;
                let to_word_idx2 = to >> 6;
                let from_bit2 = from & 63;
                let to_bit2 = to & 63;
                debug_assert!(from_word_idx2 < meta2.words);
                debug_assert!(to_word_idx2 < meta2.words);
                unsafe {
                    *base.add(meta2.start + from_word_idx2) &= !(1u64 << from_bit2);
                    *base.add(meta2.start + to_word_idx2) |= 1u64 << to_bit2;
                }

                from = from_word_idx2;
                to = to_word_idx2;

                let meta3 = self.layers[3];
                let from_word_idx3 = from >> 6;
                let to_word_idx3 = to >> 6;
                let from_bit3 = from & 63;
                let to_bit3 = to & 63;
                debug_assert!(from_word_idx3 < meta3.words);
                debug_assert!(to_word_idx3 < meta3.words);
                unsafe {
                    *base.add(meta3.start + from_word_idx3) &= !(1u64 << from_bit3);
                    *base.add(meta3.start + to_word_idx3) |= 1u64 << to_bit3;
                }
            }
            _ => {
                for level in 0..self.layer_count {
                    let meta = self.layers[level];
                    let from_word_idx = from >> 6;
                    let to_word_idx = to >> 6;
                    let from_bit = from & 63;
                    let to_bit = to & 63;
                    debug_assert!(from_word_idx < meta.words);
                    debug_assert!(to_word_idx < meta.words);

                    unsafe {
                        *base.add(meta.start + from_word_idx) &= !(1u64 << from_bit);
                        *base.add(meta.start + to_word_idx) |= 1u64 << to_bit;
                    }

                    if level + 1 == self.layer_count {
                        break;
                    }

                    from = from_word_idx;
                    to = to_word_idx;
                }
            }
        }
    }

    #[inline(always)]
    fn next_set_from(&self, bit_idx: usize) -> usize {
        self.next_set_from_level(0, bit_idx)
    }

    fn next_set_from_level(&self, level: usize, bit_idx: usize) -> usize {
        let meta = self.layers[level];
        let words = &self.words[meta.start..meta.start + meta.words];
        let word_idx = bit_idx >> 6;
        if word_idx >= words.len() {
            return NONE_LEVEL;
        }

        let bit = bit_idx & 63;
        let word = words[word_idx] & (u64::MAX << bit);
        if word != 0 {
            return (word_idx << 6) + word.trailing_zeros() as usize;
        }

        if level + 1 == self.layer_count {
            for idx in word_idx + 1..words.len() {
                let word = words[idx];
                if word != 0 {
                    return (idx << 6) + word.trailing_zeros() as usize;
                }
            }
            return NONE_LEVEL;
        }

        let next_word_idx = self.next_set_from_level(level + 1, word_idx + 1);
        if next_word_idx == NONE_LEVEL {
            return NONE_LEVEL;
        }

        let word = words[next_word_idx];
        debug_assert_ne!(word, 0);
        (next_word_idx << 6) + word.trailing_zeros() as usize
    }

    #[inline(always)]
    fn prev_set_before(&self, bit_idx: usize) -> usize {
        self.prev_set_before_level(0, bit_idx)
    }

    fn prev_set_before_level(&self, level: usize, bit_idx: usize) -> usize {
        let meta = self.layers[level];
        let words = &self.words[meta.start..meta.start + meta.words];
        if words.is_empty() {
            return NONE_LEVEL;
        }

        let word_idx = (bit_idx >> 6).min(words.len() - 1);
        let bit = bit_idx & 63;
        let mask = if bit == 63 {
            u64::MAX
        } else {
            (1u64 << (bit + 1)) - 1
        };
        let word = words[word_idx] & mask;
        if word != 0 {
            return (word_idx << 6) + (63 - word.leading_zeros() as usize);
        }

        if level + 1 == self.layer_count {
            for idx in (0..word_idx).rev() {
                let word = words[idx];
                if word != 0 {
                    return (idx << 6) + (63 - word.leading_zeros() as usize);
                }
            }
            return NONE_LEVEL;
        }

        if word_idx == 0 {
            return NONE_LEVEL;
        }

        let prev_word_idx = self.prev_set_before_level(level + 1, word_idx - 1);
        if prev_word_idx == NONE_LEVEL {
            return NONE_LEVEL;
        }

        let word = words[prev_word_idx];
        debug_assert_ne!(word, 0);
        (prev_word_idx << 6) + (63 - word.leading_zeros() as usize)
    }
}

#[derive(Debug)]
struct SideBook {
    levels: Box<[Level]>,
    occupied: LevelBitmap,
    occupied_levels: usize,
    best: usize,
}

impl SideBook {
    fn new(level_count: usize) -> Self {
        let levels = (0..level_count)
            .map(|_| Level::new())
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            levels,
            occupied: LevelBitmap::new(level_count),
            occupied_levels: 0,
            best: NONE_LEVEL,
        }
    }

    #[inline(always)]
    fn best_level(&self) -> Option<usize> {
        (self.best != NONE_LEVEL).then_some(self.best)
    }

    #[inline(always)]
    fn mark_occupied_buy(&mut self, level: usize) {
        if self.occupied_levels == 0 {
            self.occupied.set_from_empty(level);
            self.occupied_levels = 1;
            self.best = level;
            return;
        }

        self.occupied.set_from_empty(level);
        self.occupied_levels += 1;
        if self.best == NONE_LEVEL || level > self.best {
            self.best = level;
        }
    }

    #[inline(always)]
    fn mark_occupied_sell(&mut self, level: usize) {
        if self.occupied_levels == 0 {
            self.occupied.set_from_empty(level);
            self.occupied_levels = 1;
            self.best = level;
            return;
        }

        self.occupied.set_from_empty(level);
        self.occupied_levels += 1;
        if self.best == NONE_LEVEL || level < self.best {
            self.best = level;
        }
    }

    #[inline(always)]
    fn mark_empty_buy(&mut self, level: usize) {
        if self.occupied_levels == 0 {
            debug_assert_eq!(self.best, NONE_LEVEL);
            return;
        }

        if self.occupied_levels == 1 {
            self.occupied.clear_to_empty(level);
            self.occupied_levels = 0;
            self.best = NONE_LEVEL;
            return;
        }

        self.occupied.clear(level);
        self.occupied_levels -= 1;

        if self.best != level {
            return;
        }

        self.best = if level == 0 {
            NONE_LEVEL
        } else {
            self.prev_non_empty_before(level - 1)
        };
    }

    #[inline(always)]
    fn mark_empty_sell(&mut self, level: usize) {
        if self.occupied_levels == 0 {
            debug_assert_eq!(self.best, NONE_LEVEL);
            return;
        }

        if self.occupied_levels == 1 {
            self.occupied.clear_to_empty(level);
            self.occupied_levels = 0;
            self.best = NONE_LEVEL;
            return;
        }

        self.occupied.clear(level);
        self.occupied_levels -= 1;

        if self.best != level {
            return;
        }

        self.best = self.next_non_empty_from(level + 1);
    }

    #[inline(always)]
    fn replace_singleton_level(&mut self, old_level: usize, new_level: usize, idx: u32) {
        debug_assert_ne!(old_level, new_level);
        debug_assert_eq!(self.occupied_levels, 1);

        {
            let old_ref = &mut self.levels[old_level];
            debug_assert_eq!(old_ref.head, idx);
            debug_assert_eq!(old_ref.tail, idx);
            old_ref.head = NONE_IDX;
            old_ref.tail = NONE_IDX;
        }

        self.occupied.move_singleton(old_level, new_level);

        {
            let new_ref = &mut self.levels[new_level];
            debug_assert_eq!(new_ref.head, NONE_IDX);
            debug_assert_eq!(new_ref.tail, NONE_IDX);
            new_ref.head = idx;
            new_ref.tail = idx;
        }

        self.best = new_level;
    }

    #[inline(always)]
    fn next_non_empty_from(&self, from: usize) -> usize {
        self.occupied.next_set_from(from)
    }

    #[inline(always)]
    fn prev_non_empty_before(&self, before: usize) -> usize {
        self.occupied.prev_set_before(before)
    }
}

#[derive(Debug)]
struct OrderPool {
    nodes: Vec<OrderNode>,
    generations: Vec<u32>,
    active: Vec<u8>,
    free_head: u32,
    active_len: usize,
}

impl OrderPool {
    fn new(max_orders: usize) -> Self {
        let mut nodes = Vec::with_capacity(max_orders + 1);
        nodes.push(OrderNode::sentinel());

        if max_orders > 0 {
            for idx in 1..=max_orders {
                let next = if idx == max_orders {
                    NONE_IDX
                } else {
                    (idx + 1) as u32
                };
                nodes.push(OrderNode::free(next));
            }
        }

        Self {
            nodes,
            generations: vec![0u32; max_orders + 1],
            active: vec![0u8; max_orders + 1],
            free_head: if max_orders == 0 { NONE_IDX } else { 1 },
            active_len: 0,
        }
    }

    #[inline(always)]
    fn allocate(&mut self) -> Option<u32> {
        let idx = self.free_head;
        if idx == NONE_IDX {
            return None;
        }

        let node = &mut self.nodes[idx as usize];
        self.free_head = node.next;
        node.next = NONE_IDX;
        node.prev = NONE_IDX;
        let generation_slot = &mut self.generations[idx as usize];
        *generation_slot = generation_slot.wrapping_add(1);
        if *generation_slot == 0 {
            *generation_slot = 1;
        }
        self.active[idx as usize] = 1;
        self.active_len += 1;
        Some(idx)
    }

    #[inline(always)]
    fn release(&mut self, idx: u32) {
        let node = &mut self.nodes[idx as usize];
        self.active[idx as usize] = 0;
        *node = OrderNode::free(self.free_head);
        self.free_head = idx;
        self.active_len -= 1;
    }
}

#[derive(Debug)]
pub struct OrderBook {
    min_price: Price,
    max_price: Price,
    bids: SideBook,
    asks: SideBook,
    pool: OrderPool,
}

impl OrderBook {
    pub fn new(config: BookConfig) -> Result<Self, BookError> {
        if config.max_orders == 0 || config.min_price > config.max_price {
            return Err(BookError::InvalidConfig);
        }

        let span = (config.max_price as u64)
            .wrapping_sub(config.min_price as u64)
            .wrapping_add(1);
        let level_count = usize::try_from(span).map_err(|_| BookError::InvalidConfig)?;
        if level_count == 0 {
            return Err(BookError::InvalidConfig);
        }

        Ok(Self {
            min_price: config.min_price,
            max_price: config.max_price,
            bids: SideBook::new(level_count),
            asks: SideBook::new(level_count),
            pool: OrderPool::new(config.max_orders),
        })
    }

    #[inline(always)]
    pub fn best_bid(&self) -> Option<Price> {
        self.bids
            .best_level()
            .map(|level| self.price_from_level(level))
    }

    #[inline(always)]
    pub fn best_ask(&self) -> Option<Price> {
        self.asks
            .best_level()
            .map(|level| self.price_from_level(level))
    }

    #[inline(always)]
    pub fn resting_orders(&self) -> usize {
        self.pool.active_len
    }

    #[inline(always)]
    fn parts_mut_for_side(&mut self, side: Side) -> (&mut SideBook, &mut OrderPool) {
        match side {
            Side::Buy => (&mut self.bids, &mut self.pool),
            Side::Sell => (&mut self.asks, &mut self.pool),
        }
    }

    #[inline(always)]
    fn price_to_level(&self, price: Price) -> Result<usize, BookError> {
        if price < self.min_price || price > self.max_price {
            return Err(BookError::PriceOutOfRange);
        }
        Ok((price - self.min_price) as usize)
    }

    #[inline(always)]
    fn price_from_level(&self, level: usize) -> Price {
        self.min_price + level as u32
    }

    #[inline(always)]
    fn crosses_limit(&self, side: Side, price: Price) -> bool {
        match side {
            Side::Buy => self
                .asks
                .best_level()
                .is_some_and(|best_level| self.price_from_level(best_level) <= price),
            Side::Sell => self
                .bids
                .best_level()
                .is_some_and(|best_level| self.price_from_level(best_level) >= price),
        }
    }

    #[inline(always)]
    fn level_is_empty(&self, side: Side, level: usize) -> bool {
        match side {
            Side::Buy => self.bids.levels[level].head == NONE_IDX,
            Side::Sell => self.asks.levels[level].head == NONE_IDX,
        }
    }

    #[inline(always)]
    fn write_resting_node(&mut self, idx: u32, side: Side, level: usize, price: Price, qty: Qty) {
        let node = &mut self.pool.nodes[idx as usize];
        debug_assert_eq!(node.prev, NONE_IDX);
        debug_assert_eq!(node.next, NONE_IDX);
        node.side = side;
        node.level = level as u32;
        node.price = price;
        node.qty = qty;
    }

    #[inline(always)]
    fn handle_of(&self, idx: u32) -> OrderHandle {
        let generation = self.pool.generations[idx as usize];
        OrderHandle::new(idx, generation)
    }

    #[inline(always)]
    fn resolve_handle(&self, handle: OrderHandle) -> Result<u32, BookError> {
        let idx = handle.index();
        if idx == NONE_IDX {
            return Err(BookError::InvalidHandle);
        }
        let idx_usize = idx as usize;
        if idx_usize >= self.pool.nodes.len() {
            return Err(BookError::InvalidHandle);
        }

        if self.pool.active[idx_usize] == 0 {
            return Err(BookError::InvalidHandle);
        }
        if self.pool.generations[idx_usize] != handle.generation() {
            return Err(BookError::StaleHandle);
        }
        Ok(idx)
    }

    #[inline(always)]
    fn unlink_order(&mut self, idx: u32, side: Side, level_idx: usize) {
        match side {
            Side::Buy => self.unlink_order_buy(idx, level_idx),
            Side::Sell => self.unlink_order_sell(idx, level_idx),
        }
    }

    #[inline(always)]
    fn unlink_order_buy(&mut self, idx: u32, level_idx: usize) {
        let (book, pool) = (&mut self.bids, &mut self.pool);
        Self::unlink_order_parts_buy(book, pool, idx, level_idx);
    }

    #[inline(always)]
    fn unlink_order_sell(&mut self, idx: u32, level_idx: usize) {
        let (book, pool) = (&mut self.asks, &mut self.pool);
        Self::unlink_order_parts_sell(book, pool, idx, level_idx);
    }

    #[inline(always)]
    fn detach_order(&mut self, idx: u32) -> (Side, usize, Price, Qty) {
        let pos = idx as usize;
        let (side, level_idx, price, qty) = {
            let node = &self.pool.nodes[pos];
            (node.side, node.level as usize, node.price, node.qty)
        };

        self.unlink_order(idx, side, level_idx);

        (side, level_idx, price, qty)
    }

    #[inline(always)]
    fn attach_order(&mut self, idx: u32, side: Side, level: usize, price: Price, qty: Qty) {
        match side {
            Side::Buy => self.attach_order_buy(idx, level, price, qty),
            Side::Sell => self.attach_order_sell(idx, level, price, qty),
        }
    }

    #[inline(always)]
    fn attach_order_buy(&mut self, idx: u32, level: usize, price: Price, qty: Qty) {
        let (book, pool) = (&mut self.bids, &mut self.pool);
        Self::attach_order_parts_buy(book, pool, idx, level, price, qty);
    }

    #[inline(always)]
    fn attach_order_sell(&mut self, idx: u32, level: usize, price: Price, qty: Qty) {
        let (book, pool) = (&mut self.asks, &mut self.pool);
        Self::attach_order_parts_sell(book, pool, idx, level, price, qty);
    }

    #[inline(always)]
    fn unlink_order_parts_buy(
        book: &mut SideBook,
        pool: &mut OrderPool,
        idx: u32,
        level_idx: usize,
    ) {
        let pos = idx as usize;
        let (prev, next) = {
            let node = &pool.nodes[pos];
            (node.prev, node.next)
        };

        let level_ref = &mut book.levels[level_idx];
        if prev == NONE_IDX && next == NONE_IDX {
            level_ref.head = NONE_IDX;
            level_ref.tail = NONE_IDX;
            book.mark_empty_buy(level_idx);
        } else {
            if prev == NONE_IDX {
                level_ref.head = next;
            } else {
                pool.nodes[prev as usize].next = next;
            }
            if next == NONE_IDX {
                level_ref.tail = prev;
            } else {
                pool.nodes[next as usize].prev = prev;
            }
        }
    }

    #[inline(always)]
    fn unlink_order_parts_sell(
        book: &mut SideBook,
        pool: &mut OrderPool,
        idx: u32,
        level_idx: usize,
    ) {
        let pos = idx as usize;
        let (prev, next) = {
            let node = &pool.nodes[pos];
            (node.prev, node.next)
        };

        let level_ref = &mut book.levels[level_idx];
        if prev == NONE_IDX && next == NONE_IDX {
            level_ref.head = NONE_IDX;
            level_ref.tail = NONE_IDX;
            book.mark_empty_sell(level_idx);
        } else {
            if prev == NONE_IDX {
                level_ref.head = next;
            } else {
                pool.nodes[prev as usize].next = next;
            }
            if next == NONE_IDX {
                level_ref.tail = prev;
            } else {
                pool.nodes[next as usize].prev = prev;
            }
        }
    }

    #[inline(always)]
    fn attach_order_parts_buy(
        book: &mut SideBook,
        pool: &mut OrderPool,
        idx: u32,
        level: usize,
        price: Price,
        qty: Qty,
    ) {
        let node = &mut pool.nodes[idx as usize];
        node.side = Side::Buy;
        node.level = level as u32;
        node.price = price;
        node.qty = qty;
        node.prev = NONE_IDX;
        node.next = NONE_IDX;

        let level_ref = &mut book.levels[level];
        if level_ref.head == NONE_IDX {
            level_ref.head = idx;
            level_ref.tail = idx;
            book.mark_occupied_buy(level);
        } else {
            pool.nodes[level_ref.tail as usize].next = idx;
            pool.nodes[idx as usize].prev = level_ref.tail;
            level_ref.tail = idx;
        }
    }

    #[inline(always)]
    fn attach_order_parts_sell(
        book: &mut SideBook,
        pool: &mut OrderPool,
        idx: u32,
        level: usize,
        price: Price,
        qty: Qty,
    ) {
        let node = &mut pool.nodes[idx as usize];
        node.side = Side::Sell;
        node.level = level as u32;
        node.price = price;
        node.qty = qty;
        node.prev = NONE_IDX;
        node.next = NONE_IDX;

        let level_ref = &mut book.levels[level];
        if level_ref.head == NONE_IDX {
            level_ref.head = idx;
            level_ref.tail = idx;
            book.mark_occupied_sell(level);
        } else {
            pool.nodes[level_ref.tail as usize].next = idx;
            pool.nodes[idx as usize].prev = level_ref.tail;
            level_ref.tail = idx;
        }
    }

    #[inline(always)]
    fn move_singleton_buy_to_sell(
        &mut self,
        idx: u32,
        old_level: usize,
        new_level: usize,
        price: Price,
        qty: Qty,
    ) {
        {
            let old_book = &mut self.bids;
            let old_ref = &mut old_book.levels[old_level];
            debug_assert_eq!(old_ref.head, idx);
            debug_assert_eq!(old_ref.tail, idx);
            old_ref.head = NONE_IDX;
            old_ref.tail = NONE_IDX;
            if old_book.occupied_levels == 1 {
                old_book.occupied.clear_to_empty(old_level);
                old_book.occupied_levels = 0;
                old_book.best = NONE_LEVEL;
            } else {
                old_book.occupied.clear(old_level);
                old_book.occupied_levels -= 1;
                if old_book.best == old_level {
                    old_book.best = if old_level == 0 {
                        NONE_LEVEL
                    } else {
                        old_book.prev_non_empty_before(old_level - 1)
                    };
                }
            }
        }

        {
            let node = &mut self.pool.nodes[idx as usize];
            debug_assert_eq!(node.prev, NONE_IDX);
            debug_assert_eq!(node.next, NONE_IDX);
            node.side = Side::Sell;
            node.level = new_level as u32;
            node.price = price;
            node.qty = qty;
        }

        {
            let new_book = &mut self.asks;
            let new_ref = &mut new_book.levels[new_level];
            debug_assert_eq!(new_ref.head, NONE_IDX);
            debug_assert_eq!(new_ref.tail, NONE_IDX);
            new_ref.head = idx;
            new_ref.tail = idx;
            if new_book.occupied_levels == 0 {
                new_book.occupied.set_from_empty(new_level);
                new_book.occupied_levels = 1;
                new_book.best = new_level;
            } else {
                new_book.occupied.set_from_empty(new_level);
                new_book.occupied_levels += 1;
                if new_book.best == NONE_LEVEL || new_level < new_book.best {
                    new_book.best = new_level;
                }
            }
        }
    }

    #[inline(always)]
    fn move_singleton_sell_to_buy(
        &mut self,
        idx: u32,
        old_level: usize,
        new_level: usize,
        price: Price,
        qty: Qty,
    ) {
        {
            let old_book = &mut self.asks;
            let old_ref = &mut old_book.levels[old_level];
            debug_assert_eq!(old_ref.head, idx);
            debug_assert_eq!(old_ref.tail, idx);
            old_ref.head = NONE_IDX;
            old_ref.tail = NONE_IDX;
            if old_book.occupied_levels == 1 {
                old_book.occupied.clear_to_empty(old_level);
                old_book.occupied_levels = 0;
                old_book.best = NONE_LEVEL;
            } else {
                old_book.occupied.clear(old_level);
                old_book.occupied_levels -= 1;
                if old_book.best == old_level {
                    old_book.best = old_book.next_non_empty_from(old_level + 1);
                }
            }
        }

        {
            let node = &mut self.pool.nodes[idx as usize];
            debug_assert_eq!(node.prev, NONE_IDX);
            debug_assert_eq!(node.next, NONE_IDX);
            node.side = Side::Buy;
            node.level = new_level as u32;
            node.price = price;
            node.qty = qty;
        }

        {
            let new_book = &mut self.bids;
            let new_ref = &mut new_book.levels[new_level];
            debug_assert_eq!(new_ref.head, NONE_IDX);
            debug_assert_eq!(new_ref.tail, NONE_IDX);
            new_ref.head = idx;
            new_ref.tail = idx;
            if new_book.occupied_levels == 0 {
                new_book.occupied.set_from_empty(new_level);
                new_book.occupied_levels = 1;
                new_book.best = new_level;
            } else {
                new_book.occupied.set_from_empty(new_level);
                new_book.occupied_levels += 1;
                if new_book.best == NONE_LEVEL || new_level > new_book.best {
                    new_book.best = new_level;
                }
            }
        }
    }

    #[inline(always)]
    fn attach_fresh_order(&mut self, idx: u32, side: Side, level: usize, price: Price, qty: Qty) {
        {
            let node = &mut self.pool.nodes[idx as usize];
            node.side = side;
            node.price = price;
            node.qty = qty;
            node.level = level as u32;
            node.prev = NONE_IDX;
            node.next = NONE_IDX;
        }

        let (book, pool) = self.parts_mut_for_side(side);
        let level_ref = &mut book.levels[level];
        if level_ref.head == NONE_IDX {
            level_ref.head = idx;
            level_ref.tail = idx;
            match side {
                Side::Buy => book.mark_occupied_buy(level),
                Side::Sell => book.mark_occupied_sell(level),
            }
        } else {
            pool.nodes[level_ref.tail as usize].next = idx;
            pool.nodes[idx as usize].prev = level_ref.tail;
            level_ref.tail = idx;
        }
    }

    #[inline(always)]
    fn match_limit<S: TradeSink>(
        &mut self,
        side: Side,
        price: Price,
        remaining: &mut Qty,
        filled: &mut Qty,
        trades: &mut u32,
        sink: &mut S,
    ) {
        let aggressor = side;
        let opposite = side.opposite();

        while *remaining > 0 {
            let best_level = match opposite {
                Side::Sell => self.asks.best_level(),
                Side::Buy => self.bids.best_level(),
            };

            let best_level = match best_level {
                Some(level_idx) => level_idx,
                None => break,
            };

            let best_price = self.price_from_level(best_level);
            let crosses = match side {
                Side::Buy => best_price <= price,
                Side::Sell => best_price >= price,
            };
            if !crosses {
                break;
            }

            let maker_idx = match opposite {
                Side::Sell => self.asks.levels[best_level].head,
                Side::Buy => self.bids.levels[best_level].head,
            };
            debug_assert_ne!(maker_idx, NONE_IDX);

            let maker_pos = maker_idx as usize;
            let maker_qty = self.pool.nodes[maker_pos].qty;
            let traded = (*remaining).min(maker_qty);
            *remaining -= traded;
            *filled += traded;
            *trades += 1;
            sink.record(Trade {
                price: best_price,
                qty: traded,
                maker: self.handle_of(maker_idx),
                aggressor,
            });

            if traded == maker_qty {
                self.pop_head(opposite, best_level);
            } else {
                self.pool.nodes[maker_pos].qty = maker_qty - traded;
            }
        }
    }

    pub fn place_limit<S: TradeSink>(
        &mut self,
        side: Side,
        price: Price,
        qty: Qty,
        sink: &mut S,
    ) -> Result<MatchResult, BookError> {
        if qty == 0 {
            return Err(BookError::ZeroQuantity);
        }
        let level = self.price_to_level(price)?;
        let mut remaining = qty;
        let mut filled = 0u32;
        let mut trades = 0u32;
        self.match_limit(side, price, &mut remaining, &mut filled, &mut trades, sink);

        let resting = if remaining > 0 {
            let idx = self.pool.allocate().ok_or(BookError::PoolExhausted)?;
            self.attach_fresh_order(idx, side, level, price, remaining);
            Some(self.handle_of(idx))
        } else {
            None
        };

        Ok(MatchResult {
            filled_qty: filled,
            traded_count: trades,
            resting,
        })
    }

    pub fn replace_limit<S: TradeSink>(
        &mut self,
        handle: OrderHandle,
        side: Side,
        price: Price,
        qty: Qty,
        sink: &mut S,
    ) -> Result<MatchResult, BookError> {
        if qty == 0 {
            self.cancel(handle)?;
            return Ok(MatchResult::default());
        }

        let idx = self.resolve_handle(handle)?;
        let level = self.price_to_level(price)?;

        if self.pool.active_len == 1 {
            return self.replace_singleton(handle, idx, side, level, price, qty);
        }

        self.replace_limit_relocated(handle, idx, side, level, price, qty, sink)
    }

    #[inline(always)]
    fn replace_limit_relocated<S: TradeSink>(
        &mut self,
        handle: OrderHandle,
        idx: u32,
        side: Side,
        level: usize,
        price: Price,
        qty: Qty,
        sink: &mut S,
    ) -> Result<MatchResult, BookError> {
        let node_pos = idx as usize;
        let (old_side, old_level) = {
            let node = &self.pool.nodes[node_pos];
            (node.side, node.level as usize)
        };

        if old_side == side && old_level == level {
            let node = &mut self.pool.nodes[node_pos];
            node.price = price;
            node.qty = qty;
            return Ok(MatchResult {
                filled_qty: 0,
                traded_count: 0,
                resting: Some(handle),
            });
        }

        let crosses = self.crosses_limit(side, price);

        if old_side == side {
            if !crosses {
                return Ok(self.replace_limit_relocated_no_cross_same_side(
                    handle, idx, old_side, old_level, side, level, price, qty,
                ));
            }

            return self.replace_limit_relocated_cross(
                handle, idx, old_side, old_level, side, level, price, qty, sink,
            );
        }

        if !crosses {
            return Ok(self.replace_limit_relocated_no_cross_flip(
                handle, idx, old_side, old_level, side, level, price, qty,
            ));
        }

        self.replace_limit_relocated_cross(
            handle, idx, old_side, old_level, side, level, price, qty, sink,
        )
    }

    #[cold]
    #[inline(never)]
    fn replace_limit_relocated_cross<S: TradeSink>(
        &mut self,
        handle: OrderHandle,
        idx: u32,
        old_side: Side,
        old_level: usize,
        side: Side,
        level: usize,
        price: Price,
        qty: Qty,
        sink: &mut S,
    ) -> Result<MatchResult, BookError> {
        {
            match old_side {
                Side::Buy => Self::unlink_order_parts_buy(&mut self.bids, &mut self.pool, idx, old_level),
                Side::Sell => Self::unlink_order_parts_sell(&mut self.asks, &mut self.pool, idx, old_level),
            }
        }

        let mut remaining = qty;
        let mut filled = 0u32;
        let mut trades = 0u32;
        self.match_limit(side, price, &mut remaining, &mut filled, &mut trades, sink);

        let resting = if remaining > 0 {
            match side {
                Side::Buy => Self::attach_order_parts_buy(&mut self.bids, &mut self.pool, idx, level, price, remaining),
                Side::Sell => Self::attach_order_parts_sell(&mut self.asks, &mut self.pool, idx, level, price, remaining),
            }
            Some(handle)
        } else {
            self.pool.release(idx);
            None
        };

        Ok(MatchResult {
            filled_qty: filled,
            traded_count: trades,
            resting,
        })
    }

    #[inline(always)]
    fn replace_limit_relocated_no_cross_same_side(
        &mut self,
        handle: OrderHandle,
        idx: u32,
        old_side: Side,
        old_level: usize,
        side: Side,
        level: usize,
        price: Price,
        qty: Qty,
    ) -> MatchResult {
        self.unlink_order(idx, old_side, old_level);
        self.attach_order(idx, side, level, price, qty);
        MatchResult {
            filled_qty: 0,
            traded_count: 0,
            resting: Some(handle),
        }
    }

    #[inline(always)]
    fn replace_limit_relocated_no_cross_flip(
        &mut self,
        handle: OrderHandle,
        idx: u32,
        old_side: Side,
        old_level: usize,
        side: Side,
        level: usize,
        price: Price,
        qty: Qty,
    ) -> MatchResult {
        let old_singleton = {
            let node = &self.pool.nodes[idx as usize];
            node.prev == NONE_IDX && node.next == NONE_IDX
        };

        if old_singleton && self.level_is_empty(side, level) {
            match (old_side, side) {
                (Side::Buy, Side::Sell) => {
                    self.move_singleton_buy_to_sell(idx, old_level, level, price, qty)
                }
                (Side::Sell, Side::Buy) => {
                    self.move_singleton_sell_to_buy(idx, old_level, level, price, qty)
                }
                _ => unreachable!(
                    "replace_limit_relocated_no_cross_flip requires a side flip for singleton moves"
                ),
            }

            return MatchResult {
                filled_qty: 0,
                traded_count: 0,
                resting: Some(handle),
            };
        }

        self.replace_limit_relocated_no_cross_flip_fallback(
            handle, idx, old_side, old_level, side, level, price, qty,
        )
    }

    #[inline(always)]
    fn replace_limit_relocated_no_cross_flip_fallback(
        &mut self,
        handle: OrderHandle,
        idx: u32,
        old_side: Side,
        old_level: usize,
        side: Side,
        level: usize,
        price: Price,
        qty: Qty,
    ) -> MatchResult {
        {
            match old_side {
                Side::Buy => Self::unlink_order_parts_buy(&mut self.bids, &mut self.pool, idx, old_level),
                Side::Sell => Self::unlink_order_parts_sell(&mut self.asks, &mut self.pool, idx, old_level),
            }
        }

        {
            match side {
                Side::Buy => Self::attach_order_parts_buy(&mut self.bids, &mut self.pool, idx, level, price, qty),
                Side::Sell => Self::attach_order_parts_sell(&mut self.asks, &mut self.pool, idx, level, price, qty),
            }
        }

        MatchResult {
            filled_qty: 0,
            traded_count: 0,
            resting: Some(handle),
        }
    }

    #[inline(always)]
    fn replace_singleton(
        &mut self,
        handle: OrderHandle,
        idx: u32,
        side: Side,
        level: usize,
        price: Price,
        qty: Qty,
    ) -> Result<MatchResult, BookError> {
        let pos = idx as usize;
        let old_side = self.pool.nodes[pos].side;
        let old_level = self.pool.nodes[pos].level as usize;

        if old_side == side {
            if old_level == level {
                self.write_resting_node(idx, side, level, price, qty);
                return Ok(MatchResult {
                    filled_qty: 0,
                    traded_count: 0,
                    resting: Some(handle),
                });
            }

            {
                let (book, _) = self.parts_mut_for_side(side);
                book.replace_singleton_level(old_level, level, idx);
            }

            self.write_resting_node(idx, side, level, price, qty);

            return Ok(MatchResult {
                filled_qty: 0,
                traded_count: 0,
                resting: Some(handle),
            });
        }

        {
            let (book, _) = self.parts_mut_for_side(old_side);
            let level_ref = &mut book.levels[old_level];
            debug_assert_eq!(level_ref.head, idx);
            debug_assert_eq!(level_ref.tail, idx);
            level_ref.head = NONE_IDX;
            level_ref.tail = NONE_IDX;
            book.occupied.clear_to_empty(old_level);
            book.occupied_levels = 0;
            book.best = NONE_LEVEL;
        }

        self.write_resting_node(idx, side, level, price, qty);

        {
            let (book, _) = self.parts_mut_for_side(side);
            let level_ref = &mut book.levels[level];
            debug_assert_eq!(level_ref.head, NONE_IDX);
            debug_assert_eq!(level_ref.tail, NONE_IDX);
            level_ref.head = idx;
            level_ref.tail = idx;
            book.occupied.set_from_empty(level);
            book.occupied_levels = 1;
            book.best = level;
        }

        Ok(MatchResult {
            filled_qty: 0,
            traded_count: 0,
            resting: Some(handle),
        })
    }

    pub fn cancel(&mut self, handle: OrderHandle) -> Result<CancelResult, BookError> {
        let idx = self.resolve_handle(handle)?;
        let (side, _level_idx, price, qty) = self.detach_order(idx);

        self.pool.release(idx);

        Ok(CancelResult { price, qty, side })
    }

    pub fn reduce_qty(&mut self, handle: OrderHandle, delta: Qty) -> Result<Qty, BookError> {
        if delta == 0 {
            let idx = self.resolve_handle(handle)?;
            return Ok(self.pool.nodes[idx as usize].qty);
        }

        let idx = self.resolve_handle(handle)?;
        let current = self.pool.nodes[idx as usize].qty;
        if delta >= current {
            self.cancel(handle)?;
            return Ok(0);
        }

        let node = &mut self.pool.nodes[idx as usize];
        node.qty = current - delta;
        Ok(node.qty)
    }

    pub fn set_qty(&mut self, handle: OrderHandle, new_qty: Qty) -> Result<Qty, BookError> {
        if new_qty == 0 {
            self.cancel(handle)?;
            return Ok(0);
        }

        let idx = self.resolve_handle(handle)?;
        self.pool.nodes[idx as usize].qty = new_qty;
        Ok(new_qty)
    }

    fn pop_head(&mut self, side: Side, level_idx: usize) {
        let (book, pool) = self.parts_mut_for_side(side);
        let level_ref = &mut book.levels[level_idx];
        let head = level_ref.head;
        debug_assert_ne!(head, NONE_IDX);

        if level_ref.tail == head {
            level_ref.head = NONE_IDX;
            level_ref.tail = NONE_IDX;
            match side {
                Side::Buy => book.mark_empty_buy(level_idx),
                Side::Sell => book.mark_empty_sell(level_idx),
            }
        } else {
            let next = pool.nodes[head as usize].next;
            level_ref.head = next;
            if next == NONE_IDX {
                level_ref.tail = NONE_IDX;
            } else {
                pool.nodes[next as usize].prev = NONE_IDX;
            }
        }
        pool.release(head);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn book() -> OrderBook {
        OrderBook::new(BookConfig {
            min_price: 90,
            max_price: 110,
            max_orders: 32,
        })
        .unwrap()
    }

    #[test]
    fn matches_fifo_at_best_price() {
        let mut book = book();
        let mut sink = Vec::new();

        let h1 = book
            .place_limit(Side::Sell, 100, 3, &mut NoopSink)
            .unwrap()
            .resting
            .unwrap();
        let h2 = book
            .place_limit(Side::Sell, 100, 2, &mut NoopSink)
            .unwrap()
            .resting
            .unwrap();
        let h3 = book
            .place_limit(Side::Sell, 101, 4, &mut NoopSink)
            .unwrap()
            .resting
            .unwrap();

        let result = book.place_limit(Side::Buy, 101, 6, &mut sink).unwrap();
        assert_eq!(result.filled_qty, 6);
        assert_eq!(result.traded_count, 3);
        assert_eq!(result.resting, None);
        assert_eq!(sink.len(), 3);
        assert_eq!(sink[0].maker, h1);
        assert_eq!(sink[0].price, 100);
        assert_eq!(sink[0].qty, 3);
        assert_eq!(sink[1].maker, h2);
        assert_eq!(sink[1].price, 100);
        assert_eq!(sink[1].qty, 2);
        assert_eq!(sink[2].maker, h3);
        assert_eq!(sink[2].price, 101);
        assert_eq!(sink[2].qty, 1);
        assert_eq!(book.best_ask(), Some(101));
        assert_eq!(book.resting_orders(), 1);
        assert_eq!(book.reduce_qty(h3, 0).unwrap(), 3);
    }

    #[test]
    fn cancel_invalidates_handle() {
        let mut book = book();
        let handle = book
            .place_limit(Side::Buy, 95, 5, &mut NoopSink)
            .unwrap()
            .resting
            .unwrap();
        assert_eq!(book.best_bid(), Some(95));
        let cancelled = book.cancel(handle).unwrap();
        assert_eq!(cancelled.price, 95);
        assert_eq!(cancelled.qty, 5);
        assert_eq!(cancelled.side, Side::Buy);
        assert!(matches!(
            book.cancel(handle),
            Err(BookError::InvalidHandle) | Err(BookError::StaleHandle)
        ));
        assert_eq!(book.best_bid(), None);
        assert_eq!(book.resting_orders(), 0);
    }

    #[test]
    fn best_ask_skips_sparse_empty_gaps() {
        let mut book = OrderBook::new(BookConfig {
            min_price: 1,
            max_price: 130,
            max_orders: 8,
        })
        .unwrap();

        let low = book
            .place_limit(Side::Sell, 1, 1, &mut NoopSink)
            .unwrap()
            .resting
            .unwrap();
        let high = book
            .place_limit(Side::Sell, 129, 1, &mut NoopSink)
            .unwrap()
            .resting
            .unwrap();

        assert_eq!(book.best_ask(), Some(1));
        book.cancel(low).unwrap();
        assert_eq!(book.best_ask(), Some(129));
        book.cancel(high).unwrap();
        assert_eq!(book.best_ask(), None);
    }

    #[test]
    fn best_bid_skips_sparse_empty_gaps() {
        let mut book = OrderBook::new(BookConfig {
            min_price: 1,
            max_price: 130,
            max_orders: 8,
        })
        .unwrap();

        let high = book
            .place_limit(Side::Buy, 130, 1, &mut NoopSink)
            .unwrap()
            .resting
            .unwrap();
        let low = book
            .place_limit(Side::Buy, 2, 1, &mut NoopSink)
            .unwrap()
            .resting
            .unwrap();

        assert_eq!(book.best_bid(), Some(130));
        book.cancel(high).unwrap();
        assert_eq!(book.best_bid(), Some(2));
        book.cancel(low).unwrap();
        assert_eq!(book.best_bid(), None);
    }

    #[test]
    fn reduce_and_amend_work() {
        let mut book = book();
        let handle = book
            .place_limit(Side::Sell, 105, 8, &mut NoopSink)
            .unwrap()
            .resting
            .unwrap();

        assert_eq!(book.reduce_qty(handle, 3).unwrap(), 5);
        assert_eq!(book.set_qty(handle, 9).unwrap(), 9);

        let mut trades = Vec::new();
        let result = book.place_limit(Side::Buy, 105, 9, &mut trades).unwrap();
        assert_eq!(result.filled_qty, 9);
        assert_eq!(result.traded_count, 1);
        assert_eq!(result.resting, None);
        assert_eq!(book.best_ask(), None);
    }

    #[test]
    fn replace_limit_amends_in_place_and_keeps_handle() {
        let mut book = book();
        let handle = book
            .place_limit(Side::Buy, 95, 5, &mut NoopSink)
            .unwrap()
            .resting
            .unwrap();

        let mut trades = Vec::new();
        let result = book
            .replace_limit(handle, Side::Buy, 96, 7, &mut trades)
            .unwrap();

        assert_eq!(result.filled_qty, 0);
        assert_eq!(result.traded_count, 0);
        assert_eq!(result.resting, Some(handle));
        assert_eq!(book.best_bid(), Some(96));
        assert_eq!(book.resting_orders(), 1);
        assert_eq!(book.cancel(handle).unwrap().price, 96);
    }

    #[test]
    fn replace_limit_same_level_updates_quantity_without_churn() {
        let mut book = book();
        let handle = book
            .place_limit(Side::Buy, 95, 5, &mut NoopSink)
            .unwrap()
            .resting
            .unwrap();

        let result = book
            .replace_limit(handle, Side::Buy, 95, 7, &mut NoopSink)
            .unwrap();

        assert_eq!(result.filled_qty, 0);
        assert_eq!(result.traded_count, 0);
        assert_eq!(result.resting, Some(handle));
        assert_eq!(book.best_bid(), Some(95));
        assert_eq!(book.resting_orders(), 1);
        assert_eq!(book.set_qty(handle, 11).unwrap(), 11);
        assert_eq!(book.cancel(handle).unwrap().price, 95);
    }

    #[test]
    fn replace_limit_same_level_preserves_fifo_priority() {
        let mut book = book();
        let mut trades = Vec::new();

        let first = book
            .place_limit(Side::Buy, 95, 3, &mut NoopSink)
            .unwrap()
            .resting
            .unwrap();
        let second = book
            .place_limit(Side::Buy, 95, 4, &mut NoopSink)
            .unwrap()
            .resting
            .unwrap();

        let result = book
            .replace_limit(first, Side::Buy, 95, 7, &mut NoopSink)
            .unwrap();
        assert_eq!(result.resting, Some(first));
        assert_eq!(book.resting_orders(), 2);

        let match_result = book.place_limit(Side::Sell, 95, 3, &mut trades).unwrap();
        assert_eq!(match_result.filled_qty, 3);
        assert_eq!(match_result.traded_count, 1);
        assert_eq!(trades.len(), 1);
        assert_eq!(trades[0].maker, first);
        assert_eq!(book.best_bid(), Some(95));
        assert_eq!(book.reduce_qty(first, 0).unwrap(), 4);
        assert_eq!(book.cancel(second).unwrap().price, 95);
    }

    #[test]
    fn replace_limit_can_switch_sides_for_singleton() {
        let mut book = book();
        let handle = book
            .place_limit(Side::Buy, 95, 5, &mut NoopSink)
            .unwrap()
            .resting
            .unwrap();

        let result = book
            .replace_limit(handle, Side::Sell, 105, 7, &mut NoopSink)
            .unwrap();

        assert_eq!(result.filled_qty, 0);
        assert_eq!(result.traded_count, 0);
        assert_eq!(result.resting, Some(handle));
        assert_eq!(book.best_bid(), None);
        assert_eq!(book.best_ask(), Some(105));
        assert_eq!(book.cancel(handle).unwrap().side, Side::Sell);
    }

    #[test]
    fn replace_limit_can_switch_sides_with_resting_peers() {
        let mut book = book();
        let support = book
            .place_limit(Side::Buy, 100, 4, &mut NoopSink)
            .unwrap()
            .resting
            .unwrap();
        let handle = book
            .place_limit(Side::Buy, 95, 5, &mut NoopSink)
            .unwrap()
            .resting
            .unwrap();

        let first = book
            .replace_limit(handle, Side::Sell, 110, 7, &mut NoopSink)
            .unwrap();
        assert_eq!(first.filled_qty, 0);
        assert_eq!(first.traded_count, 0);
        assert_eq!(first.resting, Some(handle));
        assert_eq!(book.best_bid(), Some(100));
        assert_eq!(book.best_ask(), Some(110));

        let second = book
            .replace_limit(handle, Side::Buy, 90, 9, &mut NoopSink)
            .unwrap();
        assert_eq!(second.filled_qty, 0);
        assert_eq!(second.traded_count, 0);
        assert_eq!(second.resting, Some(handle));
        assert_eq!(book.best_bid(), Some(100));
        assert_eq!(book.best_ask(), None);
        assert_eq!(book.cancel(handle).unwrap().side, Side::Buy);
        assert_eq!(book.cancel(support).unwrap().price, 100);
    }

    #[test]
    fn rejects_out_of_range_price() {
        let mut book = book();
        let err = book
            .place_limit(Side::Buy, 200, 1, &mut NoopSink)
            .unwrap_err();
        assert_eq!(err, BookError::PriceOutOfRange);
    }
}
