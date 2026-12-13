use laravel::db::{Connection, Transaction};

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("comments", |table| {
            table.id();
            table.foreign_id("post_id").constrained();
        })
        .await
}

pub async fn down(db: &Connection) -> laravel::Result<()> {
    db.schema().drop("comments").await
}
