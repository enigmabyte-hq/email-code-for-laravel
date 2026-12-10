//! Wires the package into an application.

use laravel::config::{Config, Env};
use laravel::console::{Console, command};
use laravel::container::{Container, Inject, Registrar};
use laravel::foundation::ServiceProvider;

use crate::codes::EmailCodes;
use crate::config::EmailCodeConfig;

laravel::db::migrations!(fn migrations = "database/migrations");

/// Registers the package: its settings, the [`EmailCodes`] service, the `email_code_challenges`
/// migration, and the `email-code:purge` command with its hourly schedule. The application won't
/// boot with settings under which codes could be guessed, or without an `APP_KEY`.
pub struct EmailCodeServiceProvider;

impl ServiceProvider for EmailCodeServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.discover(env!("CARGO_CRATE_NAME"), env);
    }

    fn register(&self, app: &mut Registrar) {
        app.discover(env!("CARGO_CRATE_NAME"));
        app.migrations().add(migrations());
        app.singleton(async |app| EmailCodes::from_config(app.config()));

        if app.config().section::<EmailCodeConfig>().prune {
            app.schedule().command("email-code:purge").hourly();
        }
    }

    fn boot(&self, app: &Container) -> impl Future<Output = laravel::Result<()>> {
        std::future::ready(EmailCodes::from_config(app.config()).and_then(|codes| {
            // A connection the application doesn't have would otherwise fail the first sign-in.
            match &codes.config().connection {
                Some(connection) => laravel::db::connection(connection).map(|_| ()),
                None => Ok(()),
            }
        }))
    }
}

/// Delete challenges that have expired.
#[command("email-code:purge")]
pub async fn purge(console: &mut Console, codes: Inject<EmailCodes>) -> laravel::Result<()> {
    let deleted = codes.purge().await?;

    console.info(format!("Deleted {deleted} expired email code challenges."));

    Ok(())
}
