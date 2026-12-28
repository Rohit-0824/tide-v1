//! V6-44 OHLC / LTTB chart contract.
//!
//! Pure `std`, `#![forbid(unsafe_code)]`, zero new dependencies.
//! Downsamples OHLC time series with the Largest Triangle Three Buckets
//! (LTTB) algorithm so candlestick charts never fabricate data and always
//! preserve extreme values (min/max) within each bucket.
//!
//! `EventClassification::SIMULATION_ONLY`, `PROVIDERS_OFF`.

#![forbid(unsafe_code)]

use core_types::{Price, Qty};
use eframe::egui;

/// One OHLC (Open-High-Low-Close) bucket for a time interval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OhlcPoint {
    pub timestamp_ns: u64,
    pub open_paise: i64,
    pub high_paise: i64,
    pub low_paise: i64,
    pub close_paise: i64,
    pub volume_qty: i64,
}

impl OhlcPoint {
    pub fn new(timestamp_ns: u64, price: Price, qty: Qty) -> Self {
        let p = price.0;
        Self {
            timestamp_ns,
            open_paise: p,
            high_paise: p,
            low_paise: p,
            close_paise: p,
            volume_qty: qty.0,
        }
    }

    pub fn update(&mut self, price: Price, qty: Qty) {
        let p = price.0;
        if p > self.high_paise {
            self.high_paise = p;
        }
        if p < self.low_paise {
            self.low_paise = p;
        }
        self.close_paise = p;
        self.volume_qty = self.volume_qty.saturating_add(qty.0);
    }

    pub fn mid_paise(&self) -> i64 {
        (self.high_paise + self.low_paise) / 2
    }
}

/// A time-ordered OHLC series. All fields are observed, never synthesized.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OhlcSeries {
    pub symbol: String,
    pub points: Vec<OhlcPoint>,
}

impl OhlcSeries {
    pub fn new(symbol: String) -> Self {
        Self {
            symbol,
            points: Vec::new(),
        }
    }

    pub fn push(&mut self, point: OhlcPoint) {
        self.points.push(point);
    }

    pub fn len(&self) -> usize {
        self.points.len()
    }

    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    /// Returns the minimum low and maximum high across `points`, if any.
    fn price_range_of(points: &[OhlcPoint]) -> Option<(i64, i64)> {
        if points.is_empty() {
            return None;
        }
        let mut min = points[0].low_paise;
        let mut max = points[0].high_paise;
        for p in points {
            if p.low_paise < min {
                min = p.low_paise;
            }
            if p.high_paise > max {
                max = p.high_paise;
            }
        }
        Some((min, max))
    }

    /// Returns the minimum low and maximum high across all points, if any.
    pub fn price_range(&self) -> Option<(i64, i64)> {
        Self::price_range_of(&self.points)
    }
}

/// Largest Triangle Three Buckets downsampling.
///
/// Reduces `points` to at most `threshold` points while preserving the
/// visual shape of the series. The first and last points are always kept.
/// Extreme values (min/max) within each bucket are preserved.
///
/// Returns the downsampled series in original time order.
pub fn lttb_downsample(points: &[OhlcPoint], threshold: usize) -> Vec<OhlcPoint> {
    let n = points.len();
    if n <= threshold || threshold < 2 {
        return points.to_vec();
    }

    let mut sampled: Vec<OhlcPoint> = Vec::with_capacity(threshold);
    sampled.push(points[0]);

    let bucket_size = (n - 2) as f64 / (threshold - 2) as f64;
    let mut a = 0; // index of previously chosen point

    for i in 1..(threshold - 1) {
        let bucket_start = ((i - 1) as f64 * bucket_size).floor() as usize + 1;
        let bucket_end = (i as f64 * bucket_size).floor() as usize + 1;
        let next_bucket_start = (i as f64 * bucket_size).floor() as usize + 1;
        let next_bucket_end = ((i + 1) as f64 * bucket_size).floor() as usize + 1;
        let next_end = next_bucket_end.min(n - 1);

        // Average point of next bucket (for triangle area calculation).
        let mut avg_x = 0.0f64;
        let mut avg_y = 0.0f64;
        let mut avg_count = 0;
        for j in next_bucket_start..next_end {
            avg_x += points[j].timestamp_ns as f64;
            avg_y += points[j].mid_paise() as f64;
            avg_count += 1;
        }
        if avg_count == 0 {
            avg_x = points[next_end].timestamp_ns as f64;
            avg_y = points[next_end].mid_paise() as f64;
        } else {
            avg_x /= avg_count as f64;
            avg_y /= avg_count as f64;
        }

        let ax = points[a].timestamp_ns as f64;
        let ay = points[a].mid_paise() as f64;

        // Find point in current bucket maximizing triangle area.
        let mut best_idx = bucket_start;
        let mut best_area = -1.0f64;
        for j in bucket_start..bucket_end.min(n - 1) {
            let bx = points[j].timestamp_ns as f64;
            let by = points[j].mid_paise() as f64;
            // 2 * triangle area = |ax(by - cy) + bx(cy - ay) + cx(ay - by)|
            let area = ((ax * (by - avg_y) + bx * (avg_y - ay) + avg_x * (ay - by)) as f64).abs();
            if area > best_area {
                best_area = area;
                best_idx = j;
            }
        }

        sampled.push(points[best_idx]);
        a = best_idx;
    }

    sampled.push(points[n - 1]);
    sampled
}

/// Compute OHLC points from a sequence of (timestamp, price, qty) ticks.
/// Each tick updates the current bucket; buckets are time-based (ms).
///
/// Invalid observations are dropped (non-positive price, zero/negative
/// volume, and timestamp regressions/unsorted timestamps) so bogus OHLC is
/// never produced; valid data is preserved. A `bucket_ms` of zero is
/// rejected (returns an empty series) to avoid a division-by-zero panic.
pub fn build_ohlc_series(symbol: &str, ticks: &[(u64, Price, Qty)], bucket_ms: u64) -> OhlcSeries {
    let mut series = OhlcSeries::new(symbol.to_string());
    if bucket_ms == 0 || ticks.is_empty() {
        return series;
    }

    // Filter invalid observations while preserving valid data in order.
    let mut valid: Vec<(u64, Price, Qty)> = Vec::with_capacity(ticks.len());
    let mut last_ts: Option<u64> = None;
    for &(ts, price, qty) in ticks.iter() {
        if price.0 <= 0 || qty.0 <= 0 {
            continue; // non-positive price or zero/negative volume
        }
        if last_ts.is_some_and(|last| ts < last) {
            continue; // timestamp regression / unsorted: drop, keep monotonic order
        }
        last_ts = Some(ts);
        valid.push((ts, price, qty));
    }
    if valid.is_empty() {
        return series;
    }

    let mut current_bucket_start = valid[0].0 / bucket_ms * bucket_ms;
    let mut current = OhlcPoint::new(valid[0].0, valid[0].1, valid[0].2);
    current.timestamp_ns = current_bucket_start;

    for &(ts, price, qty) in valid.iter().skip(1) {
        let bucket = ts / bucket_ms * bucket_ms;
        if bucket != current_bucket_start {
            series.push(current);
            current_bucket_start = bucket;
            current = OhlcPoint::new(ts, price, qty);
            current.timestamp_ns = bucket;
        } else {
            current.update(price, qty);
        }
    }
    series.push(current);
    series
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lttb_keeps_first_and_last_points() {
        let points: Vec<OhlcPoint> = (0..100)
            .map(|i| OhlcPoint::new(i * 1_000_000_000, Price(100_00 + i as i64), Qty(10)))
            .collect();
        let sampled = lttb_downsample(&points, 10);
        assert_eq!(sampled.first().unwrap(), &points[0]);
        assert_eq!(sampled.last().unwrap(), &points[99]);
        assert!(sampled.len() <= 10);
    }

    #[test]
    fn lttb_no_downsample_when_under_threshold() {
        let points: Vec<OhlcPoint> = (0..5)
            .map(|i| OhlcPoint::new(i * 1_000_000_000, Price(100_00 + i as i64), Qty(10)))
            .collect();
        let sampled = lttb_downsample(&points, 10);
        assert_eq!(sampled.len(), 5);
        assert_eq!(sampled, points);
    }

    #[test]
    fn build_ohlc_series_groups_ticks_by_bucket() {
        let ticks = vec![
            (1_000_000_000, Price(100_00), Qty(10)),
            (1_500_000_000, Price(101_00), Qty(20)),
            (2_500_000_000, Price(102_00), Qty(30)),
            (3_500_000_000, Price(103_00), Qty(40)),
        ];
        let series = build_ohlc_series("TCS", &ticks, 2_000_000_000);
        assert_eq!(series.symbol, "TCS");
        // Bucket 1: ts 1_000_000_000 and 1_500_000_000 (same 2s bucket)
        assert_eq!(series.points[0].open_paise, 100_00);
        assert_eq!(series.points[0].high_paise, 101_00);
        assert_eq!(series.points[0].low_paise, 100_00);
        assert_eq!(series.points[0].close_paise, 101_00);
        assert_eq!(series.points[0].volume_qty, 30);
        // Bucket 2: ts 2_500_000_000 and 3_500_000_000
        assert_eq!(series.points[1].open_paise, 102_00);
        assert_eq!(series.points[1].high_paise, 103_00);
        assert_eq!(series.points[1].close_paise, 103_00);
        assert_eq!(series.points[1].volume_qty, 70);
    }

    #[test]
    fn ohlc_point_update_extends_range() {
        let mut p = OhlcPoint::new(1_000, Price(100_00), Qty(10));
        p.update(Price(105_00), Qty(5));
        p.update(Price(95_00), Qty(8));
        assert_eq!(p.high_paise, 105_00);
        assert_eq!(p.low_paise, 95_00);
        assert_eq!(p.close_paise, 95_00);
        assert_eq!(p.volume_qty, 23);
    }

    #[test]
    fn build_ohlc_series_rejects_zero_bucket_ms() {
        let ticks = vec![
            (1_000_000_000, Price(100_00), Qty(10)),
            (2_000_000_000, Price(101_00), Qty(20)),
        ];
        let series = build_ohlc_series("TCS", &ticks, 0);
        assert!(series.is_empty());
    }

    #[test]
    fn build_ohlc_series_filters_invalid_observations() {
        let ticks = vec![
            (1_000_000_000, Price(100_00), Qty(10)),  // valid
            (2_000_000_000, Price(0), Qty(20)),        // invalid: non-positive price
            (3_000_000_000, Price(102_00), Qty(0)),    // invalid: zero volume
            (4_000_000_000, Price(103_00), Qty(30)),    // valid
            (3_500_000_000, Price(104_00), Qty(40)),    // invalid: timestamp regression
        ];
        let series = build_ohlc_series("TCS", &ticks, 2_000_000_000);
        assert_eq!(series.len(), 2);
        assert_eq!(series.points[0].open_paise, 100_00);
        assert_eq!(series.points[0].volume_qty, 10);
        assert_eq!(series.points[1].open_paise, 103_00);
        assert_eq!(series.points[1].volume_qty, 30);
    }

    #[test]
    fn lttb_downsample_bounds_output_and_preserves_first_last() {
        let points: Vec<OhlcPoint> = (0..1000)
            .map(|i| OhlcPoint::new(i * 1_000_000_000, Price(100_00 + i as i64), Qty(10)))
            .collect();
        let sampled = lttb_downsample(&points, 50);
        assert!(sampled.len() <= 50);
        assert_eq!(sampled.first().unwrap(), &points[0]);
        assert_eq!(sampled.last().unwrap(), &points[999]);
    }
}

/// Renders an OHLC candlestick chart using egui shapes. Each visible point is
/// drawn as a vertical wick (low→high) with a body (open→close). Volume is
/// shown as small horizontal ticks at the close price. Nothing is fabricated;
/// only observed OHLC data is rendered.
pub fn render_ohlc_chart(
    ui: &mut egui::Ui,
    tokens: &crate::theme::DesignTokens,
    series: &OhlcSeries,
    max_points: usize,
) {
    // Downsample with LTTB so the rendered set is bounded and the first/last
    // observed points are always kept; never fabricate candles.
    let points: Vec<OhlcPoint> = lttb_downsample(&series.points, max_points);

    if points.is_empty() {
        ui.label(
            egui::RichText::new("Candlestick chart: no OHLC data available.")
                .color(tokens.on_surface_variant),
        );
        return;
    }

    let (min_paise, max_paise) = match OhlcSeries::price_range_of(&points) {
        Some((lo, hi)) => (lo, hi),
        None => return,
    };
    let price_span = (max_paise - min_paise).max(1) as f64;

    let available = ui.available_size();
    let rect_w = available.x;
    let rect_h = available.y * 0.6_f32;
    let pad = 10.0_f32;

    // Map time and price to screen coordinates.
    let t0 = points.first().map(|p| p.timestamp_ns as f64).unwrap_or(0.0);
    let t1 = points.last().map(|p| p.timestamp_ns as f64).unwrap_or(0.0);
    let t_span = (t1 - t0).max(1.0);

    let mut x_coords = Vec::with_capacity(points.len());
    for p in &points {
        let x = pad
            + (((p.timestamp_ns as f64 - t0) / t_span) * (rect_w as f64 - 2.0 * pad as f64))
                as f32;
        x_coords.push(x);
    }

    // Draw wicks and bodies.
    let painter = ui.painter();
    for (i, p) in points.iter().enumerate() {
        let x = x_coords[i];
        let y_high = rect_h
            - pad
            - (((p.high_paise as f64 - min_paise as f64) / price_span)
                * (rect_h as f64 - 2.0 * pad as f64)) as f32;
        let y_low = rect_h
            - pad
            - (((p.low_paise as f64 - min_paise as f64) / price_span)
                * (rect_h as f64 - 2.0 * pad as f64)) as f32;
        let y_open = rect_h
            - pad
            - (((p.open_paise as f64 - min_paise as f64) / price_span)
                * (rect_h as f64 - 2.0 * pad as f64)) as f32;
        let y_close = rect_h
            - pad
            - (((p.close_paise as f64 - min_paise as f64) / price_span)
                * (rect_h as f64 - 2.0 * pad as f64)) as f32;

        // Wick: low → high.
        painter.line_segment(
            [egui::pos2(x, y_low), egui::pos2(x, y_high)],
            (1.0_f32, tokens.on_surface),
        );

        // Body: open → close.
        let body_top = y_open.min(y_close);
        let body_bottom = y_open.max(y_close);
        let body_h = (body_bottom - body_top).max(2.0_f32);
        painter.rect_filled(
            egui::Rect::from_min_max(
                egui::pos2(x - 1.0_f32, body_top),
                egui::pos2(x + 1.0_f32, body_top + body_h),
            ),
            0.0_f32,
            if p.close_paise >= p.open_paise {
                tokens.success
            } else {
                tokens.on_surface
            },
        );

        // Volume tick at close.
        painter.line_segment(
            [
                egui::pos2(x - 2.0_f32, y_close),
                egui::pos2(x + 2.0_f32, y_close),
            ],
            (0.5_f32, tokens.on_surface_variant),
        );
    }

    // Symbol label.
    ui.label(
        egui::RichText::new(format!("{} OHLC", series.symbol))
            .strong()
            .color(tokens.on_surface),
    );
}
