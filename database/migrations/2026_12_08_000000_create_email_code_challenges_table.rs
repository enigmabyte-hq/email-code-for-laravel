use laravel::db::AnyTransaction;

/// One row per challenge sent. Only keyed hashes of the code and link are kept, and both are
/// cleared once used, replaced or locked out. Times are whole seconds since the Unix epoch.
pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("email_code_challenges", |table| {
            table.id();
            table.string("email").length(254);
            table.string("purpose").length(64);
            table.string("code_hash").length(64).nullable();
            table.string("link_hash").length(64).nullable().unique();
            table.big_integer("attempts").default(0);
            table.big_integer("created_at");
            table.big_integer("expires_at");

            table.index(["email", "purpose", "id"]);
            table.index("created_at");
        })
        .await
}
