use std::{error::Error, fmt, hash::Hash};

use ahash::AHashMap;

use crate::{
    BookError, CancelResult, MatchResult, OrderBook, OrderHandle, Price, Qty, Side, Trade,
    TradeSink,
};

pub type ExternalOrderId = u64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SubmitResult {
    pub filled_qty: Qty,
    pub traded_count: u32,
    pub resting: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdapterError {
    DuplicateOrderId,
    UnknownOrderId,
    Core(BookError),
}

impl fmt::Display for AdapterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateOrderId => f.write_str("duplicate external order id"),
            Self::UnknownOrderId => f.write_str("unknown external order id"),
            Self::Core(err) => write!(f, "{err}"),
        }
    }
}

impl Error for AdapterError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Core(err) => Some(err),
            _ => None,
        }
    }
}

impl From<BookError> for AdapterError {
    fn from(value: BookError) -> Self {
        Self::Core(value)
    }
}

#[derive(Clone, Copy, Debug)]
struct LiveOrder<Id> {
    external_id: Id,
    handle: OrderHandle,
    remaining_qty: Qty,
}

pub struct MappedOrderBook<Id = ExternalOrderId>
where
    Id: Hash + Eq + Copy,
{
    book: OrderBook,
    by_id: AHashMap<Id, u32>,
    live_by_handle: Vec<Option<LiveOrder<Id>>>,
}

impl<Id> MappedOrderBook<Id>
where
    Id: Hash + Eq + Copy,
{
    pub fn new(book: OrderBook) -> Self {
        Self::with_capacity(book, 0)
    }

    pub fn with_capacity(book: OrderBook, capacity: usize) -> Self {
        Self {
            book,
            by_id: AHashMap::with_capacity(capacity),
            live_by_handle: Vec::with_capacity(capacity),
        }
    }

    pub fn into_inner(self) -> OrderBook {
        self.book
    }

    #[inline(always)]
    fn ensure_live_slot(&mut self, slot: usize) {
        if slot >= self.live_by_handle.len() {
            self.live_by_handle.resize_with(slot + 1, || None);
        }
    }

    #[inline(always)]
    fn store_live(&mut self, order_id: Id, live: LiveOrder<Id>) {
        let slot = live.handle.index() as usize;
        self.ensure_live_slot(slot);
        self.live_by_handle[slot] = Some(live);
        self.by_id.insert(order_id, slot as u32);
    }

    #[inline(always)]
    fn live_slot(&self, order_id: Id) -> Result<usize, AdapterError> {
        self.by_id
            .get(&order_id)
            .copied()
            .map(|slot| slot as usize)
            .ok_or(AdapterError::UnknownOrderId)
    }

    #[inline(always)]
    fn live_from_slot(&self, slot: usize, order_id: Id) -> Result<LiveOrder<Id>, AdapterError> {
        debug_assert!(slot < self.live_by_handle.len());
        let live = unsafe { self.live_by_handle.get_unchecked(slot) };
        debug_assert!(live.is_some());
        let live = unsafe { live.as_ref().unwrap_unchecked() };
        debug_assert!(live.external_id == order_id);
        debug_assert!(live.handle.index() as usize == slot);
        Ok(*live)
    }

    #[inline(always)]
    fn live_handle_from_slot(
        &self,
        slot: usize,
        order_id: Id,
    ) -> Result<OrderHandle, AdapterError> {
        debug_assert!(slot < self.live_by_handle.len());
        let live = unsafe { self.live_by_handle.get_unchecked(slot) };
        debug_assert!(live.is_some());
        let live = unsafe { live.as_ref().unwrap_unchecked() };
        debug_assert!(live.external_id == order_id);
        debug_assert!(live.handle.index() as usize == slot);
        Ok(live.handle)
    }

    #[inline(always)]
    fn live_order(&self, order_id: Id) -> Result<(usize, LiveOrder<Id>), AdapterError> {
        let slot = self.live_slot(order_id)?;
        let live = self.live_from_slot(slot, order_id)?;
        debug_assert!(live.external_id == order_id);
        debug_assert!(live.handle.index() as usize == slot);
        Ok((slot, live))
    }

    #[inline(always)]
    fn remove_live(&mut self, order_id: Id, slot: usize) {
        if let Some(entry) = self.live_by_handle.get_mut(slot) {
            *entry = None;
        }
        self.by_id.remove(&order_id);
    }

    #[inline(always)]
    fn update_live_qty(&mut self, order_id: Id, slot: usize, handle: OrderHandle, next: Qty) {
        if next == 0 {
            self.remove_live(order_id, slot);
            return;
        }

        if let Some(entry) = self.live_by_handle.get_mut(slot).and_then(Option::as_mut) {
            entry.remaining_qty = next;
            debug_assert!(entry.handle == handle);
            debug_assert!(entry.external_id == order_id);
        } else {
            self.by_id.remove(&order_id);
        }
    }

    #[inline(always)]
    fn refresh_live_after_replace(
        &mut self,
        order_id: Id,
        slot: usize,
        handle: OrderHandle,
        remaining_qty: Qty,
    ) {
        debug_assert!(slot < self.live_by_handle.len());
        let slot_entry = unsafe { self.live_by_handle.get_unchecked_mut(slot) };
        debug_assert!(slot_entry.is_some());
        let entry = unsafe { slot_entry.as_mut().unwrap_unchecked() };
        debug_assert!(entry.handle == handle);
        debug_assert!(entry.external_id == order_id);
        entry.remaining_qty = remaining_qty;
    }

    #[inline(always)]
    pub fn best_bid(&self) -> Option<Price> {
        self.book.best_bid()
    }

    #[inline(always)]
    pub fn best_ask(&self) -> Option<Price> {
        self.book.best_ask()
    }

    #[inline(always)]
    pub fn resting_orders(&self) -> usize {
        self.book.resting_orders()
    }

    #[inline(always)]
    pub fn live_qty(&self, order_id: Id) -> Option<Qty> {
        self.live_order(order_id).ok().map(|(_, live)| live.remaining_qty)
    }

    #[inline(always)]
    pub fn contains(&self, order_id: Id) -> bool {
        self.by_id.contains_key(&order_id)
    }

    pub fn submit_limit<S: TradeSink>(
        &mut self,
        order_id: Id,
        side: Side,
        price: Price,
        qty: Qty,
        sink: &mut S,
    ) -> Result<SubmitResult, AdapterError> {
        if self.by_id.contains_key(&order_id) {
            return Err(AdapterError::DuplicateOrderId);
        }

        let result: MatchResult = {
            let book = &mut self.book;
            let by_id = &mut self.by_id;
            let live_by_handle = &mut self.live_by_handle;
            let mut forwarding = ForwardingSink {
                downstream: sink,
                by_id,
                live_by_handle,
            };
            book.place_limit(side, price, qty, &mut forwarding)?
        };

        if let Some(handle) = result.resting {
            let live = LiveOrder {
                external_id: order_id,
                handle,
                remaining_qty: qty.saturating_sub(result.filled_qty),
            };
            self.store_live(order_id, live);
        }

        Ok(SubmitResult {
            filled_qty: result.filled_qty,
            traded_count: result.traded_count,
            resting: result.resting.is_some(),
        })
    }

    pub fn cancel(&mut self, order_id: Id) -> Result<CancelResult, AdapterError> {
        let slot = self.live_slot(order_id)?;
        let handle = self.live_handle_from_slot(slot, order_id)?;
        let result = self.book.cancel(handle)?;
        self.remove_live(order_id, slot);
        Ok(result)
    }

    pub fn reduce_qty(&mut self, order_id: Id, delta: Qty) -> Result<Qty, AdapterError> {
        let slot = self.live_slot(order_id)?;
        let handle = self.live_handle_from_slot(slot, order_id)?;
        let next = self.book.reduce_qty(handle, delta)?;
        self.update_live_qty(order_id, slot, handle, next);
        Ok(next)
    }

    pub fn set_qty(&mut self, order_id: Id, new_qty: Qty) -> Result<Qty, AdapterError> {
        let slot = self.live_slot(order_id)?;
        let handle = self.live_handle_from_slot(slot, order_id)?;
        let next = self.book.set_qty(handle, new_qty)?;
        self.update_live_qty(order_id, slot, handle, next);
        Ok(next)
    }

    /// Replace an existing external order id with a new limit order in place.
    ///
    /// The external id stays stable while the underlying core order is
    /// amended, re-matched, and optionally re-rested under the same handle.
    pub fn replace_limit<S: TradeSink>(
        &mut self,
        order_id: Id,
        side: Side,
        price: Price,
        qty: Qty,
        sink: &mut S,
    ) -> Result<SubmitResult, AdapterError> {
        let slot = self.live_slot(order_id)?;
        let handle = self.live_handle_from_slot(slot, order_id)?;

        let result: MatchResult = {
            let book = &mut self.book;
            let by_id = &mut self.by_id;
            let live_by_handle = &mut self.live_by_handle;
            let mut forwarding = ForwardingSink {
                downstream: sink,
                by_id,
                live_by_handle,
            };
            book.replace_limit(handle, side, price, qty, &mut forwarding)?
        };

        if result.resting.is_some() {
            self.refresh_live_after_replace(
                order_id,
                slot,
                handle,
                qty.saturating_sub(result.filled_qty),
            );
        } else {
            self.remove_live(order_id, slot);
        }

        Ok(SubmitResult {
            filled_qty: result.filled_qty,
            traded_count: result.traded_count,
            resting: result.resting.is_some(),
        })
    }
}

impl<Id> fmt::Debug for MappedOrderBook<Id>
where
    Id: Hash + Eq + Copy,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MappedOrderBook")
            .field("book", &self.book)
            .field("mapped_orders", &self.by_id.len())
            .field("live_slots", &self.live_by_handle.len())
            .finish()
    }
}

struct ForwardingSink<'a, S, Id>
where
    Id: Hash + Eq + Copy,
{
    downstream: &'a mut S,
    by_id: &'a mut AHashMap<Id, u32>,
    live_by_handle: &'a mut Vec<Option<LiveOrder<Id>>>,
}

impl<'a, S, Id> TradeSink for ForwardingSink<'a, S, Id>
where
    S: TradeSink,
    Id: Hash + Eq + Copy,
{
    fn record(&mut self, trade: Trade) {
        let slot = trade.maker.index() as usize;
        let mut remove_external_id = None;
        if let Some(live) = self.live_by_handle.get_mut(slot).and_then(Option::as_mut) {
            if trade.qty >= live.remaining_qty {
                remove_external_id = Some(live.external_id);
            } else {
                live.remaining_qty -= trade.qty;
            }
        }

        if let Some(external_id) = remove_external_id {
            self.by_id.remove(&external_id);
            if let Some(slot_entry) = self.live_by_handle.get_mut(slot) {
                *slot_entry = None;
            }
        }

        self.downstream.record(trade);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BookConfig, NoopSink};

    fn adapter() -> MappedOrderBook {
        MappedOrderBook::with_capacity(
            OrderBook::new(BookConfig {
                min_price: 90,
                max_price: 110,
                max_orders: 64,
            })
            .unwrap(),
            64,
        )
    }

    #[test]
    fn resting_order_is_mapped_and_cancellable_by_external_id() {
        let mut adapter = adapter();
        let mut sink = NoopSink;

        let result = adapter
            .submit_limit(42, Side::Buy, 95, 5, &mut sink)
            .unwrap();
        assert!(result.resting);
        assert_eq!(result.filled_qty, 0);
        assert_eq!(adapter.live_qty(42), Some(5));
        assert_eq!(adapter.best_bid(), Some(95));

        let cancelled = adapter.cancel(42).unwrap();
        assert_eq!(cancelled.price, 95);
        assert_eq!(cancelled.qty, 5);
        assert_eq!(adapter.live_qty(42), None);
        assert_eq!(adapter.resting_orders(), 0);
    }

    #[test]
    fn fully_filled_maker_order_is_removed_from_mapping() {
        let mut adapter = adapter();
        let mut sink = Vec::new();

        let maker = adapter
            .submit_limit(1, Side::Sell, 100, 3, &mut sink)
            .unwrap();
        assert!(maker.resting);
        assert_eq!(adapter.live_qty(1), Some(3));

        let taker = adapter
            .submit_limit(2, Side::Buy, 100, 3, &mut sink)
            .unwrap();
        assert!(!taker.resting);
        assert_eq!(taker.filled_qty, 3);
        assert_eq!(adapter.live_qty(1), None);
        assert_eq!(adapter.contains(1), false);
        assert_eq!(adapter.live_qty(2), None);
        assert_eq!(sink.len(), 1);
    }

    #[test]
    fn generic_adapter_accepts_u32_external_ids() {
        let mut adapter: MappedOrderBook<u32> = MappedOrderBook::with_capacity(
            OrderBook::new(BookConfig {
                min_price: 90,
                max_price: 110,
                max_orders: 16,
            })
            .unwrap(),
            16,
        );

        let mut sink = NoopSink;
        let submit = adapter
            .submit_limit(7u32, Side::Buy, 94, 2, &mut sink)
            .unwrap();
        assert!(submit.resting);
        assert_eq!(adapter.live_qty(7u32), Some(2));
        assert_eq!(adapter.cancel(7u32).unwrap().qty, 2);
    }

    #[test]
    fn replace_limit_keeps_external_id_and_updates_state() {
        let mut adapter = adapter();
        let mut sink = NoopSink;

        let submit = adapter
            .submit_limit(11, Side::Buy, 95, 5, &mut sink)
            .unwrap();
        assert!(submit.resting);
        assert_eq!(adapter.best_bid(), Some(95));
        assert_eq!(adapter.live_qty(11), Some(5));

        let replaced = adapter
            .replace_limit(11, Side::Buy, 96, 7, &mut sink)
            .unwrap();

        assert!(replaced.resting);
        assert_eq!(replaced.filled_qty, 0);
        assert_eq!(adapter.best_bid(), Some(96));
        assert_eq!(adapter.live_qty(11), Some(7));
        assert_eq!(adapter.resting_orders(), 1);
    }

    #[test]
    fn replace_limit_reprices_and_matches_in_place() {
        let mut adapter = adapter();
        let mut sink = Vec::new();

        adapter
            .submit_limit(21, Side::Sell, 100, 3, &mut sink)
            .unwrap();
        let submit = adapter
            .submit_limit(22, Side::Buy, 95, 5, &mut sink)
            .unwrap();
        assert!(submit.resting);
        assert_eq!(adapter.live_qty(22), Some(5));

        let replaced = adapter
            .replace_limit(22, Side::Buy, 100, 5, &mut sink)
            .unwrap();

        assert!(replaced.resting);
        assert_eq!(replaced.filled_qty, 3);
        assert_eq!(adapter.live_qty(21), None);
        assert_eq!(adapter.live_qty(22), Some(2));
        assert_eq!(adapter.best_bid(), Some(100));
        assert_eq!(adapter.resting_orders(), 1);
        assert_eq!(sink.len(), 1);
    }

    #[test]
    fn replace_limit_can_flip_sides_without_losing_mapping() {
        let mut adapter = adapter();
        let mut sink = NoopSink;

        let submit = adapter
            .submit_limit(31, Side::Buy, 95, 5, &mut sink)
            .unwrap();
        assert!(submit.resting);
        assert_eq!(adapter.live_qty(31), Some(5));

        let replaced = adapter
            .replace_limit(31, Side::Sell, 105, 7, &mut sink)
            .unwrap();

        assert!(replaced.resting);
        assert_eq!(replaced.filled_qty, 0);
        assert_eq!(adapter.best_ask(), Some(105));
        assert_eq!(adapter.live_qty(31), Some(7));
        assert_eq!(adapter.resting_orders(), 1);

        let flipped_back = adapter
            .replace_limit(31, Side::Buy, 94, 9, &mut sink)
            .unwrap();

        assert!(flipped_back.resting);
        assert_eq!(flipped_back.filled_qty, 0);
        assert_eq!(adapter.best_bid(), Some(94));
        assert_eq!(adapter.live_qty(31), Some(9));
        assert_eq!(adapter.resting_orders(), 1);
    }
}
