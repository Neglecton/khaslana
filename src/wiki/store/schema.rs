//! 迁移全过程只使用一个 IMMEDIATE 事务。任何校验失败都保留原版本与原表。

use super::*;
use crate::wiki::catalog::{UNKNOWN_VERSION, WikiCatalog, invalid_catalog};
use rusqlite::Transaction;

const BUSINESS_TABLES: &[&str] = &[
    "wiki_state", "wiki_documents", "wiki_symbol_notes", "wiki_dependencies",
    "wiki_aliases", "wiki_catalog", "wiki_nodes",
];
const ACTIONS: &[&str] = &["INSERT", "UPDATE", "DELETE"];

impl WikiStore {
    pub(super) fn begin_write(&self) -> Result<Transaction<'_>> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate).map_err(map_db_err)?;
        if schema_version(&tx)? != WIKI_SCHEMA_VERSION {
            return Err(wiki_error(UNKNOWN_VERSION, &[]));
        }
        verify_repo_identity(&tx, &self.expected_repo_key_path, false)?;
        // 同一时刻只能有一个 SQLite 写者。标志只在本事务内可见，异常退出也会回滚。
        tx.execute("INSERT INTO wiki_write_guard VALUES (1)", []).map_err(map_db_err)?;
        Ok(tx)
    }

    pub(super) fn commit_write(&self, tx: Transaction<'_>) -> Result<()> {
        tx.execute("DELETE FROM wiki_write_guard", []).map_err(map_db_err)?;
        let version = self.data_version()?;
        tx.commit().map_err(map_db_err)?;
        self.observed_version.set(version);
        Ok(())
    }

    pub(super) fn ensure_schema(&self, repo_path: &Path) -> Result<()> {
        if current_schema(&self.conn)? {
            return Ok(());
        }
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate).map_err(map_db_err)?;
        if current_schema(&tx)? {
            return tx.commit().map_err(map_db_err);
        }
        let version = schema_version(&tx)?;
        if version == 0 {
            tx.execute_batch(include_str!("legacy.sql")).map_err(map_db_err)?;
        }
        let bound = verify_repo_identity(&tx, &self.expected_repo_key_path, false)?;
        if !bound && version < 2 {
            verify_unbound_data(&tx, repo_path)?;
        }
        if version < 2 {
            tx.execute_batch(
                "CREATE TABLE wiki_meta (
                    id INTEGER PRIMARY KEY CHECK (id = 1), repo_path TEXT NOT NULL, data_version INTEGER NOT NULL
                 );",
            ).map_err(map_db_err)?;
            // 不复用同路径已清空数据库的版本。预留高位供业务触发器继续递增。
            tx.execute(
                "INSERT INTO wiki_meta VALUES (1, ?1, 1 + (random() & 0x3fffffffffffffff))",
                [&self.expected_repo_key_path],
            ).map_err(map_db_err)?;
        }
        let counts = record_counts(&tx)?;
        // 兼容保留业务表、仅丢失版本元数据的旧库。不可对已有正文重复分配身份。
        let expanded: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'wiki_documents')",
            [], |row| row.get(0),
        ).map_err(map_db_err)?;
        if !expanded {
            for table in ["wiki_state", "wiki_pages", "wiki_page_deps", "wiki_symbol_notes"] {
                for action in ACTIONS {
                    tx.execute_batch(&format!("DROP TRIGGER IF EXISTS {table}_version_{action};"))
                        .map_err(map_db_err)?;
                }
            }
            tx.execute_batch(include_str!("v3.sql")).map_err(map_db_err)?;
            if counts.0 != 0 {
                let mut catalog = WikiCatalog::from_legacy(
                    &self.load_pages()?, &self.load_state()?.ok_or_else(identity_error)?.outline_commit_oid,
                );
                catalog.revision = 1;
                Self::write_catalog(&tx, &catalog)?;
            }
        }
        install_triggers(&tx)?;
        tx.pragma_update(None, "user_version", WIKI_SCHEMA_VERSION).map_err(map_db_err)?;
        verify_repo_identity(&tx, &self.expected_repo_key_path, false)?;
        verify_migration(&tx, counts)?;
        tx.commit().map_err(map_db_err)
    }
}

fn current_schema(conn: &Connection) -> Result<bool> {
    match schema_version(conn)? {
        WIKI_SCHEMA_VERSION => Ok(true),
        version if version > WIKI_SCHEMA_VERSION => Err(wiki_error(UNKNOWN_VERSION, &[])),
        _ => Ok(false),
    }
}

fn record_counts(conn: &Connection) -> Result<(i64, i64, i64)> {
    conn.query_row(
        "SELECT (SELECT count(*) FROM wiki_pages), (SELECT count(*) FROM wiki_page_deps),
                (SELECT count(*) FROM wiki_symbol_notes)",
        [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    ).map_err(map_db_err)
}

fn install_triggers(tx: &Transaction<'_>) -> Result<()> {
    for table in BUSINESS_TABLES {
        for action in ACTIONS {
            tx.execute_batch(&format!(
                "CREATE TRIGGER {table}_version_{action} AFTER {action} ON {table}
                 BEGIN UPDATE wiki_meta SET data_version = data_version + 1 WHERE id = 1; END;"
            )).map_err(map_db_err)?;
        }
    }
    // 保留原始身份和分支字段的独立变更检测。旧客户端写状态使用整行 UPSERT，必须拦截。
    for table in ["wiki_symbol_notes", "wiki_state"] {
        for action in ACTIONS {
            let event = match (table, *action) {
                ("wiki_state", "UPDATE") => "UPDATE OF id, outline_commit_oid, language, ai_authorized,
                    model, glossary_summary, cluster_json, outline_json, updated_at_millis",
                _ => action,
            };
            tx.execute_batch(&format!(
                "CREATE TRIGGER {table}_guard_{action} BEFORE {event} ON {table}
                 WHEN NOT EXISTS (SELECT 1 FROM wiki_write_guard WHERE id = 1)
                 BEGIN SELECT RAISE(ROLLBACK, 'wiki_v3_writer_required'); END;"
            )).map_err(map_db_err)?;
        }
    }
    tx.execute_batch(
        "CREATE TRIGGER wiki_permanent_alias BEFORE DELETE ON wiki_aliases
            BEGIN SELECT RAISE(ABORT, 'wiki_permanent_alias'); END;
         CREATE TRIGGER wiki_immutable_alias BEFORE UPDATE ON wiki_aliases
            BEGIN SELECT RAISE(ABORT, 'wiki_immutable_alias'); END;
         CREATE TRIGGER wiki_immutable_identity BEFORE UPDATE OF slug, page_id ON wiki_documents
            BEGIN SELECT RAISE(ABORT, 'wiki_immutable_identity'); END;
         CREATE TRIGGER wiki_immutable_note BEFORE UPDATE OF note_id ON wiki_symbol_notes
            BEGIN SELECT RAISE(ABORT, 'wiki_immutable_note'); END;
         CREATE TRIGGER wiki_publish_document AFTER INSERT ON wiki_documents BEGIN
            INSERT INTO wiki_aliases VALUES (new.slug, new.page_id);
            INSERT INTO wiki_documents_fts(page_id, title, summary, markdown)
                VALUES(new.page_id, new.title, new.summary, new.markdown);
         END;
         CREATE TRIGGER wiki_refresh_fts AFTER UPDATE OF title, summary, markdown ON wiki_documents BEGIN
            UPDATE wiki_documents_fts SET title = new.title, summary = new.summary, markdown = new.markdown
                WHERE page_id = new.page_id;
         END;",
    ).map_err(map_db_err)
}

fn verify_migration(tx: &Transaction<'_>, before: (i64, i64, i64)) -> Result<()> {
    let valid: bool = tx.query_row(
        "SELECT NOT EXISTS (SELECT 1 FROM pragma_foreign_key_check)
         AND NOT EXISTS (SELECT 1 FROM wiki_write_guard)
         AND (SELECT count(*) FROM wiki_documents) = ?1
         AND (SELECT count(DISTINCT page_id) FROM wiki_documents_fts) = ?1
         AND (SELECT count(*) FROM wiki_documents_fts) = ?1
         AND NOT EXISTS (SELECT 1 FROM wiki_documents d LEFT JOIN wiki_documents_fts f USING(page_id)
            WHERE f.page_id IS NULL OR d.markdown != f.markdown OR d.title != f.title OR d.summary != f.summary)
         AND (SELECT count(*) FROM sqlite_schema WHERE type = 'trigger' AND name LIKE 'wiki_%_version_%') = ?2",
        params![before.0, (BUSINESS_TABLES.len() * ACTIONS.len()) as i64], |r| r.get(0),
    ).map_err(map_db_err)?;
    if !valid || record_counts(tx)? != before {
        return Err(invalid_catalog());
    }
    tx.execute("INSERT INTO wiki_documents_fts(wiki_documents_fts) VALUES('integrity-check')", [])
        .map_err(map_db_err)?;
    Ok(())
}
