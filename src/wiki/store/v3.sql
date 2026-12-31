-- 旧表的正文、语言、引文和状态原位保留，旧表名不再接受写入。
ALTER TABLE wiki_pages RENAME TO wiki_documents;
ALTER TABLE wiki_documents ADD COLUMN page_id TEXT NOT NULL DEFAULT '';
ALTER TABLE wiki_documents ADD COLUMN index_generation TEXT NOT NULL DEFAULT '';
ALTER TABLE wiki_documents ADD COLUMN spec_json TEXT NOT NULL DEFAULT '{}';
ALTER TABLE wiki_documents ADD COLUMN spec_revision INTEGER NOT NULL DEFAULT 1;
ALTER TABLE wiki_documents ADD COLUMN generated_spec_revision INTEGER NOT NULL DEFAULT 0;
ALTER TABLE wiki_documents ADD COLUMN generated_roots TEXT NOT NULL DEFAULT '[]';
ALTER TABLE wiki_documents ADD COLUMN content_version INTEGER NOT NULL DEFAULT 0;
UPDATE wiki_documents SET page_id = lower(hex(randomblob(16))),
    generated_spec_revision = (trim(markdown) != ''), content_version = (trim(markdown) != ''),
    spec_json = json_object('title', title, 'summary', summary,
        'template', CASE WHEN kind = 'overview' THEN 'overview' ELSE 'architecture' END);
CREATE UNIQUE INDEX wiki_document_id ON wiki_documents(page_id);
CREATE UNIQUE INDEX wiki_document_version ON wiki_documents(page_id, content_version);
CREATE UNIQUE INDEX wiki_document_alias ON wiki_documents(page_id, slug);
CREATE UNIQUE INDEX wiki_single_overview ON wiki_documents(kind) WHERE kind = 'overview';
CREATE TABLE wiki_aliases (
    slug TEXT PRIMARY KEY NOT NULL,
    page_id TEXT UNIQUE NOT NULL,
    FOREIGN KEY (page_id, slug) REFERENCES wiki_documents(page_id, slug) ON DELETE RESTRICT
);
INSERT INTO wiki_aliases SELECT slug, page_id FROM wiki_documents;
CREATE VIEW wiki_pages AS
    SELECT a.slug, d.parent_slug, d.order_index, d.title, d.kind, d.summary,
        d.cluster_ids_json, d.owned_files_json, d.focus_symbols_json, d.status,
        d.base_commit_oid, d.language, d.model, d.prompt_version, d.markdown,
        d.verified_citations_json, d.invalid_citations_json, d.error_message,
        d.generated_at_millis, d.updated_at_millis
    FROM wiki_documents d JOIN wiki_aliases a USING(page_id);

CREATE TABLE wiki_catalog (
    id INTEGER PRIMARY KEY CHECK(id = 1), revision INTEGER NOT NULL DEFAULT 0,
    strategy TEXT NOT NULL DEFAULT '', config_json TEXT NOT NULL DEFAULT '{}',
    planned_commit_oid TEXT NOT NULL DEFAULT '', repaired_nodes TEXT NOT NULL DEFAULT '[]',
    plan_config TEXT, legacy_authorized INTEGER NOT NULL DEFAULT 0
);
INSERT INTO wiki_catalog(id, legacy_authorized) VALUES(1, coalesce((SELECT ai_authorized FROM wiki_state), 0));
-- 保留历史记录供迁移判断，旧布尔值不能替代针对目标服务和范围的授权。
UPDATE wiki_state SET ai_authorized = 0 WHERE ai_authorized != 0;
CREATE TABLE wiki_nodes (
    node_id TEXT PRIMARY KEY NOT NULL,
    parent_id TEXT REFERENCES wiki_nodes(node_id) DEFERRABLE INITIALLY DEFERRED,
    position INTEGER UNIQUE NOT NULL, title TEXT NOT NULL,
    page_id TEXT UNIQUE REFERENCES wiki_documents(page_id) ON DELETE RESTRICT
);
CREATE INDEX wiki_children ON wiki_nodes(parent_id, position);
CREATE TABLE wiki_dependencies (
    page_id TEXT NOT NULL, content_version INTEGER NOT NULL,
    dep_kind TEXT NOT NULL, dep_key TEXT NOT NULL, file_path TEXT NOT NULL,
    start_line INTEGER NOT NULL, end_line INTEGER NOT NULL, blob_oid TEXT NOT NULL,
    observed INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(page_id, dep_kind, dep_key, file_path, start_line, end_line),
    FOREIGN KEY(page_id, content_version) REFERENCES wiki_documents(page_id, content_version)
        DEFERRABLE INITIALLY DEFERRED
);
CREATE INDEX wiki_source_key ON wiki_dependencies(dep_kind, dep_key);
CREATE INDEX wiki_source_path ON wiki_dependencies(file_path);
INSERT INTO wiki_dependencies
    SELECT d.page_id, d.content_version, e.dep_kind, e.dep_key, e.file_path,
        e.start_line, e.end_line, e.blob_oid, 0
    FROM wiki_page_deps e JOIN wiki_documents d ON e.page_slug = d.slug;
DROP TABLE wiki_page_deps;
CREATE VIEW wiki_page_deps AS
    SELECT a.slug AS page_slug, e.dep_kind, e.dep_key, e.file_path, e.start_line, e.end_line, e.blob_oid
    FROM wiki_dependencies e JOIN wiki_aliases a USING(page_id);

-- 同名定义按定义证据分开，旧查询遇到多个候选时不自动套用。
ALTER TABLE wiki_symbol_notes RENAME TO wiki_notes_legacy;
CREATE TABLE wiki_symbol_notes (
    qualified_name TEXT NOT NULL, symbol_name TEXT NOT NULL, symbol_kind TEXT NOT NULL,
    file_path TEXT NOT NULL, start_line INTEGER NOT NULL DEFAULT 0, end_line INTEGER NOT NULL DEFAULT 0,
    blob_oid TEXT NOT NULL DEFAULT '', module_slug TEXT NOT NULL DEFAULT '',
    base_commit_oid TEXT NOT NULL DEFAULT '', language TEXT NOT NULL DEFAULT '', model TEXT NOT NULL DEFAULT '',
    prompt_version INTEGER NOT NULL DEFAULT 1, status TEXT NOT NULL, markdown TEXT NOT NULL DEFAULT '',
    verified_citations_json TEXT NOT NULL DEFAULT '[]', invalid_citations_json TEXT NOT NULL DEFAULT '[]',
    error_message TEXT NOT NULL DEFAULT '', generated_at_millis INTEGER NOT NULL DEFAULT 0,
    updated_at_millis INTEGER NOT NULL,
    note_id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(16)))),
    UNIQUE(qualified_name, file_path, symbol_kind, start_line, end_line, blob_oid)
);
INSERT INTO wiki_symbol_notes SELECT qualified_name, symbol_name, symbol_kind, file_path,
    start_line, end_line, blob_oid, module_slug, base_commit_oid, language, model, prompt_version,
    status, markdown, verified_citations_json, invalid_citations_json, error_message,
    generated_at_millis, updated_at_millis, lower(hex(randomblob(16))) FROM wiki_notes_legacy;
DROP TABLE wiki_notes_legacy;
CREATE TABLE wiki_write_guard (id INTEGER PRIMARY KEY CHECK(id = 1));

DROP TABLE wiki_pages_fts;
CREATE VIRTUAL TABLE wiki_documents_fts USING fts5(
    page_id UNINDEXED, title, summary, markdown, tokenize='unicode61 remove_diacritics 2'
);
INSERT INTO wiki_documents_fts(rowid, page_id, title, summary, markdown)
    SELECT rowid, page_id, title, summary, markdown FROM wiki_documents;
CREATE VIEW wiki_pages_fts AS
    SELECT a.slug, f.title, f.summary, f.markdown FROM wiki_documents_fts f JOIN wiki_aliases a USING(page_id);
