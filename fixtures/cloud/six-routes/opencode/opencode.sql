-- Minimal synthetic OpenCode V2 source. Schema shape follows OpenCode v2.4.5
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
    time_idle INTEGER,
    time_viewed INTEGER,
    idle_outcome TEXT,
    time_compacting INTEGER,
    time_archived INTEGER,
    time_suspended INTEGER,
    resume_attempts INTEGER DEFAULT 0 NOT NULL,
    time_busy INTEGER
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
CREATE TABLE session_part (
    message_id TEXT NOT NULL REFERENCES session_message(id) ON DELETE CASCADE,
    session_id TEXT NOT NULL REFERENCES session_v2(id) ON DELETE CASCADE,
    ordinal INTEGER NOT NULL, type TEXT NOT NULL, call_id TEXT,
    time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL,
    PRIMARY KEY(message_id, ordinal)
);
CREATE INDEX session_part_session_message_idx ON session_part(session_id, message_id, ordinal);
CREATE TABLE event_sequence (aggregate_id TEXT NOT NULL PRIMARY KEY, seq INTEGER NOT NULL, owner_id TEXT);
CREATE TABLE event (
    id TEXT PRIMARY KEY, aggregate_id TEXT NOT NULL REFERENCES event_sequence(aggregate_id),
    seq INTEGER NOT NULL, created INTEGER NOT NULL DEFAULT 0, type TEXT NOT NULL, data TEXT NOT NULL
);
CREATE UNIQUE INDEX event_aggregate_seq_idx ON event(aggregate_id, seq);
CREATE TABLE session_inbox (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES session_v2(id) ON DELETE CASCADE,
    type TEXT NOT NULL,
    payload TEXT NOT NULL,
    delivery TEXT NOT NULL,
    enqueued_seq INTEGER NOT NULL,
    time_created INTEGER NOT NULL
);
ALTER TABLE session_inbox ADD wake_on_restart INTEGER DEFAULT false NOT NULL;
CREATE UNIQUE INDEX session_inbox_session_enqueued_seq_idx ON session_inbox(session_id, enqueued_seq);
CREATE TABLE blob (
    hash TEXT PRIMARY KEY, mime TEXT NOT NULL, bytes INTEGER NOT NULL,
    width INTEGER, height INTEGER, data BLOB NOT NULL, time_created INTEGER NOT NULL
);
CREATE TABLE blob_ref (
    session_id TEXT NOT NULL REFERENCES session_v2(id) ON DELETE CASCADE,
    message_id TEXT NOT NULL,
    hash TEXT NOT NULL REFERENCES blob(hash) ON DELETE CASCADE,
    seq INTEGER NOT NULL,
    PRIMARY KEY(session_id, message_id, hash)
);
CREATE TABLE blob_v2 (
    id TEXT PRIMARY KEY, session_id TEXT, hash TEXT NOT NULL, mime TEXT NOT NULL,
    bytes INTEGER NOT NULL, name TEXT, width INTEGER, height INTEGER,
    duration_ms INTEGER, metadata TEXT, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL
);
CREATE INDEX blob_v2_hash_idx ON blob_v2(hash);
CREATE INDEX blob_v2_session_idx ON blob_v2(session_id, time_created) WHERE session_id IS NOT NULL;

INSERT INTO session_v2 (id, project_id, parent_id, slug, directory, title, version, agent, model, time_created, time_updated, time_busy)
VALUES ('synthetic-opencode-parent', 'global', NULL, 'synthetic-parent', '__SYNTHETIC_PROJECT__-other', 'Unapproved parent', '2.4.5', NULL, NULL, 1, 2, NULL),
       ('synthetic-opencode-session', 'global', 'synthetic-opencode-parent', 'synthetic', '__SYNTHETIC_PROJECT__', 'Synthetic native title', '2.4.5', 'synthetic-persona', ' { "id": "synthetic-model", "providerID": "synthetic" } ', 1767225601000, 1767225602000, 43);
INSERT INTO session_message VALUES
    ('synthetic-msg-1', 'synthetic-opencode-session', 'user', 1, 1767225601000, 1767225601000, '{"time":{"created":1767225601000},"text":"Synthetic request."}'),
    ('synthetic-msg-2', 'synthetic-opencode-session', 'assistant', 2, 1767225602000, 1767225602000, '{"agent":"synthetic","model":{"id":"synthetic-model","providerID":"synthetic","variant":"fast"},"time":{"created":1767225602000},"tokens":{"input":12,"output":3,"reasoning":0,"cache":{"read":4,"write":0}},"content":[]}'),
    ('synthetic-parent-msg', 'synthetic-opencode-parent', 'user', 1, 1, 1, '{"time":{"created":1},"text":"Unapproved parent content."}');
INSERT INTO session_inbox (id, session_id, type, payload, delivery, enqueued_seq, time_created)
VALUES ('synthetic-inbox-default', 'synthetic-opencode-session', 'user', '{"text":"Default wake flag."}', 'queued', 3, 3);
INSERT INTO session_inbox VALUES
    ('synthetic-inbox-wake', 'synthetic-opencode-session', 'user', '{"text":"Set wake flag."}', 'queued', 4, 4, 1);
INSERT INTO blob VALUES
    ('ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad', 'text/plain', 3, NULL, NULL, X'616263', 1),
    ('2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824', 'text/plain', 5, NULL, NULL, X'68656c6c6f', 1);
INSERT INTO blob_ref VALUES
    ('synthetic-opencode-session', 'synthetic-msg-1', 'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad', 1);
-- A matching session label does not make a catalog row or its hash owned.
INSERT INTO blob_v2 (id, session_id, hash, mime, bytes, name, time_created, time_updated) VALUES
    ('synthetic-catalog-1', 'synthetic-opencode-session', '2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824', 'text/plain', 5, 'Excluded session-labeled file', 1, 1),
    ('synthetic-catalog-2', 'synthetic-opencode-parent', '2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824', 'text/plain', 5, 'Excluded parent-labeled file', 1, 1),
    ('synthetic-catalog-3', NULL, 'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad', 'text/plain', 3, 'Excluded unlabeled file', 1, 1);

UPDATE session_v2 SET tokens_input = 19, tokens_output = 4, tokens_cache_read = 4
WHERE id = 'synthetic-opencode-session';
INSERT INTO session_part VALUES
    ('synthetic-msg-2', 'synthetic-opencode-session', 0, 'text', NULL, 1767225602000, 1767225602000, '{"type":"text","text":"Synthetic response."}');
INSERT INTO event_sequence VALUES ('synthetic-opencode-session', 2, NULL), ('synthetic-opencode-parent', 1, NULL);
INSERT INTO event VALUES
    ('synthetic-step', 'synthetic-opencode-session', 1, 1767225602000, 'session.step.ended.1', '{"sessionID":"synthetic-opencode-session","assistantMessageID":"synthetic-msg-2","finish":"stop","native":{"synthetic":{"responseId":"resp_synthetic","serviceTier":"default"}},"cost":0,"tokens":{"input":12,"output":3,"reasoning":0,"cache":{"read":4,"write":0}}}'),
    ('synthetic-generation', 'synthetic-opencode-session', 2, 1767225602000, 'session.usage.recorded.1', '{"sessionID":"synthetic-opencode-session","source":"generate","cost":0,"tokens":{"input":7,"output":1,"reasoning":0,"cache":{"read":0,"write":0}}}'),
    ('synthetic-parent-event', 'synthetic-opencode-parent', 1, 1, 'session.usage.recorded.1', '{"sessionID":"synthetic-opencode-parent","source":"generate","cost":0,"tokens":{"input":999,"output":1,"reasoning":0,"cache":{"read":0,"write":0}}}');
