use std::net::SocketAddr;
use std::path::PathBuf;

use clap::{Parser, Subcommand};

mod mcp_bridge;
mod offline;
use corvid_server::Config;

/// Corvid: intercepting HTTP(S) proxy with a GraphQL API.
#[derive(Parser)]
#[command(version, about)]
struct Args {
    /// Address for the proxy and the API (served on the same port).
    #[arg(short, long, default_value = "127.0.0.1:8080", env = "CORVID_LISTEN")]
    listen: SocketAddr,

    /// Data directory (projects, CA, config).
    #[arg(long, env = "CORVID_DATA_PATH")]
    data_path: Option<PathBuf>,

    /// Disable API token checks. Only for development on a trusted machine.
    #[arg(long)]
    no_auth: bool,

    /// Print the GraphQL schema (SDL) and exit.
    #[arg(long)]
    dump_schema: bool,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Bridge an MCP client over stdio to a running Corvid (its `/mcp` endpoint).
    Mcp {
        /// Base URL of the running instance.
        #[arg(long, default_value = "http://127.0.0.1:8080", env = "CORVID_URL")]
        url: String,
        /// API token. Without one, a local guest token is requested.
        #[arg(long, env = "CORVID_TOKEN")]
        token: Option<String>,
    },
    #[command(flatten)]
    Offline(offline::Offline),
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    let args_command = args.command;
    match args_command {
        Some(Command::Mcp { url, token }) => {
            // stdout carries the protocol: no logging there.
            return mcp_bridge::run(url.trim_end_matches('/'), token).await;
        }
        Some(Command::Offline(cmd)) => {
            let data_path = args
                .data_path
                .unwrap_or_else(corvid_server::default_data_path);
            return offline::run(data_path, cmd).await;
        }
        None => {}
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let cfg = Config {
        listen: args.listen,
        data_path: args
            .data_path
            .unwrap_or_else(corvid_server::default_data_path),
        require_auth: !args.no_auth,
    };

    if args.dump_schema {
        let (_, _, _, api) = corvid_server::prepare(&cfg).await?;
        print!("{}", corvid_api::schema(api).sdl());
        return Ok(());
    }

    let server = corvid_server::start(cfg).await?;
    tracing::info!("CA certificate: http://{}/ca.crt", server.local_addr);
    if args.no_auth {
        tracing::warn!("API authentication is disabled (--no-auth)");
    }
    tokio::signal::ctrl_c().await?;
    Ok(())
}
