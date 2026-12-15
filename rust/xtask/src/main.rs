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
}

#[tokio::main]
async fn main() -> Result<()> {
    let Cli { cmd } = Cli::parse();
    let Cmd::Test { keep, port } = cmd;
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

/// Provision the container, wait for readiness, apply schema, run `cargo test -p srs-db`.
async fn run_tests(container: &str, port: u16) -> Result<bool> {
    start_container(container, port)?;
    wait_ready(port).await?;
    apply_schema(port).await?;
    run_cargo_tests(port)
}

/// Start a disposable postgres:16 container (throwaway password: `test`, test-only).
fn start_container(container: &str, port: u16) -> Result<()> {
    let _ = Command::new("docker")
        .args(["rm", "-f", container])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let status = Command::new("docker")
        .args([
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
    let _ = Command::new("docker")
        .args(["stop", container])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}
