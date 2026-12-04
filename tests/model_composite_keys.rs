use laravel::config::database::ConnectionConfig;
use laravel::db;
use laravel::model::{ModelNotFound, create, model, update};
use laravel::testing::prelude::*;
use laravel::time::Timestamp;

/// Ids are numbered per tenant, so a product is `(id, tenant_id)`.
#[model]
pub struct Product {
    #[key]
    pub id: i64,
    #[key]
    pub tenant_id: i64,
    pub name: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// A key of five columns, as a log table may have.
#[model(table = "audit_entries")]
pub struct AuditEntry {
    #[key]
    pub tenant_id: i64,
    #[key]
    pub user_id: i64,
    #[key]
    pub action: String,
    #[key]
    pub subject: String,
    #[key]
    pub sequence: i64,
    pub detail: String,
}

fn app() -> Application {
    let mut connection = ConnectionConfig::new("sqlite::memory:");
    connection.max_connections = 1;
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_config(move |config, _| {
            config.database.default = "app".into();
            config.database.add_connection("app", connection);
        })
        .create()
}

async fn create_tables() -> laravel::Result<()> {
    let connection = db::default_connection()?;
    connection
        .schema()
        .create("products", |table| {
            table.big_integer("id");
            table.big_integer("tenant_id");
            table.string("name");
            table.timestamps();
            table.primary(["id", "tenant_id"]);
        })
        .await?;
    connection
        .schema()
        .create("audit_entries", |table| {
            table.big_integer("tenant_id");
            table.big_integer("user_id");
            table.string("action");
            table.string("subject");
            table.big_integer("sequence");
            table.string("detail");
            table.primary(["tenant_id", "user_id", "action", "subject", "sequence"]);
        })
        .await
}

/// Two tenants each have a product with id 1.
async fn two_tenants() -> laravel::Result<(Product, Product)> {
    let first = create!(Product {
        id: 1,
        tenant_id: 1,
        name: "First widget"
    })
    .await?;
    let second = create!(Product {
        id: 1,
        tenant_id: 2,
        name: "Second widget"
    })
    .await?;
    Ok((first, second))
}

async fn names() -> laravel::Result<Vec<(i64, String)>> {
    Ok(Product::query()
        .order_by(Product::tenant_id)
        .get()
        .await?
        .into_iter()
        .map(|product| (product.tenant_id, product.name))
        .collect())
}

#[tokio::test]
async fn writes_match_every_key_column() -> laravel::Result<()> {
    let app = app();
    app.scope(async || {
        create_tables().await?;
        let (mut first, second) = two_tenants().await?;

        update!(first { name: "Renamed" }).await?;
        assert_eq!(
            names().await?,
            [(1, "Renamed".to_owned()), (2, "Second widget".to_owned())]
        );

        let mut stale = Product::find((1, 2)).await?.unwrap();
        db::table("products")
            .filter(db::col("tenant_id").eq(2))
            .update(db::values! { name: "Changed elsewhere" })
            .await?;
        stale.refresh().await?;
        assert_eq!(stale.name, "Changed elsewhere");
        assert_eq!(
            first.fresh().await?.map(|product| product.name),
            Some("Renamed".to_owned())
        );
        assert!(stale.is(&second));
        assert!(!first.is(&second));

        first.delete().await?;
        assert_eq!(names().await?, [(2, "Changed elsewhere".to_owned())]);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn finds_take_the_key_struct_or_a_tuple() -> laravel::Result<()> {
    let app = app();
    app.scope(async || {
        create_tables().await?;
        two_tenants().await?;

        let by_tuple = Product::find((1, 2)).await?.unwrap();
        assert_eq!(by_tuple.name, "Second widget");
        let by_struct = Product::find(ProductKey { id: 1, tenant_id: 1 }).await?.unwrap();
        assert_eq!(by_struct.name, "First widget");
        assert!(Product::find((2, 1)).await?.is_none());

        let found = Product::find_many([
            ProductKey::from((1, 2)),
            ProductKey::from((1, 1)),
            ProductKey::from((9, 9)),
        ])
        .await?;
        let mut tenants: Vec<i64> = found.iter().map(|product| product.tenant_id).collect();
        tenants.sort_unstable();
        assert_eq!(tenants, [1, 2]);

        let missing = Product::find_or_fail((7, 1)).await.unwrap_err();
        let missing = missing.downcast_ref::<ModelNotFound>().unwrap();
        assert_eq!(missing.key.as_deref(), Some("id=7, tenant_id=1"));

        assert_eq!(Product::destroy([ProductKey::from((1, 1))]).await?, 1);
        assert_eq!(names().await?, [(2, "Second widget".to_owned())]);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_key_may_have_five_columns() -> laravel::Result<()> {
    let app = app();
    app.scope(async || {
        create_tables().await?;
        let entry = |sequence: i64, detail: &str| {
            create!(AuditEntry {
                tenant_id: 1,
                user_id: 7,
                action: "update",
                subject: "invoice",
                sequence,
                detail,
            })
        };
        entry(1, "first").await?;
        let mut second = entry(2, "second").await?;

        update!(second { detail: "amended" }).await?;
        let first = AuditEntry::find((1, 7, "update".to_owned(), "invoice".to_owned(), 1))
            .await?
            .unwrap();
        assert_eq!(first.detail, "first");
        let key = AuditEntryKey::from((1, 7, "update".to_owned(), "invoice".to_owned(), 2));
        assert_eq!(
            key.to_string(),
            "tenant_id=1, user_id=7, action=update, subject=invoice, sequence=2"
        );
        assert_eq!(AuditEntry::find(key).await?.unwrap().detail, "amended");
        Ok(())
    })
    .await
}
