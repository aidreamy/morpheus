# Stations

Each session belongs to the Station that opened it. A local session uses the current machine. A remote Station runs the Morpheus harness and its tools against the workspace on that host.

In the TUI or GUI, use `/station` to open the searchable Station picker or `/station my-vps` to open a chat on that Station. `/station local` opens a local chat. The session list includes the Station name for indexed remote sessions. Opening a remote entry fetches its transcript from its Station. A desktop keeps the remote session ID, Station ID and session summary in its local index.

## Configure a Station

Open **Settings → Stations** or add an object keyed by stable ID to `setup.json`.

```json
{
  "stations": {
    "my-vps": {
      "name": "Development VPS",
      "url": "https://morpheus.example.com",
      "token_env": "MORPHEUS_VPS_TOKEN"
    }
  }
}
```

Use the same key when changing the name or URL. `MORPHEUS_STATIONS` takes the JSON object inside `stations` and overrides entries with matching IDs. Set each entry's token variable in the environment of the client.

## Run a Station on the VPS

Install the workspace and runtime dependencies for the Morpheus tools you use. Build the headless entrypoint with `cargo build --release --bin morpheus-server`. Use the following environment for the service.

| Variable | Purpose |
|---|---|
| `MORPHEUS_STATION_ID` | Stable ID that matches the client's configuration key |
| `MORPHEUS_STATION_TOKEN` | Bearer credential shared with authorized clients |
| `MORPHEUS_STATION_WORKSPACE` | Workspace on the Station, defaulting to the process working directory |
| `MORPHEUS_STATION_LISTEN` | Private loopback address, defaulting to `127.0.0.1:4096` |
| `MORPHEUS_CONFIG_DIR`, `MORPHEUS_DATA_DIR` | Existing configuration and data directory overrides |

Run `morpheus-server --http` under a dedicated service account behind an HTTPS reverse proxy. Keep the data directory persistent and provision model credentials on the Station. The proxy must forward the `Authorization` header and stream SSE responses. A Caddy site can use `reverse_proxy 127.0.0.1:4096`.

The service currently supports native Morpheus turns in Build, Ask and Yolo modes. The local app retains its existing features, including ACP and the split-agent interface.

## STDIO and WhatsApp

For a child process, `morpheus-server --stdio` accepts newline-delimited requests on stdin and writes framed responses and events to stdout. For example, the initialization frame is `{"id":1,"request":{"method":"initialize"}}`. Local desktop sessions continue using the existing in-process path.

To run new WhatsApp chat sessions on a configured remote Station, set `whatsapp.station` in `setup.json` or `MORPHEUS_WHATSAPP_STATION` in the bot environment. Use the existing WhatsApp pairing and access list. The selected Station remains bound to each chat session, including after configuration changes. Use `/session new` to start a new chat session after switching the default.
