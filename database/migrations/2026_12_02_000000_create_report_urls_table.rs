use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("report_urls", |table| {
            table.id();
            table.string("uuid").unique();
            table.string("disk");
            table.string("path").length(1024);
            table.string("file_name");
            table.string("mime_type").nullable();
            table.big_integer("size").default(0);
            table.string("owner_type").nullable();
            table.string("owner_id").nullable();
            table.big_integer("downloads").default(0);
            table.timestamp("expires_at").nullable().index();
            table.timestamp("last_downloaded_at").nullable();
            table.timestamps();
            table.index(["owner_type", "owner_id"]);
        })
        .await?;
    Ok(())
}
