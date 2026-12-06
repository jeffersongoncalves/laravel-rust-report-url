//! Expiring, signed download links for generated reports in Laravel for Rust.
//!
//! [`ReportUrl::store`] writes a file to a storage disk and records it. [`ReportUrl::url`] is a
//! temporary signed URL to the package's download route, which checks the signature, the expiry
//! and (for a report with an owner) that the logged-in user owns it. The `report-url:prune`
//! command, scheduled daily, deletes expired reports and their files.

use std::marker::PhantomData;
use std::sync::OnceLock;
use std::time::Duration;

use laravel::auth::{Authenticatable, Authenticated};
use laravel::axum::extract::FromRequestParts;
use laravel::config::{Config, Env};
use laravel::console::clap;
use laravel::container::Registrar;
use laravel::foundation::ServiceProvider;
use laravel::http::Request;
use laravel::http::middleware::ValidateSignature;
use laravel::model::{Hooks, create, model, update};
use laravel::storage::FileResponse;
use laravel::time::Timestamp;

/// Package config, read from `REPORT_URL_*` env vars.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportUrlConfig {
    /// `REPORT_URL_DISK`, default `local`. The app configures the disk itself.
    pub disk: String,
    /// `REPORT_URL_DIRECTORY`, default `report-urls`. Each report gets `<directory>/<uuid>/`.
    pub directory: String,
    /// `REPORT_URL_TTL` (minutes), default 7 days. `0` = links never expire.
    pub ttl: Option<Duration>,
    /// `REPORT_URL_PREFIX`, default `report-urls`: the download route is `/<prefix>/{uuid}`.
    pub prefix: String,
    /// `REPORT_URL_RESTRICT_TO_OWNER`, default true: a report with an owner downloads only for them.
    pub restrict_to_owner: bool,
}

impl Default for ReportUrlConfig {
    fn default() -> Self {
        Self {
            disk: "local".into(),
            directory: "report-urls".into(),
            ttl: Some(Duration::from_secs(60 * 60 * 24 * 7)),
            prefix: "report-urls".into(),
            restrict_to_owner: true,
        }
    }
}

/// A stored report and its download link.
#[model(hooks)]
pub struct ReportUrl {
    pub id: i64,
    pub uuid: String,
    pub disk: String,
    pub path: String,
    pub file_name: String,
    pub mime_type: Option<String>,
    pub size: i64,
    pub owner_type: Option<String>,
    pub owner_id: Option<String>,
    #[default]
    pub downloads: i64,
    pub expires_at: Option<Timestamp>,
    pub last_downloaded_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl Hooks for ReportUrl {
    /// Deleting the row deletes the report's directory on its disk too.
    async fn deleting(&self) -> laravel::Result<()> {
        let directory = self.path.rsplit_once('/').map_or("", |(dir, _)| dir);
        laravel::storage::disk(&self.disk)?
            .delete_directory(directory)
            .await
    }
}

/// Who may download a report: a user type label and the user's id, both as strings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owner {
    pub kind: String,
    pub id: String,
}

impl Owner {
    /// The owner for an app user: the type's name (`User`) and its `auth_id`.
    #[must_use]
    pub fn of<U: Authenticatable>(user: &U) -> Self {
        Self {
            kind: type_label::<U>().into(),
            id: id_string(&user.auth_id()),
        }
    }
}

fn type_label<U>() -> &'static str {
    let name = std::any::type_name::<U>();
    name.rsplit("::").next().unwrap_or(name)
}

/// `42` for a number, `abc` (no quotes) for a string.
fn id_string(id: &impl serde::Serialize) -> String {
    match serde_json::to_value(id) {
        Ok(serde_json::Value::String(id)) => id,
        Ok(other) => other.to_string(),
        Err(_) => String::new(),
    }
}

/// Last path segment, never empty, never a directory escape.
fn safe_file_name(file_name: &str) -> String {
    let name = file_name.replace('\\', "/");
    let name = name.rsplit('/').next().unwrap_or_default();
    if name.is_empty() || name == "." || name == ".." {
        "report".into()
    } else {
        name.into()
    }
}

type Signer = fn(&str, Timestamp) -> laravel::Result<String>;

// ponytail: one download route per process (set by the provider); fine unless an app runs two user types.
static SIGNER: OnceLock<Signer> = OnceLock::new();

impl ReportUrl {
    /// Write `content` to the configured disk as `<directory>/<uuid>/<file_name>` and record it.
    /// `ttl` overrides `REPORT_URL_TTL`; `Some(Duration::ZERO)` never expires.
    ///
    /// # Errors
    ///
    /// Fails when the disk can't be written or the row can't be inserted.
    pub async fn store(
        content: impl Into<Vec<u8>>,
        file_name: &str,
        owner: Option<Owner>,
        ttl: Option<Duration>,
    ) -> laravel::Result<Self> {
        let config = laravel::config::config();
        let config = config.section::<ReportUrlConfig>();
        let content = content.into();
        let uuid = laravel::str::uuid().to_string();
        let name = safe_file_name(file_name);
        let path = format!("{}/{uuid}/{name}", config.directory.trim_matches('/'));

        let disk = laravel::storage::disk(&config.disk)?;
        disk.put(&path, content.clone()).await?;
        let mime_type = disk.mime_type(&path).await.ok().flatten();
        let expires_at = ttl
            .or(config.ttl)
            .filter(|ttl| !ttl.is_zero())
            .map(|ttl| Timestamp::now() + ttl);
        let (owner_type, owner_id) = owner.map_or((None, None), |o| (Some(o.kind), Some(o.id)));

        create!(ReportUrl {
            uuid,
            disk: config.disk.clone(),
            path,
            file_name: name,
            mime_type,
            size: i64::try_from(content.len()).unwrap_or(i64::MAX),
            owner_type,
            owner_id,
            expires_at,
        })
        .await
    }

    /// Find a report by its uuid.
    ///
    /// # Errors
    ///
    /// Fails when the query fails.
    pub async fn find_by_uuid(uuid: &str) -> laravel::Result<Option<Self>> {
        Self::query().filter(Self::uuid.eq(uuid)).first().await
    }

    #[must_use]
    pub fn is_expired(&self) -> bool {
        self.expires_at.is_some_and(|at| at <= Timestamp::now())
    }

    /// Whether `owner` matches the report's owner (`false` for a report without one).
    #[must_use]
    pub fn is_owned_by(&self, owner: &Owner) -> bool {
        self.owner_type.as_deref() == Some(&owner.kind)
            && self.owner_id.as_deref() == Some(&owner.id)
    }

    /// The temporary signed download URL. A report without an expiry gets a 10-year link.
    ///
    /// # Errors
    ///
    /// Fails without an `APP_KEY`, or when [`ReportUrlServiceProvider`] isn't registered.
    pub fn url(&self) -> laravel::Result<String> {
        let sign = SIGNER.get().ok_or_else(|| {
            laravel::abort_with(500, "ReportUrlServiceProvider is not registered")
        })?;
        let expires = self
            .expires_at
            .unwrap_or_else(|| Timestamp::now() + Duration::from_secs(60 * 60 * 24 * 3650));
        sign(&self.uuid, expires)
    }
}

/// Delete expired reports (rows + files). Returns how many there were.
///
/// # Errors
///
/// Fails when the query or a file delete fails.
pub async fn prune(dry_run: bool) -> laravel::Result<u64> {
    let expired = ReportUrl::query()
        .filter(ReportUrl::expires_at.is_not_null() & ReportUrl::expires_at.le(Timestamp::now()));
    if dry_run {
        return expired.count().await;
    }
    let reports = expired.get().await?;
    let count = reports.len() as u64;
    for report in reports {
        report.delete().await?;
    }
    Ok(count)
}

/// `GET /<prefix>/{uuid}`: behind [`ValidateSignature`]. `410` when expired, `404` when the
/// file is gone, guest on an owned report → login (or `401`), someone else's report → `403`.
///
/// # Errors
///
/// As above, or when the database or disk fails.
pub async fn download<U: Authenticatable>(request: Request) -> laravel::Result<FileResponse> {
    let uuid = request.route("uuid").unwrap_or_default().to_owned();
    let Some(mut report) = ReportUrl::find_by_uuid(&uuid).await? else {
        return Err(laravel::abort(404));
    };
    if report.is_expired() {
        return Err(laravel::abort(410));
    }

    let restrict = laravel::config::config()
        .section::<ReportUrlConfig>()
        .restrict_to_owner;
    if restrict && report.owner_type.is_some() {
        let (mut parts, _) = request.into_http().into_parts();
        // Guests get the same answer `Authenticate` gives: the login page, or 401 for JSON.
        let Authenticated(user) = Authenticated::<U>::from_request_parts(&mut parts, &()).await?;
        if !report.is_owned_by(&Owner::of(&user)) {
            return Err(laravel::abort(403));
        }
    }

    let disk = laravel::storage::disk(&report.disk)?;
    if !disk.exists(&report.path).await? {
        return Err(laravel::abort(404));
    }
    let downloads = report.downloads + 1;
    update!(report {
        downloads,
        last_downloaded_at: Some(Timestamp::now()),
    })
    .await?;

    Ok(disk.download(&report.path)?.name(report.file_name.clone()))
}

/// Reads `REPORT_URL_*`, registers the migration, the download route (generic over the app's
/// user type), the `report-url:prune` command and its daily schedule.
pub struct ReportUrlServiceProvider<U>(PhantomData<fn() -> U>);

impl<U> ReportUrlServiceProvider<U> {
    #[must_use]
    pub const fn new() -> Self {
        Self(PhantomData)
    }
}

impl<U> Default for ReportUrlServiceProvider<U> {
    fn default() -> Self {
        Self::new()
    }
}

/// `report-url:prune [--dry-run]`.
#[derive(clap::Parser)]
#[command(
    name = "report-url:prune",
    about = "Delete expired report URLs and their files"
)]
pub struct PruneCommand {
    /// Only count what would be deleted.
    #[arg(long)]
    dry_run: bool,
}

#[laravel::console::command]
impl PruneCommand {
    async fn handle(self) -> laravel::Result<()> {
        let count = prune(self.dry_run).await?;
        let verb = if self.dry_run {
            "Would delete"
        } else {
            "Deleted"
        };
        println!("{verb} {count} report URL(s).");
        Ok(())
    }
}

impl<U: Authenticatable> ServiceProvider for ReportUrlServiceProvider<U> {
    fn config(&self, config: &mut Config, env: &Env) {
        let defaults = ReportUrlConfig::default();
        config.set(ReportUrlConfig {
            disk: env.get("REPORT_URL_DISK").unwrap_or(defaults.disk),
            directory: env
                .get("REPORT_URL_DIRECTORY")
                .unwrap_or(defaults.directory),
            ttl: env
                .get::<u64>("REPORT_URL_TTL")
                .map_or(defaults.ttl, |minutes| {
                    Some(Duration::from_secs(minutes * 60))
                }),
            prefix: env.get("REPORT_URL_PREFIX").unwrap_or(defaults.prefix),
            restrict_to_owner: env
                .get("REPORT_URL_RESTRICT_TO_OWNER")
                .unwrap_or(defaults.restrict_to_owner),
        });
    }

    fn register(&self, app: &mut Registrar) {
        let _ = SIGNER.set(|uuid, expires| {
            laravel::url::temporary_signed_route(download::<U>, expires, uuid)
        });
        let prefix = app.config().section::<ReportUrlConfig>().prefix.clone();
        app.migrations().add(migrations());
        app.routing().web(move |route| {
            route
                .get(
                    &format!("/{}/{{uuid}}", prefix.trim_matches('/')),
                    download::<U>,
                )
                .middleware(ValidateSignature);
        });
        app.commands().add::<PruneCommand>();
        app.schedule()
            .call(|| async { prune(false).await.map(|_| ()) })
            .name("report-url:prune")
            .daily();
    }
}

laravel::db::migrations!(fn migrations = "database/migrations");
