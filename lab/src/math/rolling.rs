//! Causal aligned rolling window statistics with explicit warm-up unavailability.
//!
//! The original `rolling_*` functions recompute every window in O(window) work for an
//! O(n * window) total. The `rolling_*_incremental` functions add O(n) sliding-window
//! moments while keeping the same validation order, warm-up `Unavailable(Warmup)`
//! entries, and estimator conventions.
//!
//! Chosen O(n) algorithm: a two-stack SWAG queue
//! (`SlidingMomentQueue` / `SlidingCovarianceQueue`). Each stack entry caches a
//! Neumaier-compensated Welford/Chan aggregate of the elements beneath it. During steady
//! sliding, the oldest observation is popped from the front stack (rebuilding that stack
//! from the back stack only when it empties), so eviction never subtracts an observation
//! from live sums. Each element is pushed onto and popped from each stack at most once,
//! which gives amortized O(1) per index. Stack aggregates are shifted by their own first
//! element so large common offsets (`1e9 + small noise`) stay out of the centered
//! deviations, and the two stack aggregates are combined with Chan's parallel merge
//! formula only at query time.
//!
//! Failure modes: shifting subtracts a stack anchor from incoming values, and the Chan
//! merge subtracts the two stack means, so extreme mixed magnitudes (for example
//! alternating `±1e300`) can overflow. Every intermediate is checked and reported as
//! `MathError::NumericalOverflow` rather than producing `NaN`/`Inf`. Squared deviations
//! can also underflow for observations near the subnormal range; the reference oracle
//! rescales each window by a power of two, whereas the incremental path keeps raw
//! magnitudes. Accuracy inside each stack is bounded by compensated Welford drift, which
//! resets whenever that stack is rebuilt.
//!
//! Rejected alternatives: recomputing each window (the existing reference oracle, kept
//! intact as the correctness baseline); `sum(x^2) - n * mean^2` (catastrophic cancellation
//! even at moderate offsets); and a ring buffer with incremental add/remove updates
//! (removing an observation far from the mean subtracts nearly equal large `M2` terms and
//! accumulates cancellation drift with no O(n) rescue). Eviction happens before the next
//! insertion so an evicted value never participates in a transient aggregate.

use super::{
    canonical_zero, covariance, pearson_correlation, std_dev, validate_all_finite, variance,
    MathError, MetricOutcome, UnavailableReason, VarianceKind,
};

#[inline]
fn validate_window(window: usize, series_len: usize, min_window: usize) -> Result<(), MathError> {
    if window < min_window || window > series_len {
        return Err(MathError::InvalidWindow { window, series_len });
    }
    Ok(())
}

/// Causal aligned rolling variance (`Unavailable(Warmup)` for indices `0..window - 1`).
pub fn rolling_variance(
    xs: &[f64],
    window: usize,
    kind: VarianceKind,
) -> Result<Vec<MetricOutcome<f64>>, MathError> {
    if xs.is_empty() {
        return Err(MathError::EmptyInput);
    }
    validate_all_finite(xs)?;
    let min_w = match kind {
        VarianceKind::Sample => 2,
        VarianceKind::Population => 1,
    };
    validate_window(window, xs.len(), min_w)?;

    let mut out = Vec::with_capacity(xs.len());
    for t in 0..xs.len() {
        if t + 1 < window {
            out.push(MetricOutcome::Unavailable(UnavailableReason::Warmup {
                index: t,
                window,
            }));
        } else {
            out.push(variance(&xs[(t + 1 - window)..=t], kind)?);
        }
    }
    Ok(out)
}

/// Causal aligned rolling standard deviation (`Unavailable(Warmup)` for indices `0..window - 1`).
pub fn rolling_std_dev(
    xs: &[f64],
    window: usize,
    kind: VarianceKind,
) -> Result<Vec<MetricOutcome<f64>>, MathError> {
    if xs.is_empty() {
        return Err(MathError::EmptyInput);
    }
    validate_all_finite(xs)?;
    let min_w = match kind {
        VarianceKind::Sample => 2,
        VarianceKind::Population => 1,
    };
    validate_window(window, xs.len(), min_w)?;

    let mut out = Vec::with_capacity(xs.len());
    for t in 0..xs.len() {
        if t + 1 < window {
            out.push(MetricOutcome::Unavailable(UnavailableReason::Warmup {
                index: t,
                window,
            }));
        } else {
            out.push(std_dev(&xs[(t + 1 - window)..=t], kind)?);
        }
    }
    Ok(out)
}

/// Causal aligned rolling covariance (`Unavailable(Warmup)` for indices `0..window - 1`).
pub fn rolling_covariance(
    xs: &[f64],
    ys: &[f64],
    window: usize,
    kind: VarianceKind,
) -> Result<Vec<MetricOutcome<f64>>, MathError> {
    if xs.len() != ys.len() {
        return Err(MathError::LengthMismatch {
            left: xs.len(),
            right: ys.len(),
        });
    }
    if xs.is_empty() {
        return Err(MathError::EmptyInput);
    }
    validate_all_finite(xs)?;
    validate_all_finite(ys)?;
    let min_w = match kind {
        VarianceKind::Sample => 2,
        VarianceKind::Population => 1,
    };
    validate_window(window, xs.len(), min_w)?;

    let mut out = Vec::with_capacity(xs.len());
    for t in 0..xs.len() {
        if t + 1 < window {
            out.push(MetricOutcome::Unavailable(UnavailableReason::Warmup {
                index: t,
                window,
            }));
        } else {
            out.push(covariance(
                &xs[(t + 1 - window)..=t],
                &ys[(t + 1 - window)..=t],
                kind,
            )?);
        }
    }
    Ok(out)
}

/// Causal aligned rolling Pearson correlation (`Unavailable(Warmup)` for `0..window - 1`).
pub fn rolling_correlation(
    xs: &[f64],
    ys: &[f64],
    window: usize,
) -> Result<Vec<MetricOutcome<f64>>, MathError> {
    if xs.len() != ys.len() {
        return Err(MathError::LengthMismatch {
            left: xs.len(),
            right: ys.len(),
        });
    }
    if xs.is_empty() {
        return Err(MathError::EmptyInput);
    }
    validate_all_finite(xs)?;
    validate_all_finite(ys)?;
    validate_window(window, xs.len(), 2)?;

    let mut out = Vec::with_capacity(xs.len());
    for t in 0..xs.len() {
        if t + 1 < window {
            out.push(MetricOutcome::Unavailable(UnavailableReason::Warmup {
                index: t,
                window,
            }));
        } else {
            out.push(pearson_correlation(
                &xs[(t + 1 - window)..=t],
                &ys[(t + 1 - window)..=t],
            )?);
        }
    }
    Ok(out)
}

#[inline]
fn min_window(kind: VarianceKind) -> usize {
    match kind {
        VarianceKind::Sample => 2,
        VarianceKind::Population => 1,
    }
}

/// Boundary guard matching `correlation::pearson_correlation` (`1.0 + 16.0 * f64::EPSILON`).
const CORR_OVERSHOOT_GUARD: f64 = 1.0 + 16.0 * f64::EPSILON;

/// Neumaier-compensated scalar accumulator with checked finite intermediates.
#[derive(Copy, Clone, Debug)]
struct Compensated {
    sum: f64,
    comp: f64,
}

impl Compensated {
    const ZERO: Self = Self {
        sum: 0.0,
        comp: 0.0,
    };

    #[inline]
    fn add(&mut self, x: f64) -> Result<(), MathError> {
        if !x.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        let t = self.sum + x;
        if !t.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        let residual = if self.sum.abs() >= x.abs() {
            (self.sum - t) + x
        } else {
            (x - t) + self.sum
        };
        let comp = self.comp + residual;
        if !comp.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        self.sum = t;
        self.comp = comp;
        Ok(())
    }

    #[inline]
    fn total(&self) -> Result<f64, MathError> {
        let total = self.sum + self.comp;
        if total.is_finite() {
            Ok(total)
        } else {
            Err(MathError::NumericalOverflow)
        }
    }
}

/// Checked `a * b * weight` that avoids overflowing an intermediate product when
/// `weight <= 1.0` (it folds the weight into the first factor first).
#[inline]
fn weighted_product(a: f64, b: f64, weight: f64) -> Result<f64, MathError> {
    if !a.is_finite() || !b.is_finite() || !weight.is_finite() || weight < 0.0 {
        return Err(MathError::NumericalOverflow);
    }
    let term = if weight <= 1.0 {
        (a * weight) * b
    } else {
        (a * b) * weight
    };
    if term.is_finite() {
        Ok(term)
    } else {
        Err(MathError::NumericalOverflow)
    }
}

/// Shifted Welford aggregate `(count, shift, mean of x - shift, compensated M2)`.
#[derive(Copy, Clone, Debug)]
struct MomentAgg {
    count: usize,
    shift: f64,
    mean: f64,
    m2: Compensated,
}

impl MomentAgg {
    const EMPTY: Self = Self {
        count: 0,
        shift: 0.0,
        mean: 0.0,
        m2: Compensated::ZERO,
    };

    #[inline]
    fn empty() -> Self {
        Self::EMPTY
    }

    #[inline]
    fn singleton(x: f64) -> Self {
        Self {
            count: 1,
            shift: x,
            mean: 0.0,
            m2: Compensated::ZERO,
        }
    }

    fn extend(&mut self, x: f64) -> Result<(), MathError> {
        if self.count == 0 {
            *self = Self::singleton(x);
            return Ok(());
        }
        let shift = self.shift;
        let z = x - shift;
        if !z.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        let old_count = self.count;
        let n_new = old_count
            .checked_add(1)
            .ok_or(MathError::NumericalOverflow)?;
        let n_f = n_new as f64;
        let weight = (old_count as f64) / n_f;
        let delta = z - self.mean;
        if !delta.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        let mean = self.mean + delta / n_f;
        if !mean.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        let term = weighted_product(delta, delta, weight)?;
        let mut m2 = self.m2;
        m2.add(term)?;
        *self = Self {
            count: n_new,
            shift,
            mean,
            m2,
        };
        Ok(())
    }

    fn merge(a: &Self, b: &Self) -> Result<Self, MathError> {
        if a.count == 0 {
            return Ok(*b);
        }
        if b.count == 0 {
            return Ok(*a);
        }
        let shift_delta = b.shift - a.shift;
        if !shift_delta.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        let b_mean = b.mean + shift_delta;
        if !b_mean.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        let n_new = a
            .count
            .checked_add(b.count)
            .ok_or(MathError::NumericalOverflow)?;
        let n_f = n_new as f64;
        let delta = b_mean - a.mean;
        if !delta.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        let mean = a.mean + delta * ((b.count as f64) / n_f);
        if !mean.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        let weight = (a.count as f64) * (b.count as f64) / n_f;
        let term = weighted_product(delta, delta, weight)?;
        let mut m2 = a.m2;
        m2.add(b.m2.sum)?;
        m2.add(b.m2.comp)?;
        m2.add(term)?;
        Ok(Self {
            count: n_new,
            shift: a.shift,
            mean,
            m2,
        })
    }

    #[inline]
    fn m2(&self) -> Result<f64, MathError> {
        self.m2.total()
    }
}

/// Shifted bivariate Welford aggregate with compensated `M2x`, `M2y`, and co-moment.
#[derive(Copy, Clone, Debug)]
struct CovAgg {
    count: usize,
    shift_x: f64,
    shift_y: f64,
    mean_x: f64,
    mean_y: f64,
    m2x: Compensated,
    m2y: Compensated,
    cxy: Compensated,
}

impl CovAgg {
    const EMPTY: Self = Self {
        count: 0,
        shift_x: 0.0,
        shift_y: 0.0,
        mean_x: 0.0,
        mean_y: 0.0,
        m2x: Compensated::ZERO,
        m2y: Compensated::ZERO,
        cxy: Compensated::ZERO,
    };

    #[inline]
    fn empty() -> Self {
        Self::EMPTY
    }

    #[inline]
    fn singleton(x: f64, y: f64) -> Self {
        Self {
            count: 1,
            shift_x: x,
            shift_y: y,
            mean_x: 0.0,
            mean_y: 0.0,
            m2x: Compensated::ZERO,
            m2y: Compensated::ZERO,
            cxy: Compensated::ZERO,
        }
    }

    fn extend(&mut self, x: f64, y: f64) -> Result<(), MathError> {
        if self.count == 0 {
            *self = Self::singleton(x, y);
            return Ok(());
        }
        let shift_x = self.shift_x;
        let shift_y = self.shift_y;
        let zx = x - shift_x;
        let zy = y - shift_y;
        if !zx.is_finite() || !zy.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        let old_count = self.count;
        let n_new = old_count
            .checked_add(1)
            .ok_or(MathError::NumericalOverflow)?;
        let n_f = n_new as f64;
        let weight = (old_count as f64) / n_f;
        let dx = zx - self.mean_x;
        let dy = zy - self.mean_y;
        if !dx.is_finite() || !dy.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        let mean_x = self.mean_x + dx / n_f;
        let mean_y = self.mean_y + dy / n_f;
        if !mean_x.is_finite() || !mean_y.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        let term_x = weighted_product(dx, dx, weight)?;
        let term_y = weighted_product(dy, dy, weight)?;
        let term_xy = weighted_product(dx, dy, weight)?;
        let mut m2x = self.m2x;
        let mut m2y = self.m2y;
        let mut cxy = self.cxy;
        m2x.add(term_x)?;
        m2y.add(term_y)?;
        cxy.add(term_xy)?;
        *self = Self {
            count: n_new,
            shift_x,
            shift_y,
            mean_x,
            mean_y,
            m2x,
            m2y,
            cxy,
        };
        Ok(())
    }

    fn merge(a: &Self, b: &Self) -> Result<Self, MathError> {
        if a.count == 0 {
            return Ok(*b);
        }
        if b.count == 0 {
            return Ok(*a);
        }
        let shift_dx = b.shift_x - a.shift_x;
        let shift_dy = b.shift_y - a.shift_y;
        if !shift_dx.is_finite() || !shift_dy.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        let b_mean_x = b.mean_x + shift_dx;
        let b_mean_y = b.mean_y + shift_dy;
        if !b_mean_x.is_finite() || !b_mean_y.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        let n_new = a
            .count
            .checked_add(b.count)
            .ok_or(MathError::NumericalOverflow)?;
        let n_f = n_new as f64;
        let delta_x = b_mean_x - a.mean_x;
        let delta_y = b_mean_y - a.mean_y;
        if !delta_x.is_finite() || !delta_y.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        let ratio = (b.count as f64) / n_f;
        let mean_x = a.mean_x + delta_x * ratio;
        let mean_y = a.mean_y + delta_y * ratio;
        if !mean_x.is_finite() || !mean_y.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        let weight = (a.count as f64) * (b.count as f64) / n_f;
        let term_x = weighted_product(delta_x, delta_x, weight)?;
        let term_y = weighted_product(delta_y, delta_y, weight)?;
        let term_xy = weighted_product(delta_x, delta_y, weight)?;
        let mut m2x = a.m2x;
        let mut m2y = a.m2y;
        let mut cxy = a.cxy;
        m2x.add(b.m2x.sum)?;
        m2x.add(b.m2x.comp)?;
        m2x.add(term_x)?;
        m2y.add(b.m2y.sum)?;
        m2y.add(b.m2y.comp)?;
        m2y.add(term_y)?;
        cxy.add(b.cxy.sum)?;
        cxy.add(b.cxy.comp)?;
        cxy.add(term_xy)?;
        Ok(Self {
            count: n_new,
            shift_x: a.shift_x,
            shift_y: a.shift_y,
            mean_x,
            mean_y,
            m2x,
            m2y,
            cxy,
        })
    }

    #[inline]
    fn m2x(&self) -> Result<f64, MathError> {
        self.m2x.total()
    }

    #[inline]
    fn m2y(&self) -> Result<f64, MathError> {
        self.m2y.total()
    }

    #[inline]
    fn cxy(&self) -> Result<f64, MathError> {
        self.cxy.total()
    }
}

/// Two-stack sliding queue of `MomentAgg` aggregates (SWAG: amortized O(1) per index).
struct SlidingMomentQueue {
    front: Vec<(f64, MomentAgg)>,
    back: Vec<(f64, MomentAgg)>,
    window: usize,
    len: usize,
}

impl SlidingMomentQueue {
    fn new(window: usize) -> Self {
        Self {
            front: Vec::new(),
            back: Vec::new(),
            window,
            len: 0,
        }
    }

    fn push(&mut self, x: f64) -> Result<(), MathError> {
        // Evict before inserting so evicted observations never enter the new aggregate.
        if self.len == self.window {
            self.evict()?;
        }
        let next = match self.back.last() {
            Some((_, agg)) => {
                let mut next = *agg;
                next.extend(x)?;
                next
            }
            None => MomentAgg::singleton(x),
        };
        self.back.push((x, next));
        self.len += 1;
        Ok(())
    }

    fn evict(&mut self) -> Result<(), MathError> {
        if self.front.is_empty() {
            while let Some((x, _)) = self.back.pop() {
                let next = match self.front.last() {
                    Some((_, agg)) => {
                        let mut next = *agg;
                        next.extend(x)?;
                        next
                    }
                    None => MomentAgg::singleton(x),
                };
                self.front.push((x, next));
            }
        }
        let _ = self.front.pop();
        self.len -= 1;
        Ok(())
    }

    fn aggregate(&self) -> Result<MomentAgg, MathError> {
        match (self.front.last(), self.back.last()) {
            (Some((_, a)), Some((_, b))) => MomentAgg::merge(a, b),
            (Some((_, a)), None) => Ok(*a),
            (None, Some((_, b))) => Ok(*b),
            (None, None) => Ok(MomentAgg::empty()),
        }
    }
}

/// Two-stack sliding queue of `CovAgg` aggregates (SWAG: amortized O(1) per index).
struct SlidingCovarianceQueue {
    front: Vec<((f64, f64), CovAgg)>,
    back: Vec<((f64, f64), CovAgg)>,
    window: usize,
    len: usize,
}

impl SlidingCovarianceQueue {
    fn new(window: usize) -> Self {
        Self {
            front: Vec::new(),
            back: Vec::new(),
            window,
            len: 0,
        }
    }

    fn push(&mut self, x: f64, y: f64) -> Result<(), MathError> {
        if self.len == self.window {
            self.evict()?;
        }
        let next = match self.back.last() {
            Some((_, agg)) => {
                let mut next = *agg;
                next.extend(x, y)?;
                next
            }
            None => CovAgg::singleton(x, y),
        };
        self.back.push(((x, y), next));
        self.len += 1;
        Ok(())
    }

    fn evict(&mut self) -> Result<(), MathError> {
        if self.front.is_empty() {
            while let Some(((x, y), _)) = self.back.pop() {
                let next = match self.front.last() {
                    Some((_, agg)) => {
                        let mut next = *agg;
                        next.extend(x, y)?;
                        next
                    }
                    None => CovAgg::singleton(x, y),
                };
                self.front.push(((x, y), next));
            }
        }
        let _ = self.front.pop();
        self.len -= 1;
        Ok(())
    }

    fn aggregate(&self) -> Result<CovAgg, MathError> {
        match (self.front.last(), self.back.last()) {
            (Some((_, a)), Some((_, b))) => CovAgg::merge(a, b),
            (Some((_, a)), None) => Ok(*a),
            (None, Some((_, b))) => Ok(*b),
            (None, None) => Ok(CovAgg::empty()),
        }
    }
}

/// Variance outcome matching `dispersion::variance` conventions for count `count` and
/// sum of squared deviations `m2`.
fn variance_outcome(
    count: usize,
    m2: f64,
    kind: VarianceKind,
) -> Result<MetricOutcome<f64>, MathError> {
    if count == 0 {
        return Err(MathError::EmptyInput);
    }
    match kind {
        VarianceKind::Sample if count < 2 => {
            return Ok(MetricOutcome::Unavailable(
                UnavailableReason::InsufficientObservations {
                    required: 2,
                    actual: count,
                },
            ));
        }
        VarianceKind::Population if count == 1 => {
            return Ok(MetricOutcome::Available(0.0));
        }
        _ => {}
    }
    if !m2.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    if m2 <= 0.0 {
        return Ok(MetricOutcome::Available(0.0));
    }
    let denom = match kind {
        VarianceKind::Sample => (count - 1) as f64,
        VarianceKind::Population => count as f64,
    };
    let var = m2 / denom;
    if !var.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    Ok(MetricOutcome::Available(canonical_zero(var)))
}

/// Standard-deviation outcome matching `dispersion::std_dev` conventions.
fn std_dev_outcome(
    count: usize,
    m2: f64,
    kind: VarianceKind,
) -> Result<MetricOutcome<f64>, MathError> {
    if count == 0 {
        return Err(MathError::EmptyInput);
    }
    match kind {
        VarianceKind::Sample if count < 2 => {
            return Ok(MetricOutcome::Unavailable(
                UnavailableReason::InsufficientObservations {
                    required: 2,
                    actual: count,
                },
            ));
        }
        VarianceKind::Population if count == 1 => {
            return Ok(MetricOutcome::Available(0.0));
        }
        _ => {}
    }
    if !m2.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    if m2 <= 0.0 {
        return Ok(MetricOutcome::Available(0.0));
    }
    let denom = match kind {
        VarianceKind::Sample => (count - 1) as f64,
        VarianceKind::Population => count as f64,
    };
    let var = m2 / denom;
    if !var.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    let sd = var.sqrt();
    if !sd.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    Ok(MetricOutcome::Available(canonical_zero(sd)))
}

/// Covariance outcome matching `correlation::covariance` conventions.
fn covariance_outcome(
    count: usize,
    cxy: f64,
    kind: VarianceKind,
) -> Result<MetricOutcome<f64>, MathError> {
    if count == 0 {
        return Err(MathError::EmptyInput);
    }
    match kind {
        VarianceKind::Sample if count < 2 => {
            return Ok(MetricOutcome::Unavailable(
                UnavailableReason::InsufficientObservations {
                    required: 2,
                    actual: count,
                },
            ));
        }
        VarianceKind::Population if count == 1 => {
            return Ok(MetricOutcome::Available(0.0));
        }
        _ => {}
    }
    if !cxy.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    if cxy == 0.0 {
        return Ok(MetricOutcome::Available(0.0));
    }
    let denom = match kind {
        VarianceKind::Sample => (count - 1) as f64,
        VarianceKind::Population => count as f64,
    };
    let cov = cxy / denom;
    if !cov.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    Ok(MetricOutcome::Available(canonical_zero(cov)))
}

/// Online Welford/Chan moments over a growing finite sequence.
///
/// Observations are centered on the first pushed value before Welford accumulation and
/// `M2` uses Neumaier compensation, so large common offsets (for example `1e9 + noise`)
/// keep full relative accuracy. Intermediate overflow returns
/// `MathError::NumericalOverflow`; `NaN`/`Inf` are never returned, and a failed `push`
/// leaves the accumulator unchanged.
#[derive(Clone, Debug)]
pub struct IncrementalMoments {
    agg: MomentAgg,
}

impl IncrementalMoments {
    /// Create an empty accumulator (`count() == 0`, `mean() == None`).
    pub fn new() -> Self {
        Self {
            agg: MomentAgg::empty(),
        }
    }

    /// Push one observation.
    ///
    /// Non-finite input is rejected with `MathError::NonFiniteInput { index }`, where
    /// `index` is the zero-based push sequence index (the current `count()`).
    pub fn push(&mut self, x: f64) -> Result<(), MathError> {
        let index = self.agg.count;
        if !x.is_finite() {
            return Err(MathError::NonFiniteInput { index });
        }
        self.agg.extend(x)
    }

    /// Number of successfully pushed observations.
    pub fn count(&self) -> usize {
        self.agg.count
    }

    /// Arithmetic mean, or `None` when empty (and defensively if reconstruction overflows).
    pub fn mean(&self) -> Option<f64> {
        if self.agg.count == 0 {
            return None;
        }
        let mean = self.agg.shift + self.agg.mean;
        if mean.is_finite() {
            Some(canonical_zero(mean))
        } else {
            None
        }
    }

    /// Variance matching `dispersion::variance` conventions: `Err(EmptyInput)` when empty,
    /// `Unavailable(InsufficientObservations)` for sample `count < 2`, and
    /// `Available(0.0)` for population `count == 1` or exact zero spread.
    pub fn variance(&self, kind: VarianceKind) -> Result<MetricOutcome<f64>, MathError> {
        let m2 = self.agg.m2()?;
        variance_outcome(self.agg.count, m2, kind)
    }

    /// Standard deviation matching `dispersion::std_dev` conventions.
    pub fn std_dev(&self, kind: VarianceKind) -> Result<MetricOutcome<f64>, MathError> {
        let m2 = self.agg.m2()?;
        std_dev_outcome(self.agg.count, m2, kind)
    }
}

/// Online Welford/Chan covariance and correlation over a growing finite bivariate sequence.
///
/// Uses the same shifted, Neumaier-compensated moments as [`IncrementalMoments`] and
/// matches `correlation::covariance` / `correlation::pearson_correlation` conventions,
/// including `ZeroVariance { series: "x" | "y" | "both" }` and clamping the correlation
/// to `[-1.0, 1.0]` with canonical zero.
#[derive(Clone, Debug)]
pub struct IncrementalCovariance {
    agg: CovAgg,
}

impl IncrementalCovariance {
    /// Create an empty accumulator.
    pub fn new() -> Self {
        Self {
            agg: CovAgg::empty(),
        }
    }

    /// Push one `(x, y)` observation.
    ///
    /// Non-finite input in either coordinate is rejected with
    /// `MathError::NonFiniteInput { index }`, where `index` is the zero-based push sequence
    /// index (the current `count()`).
    pub fn push(&mut self, x: f64, y: f64) -> Result<(), MathError> {
        let index = self.agg.count;
        if !x.is_finite() || !y.is_finite() {
            return Err(MathError::NonFiniteInput { index });
        }
        self.agg.extend(x, y)
    }

    /// Number of successfully pushed observation pairs.
    pub fn count(&self) -> usize {
        self.agg.count
    }

    /// Covariance matching `correlation::covariance` conventions: `Err(EmptyInput)` when
    /// empty, `Unavailable(InsufficientObservations)` for sample `count < 2`, and
    /// `Available(0.0)` for population `count == 1` or exact zero co-movement.
    pub fn covariance(&self, kind: VarianceKind) -> Result<MetricOutcome<f64>, MathError> {
        let cxy = self.agg.cxy()?;
        covariance_outcome(self.agg.count, cxy, kind)
    }

    /// Pearson correlation matching `correlation::pearson_correlation` conventions:
    /// `Err(EmptyInput)` when empty, `Unavailable(InsufficientObservations)` for
    /// `count < 2`, `Unavailable(ZeroVariance { series })` for constant series, and
    /// `Available(r)` clamped to `[-1.0, 1.0]` with canonical zero.
    pub fn correlation(&self) -> Result<MetricOutcome<f64>, MathError> {
        let count = self.agg.count;
        if count == 0 {
            return Err(MathError::EmptyInput);
        }
        if count < 2 {
            return Ok(MetricOutcome::Unavailable(
                UnavailableReason::InsufficientObservations {
                    required: 2,
                    actual: count,
                },
            ));
        }
        let m2x = self.agg.m2x()?.max(0.0);
        let m2y = self.agg.m2y()?.max(0.0);
        match (m2x == 0.0, m2y == 0.0) {
            (true, true) => {
                return Ok(MetricOutcome::Unavailable(
                    UnavailableReason::ZeroVariance { series: "both" },
                ));
            }
            (true, false) => {
                return Ok(MetricOutcome::Unavailable(
                    UnavailableReason::ZeroVariance { series: "x" },
                ));
            }
            (false, true) => {
                return Ok(MetricOutcome::Unavailable(
                    UnavailableReason::ZeroVariance { series: "y" },
                ));
            }
            (false, false) => {}
        }
        let cxy = self.agg.cxy()?;
        if cxy == 0.0 {
            return Ok(MetricOutcome::Available(0.0));
        }
        let sx = m2x.sqrt();
        let sy = m2y.sqrt();
        let denom = sx * sy;
        let r = if denom.is_finite() && denom != 0.0 {
            cxy / denom
        } else {
            (cxy / sx) / sy
        };
        if !r.is_finite() || r.abs() > CORR_OVERSHOOT_GUARD {
            return Err(MathError::NumericalOverflow);
        }
        Ok(MetricOutcome::Available(canonical_zero(r.clamp(-1.0, 1.0))))
    }
}

/// O(n) causal rolling variance matching [`rolling_variance`] semantics.
///
/// Uses a two-stack SWAG queue of compensated Welford/Chan aggregates, so each
/// observation is folded into each stack at most once instead of recomputing every
/// window. Validation order, warm-up `Unavailable(Warmup { index, window })` entries,
/// estimator conventions, and finite values match the O(n * window) reference oracle.
pub fn rolling_variance_incremental(
    xs: &[f64],
    window: usize,
    kind: VarianceKind,
) -> Result<Vec<MetricOutcome<f64>>, MathError> {
    if xs.is_empty() {
        return Err(MathError::EmptyInput);
    }
    validate_all_finite(xs)?;
    validate_window(window, xs.len(), min_window(kind))?;

    let mut queue = SlidingMomentQueue::new(window);
    let mut out = Vec::with_capacity(xs.len());
    for (t, &x) in xs.iter().enumerate() {
        queue.push(x)?;
        if t + 1 < window {
            out.push(MetricOutcome::Unavailable(UnavailableReason::Warmup {
                index: t,
                window,
            }));
        } else {
            let agg = queue.aggregate()?;
            out.push(variance_outcome(agg.count, agg.m2()?, kind)?);
        }
    }
    Ok(out)
}

/// O(n) causal rolling standard deviation matching [`rolling_std_dev`] semantics.
///
/// Shares the two-stack SWAG queue implementation with
/// [`rolling_variance_incremental`]; warm-up entries, validation, and outcomes mirror
/// the O(n * window) reference oracle.
pub fn rolling_std_dev_incremental(
    xs: &[f64],
    window: usize,
    kind: VarianceKind,
) -> Result<Vec<MetricOutcome<f64>>, MathError> {
    if xs.is_empty() {
        return Err(MathError::EmptyInput);
    }
    validate_all_finite(xs)?;
    validate_window(window, xs.len(), min_window(kind))?;

    let mut queue = SlidingMomentQueue::new(window);
    let mut out = Vec::with_capacity(xs.len());
    for (t, &x) in xs.iter().enumerate() {
        queue.push(x)?;
        if t + 1 < window {
            out.push(MetricOutcome::Unavailable(UnavailableReason::Warmup {
                index: t,
                window,
            }));
        } else {
            let agg = queue.aggregate()?;
            out.push(std_dev_outcome(agg.count, agg.m2()?, kind)?);
        }
    }
    Ok(out)
}

/// O(n) causal rolling covariance matching [`rolling_covariance`] semantics.
///
/// Uses a two-stack SWAG queue of shifted, compensated Welford/Chan bivariate aggregates.
/// Validation order (length mismatch before empty checks, `xs` before `ys` finiteness),
/// warm-up entries, and finite results match the O(n * window) reference oracle.
pub fn rolling_covariance_incremental(
    xs: &[f64],
    ys: &[f64],
    window: usize,
    kind: VarianceKind,
) -> Result<Vec<MetricOutcome<f64>>, MathError> {
    if xs.len() != ys.len() {
        return Err(MathError::LengthMismatch {
            left: xs.len(),
            right: ys.len(),
        });
    }
    if xs.is_empty() {
        return Err(MathError::EmptyInput);
    }
    validate_all_finite(xs)?;
    validate_all_finite(ys)?;
    validate_window(window, xs.len(), min_window(kind))?;

    let mut queue = SlidingCovarianceQueue::new(window);
    let mut out = Vec::with_capacity(xs.len());
    for (t, (&x, &y)) in xs.iter().zip(ys.iter()).enumerate() {
        queue.push(x, y)?;
        if t + 1 < window {
            out.push(MetricOutcome::Unavailable(UnavailableReason::Warmup {
                index: t,
                window,
            }));
        } else {
            let agg = queue.aggregate()?;
            out.push(covariance_outcome(agg.count, agg.cxy()?, kind)?);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::{
        covariance, mean, pearson_correlation, std_dev, variance, MathError, MetricOutcome,
        UnavailableReason, VarianceKind,
    };

    /// Deterministic SplitMix64 generator (no external dependencies).
    struct SplitMix64(u64);

    impl SplitMix64 {
        fn new(seed: u64) -> Self {
            Self(seed)
        }

        fn next_u64(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }

        fn uniform(&mut self) -> f64 {
            ((self.next_u64() >> 11) as f64) * (1.0 / 9_007_199_254_740_992.0)
        }

        fn centered(&mut self) -> f64 {
            self.uniform() * 2.0 - 1.0
        }
    }

    fn seeded_series(len: usize, seed: u64, offset: f64, scale: f64) -> Vec<f64> {
        let mut rng = SplitMix64::new(seed);
        (0..len).map(|_| offset + rng.centered() * scale).collect()
    }

    fn drift_series(len: usize, seed: u64) -> Vec<f64> {
        let mut rng = SplitMix64::new(seed);
        let mut acc = 0.0_f64;
        let mut out = Vec::with_capacity(len);
        for i in 0..len {
            acc += rng.centered() * 0.25 + if i % 997 == 0 { 0.5 } else { 0.0 };
            out.push(acc);
        }
        out
    }

    fn assert_close(actual: f64, expected: f64, rel_tol: f64, abs_tol: f64, context: &str) {
        let diff = (actual - expected).abs();
        let tol = abs_tol + rel_tol * expected.abs();
        assert!(
            actual.is_finite() && expected.is_finite() && diff <= tol,
            "{context}: actual={actual} expected={expected} diff={diff} tol={tol}"
        );
    }

    fn assert_outcome_close(
        actual: &MetricOutcome<f64>,
        expected: &MetricOutcome<f64>,
        rel_tol: f64,
        abs_tol: f64,
        context: &str,
    ) {
        match (actual, expected) {
            (MetricOutcome::Available(a), MetricOutcome::Available(e)) => {
                assert_close(*a, *e, rel_tol, abs_tol, context)
            }
            (MetricOutcome::Unavailable(a), MetricOutcome::Unavailable(e)) => {
                assert_eq!(a, e, "{context}: unavailable reason mismatch");
            }
            _ => panic!("{context}: outcome mismatch actual={actual:?} expected={expected:?}"),
        }
    }

    fn assert_series_close(
        actual: &[MetricOutcome<f64>],
        expected: &[MetricOutcome<f64>],
        rel_tol: f64,
        abs_tol: f64,
        context: &str,
    ) {
        assert_eq!(actual.len(), expected.len(), "{context}: length mismatch");
        for (i, (a, e)) in actual.iter().zip(expected.iter()).enumerate() {
            match (a, e) {
                (MetricOutcome::Available(x), MetricOutcome::Available(y)) => {
                    let diff = (*x - *y).abs();
                    let tol = abs_tol + rel_tol * y.abs();
                    assert!(
                        x.is_finite() && y.is_finite() && diff <= tol,
                        "{context}[{i}]: actual={x} expected={y} diff={diff} tol={tol}"
                    );
                }
                (MetricOutcome::Unavailable(x), MetricOutcome::Unavailable(y)) => {
                    assert_eq!(x, y, "{context}[{i}]: unavailable reason mismatch");
                }
                _ => panic!("{context}[{i}]: outcome mismatch actual={a:?} expected={e:?}"),
            }
        }
    }

    fn assert_outcome_never_non_finite(
        outcome: &Result<MetricOutcome<f64>, MathError>,
        context: &str,
    ) {
        match outcome {
            Ok(MetricOutcome::Available(v)) => {
                assert!(v.is_finite(), "{context}: non-finite value {v}")
            }
            Ok(MetricOutcome::Unavailable(_)) => {}
            Err(MathError::NumericalOverflow) => {}
            Err(other) => panic!("{context}: unexpected error {other:?}"),
        }
    }

    #[test]
    fn rolling_incremental_matches_reference_across_windows_offsets_and_kinds() {
        let series_cases = [
            (1001_u64, 0.0_f64, 1.0_f64, 80_usize),
            (1002, 1.0e9, 0.5, 80),
            (1003, -1.0e9, 0.25, 80),
            (1004, 0.0, 1.0e-6, 64),
        ];
        let windows = [1_usize, 2, 3, 5, 8, 13, 21, 40, 80];
        for (case_idx, (seed, offset, scale, len)) in series_cases.into_iter().enumerate() {
            let xs = seeded_series(len, seed, offset, scale);
            let ys = seeded_series(len, seed + 100, -offset, scale * 0.75);
            for &window in &windows {
                if window > len {
                    continue;
                }
                for kind in [VarianceKind::Sample, VarianceKind::Population] {
                    if kind == VarianceKind::Sample && window < 2 {
                        continue;
                    }
                    let expected_var =
                        rolling_variance(&xs, window, kind).expect("reference variance");
                    let actual_var = rolling_variance_incremental(&xs, window, kind)
                        .expect("incremental variance input is valid");
                    assert_series_close(
                        &actual_var,
                        &expected_var,
                        1e-9,
                        1e-9 * scale * scale,
                        &format!("variance case={case_idx} window={window} kind={kind:?}"),
                    );

                    let expected_sd =
                        rolling_std_dev(&xs, window, kind).expect("reference std dev");
                    let actual_sd = rolling_std_dev_incremental(&xs, window, kind)
                        .expect("incremental std dev input is valid");
                    assert_series_close(
                        &actual_sd,
                        &expected_sd,
                        1e-9,
                        1e-9 * scale,
                        &format!("std case={case_idx} window={window} kind={kind:?}"),
                    );

                    let expected_cov =
                        rolling_covariance(&xs, &ys, window, kind).expect("reference covariance");
                    let actual_cov = rolling_covariance_incremental(&xs, &ys, window, kind)
                        .expect("incremental covariance input is valid");
                    assert_series_close(
                        &actual_cov,
                        &expected_cov,
                        1e-9,
                        1e-9 * scale * scale,
                        &format!("covariance case={case_idx} window={window} kind={kind:?}"),
                    );
                }
            }
        }
    }

    #[test]
    fn rolling_incremental_long_drift_matches_reference() {
        let n = 50_000;
        let xs = drift_series(n, 0x5EED_0001);
        let ys = drift_series(n, 0x5EED_0002);
        let window = 32;

        let expected_var =
            rolling_variance(&xs, window, VarianceKind::Sample).expect("reference variance");
        let actual_var = rolling_variance_incremental(&xs, window, VarianceKind::Sample)
            .expect("incremental variance");
        assert_series_close(
            &actual_var,
            &expected_var,
            1e-9,
            1e-9,
            "long drift variance",
        );

        let expected_cov =
            rolling_covariance(&xs, &ys, window, VarianceKind::Sample).expect("reference cov");
        let actual_cov = rolling_covariance_incremental(&xs, &ys, window, VarianceKind::Sample)
            .expect("incremental covariance");
        assert_series_close(
            &actual_cov,
            &expected_cov,
            1e-9,
            1e-9,
            "long drift covariance",
        );

        for t in 0..(window - 1) {
            assert_eq!(
                actual_var[t],
                MetricOutcome::Unavailable(UnavailableReason::Warmup { index: t, window })
            );
        }
        assert!(matches!(
            &actual_var[window - 1],
            MetricOutcome::Available(v) if v.is_finite()
        ));
    }

    #[test]
    fn rolling_incremental_constant_and_single_element_windows() {
        let xs = [2.5_f64; 12];
        let ys = [-7.25_f64; 12];
        for window in [2_usize, 3, 5, 12] {
            for kind in [VarianceKind::Sample, VarianceKind::Population] {
                let actual_var = rolling_variance_incremental(&xs, window, kind)
                    .expect("incremental constant variance");
                let expected_var =
                    rolling_variance(&xs, window, kind).expect("reference constant variance");
                assert_eq!(actual_var, expected_var);
                let actual_std = rolling_std_dev_incremental(&xs, window, kind)
                    .expect("incremental constant std");
                let expected_std =
                    rolling_std_dev(&xs, window, kind).expect("reference constant std");
                assert_eq!(actual_std, expected_std);
                let actual_cov = rolling_covariance_incremental(&xs, &ys, window, kind)
                    .expect("incremental constant covariance");
                let expected_cov =
                    rolling_covariance(&xs, &ys, window, kind).expect("reference constant cov");
                assert_eq!(actual_cov, expected_cov);
                for t in 0..(window - 1) {
                    assert_eq!(
                        actual_var[t],
                        MetricOutcome::Unavailable(UnavailableReason::Warmup { index: t, window })
                    );
                }
                for t in (window - 1)..xs.len() {
                    assert_eq!(actual_var[t], MetricOutcome::Available(0.0));
                    assert_eq!(actual_std[t], MetricOutcome::Available(0.0));
                    assert_eq!(actual_cov[t], MetricOutcome::Available(0.0));
                }
            }
        }

        // Population window == 1: every index is a single-element zero-spread window.
        let var1 = rolling_variance_incremental(&xs, 1, VarianceKind::Population)
            .expect("incremental variance window 1");
        assert_eq!(
            var1,
            rolling_variance(&xs, 1, VarianceKind::Population).expect("reference variance w1")
        );
        assert!(var1.iter().all(|out| *out == MetricOutcome::Available(0.0)));
        let std1 = rolling_std_dev_incremental(&xs, 1, VarianceKind::Population)
            .expect("incremental std window 1");
        assert_eq!(
            std1,
            rolling_std_dev(&xs, 1, VarianceKind::Population).expect("reference std w1")
        );
        assert!(std1.iter().all(|out| *out == MetricOutcome::Available(0.0)));
        let cov1 = rolling_covariance_incremental(&xs, &ys, 1, VarianceKind::Population)
            .expect("incremental covariance window 1");
        assert_eq!(
            cov1,
            rolling_covariance(&xs, &ys, 1, VarianceKind::Population).expect("reference cov w1")
        );
        assert!(cov1.iter().all(|out| *out == MetricOutcome::Available(0.0)));
    }

    #[test]
    fn rolling_incremental_constant_segments_match_reference() {
        let segmented = [1.0_f64, 1.0, 1.0, 2.0, 2.0, 2.0, 2.0, 5.0];
        for window in [2_usize, 3, 4] {
            let actual = rolling_variance_incremental(&segmented, window, VarianceKind::Sample)
                .expect("incremental segmented variance");
            let expected = rolling_variance(&segmented, window, VarianceKind::Sample)
                .expect("reference segmented variance");
            assert_series_close(&actual, &expected, 1e-12, 1e-12, "segments");
        }
        let w2 = rolling_variance_incremental(&segmented, 2, VarianceKind::Sample)
            .expect("incremental segmented variance w2");
        for t in [1_usize, 2, 4, 5, 6] {
            assert_eq!(w2[t], MetricOutcome::Available(0.0));
        }
        let w3 = rolling_variance_incremental(&segmented, 3, VarianceKind::Sample)
            .expect("incremental segmented variance w3");
        for t in [2_usize, 5, 6] {
            assert_eq!(w3[t], MetricOutcome::Available(0.0));
        }
        let w4 = rolling_variance_incremental(&segmented, 4, VarianceKind::Sample)
            .expect("incremental segmented variance w4");
        assert_eq!(w4[6], MetricOutcome::Available(0.0));
    }

    #[test]
    fn rolling_incremental_single_element_window_never_combines_evicted_values() {
        let xs = [1.0e300_f64, -1.0e300, 1.0e300, -1.0e300];
        let ys = [-1.0e300_f64, 1.0e300, -1.0e300, 1.0e300];
        let var = rolling_variance_incremental(&xs, 1, VarianceKind::Population)
            .expect("window 1 variance must only inspect single elements");
        assert_eq!(
            var,
            rolling_variance(&xs, 1, VarianceKind::Population)
                .expect("reference window 1 variance")
        );
        assert!(var.iter().all(|out| *out == MetricOutcome::Available(0.0)));
        let std = rolling_std_dev_incremental(&xs, 1, VarianceKind::Population)
            .expect("window 1 std must only inspect single elements");
        assert_eq!(
            std,
            rolling_std_dev(&xs, 1, VarianceKind::Population).expect("reference window 1 std")
        );
        let cov = rolling_covariance_incremental(&xs, &ys, 1, VarianceKind::Population)
            .expect("window 1 covariance must only inspect single elements");
        assert_eq!(
            cov,
            rolling_covariance(&xs, &ys, 1, VarianceKind::Population)
                .expect("reference window 1 covariance")
        );
        assert!(cov.iter().all(|out| *out == MetricOutcome::Available(0.0)));
    }

    #[test]
    fn rolling_incremental_warmup_and_window_equals_len_parity() {
        let xs = seeded_series(10, 777, 0.0, 1.0);
        let ys = seeded_series(10, 778, 0.0, 1.0);
        let len = xs.len();

        let var = rolling_variance_incremental(&xs, len, VarianceKind::Sample)
            .expect("incremental variance window == len");
        let expected_var = rolling_variance(&xs, len, VarianceKind::Sample)
            .expect("reference variance window == len");
        assert_eq!(var.len(), len);
        for t in 0..(len - 1) {
            assert_eq!(
                var[t],
                MetricOutcome::Unavailable(UnavailableReason::Warmup {
                    index: t,
                    window: len
                })
            );
        }
        assert!(matches!(
            &var[len - 1],
            MetricOutcome::Available(v) if v.is_finite()
        ));
        assert_series_close(&var, &expected_var, 1e-9, 1e-9, "window == len variance");

        let std = rolling_std_dev_incremental(&xs, len, VarianceKind::Population)
            .expect("incremental std window == len");
        let expected_std = rolling_std_dev(&xs, len, VarianceKind::Population)
            .expect("reference std window == len");
        assert_series_close(&std, &expected_std, 1e-9, 1e-9, "window == len std");

        let cov = rolling_covariance_incremental(&xs, &ys, len, VarianceKind::Sample)
            .expect("incremental covariance window == len");
        let expected_cov = rolling_covariance(&xs, &ys, len, VarianceKind::Sample)
            .expect("reference covariance window == len");
        assert_series_close(&cov, &expected_cov, 1e-9, 1e-9, "window == len covariance");

        let w2 = rolling_variance_incremental(&xs, 2, VarianceKind::Sample)
            .expect("incremental variance window 2");
        assert_eq!(
            w2[0],
            MetricOutcome::Unavailable(UnavailableReason::Warmup {
                index: 0,
                window: 2
            })
        );
        assert!(matches!(&w2[1], MetricOutcome::Available(v) if v.is_finite()));
        assert_series_close(
            &w2,
            &rolling_variance(&xs, 2, VarianceKind::Sample).expect("reference variance w2"),
            1e-9,
            1e-9,
            "window 2 variance",
        );
    }

    #[test]
    fn rolling_incremental_validation_parity() {
        let xs = [1.0_f64, 2.0, 3.0, 4.0];
        let ys = [2.0_f64, 1.0, 0.5, 0.25];

        assert_eq!(
            rolling_variance_incremental(&[], 2, VarianceKind::Sample),
            rolling_variance(&[], 2, VarianceKind::Sample)
        );
        assert_eq!(
            rolling_std_dev_incremental(&[], 2, VarianceKind::Sample),
            rolling_std_dev(&[], 2, VarianceKind::Sample)
        );
        assert_eq!(
            rolling_covariance_incremental(&[], &[], 2, VarianceKind::Sample),
            rolling_covariance(&[], &[], 2, VarianceKind::Sample)
        );
        assert_eq!(
            rolling_covariance_incremental(&[], &[1.0], 2, VarianceKind::Sample),
            rolling_covariance(&[], &[1.0], 2, VarianceKind::Sample)
        );
        assert_eq!(
            rolling_covariance_incremental(&xs, &ys[..3], 2, VarianceKind::Sample),
            Err(MathError::LengthMismatch { left: 4, right: 3 })
        );

        for window in [0_usize, 1, 5] {
            for kind in [VarianceKind::Sample, VarianceKind::Population] {
                assert_eq!(
                    rolling_variance_incremental(&xs, window, kind),
                    rolling_variance(&xs, window, kind)
                );
                assert_eq!(
                    rolling_std_dev_incremental(&xs, window, kind),
                    rolling_std_dev(&xs, window, kind)
                );
                assert_eq!(
                    rolling_covariance_incremental(&xs, &ys, window, kind),
                    rolling_covariance(&xs, &ys, window, kind)
                );
            }
        }
        assert_eq!(
            rolling_variance_incremental(&xs, 1, VarianceKind::Sample),
            Err(MathError::InvalidWindow {
                window: 1,
                series_len: 4
            })
        );

        let bad_x = [1.0_f64, f64::NAN, 3.0, 4.0];
        let bad_y = [1.0_f64, 2.0, f64::INFINITY, 4.0];
        assert_eq!(
            rolling_variance_incremental(&bad_x, 2, VarianceKind::Sample),
            rolling_variance(&bad_x, 2, VarianceKind::Sample)
        );
        assert_eq!(
            rolling_variance_incremental(&bad_x, 2, VarianceKind::Sample),
            Err(MathError::NonFiniteInput { index: 1 })
        );
        assert_eq!(
            rolling_std_dev_incremental(&bad_x, 2, VarianceKind::Sample),
            Err(MathError::NonFiniteInput { index: 1 })
        );
        assert_eq!(
            rolling_covariance_incremental(&bad_x, &ys, 2, VarianceKind::Sample),
            rolling_covariance(&bad_x, &ys, 2, VarianceKind::Sample)
        );
        assert_eq!(
            rolling_covariance_incremental(&xs, &bad_y, 2, VarianceKind::Sample),
            rolling_covariance(&xs, &bad_y, 2, VarianceKind::Sample)
        );
        assert_eq!(
            rolling_covariance_incremental(&xs, &bad_y, 2, VarianceKind::Sample),
            Err(MathError::NonFiniteInput { index: 2 })
        );

        // Validation precedence: finiteness before window validity; length before finiteness.
        assert_eq!(
            rolling_variance_incremental(&bad_x, 0, VarianceKind::Sample),
            Err(MathError::NonFiniteInput { index: 1 })
        );
        assert_eq!(
            rolling_covariance_incremental(&bad_x, &bad_y, 0, VarianceKind::Sample),
            Err(MathError::NonFiniteInput { index: 1 })
        );
        assert_eq!(
            rolling_covariance_incremental(&bad_x, &ys[..3], 2, VarianceKind::Sample),
            Err(MathError::LengthMismatch { left: 4, right: 3 })
        );
    }

    #[test]
    fn incremental_moments_matches_direct_on_prefixes() {
        let cases = [
            (101_u64, 0.0_f64, 1.0_f64),
            (102, 1.0e9, 0.5),
            (103, -1.0e9, 0.25),
            (104, 0.0, 1.0e-6),
        ];
        for (seed, offset, scale) in cases {
            let xs = seeded_series(160, seed, offset, scale);
            let mut inc = IncrementalMoments::new();
            assert_eq!(inc.count(), 0);
            assert_eq!(inc.mean(), None);
            assert_eq!(
                inc.variance(VarianceKind::Sample),
                Err(MathError::EmptyInput)
            );
            assert_eq!(
                inc.variance(VarianceKind::Population),
                Err(MathError::EmptyInput)
            );
            assert_eq!(
                inc.std_dev(VarianceKind::Sample),
                Err(MathError::EmptyInput)
            );
            assert_eq!(
                inc.std_dev(VarianceKind::Population),
                Err(MathError::EmptyInput)
            );
            for (i, &x) in xs.iter().enumerate() {
                inc.push(x).expect("finite push");
                let n = i + 1;
                assert_eq!(inc.count(), n);
                let prefix = &xs[..n];
                let direct_mean = mean(prefix).expect("direct mean");
                let inc_mean = inc.mean().expect("incremental mean");
                assert_close(
                    inc_mean,
                    direct_mean,
                    1e-12,
                    1e-12 * scale.max(1.0),
                    &format!("mean seed={seed} n={n}"),
                );
                for kind in [VarianceKind::Sample, VarianceKind::Population] {
                    let expected_var = variance(prefix, kind).expect("direct variance");
                    let actual_var = inc.variance(kind).expect("incremental variance");
                    assert_outcome_close(
                        &actual_var,
                        &expected_var,
                        1e-9,
                        1e-9 * scale * scale,
                        &format!("variance seed={seed} n={n} kind={kind:?}"),
                    );
                    let expected_sd = std_dev(prefix, kind).expect("direct std dev");
                    let actual_sd = inc.std_dev(kind).expect("incremental std dev");
                    assert_outcome_close(
                        &actual_sd,
                        &expected_sd,
                        1e-9,
                        1e-9 * scale,
                        &format!("std seed={seed} n={n} kind={kind:?}"),
                    );
                }
            }
        }
    }

    #[test]
    fn incremental_moments_insufficient_observations_match_conventions() {
        let mut inc = IncrementalMoments::new();
        inc.push(3.5).expect("first push");
        assert_eq!(inc.count(), 1);
        assert_eq!(inc.mean(), Some(3.5));
        assert_eq!(
            inc.variance(VarianceKind::Sample),
            Ok(MetricOutcome::Unavailable(
                UnavailableReason::InsufficientObservations {
                    required: 2,
                    actual: 1
                }
            ))
        );
        assert_eq!(
            inc.std_dev(VarianceKind::Sample),
            Ok(MetricOutcome::Unavailable(
                UnavailableReason::InsufficientObservations {
                    required: 2,
                    actual: 1
                }
            ))
        );
        assert_eq!(
            inc.variance(VarianceKind::Population),
            Ok(MetricOutcome::Available(0.0))
        );
        assert_eq!(
            inc.std_dev(VarianceKind::Population),
            Ok(MetricOutcome::Available(0.0))
        );
        assert_eq!(
            inc.variance(VarianceKind::Sample),
            variance(&[3.5], VarianceKind::Sample)
        );
        assert_eq!(
            inc.variance(VarianceKind::Population),
            variance(&[3.5], VarianceKind::Population)
        );
        inc.push(4.5).expect("second push");
        assert_eq!(inc.count(), 2);
        assert_eq!(inc.mean(), Some(4.0));
        for kind in [VarianceKind::Sample, VarianceKind::Population] {
            assert_eq!(inc.variance(kind), variance(&[3.5, 4.5], kind));
            assert_eq!(inc.std_dev(kind), std_dev(&[3.5, 4.5], kind));
        }
    }

    #[test]
    fn incremental_moments_rejects_non_finite_without_mutating_state() {
        let mut inc = IncrementalMoments::new();
        assert_eq!(
            inc.push(f64::NAN),
            Err(MathError::NonFiniteInput { index: 0 })
        );
        assert_eq!(
            inc.push(f64::INFINITY),
            Err(MathError::NonFiniteInput { index: 0 })
        );
        assert_eq!(inc.count(), 0);
        assert_eq!(inc.mean(), None);
        inc.push(1.0).expect("finite push 1");
        inc.push(2.0).expect("finite push 2");
        let before = inc.variance(VarianceKind::Sample).expect("variance before");
        assert_eq!(
            inc.push(f64::NEG_INFINITY),
            Err(MathError::NonFiniteInput { index: 2 })
        );
        assert_eq!(inc.count(), 2);
        assert_eq!(
            inc.variance(VarianceKind::Sample).expect("variance"),
            before
        );
        inc.push(3.0).expect("finite push after rejection");
        assert_eq!(inc.count(), 3);
    }

    #[test]
    fn incremental_moments_long_drift_matches_direct_at_checkpoints() {
        let n = 50_000;
        let xs = drift_series(n, 0x5EED_0003);
        let checkpoints = [1_usize, 2, 10, 100, 1_000, 10_000, 25_000, 50_000];
        let mut inc = IncrementalMoments::new();
        let mut next_cp = 0;
        for (i, &x) in xs.iter().enumerate() {
            inc.push(x).expect("push drift observation");
            let pushed = i + 1;
            if next_cp < checkpoints.len() && pushed == checkpoints[next_cp] {
                let prefix = &xs[..pushed];
                let direct_mean = mean(prefix).expect("direct mean");
                let inc_mean = inc.mean().expect("incremental mean");
                assert_close(inc_mean, direct_mean, 1e-12, 1e-9, "long drift mean");
                for kind in [VarianceKind::Sample, VarianceKind::Population] {
                    let expected_var = variance(prefix, kind).expect("direct variance");
                    let actual_var = inc.variance(kind).expect("incremental variance");
                    assert_outcome_close(
                        &actual_var,
                        &expected_var,
                        1e-9,
                        1e-9,
                        "long drift variance",
                    );
                    let expected_sd = std_dev(prefix, kind).expect("direct std dev");
                    let actual_sd = inc.std_dev(kind).expect("incremental std dev");
                    assert_outcome_close(&actual_sd, &expected_sd, 1e-9, 1e-9, "long drift std");
                }
                next_cp += 1;
            }
        }
        assert_eq!(next_cp, checkpoints.len());
    }

    #[test]
    fn incremental_moments_extreme_values_never_return_nan_or_inf() {
        let mut moments = IncrementalMoments::new();
        let mut push_error = None;
        for x in [1.0e300_f64, -1.0e300, 1.0e300, 0.0] {
            if let Err(err) = moments.push(x) {
                push_error = Some(err);
                break;
            }
        }
        if let Some(err) = push_error {
            assert_eq!(err, MathError::NumericalOverflow);
        }
        if let Some(mean) = moments.mean() {
            assert!(mean.is_finite());
        }
        for kind in [VarianceKind::Sample, VarianceKind::Population] {
            assert_outcome_never_non_finite(&moments.variance(kind), "extreme variance");
            assert_outcome_never_non_finite(&moments.std_dev(kind), "extreme std");
        }

        let mut constant = IncrementalMoments::new();
        for _ in 0..8 {
            constant.push(1.0e300).expect("constant extreme push");
        }
        assert_eq!(constant.count(), 8);
        assert_eq!(constant.mean(), Some(1.0e300));
        assert_eq!(
            constant.variance(VarianceKind::Sample),
            Ok(MetricOutcome::Available(0.0))
        );
        assert_eq!(
            constant.variance(VarianceKind::Population),
            Ok(MetricOutcome::Available(0.0))
        );
        assert_eq!(
            constant.std_dev(VarianceKind::Sample),
            Ok(MetricOutcome::Available(0.0))
        );

        let mut maxed = IncrementalMoments::new();
        let mut max_push_error = None;
        for x in [f64::MAX, -f64::MAX] {
            if let Err(err) = maxed.push(x) {
                max_push_error = Some(err);
                break;
            }
        }
        if let Some(err) = max_push_error {
            assert_eq!(err, MathError::NumericalOverflow);
        }
        for kind in [VarianceKind::Sample, VarianceKind::Population] {
            assert_outcome_never_non_finite(&maxed.variance(kind), "max variance");
            assert_outcome_never_non_finite(&maxed.std_dev(kind), "max std");
        }
        if let Some(mean) = maxed.mean() {
            assert!(mean.is_finite());
        }
    }

    #[test]
    fn incremental_covariance_matches_direct_on_prefixes() {
        let cases = [
            (201_u64, 0.0_f64, 1.0_f64, 0.0_f64, 0.75_f64),
            (202, 1.0e9, 0.5, -1.0e9, 0.25),
            (203, -1.0e9, 0.25, 1.0e9, 0.5),
            (204, 0.0, 1.0e-6, 0.0, 1.0e-6),
        ];
        for (seed, off_x, scale_x, off_y, scale_y) in cases {
            let xs = seeded_series(140, seed, off_x, scale_x);
            let ys = seeded_series(140, seed + 50, off_y, scale_y);
            let mut inc = IncrementalCovariance::new();
            assert_eq!(inc.count(), 0);
            assert_eq!(
                inc.covariance(VarianceKind::Sample),
                Err(MathError::EmptyInput)
            );
            assert_eq!(inc.correlation(), Err(MathError::EmptyInput));
            for (i, (&x, &y)) in xs.iter().zip(ys.iter()).enumerate() {
                inc.push(x, y).expect("finite pair push");
                let n = i + 1;
                assert_eq!(inc.count(), n);
                let px = &xs[..n];
                let py = &ys[..n];
                for kind in [VarianceKind::Sample, VarianceKind::Population] {
                    let expected_cov = covariance(px, py, kind).expect("direct covariance");
                    let actual_cov = inc.covariance(kind).expect("incremental covariance");
                    assert_outcome_close(
                        &actual_cov,
                        &expected_cov,
                        1e-9,
                        1e-9 * scale_x * scale_y,
                        &format!("cov seed={seed} n={n} kind={kind:?}"),
                    );
                }
                let expected_corr = pearson_correlation(px, py).expect("direct correlation");
                let actual_corr = inc.correlation().expect("incremental correlation");
                assert_outcome_close(
                    &actual_corr,
                    &expected_corr,
                    1e-9,
                    1e-9,
                    &format!("corr seed={seed} n={n}"),
                );
            }
        }
    }

    #[test]
    fn incremental_covariance_correlation_zero_variance_and_bounds() {
        let x = [1.0_f64, 2.0, 3.0, 4.0];
        let y_const = [3.0_f64; 4];
        let mut y_const_inc = IncrementalCovariance::new();
        for (&a, &b) in x.iter().zip(y_const.iter()) {
            y_const_inc.push(a, b).expect("finite pair");
        }
        assert_eq!(
            y_const_inc.correlation(),
            Ok(MetricOutcome::Unavailable(
                UnavailableReason::ZeroVariance { series: "y" }
            ))
        );
        assert_eq!(
            y_const_inc.correlation().expect("corr"),
            pearson_correlation(&x, &y_const).expect("direct corr")
        );
        assert_eq!(
            y_const_inc.covariance(VarianceKind::Sample),
            Ok(MetricOutcome::Available(0.0))
        );
        assert_eq!(
            y_const_inc.covariance(VarianceKind::Sample).expect("cov"),
            covariance(&x, &y_const, VarianceKind::Sample).expect("direct cov")
        );

        let x_const = [2.0_f64; 4];
        let y = [1.0_f64, 4.0, 2.0, 8.0];
        let mut x_const_inc = IncrementalCovariance::new();
        for (&a, &b) in x_const.iter().zip(y.iter()) {
            x_const_inc.push(a, b).expect("finite pair");
        }
        assert_eq!(
            x_const_inc.correlation(),
            Ok(MetricOutcome::Unavailable(
                UnavailableReason::ZeroVariance { series: "x" }
            ))
        );
        assert_eq!(
            x_const_inc.correlation().expect("corr"),
            pearson_correlation(&x_const, &y).expect("direct corr")
        );

        let both_const = [5.0_f64; 4];
        let mut both_inc = IncrementalCovariance::new();
        for (&a, &b) in x_const.iter().zip(both_const.iter()) {
            both_inc.push(a, b).expect("finite pair");
        }
        assert_eq!(
            both_inc.correlation(),
            Ok(MetricOutcome::Unavailable(
                UnavailableReason::ZeroVariance { series: "both" }
            ))
        );
        assert_eq!(
            both_inc.correlation().expect("corr"),
            pearson_correlation(&x_const, &both_const).expect("direct corr")
        );
        assert_eq!(
            both_inc.covariance(VarianceKind::Sample),
            Ok(MetricOutcome::Available(0.0))
        );

        let mut empty = IncrementalCovariance::new();
        assert_eq!(empty.count(), 0);
        assert_eq!(
            empty.covariance(VarianceKind::Sample),
            Err(MathError::EmptyInput)
        );
        assert_eq!(empty.correlation(), Err(MathError::EmptyInput));
        empty.push(1.0, 2.0).expect("single pair");
        assert_eq!(empty.count(), 1);
        assert_eq!(
            empty.covariance(VarianceKind::Sample),
            Ok(MetricOutcome::Unavailable(
                UnavailableReason::InsufficientObservations {
                    required: 2,
                    actual: 1
                }
            ))
        );
        assert_eq!(
            empty.covariance(VarianceKind::Population),
            Ok(MetricOutcome::Available(0.0))
        );
        assert_eq!(
            empty.correlation(),
            Ok(MetricOutcome::Unavailable(
                UnavailableReason::InsufficientObservations {
                    required: 2,
                    actual: 1
                }
            ))
        );
        assert_eq!(
            empty.covariance(VarianceKind::Sample).expect("cov"),
            covariance(&[1.0], &[2.0], VarianceKind::Sample).expect("direct cov")
        );
        assert_eq!(
            empty.correlation().expect("corr"),
            pearson_correlation(&[1.0], &[2.0]).expect("direct corr")
        );

        // Perfectly linear relations clamp to [-1, 1].
        let base = seeded_series(60, 301, 0.0, 2.0);
        let pos: Vec<f64> = base.iter().map(|v| 2.5 * v - 4.0).collect();
        let neg: Vec<f64> = base.iter().map(|v| -1.75 * v + 3.0).collect();
        let mut pos_inc = IncrementalCovariance::new();
        let mut neg_inc = IncrementalCovariance::new();
        for ((&bx, &py), &ny) in base.iter().zip(pos.iter()).zip(neg.iter()) {
            pos_inc.push(bx, py).expect("push positive linear");
            neg_inc.push(bx, ny).expect("push negative linear");
        }
        match pos_inc.correlation().expect("positive correlation") {
            MetricOutcome::Available(r) => {
                assert!(r.is_finite() && (-1.0..=1.0).contains(&r));
                assert!((r - 1.0).abs() < 1e-12, "expected ~1, got {r}");
            }
            other => panic!("expected Available correlation, got {other:?}"),
        }
        match neg_inc.correlation().expect("negative correlation") {
            MetricOutcome::Available(r) => {
                assert!(r.is_finite() && (-1.0..=1.0).contains(&r));
                assert!((r + 1.0).abs() < 1e-12, "expected ~-1, got {r}");
            }
            other => panic!("expected Available correlation, got {other:?}"),
        }
    }

    #[test]
    fn incremental_covariance_rejects_non_finite_without_mutating_state() {
        let mut inc = IncrementalCovariance::new();
        assert_eq!(
            inc.push(f64::NAN, 1.0),
            Err(MathError::NonFiniteInput { index: 0 })
        );
        assert_eq!(
            inc.push(1.0, f64::INFINITY),
            Err(MathError::NonFiniteInput { index: 0 })
        );
        assert_eq!(inc.count(), 0);
        inc.push(1.0, 2.0).expect("finite pair");
        let before = inc.covariance(VarianceKind::Sample).expect("cov before");
        assert_eq!(
            inc.push(2.0, f64::NAN),
            Err(MathError::NonFiniteInput { index: 1 })
        );
        assert_eq!(
            inc.push(f64::NEG_INFINITY, 3.0),
            Err(MathError::NonFiniteInput { index: 1 })
        );
        assert_eq!(inc.count(), 1);
        assert_eq!(inc.covariance(VarianceKind::Sample).expect("cov"), before);
        inc.push(3.0, 4.0).expect("finite pair after rejection");
        assert_eq!(inc.count(), 2);
    }

    #[test]
    fn incremental_covariance_extreme_values_never_return_nan_or_inf() {
        let mut inc = IncrementalCovariance::new();
        let mut push_error = None;
        for (x, y) in [
            (1.0e300_f64, 1.0e300_f64),
            (-1.0e300, 1.0e300),
            (1.0e300, -1.0e300),
            (0.0, 0.0),
        ] {
            if let Err(err) = inc.push(x, y) {
                push_error = Some(err);
                break;
            }
        }
        if let Some(err) = push_error {
            assert_eq!(err, MathError::NumericalOverflow);
        }
        for kind in [VarianceKind::Sample, VarianceKind::Population] {
            assert_outcome_never_non_finite(&inc.covariance(kind), "extreme covariance");
        }
        match inc.correlation() {
            Ok(MetricOutcome::Available(r)) => {
                assert!(r.is_finite() && (-1.0..=1.0).contains(&r))
            }
            Ok(MetricOutcome::Unavailable(_)) => {}
            Err(MathError::NumericalOverflow) => {}
            Err(other) => panic!("unexpected correlation error {other:?}"),
        }
    }
}
