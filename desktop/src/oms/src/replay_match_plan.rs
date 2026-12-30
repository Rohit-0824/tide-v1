//! Inactive planner for one normalized top-of-book level in a replay cohort.
//! Only the OMS settlement path may commit these proposals.

use super::{Order, OrderState, Price, Qty, Side};
use market_data::DepthLevel;
use simulator::calibration::CalibrationPolicy;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ProposedFill {
    pub(crate) order_id: u64,
    pub(crate) price: Price,
    pub(crate) cumulative_qty: Qty,
}

pub(crate) fn plan_level<'a>(
    orders: impl Iterator<Item = &'a Order>,
    symbol: &str,
    side: Side,
    level: DepthLevel,
) -> Vec<ProposedFill> {
    if level.price.0 <= 0 || level.qty.0 <= 0 {
        return Vec::new();
    }
    let mut eligible: Vec<_> = orders
        .filter(|order| {
            order.symbol == symbol
                && order.side == side
                && order.remaining_qty().0 > 0
                && matches!(order.state, OrderState::Accepted | OrderState::PartiallyFilled)
                && match side {
                    Side::Buy => order.price >= level.price,
                    Side::Sell => order.price <= level.price,
                }
        })
        .collect();
    eligible.sort_unstable_by(|left, right| {
        let price_priority = match side {
            Side::Buy => right.price.cmp(&left.price),
            Side::Sell => left.price.cmp(&right.price),
        };
        price_priority.then_with(|| left.order_id.cmp(&right.order_id))
    });
    let mut liquidity = level.qty.0;
    let mut fills = Vec::new();
    for order in eligible {
        if liquidity == 0 {
            break;
        }
        // The OMS supplies validated orders with 0 <= filled < qty and the
        // normalizer supplies the positive-price, positive-size level.
        let fill_qty = order.remaining_qty().0.min(liquidity);
        fills.push(ProposedFill {
            order_id: order.order_id,
            price: level.price,
            cumulative_qty: Qty(order.filled_qty.0 + fill_qty),
        });
        liquidity -= fill_qty;
    }
    fills
}

/// Zero-look-ahead causal admissibility: an order may only be planned when it
/// was admitted at or before the policy's `admitted_at_ns` cutoff.
fn order_is_causally_admissible(order: &Order, policy: &CalibrationPolicy) -> bool {
    order.created_at_ns <= policy.admitted_at_ns
}

/// Plans a level against causally admissible orders only. When `policy` is
/// `None`, behavior is identical to [`plan_level`]. When `Some`, orders
/// admitted strictly after `policy.admitted_at_ns` are excluded (zero
/// look-ahead), preserving deterministic limit/tick/liquidity semantics.
#[allow(dead_code)]
pub(crate) fn plan_level_with_policy<'a>(
    orders: impl Iterator<Item = &'a Order>,
    symbol: &str,
    side: Side,
    level: DepthLevel,
    policy: Option<&CalibrationPolicy>,
) -> Vec<ProposedFill> {
    let orders: Vec<&Order> = match policy {
        Some(policy) => orders
            .filter(|order| order_is_causally_admissible(order, policy))
            .collect(),
        None => orders.collect(),
    };
    plan_level(orders.into_iter(), symbol, side, level)
}

#[cfg(test)]
use simulator::calibration::QueueModel;

#[cfg(test)]
fn order(id: u64, side: Side, price: i64, qty: i64, filled: i64) -> Order {
    Order {
        order_id: id,
        idempotency_key: id.to_string(),
        symbol: "RELIANCE".into(),
        side,
        price: Price(price),
        qty: Qty(qty),
        filled_qty: Qty(filled),
        state: if filled == 0 { OrderState::Accepted } else { OrderState::PartiallyFilled },
        fee_policy: Default::default(),
        bound_fee_model: None,
        executed_turnover: Default::default(),
        reserved_capital: Default::default(),
        created_at_ns: 0,
        updated_at_ns: 0,
        reduce_only: false,
    }
}

#[test]
fn replay_match_plan_consumes_each_side_once_in_price_time_order() {
    let mut unresolved = order(1, Side::Buy, 120, 10, 0);
    unresolved.state = OrderState::Unknown;
    let orders = [
        order(9, Side::Buy, 105, 10, 0),
        order(4, Side::Buy, 105, 8, 0),
        order(6, Side::Buy, 110, 6, 2),
        unresolved,
        order(7, Side::Buy, 99, 10, 0),
        order(8, Side::Sell, 99, 10, 0),
        order(5, Side::Sell, 97, 4, 0),
    ];
    let ask = DepthLevel { price: Price(100), qty: Qty(13) };
    let expected = vec![
        ProposedFill { order_id: 6, price: Price(100), cumulative_qty: Qty(6) },
        ProposedFill { order_id: 4, price: Price(100), cumulative_qty: Qty(8) },
        ProposedFill { order_id: 9, price: Price(100), cumulative_qty: Qty(1) },
    ];
    assert_eq!(plan_level(orders.iter(), "RELIANCE", Side::Buy, ask), expected);
    assert_eq!(plan_level(orders.iter().rev(), "RELIANCE", Side::Buy, ask), expected);
    let bid = DepthLevel { price: Price(98), qty: Qty(2) };
    assert_eq!(
        plan_level(orders.iter(), "RELIANCE", Side::Sell, bid),
        vec![ProposedFill { order_id: 5, price: Price(98), cumulative_qty: Qty(2) }]
    );
    assert!(plan_level(orders.iter(), "TCS", Side::Buy, ask).is_empty());
}

#[test]
fn plan_level_with_policy_excludes_orders_admitted_after_cutoff() {
    let policy = CalibrationPolicy {
        admitted_at_ns: 1_000,
        adv_qty: Qty(1_000_000),
        sigma_daily_bps: 20,
        queue_model: QueueModel::ProbQueueLinear,
    };
    let mut early = order(1, Side::Buy, 105, 10, 0);
    early.created_at_ns = 500;
    let mut late = order(2, Side::Buy, 105, 10, 0);
    late.created_at_ns = 2_000;
    let orders = [early, late];
    let ask = DepthLevel { price: Price(100), qty: Qty(13) };
    let fills = plan_level_with_policy(orders.iter(), "RELIANCE", Side::Buy, ask, Some(&policy));
    assert_eq!(fills.len(), 1);
    assert_eq!(fills[0].order_id, 1);
}

#[test]
fn plan_level_with_policy_admits_order_at_exact_cutoff() {
    let policy = CalibrationPolicy {
        admitted_at_ns: 1_000,
        adv_qty: Qty(1_000_000),
        sigma_daily_bps: 20,
        queue_model: QueueModel::RiskAdverse,
    };
    let mut on_time = order(3, Side::Buy, 105, 10, 0);
    on_time.created_at_ns = 1_000;
    let orders = [on_time];
    let ask = DepthLevel { price: Price(100), qty: Qty(13) };
    let fills = plan_level_with_policy(orders.iter(), "RELIANCE", Side::Buy, ask, Some(&policy));
    assert_eq!(fills.len(), 1);
    assert_eq!(fills[0].order_id, 3);
}

#[test]
fn plan_level_with_policy_none_matches_plan_level() {
    let policy = CalibrationPolicy {
        admitted_at_ns: 0,
        adv_qty: Qty(0),
        sigma_daily_bps: 0,
        queue_model: QueueModel::NoneAggressiveOnly,
    };
    let orders = [order(1, Side::Buy, 105, 10, 0), order(2, Side::Buy, 105, 8, 0)];
    let ask = DepthLevel { price: Price(100), qty: Qty(13) };
    assert_eq!(
        plan_level_with_policy(orders.iter(), "RELIANCE", Side::Buy, ask, None),
        plan_level(orders.iter(), "RELIANCE", Side::Buy, ask)
    );
    assert_eq!(
        plan_level_with_policy(orders.iter(), "RELIANCE", Side::Buy, ask, Some(&policy)),
        plan_level(orders.iter(), "RELIANCE", Side::Buy, ask)
    );
}
