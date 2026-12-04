use super::errors::{Result, SyncError};
use serde::Deserialize;
use std::collections::HashMap;
use std::fs;
use std::path::Path;

/// Configuration for sync from domains.toml
#[derive(Debug, Deserialize)]
pub struct DomainsConfig {
    pub domain_groups: HashMap<String, Vec<String>>,
}

impl DomainsConfig {
    /// Load configuration from a TOML file
    pub fn from_file<P: AsRef<Path>>(path: P) -> Result<Self> {
        let contents = fs::read_to_string(path)?;
        let config: DomainsConfig = toml::from_str(&contents)?;

        // Validate that we have at least one domain group
        if config.domain_groups.is_empty() {
            return Err(SyncError::ConfigError(
                "No domain groups found in configuration".to_string(),
            ));
        }

        Ok(config)
    }

    /// Get all domain groups
    pub fn groups(&self) -> &HashMap<String, Vec<String>> {
        &self.domain_groups
    }

    /// Get domains for a specific customer
    pub fn get_customer_domains(&self, customer: &str) -> Option<&Vec<String>> {
        self.domain_groups.get(customer)
    }

    /// Get all customers
    pub fn customers(&self) -> Vec<String> {
        self.domain_groups.keys().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write_config(contents: &str) -> tempfile::NamedTempFile {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        f.write_all(contents.as_bytes()).unwrap();
        f
    }

    #[test]
    fn parses_domain_groups() {
        let f = write_config(
            r#"
[domain_groups]
acme = ["acme.com", "acme.org"]
"bob-co" = ["bob.example"]
"#,
        );
        let config = DomainsConfig::from_file(f.path()).unwrap();

        let mut customers = config.customers();
        customers.sort();
        assert_eq!(customers, vec!["acme", "bob-co"]);
        assert_eq!(
            config.get_customer_domains("acme").unwrap(),
            &vec!["acme.com".to_string(), "acme.org".to_string()]
        );
        assert!(config.get_customer_domains("nobody").is_none());
    }

    #[test]
    fn rejects_empty_domain_groups() {
        let f = write_config("[domain_groups]\n");
        assert!(matches!(
            DomainsConfig::from_file(f.path()),
            Err(SyncError::ConfigError(_))
        ));
    }

    #[test]
    fn rejects_invalid_toml() {
        let f = write_config("[domain_groups\nacme = 3\n");
        assert!(DomainsConfig::from_file(f.path()).is_err());
    }
}
