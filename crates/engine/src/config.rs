//! Engine configuration.

use crate::btree::MAX_INTERNAL_KEYS;
use crate::error::{GlassError, Result};

/// Tunables accepted when opening a database.
///
/// Pages are always 4096 bytes; these values only limit how much of them is
/// used and how many are cached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DbConfig {
    /// Maximum keys per B+Tree node (at least 2). Persisted in page 0 when the
    /// database is created; on reopen the persisted value wins. The B+Tree
    /// caps it at [`MAX_INTERNAL_KEYS`] and also splits nodes that would
    /// exceed 4096 bytes.
    pub max_keys_per_node: u32,
    /// Number of frames in the buffer pool (at least 1).
    pub buffer_pool_capacity: usize,
}

impl DbConfig {
    /// Didactic mode: tiny nodes and pool, so splits and evictions are visible.
    pub fn didactic() -> Self {
        Self {
            max_keys_per_node: 3,
            buffer_pool_capacity: 4,
        }
    }

    /// Checks that every value is within its accepted range.
    pub fn validate(&self) -> Result<()> {
        if self.max_keys_per_node < 2 {
            return Err(GlassError::InvalidConfig(format!(
                "max_keys_per_node must be at least 2, got {}",
                self.max_keys_per_node
            )));
        }
        if self.buffer_pool_capacity == 0 {
            return Err(GlassError::InvalidConfig(
                "buffer_pool_capacity must be at least 1".to_owned(),
            ));
        }
        Ok(())
    }
}

impl Default for DbConfig {
    /// Native mode: as many keys as an internal page can hold.
    fn default() -> Self {
        Self {
            max_keys_per_node: MAX_INTERNAL_KEYS as u32,
            buffer_pool_capacity: 64,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_are_valid() {
        assert!(DbConfig::default().validate().is_ok());
        assert!(DbConfig::didactic().validate().is_ok());
    }

    #[test]
    fn rejects_out_of_range_values() {
        let mut config = DbConfig::didactic();
        config.max_keys_per_node = 1;
        assert!(matches!(
            config.validate(),
            Err(GlassError::InvalidConfig(_))
        ));
        let mut config = DbConfig::didactic();
        config.buffer_pool_capacity = 0;
        assert!(matches!(
            config.validate(),
            Err(GlassError::InvalidConfig(_))
        ));
    }
}
