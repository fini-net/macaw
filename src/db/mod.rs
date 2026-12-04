use sea_orm::{ConnectOptions, Database, DatabaseConnection, DbErr};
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
        .sqlx_logging(true)
        // `PRAGMA foreign_keys` is per-connection, so a one-off PRAGMA after
        // connecting would only cover one pooled connection. sqlx already
        // defaults this on; set it explicitly so it can't drift.
        .map_sqlx_sqlite_opts(|o| o.foreign_keys(true));

    Database::connect(opt).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entities::prelude::{BillingItems, Customers, Domains, Invoices, Payments};
    use crate::entities::{billing_items, invoices, payments};
    use sea_orm::entity::prelude::Decimal;
    use sea_orm::{
        ActiveModelTrait, ColumnTrait, ConnectionTrait, DbBackend, EntityTrait, QueryFilter, Set,
        Statement, TransactionTrait,
    };

    #[test]
    fn sqlite_url_parses_for_every_platform_path() {
        for path in [
            "macaw.db",
            "/tmp/macaw.db",
            r"C:\Users\RUNNER~1\AppData\Local\Temp\macaw.db",
            "odd?name#1%.db",
            "/home/me/my dbs/macaw.db",
            "../x.db",
            "./data/macaw.db",
            "caf\u{e9} %41+&=.db",
        ] {
            let url = sqlite_url(path);
            // is_prefix_of panics if sea-orm can't parse the URL
            assert!(
                sea_orm::DbBackend::Sqlite.is_prefix_of(&url),
                "{path} -> {url}"
            );
            // sqlx must decode the URL back to the exact file we asked for
            let opts: sea_orm::sqlx::sqlite::SqliteConnectOptions = url
                .parse()
                .unwrap_or_else(|e| panic!("{path} -> {url}: {e}"));
            assert_eq!(
                opts.get_filename(),
                std::path::Path::new(&path.replace('\\', "/")),
                "{path} -> {url}"
            );
        }
        assert_eq!(
            sqlite_url(r"C:\Temp\macaw.db"),
            "sqlite:C:/Temp/macaw.db?mode=rwc"
        );
    }

    /// A real database file at a path with a space lands at that exact path.
    #[tokio::test]
    async fn connect_creates_file_at_path_with_space() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("my dbs").join("macaw test.db");
        std::fs::create_dir_all(path.parent().unwrap()).expect("mkdir");
        let db = connect(path.to_str().unwrap()).await.expect("connect");
        db.execute_unprepared("CREATE TABLE t (x INTEGER);")
            .await
            .expect("create table");
        db.close().await.ok();
        assert!(path.exists(), "expected database at {}", path.display());
    }

    /// Spin up a throwaway SQLite file (not `:memory:`, since the pool opens
    /// several connections and each would get its own empty database).
    /// The database lives in a `TempDir`, so it and any `-wal`/`-shm`
    /// sidecars are removed when the guard drops, even if an assertion panics.
    async fn test_db() -> (DatabaseConnection, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("macaw-test.db");
        let db = connect(path.to_str().unwrap()).await.expect("connect");
        db.execute_unprepared(include_str!("../../docs/schema.sql"))
            .await
            .expect("load schema");
        (db, dir)
    }

    /// Round-trips the SQLite type mappings sea-orm has to get right:
    /// Decimal stored as TEXT/REAL, BOOLEAN stored as INTEGER, and
    /// DATETIME stored as ISO 8601 TEXT.
    #[tokio::test]
    async fn sqlite_type_round_trip() {
        let (db, _dir) = test_db().await;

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

        // Decimal columns are REAL in the schema, so a non-zero value with
        // cents is the case that would expose float drift (12.34 -> 12.339...).
        let price: Decimal = "12.34".parse().unwrap();
        let invoice = invoices::ActiveModel {
            customer_id: Set(customer.customer_id),
            invoice_number: Set("INV-0001".to_string()),
            invoice_date: Set("2026-12-01T00:00:00+00:00".to_string()),
            due_date: Set("2026-12-31T00:00:00+00:00".to_string()),
            total_amount: Set(price * Decimal::from(2)),
            paid_amount: Set(price),
            status: Set("issued".to_string()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("insert invoice");

        billing_items::ActiveModel {
            invoice_id: Set(invoice.invoice_id),
            domain_id: Set(Some(domain.domain_id)),
            item_type: Set("renewal".to_string()),
            description: Set("example.com renewal".to_string()),
            quantity: Set(2),
            unit_price: Set(price),
            total_price: Set(price * Decimal::from(2)),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("insert billing item");

        payments::ActiveModel {
            customer_id: Set(customer.customer_id),
            invoice_id: Set(Some(invoice.invoice_id)),
            payment_method: Set("credit_card".to_string()),
            transaction_id: Set(Some("txn_123".to_string())),
            amount: Set(price),
            status: Set("completed".to_string()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("insert payment");

        let invoice = Invoices::find_by_id(invoice.invoice_id)
            .one(&db)
            .await
            .expect("query")
            .expect("invoice exists");
        assert_eq!(invoice.total_amount.to_string(), "24.68");
        assert_eq!(invoice.paid_amount.to_string(), "12.34");

        let item = BillingItems::find()
            .filter(billing_items::Column::InvoiceId.eq(invoice.invoice_id))
            .one(&db)
            .await
            .expect("query")
            .expect("billing item exists");
        assert_eq!(item.unit_price.to_string(), "12.34");
        assert_eq!(item.total_price.to_string(), "24.68");
        assert_eq!(item.quantity, 2);

        let payment = Payments::find()
            .filter(payments::Column::InvoiceId.eq(Some(invoice.invoice_id)))
            .one(&db)
            .await
            .expect("query")
            .expect("payment exists");
        assert_eq!(payment.amount.to_string(), "12.34");
        // payment_date was left to the schema's `DEFAULT CURRENT_TIMESTAMP`,
        // which SQLite writes as "YYYY-MM-DD HH:MM:SS" (UTC, no offset), not
        // the RFC 3339 the application layer writes. Pin that so a change in
        // either direction is noticed.
        assert!(
            chrono::NaiveDateTime::parse_from_str(&payment.payment_date, "%Y-%m-%d %H:%M:%S")
                .is_ok(),
            "unexpected default timestamp format: {}",
            payment.payment_date
        );

        db.close().await.ok();
    }

    /// `PRAGMA foreign_keys` is per-connection in SQLite, so running it once
    /// after connecting only covers whichever pooled connection ran it. Hold
    /// several transactions open at once to force distinct connections and
    /// check that each one enforces foreign keys.
    #[tokio::test]
    async fn foreign_keys_enforced_on_every_pooled_connection() {
        let (db, _dir) = test_db().await;

        let mut txns = Vec::new();
        for _ in 0..5 {
            txns.push(db.begin().await.expect("begin"));
        }
        for txn in &txns {
            let row = txn
                .query_one_raw(Statement::from_string(
                    DbBackend::Sqlite,
                    "PRAGMA foreign_keys;",
                ))
                .await
                .expect("pragma")
                .expect("pragma row");
            let enabled: i32 = row.try_get_by_index(0).expect("pragma value");
            assert_eq!(enabled, 1);
        }
        for txn in txns {
            txn.rollback().await.expect("rollback");
        }

        let orphan = payments::ActiveModel {
            customer_id: Set(9999),
            invoice_id: Set(Some(9999)),
            payment_method: Set("other".to_string()),
            amount: Set(Decimal::from(1)),
            ..Default::default()
        }
        .insert(&db)
        .await;
        assert!(orphan.is_err(), "orphan payment should violate FKs");

        db.close().await.ok();
    }

    /// The `ON DELETE` rules in `docs/schema.sql` behave as documented, and
    /// the entities can read back the NULLs that `SET NULL` leaves behind.
    #[tokio::test]
    async fn on_delete_rules_match_schema() {
        let (db, _dir) = test_db().await;

        let customer = customers::create_or_get_customer(&db, "bob", "bob@example.com")
            .await
            .expect("create customer");
        let domain = domains::create_or_update_domain(
            &db,
            domains::DomainData {
                customer_id: customer.customer_id,
                domain_name: "example.org".to_string(),
                tld: domains::extract_tld("example.org"),
                status: "active".to_string(),
                registration_date: "2020-01-01T00:00:00+00:00".to_string(),
                expiration_date: "2027-01-01T00:00:00+00:00".to_string(),
                auto_renew: true,
                transfer_lock: true,
                auth_code: None,
                whois_privacy: false,
                registry_domain_id: None,
            },
        )
        .await
        .expect("create domain");
        let invoice = invoices::ActiveModel {
            customer_id: Set(customer.customer_id),
            invoice_number: Set("INV-0002".to_string()),
            due_date: Set("2026-12-31T00:00:00+00:00".to_string()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("insert invoice");
        let item = billing_items::ActiveModel {
            invoice_id: Set(invoice.invoice_id),
            domain_id: Set(Some(domain.domain_id)),
            item_type: Set("registration".to_string()),
            description: Set("example.org registration".to_string()),
            unit_price: Set(Decimal::from(10)),
            total_price: Set(Decimal::from(10)),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("insert billing item");
        let payment = payments::ActiveModel {
            customer_id: Set(customer.customer_id),
            invoice_id: Set(Some(invoice.invoice_id)),
            payment_method: Set("paypal".to_string()),
            amount: Set(Decimal::from(10)),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("insert payment");

        // customers: ON DELETE RESTRICT from domains, invoices and payments
        assert!(
            Customers::delete_by_id(customer.customer_id)
                .exec(&db)
                .await
                .is_err(),
            "customer with dependents should not be deletable"
        );

        // billing_items.domain_id: ON DELETE SET NULL
        Domains::delete_by_id(domain.domain_id)
            .exec(&db)
            .await
            .expect("delete domain");
        let item = BillingItems::find_by_id(item.billing_item_id)
            .one(&db)
            .await
            .expect("query")
            .expect("billing item survives domain delete");
        assert_eq!(item.domain_id, None);

        // payments.invoice_id: SET NULL; billing_items.invoice_id: CASCADE
        Invoices::delete_by_id(invoice.invoice_id)
            .exec(&db)
            .await
            .expect("delete invoice");
        let payment = Payments::find_by_id(payment.payment_id)
            .one(&db)
            .await
            .expect("query")
            .expect("payment survives invoice delete");
        assert_eq!(payment.invoice_id, None);
        assert!(
            BillingItems::find_by_id(item.billing_item_id)
                .one(&db)
                .await
                .expect("query")
                .is_none(),
            "billing items cascade with their invoice"
        );

        db.close().await.ok();
    }
}
