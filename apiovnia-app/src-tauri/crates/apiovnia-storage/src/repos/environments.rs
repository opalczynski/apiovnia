//! Environment CRUD — `environments` table.
//!
//! Phase 5: plain rows (no encryption).
//! Phase 6: `salt` and `password_check` get filled in when the user seals
//! the env behind a master password; the repo exposes these only as opaque
//! byte blobs — the crypto math lives in `apiovnia-crypto` and the encrypt/
//! decrypt bookkeeping in the Tauri command layer.

use apiovnia_core::{
    ids::{EnvironmentId, ProjectId},
    model::Environment,
    time::epoch_millis_now,
};
use sqlx::SqlitePool;

use crate::error::{Result, StorageError};

pub struct EnvironmentRepo;

/// The cryptographic metadata persisted with an encrypted env. `salt` is the
/// Argon2id salt; `password_check` is the AES-256-GCM ciphertext of a fixed
/// marker, used to verify the master password without storing it. The three
/// `kdf_*` fields are the Argon2id cost parameters this env was sealed under —
/// stored so the key is always re-derived with the same cost, even after the
/// app's default baseline is raised.
#[derive(Debug, Clone)]
pub struct EncryptionMeta {
    pub salt: Vec<u8>,
    pub password_check: Vec<u8>,
    pub kdf_mem_kib: u32,
    pub kdf_iters: u32,
    pub kdf_parallelism: u32,
}

impl EnvironmentRepo {
    pub async fn list_for_project(
        pool: &SqlitePool,
        project_id: &ProjectId,
    ) -> Result<Vec<Environment>> {
        let rows = sqlx::query_as::<_, Row>(
            "SELECT id, project_id, name, requires_unlock, is_encrypted, created_at \
             FROM environments WHERE project_id = ? ORDER BY created_at ASC",
        )
        .bind(project_id.as_str())
        .fetch_all(pool)
        .await?;
        Ok(rows.into_iter().map(Row::into_domain).collect())
    }

    pub async fn get(pool: &SqlitePool, id: &EnvironmentId) -> Result<Environment> {
        let row = sqlx::query_as::<_, Row>(
            "SELECT id, project_id, name, requires_unlock, is_encrypted, created_at \
             FROM environments WHERE id = ?",
        )
        .bind(id.as_str())
        .fetch_optional(pool)
        .await?
        .ok_or(StorageError::NotFound)?;
        Ok(row.into_domain())
    }

    pub async fn create(
        pool: &SqlitePool,
        project_id: &ProjectId,
        name: &str,
    ) -> Result<Environment> {
        let name = name.trim();
        if name.is_empty() {
            return Err(StorageError::InvalidData("environment name is empty".into()));
        }
        let id = EnvironmentId::new();
        let now = epoch_millis_now();
        sqlx::query(
            "INSERT INTO environments (id, project_id, name, requires_unlock, is_encrypted, \
                                       created_at) VALUES (?, ?, ?, 0, 0, ?)",
        )
        .bind(id.as_str())
        .bind(project_id.as_str())
        .bind(name)
        .bind(now)
        .execute(pool)
        .await
        .map_err(map_unique_conflict)?;
        Self::get(pool, &id).await
    }

    pub async fn rename(
        pool: &SqlitePool,
        id: &EnvironmentId,
        name: &str,
    ) -> Result<Environment> {
        let name = name.trim();
        if name.is_empty() {
            return Err(StorageError::InvalidData("environment name is empty".into()));
        }
        let res = sqlx::query("UPDATE environments SET name = ? WHERE id = ?")
            .bind(name)
            .bind(id.as_str())
            .execute(pool)
            .await
            .map_err(map_unique_conflict)?;
        if res.rows_affected() == 0 {
            return Err(StorageError::NotFound);
        }
        Self::get(pool, id).await
    }

    pub async fn delete(pool: &SqlitePool, id: &EnvironmentId) -> Result<()> {
        let res = sqlx::query("DELETE FROM environments WHERE id = ?")
            .bind(id.as_str())
            .execute(pool)
            .await?;
        if res.rows_affected() == 0 {
            return Err(StorageError::NotFound);
        }
        Ok(())
    }

    /// Returns the stored crypto metadata when the env has been sealed, or
    /// `None` if it is still in plaintext mode.
    pub async fn encryption_meta(
        pool: &SqlitePool,
        id: &EnvironmentId,
    ) -> Result<Option<EncryptionMeta>> {
        // COALESCE the KDF columns to the frozen legacy baseline (19456/2/1)
        // so a sealed env from before migration 0003 — or any row that somehow
        // lost its params — still opens with the cost it was actually sealed
        // under. These literals must never change: they describe historical
        // data, not the current default (which lives in `KdfParams::CURRENT`).
        let row = sqlx::query_as::<_, (Option<Vec<u8>>, Option<Vec<u8>>, i64, i64, i64)>(
            "SELECT salt, password_check, \
                    COALESCE(kdf_mem_kib, 19456), \
                    COALESCE(kdf_iters, 2), \
                    COALESCE(kdf_parallelism, 1) \
             FROM environments WHERE id = ?",
        )
        .bind(id.as_str())
        .fetch_optional(pool)
        .await?
        .ok_or(StorageError::NotFound)?;
        Ok(match row {
            (Some(salt), Some(check), mem, iters, par) => Some(EncryptionMeta {
                salt,
                password_check: check,
                kdf_mem_kib: u32::try_from(mem).unwrap_or(19_456),
                kdf_iters: u32::try_from(iters).unwrap_or(2),
                kdf_parallelism: u32::try_from(par).unwrap_or(1),
            }),
            _ => None,
        })
    }

    /// Tx-aware version of [`Self::set_encryption`]. Use when the env flip
    /// must be atomic with bulk variable/override rewrites — otherwise the
    /// open transaction holds `SQLite`'s writer lock and a second `pool` write
    /// deadlocks with `database is locked`.
    pub async fn set_encryption_in_tx(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        id: &EnvironmentId,
        meta: &EncryptionMeta,
    ) -> Result<()> {
        let res = sqlx::query(
            "UPDATE environments \
             SET is_encrypted = 1, requires_unlock = 1, salt = ?, password_check = ?, \
                 kdf_mem_kib = ?, kdf_iters = ?, kdf_parallelism = ? \
             WHERE id = ?",
        )
        .bind(&meta.salt)
        .bind(&meta.password_check)
        .bind(i64::from(meta.kdf_mem_kib))
        .bind(i64::from(meta.kdf_iters))
        .bind(i64::from(meta.kdf_parallelism))
        .bind(id.as_str())
        .execute(&mut **tx)
        .await?;
        if res.rows_affected() == 0 {
            return Err(StorageError::NotFound);
        }
        Ok(())
    }

    /// Tx-aware version of [`Self::clear_encryption`]. Same rationale as
    /// [`Self::set_encryption_in_tx`].
    pub async fn clear_encryption_in_tx(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        id: &EnvironmentId,
    ) -> Result<()> {
        let res = sqlx::query(
            "UPDATE environments \
             SET is_encrypted = 0, requires_unlock = 0, salt = NULL, password_check = NULL, \
                 kdf_mem_kib = NULL, kdf_iters = NULL, kdf_parallelism = NULL \
             WHERE id = ?",
        )
        .bind(id.as_str())
        .execute(&mut **tx)
        .await?;
        if res.rows_affected() == 0 {
            return Err(StorageError::NotFound);
        }
        Ok(())
    }
}

fn map_unique_conflict(e: sqlx::Error) -> StorageError {
    if let sqlx::Error::Database(db) = &e {
        if db.message().contains("UNIQUE") {
            return StorageError::Conflict("environment name already exists in project".into());
        }
    }
    e.into()
}

#[derive(sqlx::FromRow)]
struct Row {
    id: String,
    project_id: String,
    name: String,
    requires_unlock: i64,
    is_encrypted: i64,
    created_at: i64,
}

impl Row {
    fn into_domain(self) -> Environment {
        Environment {
            id: EnvironmentId::from_trusted(self.id),
            project_id: ProjectId::from_trusted(self.project_id),
            name: self.name,
            requires_unlock: self.requires_unlock != 0,
            is_encrypted: self.is_encrypted != 0,
            created_at: self.created_at,
        }
    }
}
