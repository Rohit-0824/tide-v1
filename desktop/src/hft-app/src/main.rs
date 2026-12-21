#![forbid(unsafe_code)]

//! Thin CLI over the Application Control Service (`hft_app` library).
//! All operations route through `ControlService` (or the standalone
//! config validator for `validate-config`, which must not open the
//! journal). Legacy commands `validate-config`, `status`,
//! `simulate-demo`, and `emergency-stop` keep their names and JSON
//! shapes; `status` now reports real ledger values from the snapshot
//! instead of `None`, and carries the full snapshot additively.

use clap::{Parser, Subcommand};
use core_types::{Price, Qty};
use hft_app::{
    current_timestamp_ms, format_money_option_inr, load_config, AccountSnapshot, AppError,
    ControlCommand, ControlResponse, DemoResult, SessionState, DEFAULT_CONFIG_PATH,
};
use hft_app::auth::{AuthError, Passphrase, SessionCapability};
use hft_app::authenticated_control::AuthenticatedControlService;
use risk_engine::RiskConfig;
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Serialize)]
struct StatusOutput {
    schema_version: &'static str,
    classification: &'static str,
    account_id: u64,
    trading_classification: &'static str,
    session: SessionState,
    persisted_session_state: Option<SessionState>,
    emergency_locked: bool,
    config_valid: bool,
    risk_config: RiskConfig,
    cash: Option<i64>,
    available_funds: Option<i64>,
    reserved_funds: Option<i64>,
    positions: Vec<String>,
    account_equity: Option<i64>,
    net_pnl: Option<i64>,
    recovery_status: String,
    storage_health: String,
    snapshot: AccountSnapshot,
}

#[derive(Parser)]
#[command(
    name = "hft-app",
    version,
    about = "Vajra Autonomous Trading — Application Control Service + CLI"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,

    /// Legacy CLI configuration, with paths relative to the working directory.
    #[arg(long, global = true, conflicts_with = "desktop_config")]
    config: Option<PathBuf>,

    /// Existing native desktop configuration, with paths relative to its folder.
    #[arg(long, global = true, conflicts_with = "config")]
    desktop_config: Option<PathBuf>,
}

enum ConfigInput {
    Legacy(PathBuf),
    Desktop(PathBuf),
}

impl ConfigInput {
    fn load(&self) -> Result<hft_app::AppConfig, AppError> {
        match self {
            Self::Legacy(path) => load_config(path),
            Self::Desktop(path) => hft_app::load_desktop_account_config(path),
        }
    }
}

#[derive(Subcommand)]
enum Commands {
    /// Enroll the Windows owner with a hidden local passphrase prompt.
    EnrollOwner,
    /// Write a new verified SQLite snapshot; refuses existing destinations.
    Backup { #[arg(long)] destination: std::path::PathBuf },
    /// Validate a closed backup and restore into a separate new database.
    RestoreBackup { #[arg(long)] backup: std::path::PathBuf, #[arg(long)] destination: std::path::PathBuf },
    /// Inspect a verified CSV replay on an idle, flat paper account.
    ReplayInspect {
        #[arg(long)]
        manifest: std::path::PathBuf,
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..=1000))]
        batches: u32,
    },
    ValidateConfig {
        #[arg(long, help = "Output machine-readable JSON")]
        json: bool,
    },
    Status {
        #[arg(long, help = "Output machine-readable JSON")]
        json: bool,
    },
    SimulateDemo {
        #[arg(long, help = "Output machine-readable JSON")]
        json: bool,
    },
    EmergencyStop {
        #[arg(long, help = "Output machine-readable JSON")]
        json: bool,
    },
    Snapshot {
        #[arg(long, help = "Output machine-readable JSON")]
        json: bool,
    },
    PauseSimulation {
        #[arg(long, help = "Output machine-readable JSON")]
        json: bool,
    },
    ResumeSimulation {
        #[arg(long, help = "Output machine-readable JSON")]
        json: bool,
    },
    StopSimulation {
        #[arg(long, help = "Output machine-readable JSON")]
        json: bool,
    },
    History {
        #[arg(
            long,
            default_value_t = 50,
            help = "Maximum entries to return (bounded)"
        )]
        limit: usize,
        #[arg(long, help = "Output machine-readable JSON")]
        json: bool,
    },
    RiskState {
        #[arg(long, help = "Output machine-readable JSON")]
        json: bool,
    },
    Activity {
        #[arg(
            long,
            default_value_t = 50,
            help = "Maximum events to return (bounded)"
        )]
        limit: usize,
        #[arg(long, help = "Output machine-readable JSON")]
        json: bool,
    },
    OfflineFeedDemo {
        #[arg(long, help = "Output machine-readable JSON")]
        json: bool,
    },
    ReduceOnlyExit {
        #[arg(long)]
        key: String,
        #[arg(long)]
        symbol: String,
        #[arg(long)]
        price: i64,
        #[arg(long)]
        qty: i64,
        #[arg(long, help = "Output machine-readable JSON")]
        json: bool,
    },
    UnlockEmergency {
        #[arg(long)]
        reason: String,
        #[arg(long, help = "Explicitly assert local operator authorization")]
        operator_authorized: bool,
        #[arg(long, help = "Output machine-readable JSON")]
        json: bool,
    },
}

struct CliService {
    config: hft_app::AppConfig,
    gate: AuthenticatedControlService,
    capability: SessionCapability,
}
impl CliService {
    fn handle_command_now(&mut self, command: ControlCommand) -> Result<ControlResponse, AppError> {
        self.gate.command(Some(&self.capability), command)
    }
    fn unlock(&mut self, reason: String) -> Result<ControlResponse, AppError> {
        let password = prompt("Re-enter owner passphrase: ")?;
        let (renewed, outcome) = self.gate.unlock_emergency(&self.capability, password, reason)?;
        self.capability = renewed;
        outcome
    }
}
impl Drop for CliService {
    fn drop(&mut self) { let _ = self.gate.logout(&self.capability); }
}
fn prompt(label: &str) -> Result<Passphrase, AppError> {
    Ok(Passphrase::new(rpassword::prompt_password(label)?))
}
fn open_service(config_path: &ConfigInput) -> Result<CliService, AppError> {
    let config = config_path.load()?;
    let mut gate = AuthenticatedControlService::open_monitored(config.clone())?;
    let capability = gate.login(prompt("Owner passphrase: ")?)?;
    Ok(CliService { config, gate, capability })
}
fn enroll_owner(config_path: &ConfigInput) -> Result<(), AppError> {
    let config = config_path.load()?;
    let mut gate = AuthenticatedControlService::open_monitored(config)?;
    let password = prompt("Choose owner passphrase: ")?;
    let confirmation = prompt("Confirm owner passphrase: ")?;
    gate.enroll(password, confirmation)?;
    println!("Owner profile created. Sign in to access the workstation.");
    Ok(())
}

fn cmd_replay_inspect(config_path: &ConfigInput, manifest: &Path, batches: u32) -> Result<(), AppError> {
    let mut svc = open_service(config_path)?;
    svc.handle_command_now(ControlCommand::Replay(hft_app::ReplayCommand::LoadManifest(
        std::path::absolute(manifest)?,
    )))?;
    for _ in 0..batches {
        let ControlResponse::Replay(Some(view)) =
            svc.handle_command_now(ControlCommand::Replay(hft_app::ReplayCommand::Step))?
        else {
            return Err(AppError::Internal("unexpected replay response".into()));
        };
        println!("{}", serde_json::to_string(&view)?);
        if view.state == market_data::replay::ReplayState::Finished {
            break;
        }
    }
    Ok(())
}

fn cmd_validate_config(config_path: &ConfigInput, json: bool) -> Result<(), AppError> {
    let config = config_path.load()?;
    if json {
        println!("{}", serde_json::to_string(&config)?);
    } else {
        println!("Config validation: OK");
        println!("  max_capital: {}", config.risk.max_capital.0);
        println!("  max_order_size: {}", config.risk.max_order_size.0);
        println!(
            "  max_position_exposure: {}",
            config.risk.max_position_exposure.0
        );
        println!("  max_daily_loss: {}", config.risk.max_daily_loss.0);
        println!("  max_drawdown: {}", config.risk.max_drawdown.0);
        println!(
            "  stale_data_threshold_ms: {}",
            config.risk.stale_data_threshold_ms
        );
        println!(
            "  max_order_rate_per_sec: {}",
            config.risk.max_order_rate_per_sec
        );
        println!(
            "  live_trading_enabled: {}",
            config.risk.live_trading_enabled
        );
        println!("  session_id: {}", config.risk.session_id);
        println!("  demo_capital: {}", config.demo_capital.0);
        println!("  paper_fee_policy (new orders): {}", serde_json::to_string(&config.paper_fee_policy)?);
    }
    Ok(())
}

fn cmd_status(config_path: &ConfigInput, json: bool) -> Result<(), AppError> {
    let mut svc = open_service(config_path)?;
    let config = svc.config.clone();
    let ControlResponse::Snapshot(snapshot) = svc.handle_command_now(ControlCommand::ReadAccountSnapshot)? else {
        return Err(AppError::Internal("unexpected snapshot response".into()));
    };
    let ControlResponse::Session(session) = svc.handle_command_now(ControlCommand::ReadCurrentSession)? else {
        return Err(AppError::Internal("unexpected session response".into()));
    };

    let session_path = Path::new(&config.data_dir).join("session.json");
    let persisted_session: Option<SessionState> = if session_path.exists() {
        fs::read_to_string(&session_path)
            .ok()
            .and_then(|c| serde_json::from_str(&c).ok())
    } else {
        None
    };

    let recovery_status = match snapshot.recovery_state {
        hft_app::RecoveryState::Blocked => "blocked".to_string(),
        hft_app::RecoveryState::Ready => {
            if persisted_session.is_some() {
                "recovered".to_string()
            } else {
                "ready".to_string()
            }
        }
    };

    let positions: Vec<String> = snapshot
        .positions
        .iter()
        .map(|p| {
            format!(
                "{} qty={} avg_cost={} cost_basis={}",
                p.instrument_id, p.quantity.0, p.avg_price.0, p.cost_basis.0
            )
        })
        .collect();

    let output = StatusOutput {
        schema_version: "1.0",
        classification: "SIMULATION_ONLY",
        account_id: snapshot.account_id,
        trading_classification: "SIMULATION_ONLY",
        session,
        persisted_session_state: persisted_session,
        emergency_locked: snapshot.emergency_lock,
        config_valid: true,
        risk_config: config.risk.clone(),
        cash: snapshot.cash_balance.map(|m| m.0),
        available_funds: snapshot.available_funds.map(|m| m.0),
        reserved_funds: snapshot.reserved_funds.map(|m| m.0),
        positions,
        account_equity: snapshot.account_equity.map(|m| m.0),
        net_pnl: snapshot.net_pnl.map(|m| m.0),
        recovery_status: recovery_status.clone(),
        storage_health: snapshot.storage_health.as_str().to_string(),
        snapshot: snapshot.clone(),
    };

    if json {
        println!("{}", serde_json::to_string(&output)?);
    } else {
        println!("Session Status:");
        println!("  account_id: {}", output.account_id);
        println!(
            "  trading_classification: {}",
            output.trading_classification
        );
        println!("  session_id: {}", output.session.session_id);
        println!("  status: {:?}", output.session.status);
        println!(
            "  persisted_session_state: {:?}",
            output.persisted_session_state
        );
        println!("  emergency_locked: {}", output.emergency_locked);
        println!("  config_valid: {}", output.config_valid);
        println!(
            "  live_trading_enabled: {}",
            output.risk_config.live_trading_enabled
        );
        println!("  recovery_status: {}", output.recovery_status);
        println!("  storage_health: {}", output.storage_health);
        println!("  cash: {:?}", output.cash);
        println!("  available_funds: {:?}", output.available_funds);
        println!("  reserved_funds: {:?}", output.reserved_funds);
        println!("  account_equity: {:?}", output.account_equity);
        println!("  net_pnl: {:?}", output.net_pnl);
        println!(
            "  cash_inr: {}",
            format_money_option_inr(&snapshot.cash_balance)
        );
        println!(
            "  account_equity_inr: {}",
            format_money_option_inr(&snapshot.account_equity)
        );
        println!(
            "  net_pnl_inr: {}",
            format_money_option_inr(&snapshot.net_pnl)
        );
        println!("  data_freshness: {:?}", snapshot.data_freshness);
    }
    Ok(())
}

fn print_demo_result(result: &DemoResult) {
    println!("=== M02 Demo Scenario Results ===");
    println!("Valid Order ID: {:?}", result.valid_order_id);
    println!("Valid Order Filled: {}", result.valid_order_filled);
    println!("Invalid Order Rejected: {}", result.invalid_order_rejected);
    println!("Starting Capital: {}", result.starting_capital.0);
    println!("Cash Balance: {}", result.final_cash_balance.0);
    println!("Available Funds: {}", result.available_funds.0);
    println!("Reserved Funds: {}", result.reserved_funds.0);
    println!("Realized P&L: {}", result.realized_pnl.0);
    println!("Cumulative Fees: {}", result.cumulative_fees.0);
    match result.equity {
        Some(v) => println!("Account Equity: {}", v.0),
        None => println!("Account Equity: UNKNOWN"),
    }
    match result.unrealized_pnl {
        Some(v) => println!("Unrealized P&L: {}", v.0),
        None => println!("Unrealized P&L: UNKNOWN"),
    }
    match result.net_pnl {
        Some(v) => println!("Net P&L: {}", v.0),
        None => println!("Net P&L: UNKNOWN"),
    }
    println!("Final Positions:");
    for pos in &result.final_positions {
        println!(
            "  {}: qty={}, avg_cost={}, cost_basis={}",
            pos.instrument_id, pos.quantity.0, pos.avg_price.0, pos.cost_basis.0
        );
    }
    println!("Classification: SIMULATION_ONLY");
    println!("Live Trading: DISABLED");
}

fn cmd_simulate_demo(config_path: &ConfigInput, json: bool) -> Result<(), AppError> {
    let mut svc = open_service(config_path)?;
    svc.handle_command_now(ControlCommand::StartSimulation)?;
    let run_result = svc.handle_command_now(ControlCommand::RunDemoScenario);
    let _ = svc.handle_command_now(ControlCommand::StopSimulation);
    let result = match run_result? {
        ControlResponse::DemoScenario(r) => r,
        _ => {
            return Err(AppError::Internal(
                "unexpected response for demo scenario".to_string(),
            ))
        }
    };

    if json {
        println!("{}", serde_json::to_string(&*result)?);
    } else {
        print_demo_result(&result);
    }
    Ok(())
}

fn cmd_emergency_stop(config_path: &ConfigInput, json: bool) -> Result<(), AppError> {
    let config = config_path.load()?;
    hft_app::request_emergency_stop(&config)?;

    let output = serde_json::json!({
        "schema_version": "1.0",
        "classification": "SIMULATION_ONLY",
        "emergency_lock_engaged": true,
        "cancellation_confirmed": false,
        "timestamp_ms": current_timestamp_ms(),
    });

    if json {
        println!("{}", serde_json::to_string(&output)?);
    } else {
        println!("Emergency lock persisted. Cancellation awaits confirmation from the account owner.");
    }
    Ok(())
}

fn cmd_snapshot(config_path: &ConfigInput, json: bool) -> Result<(), AppError> {
    let mut svc = open_service(config_path)?;
    let snapshot = match svc.handle_command_now(ControlCommand::ReadAccountSnapshot)? {
        ControlResponse::Snapshot(s) => s,
        _ => {
            return Err(AppError::Internal(
                "unexpected snapshot response".to_string(),
            ))
        }
    };
    if json {
        println!("{}", serde_json::to_string(&snapshot)?);
    } else {
        println!("Account Snapshot (SIMULATION_ONLY):");
        println!("  schema_version: {}", snapshot.schema_version);
        println!("  account_id: {}", snapshot.account_id);
        println!("  session_id: {}", snapshot.session_id);
        println!("  session_state: {:?}", snapshot.session_state);
        println!("  generation: {}", snapshot.generation);
        println!(
            "  cash_balance_inr: {}",
            format_money_option_inr(&snapshot.cash_balance)
        );
        println!(
            "  available_funds_inr: {}",
            format_money_option_inr(&snapshot.available_funds)
        );
        println!(
            "  reserved_funds_inr: {}",
            format_money_option_inr(&snapshot.reserved_funds)
        );
        println!(
            "  position_cost_basis_inr: {}",
            format_money_option_inr(&snapshot.position_cost_basis)
        );
        println!(
            "  market_value_inr: {}",
            format_money_option_inr(&snapshot.market_value)
        );
        println!(
            "  account_equity_inr: {}",
            format_money_option_inr(&snapshot.account_equity)
        );
        println!(
            "  realized_pnl_inr: {}",
            format_money_option_inr(&snapshot.realized_pnl)
        );
        println!(
            "  unrealized_pnl_inr: {}",
            format_money_option_inr(&snapshot.unrealized_pnl)
        );
        println!(
            "  net_pnl_inr: {}",
            format_money_option_inr(&snapshot.net_pnl)
        );
        println!("  fees_inr: {}", format_money_option_inr(&snapshot.fees));
        println!("  risk_status: {}", snapshot.risk_status);
        println!("  emergency_lock: {}", snapshot.emergency_lock);
        println!("  storage_health: {}", snapshot.storage_health.as_str());
        println!("  recovery_state: {}", snapshot.recovery_state.as_str());
        println!("  last_update_ms: {}", snapshot.last_update_ms);
        println!("  data_freshness: {:?}", snapshot.data_freshness);
    }
    Ok(())
}

fn cmd_pause(config_path: &ConfigInput, json: bool) -> Result<(), AppError> {
    let mut svc = open_service(config_path)?;
    let resp = svc.handle_command_now(ControlCommand::PauseSimulation)?;
    let (session, snapshot) = match resp {
        ControlResponse::SimulationPaused { session, snapshot } => (session, snapshot),
        _ => return Err(AppError::Internal("unexpected pause response".to_string())),
    };
    if json {
        println!(
            "{}",
            serde_json::to_string(&serde_json::json!({"session": session, "snapshot": snapshot}))?
        );
    } else {
        println!("Simulation paused: {:?}", session.status);
    }
    Ok(())
}

fn cmd_resume(config_path: &ConfigInput, json: bool) -> Result<(), AppError> {
    let mut svc = open_service(config_path)?;
    let resp = svc.handle_command_now(ControlCommand::ResumeSimulation)?;
    let (session, snapshot) = match resp {
        ControlResponse::SimulationResumed { session, snapshot } => (session, snapshot),
        _ => return Err(AppError::Internal("unexpected resume response".to_string())),
    };
    if json {
        println!(
            "{}",
            serde_json::to_string(&serde_json::json!({"session": session, "snapshot": snapshot}))?
        );
    } else {
        println!("Simulation resumed: {:?}", session.status);
    }
    Ok(())
}

fn cmd_stop(config_path: &ConfigInput, json: bool) -> Result<(), AppError> {
    let mut svc = open_service(config_path)?;
    let resp = svc.handle_command_now(ControlCommand::StopSimulation)?;
    let (session, snapshot) = match resp {
        ControlResponse::SimulationStopped { session, snapshot } => (session, snapshot),
        _ => return Err(AppError::Internal("unexpected stop response".to_string())),
    };
    if json {
        println!(
            "{}",
            serde_json::to_string(&serde_json::json!({"session": session, "snapshot": snapshot}))?
        );
    } else {
        println!("Simulation stopped: {:?}", session.status);
        println!("  emergency_lock: {}", snapshot.emergency_lock);
    }
    Ok(())
}

fn cmd_history(config_path: &ConfigInput, limit: usize, json: bool) -> Result<(), AppError> {
    let mut svc = open_service(config_path)?;
    let resp = svc.handle_command_now(ControlCommand::ReadFinancialHistory { limit })?;
    let hist = match resp {
        ControlResponse::FinancialHistory(h) => h,
        _ => {
            return Err(AppError::Internal(
                "unexpected history response".to_string(),
            ))
        }
    };
    if json {
        println!("{}", serde_json::to_string(&*hist)?);
    } else {
        println!(
            "Financial History (SIMULATION_ONLY): {} orders, showing {}:",
            hist.total_order_count,
            hist.entries.len()
        );
        for e in &hist.entries {
            println!(
                "  order {} {} {} qty={} filled={} price={} state={}",
                e.order_id, e.symbol, e.side, e.qty.0, e.filled_qty.0, e.price.0, e.state
            );
        }
        println!("  cash_balance: {:?}", hist.cash_balance.map(|m| m.0));
        println!("  realized_pnl: {:?}", hist.realized_pnl.map(|m| m.0));
        println!("  cumulative_fees: {:?}", hist.cumulative_fees.map(|m| m.0));
    }
    Ok(())
}

fn cmd_risk_state(config_path: &ConfigInput, json: bool) -> Result<(), AppError> {
    let mut svc = open_service(config_path)?;
    let resp = svc.handle_command_now(ControlCommand::ReadRiskState)?;
    let risk = match resp {
        ControlResponse::RiskState(r) => r,
        _ => return Err(AppError::Internal("unexpected risk response".to_string())),
    };
    if json {
        println!("{}", serde_json::to_string(&*risk)?);
    } else {
        println!("Risk State (SIMULATION_ONLY):");
        println!("  risk_status: {}", risk.risk_status);
        println!("  emergency_lock: {}", risk.emergency_lock);
        println!("  recovery_blocked: {}", risk.recovery_blocked);
        println!("  available_funds: {:?}", risk.available_funds.map(|m| m.0));
        println!("  max_daily_loss: {}", risk.max_daily_loss.0);
        println!("  max_position_exposure: {}", risk.max_position_exposure.0);
        println!("  max_capital: {}", risk.max_capital.0);
        println!("  live_trading_enabled: {}", risk.live_trading_enabled);
    }
    Ok(())
}

fn cmd_activity(config_path: &ConfigInput, limit: usize, json: bool) -> Result<(), AppError> {
    let mut svc = open_service(config_path)?;
    let resp = svc.handle_command_now(ControlCommand::ReadActivityAndAuditEvents { limit })?;
    let act = match resp {
        ControlResponse::ActivityAndAudit(a) => a,
        _ => {
            return Err(AppError::Internal(
                "unexpected activity response".to_string(),
            ))
        }
    };
    if json {
        println!("{}", serde_json::to_string(&*act)?);
    } else {
        println!(
            "Activity ({} events, {} audit, {} dropped):",
            act.activity.len(),
            act.audit_events.len(),
            act.dropped_event_count
        );
        for e in &act.activity {
            println!(
                "  [{}] {:?} {} critical={}",
                e.timestamp_ms, e.kind, e.title, e.critical
            );
        }
        for a in &act.audit_events {
            println!("  audit {} {} {}", a.id, a.event_type, a.payload);
        }
    }
    Ok(())
}

fn cmd_offline_feed_demo(config_path: &ConfigInput, json: bool) -> Result<(), AppError> {
    let mut svc = open_service(config_path)?;
    let resp = svc.handle_command_now(ControlCommand::RunOfflineFeedDemo)?;
    let result = match resp {
        ControlResponse::OfflineFeedDemo(r) => r,
        _ => {
            return Err(AppError::Internal(
                "unexpected offline feed demo response".to_string(),
            ))
        }
    };
    if json {
        println!("{}", serde_json::to_string(&*result)?);
    } else {
        println!("=== Offline Feed Demo Results ===");
        println!("Stream ID: {}", result.stream_id);
        println!("Instrument ID: {}", result.instrument_id);
        println!("Applied Events: {}", result.applied_events);
        println!("Book Analytics:");
        let ba = &result.book_analytics;
        println!("  Spread (paise): {:?}", ba.spread_paise);
        println!("  Mid Price (paise): {:?}", ba.mid_price_paise);
        println!("  Spread (bps): {:?}", ba.spread_bps);
        println!("  Bid Depth (qty): {:?}", ba.bid_depth_qty);
        println!("  Bid Depth (levels): {}", ba.bid_depth_levels);
        println!("  Ask Depth (qty): {:?}", ba.ask_depth_qty);
        println!("  Ask Depth (levels): {}", ba.ask_depth_levels);
        println!("  Imbalance (bps): {:?}", ba.imbalance_ratio_bps);
        println!("  Volatility RMS (bps): {:?}", ba.volatility_rms_bps);
        println!("  Update Rate: {:?}", ba.update_rate);
        println!("Classification: SIMULATION_ONLY");
        println!("Live Trading: DISABLED");
    }
    Ok(())
}

fn cmd_reduce_only_exit(config_path: &ConfigInput, key: String, symbol: String, price: i64, qty: i64, json: bool) -> Result<(), AppError> {
    let mut svc = open_service(config_path)?;
    let resp = svc.handle_command_now(ControlCommand::SubmitReduceOnlyExit {
        idempotency_key: key,
        symbol,
        price: Price(price),
        qty: Qty(qty),
    })?;
    match resp {
        ControlResponse::ReduceOnlyExitSubmitted { order_id, snapshot } => {
            if json {
                println!("{}", serde_json::to_string(&serde_json::json!({"order_id": order_id, "snapshot": snapshot}))?);
            } else {
                println!("Reduce-only exit submitted: order {order_id}");
                println!("  emergency_lock: {}", snapshot.emergency_lock);
            }
            Ok(())
        }
        _ => Err(AppError::Internal("unexpected reduce-only response".to_string())),
    }
}

fn cmd_unlock_emergency(config_path: &ConfigInput, reason: String, operator_authorized: bool, json: bool) -> Result<(), AppError> {
    if !operator_authorized { return Err(AuthError::Failed.into()); }
    let mut svc = open_service(config_path)?;
    let resp = svc.unlock(reason)?;
    match resp {
        ControlResponse::EmergencyUnlocked { snapshot } => {
            if json {
                println!("{}", serde_json::to_string(&snapshot)?);
            } else {
                println!("Emergency lock released. emergency_lock={}", snapshot.emergency_lock);
            }
            Ok(())
        }
        _ => Err(AppError::Internal("unexpected unlock response".to_string())),
    }
}

fn main() -> Result<(), AppError> {
    let cli = Cli::parse();
    let config = match cli.desktop_config {
        Some(path) => ConfigInput::Desktop(path),
        None => ConfigInput::Legacy(cli.config.unwrap_or_else(|| PathBuf::from(DEFAULT_CONFIG_PATH))),
    };

    match cli.command {
        Commands::EnrollOwner => enroll_owner(&config)?,
        Commands::Backup { destination } => {
            let mut svc = open_service(&config)?;
            svc.gate.backup(&svc.capability, &destination)?;
            println!("Verified backup created.");
        }
        Commands::RestoreBackup { backup, destination } => {
            let mut svc = open_service(&config)?;
            svc.gate.restore_backup(&svc.capability, &backup, &destination)?;
            println!("Restored to a new database. Account reconciliation is required before use.");
        }
        Commands::ReplayInspect { manifest, batches } => cmd_replay_inspect(&config, &manifest, batches)?,
        Commands::ValidateConfig { json } => {
            cmd_validate_config(&config, json)?;
        }
        Commands::Status { json } => {
            cmd_status(&config, json)?;
        }
        Commands::SimulateDemo { json } => {
            cmd_simulate_demo(&config, json)?;
        }
        Commands::EmergencyStop { json } => {
            cmd_emergency_stop(&config, json)?;
        }
        Commands::Snapshot { json } => {
            cmd_snapshot(&config, json)?;
        }
        Commands::PauseSimulation { json } => {
            cmd_pause(&config, json)?;
        }
        Commands::ResumeSimulation { json } => {
            cmd_resume(&config, json)?;
        }
        Commands::StopSimulation { json } => {
            cmd_stop(&config, json)?;
        }
        Commands::History { limit, json } => {
            cmd_history(&config, limit, json)?;
        }
        Commands::RiskState { json } => {
            cmd_risk_state(&config, json)?;
        }
        Commands::Activity { limit, json } => {
            cmd_activity(&config, limit, json)?;
        }
        Commands::OfflineFeedDemo { json } => {
            cmd_offline_feed_demo(&config, json)?;
        }
        Commands::ReduceOnlyExit { key, symbol, price, qty, json } => {
            cmd_reduce_only_exit(&config, key, symbol, price, qty, json)?;
        }
        Commands::UnlockEmergency { reason, operator_authorized, json } => {
            cmd_unlock_emergency(&config, reason, operator_authorized, json)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hft_app::check_emergency_lock;

    #[test]
    fn cli_config_modes_are_mutually_exclusive() {
        let default = Cli::try_parse_from(["hft-app", "validate-config"]).unwrap();
        assert!(default.config.is_none() && default.desktop_config.is_none());
        let desktop = Cli::try_parse_from([
            "hft-app", "--desktop-config", "tide-desktop.json", "validate-config",
        ]).unwrap();
        assert_eq!(desktop.desktop_config, Some(PathBuf::from("tide-desktop.json")));
        assert!(desktop.config.is_none());
        assert!(Cli::try_parse_from([
            "hft-app", "--config", "config.json", "--desktop-config", "tide-desktop.json", "validate-config",
        ]).is_err());
    }

    #[test]
    fn status_output_serializes_legacy_fields() {
        let dir = std::env::temp_dir().join(format!(
            "hft-app-cli-test-{}-{:?}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let mut config = hft_app::AppConfig::default();
        config.data_dir = dir.to_string_lossy().to_string();
        config.journal_path = format!("{}/journal.jsonl", dir.display());
        config.emergency_lock_path = format!("{}/emergency.lock", dir.display());
        let cfg_path = dir.join("config.json");
        hft_app::save_config(&config, &cfg_path).unwrap();

        let svc = hft_app::ControlService::open(config.clone()).unwrap();
        let snapshot = svc.account_snapshot(hft_app::current_timestamp_ms());
        let output = StatusOutput {
            schema_version: "1.0",
            classification: "SIMULATION_ONLY",
            account_id: snapshot.account_id,
            trading_classification: "SIMULATION_ONLY",
            session: svc.session_state().clone(),
            persisted_session_state: None,
            emergency_locked: snapshot.emergency_lock,
            config_valid: true,
            risk_config: config.risk.clone(),
            cash: snapshot.cash_balance.map(|m| m.0),
            available_funds: snapshot.available_funds.map(|m| m.0),
            reserved_funds: snapshot.reserved_funds.map(|m| m.0),
            positions: Vec::new(),
            account_equity: snapshot.account_equity.map(|m| m.0),
            net_pnl: snapshot.net_pnl.map(|m| m.0),
            recovery_status: "ready".to_string(),
            storage_health: snapshot.storage_health.as_str().to_string(),
            snapshot,
        };
        let json = serde_json::to_string(&output).unwrap();
        for key in [
            "\"classification\":\"SIMULATION_ONLY\"",
            "\"trading_classification\":\"SIMULATION_ONLY\"",
            "\"cash\":",
            "\"account_equity\":",
            "\"snapshot\":",
        ] {
            assert!(json.contains(key), "missing {key} in {json}");
        }
        assert!(!check_emergency_lock(&dir.join("emergency.lock")).unwrap());
        let _ = fs::remove_dir_all(&dir);
    }
}
