#![forbid(unsafe_code)]
use clap::{Parser, Subcommand};
use ontobase_cli_sdk::{
    Embedded,
    language::Dialect,
    mcp::{Caller, DecisionService, serve_http, serve_stdio},
};
use ontobase_traits::{CommitEpoch, TenantId, TimestampNs};
use std::{net::SocketAddr, path::PathBuf, sync::Arc};
use tokio::{io::BufReader, net::TcpListener};

#[derive(Parser)]
#[command(
    name = "ontobase",
    version,
    about = "Embedded OntoBase database and MCP server"
)]
struct Cli {
    #[arg(long)]
    db: PathBuf,
    #[arg(long, default_value_t = 1)]
    tenant: u16,
    #[arg(long, default_value = "main")]
    branch: String,
    #[arg(long, default_value = "operator")]
    principal: String,
    #[arg(long, default_value = "default")]
    namespace: String,
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    /// Serve MCP on stdio or a bearer-authenticated loopback HTTP listener.
    Serve {
        #[arg(long)]
        listen: Option<SocketAddr>,
    },
    /// Execute a graph query against the pinned temporal view.
    Query {
        #[arg(long)]
        dialect: String,
        #[arg(long)]
        valid_at_ns: Option<i64>,
        #[arg(long)]
        commit: Option<u64>,
        #[arg(long, default_value = "{}")]
        params: String,
        statement: String,
    },
}
fn main() -> std::process::ExitCode {
    let cli = Cli::parse();
    let result = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())
        .and_then(|rt| rt.block_on(run(cli)));
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            std::process::ExitCode::FAILURE
        }
    }
}
async fn run(cli: Cli) -> Result<(), String> {
    let tenant = TenantId(cli.tenant);
    let database = Embedded::open(&cli.db, tenant, &cli.branch)
        .await
        .map_err(|e| e.to_string())?;
    match cli.command {
        Command::Serve { listen } => {
            let service = Arc::new(DecisionService::new(database.host()));
            let caller = Caller::external(tenant, cli.principal, cli.namespace, Default::default());
            if let Some(address) = listen {
                if !address.ip().is_loopback() {
                    return Err("HTTP requires a loopback listener".into());
                }
                let secret = std::env::var("ONTOBASE_MCP_TOKEN")
                    .map_err(|_| "configure ONTOBASE_MCP_TOKEN for local HTTP")?;
                let listener = TcpListener::bind(address)
                    .await
                    .map_err(|e| e.to_string())?;
                eprintln!(
                    "OntoBase MCP listening on {}",
                    listener.local_addr().map_err(|e| e.to_string())?
                );
                serve_http(listener, service, caller, &secret)
                    .await
                    .map_err(|e| e.to_string())
            } else {
                serve_stdio(
                    BufReader::new(tokio::io::stdin()),
                    tokio::io::stdout(),
                    service,
                    caller,
                )
                .await
                .map_err(|e| e.to_string())
            }
        }
        Command::Query {
            dialect,
            valid_at_ns,
            commit,
            params,
            statement,
        } => {
            let context = database
                .context(
                    &cli.principal,
                    &cli.namespace,
                    commit.map(CommitEpoch),
                    valid_at_ns.map(TimestampNs),
                )
                .await
                .map_err(|e| ontobase_cli_sdk::binding::diagnostic(&e).to_string())?;
            let dialect = Dialect::parse(&dialect).map_err(|e| serde_json::json!(e).to_string())?;
            let params=serde_json::from_str(&params).map_err(|_|serde_json::json!({"code":"InvalidInput","field":"params","message":"expected a JSON object of query parameters"}).to_string())?;
            let result = database
                .query(context, dialect, &statement, &params)
                .await
                .map_err(|e| ontobase_cli_sdk::binding::failure(e).to_string())?;
            println!(
                "{}",
                serde_json::to_string(&result).map_err(|e| e.to_string())?
            );
            Ok(())
        }
    }
}
