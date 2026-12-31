CREATE TABLE IF NOT EXISTS wiki_state (
    id                 INTEGER PRIMARY KEY CHECK (id = 1),
    repo_path          TEXT NOT NULL,
    branch_name        TEXT NOT NULL,
    outline_commit_oid TEXT NOT NULL,
    language           TEXT NOT NULL,
    ai_authorized      INTEGER NOT NULL DEFAULT 0,
    model              TEXT NOT NULL DEFAULT '',
    glossary_summary   TEXT NOT NULL DEFAULT '',
    cluster_json       TEXT NOT NULL DEFAULT '{}',
    outline_json       TEXT NOT NULL DEFAULT '{}',
    updated_at_millis  INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS wiki_pages (
    slug                    TEXT PRIMARY KEY,
    parent_slug             TEXT,
    order_index             INTEGER NOT NULL,
    title                   TEXT NOT NULL,
    kind                    TEXT NOT NULL,
    summary                 TEXT NOT NULL DEFAULT '',
    cluster_ids_json        TEXT NOT NULL DEFAULT '[]',
    owned_files_json        TEXT NOT NULL DEFAULT '[]',
    focus_symbols_json      TEXT NOT NULL DEFAULT '[]',
    status                  TEXT NOT NULL,
    base_commit_oid         TEXT NOT NULL DEFAULT '',
    language                TEXT NOT NULL DEFAULT '',
    model                   TEXT NOT NULL DEFAULT '',
    prompt_version          INTEGER NOT NULL DEFAULT 1,
    markdown                TEXT NOT NULL DEFAULT '',
    verified_citations_json TEXT NOT NULL DEFAULT '[]',
    invalid_citations_json  TEXT NOT NULL DEFAULT '[]',
    error_message           TEXT NOT NULL DEFAULT '',
    generated_at_millis     INTEGER NOT NULL DEFAULT 0,
    updated_at_millis       INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS wiki_page_deps (
    page_slug  TEXT NOT NULL REFERENCES wiki_pages(slug) ON DELETE CASCADE,
    dep_kind   TEXT NOT NULL,
    dep_key    TEXT NOT NULL,
    file_path  TEXT NOT NULL DEFAULT '',
    start_line INTEGER NOT NULL DEFAULT 0,
    end_line   INTEGER NOT NULL DEFAULT 0,
    blob_oid   TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (page_slug, dep_kind, dep_key, start_line, end_line)
);

CREATE INDEX IF NOT EXISTS idx_wiki_deps_lookup
    ON wiki_page_deps (dep_kind, dep_key);
CREATE INDEX IF NOT EXISTS idx_wiki_deps_file
    ON wiki_page_deps (file_path);

CREATE TABLE IF NOT EXISTS wiki_symbol_notes (
    qualified_name          TEXT PRIMARY KEY,
    symbol_name             TEXT NOT NULL,
    symbol_kind             TEXT NOT NULL,
    file_path               TEXT NOT NULL,
    start_line              INTEGER NOT NULL DEFAULT 0,
    end_line                INTEGER NOT NULL DEFAULT 0,
    blob_oid                TEXT NOT NULL DEFAULT '',
    module_slug             TEXT NOT NULL DEFAULT '',
    base_commit_oid         TEXT NOT NULL DEFAULT '',
    language                TEXT NOT NULL DEFAULT '',
    model                   TEXT NOT NULL DEFAULT '',
    prompt_version          INTEGER NOT NULL DEFAULT 1,
    status                  TEXT NOT NULL,
    markdown                TEXT NOT NULL DEFAULT '',
    verified_citations_json TEXT NOT NULL DEFAULT '[]',
    invalid_citations_json  TEXT NOT NULL DEFAULT '[]',
    error_message           TEXT NOT NULL DEFAULT '',
    generated_at_millis     INTEGER NOT NULL DEFAULT 0,
    updated_at_millis       INTEGER NOT NULL
);

CREATE VIRTUAL TABLE IF NOT EXISTS wiki_pages_fts USING fts5(
    slug UNINDEXED,
    title,
    summary,
    markdown,
    tokenize='unicode61 remove_diacritics 2'
);
