//! The `ruse-supervisor` daemon for zero-downtime restarts.

use std::{env, process::ExitCode, time::Duration};

use ruse_restart::{Config, Supervisor};

const USAGE: &str = "\
ruse-supervisor

Holds the public listener for a Ruse app and forwards connections to Ruse
workers. Start a new build of the app to hand new connections to it and drain
the previous worker.

USAGE:
    ruse-supervisor --listen <ADDRESS> [OPTIONS]

OPTIONS:
    -l, --listen <ADDRESS>       Public address to bind, for example 0.0.0.0:3000
        --drain-timeout <SECS>   Seconds to let old workers drain [default: 30]
        --handoff-delay <SECS>   Seconds a new worker stays on standby before
                                 the old worker drains [default: 2]
        --state-dir <PATH>       Discovery directory shared with workers
    -h, --help                   Print this help
    -V, --version                Print the version
";

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("ruse-supervisor: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut listen: Option<String> = None;
    let mut config = Config::new();
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-l" | "--listen" => {
                listen = Some(
                    args.next()
                        .ok_or("--listen needs an address such as 0.0.0.0:3000")?,
                );
            }
            "--drain-timeout" => {
                let value = args.next().ok_or("--drain-timeout needs seconds")?;
                let seconds: u64 = value
                    .parse()
                    .map_err(|_| format!("invalid drain timeout: {value}"))?;
                config = config.drain_timeout(Duration::from_secs(seconds));
            }
            "--handoff-delay" => {
                let value = args.next().ok_or("--handoff-delay needs seconds")?;
                let seconds: u64 = value
                    .parse()
                    .map_err(|_| format!("invalid handoff delay: {value}"))?;
                config = config.handoff_delay(Duration::from_secs(seconds));
            }
            "--state-dir" => {
                let value = args.next().ok_or("--state-dir needs a path")?;
                config = config.state_dir(value);
            }
            "-h" | "--help" => {
                print!("{USAGE}");
                return Ok(());
            }
            "-V" | "--version" => {
                println!("ruse-supervisor {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            other => return Err(format!("unknown argument: {other}\n\n{USAGE}").into()),
        }
    }
    let listen = listen.ok_or_else(|| format!("missing --listen\n\n{USAGE}"))?;
    let supervisor = Supervisor::bind_with(listen, config).await?;
    println!(
        "ruse-supervisor: listening on {}, waiting for Ruse workers",
        supervisor.local_addr()
    );
    tokio::select! {
        result = supervisor.run() => result?,
        _ = tokio::signal::ctrl_c() => {}
    }
    Ok(())
}
