use sea_orm::{ConnectOptions, ConnectionTrait, Database, DatabaseConnection, DbErr};
use std::time::Duration;

pub mod audit;
pub mod contacts;
pub mod customers;
pub mod domains;
pub mod nameservers;
pub mod tld_data;

/// Build a SQLite connection URL from a filesystem path.
///
/// sea-orm runs the URL through `url::Url::parse` before sqlx sees it, so
/// `sqlite://C:\path` fails on Windows (`C:` reads as a host). The
/// `sqlite:` form with forward slashes parses everywhere, and sqlx strips
/// either prefix. `%`, `?` and `#` are encoded because sqlx percent-decodes
/// the filename and splits parameters on `?`.
pub fn sqlite_url(database_path: &str) -> String {
    let path = database_path
        .replace('\\', "/")
        .replace('%', "%25")
        .replace('?', "%3F")
        .replace('#', "%23");
    format!("sqlite:{}?mode=rwc", path)
}

/// Connect to the SQLite database at the specified path
pub async fn connect(database_path: &str) -> Result<DatabaseConnection, DbErr> {
    let database_url = sqlite_url(database_path);

    let mut opt = ConnectOptions::new(database_url);
    opt.max_connections(100)
        .min_connections(5)
        .connect_timeout(Duration::from_secs(8))
        .acquire_timeout(Duration::from_secs(8))
        .idle_timeout(Duration::from_secs(8))
        .max_lifetime(Duration::from_secs(8))
        .sqlx_logging(true);

    let db = Database::connect(opt).await?;

    // Enable foreign keys for SQLite
    db.execute_unprepared("PRAGMA foreign_keys = ON;").await?;

    Ok(db)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entities::prelude::Customers;
    use sea_orm::EntityTrait;

    #[test]
    fn sqlite_url_parses_for_every_platform_path() {
        for path in [
            "macaw.db",
            "/tmp/macaw.db",
            r"C:\Users\RUNNER~1\AppData\Local\Temp\macaw.db",
            "odd?name#1%.db",
        ] {
            let url = sqlite_url(path);
            // is_prefix_of panics if sea-orm can't parse the URL
            assert!(
                sea_orm::DbBackend::Sqlite.is_prefix_of(&url),
                "{path} -> {url}"
            );
        }
        assert_eq!(
            sqlite_url(r"C:\Temp\macaw.db"),
            "sqlite:C:/Temp/macaw.db?mode=rwc"
        );
    }

    /// Spin up a throwaway SQLite file (not `:memory:`, since the pool opens
    /// several connections and each would get its own empty database).
    async fn test_db(name: &str) -> (DatabaseConnection, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!(
            "macaw-test-{}-{}-{}.db",
            name,
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let db = connect(path.to_str().unwrap()).await.expect("connect");
        db.execute_unprepared(include_str!("../../docs/schema.sql"))
            .await
            .expect("load schema");
        (db, path)
    }

    /// Round-trips the SQLite type mappings sea-orm has to get right:
    /// Decimal stored as TEXT/REAL, BOOLEAN stored as INTEGER, and
    /// DATETIME stored as ISO 8601 TEXT.
    #[tokio::test]
    async fn sqlite_type_round_trip() {
        let (db, path) = test_db("roundtrip").await;

        let customer = customers::create_or_get_customer(&db, "alice", "alice@example.com")
            .await
            .expect("create customer");
        let again = customers::create_or_get_customer(&db, "alice", "other@example.com")
            .await
            .expect("get customer");
        assert_eq!(customer.customer_id, again.customer_id);

        let fetched = Customers::find_by_id(customer.customer_id)
            .one(&db)
            .await
            .expect("query")
            .expect("customer exists");
        assert_eq!(fetched.account_balance, "0.00".parse().unwrap());
        assert!(chrono::DateTime::parse_from_rfc3339(&fetched.created_at).is_ok());

        let data = |auto_renew, whois_privacy| domains::DomainData {
            customer_id: customer.customer_id,
            domain_name: "example.com".to_string(),
            tld: domains::extract_tld("example.com"),
            status: "active".to_string(),
            registration_date: "2020-01-01T00:00:00+00:00".to_string(),
            expiration_date: "2027-01-01T00:00:00+00:00".to_string(),
            auto_renew,
            transfer_lock: true,
            auth_code: None,
            whois_privacy,
            registry_domain_id: Some("D123".to_string()),
        };

        let created = domains::create_or_update_domain(&db, data(true, false))
            .await
            .expect("create domain");
        let updated = domains::create_or_update_domain(&db, data(false, true))
            .await
            .expect("update domain");
        assert_eq!(created.domain_id, updated.domain_id);

        let domain = domains::get_domain_by_name(&db, "example.com")
            .await
            .expect("query")
            .expect("domain exists");
        assert_eq!(domain.tld, "com");
        assert!(!domain.auto_renew);
        assert!(domain.transfer_lock);
        assert!(domain.whois_privacy);
        assert_eq!(domain.auth_code, None);
        assert_eq!(domain.expiration_date, "2027-01-01T00:00:00+00:00");

        db.close().await.ok();
        let _ = std::fs::remove_file(path);
    }
}
