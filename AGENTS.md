# Project guidance

## Database operations are coded directly in SQL

All database operations should be coded directly in SQL.

- Schema lives in Flyway SQL migrations under `flyway/migrations/`; never define schema in Rust code.
- Even read-only query logic (filters, ordering, aggregates, limits) lives in SQL functions or views defined in Flyway migrations; Rust clients only call those functions and map the returned rows. Rust never embeds INSERT/UPDATE/DELETE or SELECT-from-table SQL — no WHERE/ORDER BY/GROUP BY in Rust.
- Scheduling and other database-side logic belongs in SQL functions (for example `apply_review_push`), not reimplemented in Rust.
- Rust `DbSession` methods stay thin wrappers: one method performs one SQL function call and maps the resulting rows.
- New database operations are added as SQL functions in a migration first, then exposed through a thin `DbSession` method if application code needs them.
- Sole exceptions: admin `CREATE DATABASE`/`DROP DATABASE` (they cannot run inside the target database, so the name is validated and quoted in Rust) and `apply_migration_sql`, which executes a `.sql` migration file's contents verbatim.
