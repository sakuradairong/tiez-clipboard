use crate::database::is_sensitive_key;
use crate::infrastructure::encryption::{self, ENCRYPT_PREFIX};
use rusqlite::{params, Connection, Result};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

const LEGACY_PLAIN_PREFIX: &str = "plain:";

pub trait SettingsRepository {
    fn set(&self, key: &str, value: &str) -> Result<()>;
    fn set_many(&self, settings: &HashMap<String, String>) -> Result<()>;
    fn get(&self, key: &str) -> Result<Option<String>>;
    fn get_all(&self) -> Result<HashMap<String, String>>;
    fn clear(&self) -> Result<()>;
}

type ChangeObserver = dyn Fn(&[&str]) + Send + Sync;

pub struct SqliteSettingsRepository {
    conn: Arc<Mutex<Connection>>,
    on_change: Option<Arc<ChangeObserver>>,
}

impl SqliteSettingsRepository {
    pub fn new(conn: Arc<Mutex<Connection>>) -> Self {
        Self {
            conn,
            on_change: None,
        }
    }

    pub(crate) fn with_observer(
        mut self,
        notify: impl Fn(&[&str]) + Send + Sync + 'static,
    ) -> Self {
        self.on_change = Some(Arc::new(notify));
        self
    }

    fn notify(&self, keys: &[&str]) {
        if let Some(notify) = &self.on_change {
            notify(keys);
        }
    }

    fn strip_plain_prefixes<'a>(mut value: &'a str) -> &'a str {
        while let Some(stripped) = value.strip_prefix(LEGACY_PLAIN_PREFIX) {
            value = stripped;
        }
        value
    }

    fn encrypted_payload<'a>(value: &'a str) -> Option<&'a str> {
        let normalized = Self::strip_plain_prefixes(value);
        if normalized.starts_with(ENCRYPT_PREFIX) {
            Some(normalized)
        } else {
            None
        }
    }

    fn should_try_decrypt(key: &str, value: &str) -> bool {
        Self::encrypted_payload(value).is_some()
            && (is_sensitive_key(key) || key.eq_ignore_ascii_case("mqtt_username"))
    }

    fn try_decrypt_legacy_or_sensitive(key: &str, value: &str) -> Option<String> {
        if !Self::should_try_decrypt(key, value) {
            return None;
        }

        let mut current = value.to_string();
        let mut changed = false;

        for _ in 0..4 {
            let stripped = Self::strip_plain_prefixes(&current).to_string();
            if stripped != current {
                current = stripped;
                changed = true;
            }

            if !current.starts_with(ENCRYPT_PREFIX) {
                break;
            }

            let decrypted = encryption::decrypt_value(&current)?;
            current = decrypted;
            changed = true;
        }

        let final_value = Self::strip_plain_prefixes(&current).to_string();
        if final_value != current {
            current = final_value;
            changed = true;
        }

        if changed && !current.starts_with(ENCRYPT_PREFIX) {
            Some(current)
        } else {
            None
        }
    }

    /// For non-secret policy/limit fields read inside a history transaction.
    /// Credential reads must use protected() or connection_options() so
    /// Windows credential operations cannot run under the writer lock.
    pub fn get_raw(conn: &Connection, key: &str) -> Result<Option<String>> {
        use rusqlite::OptionalExtension;
        if is_sensitive_key(key) || key.eq_ignore_ascii_case("clipboard_relay_shared_key") {
            return Err(rusqlite::Error::InvalidQuery);
        }
        conn.prepare_cached("SELECT value FROM settings WHERE key = ?")?
            .query_row([key], |row| row.get(0)).optional()
    }

    pub(crate) fn set_capture_value(
        &self, key: &str, value: &str, publish: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let value = self.maybe_encrypt(key, value)?;
        let conn = self.conn.lock().map_err(|_| rusqlite::Error::InvalidQuery)?;
        conn.execute("INSERT OR REPLACE INTO settings(key, value) VALUES (?1, ?2)", params![key, value])?;
        // Publish after the SQL statement commits and before another capture
        // can take the database connection for its own transaction.
        publish()?;
        drop(conn);
        self.notify(&[key]);
        Ok(())
    }

    fn maybe_encrypt(&self, key: &str, value: &str) -> Result<String> {
        if !is_sensitive_key(key) { return Ok(value.to_owned()); }
        if let Some(ciphertext) = Self::encrypted_payload(value) {
            if encryption::decrypt_value(ciphertext).is_some() {
                return Ok(ciphertext.to_owned());
            }
            return Err(rusqlite::Error::ToSqlConversionFailure(Box::new(
                std::io::Error::other("无法验证受保护设置，已保留旧值"),
            )));
        }
        encryption::encrypt_value(value).ok_or_else(|| rusqlite::Error::ToSqlConversionFailure(
            Box::new(std::io::Error::other("无法保护敏感设置，已保留旧值")),
        ))
    }

    fn maybe_decrypt(&self, key: &str, value: &str) -> String {
        if let Some(decrypted) = Self::try_decrypt_legacy_or_sensitive(key, value) {
            return decrypted;
        }
        if Self::should_try_decrypt(key, value) {
            return String::new();
        }
        value.to_string()
    }

    /// Read protected connection options without treating corrupt ciphertext
    /// as an empty secret. Never call Windows credential APIs under SQLite.
    pub fn protected(&self, key: &str) -> Result<Option<String>> {
        if !is_sensitive_key(key) { return Err(rusqlite::Error::InvalidQuery); }
        let value = self.read_stored(key)?;
        Self::decode_protected(key, value)
    }

    /// Bind endpoints and credentials to one settings snapshot. Decrypt only
    /// after releasing SQLite and reject an unreadable protected value.
    pub fn connection_options(&self, keys: &[&str]) -> Result<HashMap<String, String>> {
        let entries = {
            use rusqlite::OptionalExtension;
            let conn = self.conn.lock().map_err(|_| rusqlite::Error::InvalidQuery)?;
            let mut stmt = conn.prepare_cached("SELECT value FROM settings WHERE key=?1")?;
            keys.iter().map(|&key| {
                let value: Option<String> = stmt.query_row([key], |row| row.get(0)).optional()?;
                Ok((key, value))
            }).collect::<Result<Vec<_>>>()?
        };
        let mut values = HashMap::new();
        for (key, stored) in entries {
            let value = if is_sensitive_key(key) { Self::decode_protected(key, stored)? } else { stored };
            if let Some(value) = value { values.insert(key.to_owned(), value); }
        }
        Ok(values)
    }

    fn decode_protected(key: &str, value: Option<String>) -> Result<Option<String>> {
        value.map(|s| {
            if Self::should_try_decrypt(key, &s) {
                Self::try_decrypt_legacy_or_sensitive(key, &s).ok_or(rusqlite::Error::InvalidQuery)
            } else { Ok(Self::strip_plain_prefixes(&s).to_owned()) }
        }).transpose()
    }

    fn read_stored(&self, key: &str) -> Result<Option<String>> {
        use rusqlite::OptionalExtension;
        let conn = self.conn.lock().map_err(|_| rusqlite::Error::InvalidQuery)?;
        conn.query_row("SELECT value FROM settings WHERE key=?1", [key], |row| row.get(0)).optional()
    }

    /// Keep durable per-deletion records out of UI and cloud settings.
    /// Three disjoint primary-key ranges skip the two entire namespaces
    /// without walking every receipt on each panel refresh. In BINARY order
    /// ';' is the first byte above ':' and everything prefixed with it.
    pub(crate) fn application_settings(&self) -> Result<HashMap<String, String>> {
        self.read_map(
            "SELECT key, value FROM settings WHERE key < 'cloud_sync_delete_applied:'
             UNION ALL SELECT key, value FROM settings WHERE key >= 'cloud_sync_delete_applied;'
               AND key < 'cloud_sync_pending_cleanup:'
             UNION ALL SELECT key, value FROM settings WHERE key >= 'cloud_sync_pending_cleanup;'",
        )
    }

    fn read_map(&self, sql: &str) -> Result<HashMap<String, String>> {
        let raw = {
            let conn = self.conn.lock().map_err(|_| rusqlite::Error::InvalidQuery)?;
            let mut stmt = conn.prepare(sql)?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            rows.collect::<Result<Vec<_>>>()?
        };
        raw.into_iter().map(|(key, value)| self.decode(&key, value).map(|s| (key, s))).collect()
    }

    fn decode(&self, key: &str, stored: String) -> Result<String> {
        let value = self.maybe_decrypt(key, &stored);
        // A concurrent save always wins against the migration.
        if is_sensitive_key(key) && Self::encrypted_payload(&stored).is_none() {
            let encrypted = self.maybe_encrypt(key, &value)?;
            self.conn.lock().map_err(|_| rusqlite::Error::InvalidQuery)?.execute(
                "UPDATE settings SET value=?1 WHERE key=?2 AND value=?3", params![encrypted, key, stored],
            )?;
        }
        Ok(value)
    }
}

impl SettingsRepository for SqliteSettingsRepository {
    fn set(&self, key: &str, value: &str) -> Result<()> {
        let final_value = self.maybe_encrypt(key, value)?;
        let conn = self.conn.lock().unwrap();

        conn.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES (?, ?)",
            params![key, final_value],
        )?;
        drop(conn);
        self.notify(&[key]);
        Ok(())
    }

    fn set_many(&self, settings: &HashMap<String, String>) -> Result<()> {
        let mut entries = settings.iter().map(|(k,v)| self.maybe_encrypt(k, v).map(|s| (k,s)))
            .collect::<Result<Vec<_>>>()?;
        entries.sort_by(|(left, _), (right, _)| left.cmp(right));
        let mut conn = self.conn.lock().unwrap();
        let transaction = conn.transaction()?;
        for (key, value) in entries {
            transaction.execute(
                "INSERT OR REPLACE INTO settings (key, value) VALUES (?, ?)",
                params![key, value],
            )?;
        }
        transaction.commit()?;
        drop(conn);
        self.notify(&settings.keys().map(String::as_str).collect::<Vec<_>>());
        Ok(())
    }

    fn get(&self, key: &str) -> Result<Option<String>> {
        self.read_stored(key)?.map(|stored| self.decode(key, stored)).transpose()
    }

    fn get_all(&self) -> Result<HashMap<String, String>> {
        self.read_map("SELECT key, value FROM settings")
    }

    fn clear(&self) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM settings", [])?;
        drop(conn);
        self.notify(&[]);
        // Note: seed_defaults should probably be called by the caller or we move it here
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_batch_rolls_back_when_a_later_write_fails() {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch(
                "CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 INSERT INTO settings VALUES ('app.color_mode', 'light');
                 INSERT INTO settings VALUES ('app.theme', 'mica');
                 CREATE TRIGGER reject_theme BEFORE INSERT ON settings
                 WHEN NEW.key = 'app.theme' AND NEW.value = 'minimal'
                 BEGIN SELECT RAISE(ABORT, 'injected failure'); END;",
            )
            .unwrap();
        let repository = SqliteSettingsRepository::new(Arc::new(Mutex::new(connection)));
        let settings = HashMap::from([
            ("app.color_mode".to_string(), "dark".to_string()),
            ("app.theme".to_string(), "minimal".to_string()),
        ]);

        assert!(repository.set_many(&settings).is_err());
        assert_eq!(
            repository.get("app.color_mode").unwrap().as_deref(),
            Some("light")
        );
        assert_eq!(
            repository.get("app.theme").unwrap().as_deref(),
            Some("mica")
        );
    }

    #[test]
    fn settings_batch_commits_all_values() {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch("CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);")
            .unwrap();
        let repository = SqliteSettingsRepository::new(Arc::new(Mutex::new(connection)));
        let settings = HashMap::from([
            ("app.color_mode".to_string(), "dark".to_string()),
            ("app.theme".to_string(), "minimal".to_string()),
        ]);

        repository.set_many(&settings).unwrap();
        assert_eq!(repository.get_all().unwrap(), settings);
    }
}
