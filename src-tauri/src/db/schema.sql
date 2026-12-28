CREATE TABLE IF NOT EXISTS workspaces(
    id TEXT PRIMARY KEY,
    path TEXT UNIQUE NOT NULL,
    name TEXT NOT NULL,
    last_opened_at INTEGER
);
CREATE TABLE IF NOT EXISTS pi_workspace_trust(
    workspace_id TEXT PRIMARY KEY REFERENCES workspaces(id) ON DELETE CASCADE,
    path TEXT NOT NULL,
    root TEXT NOT NULL,
    directory_id TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS sessions(
    engine TEXT NOT NULL,
    session_id TEXT NOT NULL,
    workspace_path TEXT NOT NULL,
    file_path TEXT NOT NULL,
    file_size INTEGER NOT NULL,
    file_mtime_ms INTEGER NOT NULL,
    title TEXT NOT NULL DEFAULT '',
    preview TEXT NOT NULL DEFAULT '',
    created_at INTEGER,
    updated_at INTEGER,
    message_count INTEGER NOT NULL DEFAULT 0,
    pinned INTEGER NOT NULL DEFAULT 0,
    custom_title TEXT,
    PRIMARY KEY(engine, session_id)
);
CREATE INDEX IF NOT EXISTS idx_sessions_workspace ON sessions(workspace_path);
-- Short-token search walks sessions in page order and stops once full.
CREATE INDEX IF NOT EXISTS idx_sessions_recency ON sessions(updated_at DESC, engine, session_id);
-- App-owned archive markers. CLI transcripts remain untouched; the
-- independent marker survives scanner upserts and workspace re-adds.
-- The snapshot also covers plugin-fed remote sessions, which have no
-- local row in `sessions`.
CREATE TABLE IF NOT EXISTS session_archives(
    engine TEXT NOT NULL,
    session_id TEXT NOT NULL,
    workspace_path TEXT NOT NULL,
    snapshot_json TEXT NOT NULL,
    archived_at INTEGER NOT NULL,
    PRIMARY KEY(engine, session_id)
);
CREATE INDEX IF NOT EXISTS idx_session_archives_workspace
    ON session_archives(workspace_path);
CREATE TABLE IF NOT EXISTS meta(
    key TEXT PRIMARY KEY,
    value TEXT
);
CREATE TABLE IF NOT EXISTS granted_roots(
    path TEXT PRIMARY KEY,
    granted_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS session_workspaces(
    engine TEXT NOT NULL,
    session_id TEXT NOT NULL,
    workspace_path TEXT NOT NULL REFERENCES workspaces(path) ON DELETE CASCADE,
    PRIMARY KEY(engine, session_id)
);
CREATE TABLE IF NOT EXISTS web_devices(
    id TEXT PRIMARY KEY,
    user_agent TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL,
    last_seen_at INTEGER NOT NULL,
    approved_at INTEGER,
    name TEXT
);
CREATE TABLE IF NOT EXISTS plugin_kv(
    plugin_id TEXT NOT NULL,
    key TEXT NOT NULL,
    value TEXT NOT NULL,
    PRIMARY KEY(plugin_id, key)
);
-- `workspace_path` is the workspace the frame was accepted in. A
-- remote session has no `sessions` row, so a purge that joins through
-- it can never reach these identities; the column is what lets
-- removing a workspace reclaim them.
CREATE TABLE IF NOT EXISTS accepted_internal_frames(
    engine TEXT NOT NULL,
    session_id TEXT NOT NULL,
    frame_hash TEXT NOT NULL,
    workspace_path TEXT NOT NULL DEFAULT '',
    PRIMARY KEY(engine, session_id, frame_hash)
);
CREATE TABLE IF NOT EXISTS session_models(
    engine TEXT NOT NULL,
    session_id TEXT NOT NULL,
    model TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY(engine, session_id)
);
-- Reasoning effort the session last ran, same shape and same reason as
-- the model row above: the transcript is not a reliable carrier, and a
-- session reopened here must keep running the level it used.
CREATE TABLE IF NOT EXISTS session_efforts(
    engine TEXT NOT NULL,
    session_id TEXT NOT NULL,
    effort TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY(engine, session_id)
);
-- Channel the session last ran. Spawn injects env from this id; the
-- CLI's own files stay official so concurrent sessions can differ.
CREATE TABLE IF NOT EXISTS session_providers(
    engine TEXT NOT NULL,
    session_id TEXT NOT NULL,
    provider_id TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY(engine, session_id)
);
-- Message bodies for full-text search. The transcript files stay
-- the source of truth; this table is a derived index rebuilt by
-- history::search::index_pending whenever a file's stat moves.
CREATE TABLE IF NOT EXISTS session_messages(
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    engine TEXT NOT NULL,
    session_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    role TEXT NOT NULL,
    text TEXT NOT NULL,
    ts_ms INTEGER,
    UNIQUE(engine, session_id, seq),
    FOREIGN KEY(engine, session_id)
        REFERENCES sessions(engine, session_id) ON DELETE CASCADE
);
-- External-content FTS5: text lives once in session_messages, the
-- FTS table is index-only and the triggers sync both in the same
-- transaction. trigram because unicode61 (agentsview's choice) has
-- no CJK substring capability: a run of Chinese is one token there,
-- while trigram gives substring match for Chinese and English alike.
CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
    text,
    content='session_messages',
    content_rowid='id',
    tokenize='trigram'
);
CREATE TRIGGER IF NOT EXISTS session_messages_ai AFTER INSERT ON session_messages BEGIN
    INSERT INTO messages_fts(rowid, text) VALUES(new.id, new.text);
END;
CREATE TRIGGER IF NOT EXISTS session_messages_ad AFTER DELETE ON session_messages BEGIN
    INSERT INTO messages_fts(messages_fts, rowid, text) VALUES('delete', old.id, old.text);
END;
CREATE TRIGGER IF NOT EXISTS session_messages_au AFTER UPDATE ON session_messages BEGIN
    INSERT INTO messages_fts(messages_fts, rowid, text) VALUES('delete', old.id, old.text);
    INSERT INTO messages_fts(rowid, text) VALUES(new.id, new.text);
END;
-- Per-session index stamp: a session re-parses only when its file
-- stat or the index derivation version moved. Cascade-kept with the
-- sessions row like session_messages.
CREATE TABLE IF NOT EXISTS fts_state(
    engine TEXT NOT NULL,
    session_id TEXT NOT NULL,
    file_size INTEGER NOT NULL,
    file_mtime_ms INTEGER NOT NULL,
    version TEXT NOT NULL,
    indexed_at INTEGER NOT NULL,
    PRIMARY KEY(engine, session_id),
    FOREIGN KEY(engine, session_id)
        REFERENCES sessions(engine, session_id) ON DELETE CASCADE
);
-- 计划预览与人工审批的审批事实源(engine/plan_review.rs)。独立于
-- session_messages 搜索索引,不声明 FK:sessions 行由扫描器从
-- transcript 建立,可能晚于计划记录到达,删除由 sessions 的清理
-- 路径显式级联(delete_reviews_for_session/_workspace)。
CREATE TABLE IF NOT EXISTS plan_reviews(
    plan_id TEXT NOT NULL,
    engine TEXT NOT NULL,
    session_id TEXT NOT NULL,
    workspace_path TEXT NOT NULL,
    run_id TEXT,
    revision INTEGER NOT NULL,
    title TEXT NOT NULL DEFAULT '',
    content TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    complete INTEGER NOT NULL DEFAULT 0,
    review_kind TEXT NOT NULL,
    native_plan_id TEXT,
    exec_permission TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL,
    execution TEXT NOT NULL DEFAULT 'not_started',
    decision TEXT,
    decision_intent_at INTEGER,
    applied_at INTEGER,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    superseded_by INTEGER,
    PRIMARY KEY(plan_id, revision)
);
CREATE INDEX IF NOT EXISTS idx_plan_reviews_session
    ON plan_reviews(engine, session_id);
-- 持久记忆条目(memory.rs):每个 Bot 一份 MEMORY(target='memory',
-- bot_id=Bot id),全局共用一份 USER(target='user', bot_id='')。
-- 上限是写入时的闸,不是存储的约束:超限的写入被拒绝而不是截断。
CREATE TABLE IF NOT EXISTS memory_entries(
    id TEXT PRIMARY KEY,
    target TEXT NOT NULL,
    bot_id TEXT NOT NULL DEFAULT '',
    content TEXT NOT NULL,
    source TEXT NOT NULL DEFAULT 'user',
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_memory_scope
    ON memory_entries(target, bot_id);
-- 待审批写入(memory/pending.rs):开启「写入需要审批」后,模型/复盘的
-- 写入先落在这里,用户批准才执行。target_snapshot 是暂存时目标条目的
-- 原文,审批时原文已变就拒绝执行(而不是覆盖用户的编辑)。
CREATE TABLE IF NOT EXISTS pending_memory_writes(
    id TEXT PRIMARY KEY,
    target TEXT NOT NULL,
    bot_id TEXT NOT NULL DEFAULT '',
    op TEXT NOT NULL,
    content TEXT,
    old_text TEXT,
    target_entry_id TEXT,
    target_snapshot TEXT,
    origin TEXT NOT NULL DEFAULT 'agent',
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pending_memory_scope
    ON pending_memory_writes(target, bot_id);
