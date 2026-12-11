//! ACP launches a stdio helper. The rmcp handler stays in the host process
//! with the live registry. The helper forwards bytes over authenticated
//! loopback and inherits its capability through the ACP server environment.

use std::io;
use std::net::Ipv4Addr;
use std::time::Duration;

use morpheus_agents::acp::{EnvVariable, McpServer, McpServerStdio};
use rmcp::ServiceExt;
use subtle::ConstantTimeEq;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Handle;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::timeout;

use super::{ManagerHistory, ManagerTools, SERVER_NAME};
use crate::harness::agent_coworkers::CoworkerRegistry;

pub const STDIO_COMMAND: &str = "__manager_mcp_stdio";
const PORT_ENV: &str = "MORPHEUS_MANAGER_MCP_PORT";
const TOKEN_ENV: &str = "MORPHEUS_MANAGER_MCP_TOKEN";
const TOKEN_LENGTH: usize = 64;
const AUTH_TIMEOUT: Duration = Duration::from_secs(2);
const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(10);

/// Owns the live grant for one TUI manager session. Dropping it stops the
/// MCP service and withdraws any work that has not been dispatched.
pub struct ManagerEndpoint {
    port: u16,
    token: watch::Sender<Option<String>>,
    tools: ManagerTools,
    listener: JoinHandle<()>,
}

impl std::fmt::Debug for ManagerEndpoint {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ManagerEndpoint")
            .finish_non_exhaustive()
    }
}

impl ManagerEndpoint {
    pub fn bind(runtime: &Handle, registry: CoworkerRegistry, manager_id: u64) -> io::Result<Self> {
        Self::bind_with_history(runtime, registry, manager_id, None)
    }

    pub fn bind_for_session(
        runtime: &Handle,
        registry: CoworkerRegistry,
        manager_id: u64,
        history: ManagerHistory,
    ) -> io::Result<Self> {
        Self::bind_with_history(runtime, registry, manager_id, Some(history))
    }

    fn bind_with_history(
        runtime: &Handle,
        registry: CoworkerRegistry,
        manager_id: u64,
        history: Option<ManagerHistory>,
    ) -> io::Result<Self> {
        let _runtime = runtime.enter();
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let listener = TcpListener::from_std(listener)?;
        let (token, active_token) = watch::channel(None);
        let tools = ManagerTools::new(registry, manager_id, history);
        let listener = runtime.spawn(serve_loopback(listener, active_token, tools.clone()));
        Ok(Self {
            port,
            token,
            tools,
            listener,
        })
    }

    /// Configure a new ACP connection and retire the previous connection's grant.
    pub fn registration(&self) -> io::Result<McpServer> {
        if !self.is_active() {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "The Manager grant has been revoked.",
            ));
        }
        let executable = std::env::current_exe()?;
        let mut secret = [0u8; TOKEN_LENGTH / 2];
        getrandom::fill(&mut secret).map_err(|error| {
            io::Error::other(format!("Could not create an MCP session token: {error}"))
        })?;
        let token: String = secret.iter().map(|byte| format!("{byte:02x}")).collect();
        self.token.send(Some(token.clone())).map_err(|_| {
            io::Error::new(
                io::ErrorKind::BrokenPipe,
                "The manager MCP listener has stopped",
            )
        })?;
        Ok(McpServer::Stdio(
            McpServerStdio::new(SERVER_NAME, executable)
                .args(vec![STDIO_COMMAND.into()])
                .env(vec![
                    EnvVariable::new(PORT_ENV, self.port.to_string()),
                    EnvVariable::new(TOKEN_ENV, token),
                ]),
        ))
    }

    pub fn is_active(&self) -> bool {
        self.tools.is_active() && !self.listener.is_finished()
    }

    pub fn tools_discovered(&self) -> bool {
        self.token
            .borrow()
            .as_ref()
            .is_some_and(|token| self.tools.discovered(token))
    }

    pub fn revoke(&self) {
        self.tools.revoke();
        self.token.send_replace(None);
        self.listener.abort();
    }
}

impl Drop for ManagerEndpoint {
    fn drop(&mut self) {
        self.revoke();
    }
}

async fn serve_loopback(
    listener: TcpListener,
    mut active_token: watch::Receiver<Option<String>>,
    tools: ManagerTools,
) {
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(error) => {
                log::warn!("Manager MCP listener closed: {error}");
                return;
            }
        };
        let token = active_token.borrow_and_update().clone();
        let Some(token) = token else {
            continue;
        };
        let connection_tools = tools.for_connection(active_token.clone(), token.clone());
        // Opening another ACP connection revokes the previous credential,
        // including a connection still unwinding after a pane restart.
        tokio::select! {
            biased;
            changed = active_token.changed() => {
                if changed.is_err() {
                    return;
                }
            }
            () = serve_connection(stream, &token, connection_tools) => {}
        }
    }
}

async fn serve_connection(mut stream: TcpStream, token: &str, tools: ManagerTools) {
    let mut presented = [0; TOKEN_LENGTH];
    if !matches!(
        timeout(AUTH_TIMEOUT, stream.read_exact(&mut presented)).await,
        Ok(Ok(_))
    ) || !bool::from(presented.as_slice().ct_eq(token.as_bytes()))
    {
        return;
    }
    match timeout(INITIALIZE_TIMEOUT, tools.serve(stream)).await {
        Ok(Ok(service)) => {
            let _ = service.waiting().await;
        }
        Ok(Err(error)) => log::debug!("Manager MCP initialization failed: {error}"),
        Err(_) => log::debug!("Manager MCP initialization timed out"),
    }
}

/// Run the helper invoked by ACP. Stdout carries only MCP protocol bytes.
pub async fn forward_stdio() -> io::Result<()> {
    let invalid_config = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Missing or invalid manager MCP session configuration",
        )
    };
    let port: u16 = std::env::var(PORT_ENV)
        .map_err(|_| invalid_config())?
        .parse()
        .map_err(|_| invalid_config())?;
    let token = std::env::var(TOKEN_ENV).map_err(|_| invalid_config())?;
    if port == 0
        || token.len() != TOKEN_LENGTH
        || !token.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(invalid_config());
    }
    let mut stream = timeout(
        AUTH_TIMEOUT,
        TcpStream::connect((Ipv4Addr::LOCALHOST, port)),
    )
    .await??;
    stream.write_all(token.as_bytes()).await?;
    let (mut incoming, mut outgoing) = stream.split();
    let (mut stdin, mut stdout) = rmcp::transport::stdio();
    tokio::select! {
        result = async {
            tokio::io::copy(&mut incoming, &mut stdout).await?;
            stdout.flush().await
        } => result,
        result = async {
            tokio::io::copy(&mut stdin, &mut outgoing).await?;
            outgoing.shutdown().await?;
            std::future::pending::<io::Result<()>>().await
        } => result,
    }
}
