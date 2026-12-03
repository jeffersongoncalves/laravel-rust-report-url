![Laravel Rust Report URL](banners/laravel-rust-report-url.png)

# Laravel Rust Report URL

[![Release](https://img.shields.io/github/v/release/jeffersongoncalves/laravel-rust-report-url?style=flat-square)](https://github.com/jeffersongoncalves/laravel-rust-report-url/releases)
[![Tests](https://img.shields.io/github/actions/workflow/status/jeffersongoncalves/laravel-rust-report-url/tests.yml?branch=main&label=tests&style=flat-square)](https://github.com/jeffersongoncalves/laravel-rust-report-url/actions/workflows/tests.yml)
[![License](https://img.shields.io/github/license/jeffersongoncalves/laravel-rust-report-url?style=flat-square)](LICENSE.md)

Expiring, signed download links for generated reports in [Laravel for Rust](https://laravel.com/rust). Store a file, hand out a link, and the link:

- expires after a TTL;
- works only for the user who owns the report;
- counts its downloads.

A daily prune deletes expired reports and their files.

Rust port of [jeffersongoncalves/laravel-report-url](https://github.com/jeffersongoncalves/laravel-report-url).

> Laravel for Rust is in beta (0.x). This crate follows it and may break with it until 1.0.

## Installation

```toml
[dependencies]
laravel-rust-report-url = { git = "https://github.com/jeffersongoncalves/laravel-rust-report-url" }
```

The crate enables `laravel-rust`'s `database` feature. Your app picks the driver (`database-sqlite`, `database-mysql` or `database-postgres`).

Register the provider with your app's user type, the one your session guard authenticates:

```rust
use laravel_rust_report_url::ReportUrlServiceProvider;

Application::configure()
    .with_providers(|providers| {
        providers.add(ReportUrlServiceProvider::<User>::new());
    })
```

The provider registers:

- **The `report_urls` migration**: it runs with `cargo run -- migrate`.
- **`GET /report-urls/{uuid}`**: in the `web` group, behind `ValidateSignature`.
- **The `report-url:prune [--dry-run]` command**: plus a daily schedule that runs it.

## Configuration

| Env | Default | Meaning |
|---|---|---|
| `REPORT_URL_DISK` | `local` | Storage disk; your app configures it |
| `REPORT_URL_DIRECTORY` | `report-urls` | Each report is stored as `<directory>/<uuid>/<file name>` |
| `REPORT_URL_TTL` | `10080` (7 days) | Minutes; `0` = links never expire |
| `REPORT_URL_PREFIX` | `report-urls` | Download route prefix |
| `REPORT_URL_RESTRICT_TO_OWNER` | `true` | Owned reports download only for their owner |

Signing needs an `APP_KEY`.

## Usage

```rust
use laravel::auth::Authenticated;
use laravel_rust_report_url::{Owner, ReportUrl};

async fn export(user: Authenticated<User>) -> laravel::Result<String> {
    let csv = build_csv().await?;

    // Owned by the user; default TTL. Pass `None` as owner for a link anyone can open.
    let report = ReportUrl::store(csv, "sales.csv", Some(Owner::of(&*user)), None).await?;

    report.url() // https://app.test/report-urls/0193…?expires=…&signature=…
}
```

Notes on `store`:

- The `ttl` argument overrides `REPORT_URL_TTL`. `Some(Duration::ZERO)` gives a report that never expires; its link is signed for 10 years.
- File names are reduced to their last segment, so `../../x.csv` becomes `x.csv`.
- The content is bytes. For a file on disk, pass `tokio::fs::read(path).await?`.

A download answers as follows:

| Request | Response |
|---|---|
| Missing or bad signature, or an expired link | `403` |
| Expired report | `410` |
| Report not found, or file gone from the disk | `404` |
| Guest opening an owned report | Same as `Authenticate`: redirect to the login page, or `401` |
| Someone else's report | `403` |
| Otherwise | File as an attachment; `downloads` and `last_downloaded_at` are updated |

`ReportUrl` is a normal model. Use `ReportUrl::query()`, `find_by_uuid`, `is_expired` and `is_owned_by` directly. `report.delete()` also deletes the file. Download tracking fires the model's `Updated<ReportUrl>` event, so listen to that instead of a custom event.

`Owner::of(&user)` stores the user type's name (`User`) and its `auth_id` as strings. For other owner kinds, build `Owner { kind, id }` yourself.

## Testing

```bash
cargo test
```

The tests use `refresh_database` with SQLite. On Windows, sqlx can't rebuild the per-test database URL from a drive-letter path. Run the tests in CI or in Linux/WSL instead.

## License

The MIT License (MIT). See [LICENSE](LICENSE.md).
