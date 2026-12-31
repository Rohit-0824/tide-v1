#![forbid(unsafe_code)]

use crate::book::{BookError, BoundedOrderBook, DepthLevel};
use crate::contracts::{Price, MAX_DEPTH_LEVELS_PER_SIDE};
use core::fmt;
use serde::Serialize;

/// Maximum snapshots retained for bounded volatility computation.
pub const MAX_VOLATILITY_SNAPSHOTS: usize = 64;

const _: () = assert!(MAX_VOLATILITY_SNAPSHOTS <= 64);

/// Maximum update rate windows retained.
pub const MAX_UPDATE_RATE_WINDOWS: usize = 64;

/// Analytics error for unavailable or invalid computations.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AnalyticsError {
    /// Insufficient book depth (no bid or no ask).
    InsufficientDepth,
    /// Crossed or invalid book state.
    CrossedBook,
    /// No snapshots available for volatility.
    NoSnapshots,
    /// Not enough snapshots for volatility (need at least 2).
    InsufficientSnapshots { have: usize, need: usize },
    /// No update events recorded.
    NoUpdateEvents,
    /// Capacity overflow in bounded storage.
    CapacityOverflow,
    /// Zero or negative quantity in computation.
    InvalidQuantity,
    /// Division by zero in ratio computation.
    DivisionByZero,
    /// Non-positive price supplied to price history.
    InvalidPrice,
    /// Timestamp regression (decreasing source time).
    TimestampRegression,
    /// Arithmetic result not representable in the target integer type.
    ArithmeticOverflow,
}

impl fmt::Display for AnalyticsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InsufficientDepth => write!(f, "insufficient book depth for spread/mid"),
            Self::CrossedBook => write!(f, "crossed or invalid book"),
            Self::NoSnapshots => write!(f, "no snapshots available for volatility"),
            Self::InsufficientSnapshots { have, need } => {
                write!(
                    f,
                    "insufficient snapshots: have {have}, need at least {need}"
                )
            }
            Self::NoUpdateEvents => write!(f, "no update events recorded"),
            Self::CapacityOverflow => write!(f, "bounded storage capacity overflow"),
            Self::InvalidQuantity => write!(f, "zero or negative quantity"),
            Self::DivisionByZero => write!(f, "division by zero in ratio"),
            Self::InvalidPrice => write!(f, "non-positive price"),
            Self::TimestampRegression => write!(f, "timestamp regression"),
            Self::ArithmeticOverflow => write!(f, "arithmetic overflow"),
        }
    }
}

impl From<BookError> for AnalyticsError {
    fn from(err: BookError) -> Self {
        match err {
            BookError::CrossedBook { .. } => Self::CrossedBook,
            BookError::InvalidQuantity { .. } => Self::InvalidQuantity,
            BookError::CapacityOverflow => Self::CapacityOverflow,
            _ => Self::InsufficientDepth,
        }
    }
}

/// Spread in paise (bid-ask difference). Always non-negative when valid.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Spread {
    pub paise: i64,
}

impl Spread {
    #[inline]
    pub const fn new(paise: i64) -> Self {
        Self { paise }
    }

    #[inline]
    pub fn is_zero(&self) -> bool {
        self.paise == 0
    }
}

/// Mid price in paise. Returns None if book has no valid mid.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MidPrice {
    pub paise: i64,
}

impl MidPrice {
    #[inline]
    pub const fn new(paise: i64) -> Self {
        Self { paise }
    }
}

/// Spread expressed in basis points relative to mid price.
/// Computed as (spread_paise * 10000) / mid_paise using integer arithmetic.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SpreadBps {
    pub bps: i64,
}

impl SpreadBps {
    #[inline]
    pub const fn new(bps: i64) -> Self {
        Self { bps }
    }
}

/// Depth aggregate: total quantity across up to N levels on one side.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Depth {
    pub total_qty: i64,
    pub levels_count: usize,
}

impl Depth {
    #[inline]
    pub const fn new(total_qty: i64, levels_count: usize) -> Self {
        Self {
            total_qty,
            levels_count,
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.total_qty == 0
    }
}

/// Order book imbalance ratio: (bid_qty - ask_qty) / (bid_qty + ask_qty)
/// Returns value in range [-10000, 10000] representing -1.0 to +1.0 scaled by 10000.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Imbalance {
    pub ratio_bps: i64,
}

impl Imbalance {
    #[inline]
    pub const fn new(ratio_bps: i64) -> Self {
        Self { ratio_bps }
    }

    #[inline]
    pub fn is_neutral(&self) -> bool {
        self.ratio_bps == 0
    }

    #[inline]
    pub fn is_bid_heavy(&self) -> bool {
        self.ratio_bps > 0
    }

    #[inline]
    pub fn is_ask_heavy(&self) -> bool {
        self.ratio_bps < 0
    }
}

/// Bounded price history for deterministic volatility computation.
/// Stores up to MAX_VOLATILITY_SNAPSHOTS mid prices with their source timestamps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoundedPriceHistory {
    prices: [Option<Price>; MAX_VOLATILITY_SNAPSHOTS],
    timestamps: [Option<u64>; MAX_VOLATILITY_SNAPSHOTS],
    len: usize,
    head: usize,
    sq_returns: [u128; MAX_VOLATILITY_SNAPSHOTS],
    sum_sq_lo: u128,
    sum_sq_hi: u64,
    pair_overflow_mask: u64,
}

impl Default for BoundedPriceHistory {
    fn default() -> Self {
        Self::new()
    }
}

impl BoundedPriceHistory {
    #[inline]
    pub const fn new() -> Self {
        Self {
            prices: [const { None }; MAX_VOLATILITY_SNAPSHOTS],
            timestamps: [const { None }; MAX_VOLATILITY_SNAPSHOTS],
            len: 0,
            head: 0,
            sq_returns: [0; MAX_VOLATILITY_SNAPSHOTS],
            sum_sq_lo: 0,
            sum_sq_hi: 0,
            pair_overflow_mask: 0,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        MAX_VOLATILITY_SNAPSHOTS
    }

#[inline]
    fn pair_sq(p_prev: i64, p_curr: i64) -> Option<u128> {
        let prev = i128::from(p_prev);
        let curr = i128::from(p_curr);
        let scaled = (curr - prev).checked_mul(10_000)? / prev;
        let sq = scaled.checked_mul(scaled)?;
        u128::try_from(sq).ok()
    }

    #[inline]
    fn add_sq(&mut self, idx: usize, sq: Option<u128>) {
        let bit = 1u64 << idx;
        match sq {
            Some(val) => {
                self.sq_returns[idx] = val;
                self.pair_overflow_mask &= !bit;
                let (lo, carry) = self.sum_sq_lo.overflowing_add(val);
                self.sum_sq_lo = lo;
                self.sum_sq_hi += u64::from(carry);
            }
            None => {
                self.sq_returns[idx] = 0;
                self.pair_overflow_mask |= bit;
            }
        }
    }

    #[inline]
    fn remove_sq(&mut self, idx: usize) {
        let bit = 1u64 << idx;
        if (self.pair_overflow_mask & bit) != 0 {
            self.pair_overflow_mask &= !bit;
        } else {
            let val = self.sq_returns[idx];
            let (lo, borrow) = self.sum_sq_lo.overflowing_sub(val);
            self.sum_sq_lo = lo;
            self.sum_sq_hi -= u64::from(borrow);
            self.sq_returns[idx] = 0;
        }
    }

    /// Push a new mid price snapshot. Overwrites oldest when full (ring buffer).
    /// Rejects non-positive prices and decreasing timestamps (equal allowed);
    /// a rejected push leaves the history unchanged.
    pub fn push(&mut self, price: Price, source_time_ms: u64) -> Result<(), AnalyticsError> {
        if price.0 <= 0 {
            return Err(AnalyticsError::InvalidPrice);
        }
        if self.len > 0 {
            let last_idx = (self.head + self.len - 1) % MAX_VOLATILITY_SNAPSHOTS;
            if let Some(last_ts) = self.timestamps[last_idx] {
                if source_time_ms < last_ts {
                    return Err(AnalyticsError::TimestampRegression);
                }
            }
        }
        let prev_price = if self.len > 0 {
            let last_idx = (self.head + self.len - 1) % MAX_VOLATILITY_SNAPSHOTS;
            self.prices[last_idx]
        } else {
            None
        };
        if self.len == MAX_VOLATILITY_SNAPSHOTS {
            let evicted_pair_idx = (self.head + 1) % MAX_VOLATILITY_SNAPSHOTS;
            self.remove_sq(evicted_pair_idx);
            self.head = evicted_pair_idx;
        } else {
            self.len += 1;
        }
        let idx = (self.head + self.len - 1) % MAX_VOLATILITY_SNAPSHOTS;
        self.prices[idx] = Some(price);
        self.timestamps[idx] = Some(source_time_ms);
        if let Some(prev) = prev_price {
            let sq = Self::pair_sq(prev.0, price.0);
            self.add_sq(idx, sq);
        }
        Ok(())
    }

    /// Get all stored prices in chronological order (oldest first).
    pub fn prices(&self) -> Vec<Price> {
        let mut out = Vec::with_capacity(self.len);
        for i in 0..self.len {
            let idx = (self.head + i) % MAX_VOLATILITY_SNAPSHOTS;
            if let Some(price) = self.prices[idx] {
                out.push(price);
            }
        }
        out
    }

    /// Get all stored timestamps in chronological order.
    pub fn timestamps(&self) -> Vec<u64> {
        let mut out = Vec::with_capacity(self.len);
        for i in 0..self.len {
            let idx = (self.head + i) % MAX_VOLATILITY_SNAPSHOTS;
            if let Some(ts) = self.timestamps[idx] {
                out.push(ts);
            }
        }
        out
    }

    /// Clear all stored snapshots.
    pub fn clear(&mut self) {
        for i in 0..self.len {
            let idx = (self.head + i) % MAX_VOLATILITY_SNAPSHOTS;
            self.prices[idx] = None;
            self.timestamps[idx] = None;
            self.sq_returns[idx] = 0;
        }
        self.len = 0;
        self.head = 0;
        self.sum_sq_lo = 0;
        self.sum_sq_hi = 0;
        self.pair_overflow_mask = 0;
    }
}

/// Bounded update rate tracker: counts events per time window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoundedUpdateRate {
    counts: [u64; MAX_UPDATE_RATE_WINDOWS],
    window_starts: [u64; MAX_UPDATE_RATE_WINDOWS],
    len: usize,
    head: usize,
    window_ms: u64,
}

impl Default for BoundedUpdateRate {
    fn default() -> Self {
        Self::new(0)
    }
}

impl BoundedUpdateRate {
    /// Create a new update rate tracker with a fixed window size in milliseconds.
    pub fn new(window_ms: u64) -> Self {
        Self {
            counts: [0; MAX_UPDATE_RATE_WINDOWS],
            window_starts: [0; MAX_UPDATE_RATE_WINDOWS],
            len: 0,
            head: 0,
            window_ms,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        MAX_UPDATE_RATE_WINDOWS
    }

    #[inline]
    pub fn window_ms(&self) -> u64 {
        self.window_ms
    }

    /// Record an event at the given timestamp. Returns current events-per-window rate.
    pub fn record(&mut self, timestamp_ms: u64) -> Result<u64, AnalyticsError> {
        if self.window_ms == 0 {
            return Err(AnalyticsError::InvalidQuantity);
        }
        if self.len == 0 {
            self.window_starts[0] = timestamp_ms;
            self.counts[0] = 1;
            self.len = 1;
            return Ok(1);
        }

        let current_window_start =
            self.window_starts[(self.head + self.len - 1) % MAX_UPDATE_RATE_WINDOWS];

        if timestamp_ms < current_window_start {
            return Err(AnalyticsError::TimestampRegression);
        }

        if timestamp_ms - current_window_start < self.window_ms {
            let idx = (self.head + self.len - 1) % MAX_UPDATE_RATE_WINDOWS;
            self.counts[idx] = self.counts[idx].saturating_add(1);
            return Ok(self.counts[idx]);
        }

        let elapsed_windows = (timestamp_ms - current_window_start) / self.window_ms;
        let new_window_start = elapsed_windows
            .checked_mul(self.window_ms)
            .and_then(|advance| current_window_start.checked_add(advance))
            .ok_or(AnalyticsError::ArithmeticOverflow)?;
        if self.len == MAX_UPDATE_RATE_WINDOWS {
            self.head = (self.head + 1) % MAX_UPDATE_RATE_WINDOWS;
        } else {
            self.len += 1;
        }
        let idx = (self.head + self.len - 1) % MAX_UPDATE_RATE_WINDOWS;
        self.window_starts[idx] = new_window_start;
        self.counts[idx] = 1;
        Ok(1)
    }

    /// Get current window event count.
    pub fn current_count(&self) -> Option<u64> {
        if self.len == 0 {
            return None;
        }
        let idx = (self.head + self.len - 1) % MAX_UPDATE_RATE_WINDOWS;
        Some(self.counts[idx])
    }

    /// Get average events per window across all stored windows.
    pub fn average_rate(&self) -> Option<u64> {
        if self.len == 0 {
            return None;
        }
        let sum: u128 = (0..self.len)
            .map(|i| u128::from(self.counts[(self.head + i) % MAX_UPDATE_RATE_WINDOWS]))
            .sum();
        Some((sum / self.len as u128) as u64)
    }

    /// Get all window counts in chronological order.
    pub fn window_counts(&self) -> Vec<u64> {
        let mut out = Vec::with_capacity(self.len);
        for i in 0..self.len {
            out.push(self.counts[(self.head + i) % MAX_UPDATE_RATE_WINDOWS]);
        }
        out
    }

    /// Clear all stored windows.
    pub fn clear(&mut self) {
        self.len = 0;
        self.head = 0;
    }
}

/// Bounded deterministic volatility metric: root-mean-square (RMS) of
/// scaled per-observation returns, in basis points.
///
/// For each counted adjacent pair `(p_prev, p_curr)` the scaled return is
/// `r = (p_curr - p_prev) * 10000 / p_prev` (integer division). The metric
/// is `floor(sqrt(sum(r^2) / n))` over the counted pairs. It is NOT
/// annualized and NOT time-weighted: no sampling-interval justification
/// is available from this bounded history, so no per-year scaling is
/// presented. Numerator and denominator cover exactly the same pairs.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Volatility {
    pub rms_return_bps: i64,
}

impl Volatility {
    #[inline]
    pub const fn new(rms_return_bps: i64) -> Self {
        Self { rms_return_bps }
    }

    #[inline]
    pub fn is_zero(&self) -> bool {
        self.rms_return_bps == 0
    }
}

/// Complete book analytics snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BookAnalytics {
    pub spread: Option<Spread>,
    pub mid_price: Option<MidPrice>,
    pub spread_bps: Option<SpreadBps>,
    pub bid_depth: Option<Depth>,
    pub ask_depth: Option<Depth>,
    pub imbalance: Option<Imbalance>,
    pub volatility: Option<Volatility>,
    pub update_rate: Option<u64>,
}

impl Default for BookAnalytics {
    fn default() -> Self {
        Self {
            spread: None,
            mid_price: None,
            spread_bps: None,
            bid_depth: None,
            ask_depth: None,
            imbalance: None,
            volatility: None,
            update_rate: None,
        }
    }
}

/// Compute spread from book. Returns None if insufficient depth.
pub fn compute_spread(book: &BoundedOrderBook) -> Result<Option<Spread>, AnalyticsError> {
    match (book.best_bid(), book.best_ask()) {
        (Some(bid), Some(ask)) => {
            if bid >= ask {
                return Err(AnalyticsError::CrossedBook);
            }
            let paise = ask
                .0
                .checked_sub(bid.0)
                .ok_or(AnalyticsError::ArithmeticOverflow)?;
            Ok(Some(Spread::new(paise)))
        }
        _ => Ok(None),
    }
}

/// Compute mid price from book. Uses book's mid_price() which handles single-sided books.
pub fn compute_mid_price(book: &BoundedOrderBook) -> Result<Option<MidPrice>, AnalyticsError> {
    Ok(book.mid_price().map(|p| MidPrice::new(p.0)))
}

/// Compute spread in basis points relative to mid price.
pub fn compute_spread_bps(book: &BoundedOrderBook) -> Result<Option<SpreadBps>, AnalyticsError> {
    let spread = compute_spread(book)?;
    let mid = compute_mid_price(book)?;
    match (spread, mid) {
        (Some(s), Some(m)) if m.paise > 0 => {
            let bps = (s.paise as i128 * 10000) / m.paise as i128;
            let bps = i64::try_from(bps).map_err(|_| AnalyticsError::ArithmeticOverflow)?;
            Ok(Some(SpreadBps::new(bps)))
        }
        _ => Ok(None),
    }
}

/// Checked `i128` quantity total over the best `max_levels` levels
/// (capped at `MAX_DEPTH_LEVELS_PER_SIDE`). Negative quantities are
/// rejected; every addition is checked.
fn checked_total_qty(
    levels: &[DepthLevel],
    max_levels: usize,
) -> Result<(i128, usize), AnalyticsError> {
    let limit = max_levels.min(levels.len()).min(MAX_DEPTH_LEVELS_PER_SIDE);
    let mut total: i128 = 0;
    for level in &levels[..limit] {
        if level.qty.0 < 0 {
            return Err(AnalyticsError::InvalidQuantity);
        }
        total = total
            .checked_add(i128::from(level.qty.0))
            .ok_or(AnalyticsError::ArithmeticOverflow)?;
    }
    Ok((total, limit))
}

/// Compute depth aggregate for one side up to N levels.
/// Returns `ArithmeticOverflow` if the checked `i128` total is not
/// representable in the `i64` `Depth::total_qty` field.
pub fn compute_depth(levels: &[DepthLevel], max_levels: usize) -> Result<Depth, AnalyticsError> {
    let (total, limit) = checked_total_qty(levels, max_levels)?;
    let total_qty = i64::try_from(total).map_err(|_| AnalyticsError::ArithmeticOverflow)?;
    Ok(Depth::new(total_qty, limit))
}

/// Compute bid depth from book (best levels, in book order).
pub fn compute_bid_depth(
    book: &BoundedOrderBook,
    max_levels: usize,
) -> Result<Depth, AnalyticsError> {
    compute_depth(book.bids(), max_levels)
}

/// Compute ask depth from book (best levels, in book order).
pub fn compute_ask_depth(
    book: &BoundedOrderBook,
    max_levels: usize,
) -> Result<Depth, AnalyticsError> {
    compute_depth(book.asks(), max_levels)
}

/// Compute order book imbalance: (bid_qty - ask_qty) / (bid_qty + ask_qty) * 10000
/// Totals are accumulated in checked `i128`, so books whose quantities
/// exceed `i64` in aggregate still produce a correct ratio.
pub fn compute_imbalance(book: &BoundedOrderBook) -> Result<Option<Imbalance>, AnalyticsError> {
    let (bid_qty, _) = checked_total_qty(book.bids(), MAX_DEPTH_LEVELS_PER_SIDE)?;
    let (ask_qty, _) = checked_total_qty(book.asks(), MAX_DEPTH_LEVELS_PER_SIDE)?;

    let total = bid_qty
        .checked_add(ask_qty)
        .ok_or(AnalyticsError::ArithmeticOverflow)?;

    if total == 0 {
        return Ok(None);
    }

    let diff = bid_qty
        .checked_sub(ask_qty)
        .ok_or(AnalyticsError::ArithmeticOverflow)?;
    let ratio_bps = diff
        .checked_mul(10000)
        .ok_or(AnalyticsError::ArithmeticOverflow)?
        / total;
    let ratio_bps = i64::try_from(ratio_bps).map_err(|_| AnalyticsError::ArithmeticOverflow)?;
    Ok(Some(Imbalance::new(ratio_bps)))
}

/// Compute the bounded RMS-return metric (see `Volatility`).
/// Requires at least 2 snapshots. A pair is counted only when both
/// prices are positive; counted pairs contribute to BOTH the squared
/// sum and the pair count. Timestamps are validated at `push` time
/// (non-decreasing) but do not weight or scale the metric — it is a
/// per-observation measure, not an annualized one. Any unrepresentable
/// intermediate returns `ArithmeticOverflow` instead of panicking.
pub fn compute_volatility(
    history: &BoundedPriceHistory,
) -> Result<Option<Volatility>, AnalyticsError> {
    if history.len < 2 {
        return Err(AnalyticsError::InsufficientSnapshots {
            have: history.len,
            need: 2,
        });
    }
    if history.pair_overflow_mask != 0
        || history.sum_sq_hi != 0
        || history.sum_sq_lo > i128::MAX as u128
    {
        return Err(AnalyticsError::ArithmeticOverflow);
    }
    let sum_squared_returns = history.sum_sq_lo as i128;
    let valid_returns = (history.len - 1) as i128;
    let mean_squared = sum_squared_returns / valid_returns;
    let rms = integer_sqrt(mean_squared);
    let rms_bps = i64::try_from(rms).map_err(|_| AnalyticsError::ArithmeticOverflow)?;
    Ok(Some(Volatility::new(rms_bps)))
}

/// Integer square root (floor) for any `i128` input. Binary search
/// compares via division (`mid < n / mid`) so no squaring overflow is
/// possible; the search bound `2^64` exceeds `sqrt(i128::MAX)`.
fn integer_sqrt(n: i128) -> i128 {
    if n <= 0 {
        return 0;
    }
    let mut low: i128 = 1;
    let mut high: i128 = n.min(1i128 << 64);
    let mut ans: i128 = 0;
    while low <= high {
        let mid = low + (high - low) / 2;
        let q = n / mid;
        if mid == q {
            return mid;
        } else if mid < q {
            ans = mid;
            low = mid + 1;
        } else {
            high = mid - 1;
        }
    }
    ans
}

/// Compute all book analytics at once.
pub fn compute_book_analytics(
    book: &BoundedOrderBook,
    history: &BoundedPriceHistory,
    update_rate: &BoundedUpdateRate,
) -> BookAnalytics {
    let mut analytics = BookAnalytics::default();

    analytics.spread = compute_spread(book).ok().flatten();
    analytics.mid_price = compute_mid_price(book).ok().flatten();
    analytics.spread_bps = compute_spread_bps(book).ok().flatten();
    analytics.bid_depth = compute_bid_depth(book, MAX_DEPTH_LEVELS_PER_SIDE).ok();
    analytics.ask_depth = compute_ask_depth(book, MAX_DEPTH_LEVELS_PER_SIDE).ok();
    analytics.imbalance = compute_imbalance(book).ok().flatten();
    analytics.volatility = compute_volatility(history).ok().flatten();
    analytics.update_rate = update_rate.average_rate();

    analytics
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::book::BoundedOrderBook;
    use crate::contracts::{PriceLevelInput, Qty};

    fn level(p: i64, q: i64) -> PriceLevelInput {
        PriceLevelInput {
            price_paise: p,
            qty_shares: q,
        }
    }

    fn setup_book(bids: &[(i64, i64)], asks: &[(i64, i64)]) -> BoundedOrderBook {
        let mut book = BoundedOrderBook::new();
        let bid_inputs: Vec<PriceLevelInput> = bids.iter().map(|(p, q)| level(*p, *q)).collect();
        let ask_inputs: Vec<PriceLevelInput> = asks.iter().map(|(p, q)| level(*p, *q)).collect();
        book.apply_snapshot(&bid_inputs, &ask_inputs).unwrap();
        book
    }

    #[test]
    fn spread_computed_correctly() {
        let book = setup_book(&[(99_900, 10)], &[(100_100, 5)]);
        let spread = compute_spread(&book).unwrap().unwrap();
        assert_eq!(spread.paise, 200);
    }

    #[test]
    fn spread_none_when_one_sided() {
        let book = setup_book(&[(100_000, 10)], &[]);
        let spread = compute_spread(&book).unwrap();
        assert_eq!(spread, None);
    }

    #[test]
    fn crossed_snapshot_rejected_by_book() {
        // `BoundedOrderBook` rejects crossed snapshots atomically, so a
        // crossed book cannot be fabricated through its public API and
        // `compute_spread`'s `CrossedBook` arm is defensive only. Pin
        // the rejection that guarantees the invariant instead.
        let mut book = BoundedOrderBook::new();
        let err = book
            .apply_snapshot(&[level(100_100, 10)], &[level(100_000, 5)])
            .unwrap_err();
        assert!(matches!(err, crate::book::BookError::CrossedBook { .. }));
        assert!(book.is_empty());
        assert_eq!(compute_spread(&book).unwrap(), None);
    }

    #[test]
    fn mid_price_computed_correctly() {
        let book = setup_book(&[(99_900, 10)], &[(100_100, 5)]);
        let mid = compute_mid_price(&book).unwrap().unwrap();
        assert_eq!(mid.paise, 100_000);
    }

    #[test]
    fn mid_price_single_sided_bid() {
        let book = setup_book(&[(100_000, 10)], &[]);
        let mid = compute_mid_price(&book).unwrap().unwrap();
        assert_eq!(mid.paise, 100_000);
    }

    #[test]
    fn mid_price_single_sided_ask() {
        let book = setup_book(&[], &[(100_100, 5)]);
        let mid = compute_mid_price(&book).unwrap().unwrap();
        assert_eq!(mid.paise, 100_100);
    }

    #[test]
    fn spread_bps_computed_correctly() {
        let book = setup_book(&[(99_900, 10)], &[(100_100, 5)]);
        let bps = compute_spread_bps(&book).unwrap().unwrap();
        assert_eq!(bps.bps, 20);
    }

    #[test]
    fn spread_bps_none_when_no_mid() {
        let book = setup_book(&[], &[]);
        let bps = compute_spread_bps(&book).unwrap();
        assert_eq!(bps, None);
    }

    #[test]
    fn bid_depth_computed_correctly() {
        let book = setup_book(&[(100_100, 10), (100_000, 5), (99_900, 3)], &[(100_200, 7)]);
        let depth = compute_bid_depth(&book, 2).unwrap();
        assert_eq!(depth.total_qty, 15);
        assert_eq!(depth.levels_count, 2);
    }

    #[test]
    fn ask_depth_computed_correctly() {
        let book = setup_book(
            &[(100_000, 10)],
            &[(100_100, 7), (100_200, 3), (100_300, 2)],
        );
        let depth = compute_ask_depth(&book, 2).unwrap();
        assert_eq!(depth.total_qty, 10);
        assert_eq!(depth.levels_count, 2);
    }

    #[test]
    fn imbalance_bid_heavy() {
        let book = setup_book(&[(100_000, 100)], &[(100_100, 10)]);
        let imb = compute_imbalance(&book).unwrap().unwrap();
        assert!(imb.is_bid_heavy());
        assert_eq!(imb.ratio_bps, 8181);
    }

    #[test]
    fn imbalance_ask_heavy() {
        let book = setup_book(&[(100_000, 10)], &[(100_100, 100)]);
        let imb = compute_imbalance(&book).unwrap().unwrap();
        assert!(imb.is_ask_heavy());
        assert_eq!(imb.ratio_bps, -8181);
    }

    #[test]
    fn imbalance_neutral() {
        let book = setup_book(&[(100_000, 50)], &[(100_100, 50)]);
        let imb = compute_imbalance(&book).unwrap().unwrap();
        assert!(imb.is_neutral());
    }

    #[test]
    fn imbalance_none_when_empty() {
        let book = setup_book(&[], &[]);
        let imb = compute_imbalance(&book).unwrap();
        assert_eq!(imb, None);
    }

    #[test]
    fn volatility_requires_two_snapshots() {
        let mut history = BoundedPriceHistory::new();
        history.push(Price(100_000), 1_000).unwrap();
        assert!(matches!(
            compute_volatility(&history),
            Err(AnalyticsError::InsufficientSnapshots { have: 1, need: 2 })
        ));
    }

    #[test]
    fn volatility_computed_from_two_snapshots() {
        let mut history = BoundedPriceHistory::new();
        history.push(Price(100_000), 1_000).unwrap();
        history.push(Price(101_000), 2_000).unwrap();
        let vol = compute_volatility(&history).unwrap().unwrap();
        assert!(vol.rms_return_bps > 0);
    }

    #[test]
    fn volatility_zero_when_no_price_change() {
        let mut history = BoundedPriceHistory::new();
        history.push(Price(100_000), 1_000).unwrap();
        history.push(Price(100_000), 2_000).unwrap();
        let vol = compute_volatility(&history).unwrap().unwrap();
        assert_eq!(vol.rms_return_bps, 0);
    }

    #[test]
    fn price_history_ring_buffer_overflow() {
        let mut history = BoundedPriceHistory::new();
        for i in 0..MAX_VOLATILITY_SNAPSHOTS + 5 {
            history
                .push(Price(100_000 + i as i64), 1_000 + i as u64)
                .unwrap();
        }
        assert_eq!(history.len(), MAX_VOLATILITY_SNAPSHOTS);
        let prices = history.prices();
        assert_eq!(prices[0].0, 100_005);
    }

    #[test]
    fn update_rate_records_correctly() {
        let mut rate = BoundedUpdateRate::new(1_000);
        assert_eq!(rate.record(1_000).unwrap(), 1);
        assert_eq!(rate.record(1_500).unwrap(), 2);
        assert_eq!(rate.record(2_500).unwrap(), 1);
        assert_eq!(rate.current_count(), Some(1));
        assert_eq!(rate.average_rate(), Some(1));
    }

    #[test]
    fn update_rate_window_boundary() {
        let mut rate = BoundedUpdateRate::new(1_000);
        rate.record(1_000).unwrap();
        rate.record(1_999).unwrap();
        rate.record(2_000).unwrap();
        let counts = rate.window_counts();
        assert_eq!(counts, vec![2, 1]);
    }

    #[test]
    fn update_rate_long_gap_skips_to_containing_window() {
        let mut rate = BoundedUpdateRate::new(1_000);
        assert_eq!(rate.record(1_000).unwrap(), 1);
        assert_eq!(rate.record(1_500).unwrap(), 2);
        // Long gap: the new event lands in window [10_000, 11_000), not in
        // the window immediately after the previous one. Skipped empty
        // windows are not fabricated as zero-count windows.
        assert_eq!(rate.record(10_500).unwrap(), 1);
        assert_eq!(rate.current_count(), Some(1));
        assert_eq!(rate.window_counts(), vec![2, 1]);
        assert_eq!(rate.record(10_999).unwrap(), 2);
        assert_eq!(rate.record(11_000).unwrap(), 1);
        // 10_999 shares the aligned [10_000, 11_000) window with 10_500 (count 2),
        // then 11_000 opens a third window: [2, 2, 1]. The earlier [2, 1, 2, 1]
        // expectation contradicted this test's own alignment comment and asserts.
        assert_eq!(rate.window_counts(), vec![2, 2, 1]);
        assert_eq!(rate.average_rate(), Some(1));
    }

    #[test]
    fn update_rate_average() {
        let mut rate = BoundedUpdateRate::new(1_000);
        rate.record(1_000).unwrap();
        rate.record(2_000).unwrap();
        rate.record(3_000).unwrap();
        assert_eq!(rate.average_rate(), Some(1));
    }

    #[test]
    fn full_analytics_snapshot() {
        let book = setup_book(
            &[(99_900, 100), (99_800, 50)],
            &[(100_100, 80), (100_200, 40)],
        );
        let mut history = BoundedPriceHistory::new();
        history.push(Price(100_000), 1_000).unwrap();
        history.push(Price(100_050), 2_000).unwrap();
        let mut rate = BoundedUpdateRate::new(1_000);
        rate.record(1_000).unwrap();
        rate.record(2_000).unwrap();

        let analytics = compute_book_analytics(&book, &history, &rate);

        assert!(analytics.spread.is_some());
        assert_eq!(analytics.spread.unwrap().paise, 200);
        assert!(analytics.mid_price.is_some());
        assert_eq!(analytics.mid_price.unwrap().paise, 100_000);
        assert!(analytics.spread_bps.is_some());
        assert_eq!(analytics.spread_bps.unwrap().bps, 20);
        assert!(analytics.bid_depth.is_some());
        assert_eq!(analytics.bid_depth.unwrap().total_qty, 150);
        assert!(analytics.ask_depth.is_some());
        assert_eq!(analytics.ask_depth.unwrap().total_qty, 120);
        assert!(analytics.imbalance.is_some());
        assert!(analytics.imbalance.unwrap().is_bid_heavy());
        assert!(analytics.volatility.is_some());
        assert!(analytics.update_rate.is_some());
    }

    #[test]
    fn analytics_unavailable_gracefully() {
        let book = BoundedOrderBook::new();
        let history = BoundedPriceHistory::new();
        let rate = BoundedUpdateRate::new(1_000);

        let analytics = compute_book_analytics(&book, &history, &rate);

        assert!(analytics.spread.is_none());
        assert!(analytics.mid_price.is_none());
        assert!(analytics.spread_bps.is_none());
        assert!(analytics.bid_depth.is_some());
        assert!(analytics.bid_depth.unwrap().is_empty());
        assert!(analytics.ask_depth.is_some());
        assert!(analytics.ask_depth.unwrap().is_empty());
        assert!(analytics.imbalance.is_none());
        assert!(analytics.volatility.is_none());
        assert!(analytics.update_rate.is_none());
    }

    #[test]
    fn depth_overflow_returns_error_not_panic() {
        let bids: Vec<(i64, i64)> = (0..10).map(|i| (100_000 - i, i64::MAX)).collect();
        let book = setup_book(&bids, &[(100_100, 1)]);
        assert_eq!(
            compute_bid_depth(&book, 10),
            Err(AnalyticsError::ArithmeticOverflow)
        );
        // Imbalance accumulates in i128 and stays correct past i64 totals.
        let imb = compute_imbalance(&book).unwrap().unwrap();
        assert_eq!(imb.ratio_bps, 9_999);
    }

    #[test]
    fn depth_negative_qty_rejected() {
        let levels = [DepthLevel {
            price: Price(100_000),
            qty: Qty(-1),
        }];
        assert_eq!(
            compute_depth(&levels, 10),
            Err(AnalyticsError::InvalidQuantity)
        );
    }

    #[test]
    fn volatility_clear_restores_canonical_eq() {
        let mut h = BoundedPriceHistory::new();
        h.push(Price(1), 1_000).unwrap();
        h.push(Price(i64::MAX), 2_000).unwrap();
        let _ = compute_volatility(&h);
        h.clear();
        assert_eq!(h, BoundedPriceHistory::new());
    }

    #[test]
    fn volatility_extreme_prices_overflow_not_panic() {
        let mut history = BoundedPriceHistory::new();
        history.push(Price(1), 1_000).unwrap();
        history.push(Price(i64::MAX), 2_000).unwrap();
        assert_eq!(
            compute_volatility(&history),
            Err(AnalyticsError::ArithmeticOverflow)
        );
    }

    #[test]
    fn volatility_pair_overflow_recovers_after_eviction() {
        let mut h = BoundedPriceHistory::new();
        h.push(Price(1), 1_000).unwrap();
        h.push(Price(i64::MAX), 2_000).unwrap();
        assert_eq!(compute_volatility(&h), Err(AnalyticsError::ArithmeticOverflow));
        for i in 0..64 {
            h.push(Price(100_000), 3_000 + i as u64).unwrap();
        }
        assert_eq!(compute_volatility(&h), Ok(Some(Volatility::new(0))));
    }

    #[test]
    fn volatility_counts_equal_timestamp_pair() {
        // Pairs: +1000 bps (dt=0) and 0 bps. Both counted in numerator
        // and denominator: rms = floor(sqrt((1000^2 + 0) / 2)) = 707.
        let mut history = BoundedPriceHistory::new();
        history.push(Price(100_000), 1_000).unwrap();
        history.push(Price(110_000), 1_000).unwrap();
        history.push(Price(110_000), 2_000).unwrap();
        let vol = compute_volatility(&history).unwrap().unwrap();
        assert_eq!(vol.rms_return_bps, 707);
    }

    #[test]
    fn price_history_push_validation() {
        let mut history = BoundedPriceHistory::new();
        assert_eq!(
            history.push(Price(0), 1_000),
            Err(AnalyticsError::InvalidPrice)
        );
        history.push(Price(100_000), 2_000).unwrap();
        assert_eq!(
            history.push(Price(100_000), 1_999),
            Err(AnalyticsError::TimestampRegression)
        );
        assert_eq!(history.len(), 1);
    }

    #[test]
    fn integer_sqrt_exact() {
        assert_eq!(integer_sqrt(0), 0);
        assert_eq!(integer_sqrt(1), 1);
        assert_eq!(integer_sqrt(4), 2);
        assert_eq!(integer_sqrt(9), 3);
        assert_eq!(integer_sqrt(16), 4);
        assert_eq!(integer_sqrt(10000), 100);
    }

    #[test]
    fn integer_sqrt_large_no_cap() {
        let x: i128 = 10_000_000_000_000_000_000;
        assert_eq!(integer_sqrt(x * x), x);
        assert_eq!(integer_sqrt(x * x - 1), x - 1);
    }

    #[test]
    fn integer_sqrt_floor() {
        assert_eq!(integer_sqrt(2), 1);
        assert_eq!(integer_sqrt(3), 1);
        assert_eq!(integer_sqrt(5), 2);
        assert_eq!(integer_sqrt(10), 3);
        assert_eq!(integer_sqrt(15), 3);
    }
}
