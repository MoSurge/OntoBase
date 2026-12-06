#![forbid(unsafe_code)]
use clap::{Parser, Subcommand};
use ontobase_cli_sdk::binding::consistency_view;
use ontobase_cli_sdk::{
    Embedded,
    language::Dialect,
    mcp::{Caller, DecisionService, serve_http, serve_stdio},
};
use ontobase_query::GovernanceView;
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
    /// Import local UTF-8 RDF under an idempotency key and an authorized source commit.
    ImportRdf {
        #[arg(long)]
        commit: u64,
        #[arg(long)]
        valid_at_ns: Option<i64>,
        #[arg(long)]
        format: String,
        #[arg(long)]
        base: Option<String>,
        #[arg(long)]
        key: String,
        input: PathBuf,
    },
    /// Atomically write this authorized RDF projection to a local file.
    ExportRdf {
        #[arg(long)]
        commit: u64,
        #[arg(long)]
        valid_at_ns: Option<i64>,
        #[arg(long)]
        format: String,
        #[arg(long)]
        inferred: bool,
        #[arg(long, default_value="global",value_parser=consistency_view)]
        consistency_view: GovernanceView,
        output: PathBuf,
    },
    /// Query the W3C read-only profile at a fixed source commit.
    Sparql {
        #[arg(long, default_value="global",value_parser=consistency_view)]
        consistency_view: GovernanceView,
        #[arg(long)]
        commit: u64,
        #[arg(long)]
        valid_at_ns: Option<i64>,
        statement: String,
    },
    /// Ground a JSON text or model-slot query at a pinned, authorized snapshot.
    Ground {
        #[arg(long)]
        commit: u64,
        #[arg(long)]
        valid_at_ns: i64,
        #[arg(long, default_value_t = 10)]
        top_k: u8,
        input: PathBuf,
    },
    /// Submit one extraction envelope from a UTF-8 JSON file at an explicit source commit.
    Extract {
        #[arg(long)]
        commit: u64,
        #[arg(long)]
        valid_at_ns: i64,
        input: PathBuf,
    },
    /// Export a constrained grammar for one class at a pinned snapshot.
    Grammar {
        #[arg(long)]
        class: String,
        #[arg(long, default_value = "llguidance")]
        format: String,
        #[arg(long)]
        commit: Option<u64>,
        #[arg(long)]
        valid_at_ns: Option<i64>,
    },
    /// Serve MCP on stdio or a bearer-authenticated loopback HTTP listener.
    Serve {
        #[arg(long)]
        listen: Option<SocketAddr>,
        /// Enable scoped archive operations for this branch and authenticated caller.
        #[arg(long)]
        archives: bool,
        /// Enable scoped, read-only W3C query and export handles.
        #[arg(long)]
        w3c: bool,
        /// Expose authorized memory reads on the server-bound branch.
        #[arg(long)]
        memory: bool,
        /// Bind this operator's public memory writes at the current branch generation and schema.
        #[arg(long, requires = "memory")]
        memory_writes: bool,
        /// Trusted stream mapping and dwell thresholds (JSON).
        #[arg(long, requires = "memory_writes")]
        stream_config: Option<PathBuf>,
    },
    /// Materialize the three authorized Iceberg tables at a source commit.
    ExportLake {
        #[arg(long)]
        commit: u64,
    },
    /// Read the pinned lake publication for the current caller.
    InspectLake {
        #[arg(long)]
        commit: u64,
    },
    /// Copy the three published Iceberg tables and sidecars to a new local directory.
    LakeFiles {
        #[arg(long)]
        commit: u64,
        directory: PathBuf,
    },
    /// Export an authorized full branch into a new directory.
    ExportBundle {
        #[arg(long)]
        commit: u64,
        directory: PathBuf,
    },
    /// Restore a verified archive into the selected empty target branch.
    ImportBundle {
        #[arg(long)]
        commit: u64,
        #[arg(long)]
        key: String,
        directory: PathBuf,
    },
    /// Submit a typed memory or telemetry operation from a local JSON document.
    Memory {
        #[arg(long)]
        commit: u64,
        #[arg(long)]
        valid_at_ns: i64,
        #[arg(long)]
        stream_config: Option<PathBuf>,
        input: PathBuf,
    },
    /// Execute a graph query against the pinned temporal view.
    Query {
        #[arg(long, default_value="global",value_parser=consistency_view)]
        consistency_view: GovernanceView,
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
fn archive_control() -> ontobase_traits::ActionControl {
    ontobase_traits::ActionControl::new(std::time::Duration::from_secs(300))
}
fn read_json<T: serde::de::DeserializeOwned>(path: &std::path::Path) -> Result<T, String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take((1 << 20) + 1).read_to_end(&mut bytes))
        .map_err(|e| e.to_string())?;
    if bytes.len() > 1 << 20 {
        return Err("input exceeds 1 MiB".into());
    }
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}
fn main() -> std::process::ExitCode {
    let cli = Cli::parse();
    let result = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())
        .and_then(|rt| rt.block_on(Box::pin(run(cli))));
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
        Command::ImportRdf {
            commit,
            valid_at_ns,
            format,
            base,
            key,
            input,
        } => {
            use std::io::Read;
            let ctx = database
                .context(
                    &cli.principal,
                    &cli.namespace,
                    Some(CommitEpoch(commit)),
                    valid_at_ns.map(TimestampNs),
                )
                .await
                .map_err(|e| e.to_string())?;
            let mut bytes = Vec::new();
            std::fs::File::open(input)
                .and_then(|f| {
                    // Preserve up to one full UTF-8 scalar at the input budget boundary.
                    f.take(ontobase_cli_sdk::rdf::MAX_DOCUMENT as u64 + 4)
                        .read_to_end(&mut bytes)
                })
                .map_err(|e| e.to_string())?;
            let receipt = ontobase_cli_sdk::interop::import_rdf(
                &database,
                &ctx,
                format.parse()?,
                &bytes,
                base.as_deref(),
                &key,
                &Default::default(),
            )
            .await
            .map_err(|e| ontobase_cli_sdk::binding::w3c_error(e).to_string())?;
            println!("{}", ontobase_cli_sdk::binding::rdf_receipt(receipt));
            Ok(())
        }
        Command::ExportRdf {
            consistency_view,
            commit,
            valid_at_ns,
            format,
            inferred,
            output,
        } => {
            use std::io::Write;
            let ctx = database
                .context(
                    &cli.principal,
                    &cli.namespace,
                    Some(CommitEpoch(commit)),
                    valid_at_ns.map(TimestampNs),
                )
                .await
                .map_err(|e| e.to_string())?;
            let bytes = ontobase_cli_sdk::interop::export_rdf_with_view(
                &database,
                ctx,
                format.parse()?,
                inferred,
                consistency_view,
            )
            .await
            .map_err(|e| ontobase_cli_sdk::binding::w3c_error(e).to_string())?;
            let parent = output
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(std::path::Path::new("."));
            let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
            file.write_all(&bytes)
                .and_then(|_| file.as_file().sync_all())
                .map_err(|e| e.to_string())?;
            file.persist(output).map_err(|e| e.to_string())?;
            Ok(())
        }
        Command::Sparql {
            consistency_view,
            commit,
            valid_at_ns,
            statement,
        } => {
            let ctx = database
                .context(
                    &cli.principal,
                    &cli.namespace,
                    Some(CommitEpoch(commit)),
                    valid_at_ns.map(TimestampNs),
                )
                .await
                .map_err(|e| e.to_string())?;
            let answer = ontobase_cli_sdk::interop::sparql_with_view(
                &database,
                ctx,
                &statement,
                consistency_view,
            )
            .await
            .map_err(|e| ontobase_cli_sdk::binding::w3c_error(e).to_string())?;
            println!("{answer}");
            Ok(())
        }
        Command::Ground {
            commit,
            valid_at_ns,
            top_k,
            input,
        } => {
            let ctx = database
                .context(
                    &cli.principal,
                    &cli.namespace,
                    Some(CommitEpoch(commit)),
                    Some(TimestampNs(valid_at_ns)),
                )
                .await
                .map_err(|e| e.to_string())?;
            let caller = Caller::external(tenant, ctx.principal, ctx.namespace, ctx.policy_tags);
            let args = serde_json::json!({"scope":{"branch":cli.branch,"commit":commit.to_string(),
                "valid_at_ns":valid_at_ns.to_string()}, "query":read_json::<serde_json::Value>(&input)?,
                "top_k":top_k});
            let mut result = DecisionService::new(database.host())
                .call(
                    &caller,
                    "onto_ground_entities",
                    args,
                    &ontobase_cli_sdk::mcp::CallCancel::default(),
                )
                .await
                .map_err(|e| ontobase_cli_sdk::binding::diagnostic(&e).to_string())?;
            if let Some(response) = result.as_object_mut() {
                response.remove("context_id");
            }
            println!("{result}");
            Ok(())
        }
        Command::Extract {
            commit,
            valid_at_ns,
            input,
        } => {
            use std::io::Read;
            let mut buf = Vec::new();
            std::fs::File::open(input)
                .and_then(|f| f.take((1 << 20) + 1).read_to_end(&mut buf))
                .map_err(|e| e.to_string())?;
            if buf.len() > 1 << 20 {
                return Err("input exceeds 1 MiB".into());
            }
            let input = serde_json::from_slice(&buf).map_err(|e| e.to_string())?;
            let ctx = database
                .context(
                    &cli.principal,
                    &cli.namespace,
                    Some(CommitEpoch(commit)),
                    Some(TimestampNs(valid_at_ns)),
                )
                .await
                .map_err(|e| e.to_string())?;
            let control = ontobase_traits::ActionControl::new(std::time::Duration::from_secs(20));
            let value =
                ontobase_cli_sdk::extraction::submit(&database.host(), &ctx, input, control)
                    .await
                    .map_err(|e| ontobase_cli_sdk::binding::diagnostic(&e).to_string())?;
            println!("{value}");
            Ok(())
        }
        Command::Grammar {
            class,
            format,
            commit,
            valid_at_ns,
        } => {
            let ctx = database
                .context(
                    &cli.principal,
                    &cli.namespace,
                    commit.map(CommitEpoch),
                    valid_at_ns.map(TimestampNs),
                )
                .await
                .map_err(|e| e.to_string())?;
            let value =
                ontobase_cli_sdk::extraction::grammar(&database.host(), &ctx, &class, &format)
                    .await
                    .map_err(|e| ontobase_cli_sdk::binding::diagnostic(&e).to_string())?;
            println!("{value}");
            Ok(())
        }
        Command::LakeFiles { commit, directory } => {
            let ctx = database
                .context(
                    &cli.principal,
                    &cli.namespace,
                    Some(CommitEpoch(commit)),
                    None,
                )
                .await
                .map_err(|e| e.to_string())?;
            let result = ontobase_cli_sdk::archive::lake_files::export(
                &database.host(),
                &ctx,
                &directory,
                &archive_control(),
            )
            .await
            .map_err(|e| ontobase_cli_sdk::binding::diagnostic(&e).to_string())?;
            println!("{result}");
            Ok(())
        }
        Command::ExportLake { commit } | Command::InspectLake { commit } => {
            use ontobase_cli_sdk::archive::{Archives, Operation};
            let ctx = database
                .context(
                    &cli.principal,
                    &cli.namespace,
                    Some(CommitEpoch(commit)),
                    None,
                )
                .await
                .map_err(|e| e.to_string())?;
            let op = if matches!(cli.command, Command::ExportLake { .. }) {
                Operation::ExportLake {}
            } else {
                Operation::InspectLake {}
            };
            let result = Archives::default()
                .run(&database.host(), &ctx, op, &archive_control())
                .await
                .map_err(|e| ontobase_cli_sdk::binding::diagnostic(&e).to_string())?;
            println!("{result}");
            Ok(())
        }
        Command::ExportBundle {
            commit,
            ref directory,
        }
        | Command::ImportBundle {
            commit,
            ref directory,
            ..
        } => {
            let ctx = database
                .context(
                    &cli.principal,
                    &cli.namespace,
                    Some(CommitEpoch(commit)),
                    None,
                )
                .await
                .map_err(|e| e.to_string())?;
            let host = database.host();
            let control = archive_control();
            let result = if let Command::ImportBundle { ref key, .. } = cli.command {
                ontobase_cli_sdk::archive::directory::restore(&host, &ctx, directory, key, &control)
                    .await
            } else {
                ontobase_cli_sdk::archive::directory::export(&host, &ctx, directory, &control).await
            }
            .map_err(|e| ontobase_cli_sdk::binding::diagnostic(&e).to_string())?;
            println!("{result}");
            Ok(())
        }
        Command::Memory {
            commit,
            valid_at_ns,
            stream_config,
            input,
        } => {
            let operations = ontobase_cli_sdk::memory_api::MemoryOperations::default();
            let mut ctx = database
                .context(
                    &cli.principal,
                    &cli.namespace,
                    Some(CommitEpoch(commit)),
                    Some(TimestampNs(valid_at_ns)),
                )
                .await
                .map_err(|e| e.to_string())?;
            if cli.principal == "operator" {
                ctx.policy_tags.insert("memory-slot-authority".into());
            }
            if let Some(path) = stream_config {
                operations
                    .bind_local(
                        &database.host(),
                        &ctx,
                        &cli.db.join("raw"),
                        read_json(&path)?,
                        &archive_control(),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
            }
            let value = operations
                .run(
                    &database.host(),
                    &ctx,
                    read_json(&input)?,
                    &archive_control(),
                )
                .await
                .map_err(|e| ontobase_cli_sdk::binding::diagnostic(&e).to_string())?;
            println!("{value}");
            Ok(())
        }
        Command::Serve {
            listen,
            archives,
            w3c,
            memory,
            memory_writes,
            stream_config,
        } => {
            let mut service = DecisionService::new(database.host());
            if archives {
                service = service.with_archive_branch(database.branch().clone());
            }
            let mut tags = ontobase_traits::PolicyTagSet::default();
            if memory {
                let operations =
                    Arc::new(ontobase_cli_sdk::memory_api::MemoryOperations::default());
                if memory_writes {
                    if cli.principal != "operator" {
                        return Err("memory writer requires the operator grant".into());
                    }
                    tags.insert("memory-slot-authority".into());
                    let mut ctx = database
                        .context(&cli.principal, &cli.namespace, None, Some(TimestampNs(0)))
                        .await
                        .map_err(|e| e.to_string())?;
                    ctx.policy_tags = tags.clone();
                    if let Some(path) = stream_config {
                        operations
                            .bind_local(
                                &database.host(),
                                &ctx,
                                &cli.db.join("raw"),
                                read_json(&path)?,
                                &archive_control(),
                            )
                            .await
                            .map_err(|e| e.to_string())?;
                    }
                    operations
                        .allow_public_writes(&database.host(), &ctx, &archive_control())
                        .await
                        .map_err(|e| e.to_string())?;
                }
                service = service.with_memory(database.branch().clone(), operations);
            }
            if w3c {
                service = service
                    .with_w3c(Arc::new(database))
                    .map_err(|e| e.to_string())?;
            }
            let service = Arc::new(service);
            let caller = Caller::external(tenant, cli.principal, cli.namespace, tags);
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
            consistency_view,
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
                .query_with_view(context, dialect, &statement, &params, consistency_view)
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
