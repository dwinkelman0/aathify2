# srs-db

Rust Postgres access for the SRS spaced-repetition app.

Set `DATABASE_URL` to a migrated Postgres, e.g.
`postgres://srs:srs@localhost:5432/srs`.

Run the CLI: `cargo run -- --help` (global `--database-url`).
Run tests: `cargo test` (each test skips when `DATABASE_URL` is unset).

Subcommands: `migrate-status`, `create-deck`, `create-card`,
`review`, `delete-deck`, `delete-card`.

Schema is owned by Flyway (`flyway/migrations`); this crate
issues runtime queries only and never migrates.

Push reviews via `DbSession::push_review` with explicit
retention/stability/difficulty (no scheduling constants here).
Idempotent re-push of a review id returns `false`.

Sync cursors: `DbSession::record_sync` upserts
`replica_sync_state` for the local node.

## Disposable test database

`cargo xtask test` provisions an ephemeral Postgres in Docker, applies `flyway/migrations/V1__initial.sql`, runs the test suite, then tears the container down.

`cargo xtask test --keep` leaves the container running and prints `DATABASE_URL`.
