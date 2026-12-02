-- Minimal synthetic OpenCode V2 source. Schema shape mirrors OpenCode v2.3.0
-- public tables; all values are authored synthetic data. `__SYNTHETIC_PROJECT__`
-- is replaced by tests with the canonical approved project folder before the
-- SQL is applied. See docs/cloud/opencode.md for selection rules.
CREATE TABLE session_v2 (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    workspace_id TEXT,
    parent_id TEXT,
    fork_session_id TEXT,
    fork_boundary TEXT,
    slug TEXT NOT NULL,
    directory TEXT NOT NULL,
    path TEXT,
    title TEXT,
    version TEXT NOT NULL,
    share_url TEXT,
    summary_additions INTEGER,
    summary_deletions INTEGER,
    summary_files INTEGER,
    summary_diffs TEXT,
    metadata TEXT,
    cost REAL DEFAULT 0 NOT NULL,
    tokens_input INTEGER DEFAULT 0 NOT NULL,
    tokens_output INTEGER DEFAULT 0 NOT NULL,
    tokens_reasoning INTEGER DEFAULT 0 NOT NULL,
    tokens_cache_read INTEGER DEFAULT 0 NOT NULL,
    tokens_cache_write INTEGER DEFAULT 0 NOT NULL,
    revert TEXT,
    permission TEXT,
    agent TEXT,
    model TEXT,
    time_created INTEGER NOT NULL,
    time_updated INTEGER NOT NULL,
    time_archived INTEGER
);
CREATE TABLE session_message (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES session_v2(id) ON DELETE CASCADE,
    type TEXT NOT NULL,
    seq INTEGER NOT NULL,
    time_created INTEGER NOT NULL,
    time_updated INTEGER NOT NULL,
    data TEXT NOT NULL
);
CREATE UNIQUE INDEX session_message_session_seq_idx ON session_message(session_id, seq);
INSERT INTO session_v2 (id, project_id, parent_id, fork_session_id, fork_boundary, slug, directory, title, version, agent, model, time_created, time_updated)
VALUES ('synthetic-opencode-session', 'global', NULL, NULL, NULL, 'synthetic', '__SYNTHETIC_PROJECT__', 'Synthetic native title', '2.3.0', 'synthetic-persona', ' { "id": "synthetic-model", "providerID": "synthetic" } ', 1, 2);
INSERT INTO session_message VALUES
    ('synthetic-msg-1', 'synthetic-opencode-session', 'user', 1, 1, 1, '{"time":{"created":1},"text":"Synthetic request."}'),
    ('synthetic-msg-2', 'synthetic-opencode-session', 'assistant', 2, 2, 2, '{"agent":"synthetic","model":{"id":"synthetic-model","providerID":"synthetic"},"time":{"created":2},"content":[{"type":"text","text":"Synthetic response."}]}');
