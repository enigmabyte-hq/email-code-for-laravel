use laravel::db::Transaction;

/// An application's users table as `laravel migrate` would make it, on the database's default
/// collation, for checking how account lookups by a verified address behave.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("users", |table| {
            table.id();
            table.string("email").length(254);
        })
        .await
}
