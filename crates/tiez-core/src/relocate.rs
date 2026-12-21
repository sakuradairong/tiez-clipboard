use crate::database::{ENCRYPT_PREFIX, public_history_payload_sql};
use crate::error::{AppError, AppResult};
use rusqlite::{params, Connection, OptionalExtension};

pub fn rewrite_attachment_paths_in_db(
    db_path: &std::path::Path,
    old_base: &std::path::Path,
    new_base: &std::path::Path,
) -> AppResult<()> {
    let old_attach = old_base.join("attachments");
    let new_attach = new_base.join("attachments");
    let old_prefix = old_attach.to_string_lossy().to_string();
    let new_prefix = new_attach.to_string_lossy().to_string();
    if old_prefix == new_prefix {
        return Ok(());
    }

    let old_prefix_slash = old_prefix.replace('\\', "/");
    let new_prefix_slash = new_prefix.replace('\\', "/");

    let mut conn = Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let tx = conn.transaction()?;
    {
        let mut stmt = tx
            .prepare(&format!(
                "SELECT id, content, html_content, NOT {} FROM clipboard_history ch
                      WHERE content_type IN ('image', 'file', 'video')
                         OR is_external = 1
                         OR html_content IS NOT NULL", public_history_payload_sql()
            ))
            .map_err(AppError::from)?;

        let rows = stmt
            .query_map([], |row| {
                let id: i64 = row.get(0)?;
                let content: String = row.get(1)?;
                let html_content: Option<String> = row.get(2)?;
                Ok((id, content, html_content, row.get::<_, bool>(3)?))
            })
            .map_err(AppError::from)?;

        for row in rows {
            let (id, content_raw, html_raw, protected) = row.map_err(AppError::from)?;
            let content_new = rewrite_protected_field(&content_raw, protected, |plain| {
                rewrite_content_path(plain, &old_prefix, &new_prefix, &old_prefix_slash, &new_prefix_slash)
            })?;
            let html_new = html_raw.as_deref().map(|html| rewrite_protected_field(html, protected, |plain| {
                rewrite_html_paths(plain, &old_prefix, &new_prefix, &old_prefix_slash, &new_prefix_slash)
            })).transpose()?.flatten();

            if content_new.is_some() || html_new.is_some() {
                let content_final = content_new.as_ref().unwrap_or(&content_raw);
                let html_final = match html_new.as_ref() {
                    Some(v) => Some(v.as_str()),
                    None => html_raw.as_deref(),
                };
                tx.execute(
                    "UPDATE clipboard_history SET content = ?1, html_content = ?2 WHERE id = ?3",
                    params![content_final, html_final, id],
                )
                .map_err(AppError::from)?;
            }
        }

    }
    tx.commit()?;
    Ok(())
}

fn rewrite_protected_field(
    raw: &str, protected: bool, rewrite: impl FnOnce(&str) -> Option<String>,
) -> AppResult<Option<String>> {
    let has_prefix = |prefix: &str| raw.get(..prefix.len()).is_some_and(|s| s.eq_ignore_ascii_case(prefix));
    let ciphertext = has_prefix(ENCRYPT_PREFIX) || has_prefix("enc:");
    let plaintext = if ciphertext {
        crate::infrastructure::encryption::decrypt_value(raw)
            .ok_or_else(|| AppError::Encryption("无法解密待迁移字段，已保留恢复材料".into()))?
    } else {
        raw.to_owned()
    };
    let Some(updated) = rewrite(&plaintext) else { return Ok(None); };
    if protected || ciphertext {
        let encrypted = crate::infrastructure::encryption::encrypt_value(&updated)
            .ok_or_else(|| AppError::Encryption("无法重新保护待迁移字段，已保留恢复材料".into()))?;
        Ok(Some(encrypted))
    } else {
        Ok(Some(updated))
    }
}

pub fn rewrite_emoji_favorites_in_db(
    db_path: &std::path::Path,
    old_base: &std::path::Path,
    new_base: &std::path::Path,
) -> AppResult<()> {
    let old_dir = old_base.join("emoji_favorites");
    let new_dir = new_base.join("emoji_favorites");
    let old_prefix = old_dir.to_string_lossy().to_string();
    let new_prefix = new_dir.to_string_lossy().to_string();
    if old_prefix == new_prefix {
        return Ok(());
    }

    let old_prefix_slash = old_prefix.replace('\\', "/");
    let new_prefix_slash = new_prefix.replace('\\', "/");

    let conn = Connection::open(db_path).map_err(AppError::from)?;
    let value: Option<String> = conn
        .query_row(
            "SELECT value FROM settings WHERE key = 'app.emoji_favorites'",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(AppError::from)?;

    let Some(raw) = value else {
        return Ok(());
    };
    let parsed: Vec<String> = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(_) => return Ok(()),
    };

    let mut changed = false;
    let mut updated: Vec<String> = Vec::with_capacity(parsed.len());
    for path in parsed {
        let mut next = path.clone();
        if next.starts_with(&old_prefix) {
            next = format!("{}{}", new_prefix, &next[old_prefix.len()..]);
        } else if next.starts_with(&old_prefix_slash) {
            next = format!("{}{}", new_prefix_slash, &next[old_prefix_slash.len()..]);
        }
        if next != path {
            changed = true;
        }
        updated.push(next);
    }

    if changed {
        let serialized = serde_json::to_string(&updated).unwrap_or(raw);
        conn.execute(
            "UPDATE settings SET value = ?1 WHERE key = 'app.emoji_favorites'",
            params![serialized],
        )
        .map_err(AppError::from)?;
    }

    Ok(())
}

pub fn rewrite_custom_background_in_db(
    db_path: &std::path::Path,
    old_base: &std::path::Path,
    new_base: &std::path::Path,
) -> AppResult<()> {
    let conn = Connection::open(db_path).map_err(AppError::from)?;
    let value: Option<String> = conn
        .query_row(
            "SELECT value FROM settings WHERE key = 'app.custom_background'",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(AppError::from)?;

    let Some(raw_path) = value else {
        return Ok(());
    };
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return Ok(());
    }

    let old_path = std::path::PathBuf::from(trimmed);
    if !old_path.starts_with(old_base) {
        return Ok(());
    }

    let Ok(relative) = old_path.strip_prefix(old_base) else {
        return Ok(());
    };
    let new_path = new_base.join(relative);

    if old_path != new_path && old_path.exists() {
        if let Some(parent) = new_path.parent() {
            std::fs::create_dir_all(parent).map_err(AppError::from)?;
        }
        if !new_path.exists() {
            if let Err(_) = std::fs::rename(&old_path, &new_path) {
                std::fs::copy(&old_path, &new_path).map_err(AppError::from)?;
                let _ = std::fs::remove_file(&old_path);
            }
        }
    }

    let new_value = new_path.to_string_lossy().to_string();
    if new_value != raw_path {
        conn.execute(
            "UPDATE settings SET value = ?1 WHERE key = 'app.custom_background'",
            params![new_value],
        )
        .map_err(AppError::from)?;
    }

    Ok(())
}

fn rewrite_content_path(
    value: &str,
    old_prefix: &str,
    new_prefix: &str,
    old_prefix_slash: &str,
    new_prefix_slash: &str,
) -> Option<String> {
    let replace_prefix = |v: &str| -> Option<String> {
        if v.starts_with(old_prefix) {
            return Some(format!("{}{}", new_prefix, &v[old_prefix.len()..]));
        }
        if v.starts_with(old_prefix_slash) {
            return Some(format!(
                "{}{}",
                new_prefix_slash,
                &v[old_prefix_slash.len()..]
            ));
        }
        None
    };

    replace_prefix(value)
}

fn rewrite_html_paths(
    value: &str,
    old_prefix: &str,
    new_prefix: &str,
    old_prefix_slash: &str,
    new_prefix_slash: &str,
) -> Option<String> {
    let replace_any = |v: &str| -> Option<String> {
        let mut updated = v.replace(old_prefix, new_prefix);
        updated = updated.replace(old_prefix_slash, new_prefix_slash);
        if updated == v {
            None
        } else {
            Some(updated)
        }
    };

    replace_any(value)
}
