//! Versioned integer fee policies for one NSE cash-equity paper order.
//! The original legacy fee remains the default. An estimated fee policy must
//! be bound to a new simulated order explicitly.
use crate::{simulated_fee_for_qty, Money, Price, Qty, Side};
use serde::{Deserialize, Serialize};

const RATE_SCALE: i128 = 10_000_000;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum FeePolicyVersion {
    /// The accepted desktop plumbing/accounting fixture: 20 paise per share.
    #[serde(rename = "legacy-share-20-v1")]
    #[default]
    LegacyShare20V1,
    /// Estimated intraday NSE cash-equity charges reviewed against primary sources
    /// on 2026-12-22:
    /// - `SEBI/HO/MRD/TPD-1/P/CIR/2024/92` & `NSE/FA/64232` (eff. 2024-10-01):
    ///   `0.00297%` exchange transaction charge + `0.0001%` IPFT = `0.00307%` (`307` at `RATE_SCALE=10_000_000`).
    /// - Finance Act (No. 2) 2024 & Finance Act 2026: equity intraday STT `0.025%` sell-side
    ///   (and equity delivery `0.1%` both sides) remain unchanged; only F&O STT changed.
    /// No broker contract-note validation is claimed.
    #[serde(rename = "nse-cash-intraday-estimate-2026-12-v1")]
    NseCashIntradayEstimate2026V1,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct FeeBreakdown {
    pub compatibility: Money,
    pub brokerage: Money,
    pub exchange: Money,
    pub sebi: Money,
    pub stt: Money,
    pub stamp: Money,
    pub gst: Money,
}
impl FeeBreakdown {
    pub fn total(self) -> Option<Money> {
        [
            self.compatibility,
            self.brokerage,
            self.exchange,
            self.sebi,
            self.stt,
            self.stamp,
            self.gst,
        ]
        .into_iter()
        .try_fold(Money::ZERO, Money::checked_add)
    }
    fn delta(self, previous: Self) -> Option<Self> {
        let sub =
            |current: Money, prior: Money| current.checked_sub(prior).filter(|money| money.0 >= 0);
        Some(Self {
            compatibility: sub(self.compatibility, previous.compatibility)?,
            brokerage: sub(self.brokerage, previous.brokerage)?,
            exchange: sub(self.exchange, previous.exchange)?,
            sebi: sub(self.sebi, previous.sebi)?,
            stt: sub(self.stt, previous.stt)?,
            stamp: sub(self.stamp, previous.stamp)?,
            gst: sub(self.gst, previous.gst)?,
        })
    }
}

/// Authoritative order progress must be supplied from the OMS transaction;
/// this pure calculation has no account/order write authority.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct FeeProgress {
    pub executed_qty: Qty,
    pub turnover: Money,
}

impl FeePolicyVersion {
    /// Charge each component to the nearest paise, half up. The estimated
    /// brokerage cap is applied once to cumulative per-order turnover. GST is
    /// calculated on the unrounded taxable base; IPFT is included in the
    /// published exchange rate and is not added again. The original lab's
    /// round-once model remains a distinct compatibility oracle.
    pub fn cumulative_fee(self, side: Side, progress: FeeProgress) -> Option<FeeBreakdown> {
        if progress.executed_qty.0 < 0
            || progress.turnover.0 < progress.executed_qty.0
            || (progress.executed_qty.0 == 0 && progress.turnover.0 != 0)
        {
            return None;
        }
        if self == Self::LegacyShare20V1 {
            return Some(FeeBreakdown {
                compatibility: simulated_fee_for_qty(progress.executed_qty)?,
                ..Default::default()
            });
        }
        let turnover = i128::from(progress.turnover.0);
        let brokerage = (turnover * 10_000).min(2_000 * RATE_SCALE);
        let exchange = turnover * 307;
        let sebi = turnover * 10;
        let stt = if side == Side::Sell {
            turnover * 2500
        } else {
            0
        };
        let stamp = if side == Side::Buy { turnover * 300 } else { 0 };
        let gst = (brokerage + exchange) * 18;
        Some(FeeBreakdown {
            compatibility: Money::ZERO,
            brokerage: round_paise(brokerage, RATE_SCALE)?,
            exchange: round_paise(exchange, RATE_SCALE)?,
            sebi: round_paise(sebi, RATE_SCALE)?,
            stt: round_paise(stt, RATE_SCALE)?,
            stamp: round_paise(stamp, RATE_SCALE)?,
            gst: round_paise(gst, RATE_SCALE * 100)?,
        })
    }

    /// Pure split-fill preview. Only the incremental cumulative difference is
    /// charged; callers must commit both progress and finance effects atomically
    /// and independently deduplicate fill identity before this calculation.
    pub fn preview_fill(
        self,
        side: Side,
        prior: FeeProgress,
        price: Price,
        qty: Qty,
    ) -> Option<(FeeProgress, FeeBreakdown)> {
        if qty.0 <= 0 || price.0 <= 0 {
            return None;
        }
        let previous = self.cumulative_fee(side, prior)?;
        let next = FeeProgress {
            executed_qty: Qty(prior.executed_qty.0.checked_add(qty.0)?),
            turnover: prior
                .turnover
                .checked_add(price.checked_mul_qty_money(qty)?)?,
        };
        let incremental = self.cumulative_fee(side, next)?.delta(previous)?;
        incremental.total()?;
        Some((next, incremental))
    }

    /// Entire new buy order at its worst allowable price: reserve both
    /// consideration and the cumulative charge. Never subtract spread twice.
    pub fn buy_reservation(self, cap: Price, qty: Qty) -> Option<Money> {
        if qty.0 <= 0 {
            return None;
        }
        self.remaining_buy_reservation(FeeProgress::default(), cap, qty)
    }

    /// Remaining buy exposure at the order's limit after actual fills, allowing
    /// only the uncharged portion of the cumulative fee. Completed orders hold
    /// zero reserve. This requires all executed prices to be at or below `cap`.
    pub fn remaining_buy_reservation(
        self,
        progress: FeeProgress,
        cap: Price,
        remaining_qty: Qty,
    ) -> Option<Money> {
        if cap.0 <= 0 || remaining_qty.0 < 0 {
            return None;
        }
        let executed_at_cap = i128::from(cap.0) * i128::from(progress.executed_qty.0);
        if i128::from(progress.turnover.0) > executed_at_cap {
            return None;
        }
        let charged = self.cumulative_fee(Side::Buy, progress)?;
        let remaining_turnover = cap.checked_mul_qty_money(remaining_qty)?;
        let final_fee = self
            .cumulative_fee(
                Side::Buy,
                FeeProgress {
                    executed_qty: Qty(progress.executed_qty.0.checked_add(remaining_qty.0)?),
                    turnover: progress.turnover.checked_add(remaining_turnover)?,
                },
            )?;
        remaining_turnover.checked_add(final_fee.delta(charged)?.total()?)
    }
}

fn round_paise(numerator: i128, denominator: i128) -> Option<Money> {
    if numerator < 0 || denominator <= 0 {
        return None;
    }
    i64::try_from(numerator.checked_add(denominator / 2)? / denominator)
        .ok()
        .map(Money)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fees_for(
        policy: FeePolicyVersion,
        side: Side,
        price: Price,
        splits: &[i64],
    ) -> (FeeProgress, Money) {
        let mut progress = FeeProgress::default();
        let mut fees = Money::ZERO;
        for qty in splits {
            let (next, increment) = policy
                .preview_fill(side, progress, price, Qty(*qty))
                .unwrap();
            progress = next;
            fees = fees.checked_add(increment.total().unwrap()).unwrap();
        }
        (progress, fees)
    }

    #[test]
    fn legacy_split_compatibility_roundtrip_is_exact() {
        let policy = FeePolicyVersion::LegacyShare20V1;
        let (buy, buy_fee) = fees_for(policy, Side::Buy, Price(10_000), &[4, 6]);
        let (sell, sell_fee) = fees_for(policy, Side::Sell, Price(10_100), &[2, 8]);
        assert_eq!(
            policy.buy_reservation(Price(10_000), Qty(10)),
            Some(Money(100_200))
        );
        assert_eq!((buy_fee, sell_fee), (Money(200), Money(200)));
        let closing = Money(5_000_000)
            .checked_sub(buy.turnover)
            .unwrap()
            .checked_sub(buy_fee)
            .unwrap()
            .checked_add(sell.turnover)
            .unwrap()
            .checked_sub(sell_fee)
            .unwrap();
        assert_eq!(closing, Money(5_000_600));
    }

    #[test]
    fn remaining_buy_reservation_reuses_rounding_and_cap() {
        let policy = FeePolicyVersion::NseCashIntradayEstimate2026V1;
        for (limit, qty, fill_price, fill_qty, full, consumed, remaining) in [
            (501, 3, 499, 1, 1_505, 499, 1_004),
            (800_000, 4, 700_000, 2, 3_202_575, 1_401_746, 1_600_816),
        ] {
            let (progress, fee) = policy
                .preview_fill(Side::Buy, FeeProgress::default(), Price(fill_price), Qty(fill_qty))
                .unwrap();
            assert_eq!(policy.buy_reservation(Price(limit), Qty(qty)), Some(Money(full)));
            assert_eq!(progress.turnover.checked_add(fee.total().unwrap()), Some(Money(consumed)));
            assert_eq!(
                policy.remaining_buy_reservation(progress, Price(limit), Qty(qty - fill_qty)),
                Some(Money(remaining))
            );
            assert_eq!(
                policy.remaining_buy_reservation(progress, Price(limit), Qty(0)),
                Some(Money::ZERO)
            );
            assert!(consumed + remaining <= full);
        }
        let invalid = FeeProgress { executed_qty: Qty(1), turnover: Money(502) };
        assert_eq!(policy.remaining_buy_reservation(invalid, Price(501), Qty(1)), None);
    }

    #[test]
    fn estimated_components_and_partial_rounding_are_cumulative() {
        let policy = FeePolicyVersion::NseCashIntradayEstimate2026V1;
        let buy = policy
            .cumulative_fee(
                Side::Buy,
                FeeProgress {
                    executed_qty: Qty(100),
                    turnover: Money(1_000_000),
                },
            )
            .unwrap();
        assert_eq!(
            (
                buy.brokerage,
                buy.exchange,
                buy.sebi,
                buy.stt,
                buy.stamp,
                buy.gst
            ),
            (
                Money(1000),
                Money(31),
                Money(1),
                Money(0),
                Money(30),
                Money(186)
            )
        );
        assert_eq!(buy.total(), Some(Money(1248)));
        let sell = policy
            .cumulative_fee(
                Side::Sell,
                FeeProgress {
                    executed_qty: Qty(100),
                    turnover: Money(1_003_800),
                },
            )
            .unwrap();
        assert_eq!(
            (
                sell.brokerage,
                sell.exchange,
                sell.sebi,
                sell.stt,
                sell.stamp,
                sell.gst
            ),
            (
                Money(1004),
                Money(31),
                Money(1),
                Money(251),
                Money(0),
                Money(186)
            )
        );
        assert_eq!(sell.total(), Some(Money(1473)));
        assert_eq!(
            fees_for(policy, Side::Buy, Price(10_000), &[1, 39, 60]).1,
            Money(1248)
        );
        assert_eq!(
            fees_for(policy, Side::Sell, Price(10_038), &[25, 75]).1,
            Money(1473)
        );
        let capped = policy
            .cumulative_fee(
                Side::Buy,
                FeeProgress {
                    executed_qty: Qty(1000),
                    turnover: Money(10_000_000),
                },
            )
            .unwrap();
        assert_eq!(capped.brokerage, Money(2000));
    }

    #[test]
    fn fee_inputs_and_reservation_overflow_fail_closed() {
        let policy = FeePolicyVersion::NseCashIntradayEstimate2026V1;
        assert!(policy
            .preview_fill(Side::Buy, FeeProgress::default(), Price(0), Qty(1))
            .is_none());
        assert!(policy
            .preview_fill(Side::Buy, FeeProgress::default(), Price(1), Qty(0))
            .is_none());
        assert!(policy
            .preview_fill(
                Side::Sell,
                FeeProgress {
                    executed_qty: Qty(-1),
                    turnover: Money(0)
                },
                Price(1),
                Qty(1)
            )
            .is_none());
        assert!(policy.buy_reservation(Price(i64::MAX), Qty(2)).is_none());
    }

    #[test]
    fn brokerage_cap_boundary_and_split_partition_invariance() {
        let policy = FeePolicyVersion::NseCashIntradayEstimate2026V1;
        // Exact ₹20,000 turnover (2_000_000 paise) hits the ₹20 (2_000 paise) cap exactly
        // at 0.1% (10_000 / 10_000_000).
        let at_cap_base = policy
            .cumulative_fee(
                Side::Buy,
                FeeProgress {
                    executed_qty: Qty(200),
                    turnover: Money(2_000_000),
                },
            )
            .unwrap();
        assert_eq!(at_cap_base.brokerage, Money(2000));
        let above_cap = policy
            .cumulative_fee(
                Side::Buy,
                FeeProgress {
                    executed_qty: Qty(2_000),
                    turnover: Money(20_000_000),
                },
            )
            .unwrap();
        assert_eq!(above_cap.brokerage, Money(2000));
        // Arbitrary split-fill partitions of the same price/qty yield identical cumulative fees.
        let single = fees_for(policy, Side::Sell, Price(12_345), &[100]).1;
        for split in [&[1, 2, 3, 4, 90][..], &[33, 33, 34][..], &[50, 50][..]] {
            assert_eq!(fees_for(policy, Side::Sell, Price(12_345), split).1, single);
        }
    }
}
