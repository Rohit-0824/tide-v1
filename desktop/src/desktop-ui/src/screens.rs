#![forbid(unsafe_code)]

use crate::components::{
    account_summary, activity_feed, empty_state, financial_value, risk_summary, status_indicator,
    AccountSummaryData, ActivityItem, RiskSummaryData, StatusKind,
};
use crate::evaluation::{
    DatasetChoice, EvaluationRequest, EvaluationResult, EvaluationStatus, LabPolicyChoice,
};
use crate::format::{format_money_inr, format_pnl_inr, format_price_inr, format_qty};
use crate::ohlc_chart::{OhlcSeries, render_ohlc_chart};
use crate::theme::DesignTokens;
use core_types::{Money, Price};
use eframe::egui::{self, RichText};
use hft_app::{
    AccountSnapshot, BookAnalyticsSnapshot, DataFreshness, FinancialHistory,
    FinancialHistoryEntry, GenerationSnapshot, OfflineFeedDemoResult, RiskStateView,
};

/// Render Home. Returns `true` only when the user clicked the enabled
/// offline-feed-demo button. The button is disabled while a demo request
/// is pending or an emergency lock is engaged (the backend also rejects
/// the demo under emergency lock). Never submits from the refresh loop.
pub fn render_home(
    ui: &mut egui::Ui,
    tokens: &DesignTokens,
    snap: &AccountSnapshot,
    risk: Option<&RiskStateView>,
    market: Option<&GenerationSnapshot>,
    ohlc: Option<&OhlcSeries>,
    demo: Option<&OfflineFeedDemoResult>,
    demo_pending: bool,
    activity: &[ActivityItem],
) -> bool {
    ui.heading(RichText::new("Trading Desk").color(tokens.on_surface));
    ui.add_space(8.0);
    let mut acc = AccountSummaryData::default();
    acc.account_value = snap.account_equity;
    acc.available_funds = snap.available_funds;
    acc.cash_balance = snap.cash_balance;
    acc.net_pnl = snap.net_pnl;
    let risk_status_label = risk
        .map(|r| r.risk_status.clone())
        .unwrap_or_else(|| snap.risk_status.clone());
    let risk_data = RiskSummaryData {
        // Only a healthy, unlocked account gets the OK indicator; any
        // blocked/unknown status is shown as an error, never green.
        status: if snap.emergency_lock || risk_status_label != "healthy" {
            StatusKind::Error
        } else {
            StatusKind::Ok
        },
        status_label: risk_status_label,
        max_daily_loss: risk.map(|r| r.max_daily_loss),
        max_position_exposure: risk.map(|r| r.max_position_exposure),
        available_funds: risk.and_then(|r| r.available_funds).or(snap.available_funds),
    };
    // Approved design contract: stack panels below 790 px, otherwise use two
    // equal columns so neither summary can be squeezed to zero width.
    if ui.available_width() < 790.0 {
        account_summary(ui, tokens, &acc);
        ui.add_space(8.0);
        risk_summary(ui, tokens, &risk_data);
    } else {
        ui.columns(2, |cols| {
            account_summary(&mut cols[0], tokens, &acc);
            risk_summary(&mut cols[1], tokens, &risk_data);
        });
    }
    financial_value(ui, tokens, "Reserved funds", snap.reserved_funds);
    ui.add_space(8.0);
    ui.horizontal_wrapped(|ui| {
        status_indicator(ui, tokens, StatusKind::Info, &format!("Session: {:?}", snap.session_state));
        status_indicator(ui, tokens, StatusKind::Info, &format!("Storage: {:?}", snap.storage_health));
        let feed_label = if snap.feed_status.is_empty() {
            "Unavailable"
        } else {
            snap.feed_status.as_str()
        };
        status_indicator(ui, tokens, StatusKind::Info, &format!("Feed: {feed_label}"));
    });
    ui.add_space(8.0);
    render_market_visual(ui, tokens, market, ohlc);
    render_market_status(ui, tokens, market);
    ui.add_space(8.0);
    render_offline_feed_demo(ui, tokens, demo);
    let demo_disabled = demo_pending || snap.emergency_lock;
    let clicked = ui
        .add_enabled(!demo_disabled, egui::Button::new("Run offline feed demo"))
        .clicked();
    if snap.emergency_lock {
        ui.label(
            RichText::new("Offline feed demo: Unavailable while emergency lock is engaged")
                .color(tokens.on_surface_variant),
        );
    } else if demo_pending {
        ui.label(
            RichText::new("Offline feed demo: running...")
                .color(tokens.on_surface_variant),
        );
    }
    ui.add_space(8.0);
    activity_feed(ui, tokens, activity);
    clicked && !demo_disabled
}

/// Freshness badge used by both market status and market depth.
fn freshness_badge(ui: &mut egui::Ui, tokens: &DesignTokens, freshness: hft_app::DataFreshness) {
    let (kind, label) = match freshness {
        hft_app::DataFreshness::Fresh => (StatusKind::Ok, "Fresh"),
        hft_app::DataFreshness::Stale => (StatusKind::Warning, "Stale"),
        hft_app::DataFreshness::Unknown => (StatusKind::Unknown, "Unknown"),
    };
    status_indicator(ui, tokens, kind, label);
}

/// Actual market status as provided by the control service's immutable
/// generation snapshot (W16). Every value is rendered verbatim from
/// the bundle; nothing is computed, extrapolated, or inferred here.
/// `None` (no bundle loaded) and incomplete coverage are shown as
/// unavailable/unknown, never as zero or as fresh.
pub fn render_market_status(ui: &mut egui::Ui, tokens: &DesignTokens, market: Option<&GenerationSnapshot>) {
    ui.label(RichText::new("Market data (offline snapshot evidence)").color(tokens.on_surface));
    ui.add_space(4.0);
    match market {
        None => {
            status_indicator(
                ui,
                tokens,
                StatusKind::Error,
                "Market status: Unavailable (no generation snapshot loaded)",
            );
        }
        Some(bundle) => {
            ui.horizontal(|ui| {
                status_indicator(ui, tokens, StatusKind::Info, &format!("Classification: {}", bundle.trading_classification));
                ui.add_space(12.0);
                freshness_badge(ui, tokens, bundle.data_freshness);
                ui.label(
                    RichText::new(format!("Data freshness: {:?}", bundle.data_freshness))
                        .color(tokens.on_surface_variant),
                );
                ui.add_space(12.0);
                ui.label(
                    RichText::new(format!("Valuation coverage complete: {}", bundle.complete))
                        .color(tokens.on_surface_variant),
                );
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("Generation: {}", bundle.generation)).monospace().color(tokens.on_surface));
                ui.add_space(8.0);
                ui.label(RichText::new(format!("Market gen: {}", bundle.market_generation)).monospace().color(tokens.on_surface));
                ui.add_space(8.0);
                ui.label(RichText::new(format!("Generated: {} ms", bundle.generated_at_ms)).monospace().color(tokens.on_surface_variant));
            });
            match bundle.freshness_deadline_ms {
                Some(deadline_ms) => {
                    ui.label(RichText::new(format!("Freshness deadline: {} ms", deadline_ms)).color(tokens.on_surface_variant));
                }
                None => {
                    ui.label(RichText::new("Freshness deadline: not provided (no bound mark)").color(tokens.on_surface_variant));
                }
            }
            ui.add_space(4.0);
            ui.label(RichText::new(format!("Bound market streams: {}", bundle.mark_bindings.len())).color(tokens.on_surface));
            for (stream_id, instrument_id) in &bundle.mark_bindings {
                let demo_note = if stream_id.as_str() == hft_app::DEMO_MARKET_STREAM_ID {
                    " [explicit demo stream]"
                } else {
                    ""
                };
                ui.label(RichText::new(format!("{} -> {}{}", stream_id, instrument_id, demo_note)).color(tokens.on_surface_variant));
            }
            if bundle.position_valuations.is_empty() {
                ui.label(RichText::new("Position valuations: none provided").color(tokens.on_surface_variant));
            } else {
                ui.label(RichText::new("Position valuations:").color(tokens.on_surface));
                for valuation in &bundle.position_valuations {
                    ui.label(
                        RichText::new(format!(
                            "{} qty={} cost_basis={} state={:?}",
                            valuation.instrument_id,
                            valuation.quantity.0,
                            format_money_inr(valuation.cost_basis),
                            valuation.state
                        ))
                        .color(tokens.on_surface),
                    );
                }
            }
            match &bundle.book_analytics {
                Some(analytics) => {
                    ui.label(RichText::new("Book analytics (from generation snapshot):").color(tokens.on_surface));
                    render_book_analytics(ui, tokens, analytics);
                }
                None => {
                    ui.label(
                        RichText::new("Book analytics (order book, spread, depth, volatility): Unavailable - no book analytics in this snapshot; no values are inferred.")
                            .color(tokens.on_surface_variant),
                    );
                }
            }
            ui.label(
                RichText::new("Live feed: Unavailable - no live feed is attached in this session.")
                    .color(tokens.on_surface_variant),
            );
        }
    }
}

/// Bounded visual summary of the current market snapshot. It draws only
/// values the backend provided: no candles, price path or best bid/ask are
/// invented when the contract does not carry them.
pub fn render_market_visual(
    ui: &mut egui::Ui,
    tokens: &DesignTokens,
    market: Option<&GenerationSnapshot>,
    ohlc: Option<&OhlcSeries>,
) {
    ui.add_space(4.0);
    ui.label(
        RichText::new("Market view (bounded)")
            .strong()
            .color(tokens.on_surface),
    );
    let Some(m) = market else {
        ui.label(
            RichText::new("Unavailable - no market snapshot is loaded.")
                .color(tokens.on_surface_variant),
        );
        return;
    };
    let Some(a) = m.book_analytics.as_ref() else {
        ui.label(
            RichText::new("Unavailable - this snapshot carries no order-book analytics.")
                .color(tokens.on_surface_variant),
        );
        ui.label(
            RichText::new("Candlestick chart: Unavailable - no OHLC history contract.")
                .color(tokens.on_surface_variant),
        );
        return;
    };
    // Independent bid and ask availability: each side is shown as its own
    // state — provided, unavailable, or missing — never as an implied zero.
    ui.horizontal(|ui| {
        match a.best_bid_paise {
            Some(bid) => {
                ui.label(RichText::new(format!("Best bid: {}", format_price_inr(Price(bid)))).color(tokens.on_surface));
            }
            None => {
                ui.label(RichText::new("Best bid: Unavailable").color(tokens.on_surface_variant));
            }
        }
        ui.add_space(16.0);
        match a.best_ask_paise {
            Some(ask) => {
                ui.label(RichText::new(format!("Best ask: {}", format_price_inr(Price(ask)))).color(tokens.on_surface));
            }
            None => {
                ui.label(RichText::new("Best ask: Unavailable").color(tokens.on_surface_variant));
            }
        }
    });
    match a.mid_price_paise {
        Some(mid) => ui.label(format!("Mid price: {}", format_price_inr(Price(mid)))),
        None => ui.label("Mid price: Unavailable"),
    };
    match a.spread_paise {
        Some(spread) => ui.label(format!("Spread: {}", format_price_inr(Price(spread)))),
        None => ui.label("Spread: Unavailable"),
    };
    // Measured depth presentation: bid and ask depth as separate quantities
    // with level counts. Unavailable (None) is kept distinct from empty (Some(0)).
    ui.horizontal(|ui| {
        match (a.bid_depth_qty, a.bid_depth_levels) {
            (Some(qty), levels) if levels > 0 && qty > 0 => {
                ui.label(RichText::new(format!("Bid depth: {} shares / {} level(s)", qty, levels)).color(tokens.on_surface));
            }
            (Some(0), _) | (Some(_), 0) => {
                ui.label(RichText::new("Bid depth: 0 shares (empty)").color(tokens.on_surface_variant));
            }
            _ => {
                ui.label(RichText::new("Bid depth: Unavailable").color(tokens.on_surface_variant));
            }
        }
        ui.add_space(16.0);
        match (a.ask_depth_qty, a.ask_depth_levels) {
            (Some(qty), levels) if levels > 0 && qty > 0 => {
                ui.label(RichText::new(format!("Ask depth: {} shares / {} level(s)", qty, levels)).color(tokens.on_surface));
            }
            (Some(0), _) | (Some(_), 0) => {
                ui.label(RichText::new("Ask depth: 0 shares (empty)").color(tokens.on_surface_variant));
            }
            _ => {
                ui.label(RichText::new("Ask depth: Unavailable").color(tokens.on_surface_variant));
            }
        }
    });
    ui.label(
        RichText::new(format!(
            "Source: {}   Freshness: {:?}   Update rate: {}",
            a.source_class
                .map(|s| format!("{s:?}"))
                .unwrap_or_else(|| "Unavailable".to_string()),
            m.data_freshness,
            a.update_rate
                .map(|r| r.to_string())
                .unwrap_or_else(|| "Unavailable".to_string())
        ))
        .color(tokens.on_surface_variant),
    );
    if !m.mark_bindings.is_empty() {
        ui.label(
            RichText::new(format!(
                "Bound instruments: {}",
                m.mark_bindings
                    .iter()
                    .map(|(_, instrument)| instrument.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
            .color(tokens.on_surface_variant),
        );
    }
    match ohlc.filter(|s| !s.is_empty()) {
        Some(series) => {
            ui.label(
                RichText::new(format!(
                    "Candlestick chart: {} observed bar(s) ({})",
                    series.len(),
                    series.symbol
                ))
                .color(tokens.on_surface_variant),
            );
            render_ohlc_chart(ui, tokens, series, 300);
        }
        None => {
            ui.label(
                RichText::new(
                    "Candlestick chart: Unavailable - no observed trade OHLC bars; no candles are fabricated.",
                )
                .color(tokens.on_surface_variant),
            );
            let empty_series = OhlcSeries::new("UNBOUND".to_string());
            render_ohlc_chart(ui, tokens, &empty_series, 300);
        }
    }
}

/// Dedicated market depth screen (V05): separates observed liquidity from
/// modeled liquidity. Only shows measured levels; a bar dataset has no
/// visible queue. Every field is rendered verbatim from the snapshot;
/// nothing is synthesized or extrapolated.
pub fn render_market_depth(
    ui: &mut egui::Ui,
    tokens: &DesignTokens,
    market: Option<&GenerationSnapshot>,
) {
    ui.heading(RichText::new("Market depth (observed)").color(tokens.on_surface));
    ui.add_space(8.0);
    let Some(m) = market else {
        empty_state(
            ui,
            tokens,
            "Market depth unavailable",
            "No generation snapshot is loaded; depth cannot be observed.",
        );
        return;
    };
    let Some(a) = m.book_analytics.as_ref() else {
        empty_state(
            ui,
            tokens,
            "No order-book analytics",
            "This snapshot carries no order-book analytics; a bar dataset has no visible queue.",
        );
        return;
    };
    // Book fidelity: derived directly from typed SourceClass and measured
    // depth quantities, never from Debug formatting or an assumed default.
    let has_depth = a.bid_depth_qty.is_some() || a.ask_depth_qty.is_some();
    let (fidelity_kind, fidelity_label) = match a.source_class {
        Some(hft_app::SourceClass::Synthetic) if has_depth => {
            (StatusKind::Ok, "Book fidelity: Observed depth (synthetic source)")
        }
        Some(hft_app::SourceClass::HistoricalLocal) if has_depth => {
            (StatusKind::Ok, "Book fidelity: Observed depth (historical local source)")
        }
        Some(hft_app::SourceClass::Synthetic) => {
            (StatusKind::Warning, "Book fidelity: Depth not observed (synthetic, bar-only or empty)")
        }
        Some(hft_app::SourceClass::HistoricalLocal) => {
            (StatusKind::Warning, "Book fidelity: Depth not observed (historical local, bar-only or empty)")
        }
        Some(hft_app::SourceClass::UnknownSource) | None => {
            (StatusKind::Unknown, "Book fidelity: Unknown source")
        }
    };
    status_indicator(ui, tokens, fidelity_kind, fidelity_label);
    ui.add_space(8.0);
    ui.label(RichText::new(format!("Book sequence: {}", a.sequence.map_or_else(|| "Unavailable".to_string(), |s| s.to_string()))).color(tokens.on_surface));
    ui.add_space(8.0);
    ui.label(RichText::new("Bid levels").strong().color(tokens.on_surface));
    match (a.bid_depth_qty, a.bid_depth_levels) {
        (Some(0), _) => {
            ui.label(RichText::new("0 shares (empty)").color(tokens.on_surface_variant));
        }
        (Some(qty), levels) => {
            ui.label(RichText::new(format!("{} shares across {} level(s)", qty, levels)).color(tokens.on_surface));
        }
        (None, _) => {
            ui.label(RichText::new("Unavailable").color(tokens.on_surface_variant));
        }
    }
    ui.add_space(8.0);
    ui.label(RichText::new("Ask levels").strong().color(tokens.on_surface));
    match (a.ask_depth_qty, a.ask_depth_levels) {
        (Some(0), _) => {
            ui.label(RichText::new("0 shares (empty)").color(tokens.on_surface_variant));
        }
        (Some(qty), levels) => {
            ui.label(RichText::new(format!("{} shares across {} level(s)", qty, levels)).color(tokens.on_surface));
        }
        (None, _) => {
            ui.label(RichText::new("Unavailable").color(tokens.on_surface_variant));
        }
    }
    ui.add_space(8.0);
    ui.label(RichText::new("Best bid price").strong().color(tokens.on_surface));
    match a.best_bid_paise {
        Some(p) => ui.label(RichText::new(format_price_inr(Price(p))).color(tokens.on_surface)),
        None => ui.label(RichText::new("Price unknown").color(tokens.on_surface_variant)),
    };
    ui.label(RichText::new("Best ask price").strong().color(tokens.on_surface));
    match a.best_ask_paise {
        Some(p) => ui.label(RichText::new(format_price_inr(Price(p))).color(tokens.on_surface)),
        None => ui.label(RichText::new("Price unknown").color(tokens.on_surface_variant)),
    };
    ui.add_space(8.0);
    ui.label(RichText::new(format!("Book generation: {}", m.market_generation)).color(tokens.on_surface_variant));
    ui.label(RichText::new(format!("Freshness: {:?}", m.data_freshness)).color(tokens.on_surface_variant));
    ui.add_space(8.0);
    let continuity = match (a.sequence, m.data_freshness) {
        (Some(seq), DataFreshness::Fresh) => {
            format!("Depth continuity: sequence {seq} on fresh generation {}", m.market_generation)
        }
        (Some(seq), DataFreshness::Stale) => {
            format!("Depth continuity: sequence {seq} is stale (generation {})", m.market_generation)
        }
        (Some(seq), DataFreshness::Unknown) => {
            format!("Depth continuity: sequence {seq} freshness unknown (generation {})", m.market_generation)
        }
        (None, _) => "Depth continuity: Unavailable (no book sequence reported)".to_string(),
    };
    ui.label(RichText::new(continuity).color(tokens.on_surface_variant));
    ui.add_space(8.0);
    ui.label(
        RichText::new("Only measured levels are shown. No queue depth, trade size, or fill likelihood is computed from a candle. No level is synthesized.")
            .size(crate::theme::TYPE_BODY_SM)
            .color(tokens.on_surface_variant),
    );
}

pub fn render_book_analytics(
    ui: &mut egui::Ui,
    tokens: &DesignTokens,
    a: &BookAnalyticsSnapshot,
) {
    fn opt_price(ui: &mut egui::Ui, tokens: &DesignTokens, label: &str, v: Option<i64>) {
        match v {
            Some(v) => ui.label(
                RichText::new(format!(
                    "{}: {} paise ({})",
                    label,
                    v,
                    format_price_inr(Price(v))
                ))
                .color(tokens.on_surface),
            ),
            None => ui.label(
                RichText::new(format!("{}: Unavailable", label))
                    .color(tokens.on_surface_variant),
            ),
        };
    }
    fn opt_bps(ui: &mut egui::Ui, tokens: &DesignTokens, label: &str, v: Option<i64>) {
        match v {
            Some(v) => ui.label(
                RichText::new(format!("{}: {} bps", label, v)).color(tokens.on_surface),
            ),
            None => ui.label(
                RichText::new(format!("{}: Unavailable", label))
                    .color(tokens.on_surface_variant),
            ),
        };
    }
    if let Some(source) = a.source_class {
        ui.label(RichText::new(format!("Source: {source:?}")).color(tokens.on_surface));
    }
    if let Some(sequence) = a.sequence {
        ui.label(RichText::new(format!("Sequence: {sequence}")).color(tokens.on_surface));
    }
    opt_price(ui, tokens, "Best bid price", a.best_bid_paise);
    opt_price(ui, tokens, "Best ask price", a.best_ask_paise);
    opt_price(ui, tokens, "Mid price", a.mid_price_paise);
    opt_price(ui, tokens, "Spread", a.spread_paise);
    opt_bps(ui, tokens, "Spread (bps)", a.spread_bps);
    match a.bid_depth_qty {
        Some(qty) => ui.label(
            RichText::new(format!(
                "Bid depth: {} shares across {} level(s)",
                qty, a.bid_depth_levels
            ))
            .color(tokens.on_surface),
        ),
        None => ui.label(
            RichText::new("Bid depth: Unavailable").color(tokens.on_surface_variant),
        ),
    };
    match a.ask_depth_qty {
        Some(qty) => ui.label(
            RichText::new(format!(
                "Ask depth: {} shares across {} level(s)",
                qty, a.ask_depth_levels
            ))
            .color(tokens.on_surface),
        ),
        None => ui.label(
            RichText::new("Ask depth: Unavailable").color(tokens.on_surface_variant),
        ),
    };
    opt_bps(ui, tokens, "Imbalance ratio", a.imbalance_ratio_bps);
    opt_bps(ui, tokens, "Volatility (RMS return)", a.volatility_rms_bps);
    match a.update_rate {
        Some(v) => ui.label(
            RichText::new(format!(
                "Update rate (average events per window): {}",
                v
            ))
            .color(tokens.on_surface),
        ),
        None => ui.label(
            RichText::new("Update rate (average events per window): Unavailable")
                .color(tokens.on_surface_variant),
        ),
    };
}

/// Render the explicit offline feed demo result, verbatim from
/// `OfflineFeedDemoResult`. Absence is stated, never fabricated.
pub fn render_offline_feed_demo(
    ui: &mut egui::Ui,
    tokens: &DesignTokens,
    demo: Option<&OfflineFeedDemoResult>,
) {
    ui.label(
        RichText::new("Offline feed demo (bounded, simulation only)")
            .color(tokens.on_surface),
    );
    match demo {
        None => {
            ui.label(RichText::new("Offline feed demo: not run yet").color(tokens.on_surface_variant));
        }
        Some(r) => {
            ui.label(
                RichText::new(format!("Classification: {}", r.classification))
                    .color(tokens.on_surface),
            );
            ui.label(
                RichText::new(format!("Schema: {}", r.schema_version))
                    .color(tokens.on_surface),
            );
            ui.label(
                RichText::new(format!("Stream: {}", r.stream_id)).color(tokens.on_surface),
            );
            ui.label(
                RichText::new(format!("Instrument: {}", r.instrument_id))
                    .color(tokens.on_surface),
            );
            ui.label(
                RichText::new(format!("Applied events: {}", r.applied_events))
                    .color(tokens.on_surface),
            );
            ui.label(
                RichText::new("Book analytics (offline feed demo):")
                    .color(tokens.on_surface),
            );
            render_book_analytics(ui, tokens, &r.book_analytics);
        }
    };
}

/// Fixed row heights (content height, excluding `item_spacing.y`) and column
/// widths for the virtualised tables in this module. `ScrollArea::show_rows`
/// needs a constant row pitch so it can compute the visible row window without
/// laying out the full history every frame.
const RETURN_HISTORY_ROW_HEIGHT: f32 = 22.0;
const AUDIT_TRAIL_ROW_HEIGHT: f32 = 22.0;
const ORDERS_ROW_HEIGHT: f32 = 36.0;
const ORDERS_COLUMN_LABELS: [&str; 8] = [
    "ID",
    "Instrument",
    "Side",
    "Qty",
    "Filled",
    "Remaining",
    "Price",
    "Status",
];
const ORDERS_COLUMN_WIDTHS: [f32; 8] = [88.0, 128.0, 72.0, 84.0, 84.0, 108.0, 128.0, 128.0];

/// Total width of a fixed-width table row, including the `item_spacing.x`
/// gaps between columns.
fn fixed_table_width(column_widths: &[f32], gap: f32) -> f32 {
    column_widths.iter().sum::<f32>() + gap * column_widths.len().saturating_sub(1) as f32
}

/// Render one fixed-height row of a virtualised table. The row occupies
/// exactly `size` so `ScrollArea::show_rows` sees the row pitch it computed
/// and only the visible window is laid out.
fn table_row(
    ui: &mut egui::Ui,
    size: egui::Vec2,
    id_salt: impl egui::AsIdSalt,
    striped: bool,
    add: impl FnOnce(&mut egui::Ui),
) {
    let row_rect = egui::Rect::from_min_size(ui.cursor().min, size);
    if striped {
        ui.painter()
            .rect_filled(row_rect, 2.0, ui.visuals().faint_bg_color);
    }
    ui.scope_builder(
        egui::UiBuilder::new()
            .id_salt(id_salt)
            .max_rect(row_rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
        add,
    );
}

/// Draw one cell inside an exact-width column rectangle so every row keeps the
/// same fixed column layout as the pinned header row.
fn table_cell(
    ui: &mut egui::Ui,
    size: egui::Vec2,
    id_salt: impl egui::AsIdSalt,
    add: impl FnOnce(&mut egui::Ui),
) {
    let (_, cell_rect) = ui.allocate_space(size);
    let mut cell_ui = ui.new_child(
        egui::UiBuilder::new()
            .id_salt(id_salt)
            .max_rect(cell_rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    add(&mut cell_ui);
}

pub fn render_returns(
    ui: &mut egui::Ui,
    tokens: &DesignTokens,
    snapshot: &AccountSnapshot,
    history: Option<&FinancialHistory>,
) {
    ui.heading(RichText::new("Reports").color(tokens.on_surface));
    ui.add_space(8.0);
    for (label, amount, signed) in [
        ("Cash balance", snapshot.cash_balance, false),
        ("Reserved funds", snapshot.reserved_funds, false),
        ("Available funds", snapshot.available_funds, false),
        ("Gross P&L (hypothetical)", snapshot.gross_pnl, true),
        ("Realized P&L (hypothetical)", snapshot.realized_pnl, true),
        ("Unrealized P&L (hypothetical)", snapshot.unrealized_pnl, true),
        ("Fees", snapshot.fees, false),
        ("Net P&L (hypothetical)", snapshot.net_pnl, true),
    ] {
        let value = match amount {
            Some(v) if signed => format_pnl_inr(v),
            Some(v) => format_money_inr(v),
            None => "Unavailable".to_string(),
        };
        ui.label(RichText::new(format!("{label}: {value}")).color(tokens.on_surface));
    }
    ui.add_space(8.0);
    render_pnl_waterfall(ui, tokens, snapshot, history);
    let Some(hist) = history else {
        ui.label("Loading financial history…");
        return;
    };
    if hist.entries.is_empty() {
        empty_state(ui, tokens, "No history yet", "Run a simulation to populate ledger entries.");
        return;
    }
    ui.label(RichText::new(format!("Total orders: {}", hist.total_order_count)).color(tokens.on_surface));
    ui.add_space(8.0);
    // Pinned header stays outside the vertical scroll area; the body renders
    // only the visible row window through `show_rows`.
    ui.label(
        RichText::new("Order | Instrument | Side | Qty | Filled | State")
            .strong()
            .color(tokens.on_surface),
    );
    egui::ScrollArea::vertical()
        .id_salt("returns_history_scroll")
        .show_rows(
            ui,
            RETURN_HISTORY_ROW_HEIGHT,
            hist.entries.len(),
            |ui, row_range| {
                let row_width = ui.available_width();
                for row in row_range {
                    let e = &hist.entries[row];
                    table_row(
                        ui,
                        egui::vec2(row_width, RETURN_HISTORY_ROW_HEIGHT),
                        ("returns_history_row", row),
                        false,
                        |row_ui| {
                            table_cell(
                                row_ui,
                                egui::vec2(row_width, RETURN_HISTORY_ROW_HEIGHT),
                                ("returns_history_cell", row),
                                |cell_ui| {
                                    cell_ui.add(
                                        egui::Label::new(
                                            RichText::new(format!(
                                                "{} {} {} qty={} filled={} state={}",
                                                e.order_id,
                                                e.symbol,
                                                e.side,
                                                e.qty.0,
                                                e.filled_qty.0,
                                                e.state
                                            ))
                                            .color(tokens.on_surface),
                                        )
                                        .extend(),
                                    );
                                },
                            );
                        },
                    );
                }
            },
        );
    if !hist.positions.is_empty() {
        ui.add_space(8.0);
        ui.label(RichText::new("Positions").strong().color(tokens.on_surface));
        for p in &hist.positions {
            ui.label(
                RichText::new(format!(
                    "{} confirmed={} reserved={} available={} avg={} cost={}",
                    p.instrument_id,
                    format_qty(p.quantity),
                    format_qty(p.reserved_qty),
                    format_qty(p.available_qty),
                    format_price_inr(p.avg_price),
                    format_money_inr(p.cost_basis)
                ))
                .color(tokens.on_surface),
            );
        }
    }
}

/// Authoritative P&L waterfall table (`V6-26` / `PT-15`): Starting Capital ->
/// Gross P&L (hypothetical) -> Realized P&L -> Unrealized P&L -> Cumulative Fees -> Net P&L.
/// Uses the current authoritative `AccountSnapshot` exclusively; missing values
/// remain explicitly `Unavailable` (never inferred from stale history or zero).
pub fn render_pnl_waterfall(
    ui: &mut egui::Ui,
    tokens: &DesignTokens,
    snapshot: &AccountSnapshot,
    _history: Option<&FinancialHistory>,
) {
    ui.label(RichText::new("P&L Waterfall (authoritative)").strong().color(tokens.on_surface));
    let rows: [(&str, Option<Money>, bool); 6] = [
        ("Starting Capital", snapshot.starting_capital, false),
        ("Gross P&L (hypothetical)", snapshot.gross_pnl, true),
        ("Realized P&L (hypothetical)", snapshot.realized_pnl, true),
        ("Unrealized P&L (hypothetical)", snapshot.unrealized_pnl, true),
        ("Cumulative Fees", snapshot.fees, false),
        ("Net P&L (hypothetical)", snapshot.net_pnl, true),
    ];
    egui::Grid::new("pnl_waterfall_table")
        .striped(true)
        .num_columns(2)
        .show(ui, |ui| {
            ui.label(RichText::new("Component").strong().color(tokens.on_surface));
            ui.label(RichText::new("Amount (INR)").strong().color(tokens.on_surface));
            ui.end_row();
            for (label, value, signed) in rows {
                ui.label(RichText::new(label).color(tokens.on_surface));
                let formatted = match value {
                    Some(v) if signed => format_pnl_inr(v),
                    Some(v) => format_money_inr(v),
                    None => "Unavailable".to_string(),
                };
                ui.label(
                    RichText::new(formatted)
                        .monospace()
                        .color(if value.is_some() {
                            tokens.on_surface
                        } else {
                            tokens.on_surface_variant
                        }),
                );
                ui.end_row();
            }
        });
    ui.add_space(8.0);
}

/// Filter over authoritative order states. `Unknown` is deliberately its own
/// bucket: an unresolved order is never presented as active or completed.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum OrderFilter {
    All,
    Active,
    Completed,
    Canceled,
    Rejected,
    Unresolved,
}

impl OrderFilter {
    pub const ALL: [OrderFilter; 6] = [
        OrderFilter::All,
        OrderFilter::Active,
        OrderFilter::Completed,
        OrderFilter::Canceled,
        OrderFilter::Rejected,
        OrderFilter::Unresolved,
    ];

    pub fn label(self) -> &'static str {
        match self {
            OrderFilter::All => "All",
            OrderFilter::Active => "Active",
            OrderFilter::Completed => "Completed",
            OrderFilter::Canceled => "Canceled",
            OrderFilter::Rejected => "Rejected",
            OrderFilter::Unresolved => "Unresolved",
        }
    }

    fn matches(self, state: &str) -> bool {
        match self {
            OrderFilter::All => true,
            OrderFilter::Active => matches!(state, "Accepted" | "PartiallyFilled"),
            OrderFilter::Completed => state == "Filled",
            OrderFilter::Canceled => matches!(state, "Canceled" | "Expired"),
            OrderFilter::Rejected => state == "Rejected",
            OrderFilter::Unresolved => state == "Unknown",
        }
    }
}

fn order_state_colour(state: &str, tokens: &DesignTokens) -> eframe::egui::Color32 {
    match state {
        "Filled" => tokens.success,
        "Rejected" | "Unknown" => tokens.error,
        "Canceled" | "Expired" => tokens.on_surface_variant,
        _ => tokens.warning,
    }
}

fn remaining_qty(entry: &FinancialHistoryEntry) -> Option<i64> {
    entry.qty.0.checked_sub(entry.filled_qty.0)
}

/// Dedicated Orders screen. Returns a cancellation request only when the user
/// clicked Cancel for an active order; the caller routes it through the
/// authoritative ControlService. Every value comes from `FinancialHistory`.
#[allow(clippy::too_many_arguments)]
pub fn render_orders(
    ui: &mut egui::Ui,
    tokens: &DesignTokens,
    history: Option<&FinancialHistory>,
    snapshot: &AccountSnapshot,
    market: Option<&GenerationSnapshot>,
    filter: &mut OrderFilter,
    selected: &mut Option<u64>,
    cancel_pending: bool,
    last_result: Option<&str>,
) -> Option<u64> {
    ui.heading(RichText::new("Orders").color(tokens.on_surface));
    ui.add_space(8.0);
    match snapshot.data_freshness {
        DataFreshness::Fresh => {}
        DataFreshness::Stale => {
            ui.label(
                RichText::new("[!] Snapshot is stale: order status and prices may have changed.")
                    .color(tokens.warning),
            );
        }
        DataFreshness::Unknown => {
            ui.label(
                RichText::new("[?] Data freshness unknown: values may be out of date.")
                    .color(tokens.on_surface_variant),
            );
        }
    }
    let Some(hist) = history else {
        empty_state(
            ui,
            tokens,
            "Loading orders",
            "Reading the authoritative order history from the control service.",
        );
        return None;
    };
    ui.horizontal_wrapped(|ui| {
        for f in OrderFilter::ALL {
            if ui.selectable_label(*filter == f, f.label()).clicked() {
                *filter = f;
            }
        }
    });
    ui.add_space(4.0);
    let entries: Vec<&FinancialHistoryEntry> = hist
        .entries
        .iter()
        .filter(|e| filter.matches(&e.state))
        .collect();
    if entries.is_empty() {
        empty_state(
            ui,
            tokens,
            "No orders in this filter",
            "Orders created by the backend appear here; the UI never fabricates them.",
        );
    } else {
        // Horizontal containment: the table stays reachable instead of being
        // clipped at narrow widths. The header row is pinned above the vertical
        // scroll area, and `show_rows` lays out only the visible row window so
        // long order histories stay bounded per frame.
        let gap = ui.spacing().item_spacing.x;
        let table_width = fixed_table_width(&ORDERS_COLUMN_WIDTHS, gap);
        // Leave room below the scroll viewport for order details and positions.
        let table_max_height = (ui.available_height() - 180.0).max(ORDERS_ROW_HEIGHT * 3.0);
        egui::ScrollArea::horizontal()
            .id_salt("orders_table_horizontal")
            .show(ui, |ui| {
                table_row(
                    ui,
                    egui::vec2(table_width, ORDERS_ROW_HEIGHT),
                    "orders_table_header",
                    false,
                    |header_ui| {
                        for (col, (label, width)) in ORDERS_COLUMN_LABELS
                            .iter()
                            .zip(ORDERS_COLUMN_WIDTHS.iter())
                            .enumerate()
                        {
                            table_cell(
                                header_ui,
                                egui::vec2(*width, ORDERS_ROW_HEIGHT),
                                ("orders_header_cell", col),
                                |cell_ui| {
                                    cell_ui.add(
                                        egui::Label::new(
                                            RichText::new(*label)
                                                .strong()
                                                .color(tokens.on_surface),
                                        )
                                        .extend(),
                                    );
                                },
                            );
                        }
                    },
                );
                egui::ScrollArea::vertical()
                    .id_salt("orders_table_vertical")
                    .max_height(table_max_height)
                    .show_rows(
                        ui,
                        ORDERS_ROW_HEIGHT,
                        entries.len(),
                        |ui, row_range| {
                            for row in row_range {
                                let e = entries[row];
                                table_row(
                                    ui,
                                    egui::vec2(table_width, ORDERS_ROW_HEIGHT),
                                    ("orders_row", row),
                                    // Mirrors the previous Grid striping: the
                                    // header was row 0, so the first data row
                                    // (row 0 here) is striped.
                                    row % 2 == 0,
                                    |row_ui| {
                                        table_cell(
                                            row_ui,
                                            egui::vec2(ORDERS_COLUMN_WIDTHS[0], ORDERS_ROW_HEIGHT),
                                            ("orders_id_cell", row),
                                            |cell_ui| {
                                                if cell_ui
                                                    .selectable_label(
                                                        *selected == Some(e.order_id),
                                                        e.order_id.to_string(),
                                                    )
                                                    .clicked()
                                                {
                                                    *selected = Some(e.order_id);
                                                }
                                            },
                                        );
                                        table_cell(
                                            row_ui,
                                            egui::vec2(ORDERS_COLUMN_WIDTHS[1], ORDERS_ROW_HEIGHT),
                                            ("orders_symbol_cell", row),
                                            |cell_ui| {
                                                cell_ui.add(
                                                    egui::Label::new(e.symbol.as_str()).extend(),
                                                );
                                            },
                                        );
                                        table_cell(
                                            row_ui,
                                            egui::vec2(ORDERS_COLUMN_WIDTHS[2], ORDERS_ROW_HEIGHT),
                                            ("orders_side_cell", row),
                                            |cell_ui| {
                                                cell_ui.add(
                                                    egui::Label::new(e.side.as_str()).extend(),
                                                );
                                            },
                                        );
                                        table_cell(
                                            row_ui,
                                            egui::vec2(ORDERS_COLUMN_WIDTHS[3], ORDERS_ROW_HEIGHT),
                                            ("orders_qty_cell", row),
                                            |cell_ui| {
                                                cell_ui.add(
                                                    egui::Label::new(e.qty.0.to_string()).extend(),
                                                );
                                            },
                                        );
                                        table_cell(
                                            row_ui,
                                            egui::vec2(ORDERS_COLUMN_WIDTHS[4], ORDERS_ROW_HEIGHT),
                                            ("orders_filled_cell", row),
                                            |cell_ui| {
                                                cell_ui.add(
                                                    egui::Label::new(e.filled_qty.0.to_string())
                                                        .extend(),
                                                );
                                            },
                                        );
                                        table_cell(
                                            row_ui,
                                            egui::vec2(ORDERS_COLUMN_WIDTHS[5], ORDERS_ROW_HEIGHT),
                                            ("orders_remaining_cell", row),
                                            |cell_ui| match remaining_qty(e) {
                                                Some(r) => {
                                                    cell_ui.add(
                                                        egui::Label::new(r.to_string()).extend(),
                                                    );
                                                }
                                                None => {
                                                    cell_ui.add(
                                                        egui::Label::new("Unavailable").extend(),
                                                    );
                                                }
                                            },
                                        );
                                        table_cell(
                                            row_ui,
                                            egui::vec2(ORDERS_COLUMN_WIDTHS[6], ORDERS_ROW_HEIGHT),
                                            ("orders_price_cell", row),
                                            |cell_ui| {
                                                cell_ui.add(
                                                    egui::Label::new(format_price_inr(e.price))
                                                        .extend(),
                                                );
                                            },
                                        );
                                        table_cell(
                                            row_ui,
                                            egui::vec2(ORDERS_COLUMN_WIDTHS[7], ORDERS_ROW_HEIGHT),
                                            ("orders_status_cell", row),
                                            |cell_ui| {
                                                cell_ui.add(
                                                    egui::Label::new(
                                                        RichText::new(e.state.as_str()).color(
                                                            order_state_colour(&e.state, tokens),
                                                        ),
                                                    )
                                                    .extend(),
                                                );
                                            },
                                        );
                                    },
                                );
                            }
                        },
                    );
            });
    }

    let mut cancel_request = None;
    if let Some(id) = *selected {
        if let Some(e) = hist.entries.iter().find(|e| e.order_id == id) {
            ui.add_space(8.0);
            ui.heading(RichText::new(format!("Order {}", e.order_id)).color(tokens.on_surface));
            for (label, value) in [
                ("Instrument", e.symbol.clone()),
                ("Side", e.side.clone()),
                ("Price", format_price_inr(e.price)),
                ("Quantity", format_qty(e.qty)),
                ("Filled", format_qty(e.filled_qty)),
                (
                    "Remaining",
                    remaining_qty(e)
                        .map(|r| r.to_string())
                        .unwrap_or_else(|| "Unavailable".to_string()),
                ),
                ("Reserved capital", format_money_inr(e.reserved_capital)),
                ("Status", e.state.clone()),
                ("Created (ns)", e.created_at_ns.to_string()),
                ("Updated (ns)", e.updated_at_ns.to_string()),
            ] {
                ui.label(
                    RichText::new(format!("{label}: {value}")).color(tokens.on_surface),
                );
            }
            if e.state == "Unknown" {
                ui.label(
                    RichText::new(
                        "[?] Unresolved order: reconciliation is required. Cancellation is unavailable until the backend resolves it.",
                    )
                    .color(tokens.error),
                );
            }
            let active = matches!(e.state.as_str(), "Accepted" | "PartiallyFilled");
            let button = ui.add_enabled(
                active && !cancel_pending,
                egui::Button::new("Cancel order"),
            );
            if button.clicked() {
                cancel_request = Some(e.order_id);
            }
            if cancel_pending {
                ui.label(
                    RichText::new(
                        "Cancellation request pending authoritative confirmation...",
                    )
                    .color(tokens.on_surface_variant),
                );
            }
        }
    }
    if let Some(message) = last_result {
        ui.add_space(4.0);
        ui.label(RichText::new(message).color(tokens.on_surface));
    }
    render_positions(ui, tokens, hist, market);
    cancel_request
}

/// Position presentation (`V6-26`). Displays authoritative confirmed,
/// reserved, and available quantities from the OMS alongside valuation marks.
pub fn render_positions(
    ui: &mut egui::Ui,
    tokens: &DesignTokens,
    hist: &FinancialHistory,
    market: Option<&GenerationSnapshot>,
) {
    ui.add_space(12.0);
    ui.heading(RichText::new("Positions").color(tokens.on_surface));
    if hist.positions.is_empty() {
        empty_state(
            ui,
            tokens,
            "No open positions",
            "A position appears only after an authoritative fill.",
        );
        return;
    }
    let valuations = market
        .map(|m| m.position_valuation_views())
        .unwrap_or_default();
    egui::ScrollArea::horizontal().show(ui, |ui| {
        egui::Grid::new("positions_table")
            .striped(true)
            .num_columns(10)
            .show(ui, |ui| {
                for h in [
                    "Instrument",
                    "Qty (Confirmed)",
                    "Reserved",
                    "Available",
                    "Cost basis",
                    "Avg price",
                    "Valuation",
                    "Unrealized",
                    "Mark state",
                    "Mark time (ms)",
                ] {
                    ui.label(RichText::new(h).strong().color(tokens.on_surface));
                }
                ui.end_row();
                for p in &hist.positions {
                    ui.label(p.instrument_id.as_str());
                    ui.label(format_qty(p.quantity));
                    ui.label(format_qty(p.reserved_qty));
                    ui.label(format_qty(p.available_qty));
                    ui.label(format_money_inr(p.cost_basis));
                    ui.label(format_price_inr(p.avg_price));
                    match valuations.iter().find(|v| v.instrument_id == p.instrument_id) {
                        Some(v) => {
                            match v.market_value {
                                Some(m) => ui.label(format_money_inr(m)),
                                None => ui.label("Unavailable"),
                            };
                            match v.unrealized_pnl {
                                Some(pnl) => ui.label(format_pnl_inr(pnl)),
                                None => ui.label("Unavailable"),
                            };
                            ui.label(v.state.as_str());
                            match v.source_time_ms {
                                Some(t) => ui.label(t.to_string()),
                                None => ui.label("Unavailable"),
                            };
                        }
                        None => {
                            for _ in 0..4 {
                                ui.label("Unavailable");
                            }
                        }
                    };
                    ui.end_row();
                }
            });
    });
    ui.label(
        RichText::new(
            "Confirmed, reserved, and available quantities come directly from the OMS. Per-position realized P&L is not provided; account-level values appear on Returns.",
        )
        .color(tokens.on_surface_variant),
    );
}

#[derive(Clone, Debug)]
pub struct StrategyForm {
    pub policy: LabPolicyChoice,
    pub tick_text: String,
    pub dataset_bundled: bool,
    pub dataset_path: String,
}

impl Default for StrategyForm {
    fn default() -> Self {
        Self {
            policy: LabPolicyChoice::Paper,
            tick_text: "1".to_string(),
            dataset_bundled: true,
            dataset_path: String::new(),
        }
    }
}

#[derive(Clone, Debug)]
pub enum StrategyAction {
    Run(EvaluationRequest),
    Cancel,
}

fn render_evaluation_result(
    ui: &mut egui::Ui,
    tokens: &DesignTokens,
    r: &EvaluationResult,
) {
    ui.add_space(8.0);
    ui.label(RichText::new("Authoritative result").strong().color(tokens.on_surface));
    ui.label(format!("Policy: {}   Tick: {} paise", r.policy_label, r.tick_paise));
    ui.label(format!("Dataset: {} ({} rows)", r.dataset_label, r.dataset_rows));
    ui.label(RichText::new(format!("Dataset SHA-256: {}", r.dataset_fingerprint_sha256)).monospace());
    ui.label(format!("Engine: {}", r.engine_version));
    ui.label(format!("Final state: {}   Locked: {}", r.final_state, r.locked));
    financial_value(ui, tokens, "Closed net P&L", Some(Money(r.closed_net_paise)));
    ui.label(format!(
        "Entries: {}   Buy fills: {}   Sell fills: {}",
        r.entries, r.buy_fills, r.sell_fills
    ));
    ui.label(format!(
        "Exits - target: {}  stop: {}  time: {}  loss: {}",
        r.exit_target, r.exit_stop, r.exit_time, r.exit_loss
    ));
    ui.label(format!("Evaluation duration: {} ms", r.elapsed.as_millis()));
    ui.label(
        RichText::new("Unavailable metrics: drawdown, win rate and gross fee breakdown are not produced by this lab contract.")
            .color(tokens.on_surface_variant),
    );
    ui.label(
        RichText::new("Synthetic/fixture research result. It does not predict future profit.")
            .color(tokens.warning),
    );
}

#[derive(Clone, Debug)]
struct StrategyCatalogRow {
    id: String,
    version: String,
    display_name: String,
    warmup_bars: usize,
    uses_randomness: bool,
    simulation_only: bool,
}

fn cached_strategy_catalog() -> &'static Result<Vec<StrategyCatalogRow>, String> {
    static CATALOG: std::sync::OnceLock<Result<Vec<StrategyCatalogRow>, String>> =
        std::sync::OnceLock::new();
    CATALOG.get_or_init(|| {
        tide_lab::strategy::StrategyCatalog::with_builtin_defaults()
            .map(|catalog| {
                catalog
                    .list_descriptors()
                    .into_iter()
                    .map(|desc| StrategyCatalogRow {
                        id: desc.id.clone(),
                        version: desc.version.to_string(),
                        display_name: desc.display_name.clone(),
                        warmup_bars: desc.warmup_bars,
                        uses_randomness: desc.uses_randomness,
                        simulation_only: desc.simulation_only,
                    })
                    .collect()
            })
            .map_err(|err| err.to_string())
    })
}

/// Functional Strategy workspace: selects an existing lab strategy, validates
/// parameters, runs the evaluation off the UI thread and shows only results the
/// lab actually produced. It never touches the trading account or OMS.
pub fn render_strategy(
    ui: &mut egui::Ui,
    tokens: &DesignTokens,
    form: &mut StrategyForm,
    status: &EvaluationStatus,
    history: &[EvaluationResult],
) -> Option<StrategyAction> {
    ui.heading(RichText::new("Strategy").color(tokens.on_surface));
    ui.add_space(8.0);
    ui.label(
        RichText::new(
            "Offline research evaluation using the existing tide-lab oracle. It cannot place orders or change your trading account.",
        )
        .color(tokens.on_surface_variant),
    );
    ui.add_space(8.0);
    ui.label(RichText::new("Strategy").strong().color(tokens.on_surface));
    ui.label("tide-lab baseline (three-bid rule) - supported");
    match cached_strategy_catalog() {
        Ok(rows) => {
            ui.add_space(4.0);
            ui.label(
                RichText::new("Registered tide-lab catalog descriptors (cached, read-only)")
                    .strong()
                    .color(tokens.on_surface),
            );
            egui::ScrollArea::horizontal().show(ui, |ui| {
                egui::Grid::new("strategy_catalog_grid")
                    .striped(true)
                    .num_columns(6)
                    .show(ui, |ui| {
                        for h in ["ID", "Version", "Display Name", "Warmup", "Random", "Class"] {
                            ui.label(RichText::new(h).strong().color(tokens.on_surface));
                        }
                        ui.end_row();
                        for desc in rows {
                            ui.label(RichText::new(desc.id.as_str()).monospace());
                            ui.label(desc.version.as_str());
                            ui.label(desc.display_name.as_str());
                            ui.label(desc.warmup_bars.to_string());
                            ui.label(if desc.uses_randomness { "Yes" } else { "No" });
                            ui.label(if desc.simulation_only {
                                "SIMULATION_ONLY"
                            } else {
                                "BLOCKED"
                            });
                            ui.end_row();
                        }
                    });
            });
        }
        Err(err) => {
            ui.label(
                RichText::new(format!("Strategy catalog unavailable: {err}"))
                    .color(tokens.warning),
            );
        }
    }
    ui.label(
        RichText::new(
            "Momentum, depth and cost agents are documented in the lab but have no desktop adapter in this build: Unavailable.",
        )
        .color(tokens.on_surface_variant),
    );
    ui.add_space(8.0);
    ui.label(RichText::new("Parameters").strong().color(tokens.on_surface));
    ui.horizontal(|ui| {
        ui.label("Policy:");
        for policy in LabPolicyChoice::ALL {
            ui.selectable_value(&mut form.policy, policy, policy.label());
        }
    });
    ui.horizontal(|ui| {
        ui.label("Tick size (paise):");
        ui.text_edit_singleline(&mut form.tick_text);
    });
    let tick = form
        .tick_text
        .trim()
        .parse::<i64>()
        .ok()
        .filter(|t| (1..=10_000).contains(t));
    if tick.is_none() {
        ui.label(
            RichText::new("Invalid: tick must be a whole number from 1 to 10000 paise.")
                .color(tokens.error),
        );
    }
    ui.add_space(8.0);
    ui.label(RichText::new("Dataset").strong().color(tokens.on_surface));
    ui.radio_value(&mut form.dataset_bundled, true, "Bundled lab fixture (rounds.csv)");
    ui.radio_value(&mut form.dataset_bundled, false, "CSV file");
    if !form.dataset_bundled {
        ui.text_edit_singleline(&mut form.dataset_path);
        if form.dataset_path.trim().is_empty() {
            ui.label(
                RichText::new("Invalid: enter a CSV path using the lab header.")
                    .color(tokens.error),
            );
        }
    }
    let dataset_ok = form.dataset_bundled || !form.dataset_path.trim().is_empty();
    let running = matches!(status, EvaluationStatus::Running);
    ui.add_space(8.0);
    let mut action = None;
    ui.horizontal(|ui| {
        let can_run = tick.is_some() && dataset_ok && !running;
        if ui
            .add_enabled(can_run, egui::Button::new("Run evaluation"))
            .clicked()
        {
            action = Some(StrategyAction::Run(EvaluationRequest {
                policy: form.policy,
                tick_paise: tick.unwrap_or(0),
                dataset: if form.dataset_bundled {
                    DatasetChoice::Bundled
                } else {
                    DatasetChoice::File(form.dataset_path.trim().to_string())
                },
            }));
        }
        if ui
            .add_enabled(running, egui::Button::new("Cancel"))
            .clicked()
        {
            action = Some(StrategyAction::Cancel);
        }
    });
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new("Status:").strong().color(tokens.on_surface));
        ui.label(status.label());
    });
    match status {
        EvaluationStatus::Idle => {
            ui.label(
                RichText::new("Ready. Nothing runs until you press Run evaluation.")
                    .color(tokens.on_surface_variant),
            );
        }
        EvaluationStatus::Running => {
            ui.label("Evaluation running on a worker thread; the window stays responsive.");
            ui.spinner();
        }
        EvaluationStatus::Failed(error) => {
            ui.label(RichText::new(error).color(tokens.error));
        }
        EvaluationStatus::Cancelled => {
            ui.label(
                RichText::new("Cancelled; no result was produced.").color(tokens.warning),
            );
        }
        EvaluationStatus::Completed(result) => render_evaluation_result(ui, tokens, result),
    }
    if !history.is_empty() {
        ui.add_space(8.0);
        ui.label(RichText::new("Session evaluation comparison").strong().color(tokens.on_surface));
        egui::ScrollArea::horizontal().show(ui, |ui| {
            egui::Grid::new("strategy_comparison_grid")
                .striped(true)
                .num_columns(7)
                .show(ui, |ui| {
                    for h in ["Dataset", "Policy", "Tick", "Rows", "Entries", "Net P&L (paise)", "Final State"] {
                        ui.label(RichText::new(h).strong().color(tokens.on_surface));
                    }
                    ui.end_row();
                    for r in history.iter().rev().take(8) {
                        ui.label(r.dataset_label.as_str())
                            .on_hover_text(format!("SHA-256 {}", r.dataset_fingerprint_sha256));
                        ui.label(r.policy_label.as_str());
                        ui.label(r.tick_paise.to_string());
                        ui.label(r.dataset_rows.to_string());
                        ui.label(r.entries.to_string());
                        ui.label(RichText::new(r.closed_net_paise.to_string()).monospace());
                        ui.label(r.final_state.as_str());
                        ui.end_row();
                    }
                });
        });
    }
    action
}

/// Cached read-only row from a local V6-17/V6-18 experiment manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExperimentSummaryRow {
    pub experiment_id: String,
    pub strategy_id: String,
    pub trial_count: String,
    pub verdict: String,
    pub rejected: bool,
}

/// Non-blocking UI cache preventing per-frame disk I/O in `render_strategy`.
#[derive(Clone, Debug, Default)]
pub struct ExperimentRegistryCache {
    pub rows: Vec<ExperimentSummaryRow>,
    pub loaded: bool,
    pub error: Option<String>,
    pub last_dir: String,
}

impl ExperimentRegistryCache {
    /// Bounded read-only scan performed lazily or on explicit operator refresh.
    pub fn refresh(&mut self, dir: &str, max_rows: usize) {
        self.rows.clear();
        self.loaded = true;
        self.last_dir = dir.to_string();
        let path = std::path::Path::new(dir);
        if !path.is_dir() {
            self.error = Some(format!(
                "No local experiment directory found at {dir} (Unavailable)."
            ));
            return;
        }
        let Ok(entries) = std::fs::read_dir(path) else {
            self.error = Some(format!(
                "Cannot read experiment directory {dir} (Unavailable)."
            ));
            return;
        };
        self.error = None;
        let cap = max_rows.min(32);
        let json_paths: Vec<_> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("json"))
            .take(cap)
            .collect();
        for p in json_paths {
            let Ok(meta) = p.metadata() else {
                continue;
            };
            if !meta.is_file() || meta.len() > 65_536 {
                continue;
            }
            let file_name = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("unknown.json")
                .to_string();
            match std::fs::read_to_string(&p)
                .ok()
                .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            {
                Some(v) => {
                    let experiment_id = v
                        .get("experiment_id")
                        .and_then(|x| x.as_str())
                        .unwrap_or(file_name.as_str())
                        .to_string();
                    let strategy_id = v
                        .get("strategy_id")
                        .and_then(|x| x.as_str())
                        .unwrap_or("Unavailable")
                        .to_string();
                    let trial_count = v
                        .get("trial_count")
                        .and_then(|x| x.as_u64())
                        .map(|n| n.to_string())
                        .unwrap_or_else(|| "Unavailable".to_string());
                    let verdict = v
                        .get("verdict")
                        .or_else(|| v.get("status"))
                        .and_then(|x| x.as_str())
                        .unwrap_or("UNVERIFIED")
                        .to_string();
                    let rejected = verdict.to_ascii_uppercase() != "QUALIFIED";
                    self.rows.push(ExperimentSummaryRow {
                        experiment_id,
                        strategy_id,
                        trial_count,
                        verdict,
                        rejected,
                    });
                }
                None => {
                    self.rows.push(ExperimentSummaryRow {
                        experiment_id: file_name,
                        strategy_id: "Unavailable".to_string(),
                        trial_count: "Unavailable".to_string(),
                        verdict: "MALFORMED".to_string(),
                        rejected: true,
                    });
                }
            }
        }
    }
}

/// Zero-I/O renderer for cached local V6-17/V6-18 experiment manifests (`V6-25`).
pub fn render_experiment_registry_cached(
    ui: &mut egui::Ui,
    tokens: &DesignTokens,
    cache: &ExperimentRegistryCache,
) {
    ui.add_space(12.0);
    ui.label(
        RichText::new("Local Experiment Registry (cached, read-only V6-17 / V6-18 summary)")
            .strong()
            .color(tokens.on_surface),
    );
    if !cache.loaded {
        ui.label(
            RichText::new("Not loaded yet.").color(tokens.on_surface_variant),
        );
        return;
    }
    if let Some(err) = &cache.error {
        ui.label(RichText::new(err).color(tokens.on_surface_variant));
        return;
    }
    if cache.rows.is_empty() {
        ui.label(
            RichText::new("No experiment manifests (*.json) present in this directory.")
                .color(tokens.on_surface_variant),
        );
        return;
    }
    egui::ScrollArea::horizontal().show(ui, |ui| {
        egui::Grid::new("experiment_registry_grid")
            .striped(true)
            .num_columns(5)
            .show(ui, |ui| {
                for h in ["Experiment ID", "Strategy", "Trials", "Verdict", "Activation"] {
                    ui.label(RichText::new(h).strong().color(tokens.on_surface));
                }
                ui.end_row();
                for row in &cache.rows {
                    ui.label(RichText::new(row.experiment_id.as_str()).monospace());
                    ui.label(row.strategy_id.as_str());
                    ui.label(row.trial_count.as_str());
                    ui.label(
                        RichText::new(row.verdict.as_str()).color(if row.rejected {
                            tokens.error
                        } else {
                            tokens.warning
                        }),
                    );
                    ui.label(
                        RichText::new(if row.rejected {
                            "Non-activatable (rejected/unverified)"
                        } else {
                            "Read-only (no live activation)"
                        })
                        .color(tokens.on_surface_variant),
                    );
                    ui.end_row();
                }
            });
    });
}

/// Convenience wrapper for callers that explicitly want a one-shot summary read.
pub fn render_experiment_registry_summary(
    ui: &mut egui::Ui,
    tokens: &DesignTokens,
    dir: &str,
) {
    let mut cache = ExperimentRegistryCache::default();
    cache.refresh(dir, 32);
    render_experiment_registry_cached(ui, tokens, &cache);
}

pub fn render_safety(ui: &mut egui::Ui, tokens: &DesignTokens, risk: &RiskStateView) {
    ui.heading(RichText::new("Risk Controls").color(tokens.on_surface));
    ui.add_space(8.0);
    ui.label(RichText::new(format!("Emergency lock: {}", risk.emergency_lock)).color(tokens.on_surface));
    ui.label(RichText::new(format!("Recovery blocked: {}", risk.recovery_blocked)).color(tokens.on_surface));
    ui.label(RichText::new(format!("Risk status: {}", risk.risk_status)).color(tokens.on_surface));
    ui.label(
        RichText::new(format!("Live trading enabled: {} (must be false)", risk.live_trading_enabled))
            .color(tokens.on_surface),
    );
    ui.add_space(8.0);
    financial_value(ui, tokens, "Cash balance", risk.cash_balance);
    financial_value(ui, tokens, "Available funds", risk.available_funds);
    financial_value(ui, tokens, "Reserved funds", risk.reserved_funds);
    ui.add_space(8.0);
    financial_value(ui, tokens, "Maximum capital", Some(risk.max_capital));
    financial_value(ui, tokens, "Maximum daily loss", Some(risk.max_daily_loss));
    financial_value(ui, tokens, "Maximum position exposure", Some(risk.max_position_exposure));
    financial_value(ui, tokens, "Maximum order size", Some(risk.max_order_size));
    ui.add_space(8.0);
    ui.label(RichText::new(format!("Open positions: {}", risk.positions_count)).color(tokens.on_surface));
    if risk.emergency_lock {
        ui.label(RichText::new("Admission blocked: emergency latch is engaged.").color(tokens.error));
    }
    if risk.recovery_blocked {
        ui.label(RichText::new("Admission blocked: recovery requires reconciliation.").color(tokens.error));
    }
    if risk.risk_status != "healthy" {
        ui.label(
            RichText::new(format!("Risk status is not healthy: {}", risk.risk_status))
                .color(tokens.warning),
        );
    }
    ui.label(
        RichText::new("Emergency stop is one click in the top bar. Outstanding orders and cancellation results are on Orders.")
            .color(tokens.on_surface_variant),
    );
    ui.label(
        RichText::new("Flattening is only through the controlled reduce-only exit below; automatic liquidation is unavailable.")
            .color(tokens.on_surface_variant),
    );
    ui.label(
        RichText::new("Limits are set and checked by the independent risk engine. This screen only shows them; it cannot change them.")
            .color(tokens.on_surface_variant),
    );
}

pub fn render_settings(ui: &mut egui::Ui, tokens: &DesignTokens) {
    ui.label(RichText::new("Display").strong().color(tokens.on_surface));
    ui.label(
        RichText::new(
            "Dark theme with the approved design tokens; every status uses text and a symbol, never colour alone.",
        )
        .color(tokens.on_surface_variant),
    );
    ui.label(
        RichText::new(
            "Navigation collapses below 1040 px and summary panels stack below 790 px.",
        )
        .color(tokens.on_surface_variant),
    );
    ui.add_space(8.0);
    ui.label(RichText::new("Accessibility").strong().color(tokens.on_surface));
    ui.label(
        RichText::new("Text zoom and OS scale are preserved separately. Emergency stop remains reachable at all zoom levels and in compact layouts.")
            .color(tokens.on_surface_variant),
    );
    ui.label(
        RichText::new("Unavailable actions show a visible reason without requiring pointer hover.")
            .color(tokens.on_surface_variant),
    );
    ui.label(
        RichText::new("Focus returns to a safe control after overlays close.")
            .color(tokens.on_surface_variant),
    );
    ui.add_space(8.0);
    ui.label(RichText::new("Safety").strong().color(tokens.on_surface));
    ui.label(
        RichText::new("Appearance reset affects only layout and color preferences. Broker settings remain read-only. Execution is permanently unavailable.")
            .color(tokens.on_surface_variant),
    );
    ui.label(
        RichText::new("Settings persist to the local store when available. Unavailable store means changes may not persist across restarts.")
            .color(tokens.on_surface_variant),
    );
}

/// Connections workspace: only observed local state is shown. No broker,
/// exchange session, token or account is ever presented as connected.
pub fn render_connections(
    ui: &mut egui::Ui,
    tokens: &DesignTokens,
    snapshot: &AccountSnapshot,
    market: Option<&GenerationSnapshot>,
    data_dir: &str,
    risk: &RiskStateView,
) {
    ui.heading(RichText::new("Connections").color(tokens.on_surface));
    ui.add_space(8.0);
    ui.label(RichText::new("Local backend").strong().color(tokens.on_surface));
    ui.label(format!(
        "Control service: Connected (single owner) - account {} / session {}",
        snapshot.account_id, snapshot.session_id
    ));
    ui.label(format!(
        "Session: {:?}   Storage: {:?}",
        snapshot.session_state, snapshot.storage_health
    ));
    let feed_label = if snapshot.feed_status.is_empty() {
        "Unavailable"
    } else {
        snapshot.feed_status.as_str()
    };
    ui.label(format!("Feed supervisor: {feed_label}"));
    ui.label(format!("Last account update: {} ms", snapshot.last_update_ms));
    ui.add_space(8.0);
    ui.label(RichText::new("Market data").strong().color(tokens.on_surface));
    match market {
        Some(m) => {
            ui.label(format!(
                "Adapter: offline normalizer (bound streams: {})",
                m.mark_bindings.len()
            ));
            ui.label(format!(
                "Source class: {}",
                m.book_analytics
                    .as_ref()
                    .and_then(|a| a.source_class)
                    .map(|s| format!("{s:?}"))
                    .unwrap_or_else(|| "Unavailable".to_string())
            ));
            ui.label(format!(
                "Freshness: {:?}   Generated at: {} ms",
                m.data_freshness, m.generated_at_ms
            ));
            ui.label(format!(
                "Freshness deadline: {}",
                m.freshness_deadline_ms
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "not provided".to_string())
            ));
        }
        None => {
            ui.label("Adapter: offline normalizer - no market snapshot loaded.");
        }
    }
    ui.label(
        RichText::new("Live broker feed: Unavailable - not implemented in paper mode.")
            .color(tokens.on_surface_variant),
    );
    ui.add_space(8.0);
    ui.label(RichText::new("Execution").strong().color(tokens.on_surface));
    ui.label("Simulation adapter: active - paper fills only through the local simulator and OMS.");
    ui.label("Broker adapter: Not implemented. No credentials are collected or stored.");
    ui.add_space(8.0);
    ui.label(RichText::new("Runtime").strong().color(tokens.on_surface));
    ui.label(format!("Data folder: {data_dir}"));
    ui.label(format!(
        "Live trading enabled: {} (must be false)",
        risk.live_trading_enabled
    ));
    ui.add_space(8.0);
    ui.separator();
    render_settings(ui, tokens);
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum UiExperienceMode {
    #[default]
    Beginner,
    Advanced,
}

impl UiExperienceMode {
    pub fn label(self) -> &'static str {
        match self {
            UiExperienceMode::Beginner => "Beginner (guided)",
            UiExperienceMode::Advanced => "Advanced (diagnostic)",
        }
    }
}

#[derive(Clone, Debug)]
pub struct UiSettingsState {
    pub mode: crate::theme::ThemeMode,
    pub text_zoom: f32,
    pub experience: UiExperienceMode,
    pub constrained_pressure_mode: bool,
    pub status_note: Option<String>,
}

impl Default for UiSettingsState {
    fn default() -> Self {
        Self {
            mode: crate::theme::ThemeMode::Dark,
            text_zoom: 1.0,
            experience: UiExperienceMode::Beginner,
            constrained_pressure_mode: false,
            status_note: None,
        }
    }
}

/// Interactive display, accessibility, and experience settings (`V6-23`).
/// Never modifies risk limits, execution mode, or provider permissions.
pub fn render_settings_controls(
    ui: &mut egui::Ui,
    tokens: &DesignTokens,
    settings: &mut UiSettingsState,
) {
    ui.add_space(8.0);
    ui.label(RichText::new("Interactive Appearance & Accessibility").strong().color(tokens.on_surface));
    ui.horizontal_wrapped(|ui| {
        ui.label("Theme:");
        for mode in crate::theme::ThemeMode::ALL {
            if ui
                .selectable_label(settings.mode == mode, mode.label())
                .clicked()
            {
                settings.mode = mode;
                settings.status_note = Some(format!("Theme switched to {}.", mode.label()));
            }
        }
    });
    ui.horizontal_wrapped(|ui| {
        ui.label("Text zoom (preserves OS scale):");
        if ui.button("-").clicked() {
            settings.text_zoom = crate::theme::clamp_text_zoom(settings.text_zoom - 0.1);
        }
        let mut zoom = settings.text_zoom;
        if ui
            .add(egui::Slider::new(
                &mut zoom,
                crate::theme::MIN_TEXT_ZOOM..=crate::theme::MAX_TEXT_ZOOM,
            ).step_by(0.05))
            .changed()
        {
            settings.text_zoom = crate::theme::clamp_text_zoom(zoom);
        }
        if ui.button("+").clicked() {
            settings.text_zoom = crate::theme::clamp_text_zoom(settings.text_zoom + 0.1);
        }
        if ui.button("Reset appearance").clicked() {
            settings.mode = crate::theme::ThemeMode::Dark;
            settings.text_zoom = 1.0;
            settings.status_note = Some("Appearance reset to Dark / 1.00x (trading state untouched).".to_string());
        }
    });
    ui.horizontal_wrapped(|ui| {
        ui.label("Interface mode:");
        ui.selectable_value(&mut settings.experience, UiExperienceMode::Beginner, UiExperienceMode::Beginner.label());
        ui.selectable_value(&mut settings.experience, UiExperienceMode::Advanced, UiExperienceMode::Advanced.label());
    });
    ui.checkbox(
        &mut settings.constrained_pressure_mode,
        "Constrained memory / pressure budget (caps UI caches only; never drops financial events)",
    );
    ui.horizontal_wrapped(|ui| {
        status_indicator(ui, tokens, StatusKind::Info, "SIMULATION_ONLY (read-only)");
        status_indicator(ui, tokens, StatusKind::Info, "PROVIDERS_OFF (default, read-only)");
    });
    if let Some(note) = &settings.status_note {
        ui.label(RichText::new(note).color(tokens.on_surface_variant));
    }
}

#[derive(Clone, Debug, Default)]
pub struct SetupChecklistState {
    pub account_selected: bool,
    pub limits_reviewed: bool,
    pub offline_confirmed: bool,
    pub simulation_only_acknowledged: bool,
    pub completed: bool,
}

/// Interactive onboarding checklist (`V6-23`). Returns `true` only when the
/// operator explicitly confirms all offline simulation prerequisites.
pub fn render_first_time_setup_interactive(
    ui: &mut egui::Ui,
    tokens: &DesignTokens,
    state: &mut SetupChecklistState,
) -> bool {
    render_first_time_setup(ui, tokens);
    ui.add_space(12.0);
    ui.label(RichText::new("Onboarding Checklist").strong().color(tokens.on_surface));
    ui.checkbox(&mut state.account_selected, "1. Confirm isolated local simulation account (never overwrites existing data)");
    ui.checkbox(&mut state.limits_reviewed, "2. Review read-only risk limits and emergency stop control");
    ui.checkbox(&mut state.offline_confirmed, "3. Confirm offline sources only (PROVIDERS_OFF, no broker credentials)");
    ui.checkbox(&mut state.simulation_only_acknowledged, "4. Acknowledge SIMULATION_ONLY mode (no real orders)");
    let all_checked = state.account_selected
        && state.limits_reviewed
        && state.offline_confirmed
        && state.simulation_only_acknowledged;
    ui.add_space(8.0);
    let clicked = ui
        .add_enabled(
            all_checked && !state.completed,
            egui::Button::new("Confirm offline simulation setup"),
        )
        .clicked();
    if clicked {
        state.completed = true;
    }
    if state.completed {
        status_indicator(ui, tokens, StatusKind::Ok, "Offline simulation setup confirmed for this session");
    } else if !all_checked {
        ui.label(
            RichText::new("Unavailable: complete all 4 checklist items to confirm setup.")
                .color(tokens.on_surface_variant),
        );
    }
    clicked
}

/// Complete 22-target view disposition matrix routed through the shell (`V6-45`).
pub fn render_view_matrix(ui: &mut egui::Ui, tokens: &DesignTokens) {
    ui.heading(RichText::new("View Disposition Matrix (22 Targets)").color(tokens.on_surface));
    ui.add_space(8.0);
    ui.label(
        RichText::new(
            "Every target view is accounted for with an explicit disposition and reason. No blocked or deferred view is silently stubbed as working.",
        )
        .color(tokens.on_surface_variant),
    );
    ui.add_space(8.0);
    egui::ScrollArea::horizontal().show(ui, |ui| {
        egui::Grid::new("view_matrix_grid")
            .striped(true)
            .num_columns(5)
            .show(ui, |ui| {
                for h in ["#", "Target View", "Route", "Disposition", "Reason / Notes"] {
                    ui.label(RichText::new(h).strong().color(tokens.on_surface));
                }
                ui.end_row();
                for entry in crate::components::VIEW_DISPOSITIONS {
                    let kind = match entry.disposition {
                        crate::components::ViewDisposition::Implemented => StatusKind::Ok,
                        crate::components::ViewDisposition::Partial
                        | crate::components::ViewDisposition::Deferred => StatusKind::Warning,
                        crate::components::ViewDisposition::Blocked => StatusKind::Error,
                    };
                    ui.label(entry.index.to_string());
                    ui.label(RichText::new(entry.label).color(tokens.on_surface));
                    ui.label(RichText::new(entry.route).monospace());
                    status_indicator(ui, tokens, kind, entry.disposition.label());
                    ui.label(RichText::new(entry.reason).color(tokens.on_surface_variant));
                    ui.end_row();
                }
            });
    });
}

pub fn render_first_time_setup(ui: &mut egui::Ui, tokens: &DesignTokens) {
    ui.heading(RichText::new("First-Time Setup").color(tokens.on_surface));
    ui.add_space(8.0);
    ui.label(RichText::new("Create or select an isolated simulation account.").color(tokens.on_surface));
    ui.label(RichText::new("Simulation capital and risk limits apply; no real funds are used.").color(tokens.on_surface_variant));
    ui.add_space(8.0);
    ui.label(RichText::new("Existing accounts are never overwritten automatically.").color(tokens.on_surface_variant));
    ui.add_space(8.0);
    ui.label(RichText::new("Confirm explicitly before starting simulation.").color(tokens.on_surface_variant));
    ui.add_space(8.0);
    ui.label(RichText::new("Offline sources only: no network adapter, no credential collection, no model download.").color(tokens.on_surface_variant));
    ui.add_space(8.0);
    ui.label(RichText::new("Onboarding does not trigger automatic strategy selection or replay execution.").color(tokens.on_surface_variant));
    ui.add_space(8.0);
    ui.label(RichText::new("Broker settings are permanently read-only. Live trading is disabled.").color(tokens.on_surface_variant));
}

pub fn render_live_trading_authorization(ui: &mut egui::Ui, tokens: &DesignTokens) {
    ui.heading(RichText::new("Live Trading Authorization").color(tokens.on_surface));
    ui.add_space(8.0);
    ui.label(RichText::new("LIVE TRADING UNAVAILABLE").color(tokens.on_surface));
    ui.add_space(8.0);
    ui.label(RichText::new("Broker integration, strategy validation, and regulatory prerequisites are unfinished.").color(tokens.on_surface_variant));
    ui.label(RichText::new("No activation control can enable real trading.").color(tokens.on_surface_variant));
}

pub fn render_emergency_recovery(
    ui: &mut egui::Ui,
    tokens: &DesignTokens,
    risk: &RiskStateView,
    snapshot: Option<&AccountSnapshot>,
    history: Option<&FinancialHistory>,
) {
    ui.heading(RichText::new("Emergency Stop and Recovery").color(tokens.on_surface));
    ui.add_space(8.0);
    ui.label(RichText::new(format!("Lock requested: {}", risk.emergency_lock)).color(tokens.on_surface));
    ui.label(RichText::new(format!("Lock persisted: {}", risk.emergency_lock)).color(tokens.on_surface));
    match history {
        Some(h) => {
            let active = h
                .entries
                .iter()
                .filter(|e| matches!(e.state.as_str(), "Accepted" | "PartiallyFilled"))
                .count();
            let unresolved = h
                .entries
                .iter()
                .filter(|e| e.state == "Unknown")
                .count();
            ui.label(
                RichText::new(format!("Active orders remaining: {active}"))
                    .color(tokens.on_surface),
            );
            ui.label(
                RichText::new(format!("Unresolved orders: {unresolved}"))
                    .color(if unresolved > 0 { tokens.error } else { tokens.on_surface }),
            );
        }
        None => {
            ui.label(RichText::new("Cancellation status: Unavailable").color(tokens.on_surface_variant));
            ui.label(RichText::new("Unresolved orders: Unavailable").color(tokens.on_surface_variant));
        }
    }
    ui.label(RichText::new(format!("Remaining positions: {}", risk.positions_count)).color(tokens.on_surface));
    let recovery = if risk.emergency_lock {
        "latched"
    } else if risk.recovery_blocked {
        "blocked"
    } else {
        "clear"
    };
    ui.label(RichText::new(format!("Recovery status: {recovery}")).color(tokens.on_surface));
    if let Some(snap) = snapshot {
        financial_value(ui, tokens, "Position cost basis (exposure)", snap.position_cost_basis);
        financial_value(ui, tokens, "Reserved funds", snap.reserved_funds);
    } else {
        ui.label(RichText::new("Outstanding exposure: Unavailable").color(tokens.on_surface_variant));
    }
    ui.add_space(8.0);
    ui.label(RichText::new("Authorized unlock requires explicit operator confirmation and is validated by the backend; it is never automatic.").color(tokens.on_surface_variant));
    ui.label(RichText::new("An active lock does not imply the account is safe or exposure is closed.").color(tokens.on_surface_variant));
}

/// Audit records screen with optional order-ID/text filter and pressure row cap (`V6-26`/`V6-30`).
pub fn render_audit_records_filtered(
    ui: &mut egui::Ui,
    tokens: &DesignTokens,
    audit: Option<&hft_app::ActivityAndAuditEvents>,
    order_filter: &mut String,
    max_rows: usize,
) {
    ui.heading(RichText::new("Audit records").color(tokens.on_surface));
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.label("Search by order ID / type:");
        ui.add(egui::TextEdit::singleline(order_filter).char_limit(128));
        if !order_filter.is_empty() && ui.button("Clear").clicked() {
            order_filter.clear();
        }
    });
    ui.add_space(6.0);
    match audit {
        None => {
            empty_state(
                ui,
                tokens,
                "Audit records unavailable",
                "Activity and audit events have not been read from the control service.",
            );
        }
        Some(events) => {
            let needle = order_filter.trim().to_ascii_lowercase();
            let filtered_audit: Vec<_> = events
                .audit_events
                .iter()
                .filter(|ev| {
                    needle.is_empty()
                        || ev.id.to_string().contains(&needle)
                        || ev.event_type.to_ascii_lowercase().contains(&needle)
                        || ev.classification.to_ascii_lowercase().contains(&needle)
                })
                .take(max_rows)
                .collect();
            let filtered_activity: Vec<_> = events
                .activity
                .iter()
                .rev()
                .filter(|ev| {
                    needle.is_empty()
                        || ev.title.to_ascii_lowercase().contains(&needle)
                        || ev
                            .detail
                            .as_deref()
                            .is_some_and(|d| d.to_ascii_lowercase().contains(&needle))
                })
                .take(max_rows.min(25))
                .collect();
            ui.label(
                RichText::new(format!(
                    "Activity events: {}   Audit events: {} (showing up to {max_rows})",
                    events.activity.len(),
                    events.audit_events.len()
                ))
                .color(tokens.on_surface),
            );
            if events.dropped_event_count > 0 {
                ui.label(
                    RichText::new(format!("Dropped events: {}", events.dropped_event_count))
                        .color(tokens.warning),
                );
            }
            ui.add_space(8.0);
            if !filtered_audit.is_empty() {
                // Pinned headers stay outside the vertical scroll area; only
                // the visible audit row window is laid out each frame.
                ui.label(RichText::new("Audit trail").strong().color(tokens.on_surface));
                ui.label(
                    RichText::new("ID | Event type | Classification")
                        .strong()
                        .color(tokens.on_surface),
                );
                egui::ScrollArea::vertical()
                    .id_salt("audit_trail_scroll")
                    .show_rows(
                        ui,
                        AUDIT_TRAIL_ROW_HEIGHT,
                        filtered_audit.len(),
                        |ui, row_range| {
                            let row_width = ui.available_width();
                            for row in row_range {
                                let ev = filtered_audit[row];
                                table_row(
                                    ui,
                                    egui::vec2(row_width, AUDIT_TRAIL_ROW_HEIGHT),
                                    ("audit_trail_row", row),
                                    false,
                                    |row_ui| {
                                        table_cell(
                                            row_ui,
                                            egui::vec2(row_width, AUDIT_TRAIL_ROW_HEIGHT),
                                            ("audit_trail_cell", row),
                                            |cell_ui| {
                                                cell_ui.add(
                                                    egui::Label::new(
                                                        RichText::new(format!(
                                                            "{} | {} | {}",
                                                            ev.id,
                                                            ev.event_type,
                                                            ev.classification
                                                        ))
                                                        .color(tokens.on_surface_variant),
                                                    )
                                                    .extend(),
                                                );
                                            },
                                        );
                                    },
                                );
                            }
                        },
                    );
            }
            if !filtered_activity.is_empty() {
                ui.add_space(8.0);
                ui.label(RichText::new("Recent activity").strong().color(tokens.on_surface));
                for ev in &filtered_activity {
                    ui.label(
                        RichText::new(format!("{} | {} | {:?}", ev.timestamp_ms, ev.title, ev.kind))
                            .color(tokens.on_surface_variant),
                    );
                }
            }
            if filtered_audit.is_empty() && filtered_activity.is_empty() {
                empty_state(
                    ui,
                    tokens,
                    "No matching records",
                    "No audit or activity events match the current filter in this session.",
                );
            }
        }
    }
}

/// Audit records screen (V19): traces order events through the order-scoped
/// audit filter. Only safe event summaries are exposed; no raw journal
/// payloads are loaded and no unrelated accounts are searched.
pub fn render_audit_records(
    ui: &mut egui::Ui,
    tokens: &DesignTokens,
    audit: Option<&hft_app::ActivityAndAuditEvents>,
) {
    let mut empty_filter = String::new();
    render_audit_records_filtered(ui, tokens, audit, &mut empty_filter, 200);
}

/// Read-only view model for one bi-temporal local news/filings entry (`V6-41`/`V6-45`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewsRecordView {
    pub record_id: String,
    pub source: String,
    pub published_at_utc: String,
    pub observed_at_utc: String,
    pub supersedes_record_id: Option<String>,
    pub quarantined: bool,
    pub quarantine_reason: Option<String>,
    pub text_preview: String,
}

/// Bounded offline JSONL cache for `Financial News` (`V6-45`, `PROVIDERS_OFF`).
#[derive(Clone, Debug, Default)]
pub struct FinancialNewsCache {
    pub records: Vec<NewsRecordView>,
    pub loaded: bool,
    pub error: Option<String>,
}

impl FinancialNewsCache {
    pub fn refresh(&mut self, path: &str, max_rows: usize) {
        self.records.clear();
        self.loaded = true;
        let p = std::path::Path::new(path);
        if !p.is_file() {
            self.error = Some(format!(
                "No local bi-temporal news file at {path} (PROVIDERS_OFF; zero network fetch)."
            ));
            return;
        }
        let Ok(meta) = p.metadata() else {
            self.error = Some(format!("Unable to inspect local news file {path}."));
            return;
        };
        if meta.len() > 262_144 {
            self.error = Some(
                "Local news file exceeds 256 KiB bound; refused to preserve 8 GB RAM headroom."
                    .to_string(),
            );
            return;
        }
        let Ok(raw) = std::fs::read_to_string(p) else {
            self.error = Some(format!("Unable to read local news file {path}."));
            return;
        };
        self.error = None;
        for (idx, line) in raw.lines().enumerate().take(max_rows) {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            match serde_json::from_str::<serde_json::Value>(trimmed) {
                Ok(v) => {
                    let record_id = v.get("record_id").and_then(|x| x.as_str());
                    let published = v.get("published_at_utc").and_then(|x| x.as_str());
                    let observed = v.get("observed_at_utc").and_then(|x| x.as_str());
                    let quarantined_opt = v.get("quarantined").and_then(|x| x.as_bool());
                    let schema_valid = record_id.is_some()
                        && published.is_some()
                        && observed.is_some()
                        && quarantined_opt.is_some();
                    let preview: String = v
                        .get("text")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .chars()
                        .take(120)
                        .collect();
                    let (quarantined, quarantine_reason) = if schema_valid {
                        (
                            quarantined_opt.unwrap_or(true),
                            v.get("quarantine_reason")
                                .and_then(|x| x.as_str())
                                .map(|s| s.to_string()),
                        )
                    } else {
                        (true, Some("MALFORMED_SCHEMA".to_string()))
                    };
                    self.records.push(NewsRecordView {
                        record_id: record_id.unwrap_or("unknown").to_string(),
                        source: v
                            .get("source")
                            .and_then(|x| x.as_str())
                            .unwrap_or("unknown")
                            .to_string(),
                        published_at_utc: published.unwrap_or("Unavailable").to_string(),
                        observed_at_utc: observed.unwrap_or("Unavailable").to_string(),
                        supersedes_record_id: v
                            .get("supersedes_record_id")
                            .and_then(|x| x.as_str())
                            .map(|s| s.to_string()),
                        quarantined,
                        quarantine_reason,
                        text_preview: preview,
                    });
                }
                Err(_) => {
                    self.records.push(NewsRecordView {
                        record_id: format!("malformed-line-{}", idx + 1),
                        source: "corrupt-jsonl".to_string(),
                        published_at_utc: "Unavailable".to_string(),
                        observed_at_utc: "Unavailable".to_string(),
                        supersedes_record_id: None,
                        quarantined: true,
                        quarantine_reason: Some("MALFORMED_JSONL".to_string()),
                        text_preview: String::new(),
                    });
                }
            }
        }
    }
}

/// Read-only bi-temporal financial news & filings screen (`V6-41`/`V6-45`).
pub fn render_financial_news(
    ui: &mut egui::Ui,
    tokens: &DesignTokens,
    cache: &FinancialNewsCache,
) {
    ui.heading(RichText::new("Financial News & Filings (read-only, PROVIDERS_OFF)").color(tokens.on_surface));
    ui.add_space(6.0);
    ui.label(
        RichText::new(
            "Displays locally persisted bi-temporal records only. External feeds are disabled; corrections and quarantined/disputed items are visibly marked.",
        )
        .color(tokens.on_surface_variant),
    );
    ui.add_space(8.0);
    if !cache.loaded {
        empty_state(ui, tokens, "Not loaded", "Click Refresh news to inspect local records.");
        return;
    }
    if let Some(err) = &cache.error {
        empty_state(ui, tokens, "Local news unavailable", err);
        return;
    }
    if cache.records.is_empty() {
        empty_state(ui, tokens, "No news records", "The local JSONL archive is empty.");
        return;
    }
    egui::ScrollArea::horizontal().show(ui, |ui| {
        egui::Grid::new("financial_news_grid")
            .striped(true)
            .num_columns(6)
            .show(ui, |ui| {
                for h in ["ID", "Source", "Published UTC", "Observed UTC", "Status / Correction", "Preview"] {
                    ui.label(RichText::new(h).strong().color(tokens.on_surface));
                }
                ui.end_row();
                for rec in &cache.records {
                    ui.label(RichText::new(rec.record_id.as_str()).monospace());
                    ui.label(rec.source.as_str());
                    ui.label(rec.published_at_utc.as_str());
                    ui.label(rec.observed_at_utc.as_str());
                    if rec.quarantined {
                        let reason = rec.quarantine_reason.as_deref().unwrap_or("QUARANTINED");
                        status_indicator(ui, tokens, StatusKind::Error, &format!("Quarantined: {reason}"));
                    } else if let Some(prev) = &rec.supersedes_record_id {
                        status_indicator(ui, tokens, StatusKind::Warning, &format!("Corrects {prev}"));
                    } else {
                        status_indicator(ui, tokens, StatusKind::Ok, "Observed");
                    }
                    ui.label(RichText::new(rec.text_preview.as_str()).color(tokens.on_surface_variant));
                    ui.end_row();
                }
            });
    });
}

pub fn render_advanced_mode(
    ui: &mut egui::Ui,
    tokens: &DesignTokens,
    risk: &RiskStateView,
    snapshot: &AccountSnapshot,
    market: Option<&GenerationSnapshot>,
    history: Option<&FinancialHistory>,
    activity_count: usize,
) {
    ui.heading(RichText::new("Advanced Mode").color(tokens.on_surface));
    ui.add_space(8.0);
    render_market_status(ui, tokens, market);
    ui.add_space(4.0);
    match history {
        Some(h) => {
            let active = h
                .entries
                .iter()
                .filter(|e| matches!(e.state.as_str(), "Accepted" | "PartiallyFilled"))
                .count();
            let filled = h.entries.iter().filter(|e| e.state == "Filled").count();
            ui.label(
                RichText::new(format!(
                    "Orders: {} total ({active} active, {filled} filled)",
                    h.total_order_count
                ))
                .color(tokens.on_surface),
            );
            financial_value(ui, tokens, "Cumulative fees", h.cumulative_fees);
        }
        None => {
            ui.label(RichText::new("Orders: Unavailable").color(tokens.on_surface_variant));
            ui.label(RichText::new("Fills: Unavailable").color(tokens.on_surface_variant));
        }
    }
    ui.label(
        RichText::new(format!("Positions: {}", snapshot.positions.len()))
            .color(tokens.on_surface),
    );
    ui.label(
        RichText::new(format!("Session state: {:?}", snapshot.session_state))
            .color(tokens.on_surface),
    );
    let feed_label = if snapshot.feed_status.is_empty() {
        "Unavailable"
    } else {
        snapshot.feed_status.as_str()
    };
    ui.label(RichText::new(format!("Feed supervisor: {feed_label}")).color(tokens.on_surface));
    ui.label(
        RichText::new(format!(
            "SQLite health: {:?} (recovery: {:?})",
            snapshot.storage_health, snapshot.recovery_state
        ))
        .color(tokens.on_surface),
    );
    ui.label(
        RichText::new(format!("Simulation activity events: {activity_count}"))
            .color(tokens.on_surface),
    );
    ui.label(
        RichText::new(format!("Processed risk decisions: {}", risk.processed_decision_count))
            .color(tokens.on_surface),
    );
    ui.label(
        RichText::new("Risk rejection reason log: Unavailable")
            .color(tokens.on_surface_variant),
    );
    ui.add_space(8.0);
    ui.label(RichText::new(format!("Live trading enabled: {} (must be false)", risk.live_trading_enabled)).color(tokens.on_surface_variant));
    ui.label(RichText::new("Unimplemented professional features are marked unavailable.").color(tokens.on_surface_variant));
}

/// Render the Qualification dossier screen (KILO-06 / V6-18). Read-only
/// projection of the backend's honest qualification status. Displays
/// gate outcomes, reviewer status, rejected variants, holdout-touch status,
/// calibration disclosure, and fail-closed blocked reasons. Zero execution
/// controls, zero mutation. SIMULATION_ONLY.
pub fn render_qualification(
    ui: &mut egui::Ui,
    tokens: &DesignTokens,
    view: Option<&hft_app::QualificationStatusView>,
) {
    ui.heading(RichText::new("Qualification (read-only, SIMULATION_ONLY)").color(tokens.on_surface));
    ui.add_space(6.0);
    ui.label(
        RichText::new("Offline qualification dossier. No execution authority, no promotion controls.")
            .color(tokens.on_surface_variant),
    );
    ui.add_space(8.0);
    match view {
        Some(v) => {
            ui.label(
                RichText::new(format!("State: {}", v.state)).color(tokens.on_surface),
            );
            ui.label(RichText::new(format!("Status: {}", v.qualification_status)).color(tokens.on_surface));
            ui.label(RichText::new(format!("Qualified strategies: {}", v.qualified_strategy_count)).color(tokens.on_surface));
            ui.label(RichText::new(format!("Registered experiments: {}", v.registered_strategy_count)).color(tokens.on_surface));
            ui.label(RichText::new(format!("Eligible dataset available: {}", v.eligible_dataset_available)).color(tokens.on_surface_variant));
            ui.label(RichText::new(format!("Independent review complete: {}", v.independent_review_complete)).color(tokens.on_surface_variant));
            ui.label(RichText::new(format!("Reason: {}", v.reason)).color(tokens.on_surface_variant));
            if let Some(err) = &v.manifest_load_error {
                ui.label(RichText::new(format!("Projection error: {}", err)).color(tokens.error));
            }
            if !v.experiments.is_empty() {
                ui.add_space(4.0);
                ui.label(RichText::new("Experiments (authoritative V6-18 projection):").color(tokens.on_surface));
                for e in &v.experiments {
                    ui.label(
                        RichText::new(format!(
                            "  [{}] {} — {} (trials: {}, candidate: {})",
                            e.outcome,
                            e.experiment_id,
                            e.reason,
                            e.trial_count,
                            e.candidate_sha256.as_deref().unwrap_or("-")
                        ))
                        .color(tokens.on_surface_variant),
                    );
                    if !e.failed_checks.is_empty() {
                        ui.label(
                            RichText::new(format!("    failed checks: {}", e.failed_checks.join(", ")))
                                .color(tokens.error),
                        );
                    }
                    if let Some(info) = &e.sample_info {
                        let sessions = info.get("session_count").and_then(|x| x.as_u64()).unwrap_or(0);
                        ui.label(
                            RichText::new(format!(
                                "    sessions: {}, trials: {}, sim_only: {}, authorizes_live: {}",
                                sessions,
                                e.trial_count,
                                e.simulation_only,
                                e.authorizes_live_trading
                            ))
                            .color(tokens.on_surface_variant),
                        );
                    }
                }
            }
            ui.add_space(4.0);
            ui.label(RichText::new(format!("Schema: {}", v.schema_version)).color(tokens.on_surface_variant));
            ui.label(RichText::new(format!("Simulation only: {}", v.simulation_only)).color(tokens.on_surface_variant));
            ui.label(RichText::new(format!("Authorizes live trading: {}", v.authorizes_live_trading)).color(tokens.on_surface_variant));
            ui.label(RichText::new(format!("Mutates OMS/risk: {}", v.mutates_oms_or_risk)).color(tokens.on_surface_variant));
        }
        None => {
            ui.label(RichText::new("State: EMPTY").color(tokens.on_surface_variant));
            ui.label(RichText::new("Qualification data has not been loaded yet.").color(tokens.on_surface_variant));
        }
    }
    ui.add_space(8.0);
    ui.label(RichText::new("Unimplemented professional features are marked unavailable.").color(tokens.on_surface_variant));
}

/// Render the AI explanation screen (V6-27). Displays a deterministic
/// Tier 0 template explanation produced from a user-supplied topic and
/// facts. Zero OMS/risk authority, SIMULATION_ONLY, PROVIDERS_OFF default.
pub fn render_ai_explanation(
    ui: &mut egui::Ui,
    tokens: &DesignTokens,
    explanation: Option<&hft_app::ai_provider::Explanation>,
) {
    ui.heading(RichText::new("AI Explanation (read-only, SIMULATION_ONLY, PROVIDERS_OFF)").color(tokens.on_surface));
    ui.add_space(6.0);
    ui.label(
        RichText::new("Deterministic offline template provider (0 MB LLM memory). Output never authorizes live trading and never mutates OMS or risk state.")
            .color(tokens.on_surface_variant),
    );
    ui.add_space(8.0);
    if let Some(exp) = explanation {
        ui.separator();
        ui.add_space(6.0);
        ui.label(RichText::new(format!("Provider: {} ({:?})", exp.provider_id, exp.provider_tier)).color(tokens.on_surface_variant));
        ui.add_space(4.0);
        ui.label(RichText::new(&exp.summary).monospace());
        ui.add_space(4.0);
        if !exp.cited_fields.is_empty() {
            ui.label(RichText::new(format!("Cited fields: {}", exp.cited_fields.join(", "))).color(tokens.on_surface_variant));
        }
        if !exp.caveats.is_empty() {
            ui.label(RichText::new(format!("Caveats: {}", exp.caveats.join("; "))).color(tokens.on_surface_variant));
        }
        if exp.fallback_used {
            ui.label(RichText::new(format!("Fallback used: {}", exp.fallback_reason.as_deref().unwrap_or("unknown"))).color(tokens.on_surface_variant));
        }
        if exp.simulation_only {
            ui.label(RichText::new("Classification: SIMULATION_ONLY").color(tokens.on_surface_variant));
        }
    } else {
        empty_state(ui, tokens, "No explanation yet", "Enter a topic and click Explain in the shell.");
    }
    ui.add_space(8.0);
    ui.label(RichText::new("Unimplemented professional features are marked unavailable.").color(tokens.on_surface_variant));
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_types::Money;
    use eframe::egui::{CentralPanel, Context, Pos2, RawInput, Rect, Shape, vec2};
    use hft_app::{
        AccountSnapshot, DataFreshness, RecoveryState, SessionStatus, StorageHealth,
    };

    fn home_render_text(
        snap: &AccountSnapshot,
        market: Option<&GenerationSnapshot>,
        demo: Option<&OfflineFeedDemoResult>,
    ) -> String {
        let ctx = Context::default();
        let mut text = String::new();
        for _ in 0..3u32 {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 900.0))),
                time: Some(0.016),
                predicted_dt: 0.016,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                CentralPanel::default().show(ui, |ui| {
                    let _ = render_home(
                        ui,
                        &crate::theme::DARK_TOKENS,
                        snap,
                        None,
                        market,
                        None,
                        demo,
                        false,
                        &[],
                    );
                });
            });
            for clipped in &out.shapes {
                if let Shape::Text(ts) = &clipped.shape {
                    text.push_str(ts.galley.text());
                    text.push('\n');
                }
            }
            // The headless harness never uploads textures; consume the delta
            // so epaint's drop check does not panic on newly needed glyphs.
            out.textures_delta.clear();
        }
        text
    }

    fn test_snapshot() -> AccountSnapshot {
        AccountSnapshot {
            schema_version: "1.0".to_string(),
            trading_classification: "SIMULATION_ONLY".to_string(),
            account_id: 424242,
            session_id: 777,
            session_state: SessionStatus::Running,
            generation: 9,
            cash_balance: Some(Money(11_111_100)),
            available_funds: Some(Money(33_333_300)),
            reserved_funds: Some(Money(22_222_200)),
            position_cost_basis: Some(Money(5_000_000)),
            market_value: Some(Money(5_100_000)),
            account_equity: Some(Money(44_444_400)),
            realized_pnl: Some(Money(100_000)),
            unrealized_pnl: Some(Money(200_000)),
            net_pnl: Some(Money(-555_00)),
            gross_pnl: Some(Money(-53_500)),
            fees: Some(Money(2_000)),
            risk_status: "healthy".to_string(),
            emergency_lock: false,
            storage_health: StorageHealth::Healthy,
            recovery_state: RecoveryState::Ready,
            recovery_error: None,
            last_update_ms: 1_700_000_000,
            data_freshness: DataFreshness::Fresh,
            starting_capital: Some(Money(100_000_000)),
            positions: vec![],
            feed_status: "Stopped".to_string(),
        }
    }

    #[test]
    fn home_renders_distinct_balances() {
        let snap = test_snapshot();
        let text = home_render_text(&snap, None, None);
        let cash = crate::format::format_money_inr(snap.cash_balance.unwrap());
        let available = crate::format::format_money_inr(snap.available_funds.unwrap());
        let reserved = crate::format::format_money_inr(snap.reserved_funds.unwrap());
        let equity = crate::format::format_money_inr(snap.account_equity.unwrap());
        let net_pnl = crate::format::format_pnl_inr(snap.net_pnl.unwrap());
        assert!(text.contains("Trading Desk"), "trading desk heading missing");
        assert!(text.contains(&cash), "cash balance missing");
        assert!(text.contains(&available), "available funds missing");
        assert!(text.contains(&reserved), "reserved funds missing");
        assert!(text.contains(&equity), "account equity missing");
        assert!(text.contains(&net_pnl), "net pnl missing");
        assert_ne!(cash, available);
        assert_ne!(available, reserved);
        assert_ne!(reserved, equity);
        assert!(
            text.contains("Market status: Unavailable (no generation snapshot loaded)"),
            "missing market status must render as unavailable, never inferred"
        );
    }

    fn test_bundle() -> GenerationSnapshot {
        GenerationSnapshot {
            schema_version: "1.0".to_string(),
            trading_classification: "SIMULATION_ONLY".to_string(),
            generation: 9,
            market_generation: 3,
            generated_at_ms: 1_700_000_000_000,
            freshness_deadline_ms: Some(1_700_000_005_000),
            data_freshness: DataFreshness::Unknown,
            complete: false,
            mark_bindings: vec![
                ("offline-stream".to_string(), "TCS".to_string()),
                (
                    hft_app::DEMO_MARKET_STREAM_ID.to_string(),
                    "RELIANCE".to_string(),
                ),
            ],
            position_valuations: Vec::new(),
            book_analytics: None,
            account: test_snapshot(),
        }
    }

    #[test]
    fn home_renders_provided_market_status_without_inference() {
        let snap = test_snapshot();
        let bundle = test_bundle();
        let text = home_render_text(&snap, Some(&bundle), None);
        assert!(text.contains("SIMULATION_ONLY"), "classification missing");
        assert!(text.contains("Data freshness: Unknown"), "provided freshness missing");
        assert!(text.contains("Valuation coverage complete: false"), "coverage must stay false/unknown, not fresh");
        assert!(text.contains("1700000005000"), "provided freshness deadline missing");
        assert!(text.contains("offline-stream -> TCS"), "provided binding missing");
        assert!(
            text.contains("hft-app-explicit-demo -> RELIANCE [explicit demo stream]"),
            "explicit demo stream must be labeled, not presented as offline observation"
        );
        assert!(text.contains("Position valuations: none provided"), "empty valuations must be stated");
        assert!(
            text.contains("Book analytics (order book, spread, depth, volatility): Unavailable"),
            "absent book analytics must render as unavailable, never inferred"
        );
        assert!(
            text.contains("Live feed: Unavailable"),
            "no live feed must be stated"
        );
    }

    fn test_analytics() -> BookAnalyticsSnapshot {
        BookAnalyticsSnapshot {
            spread_paise: Some(7),
            mid_price_paise: Some(123_456),
            spread_bps: Some(11),
            bid_depth_qty: Some(250),
            bid_depth_levels: 2,
            ask_depth_qty: Some(90),
            ask_depth_levels: 1,
            imbalance_ratio_bps: Some(-125),
            volatility_rms_bps: Some(42),
            update_rate: Some(2),
            ..BookAnalyticsSnapshot::default()
        }
    }

    fn test_demo() -> OfflineFeedDemoResult {
        OfflineFeedDemoResult {
            schema_version: "test-schema",
            classification: "SIMULATION_ONLY",
            stream_id: "offline-feed-demo".to_string(),
            instrument_id: "RELIANCE".to_string(),
            applied_events: 4,
            book_analytics: test_analytics(),
        }
    }

    #[test]
    fn home_renders_generation_book_analytics_without_invented_bid_ask() {
        let snap = test_snapshot();
        let mut bundle = test_bundle();
        bundle.book_analytics = Some(test_analytics());
        let text = home_render_text(&snap, Some(&bundle), None);
        assert!(text.contains("Book analytics (from generation snapshot):"), "bundle analytics heading missing");
        assert!(text.contains("Mid price: 123456 paise"), "provided mid price missing");
        assert!(text.contains("Spread: 7 paise"), "provided spread missing");
        assert!(text.contains("Spread (bps): 11 bps"), "provided spread bps missing");
        assert!(text.contains("Bid depth: 250 shares across 2 level(s)"), "provided bid depth missing");
        assert!(text.contains("Ask depth: 90 shares across 1 level(s)"), "provided ask depth missing");
        assert!(text.contains("Imbalance ratio: -125 bps"), "provided imbalance missing");
        assert!(text.contains("Volatility (RMS return): 42 bps"), "provided volatility missing");
        assert!(text.contains("Update rate (average events per window): 2"), "provided update rate missing");
        assert!(text.contains("Best bid price: Unavailable"), "unsupported best bid must stay unavailable");
        assert!(text.contains("Best ask price: Unavailable"), "unsupported best ask must stay unavailable");
        assert!(text.contains("Live feed: Unavailable"), "live feed limit must still be stated");
    }

    #[test]
    fn home_renders_offline_feed_demo_result() {
        let snap = test_snapshot();
        let demo = test_demo();
        let text = home_render_text(&snap, None, Some(&demo));
        assert!(text.contains("Stream: offline-feed-demo"), "demo stream missing");
        assert!(text.contains("Instrument: RELIANCE"), "demo instrument missing");
        assert!(text.contains("Applied events: 4"), "demo applied count missing");
        assert!(text.contains("Book analytics (offline feed demo):"), "demo analytics heading missing");
        assert!(text.contains("Spread: 7 paise"), "demo spread missing");
        let text_none = home_render_text(&snap, None, None);
        assert!(text_none.contains("Offline feed demo: not run yet"), "absent demo must be stated, not fabricated");
    }

    fn test_history() -> FinancialHistory {
        let entry = |order_id: u64, state: &str, qty: i64, filled: i64| FinancialHistoryEntry {
            order_id,
            symbol: "RELIANCE".to_string(),
            side: "Buy".to_string(),
            price: core_types::Price(2500_00),
            qty: core_types::Qty(qty),
            filled_qty: core_types::Qty(filled),
            state: state.to_string(),
            reserved_capital: Money(0),
            created_at_ns: 1,
            updated_at_ns: 2,
        };
        FinancialHistory {
            schema_version: "1".to_string(),
            trading_classification: "SIMULATION_ONLY".to_string(),
            account_id: 1,
            session_id: 1,
            generated_at_ms: 0,
            total_order_count: 3,
            entries: vec![
                entry(1, "Filled", 100, 100),
                entry(2, "Unknown", 10, 0),
                entry(3, "Accepted", 10, 4),
            ],
            starting_capital: Some(Money(1_000_000)),
            cash_balance: Some(Money(1_000_000)),
            realized_pnl: Some(Money::ZERO),
            cumulative_fees: Some(Money::ZERO),
            positions: vec![],
        }
    }

    fn orders_render_text(
        history: &FinancialHistory,
        filter: OrderFilter,
        selected: Option<u64>,
    ) -> String {
        let ctx = Context::default();
        let snap = test_snapshot();
        let mut filter = filter;
        let mut selected = selected;
        let mut text = String::new();
        for _ in 0..3u32 {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 900.0))),
                time: Some(0.016),
                predicted_dt: 0.016,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                CentralPanel::default().show(ui, |ui| {
                    let _ = render_orders(
                        ui,
                        &crate::theme::DARK_TOKENS,
                        Some(history),
                        &snap,
                        None,
                        &mut filter,
                        &mut selected,
                        false,
                        None,
                    );
                });
            });
            for clipped in &out.shapes {
                if let Shape::Text(ts) = &clipped.shape {
                    text.push_str(ts.galley.text());
                    text.push('\n');
                }
            }
            out.textures_delta.clear();
        }
        text
    }

    #[test]
    fn order_filters_never_treat_unknown_as_active_or_completed() {
        assert!(OrderFilter::Active.matches("Accepted"));
        assert!(OrderFilter::Active.matches("PartiallyFilled"));
        assert!(!OrderFilter::Active.matches("Unknown"));
        assert!(!OrderFilter::Completed.matches("Unknown"));
        assert!(!OrderFilter::Canceled.matches("Unknown"));
        assert!(OrderFilter::Unresolved.matches("Unknown"));
    }

    #[test]
    fn orders_view_marks_unknown_unresolved_and_shows_checked_remaining() {
        let hist = test_history();
        let text = orders_render_text(&hist, OrderFilter::Unresolved, Some(2));
        assert!(text.contains("Unknown"));
        assert!(text.contains("reconciliation is required"));
        let text = orders_render_text(&hist, OrderFilter::Active, Some(3));
        assert!(text.contains("Accepted"));
        assert!(text.contains("Remaining: 6"), "remaining must be qty minus filled");
        assert!(!text.contains("Unresolved order"), "accepted order must not be marked unresolved");
    }

    fn large_history(order_count: usize) -> FinancialHistory {
        let mut hist = test_history();
        hist.total_order_count = order_count;
        hist.entries = (0..order_count)
            .map(|index| FinancialHistoryEntry {
                order_id: index as u64 + 1,
                symbol: "RELIANCE".to_string(),
                side: "Buy".to_string(),
                price: core_types::Price(2500_00),
                qty: core_types::Qty(10),
                filled_qty: core_types::Qty(0),
                state: "Accepted".to_string(),
                reserved_capital: Money(0),
                created_at_ns: 1,
                updated_at_ns: 2,
            })
            .collect();
        hist
    }

    #[test]
    fn orders_table_virtualizes_five_hundred_order_history_with_pinned_header() {
        let hist = large_history(500);
        assert_eq!(hist.entries.len(), 500);
        let text = orders_render_text(&hist, OrderFilter::All, None);
        for header in [
            "ID",
            "Instrument",
            "Side",
            "Qty",
            "Filled",
            "Remaining",
            "Price",
            "Status",
        ] {
            assert!(text.contains(header), "pinned orders header missing {header}");
        }
        let rendered_rows = text.matches("RELIANCE").count();
        assert!(rendered_rows > 0, "no order rows rendered");
        assert!(
            rendered_rows < 500,
            "show_rows must render a bounded window, rendered {rendered_rows} of 500 orders"
        );
        assert!(
            text.contains("No open positions"),
            "sections after the virtualized table must still render"
        );
    }

    #[test]
    fn returns_history_virtualizes_five_hundred_orders_with_pinned_header() {
        let snap = test_snapshot();
        let hist = large_history(500);
        let text = collect_last_frame_ui_text(|ui| {
            render_returns(ui, &crate::theme::DARK_TOKENS, &snap, Some(&hist));
        });
        assert!(text.contains("Total orders: 500"));
        assert!(text.contains("Order | Instrument | Side | Qty | Filled | State"));
        let rendered_rows = text.matches("RELIANCE").count();
        assert!(rendered_rows > 0, "no return history rows rendered");
        assert!(
            rendered_rows < 500,
            "show_rows must render a bounded window, rendered {rendered_rows} of 500 history rows"
        );
    }

    fn large_audit_events(count: i64) -> hft_app::ActivityAndAuditEvents {
        hft_app::ActivityAndAuditEvents {
            activity: Vec::new(),
            audit_events: (1..=count)
                .map(|id| hft_app::AuditEventView {
                    id,
                    event_type: "AUDIT_EVT".to_string(),
                    payload: String::new(),
                    classification: "SIMULATION_ONLY".to_string(),
                })
                .collect(),
            dropped_event_count: 0,
        }
    }

    #[test]
    fn audit_trail_virtualizes_two_hundred_events_with_pinned_header() {
        let audit = large_audit_events(200);
        assert_eq!(audit.audit_events.len(), 200);
        let mut filter = String::new();
        let text = collect_last_frame_ui_text(|ui| {
            render_audit_records_filtered(
                ui,
                &crate::theme::DARK_TOKENS,
                Some(&audit),
                &mut filter,
                200,
            );
        });
        assert!(text.contains("Audit trail"), "pinned audit header missing");
        assert!(text.contains("ID | Event type | Classification"));
        assert!(text.contains("Audit events: 200 (showing up to 200)"));
        let rendered_rows = text.matches("AUDIT_EVT").count();
        assert!(rendered_rows > 0, "no audit rows rendered");
        assert!(
            rendered_rows < 200,
            "show_rows must render a bounded window, rendered {rendered_rows} of 200 audit events"
        );
    }

    fn test_risk() -> RiskStateView {
        RiskStateView {
            schema_version: "1.0".to_string(),
            trading_classification: "SIMULATION_ONLY".to_string(),
            account_id: 424242,
            session_id: 777,
            emergency_lock: false,
            recovery_blocked: false,
            risk_status: "healthy".to_string(),
            cash_balance: Some(Money(11_111_100)),
            available_funds: Some(Money(33_333_300)),
            reserved_funds: Some(Money(22_222_200)),
            realized_pnl: Some(Money(100_000)),
            daily_pnl: Some(Money(0)),
            cumulative_fees: Some(Money(2_000)),
            max_peak_equity: Some(Money(44_444_400)),
            max_capital: Money(100_000_000),
            max_order_size: Money(10_000_000),
            max_position_exposure: Money(50_000_000),
            max_daily_loss: Money(5_000_000),
            max_drawdown: Money(10_000_000),
            max_mtm_drawdown: Money(10_000_000),
            max_mark_age_ms: 5_000,
            stale_data_threshold_ms: 5_000,
            max_order_rate_per_sec: 10,
            live_trading_enabled: false,
            processed_decision_count: 17,
            positions_count: 2,
        }
    }

    fn collect_ui_text(mut draw: impl FnMut(&mut egui::Ui)) -> String {
        let ctx = Context::default();
        let mut text = String::new();
        for _ in 0..3u32 {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 900.0))),
                time: Some(0.016),
                predicted_dt: 0.016,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                CentralPanel::default().show(ui, |ui| draw(ui));
            });
            for clipped in &out.shapes {
                if let Shape::Text(ts) = &clipped.shape {
                    text.push_str(ts.galley.text());
                    text.push('\n');
                }
            }
            out.textures_delta.clear();
        }
        text
    }

    fn collect_last_frame_ui_text(mut draw: impl FnMut(&mut egui::Ui)) -> String {
        let ctx = Context::default();
        let mut last = String::new();
        for _ in 0..3u32 {
            last.clear();
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 900.0))),
                time: Some(0.016),
                predicted_dt: 0.016,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                CentralPanel::default().show(ui, |ui| draw(ui));
            });
            for clipped in &out.shapes {
                if let Shape::Text(ts) = &clipped.shape {
                    last.push_str(ts.galley.text());
                    last.push('\n');
                }
            }
            out.textures_delta.clear();
        }
        last
    }

    #[test]
    fn emergency_recovery_shows_authoritative_counts_and_falls_back_when_absent() {
        let risk = test_risk();
        let snap = test_snapshot();
        let hist = test_history();
        let loaded = collect_ui_text(|ui| {
            render_emergency_recovery(ui, &crate::theme::DARK_TOKENS, &risk, Some(&snap), Some(&hist));
        });
        assert!(loaded.contains("Active orders remaining: 1"));
        assert!(loaded.contains("Unresolved orders: 1"));
        assert!(loaded.contains("Position cost basis (exposure)"));

        let missing = collect_ui_text(|ui| {
            render_emergency_recovery(ui, &crate::theme::DARK_TOKENS, &risk, None, None);
        });
        assert!(missing.contains("Cancellation status: Unavailable"));
        assert!(missing.contains("Unresolved orders: Unavailable"));
        assert!(missing.contains("Outstanding exposure: Unavailable"));
    }

    #[test]
    fn advanced_mode_and_connections_render_real_backend_state() {
        let risk = test_risk();
        let mut snap = test_snapshot();
        snap.feed_status = "BookReady { generation: 3 }".to_string();
        let hist = test_history();
        let adv = collect_ui_text(|ui| {
            render_advanced_mode(ui, &crate::theme::DARK_TOKENS, &risk, &snap, None, Some(&hist), 5);
        });
        assert!(adv.contains("Orders: 3 total (1 active, 1 filled)"));
        assert!(adv.contains("SQLite health: Healthy (recovery: Ready)"));
        assert!(adv.contains("Feed supervisor: BookReady { generation: 3 }"));
        assert!(adv.contains("Simulation activity events: 5"));
        assert!(adv.contains("Processed risk decisions: 17"));
        assert!(adv.contains("Risk rejection reason log: Unavailable"));

        let conn = collect_ui_text(|ui| {
            render_connections(ui, &crate::theme::DARK_TOKENS, &snap, None, "data", &risk);
        });
        assert!(conn.contains("Feed supervisor: BookReady { generation: 3 }"));
    }

    #[test]
    fn caches_waterfall_filtered_audit_and_view_matrix_render_cleanly() {
        let mut news = FinancialNewsCache::default();
        let tmp = std::env::temp_dir().join("tide-ui-news-test.jsonl");
        std::fs::write(
            &tmp,
            "{\"record_id\":\"n1\",\"source\":\"wire\",\"published_at_utc\":\"2026-04-01T09:00:00Z\",\"observed_at_utc\":\"2026-04-01T09:01:00Z\",\"quarantined\":false,\"text\":\"ok\"}\n{bad-json\n",
        )
        .unwrap();
        news.refresh(tmp.to_str().unwrap(), 10);
        let _ = std::fs::remove_file(&tmp);
        assert!(news.loaded);
        assert_eq!(news.records.len(), 2);
        assert!(news.records[1].quarantined);

        let exp = ExperimentRegistryCache::default();
        let snap = test_snapshot();
        let hist = test_history();
        let mut filter = String::new();
        let text = collect_ui_text(|ui| {
            render_pnl_waterfall(ui, &crate::theme::DARK_TOKENS, &snap, Some(&hist));
            render_experiment_registry_cached(ui, &crate::theme::DARK_TOKENS, &exp);
            render_financial_news(ui, &crate::theme::DARK_TOKENS, &news);
            render_audit_records_filtered(ui, &crate::theme::DARK_TOKENS, None, &mut filter, 10);
            render_view_matrix(ui, &crate::theme::DARK_TOKENS);
        });
        assert!(text.contains("P&L Waterfall"));
        assert!(text.contains("Financial News & Filings"));
        assert!(text.contains("View Disposition Matrix (22 Targets)"));
    }

    #[test]
    fn pt15_pnl_waterfall_renders_unavailable_without_history_fallback() {
        let mut snap = test_snapshot();
        snap.gross_pnl = None;
        snap.realized_pnl = None;
        snap.unrealized_pnl = None;
        snap.fees = None;
        snap.net_pnl = None;
        let mut hist = test_history();
        hist.realized_pnl = Some(Money(999_900));
        hist.cumulative_fees = Some(Money(12_300));
        let text = collect_last_frame_ui_text(|ui| {
            render_pnl_waterfall(ui, &crate::theme::DARK_TOKENS, &snap, Some(&hist));
        });
        assert!(text.contains("Gross P&L (hypothetical)"));
        assert!(text.contains("Realized P&L (hypothetical)"));
        assert!(text.contains("Unrealized P&L (hypothetical)"));
        assert!(text.contains("Cumulative Fees"));
        assert!(text.contains("Net P&L (hypothetical)"));
        assert_eq!(text.matches("Unavailable").count(), 5);
        assert!(!text.contains("9,999.00"));
        assert!(!text.contains("123.00"));
    }

    #[test]
    fn pt15_pnl_waterfall_shows_exact_gross_realized_unrealized_fees_and_net() {
        let mut snap = test_snapshot();
        snap.starting_capital = Some(Money(100_000));
        snap.realized_pnl = Some(Money(600));
        snap.unrealized_pnl = Some(Money(250));
        snap.fees = Some(Money(400));
        snap.net_pnl = Some(Money(850));
        snap.gross_pnl = Some(Money(1_250));
        let text = collect_last_frame_ui_text(|ui| {
            render_pnl_waterfall(ui, &crate::theme::DARK_TOKENS, &snap, None);
        });
        let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        for (label, expected) in [
            ("Starting Capital", crate::format::format_money_inr(Money(100_000))),
            ("Gross P&L (hypothetical)", crate::format::format_pnl_inr(Money(1_250))),
            ("Realized P&L (hypothetical)", crate::format::format_pnl_inr(Money(600))),
            ("Unrealized P&L (hypothetical)", crate::format::format_pnl_inr(Money(250))),
            ("Cumulative Fees", crate::format::format_money_inr(Money(400))),
            ("Net P&L (hypothetical)", crate::format::format_pnl_inr(Money(850))),
        ] {
            let pos = lines
                .iter()
                .position(|&l| l == label)
                .unwrap_or_else(|| panic!("missing row label {label} in {lines:?}"));
            assert_eq!(
                lines.get(pos + 1).copied(),
                Some(expected.as_str()),
                "row {label} value mismatch in {lines:?}"
            );
        }
    }

    #[test]
    fn pt15_pnl_parity_from_control_service_ledger() {
        use hft_app::{AppConfig, ControlCommand, ControlResponse, ControlService};
        let dir = std::env::temp_dir().join(format!("tide-pt15-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let _ = std::fs::create_dir_all(&dir);
        let cfg = AppConfig {
            data_dir: dir.display().to_string(),
            journal_path: dir.join("pt15.sqlite").display().to_string(),
            emergency_lock_path: dir.join("pt15.lock").display().to_string(),
            demo_capital: core_types::Money(100_000_000),
            ..AppConfig::default()
        };
        let mut svc = ControlService::open(cfg).expect("open");
        svc.handle_command(ControlCommand::StartSimulation, 1_000).expect("start");
        let resp = svc.handle_command(ControlCommand::RunDemoScenario, 2_000).expect("demo");
        assert!(matches!(resp, ControlResponse::DemoScenario(_)));
        let snap = svc.account_snapshot(2_000);
        let text = collect_last_frame_ui_text(|ui| {
            render_pnl_waterfall(ui, &crate::theme::DARK_TOKENS, &snap, None);
        });
        let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        for (label, expected) in [
            ("Starting Capital", crate::format::format_money_inr(core_types::Money(100_000_000))),
            ("Gross P&L (hypothetical)", crate::format::format_pnl_inr(core_types::Money(0))),
            ("Realized P&L (hypothetical)", crate::format::format_pnl_inr(core_types::Money(0))),
            ("Unrealized P&L (hypothetical)", crate::format::format_pnl_inr(core_types::Money(-2_000))),
            ("Cumulative Fees", crate::format::format_money_inr(core_types::Money(2_000))),
            ("Net P&L (hypothetical)", crate::format::format_pnl_inr(core_types::Money(-2_000))),
        ] {
            let pos = lines.iter().position(|&l| l == label).unwrap_or_else(|| panic!("missing {label}"));
            assert_eq!(lines.get(pos + 1).copied(), Some(expected.as_str()), "mismatch {label}");
        }
        drop(svc);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
