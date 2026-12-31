#![forbid(unsafe_code)]

//! Bounded order book (W12), integrated by W11 as the Normalizer's sole
//! internal book. One authoritative implementation of depth storage:
//! `contracts::Normalizer` holds a `BoundedOrderBook` per
//! `(stream, instrument)` key and derives every `UsableMark` from it;
//! there is no second mutable book in this crate.
//!
//! Semantics (reconciled with frozen contracts where W12's standalone
//! draft conflicted; public signatures are unchanged):
//! - Snapshot: levels with `qty == 0` are omitted; `qty < 0` and
//!   `price <= 0` reject; duplicate prices within one side reject;
//!   inputs above `MAX_INPUT_LEVELS_PER_SIDE` per side reject by
//!   pre-scan before any quadratic duplicate scan; input deeper than
//!   `MAX_DEPTH_LEVELS_PER_SIDE` is truncated to the best levels
//!   (frozen contracts behavior).
//! - Delta: `qty > 0` upserts, `qty == 0` removes, `qty < 0` rejects;
//!   duplicate price within one delta rejects; inserting a new price into
//!   a full side rejects with `CapacityOverflow` (W12 behavior).
//! - A crossed result (`best_bid >= best_ask`) rejects.
//! - Every rejection is atomic against the prior book: mutations are
//!   applied to a candidate copy and committed only on success.

pub use crate::contracts::DepthLevel;
use crate::contracts::{
    BookSide, PriceLevelInput, MAX_DEPTH_LEVELS_PER_SIDE, MAX_INPUT_LEVELS_PER_SIDE,
};
use core_types::{Price, Qty};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BookError {
    CrossedBook {
        best_bid: Price,
        best_ask: Price,
    },
    DuplicatePriceLevel {
        side: BookSide,
        price: Price,
    },
    CapacityOverflow,
    InvalidQuantity {
        price: Price,
        qty: Qty,
    },
    EmptyBook,
    InputTooLarge {
        side: BookSide,
        count: usize,
        limit: usize,
    },
    InvalidPrice {
        price: Price,
    },
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct BoundedOrderBook {
    bids: [DepthLevel; MAX_DEPTH_LEVELS_PER_SIDE],
    asks: [DepthLevel; MAX_DEPTH_LEVELS_PER_SIDE],
    bid_len: usize,
    ask_len: usize,
}

const ZERO_LEVEL: DepthLevel = DepthLevel {
    price: Price::ZERO,
    qty: Qty::ZERO,
};

impl Default for BoundedOrderBook {
    fn default() -> Self {
        Self::new()
    }
}

impl BoundedOrderBook {
    #[inline]
    pub const fn new() -> Self {
        Self {
            bids: [ZERO_LEVEL; MAX_DEPTH_LEVELS_PER_SIDE],
            asks: [ZERO_LEVEL; MAX_DEPTH_LEVELS_PER_SIDE],
            bid_len: 0,
            ask_len: 0,
        }
    }

    #[inline(always)]
    pub fn bid_len(&self) -> usize {
        self.bid_len
    }

    #[inline(always)]
    pub fn ask_len(&self) -> usize {
        self.ask_len
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.bid_len == 0 && self.ask_len == 0
    }

    #[inline(always)]
    pub fn best_bid(&self) -> Option<Price> {
        (self.bid_len > 0).then_some(self.bids[0].price)
    }

    #[inline(always)]
    pub fn best_ask(&self) -> Option<Price> {
        (self.ask_len > 0).then_some(self.asks[0].price)
    }

    #[inline(always)]
    pub fn bids(&self) -> &[DepthLevel] {
        &self.bids[..self.bid_len]
    }

    #[inline(always)]
    pub fn asks(&self) -> &[DepthLevel] {
        &self.asks[..self.ask_len]
    }

    fn find_bid_index(&self, price: Price) -> Option<usize> {
        self.bids[..self.bid_len]
            .iter()
            .position(|level| level.price == price)
    }

    fn find_ask_index(&self, price: Price) -> Option<usize> {
        self.asks[..self.ask_len]
            .iter()
            .position(|level| level.price == price)
    }

    fn insert_bid(&mut self, level: DepthLevel) -> Result<(), BookError> {
        if level.price.0 <= 0 {
            return Err(BookError::InvalidPrice { price: level.price });
        }
        if level.qty.0 <= 0 {
            return Err(BookError::InvalidQuantity {
                price: level.price,
                qty: level.qty,
            });
        }
        if let Some(idx) = self.find_bid_index(level.price) {
            self.bids[idx] = level;
            return Ok(());
        }
        if self.bid_len >= MAX_DEPTH_LEVELS_PER_SIDE {
            return Err(BookError::CapacityOverflow);
        }
        let idx = self.bids[..self.bid_len]
            .iter()
            .position(|existing| existing.price < level.price)
            .unwrap_or(self.bid_len);
        if idx < self.bid_len {
            self.bids[idx..=self.bid_len].rotate_right(1);
        }
        self.bids[idx] = level;
        self.bid_len += 1;
        Ok(())
    }

    fn insert_ask(&mut self, level: DepthLevel) -> Result<(), BookError> {
        if level.price.0 <= 0 {
            return Err(BookError::InvalidPrice { price: level.price });
        }
        if level.qty.0 <= 0 {
            return Err(BookError::InvalidQuantity {
                price: level.price,
                qty: level.qty,
            });
        }
        if let Some(idx) = self.find_ask_index(level.price) {
            self.asks[idx] = level;
            return Ok(());
        }
        if self.ask_len >= MAX_DEPTH_LEVELS_PER_SIDE {
            return Err(BookError::CapacityOverflow);
        }
        let idx = self.asks[..self.ask_len]
            .iter()
            .position(|existing| existing.price > level.price)
            .unwrap_or(self.ask_len);
        if idx < self.ask_len {
            self.asks[idx..=self.ask_len].rotate_right(1);
        }
        self.asks[idx] = level;
        self.ask_len += 1;
        Ok(())
    }

    fn remove_bid(&mut self, price: Price) {
        if let Some(idx) = self.find_bid_index(price) {
            if idx + 1 < self.bid_len {
                self.bids[idx..self.bid_len].rotate_left(1);
            }
            self.bids[self.bid_len - 1] = ZERO_LEVEL;
            self.bid_len -= 1;
        }
    }

    fn remove_ask(&mut self, price: Price) {
        if let Some(idx) = self.find_ask_index(price) {
            if idx + 1 < self.ask_len {
                self.asks[idx..self.ask_len].rotate_left(1);
            }
            self.asks[self.ask_len - 1] = ZERO_LEVEL;
            self.ask_len -= 1;
        }
    }

    fn check_crossed(&self) -> Result<(), BookError> {
        if let (Some(bid), Some(ask)) = (self.best_bid(), self.best_ask()) {
            if bid >= ask {
                return Err(BookError::CrossedBook {
                    best_bid: bid,
                    best_ask: ask,
                });
            }
        }
        Ok(())
    }

    fn build_snapshot_side(
        input: &[PriceLevelInput],
        is_bid: bool,
    ) -> Result<([DepthLevel; MAX_DEPTH_LEVELS_PER_SIDE], usize), BookError> {
        let side = if is_bid { BookSide::Bid } else { BookSide::Ask };
        if input.len() > MAX_INPUT_LEVELS_PER_SIDE {
            return Err(BookError::InputTooLarge {
                side,
                count: input.len(),
                limit: MAX_INPUT_LEVELS_PER_SIDE,
            });
        }
        if input.len() <= MAX_DEPTH_LEVELS_PER_SIDE {
            Self::build_snapshot_side_small(input, side, is_bid)
        } else {
            Self::build_snapshot_side_large(input, side, is_bid)
        }
    }

    fn build_snapshot_side_small(
        input: &[PriceLevelInput],
        side: BookSide,
        is_bid: bool,
    ) -> Result<([DepthLevel; MAX_DEPTH_LEVELS_PER_SIDE], usize), BookError> {
        let mut out = [ZERO_LEVEL; MAX_DEPTH_LEVELS_PER_SIDE];
        let mut len = 0usize;
        for raw in input {
            if raw.price_paise <= 0 {
                return Err(BookError::InvalidPrice { price: Price(raw.price_paise) });
            }
            if raw.qty_shares < 0 {
                return Err(BookError::InvalidQuantity {
                    price: Price(raw.price_paise),
                    qty: Qty(raw.qty_shares),
                });
            }
            if raw.qty_shares == 0 {
                continue;
            }
            let price = Price(raw.price_paise);
            if out[..len].iter().any(|seen| seen.price == price) {
                return Err(BookError::DuplicatePriceLevel { side, price });
            }
            let idx = if is_bid {
                out[..len].iter().position(|e| e.price < price).unwrap_or(len)
            } else {
                out[..len].iter().position(|e| e.price > price).unwrap_or(len)
            };
            if idx < len {
                out[idx..=len].rotate_right(1);
            }
            out[idx] = DepthLevel { price, qty: Qty(raw.qty_shares) };
            len += 1;
        }
        Ok((out, len))
    }

    #[inline(never)]
    fn build_snapshot_side_large(
        input: &[PriceLevelInput],
        side: BookSide,
        is_bid: bool,
    ) -> Result<([DepthLevel; MAX_DEPTH_LEVELS_PER_SIDE], usize), BookError> {
        let mut staging = [ZERO_LEVEL; MAX_INPUT_LEVELS_PER_SIDE];
        let mut len = 0usize;
        for raw in input {
            if raw.price_paise <= 0 {
                return Err(BookError::InvalidPrice { price: Price(raw.price_paise) });
            }
            if raw.qty_shares < 0 {
                return Err(BookError::InvalidQuantity {
                    price: Price(raw.price_paise),
                    qty: Qty(raw.qty_shares),
                });
            }
            if raw.qty_shares == 0 {
                continue;
            }
            let price = Price(raw.price_paise);
            if staging[..len].iter().any(|seen| seen.price == price) {
                return Err(BookError::DuplicatePriceLevel { side, price });
            }
            let slot = staging.get_mut(len).ok_or(BookError::InputTooLarge {
                side,
                count: input.len(),
                limit: MAX_INPUT_LEVELS_PER_SIDE,
            })?;
            *slot = DepthLevel { price, qty: Qty(raw.qty_shares) };
            len += 1;
        }
        if is_bid {
            staging[..len].sort_unstable_by(|a, b| b.price.cmp(&a.price));
        } else {
            staging[..len].sort_unstable_by(|a, b| a.price.cmp(&b.price));
        }
        let out_len = len.min(MAX_DEPTH_LEVELS_PER_SIDE);
        let mut out = [ZERO_LEVEL; MAX_DEPTH_LEVELS_PER_SIDE];
        out[..out_len].copy_from_slice(&staging[..out_len]);
        Ok((out, out_len))
    }

    fn check_delta_duplicates(input: &[PriceLevelInput], side: BookSide) -> Result<(), BookError> {
        for (i, a) in input.iter().enumerate() {
            for b in &input[i + 1..] {
                if a.price_paise == b.price_paise {
                    return Err(BookError::DuplicatePriceLevel {
                        side,
                        price: Price(a.price_paise),
                    });
                }
            }
        }
        Ok(())
    }

    pub fn apply_snapshot(
        &mut self,
        bids: &[PriceLevelInput],
        asks: &[PriceLevelInput],
    ) -> Result<(), BookError> {
        let (bid_levels, bid_len) = Self::build_snapshot_side(bids, true)?;
        let (ask_levels, ask_len) = Self::build_snapshot_side(asks, false)?;
        let mut candidate = Self::new();
        candidate.bids = bid_levels;
        candidate.asks = ask_levels;
        candidate.bid_len = bid_len;
        candidate.ask_len = ask_len;
        candidate.check_crossed()?;
        *self = candidate;
        Ok(())
    }

    pub fn apply_delta(
        &mut self,
        bids: &[PriceLevelInput],
        asks: &[PriceLevelInput],
    ) -> Result<(), BookError> {
        if bids.len() > MAX_INPUT_LEVELS_PER_SIDE {
            return Err(BookError::InputTooLarge {
                side: BookSide::Bid,
                count: bids.len(),
                limit: MAX_INPUT_LEVELS_PER_SIDE,
            });
        }
        if asks.len() > MAX_INPUT_LEVELS_PER_SIDE {
            return Err(BookError::InputTooLarge {
                side: BookSide::Ask,
                count: asks.len(),
                limit: MAX_INPUT_LEVELS_PER_SIDE,
            });
        }
        for level in bids.iter().chain(asks.iter()) {
            if level.price_paise <= 0 {
                return Err(BookError::InvalidPrice {
                    price: Price(level.price_paise),
                });
            }
            if level.qty_shares < 0 {
                return Err(BookError::InvalidQuantity {
                    price: Price(level.price_paise),
                    qty: Qty(level.qty_shares),
                });
            }
        }
        Self::check_delta_duplicates(bids, BookSide::Bid)?;
        Self::check_delta_duplicates(asks, BookSide::Ask)?;
        let mut candidate = *self;
        for level in bids {
            let price = Price(level.price_paise);
            if level.qty_shares < 0 {
                return Err(BookError::InvalidQuantity {
                    price,
                    qty: Qty(level.qty_shares),
                });
            }
            if level.qty_shares == 0 {
                candidate.remove_bid(price);
            } else {
                candidate.insert_bid(DepthLevel {
                    price,
                    qty: Qty(level.qty_shares),
                })?;
            }
        }
        for level in asks {
            let price = Price(level.price_paise);
            if level.qty_shares < 0 {
                return Err(BookError::InvalidQuantity {
                    price,
                    qty: Qty(level.qty_shares),
                });
            }
            if level.qty_shares == 0 {
                candidate.remove_ask(price);
            } else {
                candidate.insert_ask(DepthLevel {
                    price,
                    qty: Qty(level.qty_shares),
                })?;
            }
        }
        candidate.check_crossed()?;
        *self = candidate;
        Ok(())
    }

    pub fn mid_price(&self) -> Option<Price> {
        match (self.best_bid(), self.best_ask()) {
            (Some(bid), Some(ask)) => {
                let sum = (bid.0 as i128) + (ask.0 as i128);
                let mut quotient = sum / 2;
                if sum % 2 == 1 && quotient % 2 != 0 {
                    quotient += 1;
                }
                if quotient > 0 && quotient <= i64::MAX as i128 {
                    Some(Price(quotient as i64))
                } else {
                    None
                }
            }
            (Some(bid), None) => Some(bid),
            (None, Some(ask)) => Some(ask),
            (None, None) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::PriceLevelInput;

    fn level(p: i64, q: i64) -> PriceLevelInput {
        PriceLevelInput {
            price_paise: p,
            qty_shares: q,
        }
    }

    #[test]
    fn new_book_is_empty() {
        let book = BoundedOrderBook::new();
        assert_eq!(book.bid_len(), 0);
        assert_eq!(book.ask_len(), 0);
        assert!(book.is_empty());
        assert_eq!(book.best_bid(), None);
        assert_eq!(book.best_ask(), None);
        assert_eq!(book.mid_price(), None);
    }

    #[test]
    fn snapshot_creates_bids_and_asks_sorted() {
        let mut book = BoundedOrderBook::new();
        book.apply_snapshot(
            &[level(100_000, 10), level(99_900, 5), level(100_100, 3)],
            &[level(100_200, 7), level(100_150, 2)],
        )
        .unwrap();
        assert_eq!(book.bid_len(), 3);
        assert_eq!(book.ask_len(), 2);
        assert_eq!(book.best_bid(), Some(Price(100_100)));
        assert_eq!(book.best_ask(), Some(Price(100_150)));
        assert_eq!(book.mid_price(), Some(Price(100_125)));
    }

    #[test]
    fn snapshot_omits_zero_qty_levels() {
        let mut book = BoundedOrderBook::new();
        book.apply_snapshot(
            &[level(100_000, 10), level(99_900, 0), level(99_800, 5)],
            &[level(100_100, 0), level(100_200, 7)],
        )
        .unwrap();
        assert_eq!(book.bid_len(), 2);
        assert_eq!(book.ask_len(), 1);
        assert_eq!(book.best_bid(), Some(Price(100_000)));
        assert_eq!(book.best_ask(), Some(Price(100_200)));
    }

    #[test]
    fn duplicate_price_in_snapshot_rejected_atomically() {
        let mut book = BoundedOrderBook::new();
        let err = book
            .apply_snapshot(
                &[level(100_000, 10), level(100_000, 5)],
                &[level(100_100, 7)],
            )
            .unwrap_err();
        assert!(matches!(err, BookError::DuplicatePriceLevel { .. }));
        assert_eq!(book.bid_len(), 0);
        assert_eq!(book.ask_len(), 0);
    }

    #[test]
    fn failed_snapshot_preserves_prior_book() {
        let mut book = BoundedOrderBook::new();
        book.apply_snapshot(&[level(100_000, 10)], &[level(100_100, 7)])
            .unwrap();
        let err = book
            .apply_snapshot(&[level(100_100, 10)], &[level(100_000, 7)])
            .unwrap_err();
        assert!(matches!(err, BookError::CrossedBook { .. }));
        assert_eq!(
            book.bids(),
            &[DepthLevel {
                price: Price(100_000),
                qty: Qty(10)
            }]
        );
        assert_eq!(
            book.asks(),
            &[DepthLevel {
                price: Price(100_100),
                qty: Qty(7)
            }]
        );
    }

    #[test]
    fn crossed_snapshot_rejected_atomically() {
        let mut book = BoundedOrderBook::new();
        let err = book
            .apply_snapshot(&[level(100_100, 10)], &[level(100_000, 7)])
            .unwrap_err();
        assert!(matches!(err, BookError::CrossedBook { .. }));
        assert_eq!(book.bid_len(), 0);
        assert_eq!(book.ask_len(), 0);
    }

    #[test]
    fn delta_upsert_and_remove() {
        let mut book = BoundedOrderBook::new();
        book.apply_snapshot(
            &[level(100_000, 10), level(99_900, 5)],
            &[level(100_100, 7), level(100_200, 3)],
        )
        .unwrap();
        book.apply_delta(&[level(100_000, 15)], &[level(100_100, 0)])
            .unwrap();
        assert_eq!(book.bid_len(), 2);
        assert_eq!(book.ask_len(), 1);
        assert_eq!(book.bids()[0].qty, Qty(15));
        assert_eq!(book.asks()[0].price, Price(100_200));
    }

    #[test]
    fn delta_negative_qty_rejected_atomically() {
        let mut book = BoundedOrderBook::new();
        book.apply_snapshot(&[level(100_000, 10)], &[level(100_100, 7)])
            .unwrap();
        let err = book.apply_delta(&[level(100_000, -5)], &[]).unwrap_err();
        assert!(matches!(err, BookError::InvalidQuantity { .. }));
        assert_eq!(book.bids()[0].qty, Qty(10));
    }

    #[test]
    fn delta_insert_new_level_maintains_sort() {
        let mut book = BoundedOrderBook::new();
        book.apply_snapshot(&[level(100_000, 10)], &[level(100_100, 7)])
            .unwrap();
        book.apply_delta(&[level(100_050, 3)], &[level(100_080, 2)])
            .unwrap();
        assert_eq!(book.bid_len(), 2);
        assert_eq!(book.ask_len(), 2);
        assert_eq!(book.bids()[0].price, Price(100_050));
        assert_eq!(book.bids()[1].price, Price(100_000));
        assert_eq!(book.asks()[0].price, Price(100_080));
        assert_eq!(book.asks()[1].price, Price(100_100));
    }

    #[test]
    fn capacity_overflow_rejected() {
        let mut book = BoundedOrderBook::new();
        let bids: Vec<PriceLevelInput> = (0..MAX_DEPTH_LEVELS_PER_SIDE)
            .map(|i| level(100_000 + i as i64, 1))
            .collect();
        let asks: Vec<PriceLevelInput> = (0..MAX_DEPTH_LEVELS_PER_SIDE)
            .map(|i| level(101_000 + i as i64, 1))
            .collect();
        book.apply_snapshot(&bids, &asks).unwrap();
        assert_eq!(book.bid_len(), MAX_DEPTH_LEVELS_PER_SIDE);
        let err = book.apply_delta(&[level(99_999, 1)], &[]).unwrap_err();
        assert!(matches!(err, BookError::CapacityOverflow));
        assert_eq!(book.bid_len(), MAX_DEPTH_LEVELS_PER_SIDE);
    }

    #[test]
    fn mid_price_half_even_rounding() {
        let mut book = BoundedOrderBook::new();
        book.apply_snapshot(&[level(100_001, 10)], &[level(100_002, 7)])
            .unwrap();
        assert_eq!(book.mid_price(), Some(Price(100_002)));
        book.apply_snapshot(&[level(100_000, 10)], &[level(100_003, 7)])
            .unwrap();
        assert_eq!(book.mid_price(), Some(Price(100_002)));
    }

    #[test]
    fn mid_price_single_sided() {
        let mut book = BoundedOrderBook::new();
        book.apply_snapshot(&[level(100_000, 10)], &[]).unwrap();
        assert_eq!(book.mid_price(), Some(Price(100_000)));
        book.apply_snapshot(&[], &[level(100_100, 7)]).unwrap();
        assert_eq!(book.mid_price(), Some(Price(100_100)));
    }

    #[test]
    fn remove_nonexistent_level_noop() {
        let mut book = BoundedOrderBook::new();
        book.apply_snapshot(&[level(100_000, 10)], &[level(100_100, 7)])
            .unwrap();
        book.apply_delta(&[level(99_999, 0)], &[level(100_200, 0)])
            .unwrap();
        assert_eq!(book.bid_len(), 1);
        assert_eq!(book.ask_len(), 1);
    }

    #[test]
    fn update_existing_level_qty() {
        let mut book = BoundedOrderBook::new();
        book.apply_snapshot(&[level(100_000, 10)], &[level(100_100, 7)])
            .unwrap();
        book.apply_delta(&[level(100_000, 20)], &[level(100_100, 15)])
            .unwrap();
        assert_eq!(book.bids()[0].qty, Qty(20));
        assert_eq!(book.asks()[0].qty, Qty(15));
    }

    #[test]
    fn crossed_after_delta_rejected_atomically() {
        // Corrected W12 test data: a bid at the ask (100_100 >= 100_100)
        // crosses; the original 100_090 did not cross ask 100_100.
        let mut book = BoundedOrderBook::new();
        book.apply_snapshot(&[level(100_000, 10)], &[level(100_100, 7)])
            .unwrap();
        let err = book.apply_delta(&[level(100_100, 5)], &[]).unwrap_err();
        assert!(matches!(err, BookError::CrossedBook { .. }));
        assert_eq!(book.bids()[0].price, Price(100_000));
        assert_eq!(book.bids()[0].qty, Qty(10));
    }

    #[test]
    fn duplicate_in_delta_rejected_atomically() {
        let mut book = BoundedOrderBook::new();
        book.apply_snapshot(&[level(100_000, 10)], &[level(100_100, 7)])
            .unwrap();
        let err = book
            .apply_delta(&[level(99_900, 5), level(99_900, 3)], &[])
            .unwrap_err();
        assert!(matches!(err, BookError::DuplicatePriceLevel { .. }));
        assert_eq!(book.bid_len(), 1);
        assert_eq!(book.bids()[0].price, Price(100_000));
    }

    #[test]
    fn bounded_depth_truncation() {
        let mut book = BoundedOrderBook::new();
        let bids: Vec<PriceLevelInput> = (0..15).map(|i| level(100_000 + i as i64, 1)).collect();
        book.apply_snapshot(&bids, &[level(101_000, 1)]).unwrap();
        assert_eq!(book.bid_len(), MAX_DEPTH_LEVELS_PER_SIDE);
        assert_eq!(book.bids()[0].price, Price(100_014));
        assert_eq!(
            book.bids()[MAX_DEPTH_LEVELS_PER_SIDE - 1].price,
            Price(100_005)
        );
    }

    #[test]
    fn snapshot_negative_qty_and_nonpositive_price_rejected_atomically() {
        let mut book = BoundedOrderBook::new();
        book.apply_snapshot(&[level(100_000, 10)], &[level(100_100, 7)])
            .unwrap();
        let err = book.apply_snapshot(&[level(99_000, -1)], &[]).unwrap_err();
        assert!(matches!(err, BookError::InvalidQuantity { .. }));
        assert_eq!(book.best_bid(), Some(Price(100_000)));
        for bad_price in [0, -100] {
            let err = book
                .apply_snapshot(&[level(bad_price, 1)], &[])
                .unwrap_err();
            assert!(matches!(err, BookError::InvalidPrice { .. }));
            assert_eq!(book.best_bid(), Some(Price(100_000)));
        }
        let err = book.apply_delta(&[level(0, 1)], &[]).unwrap_err();
        assert!(matches!(err, BookError::InvalidPrice { .. }));
        assert_eq!(book.best_bid(), Some(Price(100_000)));
    }

    #[test]
    fn oversized_inputs_rejected_pre_scan_before_duplicate_check() {
        let mut book = BoundedOrderBook::new();
        let bids = vec![level(100_000, 1); MAX_INPUT_LEVELS_PER_SIDE + 1];
        let err = book.apply_snapshot(&bids, &[]).unwrap_err();
        assert!(matches!(
            err,
            BookError::InputTooLarge {
                side: crate::contracts::BookSide::Bid,
                ..
            }
        ));
        assert!(book.is_empty());
        let err = book.apply_delta(&bids, &[]).unwrap_err();
        assert!(matches!(err, BookError::InputTooLarge { .. }));
        assert!(book.is_empty());
    }

    #[test]
    fn snapshot_large_dup_beyond_top_10_rejected() {
        let mut book = BoundedOrderBook::new();
        book.apply_snapshot(&[level(100_000, 10)], &[level(100_100, 7)]).unwrap();
        let prior_bids = book.bids().to_vec();
        let prior_asks = book.asks().to_vec();
        let mut bids: Vec<PriceLevelInput> = Vec::with_capacity(MAX_INPUT_LEVELS_PER_SIDE);
        for i in 0..MAX_INPUT_LEVELS_PER_SIDE {
            bids.push(level(90_000 + i as i64, 1));
        }
        bids[1000] = level(90_000 + 500, 1);
        let err = book.apply_snapshot(&bids, &[]).unwrap_err();
        assert!(matches!(err, BookError::DuplicatePriceLevel { .. }));
        assert_eq!(book.bids(), prior_bids.as_slice());
        assert_eq!(book.asks(), prior_asks.as_slice());
    }

    #[test]
    fn snapshot_duplicate_zero_qty_ignored_and_error_precedence_preserved() {
        let res = BoundedOrderBook::build_snapshot_side(&[level(50_000, 0), level(50_000, 0)], true);
        assert!(res.is_ok());
        assert_eq!(res.unwrap().1, 0);
        let mut large_zero: Vec<PriceLevelInput> = vec![level(50_000, 0), level(50_000, 0)];
        for i in 0..10 {
            large_zero.push(level(60_000 + i as i64, 1));
        }
        let res = BoundedOrderBook::build_snapshot_side(&large_zero, true);
        assert!(res.is_ok());
        assert_eq!(res.unwrap().1, 10);
        let err = BoundedOrderBook::build_snapshot_side(
            &[level(50_000, 5), level(50_000, 5), level(0, 1)],
            true,
        ).unwrap_err();
        assert!(matches!(err, BookError::DuplicatePriceLevel { .. }));
        let err = BoundedOrderBook::build_snapshot_side(
            &[level(50_000, 5), level(0, 1), level(50_000, 5)],
            true,
        ).unwrap_err();
        assert!(matches!(err, BookError::InvalidPrice { .. }));
        let mut large_dup: Vec<PriceLevelInput> = vec![level(50_000, 5), level(50_000, 5)];
        for i in 0..10 {
            large_dup.push(level(60_000 + i as i64, 1));
        }
        large_dup.push(level(0, 1));
        let err = BoundedOrderBook::build_snapshot_side(&large_dup, true).unwrap_err();
        assert!(matches!(err, BookError::DuplicatePriceLevel { .. }));
        let mut large_inv: Vec<PriceLevelInput> = vec![level(50_000, 5), level(0, 1), level(50_000, 5)];
        for i in 0..10 {
            large_inv.push(level(60_000 + i as i64, 1));
        }
        let err = BoundedOrderBook::build_snapshot_side(&large_inv, true).unwrap_err();
        assert!(matches!(err, BookError::InvalidPrice { .. }));
    }

    #[test]
    fn snapshot_seeded_parity_small_and_large() {
        struct SplitMix64 { state: u64 }
        impl SplitMix64 {
            fn new(seed: u64) -> Self { Self { state: seed } }
            fn next_u64(&mut self) -> u64 {
                self.state = self.state.wrapping_add(0x9E3779B97F4A7C15);
                let mut z = self.state;
                z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
                z ^ (z >> 31)
            }
        }
        fn reference_build_snapshot_side(
            input: &[PriceLevelInput],
            is_bid: bool,
        ) -> Result<([DepthLevel; MAX_DEPTH_LEVELS_PER_SIDE], usize), BookError> {
            let side = if is_bid { BookSide::Bid } else { BookSide::Ask };
            if input.len() > MAX_INPUT_LEVELS_PER_SIDE {
                return Err(BookError::InputTooLarge { side, count: input.len(), limit: MAX_INPUT_LEVELS_PER_SIDE });
            }
            let mut out: Vec<DepthLevel> = Vec::new();
            for raw in input {
                if raw.price_paise <= 0 {
                    return Err(BookError::InvalidPrice { price: Price(raw.price_paise) });
                }
                if raw.qty_shares < 0 {
                    return Err(BookError::InvalidQuantity { price: Price(raw.price_paise), qty: Qty(raw.qty_shares) });
                }
                if raw.qty_shares == 0 {
                    continue;
                }
                let price = Price(raw.price_paise);
                if out.iter().any(|seen| seen.price == price) {
                    return Err(BookError::DuplicatePriceLevel { side, price });
                }
                out.push(DepthLevel { price, qty: Qty(raw.qty_shares) });
            }
            if is_bid {
                out.sort_unstable_by(|a, b| b.price.cmp(&a.price));
            } else {
                out.sort_unstable_by(|a, b| a.price.cmp(&b.price));
            }
            let out_len = out.len().min(MAX_DEPTH_LEVELS_PER_SIDE);
            let mut arr = [ZERO_LEVEL; MAX_DEPTH_LEVELS_PER_SIDE];
            arr[..out_len].copy_from_slice(&out[..out_len]);
            Ok((arr, out_len))
        }
        const LENGTHS: &[usize] = &[0, 1, 2, 5, 9, 10, 11, 12, 100, 500, 1023, 1024];
        for &len in LENGTHS {
            for seed in 1u64..=25 {
                let mut rng = SplitMix64::new(seed.wrapping_mul(len as u64 + 1));
                let mut input: Vec<PriceLevelInput> = Vec::with_capacity(len);
                for _ in 0..len {
                    let price_paise = match rng.next_u64() % 8 {
                        0 => 0i64,
                        1 => -1i64,
                        2 => -((rng.next_u64() as i64) % 1_000_000i64),
                        _ => (rng.next_u64() as i64) % 200 + 1,
                    };
                    let qty_shares = match rng.next_u64() % 8 {
                        0 => 0i64,
                        1 => -1i64,
                        2 => -((rng.next_u64() as i64) % 1_000_000i64),
                        _ => (rng.next_u64() as i64) % 50 + 1,
                    };
                    input.push(level(price_paise, qty_shares));
                }
                for i in 1..len {
                    if rng.next_u64() % 3 == 0 {
                        let src = (rng.next_u64() % i as u64) as usize;
                        input[i] = level(input[src].price_paise, input[src].qty_shares);
                    }
                }
                let is_bid = seed % 2 == 0;
                let result = BoundedOrderBook::build_snapshot_side(&input, is_bid);
                let expected = reference_build_snapshot_side(&input, is_bid);
                assert_eq!(result, expected, "len={} seed={} is_bid={}", len, seed, is_bid);
            }
        }
        let input: Vec<PriceLevelInput> = (0..1025).map(|i| level(100_000 + i as i64, 1)).collect();
        for is_bid in [true, false] {
            let err = BoundedOrderBook::build_snapshot_side(&input, is_bid).unwrap_err();
            assert!(matches!(err, BookError::InputTooLarge { .. }));
        }
    }
}
