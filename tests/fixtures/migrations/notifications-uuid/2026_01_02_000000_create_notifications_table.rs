use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("notifications", |table| {
            table.uuid("id").primary();
            table.string("type");
            table.uuid_morphs("notifiable");
            table.text("data");
            table.timestamp("read_at").nullable();
            table.timestamps();
        })
        .await
}
