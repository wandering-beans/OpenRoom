//! Control the running desktop through its authenticated, loopback-only MCP endpoint.
#[path = "../../src/profile.rs"]
mod profile;
#[cfg(test)]
mod tests;

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use clap::{Parser, Subcommand};
use rmcp::{
    RoleClient, ServiceExt,
    model::{CallToolRequestParams, CallToolResult, ClientConfig, Implementation, Tool},
    service::{RunningService, ServiceError},
    transport::{
        StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use serde_json::{Map, Value, json};
use std::{
    ffi::OsString,
    fs::File,
    io::{self, Write},
    num::NonZeroU16,
    path::{Path, PathBuf},
    process::ExitCode,
    time::Duration,
};

#[derive(Parser)]
#[command(
    version,
    about = "Control the open OpenRoom catalog",
    after_help = "Use 'tools' for available operations and 'describe TOOL' for their JSON inputs.\n\
     Any tool can also be called as 'openroomctl TOOL [--json JSON | --input FILE]'.\n\
     Enable AI integration in OpenRoom. The CLI uses its port and OS credential.\n\
     Set OPENROOM_MCP_TOKEN to supply a token explicitly; use AE_DATA_DIR for another profile."
)]
struct Cli {
    /// Local MCP port (defaults to OpenRoom's configured port).
    #[arg(long, global = true)]
    port: Option<NonZeroU16>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List the available tools from the running app.
    Tools,
    /// Show a tool's description and exact JSON input schema.
    Describe { tool: String },
    /// Run any tool published by the running app.
    Call(Call),
    /// Wait for a background operation.
    Job {
        #[command(subcommand)]
        command: JobCommand,
    },
    #[command(external_subcommand)]
    Direct(Vec<OsString>),
}

#[derive(Subcommand)]
enum JobCommand {
    /// Print the terminal job result. Partial failures and cancellations exit nonzero.
    Wait { id: String },
}

#[derive(Parser)]
struct Call {
    /// Tool name as returned by 'tools'.
    tool: String,
    /// JSON object containing tool arguments (default: {}).
    #[arg(long, conflicts_with = "input")]
    json: Option<String>,
    /// Read a JSON object from a file, or from standard input with '-'.
    #[arg(long)]
    input: Option<PathBuf>,
    /// Save a JPEG or PNG preview (otherwise the JSON result) to a new file.
    #[arg(long)]
    out: Option<PathBuf>,
    /// Require the catalog path returned by get_app_state or preview_photo.
    #[arg(long, value_name = "PATH")]
    if_catalog: Option<String>,
}

impl Call {
    fn arguments(&self) -> Result<Map<String, Value>> {
        let mut args: Map<String, Value> = match (&self.json, self.input.as_deref()) {
            (Some(text), _) => serde_json::from_str(text)?,
            (_, Some(path)) if path == Path::new("-") => {
                serde_json::from_reader(io::stdin().lock())?
            }
            (_, Some(path)) => serde_json::from_reader(io::BufReader::new(
                File::open(path).with_context(|| format!("Reading {}", path.display()))?,
            ))?,
            _ => Map::new(),
        };
        if let Some(catalog) = &self.if_catalog {
            ensure!(
                !args.contains_key("expected_catalog"),
                "Specify the catalog guard only once"
            );
            args.insert("expected_catalog".into(), json!(catalog));
        }
        Ok(args)
    }
}

type Session = RunningService<RoleClient, ClientConfig>;

async fn connect(port: Option<NonZeroU16>) -> Result<Session> {
    let supplied_token = std::env::var("OPENROOM_MCP_TOKEN").ok();
    let (port, token) = if let (Some(port), Some(token)) = (port, supplied_token.as_ref()) {
        (port.get(), token.clone())
    } else {
        let data = std::env::var_os("AE_DATA_DIR")
            .map(PathBuf::from)
            .or_else(|| dirs::data_dir().map(|path| profile::default_directory(path.join(profile::APP_ID))))
            .context("Cannot locate the OpenRoom data directory")?;
        let config = profile::read_config(&data)?;
        ensure!(
            config.enabled,
            "Enable AI integration in OpenRoom preferences"
        );
        ensure!(
            port.is_none_or(|port| port.get() == config.port),
            "Set OPENROOM_MCP_TOKEN to use a different port from OpenRoom preferences"
        );
        let token = match supplied_token {
            Some(token) => token,
            None => profile::credential(&data)?.get_password()
                .context("Cannot read OpenRoom's OS credential. Copy the token in AI integration and set OPENROOM_MCP_TOKEN")?,
        };
        (config.port, token)
    };
    let token = token.trim();
    ensure!(
        !token.is_empty() && !token.chars().any(char::is_whitespace),
        "Invalid MCP token"
    );
    let client = reqwest::Client::builder()
        // The desktop updater can enable rustls without a default provider in workspace builds.
        .tls_backend_native()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(5))
        .build()?;
    let config =
        StreamableHttpClientTransportConfig::with_uri(format!("http://127.0.0.1:{port}/mcp"))
            .auth_header(token)
            .reinit_on_expired_session(false);
    let transport = StreamableHttpClientTransport::with_client(client, config);
    let info = ClientConfig::new(
        Default::default(),
        Implementation::new("openroomctl", env!("CARGO_PKG_VERSION")),
    );
    tokio::time::timeout(Duration::from_secs(10), info.serve(transport))
        .await
        .context("Timed out connecting to OpenRoom")?
        .with_context(|| {
            format!(
                "Cannot connect to OpenRoom on port {port}. Check the app, AI integration and token"
            )
        })
}

struct Failure {
    exit: u8,
    details: Value,
}

impl Failure {
    fn message(exit: u8, error: impl std::fmt::Display) -> Self {
        Self {
            exit,
            details: json!({"error":error.to_string()}),
        }
    }

    fn rpc(error: ServiceError) -> Self {
        match error {
            ServiceError::McpError(_) => Self::message(4, error),
            _ => Self::message(
                3,
                format!("{error}. Check saved state before repeating a write"),
            ),
        }
    }

    fn tool(details: Value) -> Self {
        let exit = match details["code"].as_str() {
            Some("revision_conflict" | "catalog_changed") => 5,
            _ => 4,
        };
        Self { exit, details }
    }
}

async fn call(
    session: &Session,
    tool: &str,
    args: Map<String, Value>,
) -> Result<CallToolResult, Failure> {
    let response = session
        .call_tool(CallToolRequestParams::new(tool.to_owned()).with_arguments(args))
        .await
        .map_err(Failure::rpc)?;
    if response.is_error == Some(true) {
        return Err(Failure::tool(
            response
                .structured_content
                .unwrap_or_else(|| json!({"content":response.content})),
        ));
    }
    Ok(response)
}

async fn describe(session: &Session, name: &str) -> Result<Tool, Failure> {
    session
        .list_all_tools()
        .await
        .map_err(Failure::rpc)?
        .into_iter()
        .find(|tool| tool.name == name)
        .ok_or_else(|| Failure::message(4, format!("Unknown tool: {name}")))
}

fn output_file(path: &Path) -> Result<tempfile::NamedTempFile> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => anyhow::bail!("Output already exists: {}", path.display()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    Ok(tempfile::NamedTempFile::new_in(parent)?)
}

fn result_value(
    response: CallToolResult,
    output: Option<(&Path, tempfile::NamedTempFile)>,
) -> Result<Value> {
    let mut images = response.content.iter().filter_map(|block| block.as_image());
    let image = images.next();
    if output.is_none() && image.is_some() {
        return Ok(serde_json::to_value(response)?);
    }
    ensure!(
        images.next().is_none(),
        "Multiple images require JSON output on stdout"
    );
    let mut value = response
        .structured_content
        .unwrap_or_else(|| json!({"content":response.content}));
    if let Some((path, mut file)) = output {
        if let Some(image) = image {
            ensure!(matches!(image.mime_type.as_str(), "image/jpeg" | "image/png"), "Expected a JPEG or PNG image");
            let bytes = STANDARD.decode(&image.data)?;
            file.write_all(&bytes)?;
        } else {
            serde_json::to_writer(file.as_file_mut(), &value)?;
            file.write_all(b"\n")?;
        }
        file.persist_noclobber(path)
            .with_context(|| format!("Saving {}", path.display()))?;
        if let Some(object) = value.as_object_mut() {
            object.insert("output".into(), json!(path));
        }
    }
    Ok(value)
}

fn job_exit(job: &Value) -> u8 {
    let failed_items = ["/result/errors", "/result/scan/errors"].iter().any(|path| {
        job.pointer(path)
            .and_then(Value::as_array)
            .is_some_and(|errors| !errors.is_empty())
    });
    let failed_previews = job
        .pointer("/result/previews/failed")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let paused = job
        .pointer("/result/previews/paused")
        .and_then(Value::as_bool)
        == Some(true);
    if job["status"] == "completed" && !failed_items && failed_previews == 0 && !paused {
        0
    } else {
        6
    }
}

async fn execute(
    session: &Session,
    command: Command,
    args: Map<String, Value>,
) -> Result<(Value, u8), Failure> {
    match command {
        Command::Tools => {
            let tools = session.list_all_tools().await.map_err(Failure::rpc)?;
            Ok((
                Value::Array(
                    tools
                        .into_iter()
                        .map(|t| json!({"name":t.name,"description":t.description}))
                        .collect(),
                ),
                0,
            ))
        }
        Command::Describe { tool } => Ok((json!(describe(session, &tool).await?), 0)),
        Command::Call(request) => {
            if args.contains_key("expected_catalog")
                && !session.peer_info().is_some_and(|info| {
                    info.capabilities
                        .experimental
                        .as_ref()
                        .is_some_and(|c| profile::catalog_guards().iter().any(|key| c.contains_key(key)))
                })
            {
                return Err(Failure::message(
                    4,
                    "This OpenRoom version does not support the catalog guard",
                ));
            }
            let output = request
                .out
                .as_deref()
                .map(|path| output_file(path).map(|file| (path, file)))
                .transpose()
                .map_err(|e| Failure::message(1, e))?;
            let response = call(session, &request.tool, args).await?;
            let value = result_value(response, output).map_err(|e| {
                Failure::message(
                    1,
                    format!("The operation returned, but its output could not be saved: {e:#}"),
                )
            })?;
            Ok((value, 0))
        }
        Command::Job {
            command: JobCommand::Wait { id },
        } => loop {
            let args = Map::from_iter([("job_id".into(), json!(id))]);
            let response = call(session, "get_job", args).await?;
            let job = response
                .structured_content
                .ok_or_else(|| Failure::message(4, "Missing job result"))?;
            if job["status"] != "running" {
                let exit = job_exit(&job);
                return Ok((job, exit));
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        },
        Command::Direct(_) => unreachable!(),
    }
}

async fn run(mut cli: Cli) -> Result<u8, Failure> {
    if let Command::Direct(words) = cli.command {
        let prefix = [OsString::from("openroomctl"), OsString::from("call")];
        let mut direct = Cli::parse_from(prefix.into_iter().chain(words));
        direct.port = direct.port.or(cli.port);
        cli = direct;
    }
    let args = match &cli.command {
        Command::Call(request) => request.arguments().map_err(|e| Failure::message(2, e))?,
        _ => Map::new(),
    };
    let mut session = connect(cli.port)
        .await
        .map_err(|error| Failure::message(3, format!("{error:#}")))?;
    let result = execute(&session, cli.command, args).await;
    // A teardown error must not turn an acknowledged write into a request to retry it.
    let _ = session.close().await;
    let (value, exit) = result?;
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "{value}").map_err(|e| Failure::message(1, e))?;
    Ok(exit)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    match run(Cli::parse()).await {
        Ok(code) => ExitCode::from(code),
        Err(failure) => {
            eprintln!("{}", failure.details);
            ExitCode::from(failure.exit)
        }
    }
}
