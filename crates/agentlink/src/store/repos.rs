use std::path::{Path, PathBuf};

use rusqlite::Row;

use super::{Result, Store, StoreError, none_if_missing, not_found};
use crate::model::{RepoInfo, now_ms};

/// Canonical absolute path without the Windows `\\?\` verbatim prefix.
pub fn canonical(path: &Path) -> std::io::Result<PathBuf> {
    let p = std::fs::canonicalize(path)?;
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return Ok(PathBuf::from(format!(r"\\{rest}")));
    }
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        return Ok(PathBuf::from(rest));
    }
    Ok(p)
}

fn row_repo(r: &Row<'_>) -> rusqlite::Result<RepoInfo> {
    Ok(RepoInfo {
        id: r.get(0)?,
        name: r.get(1)?,
        path: PathBuf::from(r.get::<_, String>(2)?),
        network: r.get::<_, i64>(3)? != 0,
    })
}

const COLS: &str = "id, name, path, network";

impl Store {
    /// Register `path` as a known repo (idempotent). Its short name is the
    /// directory name, suffixed `~2`, `~3`… when another repo already has it.
    pub fn ensure_repo(&self, path: &Path) -> Result<RepoInfo> {
        let path = canonical(path)?;
        let path_s = path.to_string_lossy().into_owned();
        if let Some(r) = self
            .conn
            .query_row(
                &format!("SELECT {COLS} FROM repos WHERE path = ?1"),
                [&path_s],
                row_repo,
            )
            .map(Some)
            .or_else(none_if_missing)?
        {
            self.conn
                .execute("UPDATE repos SET removed = 0 WHERE id = ?1", [r.id])?;
            return Ok(r);
        }
        let base = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "root".into());
        let mut name = base.clone();
        let mut n = 2;
        while self.name_taken(&name)? {
            name = format!("{base}~{n}");
            n += 1;
        }
        self.conn.execute(
            "INSERT INTO repos(name, path, network, added_at) VALUES(?1, ?2, 0, ?3)",
            (&name, &path_s, now_ms()),
        )?;
        Ok(RepoInfo {
            id: self.conn.last_insert_rowid(),
            name,
            path,
            network: false,
        })
    }

    fn name_taken(&self, name: &str) -> Result<bool> {
        let n: i64 =
            self.conn
                .query_row("SELECT COUNT(*) FROM repos WHERE name = ?1", [name], |r| {
                    r.get(0)
                })?;
        Ok(n > 0)
    }

    /// A known (not removed) repo by short name.
    pub fn repo_by_name(&self, name: &str) -> Result<Option<RepoInfo>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {COLS} FROM repos WHERE name = ?1 AND removed = 0"),
                [name],
                row_repo,
            )
            .map(Some)
            .or_else(none_if_missing)?)
    }

    pub fn repo(&self, id: i64) -> Result<RepoInfo> {
        self.conn
            .query_row(
                &format!("SELECT {COLS} FROM repos WHERE id = ?1"),
                [id],
                row_repo,
            )
            .map_err(not_found)
    }

    pub fn list_repos(&self) -> Result<Vec<RepoInfo>> {
        let mut st = self.conn.prepare(&format!(
            "SELECT {COLS} FROM repos WHERE removed = 0 ORDER BY name"
        ))?;
        let rows = st
            .query_map([], row_repo)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// The known repo containing `path` (the deepest one if nested).
    pub fn repo_for_path(&self, path: &Path) -> Result<Option<RepoInfo>> {
        let Ok(path) = canonical(path) else {
            return Ok(None);
        };
        Ok(self
            .list_repos()?
            .into_iter()
            .filter(|r| path.starts_with(&r.path))
            .max_by_key(|r| r.path.as_os_str().len()))
    }

    /// Turn network access on or off for headless agents launched into `name`.
    pub fn set_repo_network(&self, name: &str, network: bool) -> Result<RepoInfo> {
        let n = self.conn.execute(
            "UPDATE repos SET network = ?2 WHERE name = ?1 AND removed = 0",
            (name, i64::from(network)),
        )?;
        if n == 0 {
            return Err(StoreError::NotFound);
        }
        self.repo_by_name(name)?.ok_or(StoreError::NotFound)
    }

    /// Forget a known repo: it can no longer be addressed or launched into
    /// until a session registers there again. History is kept.
    pub fn remove_repo(&self, name: &str) -> Result<()> {
        let n = self.conn.execute(
            "UPDATE repos SET removed = 1 WHERE name = ?1 AND removed = 0",
            [name],
        )?;
        if n == 0 {
            Err(StoreError::NotFound)
        } else {
            Ok(())
        }
    }
}
