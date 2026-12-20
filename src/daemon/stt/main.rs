//! The `morpheus-sttd` binary.
//!
//! A thin shim over [`morpheus::daemon::stt::run`]: bind, serve, idle-exit.

fn main() {
    let code = morpheus::daemon::stt::run();
    std::process::exit(code);
}
