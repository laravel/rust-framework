use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    for name in ["users", "organizations"] {
        tx.schema()
            .create(name, |table| {
                table.id();
                table.string("name");
            })
            .await?;
    }

    Ok(())
}
