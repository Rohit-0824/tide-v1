//! Pure-`std` standard normal CDF and inverse CDF (PPF) using analytic identities.
//!
//! Zero external crates (`no libm / statrs`):
//! - `normal_cdf(x)` uses the strictly positive Kummer power series for `erf(z)` when `|z| <= 1.0`
//!   and Laplace's continued fraction for `erfcx(z)` (modified Lentz) when `|z| > 1.0`.
//! - `normal_ppf(p)` uses Abramowitz & Stegun (1964) §26.2.23 rational seed on `p in (0, 0.5]`
//!   (symmetry for `p > 0.5`) polished by 4 iterations of Halley's method.

use super::{canonical_zero, MathError};
use std::f64::consts::{FRAC_1_SQRT_2, FRAC_2_SQRT_PI};

const SQRT_PI: f64 = 1.772_453_850_905_516;
const INV_SQRT_2PI: f64 = 0.398_942_280_401_432_7;

/// Strictly positive-term series: `erf(z) = (2/sqrt(pi)) * z * exp(-z^2) * sum_k (2 z^2)^k / (2k+1)!!`.
fn erf_series(z: f64) -> f64 {
    let z2_2 = 2.0 * z * z;
    let mut term = 1.0_f64;
    let mut sum = 1.0_f64;
    for k in 1..=200 {
        term *= z2_2 / (2 * k + 1) as f64;
        sum += term;
        if term <= sum * f64::EPSILON * 0.25 {
            break;
        }
    }
    FRAC_2_SQRT_PI * z * (-z * z).exp() * sum
}

/// Laplace continued fraction for `erfcx(z) = exp(z^2) * erfc(z)` on `z > 0` via modified Lentz.
fn erfcx_cf(z: f64) -> f64 {
    let tiny = 1e-300_f64;
    let mut f = z;
    if f == 0.0 {
        f = tiny;
    }
    let mut c = f;
    let mut d = 0.0_f64;
    for k in 1..=500 {
        let a = 0.5 * k as f64;
        let b = z;
        d = b + a * d;
        if d.abs() < tiny {
            d = tiny;
        }
        c = b + a / c;
        if c.abs() < tiny {
            c = tiny;
        }
        d = 1.0 / d;
        let delta = c * d;
        f *= delta;
        if (delta - 1.0).abs() <= f64::EPSILON * 2.0 {
            break;
        }
    }
    1.0 / (SQRT_PI * f)
}

/// Tail-preserving standard normal CDF `Phi(x)` for all finite `f64` values.
pub fn normal_cdf(x: f64) -> Result<f64, MathError> {
    if !x.is_finite() {
        return Err(MathError::NonFiniteInput { index: 0 });
    }
    if x == 0.0 {
        return Ok(0.5);
    }
    let z = x.abs() * FRAC_1_SQRT_2;
    let val = if z <= 1.0 {
        let e = erf_series(z);
        if x > 0.0 {
            0.5 + 0.5 * e
        } else {
            0.5 - 0.5 * e
        }
    } else {
        let tail = 0.5 * (-z * z).exp() * erfcx_cf(z);
        if x > 0.0 {
            1.0 - tail
        } else {
            tail
        }
    };
    Ok(canonical_zero(val.clamp(0.0, 1.0)))
}

/// Standard normal inverse CDF (quantile function) `Phi^-1(p)` on strictly open `(0, 1)`.
pub fn normal_ppf(p: f64) -> Result<f64, MathError> {
    if !p.is_finite() || p <= 0.0 || p >= 1.0 {
        return Err(MathError::InvalidParameter { name: "p" });
    }
    if p == 0.5 {
        return Ok(0.0);
    }
    let upper = p > 0.5;
    let q = if upper { 1.0 - p } else { p };

    // Abramowitz & Stegun (1964) §26.2.23 rational seed for lower tail `q in (0, 0.5)`.
    let t = (-2.0 * q.ln()).sqrt();
    let num = 2.515_517 + 0.802_853 * t + 0.010_328 * t * t;
    let den = 1.0 + 1.432_788 * t + 0.189_269 * t * t + 0.001_308 * t * t * t;
    let mut z = -(t - num / den);

    // Halley polish on `f(z) = Phi(z) - q` (`z < 0`): `f''/f' = -z`.
    for _ in 0..4 {
        let cdf = normal_cdf(z)?;
        let pdf = INV_SQRT_2PI * (-0.5 * z * z).exp();
        if pdf == 0.0 || !pdf.is_finite() {
            break;
        }
        let u = (cdf - q) / pdf;
        let denom = 1.0 + 0.5 * z * u;
        if denom == 0.0 || !denom.is_finite() {
            break;
        }
        let step = u / denom;
        z -= step;
        if step.abs() <= z.abs().max(1.0) * f64::EPSILON * 4.0 {
            break;
        }
    }
    Ok(canonical_zero(if upper { -z } else { z }))
}
