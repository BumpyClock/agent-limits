#[cfg(test)]
use std::collections::HashMap;
use std::fmt;
#[cfg(test)]
use std::sync::Arc;

/// Error type for token storage operations.
#[derive(Debug, Clone, PartialEq)]
pub enum TokenStorageError {
    /// Token not found in storage.
    NotFound,
    /// Platform-specific error occurred.
    PlatformError(String),
    /// Invalid token provided.
    InvalidToken,
}

impl fmt::Display for TokenStorageError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TokenStorageError::NotFound => write!(formatter, "Token not found"),
            TokenStorageError::PlatformError(message) => {
                write!(formatter, "Platform error: {}", message)
            }
            TokenStorageError::InvalidToken => write!(formatter, "Invalid token"),
        }
    }
}

impl std::error::Error for TokenStorageError {}

impl From<keyring::Error> for TokenStorageError {
    fn from(error: keyring::Error) -> Self {
        match error {
            keyring::Error::NoEntry => TokenStorageError::NotFound,
            _ => TokenStorageError::PlatformError(error.to_string()),
        }
    }
}

/// Secure cross-platform token storage using the system keychain.
///
/// Uses:
/// - macOS: Keychain
/// - Linux: Secret Service API
/// - Windows: Credential Manager
#[derive(Clone)]
pub struct SecureTokenStorage {
    service_name: String,
    #[cfg(test)]
    entries: Arc<std::sync::Mutex<HashMap<String, Arc<keyring::Entry>>>>,
}

impl fmt::Debug for SecureTokenStorage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SecureTokenStorage")
            .field("service_name", &self.service_name)
            .finish()
    }
}

impl SecureTokenStorage {
    /// Creates a new secure token storage instance.
    ///
    /// The `service_name` is used as the service identifier in the system keychain.
    pub fn new(service_name: impl Into<String>) -> Self {
        Self {
            service_name: service_name.into(),
            #[cfg(test)]
            entries: Default::default(),
        }
    }

    #[cfg(not(test))]
    fn entry(&self, account: &str) -> Result<keyring::Entry, TokenStorageError> {
        Ok(keyring::Entry::new(&self.service_name, account)?)
    }

    #[cfg(test)]
    fn entry(&self, account: &str) -> Result<Arc<keyring::Entry>, TokenStorageError> {
        // Keyring mocks persist only within an Entry. Retain entries per storage
        // instance so unit tests never select or replace the process-wide builder.
        let mut entries = self.entries.lock().map_err(|_| {
            TokenStorageError::PlatformError("test credential lock poisoned".into())
        })?;
        Ok(entries
            .entry(account.to_owned())
            .or_insert_with(|| {
                Arc::new(keyring::Entry::new_with_credential(Box::new(
                    keyring::mock::MockCredential::default(),
                )))
            })
            .clone())
    }

    /// Stores a token securely for the given account.
    ///
    /// # Errors
    ///
    /// Returns `TokenStorageError::InvalidToken` if the token is empty.
    /// Returns `TokenStorageError::PlatformError` if the platform storage fails.
    pub fn store(&self, account: &str, token: &str) -> Result<(), TokenStorageError> {
        if token.trim().is_empty() {
            return Err(TokenStorageError::InvalidToken);
        }

        let entry = self.entry(account)?;
        entry.set_password(token)?;
        Ok(())
    }

    /// Retrieves a token from secure storage for the given account.
    ///
    /// # Errors
    ///
    /// Returns `TokenStorageError::NotFound` if no token exists.
    /// Returns `TokenStorageError::PlatformError` if retrieval fails.
    pub fn retrieve(&self, account: &str) -> Result<String, TokenStorageError> {
        let entry = self.entry(account)?;
        let token = entry.get_password()?;
        Ok(token)
    }

    /// Deletes a token from secure storage for the given account.
    ///
    /// # Errors
    ///
    /// Returns `TokenStorageError::NotFound` if no token exists.
    /// Returns `TokenStorageError::PlatformError` if deletion fails.
    pub fn delete(&self, account: &str) -> Result<(), TokenStorageError> {
        let entry = self.entry(account)?;
        entry.delete_credential()?;
        Ok(())
    }

    /// Checks if secure storage is available on this platform.
    ///
    /// Attempts a test operation to verify functionality.
    pub fn is_available(&self) -> bool {
        let test_account = "__test_availability__";
        let test_token = "test";

        // Try to store and retrieve a test entry
        if self.store(test_account, test_token).is_err() {
            return false;
        }

        let result = self.retrieve(test_account).is_ok();

        if let Err(error) = self.delete(test_account) {
            log::warn!("Failed to clean up credential availability probe: {error}");
            return false;
        }

        result
    }
}

impl Default for SecureTokenStorage {
    fn default() -> Self {
        Self::new("agent-stats")
    }
}

/// Provider account names for use with token storage.
pub mod accounts {
    /// GitHub Copilot account identifier.
    pub const COPILOT: &str = "copilot";

    /// Z AI account identifier.
    pub const ZAI: &str = "zai";

    /// MiniMax account identifier.
    pub const MINIMAX: &str = "minimax";

    /// Kimi account identifier.
    pub const KIMI: &str = "kimi";

    /// Kimi K2 account identifier.
    pub const KIMIK2: &str = "kimik2";

    /// Synthetic account identifier.
    pub const SYNTHETIC: &str = "synthetic";

    /// Claude account identifier.
    pub const CLAUDE: &str = "claude";
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    #[test]
    fn selected_platform_builder_is_persistent_without_accessing_credentials() {
        assert!(matches!(
            keyring::default::default_credential_builder().persistence(),
            keyring::credential::CredentialPersistence::UntilDelete
        ));
    }

    #[test]
    fn mock_entries_are_retained_per_storage_and_isolated_between_instances()
    -> Result<(), TokenStorageError> {
        let first = SecureTokenStorage::new("same-service");
        let second = SecureTokenStorage::new("same-service");
        first.store("same-account", "fixture-secret")?;
        assert_eq!(first.clone().retrieve("same-account")?, "fixture-secret");
        assert_eq!(
            second.retrieve("same-account"),
            Err(TokenStorageError::NotFound)
        );
        let fresh_entry =
            keyring::Entry::new_with_credential(Box::new(keyring::mock::MockCredential::default()));
        assert!(matches!(
            fresh_entry.get_password(),
            Err(keyring::Error::NoEntry)
        ));
        first.delete("same-account")?;
        assert_eq!(
            first.retrieve("same-account"),
            Err(TokenStorageError::NotFound)
        );
        Ok(())
    }

    // Helper to generate unique account names for test isolation
    fn test_account(name: &str) -> String {
        format!("{}_{}", name, uuid::Uuid::new_v4())
    }

    #[test]
    fn test_token_storage_error_display() {
        assert_eq!(TokenStorageError::NotFound.to_string(), "Token not found");
        assert_eq!(
            TokenStorageError::PlatformError("test".to_string()).to_string(),
            "Platform error: test"
        );
        assert_eq!(TokenStorageError::InvalidToken.to_string(), "Invalid token");
    }

    #[test]
    fn test_token_storage_error_from_keyring() {
        let keyring_error = keyring::Error::NoEntry;
        let storage_error: TokenStorageError = keyring_error.into();
        assert_eq!(storage_error, TokenStorageError::NotFound);
    }

    #[test]
    fn test_secure_token_storage_new() {
        let storage = SecureTokenStorage::new("test-service");
        assert_eq!(storage.service_name, "test-service");
    }

    #[test]
    fn test_secure_token_storage_default() {
        let storage = SecureTokenStorage::default();
        assert_eq!(storage.service_name, "agent-stats");
    }

    #[test]
    fn test_secure_token_storage_store_empty_token() {
        let storage = SecureTokenStorage::new("test");
        let result = storage.store("account", "");
        assert!(matches!(result, Err(TokenStorageError::InvalidToken)));

        let result = storage.store("account", "   ");
        assert!(matches!(result, Err(TokenStorageError::InvalidToken)));
    }

    #[test]
    fn test_secure_token_storage_store_and_retrieve() {
        let storage = SecureTokenStorage::new("agent-stats-test");

        assert!(storage.is_available());

        let account = test_account("store_retrieve");

        // Store a token
        storage.store(&account, "my-secret-token").unwrap();

        // Retrieve it
        let retrieved = storage.retrieve(&account).unwrap();
        assert_eq!(retrieved, "my-secret-token");

        // Clean up
        storage.delete(&account).expect("delete fixture");
    }

    #[test]
    fn test_secure_token_storage_retrieve_not_found() {
        let storage = SecureTokenStorage::new("agent-stats-test");
        let account = test_account("nonexistent");

        let result = storage.retrieve(&account);
        assert!(matches!(result, Err(TokenStorageError::NotFound)));
    }

    #[test]
    fn test_secure_token_storage_delete() {
        let storage = SecureTokenStorage::new("agent-stats-test");

        assert!(storage.is_available());

        let account = test_account("delete_test");

        // Store and delete
        storage.store(&account, "token").unwrap();
        storage.delete(&account).unwrap();

        // Should not be found after deletion
        let result = storage.retrieve(&account);
        assert!(matches!(result, Err(TokenStorageError::NotFound)));
    }

    #[test]
    fn test_secure_token_storage_delete_not_found() {
        let storage = SecureTokenStorage::new("agent-stats-test");
        let account = test_account("delete_nonexistent");

        let result = storage.delete(&account);
        assert!(matches!(result, Err(TokenStorageError::NotFound)));
    }

    #[test]
    fn test_secure_token_storage_is_available() {
        let storage = SecureTokenStorage::new("agent-stats-test");
        assert!(storage.is_available());
    }

    #[test]
    fn test_accounts_constants() {
        assert_eq!(accounts::COPILOT, "copilot");
        assert_eq!(accounts::ZAI, "zai");
        assert_eq!(accounts::MINIMAX, "minimax");
        assert_eq!(accounts::KIMI, "kimi");
        assert_eq!(accounts::KIMIK2, "kimik2");
        assert_eq!(accounts::SYNTHETIC, "synthetic");
        assert_eq!(accounts::CLAUDE, "claude");
    }

}
