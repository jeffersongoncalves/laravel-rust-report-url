use std::time::Duration;

use laravel::auth::{Authenticatable, RememberToken};
use laravel::config::Env;
use laravel::hash::PasswordHash;
use laravel::model::{self, create, model, update};
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use laravel_rust_report_url::{Owner, ReportUrl, ReportUrlServiceProvider, prune};

#[model]
#[derive(Authenticatable)]
pub struct User {
    pub id: i64,
    pub email: String,
    #[serde(skip)]
    pub password: Option<PasswordHash>,
    #[serde(skip)]
    pub remember_token: Option<RememberToken>,
}

fn app() -> Application {
    Application::configure()
        .replace_env(Env::from_iter([
            ("APP_ENV", "testing"),
            (
                "APP_KEY",
                "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
            ),
            ("SESSION_DRIVER", "memory"),
            ("DB_CONNECTION", "primary"),
            (
                "DATABASE_URL",
                "sqlite://target/report-url-tests.sqlite?mode=rwc",
            ),
        ]))
        .with_providers(|providers| {
            providers.add(ReportUrlServiceProvider::<User>::new());
        })
        .with_auth(|auth, _| {
            auth.session::<model::Users<User>>();
        })
        .refresh_database()
        .create()
}

async fn users(app: &Application) -> laravel::Result<(User, User)> {
    app.scope(async || {
        laravel::db::default_connection()?
            .schema()
            .create("users", |table| {
                table.id();
                table.string("email");
                table.string("password").nullable();
                table.remember_token();
            })
            .await?;
        let taylor = create!(User {
            email: "taylor@laravel.com"
        })
        .await?;
        let abigail = create!(User {
            email: "abigail@laravel.com"
        })
        .await?;
        Ok((taylor, abigail))
    })
    .await
}

fn path(url: &str) -> String {
    url.strip_prefix("http://localhost")
        .unwrap_or(url)
        .to_owned()
}

#[tokio::test]
async fn a_guest_report_downloads_through_its_signed_url() -> laravel::Result<()> {
    let app = app();
    let (report, url, disk) = app
        .scope(async || {
            let disk = laravel::storage::fake("local")?;
            let report = ReportUrl::store("a,b\n1,2\n", "../../sales.csv", None, None).await?;
            let url = report.url()?;
            Ok::<_, laravel::Error>((report, url, disk))
        })
        .await?;

    assert_eq!(report.file_name, "sales.csv");
    assert!(report.path.starts_with("report-urls/"), "{}", report.path);
    assert_eq!(report.size, 8);
    assert!(report.expires_at.is_some(), "default TTL is 7 days");
    app.scope(async || disk.assert_contents(&report.path, "a,b\n1,2\n").await)
        .await;
    assert!(
        url.contains("expires=") && url.contains("signature="),
        "{url}"
    );

    let response = app.get(path(&url)).await;
    response.assert_ok();
    assert_eq!(response.text(), "a,b\n1,2\n");
    response.assert_header("content-disposition", "attachment; filename=\"sales.csv\"");

    let stored = app
        .scope(async || ReportUrl::find_by_uuid(&report.uuid).await)
        .await?
        .expect("the report is still there");
    assert_eq!(stored.downloads, 1);
    assert!(stored.last_downloaded_at.is_some());
    Ok(())
}

#[tokio::test]
async fn a_changed_or_unsigned_url_is_forbidden() -> laravel::Result<()> {
    let app = app();
    let (uuid, url) = app
        .scope(async || {
            laravel::storage::fake("local")?;
            let report = ReportUrl::store("x", "x.txt", None, None).await?;
            Ok::<_, laravel::Error>((report.uuid.clone(), report.url()?))
        })
        .await?;

    app.get(format!("/report-urls/{uuid}"))
        .await
        .assert_forbidden();
    app.get(path(&url).replace("signature=", "signature=0"))
        .await
        .assert_forbidden();
    Ok(())
}

#[tokio::test]
async fn an_owned_report_downloads_only_for_its_owner() -> laravel::Result<()> {
    let app = app();
    let (taylor, abigail) = users(&app).await?;
    let url = app
        .scope(async || {
            laravel::storage::fake("local")?;
            let report =
                ReportUrl::store("secret", "q3.pdf", Some(Owner::of(&taylor)), None).await?;
            assert_eq!(report.owner_type.as_deref(), Some("User"));
            assert_eq!(
                report.owner_id.as_deref(),
                Some(taylor.id.to_string().as_str())
            );
            report.url()
        })
        .await?;

    app.get(path(&url)).await.assert_status(401);
    app.get(path(&url))
        .acting_as(&abigail)
        .await
        .assert_forbidden();
    app.get(path(&url)).acting_as(&taylor).await.assert_ok();
    Ok(())
}

#[tokio::test]
async fn prune_deletes_expired_reports_and_their_files() -> laravel::Result<()> {
    let app = app();
    app.scope(async || {
        let disk = laravel::storage::fake("local")?;
        let mut old = ReportUrl::store("old", "old.csv", None, None).await?;
        let fresh = ReportUrl::store("new", "new.csv", None, None).await?;
        let forever = ReportUrl::store("keep", "keep.csv", None, Some(Duration::ZERO)).await?;
        assert!(forever.expires_at.is_none());
        assert!(forever.url()?.contains("expires="), "a 10-year link");

        update!(old {
            expires_at: Some(Timestamp::now() - Duration::from_secs(60))
        })
        .await?;
        assert!(old.is_expired());

        assert_eq!(prune(true).await?, 1);
        disk.assert_exists(&old.path).await;

        assert_eq!(prune(false).await?, 1);
        disk.assert_missing(&old.path).await;
        disk.assert_exists(&fresh.path).await;
        assert!(ReportUrl::find_by_uuid(&old.uuid).await?.is_none());
        assert!(ReportUrl::find_by_uuid(&fresh.uuid).await?.is_some());
        Ok(())
    })
    .await
}
