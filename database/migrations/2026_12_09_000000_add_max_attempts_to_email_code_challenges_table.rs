use laravel::db::Transaction;

/// The wrong codes each challenge allows, written when it is issued, so a challenge keeps the
/// limit of the settings that issued it whichever service checks it. Rows from before this column
/// have none and keep the checking service's limit.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .alter("email_code_challenges", |table| {
            table.big_integer("max_attempts").nullable();
        })
        .await
}
