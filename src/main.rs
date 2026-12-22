//! Entry point for the `ck3-jomini-mcp` stdio MCP server.
//!
//! Stdout is reserved exclusively for MCP JSON-RPC frames; every diagnostic,
//! log line, help text and error message goes to stderr.

use ck3_jomini_mcp::DocumentManager;
use ck3_jomini_mcp::config::Config;
use ck3_jomini_mcp::logging;
use ck3_jomini_mcp::mcp::McpServer;
use ck3_jomini_mcp::{log_error, log_info, log_warn};
use rmcp::ServiceExt;
use std::path::PathBuf;
use std::time::Duration;

const HELP: &str = "\
ck3-jomini-mcp - local persistent MCP server for Crusader Kings III script files

USAGE:
    ck3-jomini-mcp [OPTIONS]

OPTIONS:
    -c, --config <PATH>   Path to a JSON configuration file (also read from CK3_MCP_CONFIG)
    -q, --quiet           Suppress informational logs on stderr (warnings and errors stay)
    -h, --help            Print this help text to stderr and exit
    -V, --version         Print the version to stderr and exit

Stdout carries only MCP JSON-RPC protocol frames over stdio. All logs go to stderr.

CONFIGURATION:
    Without a config file, allowed directories come from environment variables:
      CK3_MCP_MOD_DIRS            Semicolon-separated writable mod directories
      CK3_MCP_VANILLA_DIR         Vanilla game directory (read-only unless CK3_MCP_ALLOW_VANILLA_WRITE=1)
      CK3_MCP_ALLOWED_DIRS        Semicolon-separated writable directories
      CK3_MCP_READONLY_DIRS       Semicolon-separated read-only directories
      CK3_MCP_CONFIG              Path to a JSON configuration file
    Numeric overrides: CK3_MCP_MAX_OPEN_DOCUMENTS, CK3_MCP_MAX_TOTAL_CACHE_BYTES,
    CK3_MCP_IDLE_EXPIRATION_SECS, CK3_MCP_MAX_FILE_SIZE_BYTES, CK3_MCP_MAX_RESULT_LIMIT.
    If no directory is configured, the current working directory is allowed as writable.

    See README.md and examples/ for configuration and MCP client examples.
";

struct Cli {
    config: Option<PathBuf>,
    quiet: bool,
    show_help: bool,
    show_version: bool,
}

fn parse_args() -> Result<Cli, String> {
    let mut cli = Cli {
        config: None,
        quiet: false,
        show_help: false,
        show_version: false,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--config" || arg == "-c" {
            let Some(value) = args.next() else {
                return Err(format!("option '{arg}' requires a path argument"));
            };
            if value.is_empty() {
                return Err("--config path must not be empty".to_string());
            }
            cli.config = Some(PathBuf::from(value));
        } else if let Some(value) = arg.strip_prefix("--config=") {
            if value.is_empty() {
                return Err("--config path must not be empty".to_string());
            }
            cli.config = Some(PathBuf::from(value));
        } else if arg == "--quiet" || arg == "-q" {
            cli.quiet = true;
        } else if arg == "--help" || arg == "-h" {
            cli.show_help = true;
        } else if arg == "--version" || arg == "-V" {
            cli.show_version = true;
        } else {
            return Err(format!("unknown argument '{arg}' (try --help)"));
        }
    }
    Ok(cli)
}

#[tokio::main]
async fn main() {
    match run().await {
        Ok(()) => {}
        Err(error) => {
            log_error!("{error}");
            std::process::exit(1);
        }
    }
}

async fn run() -> Result<(), String> {
    let cli = parse_args()?;
    if cli.show_help {
        eprint!("{HELP}");
        return Ok(());
    }
    if cli.show_version {
        eprintln!("ck3-jomini-mcp {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }

    logging::set_quiet(cli.quiet);
    let config = Config::load(cli.config.as_deref())?;
    let manager = DocumentManager::new(config)?;

    // Background sweeper for idle clean documents. Dirty or locked documents
    // are never expired by `purge_idle`.
    let idle_secs = manager.config().idle_expiration_secs;
    if idle_secs > 0 {
        let sweeper_manager = manager.clone();
        let interval_secs = (idle_secs / 4).clamp(1, 60);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(interval_secs));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            // The first tick completes immediately; skip it so the sweeper
            // runs after one full interval.
            ticker.tick().await;
            loop {
                ticker.tick().await;
                let evicted = sweeper_manager.purge_idle();
                if evicted > 0 {
                    log_info!("Idle sweeper expired {evicted} clean document(s)");
                }
            }
        });
    }

    log_info!(
        "ck3-jomini-mcp {} starting on stdio with {} allowed director{} (max {} documents, {} MB cache, {} min idle expiry)",
        env!("CARGO_PKG_VERSION"),
        manager.policy().roots().len(),
        if manager.policy().roots().len() == 1 {
            "y"
        } else {
            "ies"
        },
        manager.config().max_open_documents,
        manager.config().max_total_cache_bytes / (1024 * 1024),
        manager.config().idle_expiration_secs / 60
    );

    let server = McpServer::new(manager.clone());
    let running = server
        .serve(rmcp::transport::stdio())
        .await
        .map_err(|error| format!("failed to start MCP stdio server: {error}"))?;
    let quit = running
        .waiting()
        .await
        .map_err(|error| format!("MCP server task failed: {error}"))?;

    // Never auto-save on shutdown: warn about every dirty document instead.
    let dirty = manager.dirty_documents();
    if dirty.is_empty() {
        log_info!("ck3-jomini-mcp stopped ({quit:?}); no unsaved documents");
    } else {
        log_warn!(
            "ck3-jomini-mcp stopped ({quit:?}) with {} document(s) that have unsaved in-memory changes; nothing was auto-saved:",
            dirty.len()
        );
        for document in &dirty {
            log_warn!(
                "  {} is dirty at version {} ({} estimated bytes): {}",
                document.document_id,
                document.version,
                document.estimated_bytes,
                document.path
            );
        }
    }
    Ok(())
}
