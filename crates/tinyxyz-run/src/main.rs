//! Zero-code multi-asset CLI runner, replayer, parameter sweeper, and journal analyzer
//! powered by `tinyxyz-engine`.
//!
//! Zero `Mutex`, zero `unsafe`.

#![forbid(unsafe_code)]
#![deny(dead_code, unused_imports, unused_variables, unused_mut)]

mod tui;

use serde::Deserialize;
use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use tinyxyz::units::{cents_to_ppm, dollars_to_micro, micro_to_dollars, ppm_to_cents};
use tinyxyz_engine::catalog::MarketFilter;
use tinyxyz_engine::engine::{Engine, EngineConfig};
use tinyxyz_engine::env_config::EnvConfig;
use tinyxyz_engine::feeds::{CompositeSpotFeed, MarketSignalFeed, probe_pyth_entitlement};
use tinyxyz_engine::journal::summarize_jsonl_file;
use tinyxyz_engine::live::TinyLiveVenue;
use tinyxyz_engine::paper::PaperVenue;
use tinyxyz_engine::presets::{FavoriteConfig, FavoriteStrategy, Underdog2m, Underdog2mConfig};
use tinyxyz_engine::recorder::load_recorded_ticks;
use tinyxyz_engine::replay::{run_replay, sweep_favorite};
use tinyxyz_engine::risk::RiskConfig;
use tinyxyz_engine::strategy::Strategy;
use tinyxyz_engine::types::AssetId;
use tinyxyz_engine::venue::ExecutionVenue;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Command {
    Init,
    Doctor,
    Tui,
    Paper,
    Live,
    Replay,
    Sweep,
    Stats,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    preset: Option<String>,
    timeframe: Option<String>,
    assets: Option<Vec<String>>,
    stake_usd: Option<String>,
    min_price_cents: Option<String>,
    max_price_cents: Option<String>,
    stop_bid_cents: Option<String>,
    min_tau_secs: Option<f64>,
    max_tau_secs: Option<f64>,
    min_abs_d2: Option<f64>,
    edge_gate: Option<bool>,
    max_daily_loss_usd: Option<f64>,
    max_open: Option<usize>,
    heartbeat_ms: Option<u32>,
    initial_cash: Option<f64>,
    journal: Option<String>,
    record: Option<String>,
}

const STARTER_TOML: &str = r#"# tinyxyz-run declarative strategy configuration
# Auto-loaded when present in the current directory (CLI flags override; pass --no-config to ignore).
# Run with: tinyxyz-run tui   (paper by default; pass --live for real orders)
# Or headless: tinyxyz-run paper  /  tinyxyz-run live

preset = "favorite-15m" # "favorite", "favorite-15m", "favorite-2m", or "underdog-2m"
# timeframe = "15m"     # optional override: "2m", "15m", or "1h"
assets = ["btc", "eth"]

stake_usd = "2.00"
min_price_cents = "58.0"
max_price_cents = "70.0"
stop_bid_cents = "42.0"
# min_tau_secs = 90.0   # optional entry window floor (seconds remaining)
# max_tau_secs = 420.0  # optional entry window ceiling (seconds remaining)
# min_abs_d2 = 0.45     # optional minimum |d2| ITM threshold
edge_gate = false

max_daily_loss_usd = 4.00
max_open = 2
initial_cash = 20.00

journal = "logs/session.jsonl"
record = "logs/ticks.jsonl"
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Preset {
    Favorite15m,
    Favorite2m,
    Underdog2m,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Timeframe {
    M2,
    M15,
    H1,
}

impl Timeframe {
    fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "2m" => Ok(Self::M2),
            "15m" => Ok(Self::M15),
            "1h" => Ok(Self::H1),
            other => Err(format!(
                "unknown timeframe: {other} (expected 2m, 15m, or 1h)"
            )),
        }
    }

    fn window_secs(self) -> f64 {
        match self {
            Self::M2 => 120.0,
            Self::M15 => 900.0,
            Self::H1 => 3_600.0,
        }
    }

    fn to_filter(self, asset: AssetId) -> MarketFilter {
        match self {
            Self::M2 => MarketFilter::crypto_2m(asset),
            Self::M15 => MarketFilter::crypto_15m(asset),
            Self::H1 => MarketFilter::crypto_1h(asset),
        }
    }

    fn favorite_label(self) -> &'static str {
        match self {
            Self::M2 => "favorite-2m",
            Self::M15 => "favorite-15m",
            Self::H1 => "favorite-1h",
        }
    }
}

struct Cli {
    cmd: Command,
    tui_live: bool,
    config_source: String,
    preset: Preset,
    timeframe: Option<Timeframe>,
    assets: Vec<AssetId>,
    stake_micro: u64,
    min_price_ppm: Option<u32>,
    max_price_ppm: Option<u32>,
    stop_bid_ppm: u32,
    min_tau_secs: Option<f64>,
    max_tau_secs: Option<f64>,
    min_abs_d2: Option<f64>,
    no_edge_gate: bool,
    max_daily_loss_usd: f64,
    max_open_positions: usize,
    heartbeat_ms: Option<u32>,
    initial_cash_usd: f64,
    duration_secs: Option<u64>,
    journal_path: Option<PathBuf>,
    record_path: Option<PathBuf>,
    input_path: Option<PathBuf>,
    max_grid: Vec<u32>,
    stop_grid: Vec<u32>,
}

fn print_help() {
    println!(
        "tinyxyz-run — Out-of-the-box lock-free Tiny execution CLI\n\
         \nSUBCOMMANDS:\n\
         \x20 init    Generate a commented starter `tiny.toml` config file\n\
         \x20 doctor  Preflight check: .env, Tiny connectivity/RTT, balance, and Pyth entitlements\n\
         \x20 tui     Launch interactive lock-free Ratatui terminal UI (defaults to paper; pass --live for real orders)\n\
         \x20 paper   Run live market feeds with PaperVenue (no real orders)\n\
         \x20 live    Run live trading with TinyLiveVenue (requires TINY_* env vars)\n\
         \x20 replay  Deterministically replay recorded JSONL ticks\n\
         \x20 sweep   Sweep max-price x stop-bid grid over recorded JSONL ticks\n\
         \x20 stats   Print win-rate, avg entry, PnL & max drawdown from a JSONL journal\n\
         \nFLAGS:\n\
         \x20 --config <tiny.toml>                 Load defaults from a TOML config (auto-loads ./tiny.toml if present; CLI flags override)\n\
         \x20 --no-config                          Ignore ./tiny.toml even if present in the current directory\n\
         \x20 --live                               Enable live execution inside `tui` mode (default: paper)\n\
         \x20 --preset <favorite|favorite-15m|favorite-2m|underdog-2m>  Strategy preset (default: favorite-15m)\n\
         \x20 --timeframe <2m|15m|1h>              Override market timeframe & default tau bounds\n\
         \x20 --assets <csv>                       Assets to trade (default: btc; e.g. btc,eth)\n\
         \x20 --stake-usd <usd>                    Stake per entry (default: 2.00)\n\
         \x20 --min-price-cents <c>                Min entry ask (default: 58.0)\n\
         \x20 --max-price-cents <c>                Max entry ask (default: 70.0)\n\
         \x20 --stop-bid-cents <c>                 Active stop-loss bid floor (default: 42.0)\n\
         \x20 --min-tau-secs <secs>                Override min seconds remaining to enter\n\
         \x20 --max-tau-secs <secs>                Override max seconds remaining to enter\n\
         \x20 --min-abs-d2 <val>                   Override min |d2| ITM threshold (default: 0.45)\n\
         \x20 --edge-gate                          Enable Black-Scholes edge gate\n\
         \x20 --max-daily-loss-usd <usd>           Wallet-wide daily drawdown halt (default: 4.00)\n\
         \x20 --max-open <n>                       Max concurrent open positions (default: 2)\n\
         \x20 --heartbeat-ms <ms>                  Server-side dead-man's switch window (ms)\n\
         \x20 --initial-cash <usd>                 Paper/replay starting balance (default: 20.00)\n\
         \x20 --duration-secs <secs>               Optional session duration\n\
         \x20 --journal <path.jsonl>               Append-only JSONL execution journal\n\
         \x20 --record <ticks.jsonl>               Record live ticks for offline replay/sweep\n\
         \x20 --input <ticks.jsonl>                Input file for replay/sweep\n\
         \x20 --max-grid <csv>                     Sweep max-price cents grid (default: 66,70,74,80)\n\
         \x20 --stop-grid <csv>                    Sweep stop-bid cents grid (default: 38,42,46)"
    );
}

impl Cli {
    fn parse() -> Result<Self, String> {
        let args: Vec<String> = env::args().skip(1).collect();
        if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help") {
            print_help();
            std::process::exit(0);
        }
        Self::parse_from(&args, Some(Path::new("tiny.toml")))
    }

    fn parse_from(args: &[String], auto_config: Option<&Path>) -> Result<Self, String> {
        if args.is_empty() {
            return Err("missing subcommand (run --help)".to_string());
        }
        let cmd = match args[0].as_str() {
            "init" => Command::Init,
            "doctor" => Command::Doctor,
            "tui" => Command::Tui,
            "paper" => Command::Paper,
            "live" => Command::Live,
            "replay" => Command::Replay,
            "sweep" => Command::Sweep,
            "stats" => Command::Stats,
            other => return Err(format!("unknown subcommand: {other} (run --help)")),
        };
        let mut cli = Self {
            cmd,
            tui_live: false,
            config_source: "defaults".to_string(),
            preset: Preset::Favorite15m,
            timeframe: None,
            assets: vec![AssetId::Btc],
            stake_micro: 2_000_000,
            min_price_ppm: None,
            max_price_ppm: None,
            stop_bid_ppm: 420_000,
            min_tau_secs: None,
            max_tau_secs: None,
            min_abs_d2: None,
            no_edge_gate: true,
            max_daily_loss_usd: 4.0,
            max_open_positions: 2,
            heartbeat_ms: None,
            initial_cash_usd: 20.0,
            duration_secs: None,
            journal_path: None,
            record_path: None,
            input_path: None,
            max_grid: vec![66, 70, 74, 80],
            stop_grid: vec![38, 42, 46],
        };

        // Pre-scan for `--config <path>` / `--no-config` so TOML values act as base defaults
        // overridden by any explicit CLI flags. Auto-loads `./tiny.toml` when present.
        let mut explicit_config: Option<String> = None;
        let mut no_config = false;
        let mut scan = 1;
        while scan < args.len() {
            match args[scan].as_str() {
                "--config" => {
                    let p = args.get(scan + 1).ok_or("--config requires a path")?;
                    explicit_config = Some(p.clone());
                    scan += 2;
                    continue;
                }
                "--no-config" => {
                    no_config = true;
                }
                _ => {}
            }
            scan += 1;
        }

        if explicit_config.is_some() && no_config {
            return Err("--config and --no-config cannot be used together".to_string());
        }

        if let Some(p) = explicit_config {
            let raw = fs::read_to_string(&p).map_err(|e| format!("read {p}: {e}"))?;
            let fc: FileConfig = toml::from_str(&raw).map_err(|e| format!("parse {p}: {e}"))?;
            cli.apply_file_config(fc)?;
            cli.config_source = p;
        } else if no_config {
            cli.config_source = "defaults (--no-config)".to_string();
        } else if cmd != Command::Init
            && let Some(default_path) = auto_config
            && default_path.is_file()
        {
            let raw = fs::read_to_string(default_path)
                .map_err(|e| format!("read {}: {e}", default_path.display()))?;
            let fc: FileConfig = toml::from_str(&raw)
                .map_err(|e| format!("parse {}: {e}", default_path.display()))?;
            cli.apply_file_config(fc)?;
            cli.config_source = format!("{} (auto)", default_path.display());
        }

        let mut cli_timeframe_set = false;
        let mut i = 1;
        while i < args.len() {
            match args[i].as_str() {
                "-h" | "--help" => {
                    print_help();
                    std::process::exit(0);
                }
                "--config" => {
                    i += 1; // already loaded in pre-scan
                }
                "--no-config" => {} // already handled in pre-scan
                "--live" => cli.tui_live = true,
                "--preset" => {
                    i += 1;
                    let v = args.get(i).ok_or("--preset requires a value")?;
                    match v.as_str() {
                        "favorite" => {
                            cli.preset = Preset::Favorite15m;
                        }
                        "favorite-15m" => {
                            cli.preset = Preset::Favorite15m;
                            if !cli_timeframe_set {
                                cli.timeframe = None;
                            }
                        }
                        "favorite-2m" => {
                            cli.preset = Preset::Favorite2m;
                            if !cli_timeframe_set {
                                cli.timeframe = None;
                            }
                        }
                        "underdog-2m" => {
                            cli.preset = Preset::Underdog2m;
                            if !cli_timeframe_set {
                                cli.timeframe = None;
                            }
                        }
                        other => return Err(format!("unknown preset: {other}")),
                    }
                }
                "--timeframe" => {
                    i += 1;
                    let v = args.get(i).ok_or("--timeframe requires 2m, 15m, or 1h")?;
                    cli.timeframe = Some(Timeframe::parse(v)?);
                    cli_timeframe_set = true;
                }
                "--assets" => {
                    i += 1;
                    let v = args.get(i).ok_or("--assets requires csv (e.g. btc,eth)")?;
                    let parsed: Vec<AssetId> = v
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(AssetId::from_tag)
                        .collect();
                    if parsed.is_empty() {
                        return Err("--assets cannot be empty".to_string());
                    }
                    cli.assets = parsed;
                }
                "--stake-usd" => {
                    i += 1;
                    cli.stake_micro = dollars_to_micro(args.get(i).ok_or("--stake-usd value")?)?;
                }
                "--min-price-cents" => {
                    i += 1;
                    cli.min_price_ppm =
                        Some(cents_to_ppm(args.get(i).ok_or("--min-price-cents value")?)?);
                }
                "--max-price-cents" => {
                    i += 1;
                    cli.max_price_ppm =
                        Some(cents_to_ppm(args.get(i).ok_or("--max-price-cents value")?)?);
                }
                "--stop-bid-cents" => {
                    i += 1;
                    cli.stop_bid_ppm = cents_to_ppm(args.get(i).ok_or("--stop-bid-cents value")?)?;
                }
                "--min-tau-secs" => {
                    i += 1;
                    cli.min_tau_secs = Some(
                        args.get(i)
                            .ok_or("--min-tau-secs value")?
                            .parse()
                            .map_err(|_| "bad --min-tau-secs")?,
                    );
                }
                "--max-tau-secs" => {
                    i += 1;
                    cli.max_tau_secs = Some(
                        args.get(i)
                            .ok_or("--max-tau-secs value")?
                            .parse()
                            .map_err(|_| "bad --max-tau-secs")?,
                    );
                }
                "--min-abs-d2" => {
                    i += 1;
                    cli.min_abs_d2 = Some(
                        args.get(i)
                            .ok_or("--min-abs-d2 value")?
                            .parse()
                            .map_err(|_| "bad --min-abs-d2")?,
                    );
                }
                "--edge-gate" => cli.no_edge_gate = false,
                "--no-edge-gate" => cli.no_edge_gate = true,
                "--max-daily-loss-usd" => {
                    i += 1;
                    cli.max_daily_loss_usd = args
                        .get(i)
                        .ok_or("--max-daily-loss-usd value")?
                        .parse()
                        .map_err(|_| "bad --max-daily-loss-usd")?;
                }
                "--max-open" => {
                    i += 1;
                    cli.max_open_positions = args
                        .get(i)
                        .ok_or("--max-open value")?
                        .parse()
                        .map_err(|_| "bad --max-open")?;
                }
                "--heartbeat-ms" => {
                    i += 1;
                    cli.heartbeat_ms = Some(
                        args.get(i)
                            .ok_or("--heartbeat-ms value")?
                            .parse()
                            .map_err(|_| "bad --heartbeat-ms")?,
                    );
                }
                "--initial-cash" => {
                    i += 1;
                    cli.initial_cash_usd = args
                        .get(i)
                        .ok_or("--initial-cash value")?
                        .parse()
                        .map_err(|_| "bad --initial-cash")?;
                }
                "--duration-secs" => {
                    i += 1;
                    cli.duration_secs = Some(
                        args.get(i)
                            .ok_or("--duration-secs value")?
                            .parse()
                            .map_err(|_| "bad --duration-secs")?,
                    );
                }
                "--journal" => {
                    i += 1;
                    cli.journal_path = Some(PathBuf::from(args.get(i).ok_or("--journal path")?));
                }
                "--record" => {
                    i += 1;
                    cli.record_path = Some(PathBuf::from(args.get(i).ok_or("--record path")?));
                }
                "--input" => {
                    i += 1;
                    cli.input_path = Some(PathBuf::from(args.get(i).ok_or("--input path")?));
                }
                "--max-grid" => {
                    i += 1;
                    let v = args.get(i).ok_or("--max-grid csv")?;
                    let parsed: Result<Vec<u32>, _> =
                        v.split(',').map(|s| s.trim().parse::<u32>()).collect();
                    let list = parsed.map_err(|_| "bad --max-grid (use e.g. 66,70,74,80)")?;
                    if list.is_empty() {
                        return Err("--max-grid cannot be empty".to_string());
                    }
                    cli.max_grid = list;
                }
                "--stop-grid" => {
                    i += 1;
                    let v = args.get(i).ok_or("--stop-grid csv")?;
                    let parsed: Result<Vec<u32>, _> =
                        v.split(',').map(|s| s.trim().parse::<u32>()).collect();
                    let list = parsed.map_err(|_| "bad --stop-grid (use e.g. 38,42,46)")?;
                    if list.is_empty() {
                        return Err("--stop-grid cannot be empty".to_string());
                    }
                    cli.stop_grid = list;
                }
                other => return Err(format!("unknown flag: {other}")),
            }
            i += 1;
        }
        cli.validate()?;
        Ok(cli)
    }

    fn effective_timeframe(&self) -> Timeframe {
        self.timeframe.unwrap_or(match self.preset {
            Preset::Favorite15m => Timeframe::M15,
            Preset::Favorite2m | Preset::Underdog2m => Timeframe::M2,
        })
    }

    fn effective_tau_bounds(&self) -> (f64, f64) {
        let (def_min, def_max) = match self.preset {
            Preset::Underdog2m => {
                let d = Underdog2mConfig::default();
                (d.min_tau_secs, d.max_tau_secs)
            }
            Preset::Favorite15m | Preset::Favorite2m => {
                let c = match self.effective_timeframe() {
                    Timeframe::M2 => FavoriteConfig::preset_2m(),
                    Timeframe::M15 => FavoriteConfig::preset_15m(),
                    Timeframe::H1 => FavoriteConfig::preset_1h(),
                };
                (c.min_tau_secs, c.max_tau_secs)
            }
        };
        (
            self.min_tau_secs.unwrap_or(def_min),
            self.max_tau_secs.unwrap_or(def_max),
        )
    }

    fn effective_price_band(&self) -> (u32, u32) {
        let (def_min, def_max) = match self.preset {
            Preset::Underdog2m => {
                let d = Underdog2mConfig::default();
                (d.min_price_ppm, d.max_price_ppm)
            }
            Preset::Favorite15m | Preset::Favorite2m => {
                let d = FavoriteConfig::default();
                (d.min_price_ppm, d.max_price_ppm)
            }
        };
        (
            self.min_price_ppm.unwrap_or(def_min),
            self.max_price_ppm.unwrap_or(def_max),
        )
    }

    fn validate(&self) -> Result<(), String> {
        if !self.max_daily_loss_usd.is_finite() || self.max_daily_loss_usd <= 0.0 {
            return Err(format!(
                "max_daily_loss_usd must be finite and > 0 (got {})",
                self.max_daily_loss_usd
            ));
        }
        let (min_p, max_p) = self.effective_price_band();
        if min_p > max_p {
            return Err(format!(
                "min_price_cents ({}) cannot exceed max_price_cents ({})",
                ppm_to_cents(min_p),
                ppm_to_cents(max_p)
            ));
        }
        let (min_tau, max_tau) = self.effective_tau_bounds();
        let win_secs = self.effective_timeframe().window_secs();
        if !min_tau.is_finite() || !max_tau.is_finite() || min_tau < 0.0 || max_tau <= 0.0 {
            return Err(format!(
                "tau bounds must be finite and non-negative (got min_tau_secs={min_tau}, max_tau_secs={max_tau})"
            ));
        }
        if min_tau >= max_tau {
            return Err(format!(
                "min_tau_secs ({min_tau}) must be less than max_tau_secs ({max_tau})"
            ));
        }
        if max_tau > win_secs {
            return Err(format!(
                "max_tau_secs ({max_tau}) exceeds timeframe window ({win_secs}s)"
            ));
        }
        if let Some(d2) = self.min_abs_d2
            && (!d2.is_finite() || d2 < 0.0)
        {
            return Err(format!("min_abs_d2 must be finite and >= 0 (got {d2})"));
        }
        Ok(())
    }

    fn apply_file_config(&mut self, fc: FileConfig) -> Result<(), String> {
        if let Some(p) = fc.preset {
            self.preset = match p.as_str() {
                "favorite" | "favorite-15m" => Preset::Favorite15m,
                "favorite-2m" => Preset::Favorite2m,
                "underdog-2m" => Preset::Underdog2m,
                other => return Err(format!("unknown preset in config: {other}")),
            };
        }
        if let Some(tf) = fc.timeframe {
            self.timeframe = Some(Timeframe::parse(&tf)?);
        }
        if let Some(assets) = fc.assets
            && !assets.is_empty()
        {
            self.assets = assets.iter().map(|s| AssetId::from_tag(s)).collect();
        }
        if let Some(s) = fc.stake_usd {
            self.stake_micro = dollars_to_micro(&s)?;
        }
        if let Some(s) = fc.min_price_cents {
            self.min_price_ppm = Some(cents_to_ppm(&s)?);
        }
        if let Some(s) = fc.max_price_cents {
            self.max_price_ppm = Some(cents_to_ppm(&s)?);
        }
        if let Some(s) = fc.stop_bid_cents {
            self.stop_bid_ppm = cents_to_ppm(&s)?;
        }
        if let Some(v) = fc.min_tau_secs {
            self.min_tau_secs = Some(v);
        }
        if let Some(v) = fc.max_tau_secs {
            self.max_tau_secs = Some(v);
        }
        if let Some(v) = fc.min_abs_d2 {
            self.min_abs_d2 = Some(v);
        }
        if let Some(eg) = fc.edge_gate {
            self.no_edge_gate = !eg;
        }
        if let Some(d) = fc.max_daily_loss_usd {
            self.max_daily_loss_usd = d;
        }
        if let Some(m) = fc.max_open {
            self.max_open_positions = m;
        }
        if let Some(h) = fc.heartbeat_ms {
            self.heartbeat_ms = Some(h);
        }
        if let Some(c) = fc.initial_cash {
            self.initial_cash_usd = c;
        }
        if let Some(j) = fc.journal {
            self.journal_path = Some(PathBuf::from(j));
        }
        if let Some(r) = fc.record {
            self.record_path = Some(PathBuf::from(r));
        }
        Ok(())
    }

    fn build_favorite_config(&self) -> FavoriteConfig {
        let mut cfg = match self.effective_timeframe() {
            Timeframe::M2 => FavoriteConfig::preset_2m(),
            Timeframe::M15 => FavoriteConfig::preset_15m(),
            Timeframe::H1 => FavoriteConfig::preset_1h(),
        };
        let (min_p, max_p) = self.effective_price_band();
        cfg.stake_micro = self.stake_micro;
        cfg.min_price_ppm = min_p;
        cfg.max_price_ppm = max_p;
        cfg.no_edge_gate = self.no_edge_gate;
        cfg.stop_bid_ppm = self.stop_bid_ppm;
        if let Some(v) = self.min_tau_secs {
            cfg.min_tau_secs = v;
        }
        if let Some(v) = self.max_tau_secs {
            cfg.max_tau_secs = v;
        }
        if let Some(v) = self.min_abs_d2 {
            cfg.min_abs_d2 = v;
        }
        cfg
    }

    fn build_strategy(&self) -> Box<dyn Strategy> {
        match self.preset {
            Preset::Favorite15m | Preset::Favorite2m => Box::new(FavoriteStrategy::with_name(
                self.build_favorite_config(),
                self.effective_timeframe().favorite_label(),
            )),
            Preset::Underdog2m => {
                let (min_p, max_p) = self.effective_price_band();
                let mut cfg = Underdog2mConfig {
                    stake_micro: self.stake_micro,
                    min_price_ppm: min_p,
                    max_price_ppm: max_p,
                    ..Default::default()
                };
                if let Some(v) = self.min_tau_secs {
                    cfg.min_tau_secs = v;
                }
                if let Some(v) = self.max_tau_secs {
                    cfg.max_tau_secs = v;
                }
                Box::new(Underdog2m::new(cfg))
            }
        }
    }

    fn build_filters(&self) -> Vec<MarketFilter> {
        let tf = self.effective_timeframe();
        self.assets
            .iter()
            .cloned()
            .map(|a| tf.to_filter(a))
            .collect()
    }

    fn build_risk(&self) -> RiskConfig {
        RiskConfig {
            max_daily_loss_usd: self.max_daily_loss_usd,
            max_open_positions: self.max_open_positions,
            max_order_stake_micro: self.stake_micro.max(5_000_000),
            cancel_cooldown_ms: 5_000,
        }
    }
}

#[tokio::main]
async fn main() {
    let cli = match Cli::parse() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    };

    // Only emit tracing logs to stdout in non-TUI modes so raw-mode rendering stays spotless.
    if cli.cmd != Command::Tui {
        let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
        let _ = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_target(false)
            .compact()
            .try_init();
    }

    match cli.cmd {
        Command::Init => {
            let target = cli.input_path.unwrap_or_else(|| PathBuf::from("tiny.toml"));
            if target.exists() {
                eprintln!("refusing to overwrite existing {}", target.display());
                std::process::exit(1);
            }
            if let Err(e) = fs::write(&target, STARTER_TOML) {
                eprintln!("failed to write {}: {e}", target.display());
                std::process::exit(1);
            }
            println!(
                "Created {} — auto-loaded by `tinyxyz-run` when present (CLI flags override; pass `--no-config` to ignore).",
                target.display()
            );
        }
        Command::Doctor => {
            let env_cfg = EnvConfig::load();
            println!("=== tinyxyz-run doctor ===");
            println!("  config         : {}", cli.config_source);
            println!(
                "  .env file      : {}",
                if env_cfg.loaded_dotenv() {
                    "loaded (shell vars take priority)"
                } else {
                    "not found in CWD (using shell env only)"
                }
            );
            println!(
                "  read creds     : {}",
                if env_cfg.has_read_creds() {
                    "OK (TINY_ADDRESS, TINY_API_KEY, TINY_SECRET)"
                } else {
                    "missing (paper mode still works)"
                }
            );
            println!(
                "  signing creds  : {}",
                if env_cfg.has_signing_creds() {
                    "OK (TINY_SIGNER_KEY, TINY_WALLET)"
                } else {
                    "missing (required for `live`)"
                }
            );
            println!(
                "  pyth token     : {}",
                if env_cfg.pyth_token().is_some() {
                    "present"
                } else {
                    "not set (Binance fallback active)"
                }
            );
            let client = match env_cfg.build_tiny_client() {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("  TinyClient     : ERROR ({e})");
                    std::process::exit(1);
                }
            };
            match client.status().await {
                Ok(s) => println!("  Tiny venue     : OK (mode={})", s.body.mode),
                Err(e) => println!("  Tiny venue     : ERROR ({e})"),
            }
            match client.sync_clock().await {
                Ok(c) => println!(
                    "  Tiny clock     : OK (offset={}ms, rtt={}ms)",
                    c.offset_ms, c.rtt_ms
                ),
                Err(e) => println!("  Tiny clock     : ERROR ({e})"),
            }
            if client.can_read_account() {
                match client.balance(None).await {
                    Ok(b) => {
                        let av =
                            b.figures.available.parse::<u128>().unwrap_or(0) as f64 / 1_000_000.0;
                        let lk = b.figures.locked.parse::<u128>().unwrap_or(0) as f64 / 1_000_000.0;
                        println!(
                            "  Tiny balance   : OK (available=${av:.2}, locked=${lk:.2}, total=${:.2})",
                            av + lk
                        );
                    }
                    Err(e) => println!("  Tiny balance   : ERROR ({e})"),
                }
            }
            let pyth_tok = env_cfg.pyth_token();
            for asset in &cli.assets {
                let status = probe_pyth_entitlement(asset, pyth_tok.as_deref()).await;
                println!("  Pyth {:<9} : {status}", asset.tag().to_ascii_uppercase());
            }
        }
        Command::Stats => {
            let Some(path) = cli.journal_path.or(cli.input_path) else {
                eprintln!("stats requires --journal <path.jsonl>");
                std::process::exit(1);
            };
            match summarize_jsonl_file(&path) {
                Ok(s) => {
                    println!(
                        "Journal summary ({}):\n\
                         \x20 fills={} wins={} losses={} stops={} win_rate={:.1}%\n\
                         \x20 avg_entry={:.1}c avg_win=${:.2} avg_loss=${:.2} profit_factor={:.2} expectancy=${:+.2}/trade\n\
                         \x20 realized_pnl=${:+.2} max_drawdown=${:.2}",
                        path.display(),
                        s.fills,
                        s.wins,
                        s.losses,
                        s.stops,
                        s.win_rate_pct,
                        s.avg_entry_cents,
                        s.avg_win_usd,
                        s.avg_loss_usd,
                        s.profit_factor,
                        s.expectancy_usd,
                        s.realized_pnl_usd,
                        s.max_drawdown_usd
                    );
                }
                Err(e) => {
                    eprintln!("stats failed: {e}");
                    std::process::exit(1);
                }
            }
        }
        Command::Replay => {
            let Some(path) = &cli.input_path else {
                eprintln!("replay requires --input <ticks.jsonl>");
                std::process::exit(1);
            };
            let ticks = match load_recorded_ticks(path) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
            };
            let mut strat = cli.build_strategy();
            let rep = run_replay(
                strat.name().to_string(),
                &ticks,
                strat.as_mut(),
                cli.build_risk(),
                cli.initial_cash_usd,
            )
            .await;
            println!(
                "[replay] {} | ticks={} fills={} stats={}W-{}L (stops={}) win_rate={:.1}% avg_entry={:.1}c pnl=${:+.2} cash=${:.2}",
                rep.label,
                rep.ticks_processed,
                rep.summary.fills,
                rep.summary.wins,
                rep.summary.losses,
                rep.summary.stops,
                rep.summary.win_rate_pct,
                rep.summary.avg_entry_cents,
                rep.summary.realized_pnl_usd,
                rep.final_cash_usd
            );
        }
        Command::Sweep => {
            let Some(path) = &cli.input_path else {
                eprintln!("sweep requires --input <ticks.jsonl>");
                std::process::exit(1);
            };
            let ticks = match load_recorded_ticks(path) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
            };
            let base = cli.build_favorite_config();
            let reports = sweep_favorite(
                &ticks,
                base,
                &cli.max_grid,
                &cli.stop_grid,
                cli.build_risk(),
                cli.initial_cash_usd,
            )
            .await;
            println!("Sweep results ({} ticks):", ticks.len());
            for r in reports {
                println!(
                    "  {:24} | fills={:2} {}W-{}L (stops={}) wr={:5.1}% avg={:4.1}c pf={:4.2} exp=${:+5.2} pnl=${:+6.2} dd=${:.2}",
                    r.label,
                    r.summary.fills,
                    r.summary.wins,
                    r.summary.losses,
                    r.summary.stops,
                    r.summary.win_rate_pct,
                    r.summary.avg_entry_cents,
                    r.summary.profit_factor,
                    r.summary.expectancy_usd,
                    r.summary.realized_pnl_usd,
                    r.summary.max_drawdown_usd
                );
            }
        }
        Command::Paper | Command::Live | Command::Tui => {
            if cli.cmd == Command::Tui
                && let Err(e) = tui::ensure_interactive_tty()
            {
                eprintln!("error: {e}");
                std::process::exit(1);
            }
            let is_live = cli.cmd == Command::Live || (cli.cmd == Command::Tui && cli.tui_live);
            let env_cfg = EnvConfig::load();
            let client = match env_cfg.build_tiny_client() {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("TinyClient init failed: {e}");
                    std::process::exit(1);
                }
            };
            let pyth_token = env_cfg.pyth_token();
            let strategy = cli.build_strategy();
            let hb_ms = cli
                .heartbeat_ms
                .or_else(|| strategy.uses_resting_orders().then_some(15_000));
            let asset_list: Vec<&str> = cli.assets.iter().map(AssetId::tag).collect();
            if cli.cmd != Command::Tui {
                let (min_p, max_p) = cli.effective_price_band();
                let (min_tau, max_tau) = cli.effective_tau_bounds();
                println!(
                    "=== tinyxyz-run {} ===\n\
                     \x20 config={} preset={} assets={} band={}c-{}c stop={}c tau={:.0}s-{:.0}s stake=${}\n\
                     \x20 max_daily_loss=-${:.2} max_open={} heartbeat={}",
                    if is_live { "LIVE" } else { "PAPER" },
                    cli.config_source,
                    strategy.name(),
                    asset_list.join(","),
                    ppm_to_cents(min_p),
                    ppm_to_cents(max_p),
                    ppm_to_cents(cli.stop_bid_ppm),
                    min_tau,
                    max_tau,
                    micro_to_dollars(u128::from(cli.stake_micro)),
                    cli.max_daily_loss_usd,
                    cli.max_open_positions,
                    hb_ms
                        .map(|m| format!("{m}ms"))
                        .unwrap_or_else(|| "off (IOC)".into()),
                );
            }
            let venue: Box<dyn ExecutionVenue> = if is_live {
                match TinyLiveVenue::connect(
                    std::sync::Arc::clone(&client),
                    hb_ms,
                    strategy.uses_resting_orders(),
                )
                .await
                {
                    Ok(v) => Box::new(v),
                    Err(e) => {
                        eprintln!("TinyLiveVenue init failed: {e}");
                        std::process::exit(1);
                    }
                }
            } else {
                Box::new(PaperVenue::new(cli.initial_cash_usd))
            };

            let mut feeds: HashMap<AssetId, Box<dyn MarketSignalFeed>> = HashMap::new();
            for asset in &cli.assets {
                feeds.insert(
                    asset.clone(),
                    Box::new(CompositeSpotFeed::spawn_with_token(
                        asset.clone(),
                        pyth_token.clone(),
                    )),
                );
            }

            let cfg = EngineConfig {
                filters: cli.build_filters(),
                risk: cli.build_risk(),
                duration_secs: cli.duration_secs,
                journal_path: cli.journal_path,
                record_ticks_path: cli.record_path,
                ..Default::default()
            };

            let engine = Engine::new(cfg, client, feeds, strategy, venue);
            if cli.cmd == Command::Tui {
                let tui_meta = tui::TuiSessionMeta {
                    config_source: cli.config_source.clone(),
                    stake_usd: micro_to_dollars(u128::from(cli.stake_micro)),
                    max_daily_loss_usd: cli.max_daily_loss_usd,
                };
                let handle = engine.control_handle();
                let (done_tx, done_rx) = tokio::sync::watch::channel(false);
                let engine_task = tokio::spawn(async move {
                    let res = engine.run().await;
                    let _ = done_tx.send(true);
                    res
                });
                if let Err(e) = tui::run_tui(handle.clone(), done_rx, tui_meta).await {
                    let _ = handle.shutdown().await;
                    eprintln!("tui error: {e}");
                }
                match engine_task.await {
                    Ok(Ok(st)) => {
                        if let Some(reason) = &st.halted_reason {
                            eprintln!("[tinyxyz-run] RISK HALT: {reason}");
                        }
                        println!(
                            "[tinyxyz-run] finished | mode={} strategy={} stats={}W-{}L stops={} pnl=${:+.2}",
                            st.mode, st.strategy, st.wins, st.losses, st.stops, st.realized_pnl_usd
                        );
                    }
                    Ok(Err(e)) => {
                        eprintln!("engine error: {e}");
                        std::process::exit(1);
                    }
                    Err(e) => {
                        eprintln!("engine task join error: {e}");
                        std::process::exit(1);
                    }
                }
            } else {
                match engine.run().await {
                    Ok(st) => {
                        println!(
                            "[tinyxyz-run] finished | mode={} strategy={} stats={}W-{}L stops={} pnl=${:+.2}",
                            st.mode, st.strategy, st.wins, st.losses, st.stops, st.realized_pnl_usd
                        );
                    }
                    Err(e) => {
                        eprintln!("engine error: {e}");
                        std::process::exit(1);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn to_args(slice: &[&str]) -> Vec<String> {
        slice.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn starter_toml_parses_cleanly() {
        let fc: FileConfig = toml::from_str(STARTER_TOML).expect("valid starter toml");
        assert_eq!(fc.preset.as_deref(), Some("favorite-15m"));
        assert_eq!(
            fc.assets.as_deref(),
            Some(&["btc".into(), "eth".into()][..])
        );
        assert_eq!(fc.max_open, Some(2));
    }

    #[test]
    fn auto_loads_default_toml_and_cli_flags_override() {
        let tmp = env::temp_dir().join(format!("tinyxyz_auto_{}.toml", std::process::id()));
        fs::write(&tmp, "max_daily_loss_usd = 100.0\nstake_usd = \"3.50\"\n").unwrap();

        let cli = Cli::parse_from(&to_args(&["tui"]), Some(&tmp)).expect("auto load");
        assert_eq!(cli.max_daily_loss_usd, 100.0);
        assert_eq!(cli.stake_micro, 3_500_000);
        assert!(cli.config_source.ends_with("(auto)"));

        let overridden = Cli::parse_from(
            &to_args(&["tui", "--max-daily-loss-usd", "25.0"]),
            Some(&tmp),
        )
        .expect("cli override");
        assert_eq!(overridden.max_daily_loss_usd, 25.0);
        assert_eq!(overridden.stake_micro, 3_500_000);

        let bypassed =
            Cli::parse_from(&to_args(&["tui", "--no-config"]), Some(&tmp)).expect("no-config");
        assert_eq!(bypassed.max_daily_loss_usd, 4.0);
        assert_eq!(bypassed.stake_micro, 2_000_000);
        assert_eq!(bypassed.config_source, "defaults (--no-config)");

        let conflict = Cli::parse_from(
            &to_args(&["tui", "--no-config", "--config", tmp.to_str().unwrap()]),
            Some(&tmp),
        );
        assert!(conflict.is_err());

        let _ = fs::remove_file(&tmp);
    }

    #[test]
    fn unknown_toml_field_is_rejected() {
        let bad = "max_daily_loss = 2.0\n";
        let res: Result<FileConfig, _> = toml::from_str(bad);
        assert!(res.is_err(), "unknown config keys must fail loudly");
    }

    #[test]
    fn favorite_2m_preset_uses_2m_filters_and_label() {
        let cli = Cli::parse_from(
            &to_args(&[
                "tui",
                "--no-config",
                "--preset",
                "favorite-2m",
                "--assets",
                "btc,eth",
            ]),
            None,
        )
        .expect("parse favorite-2m");
        assert_eq!(cli.preset, Preset::Favorite2m);
        assert_eq!(cli.build_strategy().name(), "favorite-2m");
        let filters = cli.build_filters();
        assert_eq!(filters.len(), 2);
        assert_eq!(filters[0].slug_prefix, "btc-2m-");
        assert_eq!(filters[0].window_duration_ms, 120_000);
        assert_eq!(filters[1].slug_prefix, "eth-2m-");
        assert_eq!(filters[1].window_duration_ms, 120_000);
    }

    #[test]
    fn toml_timeframe_and_tau_overrides_scale_and_validate() {
        let tmp = env::temp_dir().join(format!("tinyxyz_tf_{}.toml", std::process::id()));
        fs::write(
            &tmp,
            "preset = \"favorite\"\ntimeframe = \"1h\"\nmin_tau_secs = 200.0\nmax_tau_secs = 1500.0\nmin_abs_d2 = 0.60\n",
        )
        .unwrap();

        let cli = Cli::parse_from(&to_args(&["tui", "--config", tmp.to_str().unwrap()]), None)
            .expect("parse 1h toml");
        assert_eq!(cli.build_strategy().name(), "favorite-1h");
        let cfg = cli.build_favorite_config();
        assert_eq!(cfg.min_tau_secs, 200.0);
        assert_eq!(cfg.max_tau_secs, 1500.0);
        assert_eq!(cfg.min_abs_d2, 0.60);
        let filters = cli.build_filters();
        assert_eq!(filters[0].slug_prefix, "btc-1h-");
        assert_eq!(filters[0].window_duration_ms, 3_600_000);

        // Inverted tau fails fast.
        let bad_tau = Cli::parse_from(
            &to_args(&[
                "tui",
                "--no-config",
                "--preset",
                "favorite-2m",
                "--min-tau-secs",
                "80",
                "--max-tau-secs",
                "60",
            ]),
            None,
        );
        assert!(bad_tau.is_err());

        // Tau exceeding 2m window fails fast.
        let over_win = Cli::parse_from(
            &to_args(&[
                "tui",
                "--no-config",
                "--preset",
                "favorite-2m",
                "--max-tau-secs",
                "180",
            ]),
            None,
        );
        assert!(over_win.is_err());

        // Non-positive daily loss limit fails fast.
        let bad_loss = Cli::parse_from(
            &to_args(&["tui", "--no-config", "--max-daily-loss-usd", "0"]),
            None,
        );
        assert!(bad_loss.is_err());

        let _ = fs::remove_file(&tmp);
    }

    #[test]
    #[allow(deprecated)]
    fn deprecated_favorite_15m_aliases_remain_backwards_compatible() {
        use tinyxyz_engine::presets::{Favorite15m, Favorite15mConfig};
        let cfg = Favorite15mConfig::default();
        assert_eq!(cfg.min_tau_secs, 90.0);
        assert_eq!(cfg.max_tau_secs, 420.0);
        let strat = Favorite15m::new(cfg);
        assert_eq!(strat.name(), "favorite-15m");
    }

    #[test]
    fn underdog_price_band_and_cli_preset_override_toml_timeframe() {
        // Underdog with only --max-price-cents uses 15c default min (not 58c).
        let ud = Cli::parse_from(
            &to_args(&[
                "tui",
                "--no-config",
                "--preset",
                "underdog-2m",
                "--max-price-cents",
                "35",
            ]),
            None,
        )
        .expect("underdog max-price-cents alone should work");
        assert_eq!(ud.effective_price_band(), (150_000, 350_000));

        // CLI --preset favorite-2m clears a TOML-inherited timeframe = "1h".
        let tmp = env::temp_dir().join(format!("tinyxyz_ov_{}.toml", std::process::id()));
        fs::write(&tmp, "timeframe = \"1h\"\n").unwrap();
        let cli = Cli::parse_from(
            &to_args(&[
                "tui",
                "--config",
                tmp.to_str().unwrap(),
                "--preset",
                "favorite-2m",
            ]),
            None,
        )
        .expect("cli preset overrides toml timeframe");
        assert_eq!(cli.effective_timeframe(), Timeframe::M2);
        assert_eq!(cli.build_strategy().name(), "favorite-2m");
        assert_eq!(cli.build_strategy().min_sigma_per_sqrt_sec(), 0.000030);

        // Explicit CLI --timeframe still wins even if placed before --preset.
        let explicit = Cli::parse_from(
            &to_args(&[
                "tui",
                "--no-config",
                "--timeframe",
                "1h",
                "--preset",
                "favorite-2m",
            ]),
            None,
        )
        .expect("explicit cli timeframe wins");
        assert_eq!(explicit.effective_timeframe(), Timeframe::H1);
        assert_eq!(explicit.build_strategy().name(), "favorite-1h");

        let _ = fs::remove_file(&tmp);
    }
}
