//! Disposable Postgres test runner: provision, migrate, test, tear down.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use clap::Parser;

/// Developer tasks against a disposable Postgres in Docker.
#[derive(Parser)]
#[command(name = "xtask")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

/// Available xtask subcommands.
#[derive(clap::Subcommand)]
enum Cmd {
    /// Provision ephemeral Postgres, apply schema, run srs-db tests, tear down.
    Test {
        /// Leave the container running and print connection info.
        #[arg(long)]
        keep: bool,
        /// Host port to publish Postgres on.
        #[arg(long, default_value_t = 5433)]
        port: u16,
    },
    /// One-shot: start a throwaway Postgres, run the srs-tui `card_review`
    /// example against it, then always stop the Postgres.
    CardReview,
}

#[tokio::main]
async fn main() -> Result<()> {
    let Cli { cmd } = Cli::parse();
    match cmd {
        Cmd::Test { keep, port } => {
            let container = format!("srs-db-test-{}", std::process::id());
            let outcome = run_tests(&container, port).await;
            if keep {
                println!("container: {container}");
                println!("DATABASE_URL=postgresql://postgres:test@127.0.0.1:{port}/postgres");
            } else {
                stop_container(&container);
            }
            if !outcome? {
                std::process::exit(1);
            }
            Ok(())
        }
        Cmd::CardReview => card_review().await,
    }
}

/// Provision the container, wait for readiness, apply schema, run `cargo test -p srs-db`.
async fn run_tests(container: &str, port: u16) -> Result<bool> {
    start_container(container, port)?;
    wait_ready(port).await?;
    apply_schema(port).await?;
    run_cargo_tests(port)
}

/// Start a disposable postgres:16 container (throwaway password: `test`, test-only).
fn start_container(container: &str, port: u16) -> Result<()> {
    let _ = docker_command(&["rm", "-f", container])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let status = docker_command(&[
        "run",
        "-d",
        "--rm",
        "--name",
        container,
        "-p",
        &format!("{port}:5432"),
        "-e",
        "POSTGRES_PASSWORD=test",
        "postgres:16",
    ])
    .status()
    .context("failed to invoke docker")?;
    anyhow::ensure!(status.success(), "docker run failed");
    Ok(())
}

/// Wait for postgres-level readiness: retry the full tokio-postgres handshake
/// (connect + `SELECT 1`) until the 30s deadline. A raw TCP dial alone is not
/// sufficient — Docker's port proxy accepts TCP before postgres inside is
/// ready — so it is only a fast pre-check, never a success signal.
async fn wait_ready(port: u16) -> Result<()> {
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        // Optional fast pre-check: skip the handshake while nothing accepts TCP.
        if TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok() {
            match try_connect_and_query(port).await {
                Ok(()) => return Ok(()),
                Err(e) => {
                    if Instant::now() >= deadline {
                        return Err(e).context("timed out waiting for postgres");
                    }
                }
            }
        } else {
            anyhow::ensure!(Instant::now() < deadline, "timed out waiting for postgres");
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// One postgres-level readiness attempt: connect (spawning the connection
/// task) plus `SELECT 1::INT4`. Only success here proves readiness.
async fn try_connect_and_query(port: u16) -> Result<()> {
    let (client, connection) = tokio_postgres::connect(
        &format!("host=127.0.0.1 port={port} user=postgres password=test dbname=postgres"),
        tokio_postgres::NoTls,
    )
    .await
    .context("connecting to disposable postgres")?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    client
        .query_one("SELECT 1::INT4", &[])
        .await
        .context("readiness query failed")?;
    Ok(())
}

/// Apply the initial schema via multi-statement batch execute as superuser.
async fn apply_schema(port: u16) -> Result<()> {
    let path: PathBuf =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../flyway/migrations/V1__initial.sql");
    let sql = std::fs::read_to_string(&path)
        .with_context(|| format!("reading schema {}", path.display()))?;
    let (client, connection) = tokio_postgres::connect(
        &format!("host=127.0.0.1 port={port} user=postgres password=test dbname=postgres"),
        tokio_postgres::NoTls,
    )
    .await
    .context("connecting to disposable postgres")?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    client
        .batch_execute(&sql)
        .await
        .context("applying V1__initial.sql")?;
    Ok(())
}

/// Run `cargo test -p srs-db` with DATABASE_URL pointed at the disposable database.
fn run_cargo_tests(port: u16) -> Result<bool> {
    let url = format!("postgresql://postgres:test@127.0.0.1:{port}/postgres");
    let workspace = workspace_root();
    let status = Command::new("cargo")
        .args(["test", "-p", "srs-db"])
        .env("DATABASE_URL", &url)
        .current_dir(&workspace)
        .status()
        .context("running cargo test -p srs-db")?;
    Ok(status.success())
}

/// Workspace root: honour CARGO_WORKSPACE_DIR when set, else walk up from the
/// xtask crate dir (rust/xtask -> repo root).
fn workspace_root() -> PathBuf {
    if let Ok(dir) = std::env::var("CARGO_WORKSPACE_DIR") {
        return PathBuf::from(dir);
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Stop (and, via `--rm`, remove) the disposable container; errors are ignored.
fn stop_container(container: &str) {
    let _ = docker_command(&["stop", container])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

// ---------------------------------------------------------------------------
// card-review: one-shot `cargo run -p srs-tui --example card_review` against a
// throwaway Postgres, with guaranteed container cleanup on every exit path.
// ---------------------------------------------------------------------------

/// Container name and published port for the one-shot card-review Postgres.
/// The port must match the example's default connection URL
/// `postgres://postgres@localhost:5432/postgres` (trust superuser, no password).
const CARD_REVIEW_CONTAINER: &str = "aathify-pg";
const CARD_REVIEW_PORT: u16 = 5432;

/// One-shot card-review run: start a throwaway Postgres, run the srs-tui
/// `card_review` example against it, then always clean the container up — on
/// success, on error, and on spawn failure — before propagating the example's
/// exit code.
async fn card_review() -> Result<()> {
    ensure_docker()?;
    remove_stale_container();
    if let Err(err) = start_postgres() {
        stop_postgres();
        return Err(err);
    }
    if let Err(err) = wait_for_postgres().await {
        stop_postgres();
        return Err(err);
    }
    let code = run_card_review();
    stop_postgres();
    if code != 0 {
        std::process::exit(code);
    }
    Ok(())
}

/// Build a `docker` child command with a colima-aware `DOCKER_HOST`: when
/// DOCKER_HOST is unset and the default colima socket exists, point the child
/// straight at it. The machine's colima docker-context registration can be
/// corrupt, so set the env per child instead of rewriting the user's config.
fn docker_command(args: &[&str]) -> Command {
    let mut command = Command::new("docker");
    command.args(args);
    if std::env::var_os("DOCKER_HOST").is_none() {
        if let Some(home) = std::env::var_os("HOME") {
            let socket = PathBuf::from(home).join(".colima/default/docker.sock");
            if socket.exists() {
                command.env("DOCKER_HOST", format!("unix://{}", socket.display()));
            }
        }
    }
    command
}

/// Quiet docker reachability probe: `docker ps` succeeds iff the daemon answers.
fn docker_ok() -> bool {
    docker_command(&["ps"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// Ensure the docker daemon is reachable: probe with `docker ps`, and if that
/// fails while `colima` is installed, run `colima start` once (output shown)
/// and re-check. Never `colima delete`.
fn ensure_docker() -> Result<()> {
    if docker_ok() {
        return Ok(());
    }
    let started = Command::new("colima").arg("start").status();
    match started {
        Ok(status) if status.success() => {}
        Ok(status) => anyhow::bail!("colima start failed: {status}"),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            anyhow::bail!("docker is unreachable and colima is not on PATH")
        }
        Err(err) => return Err(err).context("failed to invoke colima"),
    }
    anyhow::ensure!(
        docker_ok(),
        "docker is still unreachable after colima start"
    );
    Ok(())
}

/// Remove a stale `aathify-pg` left behind by an interrupted run; best-effort.
fn remove_stale_container() {
    let _ = docker_command(&["rm", "-f", CARD_REVIEW_CONTAINER])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Start the throwaway Postgres container (trust auth: passwordless
/// superuser). Output is captured so a failure can be reported together with
/// a brew fallback hint.
fn start_postgres() -> Result<()> {
    let publish = format!("{}:5432", CARD_REVIEW_PORT);
    let output = docker_command(&[
        "run",
        "-d",
        "--name",
        CARD_REVIEW_CONTAINER,
        "--rm",
        "-e",
        "POSTGRES_HOST_AUTH_METHOD=trust",
        "-p",
        &publish,
        "postgres:16",
    ])
    .output()
    .context("failed to invoke docker")?;
    if !output.status.success() {
        eprintln!("docker run failed: {}", output.status);
        eprintln!("stdout: {}", String::from_utf8_lossy(&output.stdout));
        eprintln!("stderr: {}", String::from_utf8_lossy(&output.stderr));
        eprintln!(
            "hint: no working docker? `brew install colima && colima start`, \
             or run Postgres directly (`brew install postgresql@16`)"
        );
        anyhow::bail!("failed to start {CARD_REVIEW_CONTAINER}");
    }
    Ok(())
}

/// Wait for Postgres readiness on 127.0.0.1:5432: poll a TCP dial every
/// 250ms, then confirm with a real `SELECT 1` handshake — the docker port
/// proxy accepts TCP before postgres inside is ready, so a lone dial proves
/// nothing. Give up after ~30s; the caller cleans up.
async fn wait_for_postgres() -> Result<()> {
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), CARD_REVIEW_PORT);
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if TcpStream::connect_timeout(&addr, Duration::from_millis(250)).is_ok()
            && try_postgres_ready().await.is_ok()
        {
            return Ok(());
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "timed out waiting for postgres on 127.0.0.1:{CARD_REVIEW_PORT} \
             ({CARD_REVIEW_CONTAINER})"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// One postgres-level readiness attempt: connect (trust auth, no password)
/// and run `SELECT 1::INT4`.
async fn try_postgres_ready() -> Result<()> {
    let (client, connection) = tokio_postgres::connect(
        &format!("host=127.0.0.1 port={CARD_REVIEW_PORT} user=postgres dbname=postgres"),
        tokio_postgres::NoTls,
    )
    .await
    .with_context(|| format!("connecting to {CARD_REVIEW_CONTAINER}"))?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    client
        .query_one("SELECT 1::INT4", &[])
        .await
        .context("readiness query failed")?;
    Ok(())
}

/// Run the `card_review` example with stdio and env inherited — the app's
/// default `postgres://postgres@localhost:5432/postgres` matches the
/// container's trust superuser. Returns the exit code to propagate; a spawn
/// failure or death by signal maps to 1.
fn run_card_review() -> i32 {
    let workspace = workspace_root();
    let status = Command::new("cargo")
        .args(["run", "-q", "--manifest-path"])
        .arg(workspace.join("Cargo.toml"))
        .args(["-p", "srs-tui", "--example", "card_review"])
        .current_dir(&workspace)
        .status();
    match status {
        Ok(status) => status.code().unwrap_or(1),
        Err(err) => {
            eprintln!("failed to spawn cargo run for card_review: {err}");
            1
        }
    }
}

/// Best-effort cleanup: stopping the `--rm` container removes it, and
/// `rm -f` sweeps any remainder. Errors are ignored so cleanup never masks
/// the real result.
fn stop_postgres() {
    let _ = docker_command(&["stop", CARD_REVIEW_CONTAINER])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = docker_command(&["rm", "-f", CARD_REVIEW_CONTAINER])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}
