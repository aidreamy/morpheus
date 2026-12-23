use morpheus::{
    server::{self, Service},
    setup::Setup,
    station,
};

fn main() {
    if morpheus::mcp_server::run_stdio_subcommand() {
        return;
    }
    if let Err(error) = run() {
        eprintln!("morpheus-server: {error}");
        std::process::exit(1);
    }
}

#[tokio::main]
async fn run() -> Result<(), String> {
    dotenvy::dotenv().ok();
    let mut args = std::env::args_os().skip(1);
    let transport = args.next();
    if args.next().is_some()
        || !matches!(
            transport.as_deref().and_then(|arg| arg.to_str()),
            None | Some("--stdio" | "--http" | "--help" | "-h")
        )
    {
        return Err("Usage: morpheus-server [--stdio | --http]".into());
    }
    if transport
        .as_deref()
        .is_some_and(|arg| arg == "--help" || arg == "-h")
    {
        println!("Usage: morpheus-server [--stdio | --http]");
        return Ok(());
    }
    let http = transport.as_deref().is_some_and(|arg| arg == "--http");
    let id = if http {
        let id = std::env::var("MORPHEUS_STATION_ID")
            .map_err(|_| "Set MORPHEUS_STATION_ID for the network Station")?;
        if id == station::LOCAL {
            return Err("The Station ID 'local' is reserved for STDIO".into());
        }
        id
    } else {
        station::LOCAL.into()
    };
    let workspace = match std::env::var_os("MORPHEUS_STATION_WORKSPACE") {
        Some(workspace) => workspace.into(),
        None => std::env::current_dir().map_err(|error| error.to_string())?,
    };
    if let Err(error) = morpheus::util::logger::try_init("station") {
        eprintln!("morpheus-server: logging disabled: {error}");
    }
    let service = Service::new(id, &workspace, &Setup::load())?;
    if http {
        let address = std::env::var("MORPHEUS_STATION_LISTEN")
            .unwrap_or_else(|_| "127.0.0.1:4096".into())
            .parse()
            .map_err(|error| format!("Invalid MORPHEUS_STATION_LISTEN: {error}"))?;
        let token = std::env::var("MORPHEUS_STATION_TOKEN")
            .map_err(|_| "Set MORPHEUS_STATION_TOKEN for the network Station")?;
        server::serve_http(service, address, token).await
    } else {
        server::serve_stdio(service).await
    }
}
