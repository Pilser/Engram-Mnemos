//! `engram-harness` — the control plane binary.
//!
//! Thin by design: load the env files, parse the two flags, load the config,
//! [`boot`](engram_harness_app::boot), wait for a signal, stop cleanly.
//!
//! Exit codes are meaningful to an operator's process supervisor (systemd,
//! Docker's restart policy):
//!
//! * `0` — clean shutdown after a signal;
//! * `1` — the harness started but its shutdown was incomplete;
//! * `2` — usage error;
//! * `3` — the harness could not start at all (a bind, or the registry).

use engram_harness_app::{boot, HarnessConfig};

/// Load `.env` files if present: next to the binary, then the current directory.
///
/// Every failure is ignored: an absent `.env` is the normal case for a deployed
/// binary whose environment is set by its supervisor.
fn load_env_files() {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let _ = dotenvy::from_filename_override(dir.join(".env"));
        }
    }
    let _ = dotenvy::dotenv();
}

/// The usage text. Angle brackets rather than quotes: a `"..."` inside a string
/// literal is a compile error, not a doc.
const USAGE: &str = "\
engram-harness — control plane for isolated Engram instances

USAGE:
    engram-harness            start the harness
    engram-harness --help     print this text
    engram-harness --version  print the version

ENVIRONMENT:
    ENGRAM_HARNESS_DATA_DIR          root for per-instance data (canonicalised)
    ENGRAM_HARNESS_STATE_DB          the turso registry
    ENGRAM_HARNESS_PROVIDER_SOCKET   the egress listener
    ENGRAM_HARNESS_HTTP_ADDR         portal bind address
    ENGRAM_HARNESS_HTTP_PORT         portal port
    ENGRAM_HARNESS_TOKEN            portal bearer; empty = loopback trust only

    See engram-harness/deploy/.env.example for the full list.
";

/// What the command line asked for.
enum Command {
    /// Start the harness.
    Serve,
    /// Start the harness after loading `--config <path>` as a dotenv file.
    ServeWithConfig(String),
    /// Print usage and exit zero.
    Help,
    /// Print the version and exit zero.
    Version,
    /// Print a message and usage, then exit two.
    Invalid(String),
}

/// Parse the arguments. No clap: a handful of flags do not justify a dependency.
///
/// `--config <path>` loads a dotenv file before `HarnessConfig::load` reads the
/// environment. Values already in the environment win, so `--config` cannot
/// silently override an explicit `ENGRAM_HARNESS_*` export.
fn parse_args(args: &[String]) -> Command {
    let mut command = Command::Serve;
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "-h" | "--help" => command = Command::Help,
            "-V" | "--version" => command = Command::Version,
            "-c" | "--config" => {
                index += 1;
                match args.get(index) {
                    Some(path) => command = Command::ServeWithConfig(path.clone()),
                    None => {
                        return Command::Invalid("--config needs a path argument".to_owned())
                    }
                }
            }
            other => return Command::Invalid(format!("unknown argument {other:?}")),
        }
        index += 1;
    }
    command
}

/// Run the harness until a signal arrives. Returns the process exit code.
async fn run() -> i32 {
    let cfg = match HarnessConfig::load() {
        Ok(cfg) => cfg,
        Err(error) => {
            eprintln!("engram-harness: error: {error}");
            return 3;
        }
    };

    let runtime = match boot(cfg).await {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("engram-harness: error: cannot start: {error}");
            return 3;
        }
    };

    // 8. The only wait. `select!` rather than two sequential awaits: SIGTERM
    //    would otherwise only be seen after Ctrl-C, which never arrives in a
    //    container.
    signal().await;
    eprintln!("engram-harness: stopping; every owned container will be stopped");

    match runtime.stop().await {
        Ok(report) => {
            eprintln!(
                "engram-harness: stopped {} container(s), unlinked {} socket(s)",
                report.stopped.len(),
                report.unlinked.len()
            );
            0
        }
        Err(error) => {
            eprintln!("engram-harness: warning: {error}");
            1
        }
    }
}

/// Resolve when the process is asked to stop.
///
/// Without a SIGTERM handler the process dies immediately and its containers keep
/// running. A failure to install the handler is logged and the process waits
/// forever, which is the behaviour it had before — never a reason to exit into a
/// half-stopped state.
async fn signal() {
    let mut terminate = match tokio::signal::unix::signal(
        tokio::signal::unix::SignalKind::terminate(),
    ) {
        Ok(handle) => handle,
        Err(error) => {
            eprintln!("engram-harness: cannot install the SIGTERM handler: {error}");
            return std::future::pending::<()>().await;
        }
    };
    tokio::select! {
        _ = terminate.recv() => eprintln!("engram-harness: SIGTERM received"),
        _ = tokio::signal::ctrl_c() => eprintln!("engram-harness: interrupt received"),
    }
}

#[tokio::main]
async fn main() {
    load_env_files();
    let args: Vec<String> = std::env::args().collect();
    let code = match parse_args(&args) {
        Command::Help => {
            print!("{USAGE}");
            0
        }
        Command::Version => {
            println!("engram-harness {}", env!("CARGO_PKG_VERSION"));
            0
        }
        Command::Invalid(message) => {
            eprintln!("engram-harness: error: {message}\n\n{USAGE}");
            2
        }
        Command::Serve => run().await,
        Command::ServeWithConfig(path) => {
            // A missing or unreadable file is fatal: silently serving with
            // defaults would bind the wrong port and look like a hang.
            match dotenvy::from_path(&path) {
                Ok(()) => run().await,
                Err(error) => {
                    eprintln!("engram-harness: error: cannot read config {path}: {error}");
                    3
                }
            }
        }
    };
    if code != 0 {
        std::process::exit(code);
    }
}
