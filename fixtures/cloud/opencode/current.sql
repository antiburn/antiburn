-- Authored synthetic values and schema from OpenCode v2.3.0, a6b15d33daf6ab7d35569f6d711fdb630b9f04e7.
-- See packages/core/src/session/sql.ts, event/sql.ts, and job/sql.ts.
CREATE TABLE session_v2 (
    id TEXT PRIMARY KEY, project_id TEXT NOT NULL, workspace_id TEXT,
    parent_id TEXT, fork_session_id TEXT, fork_boundary TEXT,
    slug TEXT NOT NULL, directory TEXT NOT NULL, path TEXT, title TEXT,
    version TEXT NOT NULL, share_url TEXT,
    summary_additions INTEGER, summary_deletions INTEGER, summary_files INTEGER,
    summary_diffs TEXT, metadata TEXT, cost REAL DEFAULT 0 NOT NULL,
    tokens_input INTEGER DEFAULT 0 NOT NULL, tokens_output INTEGER DEFAULT 0 NOT NULL,
    tokens_reasoning INTEGER DEFAULT 0 NOT NULL, tokens_cache_read INTEGER DEFAULT 0 NOT NULL,
    tokens_cache_write INTEGER DEFAULT 0 NOT NULL, revert TEXT, permission TEXT,
    agent TEXT, model TEXT, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL,
    time_busy INTEGER, time_idle INTEGER, time_viewed INTEGER, idle_outcome TEXT,
    time_compacting INTEGER, time_archived INTEGER, time_suspended INTEGER,
    resume_attempts INTEGER DEFAULT 0 NOT NULL
);
CREATE INDEX session_v2_parent_idx ON session_v2(parent_id);
CREATE TABLE session_message (
    id TEXT PRIMARY KEY, session_id TEXT NOT NULL REFERENCES session_v2(id) ON DELETE CASCADE,
    type TEXT NOT NULL, seq INTEGER NOT NULL, time_created INTEGER NOT NULL,
    time_updated INTEGER NOT NULL, data TEXT NOT NULL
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
    id TEXT PRIMARY KEY, session_id TEXT NOT NULL REFERENCES session_v2(id),
    type TEXT NOT NULL, payload TEXT NOT NULL, delivery TEXT NOT NULL,
    enqueued_seq INTEGER NOT NULL, time_created INTEGER NOT NULL
);
CREATE TABLE instruction_entry (
    session_id TEXT NOT NULL REFERENCES session_v2(id), key TEXT NOT NULL, value TEXT,
    removed INTEGER NOT NULL DEFAULT 0, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL,
    PRIMARY KEY(session_id, key)
);
CREATE TABLE instruction_state (
    session_id TEXT PRIMARY KEY REFERENCES session_v2(id),
    epoch_start INTEGER NOT NULL, through_seq INTEGER NOT NULL,
    initial_values TEXT NOT NULL, current_values TEXT NOT NULL
);
CREATE TABLE instruction_blob (hash TEXT PRIMARY KEY, value TEXT);
CREATE TABLE blob (
    hash TEXT PRIMARY KEY, mime TEXT NOT NULL, bytes INTEGER NOT NULL,
    width INTEGER, height INTEGER, data BLOB NOT NULL, time_created INTEGER NOT NULL
);
CREATE TABLE blob_ref (
    session_id TEXT NOT NULL REFERENCES session_v2(id), message_id TEXT NOT NULL,
    hash TEXT NOT NULL REFERENCES blob(hash), seq INTEGER NOT NULL,
    PRIMARY KEY(session_id, message_id, hash)
);
CREATE TABLE job (
    notification_id TEXT PRIMARY KEY, id TEXT NOT NULL, session_id TEXT NOT NULL,
    child_session_id TEXT, kind TEXT NOT NULL, title TEXT, status TEXT NOT NULL,
    output TEXT, error TEXT, recovery TEXT NOT NULL,
    time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL
);
CREATE INDEX job_session_idx ON job(session_id);
-- These rows must never become capture payload.
CREATE TABLE credential (id TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE schedule (id TEXT PRIMARY KEY, session_id TEXT, action TEXT);

INSERT INTO session_v2 (id, project_id, parent_id, fork_session_id, fork_boundary, slug, directory, title, version, model, time_created, time_updated, time_archived)
VALUES ('ses_main', 'global', NULL, NULL, NULL, 'main', '/synthetic/project', 'Main', '2.3.0', ' { "id": "Exact Model ID", "providerID": "synthetic", "future": 1 } ', 1, 154, 155),
       ('ses_child', 'global', 'ses_main', NULL, NULL, 'child', '/synthetic/child', 'Child', '2.3.0', NULL, 1, 2, NULL),
       ('ses_detached', 'global', 'ses_absent', NULL, NULL, 'detached', '/synthetic/detached', 'Detached', '2.3.0', NULL, 1, 2, NULL),
       ('ses_fork', 'global', NULL, 'ses_main', '{"type":"through","messageID":"msg_user"}', 'fork', '/synthetic/fork', 'Fork', '2.0.32', NULL, 1, 2, NULL);
INSERT INTO session_message VALUES
('msg_user', 'ses_main', 'user', 2, 2, 2, '{"time":{"created":2},"text":"main request","files":[{"mime":"text/plain","source":{"type":"inline"},"name":"hello.txt","uri":"media:2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"}]}'),
('msg_inline', 'ses_main', 'assistant', 3, 3, 3, '{"agent":"synthetic","model":{"id":"synthetic","providerID":"synthetic"},"time":{"created":3},"content":[{"type":"text","text":"inline answer"},{"state":{"status":"completed","input":{},"content":[{"mime":"text/plain","uri":"media:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad","type":"file","name":"result.txt"}]},"type":"tool","id":"call_inline","name":"fixture_file","time":{"created":3,"completed":3}}]}'),
('msg_split', 'ses_main', 'assistant', 4, 4, 140, '{"agent":"synthetic","model":{"id":"synthetic","providerID":"synthetic"},"time":{"created":4,"completed":140},"content":[{"type":"text","text":"inline suffix"}]}'),
('msg_opaque', 'ses_main', 'future-record', 5, 5, 5, 'not JSON: preserve this unknown native record'),
('msg_instruction', 'ses_main', 'system', 6, 6, 6, '{"text":"The context under \"deleted\" no longer applies. Disregard it.\n\nThe context under \"rules\" changed and supersedes the previous value:\n<context key=\"rules\">\nretired\n</context>","description":"Instructions updated: api/deleted, api/rules","metadata":{"notice":"instructions","instructionSources":["api/deleted","api/rules"]},"time":{"created":6}}'),
('msg_nested', 'ses_main', 'synthetic', 14, 130, 130, '{"text":"Instructions from: /synthetic/project/sample/AGENTS.md\nUse sample settings.","description":"Loaded sample/AGENTS.md","metadata":{"instruction":{"paths":["/synthetic/project/sample/AGENTS.md"]}},"time":{"created":130}}'),
('msg_instruction_current', 'ses_main', 'system', 15, 130, 130, '{"text":"The context under \"rules\" changed and supersedes the previous value:\n<context key=\"rules\">\ncurrent\n</context>","description":"Instructions updated: api/rules","metadata":{"notice":"instructions","instructionSources":["api/rules"]},"time":{"created":130}}'),
('msg_shell_saved', 'ses_main', 'synthetic', 17, 140, 140, '{"text":"<shell id=\"sh_saved\" state=\"completed\" command=\"printf sample\">\nsample\n</shell>","description":"printf sample","metadata":{"source":"shell","shellID":"sh_saved","jobID":"sh_saved","state":"completed","truncated":false,"exit":0},"time":{"created":140}}'),
('msg_shell_consumed', 'ses_main', 'synthetic', 19, 140, 140, '{"text":"<shell id=\"sh_consumed\" state=\"completed\" command=\"printf sample\">\nsample\n</shell>","description":"printf sample","metadata":{"source":"shell","shellID":"sh_consumed","jobID":"sh_consumed","state":"completed","truncated":false,"exit":0},"time":{"created":140}}'),
('msg_child_first', 'ses_main', 'synthetic', 21, 141, 141, '{"text":"<subagent sessionID=\"ses_child\" state=\"running\" description=\"Check the sample\">\nSample checked.\n\nBackground work still running:\n- shell (sh_child): printf sample\n</subagent>","description":"Check the sample","metadata":{"source":"subagent","childID":"ses_child","agent":"synthetic","state":"completed"},"time":{"created":141}}'),
('msg_child_next', 'ses_main', 'synthetic', 23, 141, 141, '{"text":"<subagent sessionID=\"ses_child\" state=\"running\" description=\"Check the sample\">\nSample checked.\n\nBackground work still running:\n- shell (sh_child): printf sample\n</subagent>","description":"Check the sample","metadata":{"source":"subagent","childID":"ses_child","agent":"synthetic","state":"completed"},"time":{"created":141}}'),
('msg_missing_media', 'ses_main', 'user', 25, 142, 142, '{"time":{"created":142},"text":"","files":[{"mime":"image/png","source":{"type":"inline"},"name":"missing.png","uri":"media:ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"}]}'),
('msg_child', 'ses_child', 'user', 1, 1, 1, '{"text":"CHILD-ONLY-CONTENT"}'),
('msg_detached', 'ses_detached', 'user', 1, 1, 1, '{"text":"detached request"}'),
('msg_fork', 'ses_fork', 'user', 1, 1, 1, '{"text":"fork-owned retained context"}');
-- Ordinal 3 omits JSON time to test the reader's fallback to matched events.
INSERT INTO session_part VALUES
('msg_split', 'ses_main', 3, 'reasoning', NULL, 139, 139, '{"type":"reasoning","text":"Reasoning with event timing."}'),
('msg_split', 'ses_main', 0, 'text', NULL, 4, 4, '{"type":"text","text":"split answer","state":{"status":false,"content":"opaque provider state"}}'),
('msg_split', 'ses_main', 2, 'reasoning', NULL, 139, 139, '{"type":"reasoning","text":"","native":{"synthetic":{"summary":"Recorded separately from reasoning text."}},"time":{"created":100,"completed":125}}'),
('msg_split', 'ses_main', 1, 'tool', 'call_split', 4, 4, '{"type":"tool","id":"call_split","name":"fixture_file","time":{"created":4,"completed":4},"state":{"status":"completed","input":{},"content":[{"type":"text","text":"split tool output"},{"type":"file","mime":"text/plain","name":"split.txt","uri":"media:798a865ab962cce4f3bdb48a5da9da36124c4ecfb0eceea6fafb88c8ad216755"},{"type":"file","mime":"text/plain","name":"../missing.txt","uri":"media:eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"}]}}'),
('msg_split', 'ses_main', 4, 'reasoning', NULL, 139, 139, '{"type":"reasoning","text":"Reasoning without a duration."}'),
('msg_split', 'ses_main', 5, 'tool', 'call_shell_saved', 130, 131, '{"type":"tool","id":"call_shell_saved","name":"shell","time":{"created":130,"ran":130,"completed":131},"state":{"status":"completed","input":{"command":"printf sample","background":true},"metadata":{"status":"running","shellID":"sh_saved","truncated":false},"content":[{"type":"text","text":"Command moved to the background (shell ID: sh_saved).\nOutput is streaming to: /synthetic/output/sh_saved"}]}}'),
('msg_split', 'ses_main', 6, 'tool', 'call_shell_consumed', 130, 131, '{"type":"tool","id":"call_shell_consumed","name":"shell","time":{"created":130,"ran":130,"completed":131},"state":{"status":"completed","input":{"command":"printf sample","background":true},"metadata":{"status":"running","shellID":"sh_consumed","truncated":false},"content":[{"type":"text","text":"Command moved to the background (shell ID: sh_consumed).\nOutput is streaming to: /synthetic/output/sh_consumed"}]}}');
INSERT INTO event_sequence VALUES ('ses_main', 29, NULL), ('ses_child', 2, NULL), ('ses_fork', 3, NULL);
INSERT INTO event VALUES
('evt_instruction_initial', 'ses_main', 1, 1, 'session.instructions.updated.2', '{"sessionID":"ses_main","delta":{"api/deleted":"4f1cf8d86a66caf554db9ac662dfe98a531cc614c2c4309a5e04c5f74912d3fd","api/rules":"4f1cf8d86a66caf554db9ac662dfe98a531cc614c2c4309a5e04c5f74912d3fd"}}'),
('evt_instruction', 'ses_main', 6, 6, 'session.instructions.updated.2', '{"sessionID":"ses_main","delta":{"api/deleted":"removed","api/rules":"c6f3c2883e2f62d62929fb9ee0a98ce91fbce5fcc5d1076ec95d8d2839b416c1"},"text":"The context under \"deleted\" no longer applies. Disregard it.\n\nThe context under \"rules\" changed and supersedes the previous value:\n<context key=\"rules\">\nretired\n</context>"}'),
('evt_tool', 'ses_main', 7, 7, 'session.tool.failed.2', '{"sessionID":"ses_main","content":[{"uri":"media:dd2bf3282325d2e67286772e2f8119ec7a19f73a416f1a41e4b0c4c514d7acd5","mime":"text/plain","type":"file"}],"error":{"message":"synthetic tool failure"}}'),
('evt_queue', 'ses_main', 8, 8, 'session.inbox.enqueued.1', '{"sessionID":"ses_main","item":{"payload":{"text":"retained queued source","files":[{"mime":"text/plain","uri":"media:a8dfbdec100174316bc8656e1e50cdbf96c2fa90c9dcf43f72d92b59fa96046e"}]},"type":"user"}}'),
('evt_removed', 'ses_main', 9, 9, 'session.message.removed.1', '{"messageID":"msg_removed","future":"retained event"}'),
('evt_reasoning_started', 'ses_main', 10, 100, 'session.reasoning.started.1', '{"sessionID":"ses_main","assistantMessageID":"msg_split","ordinal":2}'),
('evt_reasoning_ended', 'ses_main', 11, 125, 'session.reasoning.ended.1', '{"sessionID":"ses_main","assistantMessageID":"msg_split","ordinal":2,"text":"","native":{"synthetic":{"summary":"Recorded separately from reasoning text."}}}'),
('evt_reasoning_next_started', 'ses_main', 12, 126, 'session.reasoning.started.1', '{"sessionID":"ses_main","assistantMessageID":"msg_split","ordinal":3}'),
('evt_reasoning_next_ended', 'ses_main', 13, 129, 'session.reasoning.ended.1', '{"sessionID":"ses_main","assistantMessageID":"msg_split","ordinal":3,"text":"Reasoning with event timing."}'),
('evt_nested', 'ses_main', 14, 130, 'session.synthetic.1', '{"sessionID":"ses_main","text":"Instructions from: /synthetic/project/sample/AGENTS.md\nUse sample settings.","description":"Loaded sample/AGENTS.md","metadata":{"instruction":{"paths":["/synthetic/project/sample/AGENTS.md"]}}}'),
('evt_instruction_current', 'ses_main', 15, 130, 'session.instructions.updated.2', '{"sessionID":"ses_main","delta":{"api/rules":"694df57a7909d9f9edbd3acb4ccfce5fbee156fab749383121f17fef16bbab57"},"text":"The context under \"rules\" changed and supersedes the previous value:\n<context key=\"rules\">\ncurrent\n</context>"}'),
('evt_deliver_shell_saved', 'ses_main', 17, 140, 'session.inbox.delivered.1', '{"sessionID":"ses_main","inboxID":"msg_shell_saved"}'),
('evt_deliver_shell_consumed', 'ses_main', 19, 140, 'session.inbox.delivered.1', '{"sessionID":"ses_main","inboxID":"msg_shell_consumed"}'),
('evt_deliver_child_first', 'ses_main', 21, 141, 'session.inbox.delivered.1', '{"sessionID":"ses_main","inboxID":"msg_child_first"}'),
('evt_deliver_child_next', 'ses_main', 23, 141, 'session.inbox.delivered.1', '{"sessionID":"ses_main","inboxID":"msg_child_next"}'),
('evt_nested_reverted', 'ses_main', 27, 153, 'session.synthetic.1', '{"sessionID":"ses_main","text":"Instructions from: /synthetic/project/other/AGENTS.md\nUse other settings.","description":"Loaded other/AGENTS.md","metadata":{"instruction":{"paths":["/synthetic/project/other/AGENTS.md"]}}}'),
('evt_revert', 'ses_main', 28, 154, 'session.revert.committed.1', '{"sessionID":"ses_main","to":"msg_reverted_user"}'),
('evt_fork', 'ses_fork', 2, 1, 'session.forked.2', '{"sessionID":"ses_fork","parentID":"ses_main","instructions":{"api/fork":"0d96adb0259ab76fd91a4abe6bb3ed8fbf9a11c29e317f599e410fcfc949360e"}}');
-- Inbox admission keeps the notification ID in inboxID. Delivery uses it as the message ID.
INSERT INTO event
SELECT 'evt_enqueue_' || substr(id, 5), session_id, seq - 1, time_created, 'session.inbox.enqueued.1',
       json_object('sessionID', session_id, 'inboxID', id,
           'item', json_object('type', 'synthetic', 'delivery', 'steer', 'payload', json_remove(data, '$.time')))
FROM session_message
WHERE id IN ('msg_shell_saved', 'msg_shell_consumed', 'msg_child_first', 'msg_child_next');
INSERT INTO session_inbox VALUES
('inbox_current', 'ses_main', 'user', '{"text":"queued request","files":[{"mime":"text/plain","uri":"media:a8dfbdec100174316bc8656e1e50cdbf96c2fa90c9dcf43f72d92b59fa96046e"}]}', 'queued', 29, 155);
INSERT INTO instruction_entry VALUES
('ses_main', 'rules', '"current"', 0, 1, 130),
('ses_main', 'deleted', NULL, 1, 1, 6);
INSERT INTO instruction_state VALUES
('ses_main', 1, 15, '{"api/deleted":"4f1cf8d86a66caf554db9ac662dfe98a531cc614c2c4309a5e04c5f74912d3fd","api/rules":"4f1cf8d86a66caf554db9ac662dfe98a531cc614c2c4309a5e04c5f74912d3fd"}', '{"api/rules":"694df57a7909d9f9edbd3acb4ccfce5fbee156fab749383121f17fef16bbab57"}');
INSERT INTO instruction_blob VALUES
('4f1cf8d86a66caf554db9ac662dfe98a531cc614c2c4309a5e04c5f74912d3fd', '"initial"'),
('694df57a7909d9f9edbd3acb4ccfce5fbee156fab749383121f17fef16bbab57', '"current"'),
('c6f3c2883e2f62d62929fb9ee0a98ce91fbce5fcc5d1076ec95d8d2839b416c1', '"retired"'),
('0d96adb0259ab76fd91a4abe6bb3ed8fbf9a11c29e317f599e410fcfc949360e', '"fork baseline"'),
('34dd830a7088d2242b635c33961974c34d0b3f8398d12f4d50a8d97cde9c5996', '"unrelated"');
INSERT INTO blob VALUES
('2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824', 'text/plain', 5, NULL, NULL, X'68656c6c6f', 1),
('ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad', 'text/plain', 3, NULL, NULL, X'616263', 1),
('798a865ab962cce4f3bdb48a5da9da36124c4ecfb0eceea6fafb88c8ad216755', 'text/plain', 10, NULL, NULL, X'73706c69742d6f6e6c79', 4),
('dd2bf3282325d2e67286772e2f8119ec7a19f73a416f1a41e4b0c4c514d7acd5', 'text/plain', 10, NULL, NULL, X'6576656e742d6f6e6c79', 1),
('a8dfbdec100174316bc8656e1e50cdbf96c2fa90c9dcf43f72d92b59fa96046e', 'text/plain', 11, NULL, NULL, X'7175657565642d6f6e6c79', 1),
('34dd830a7088d2242b635c33961974c34d0b3f8398d12f4d50a8d97cde9c5996', 'text/plain', 9, NULL, NULL, X'756e72656c61746564', 1);
-- Omit a blob_ref for the split tool so the tool descriptor is its only proof.
INSERT INTO blob_ref VALUES ('ses_main', 'msg_user', '2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824', 2);
INSERT INTO job VALUES
('msg_shell_saved', 'sh_saved', 'ses_main', NULL, 'shell', 'printf sample', 'completed', 'sample', NULL, '{"kind":"shell","sessionID":"ses_main","shellID":"sh_saved","command":"printf sample"}', 130, 140),
('notify_main', 'job_main', 'ses_main', 'ses_child', 'subagent', 'Owned child result', 'completed', 'parent-owned child summary', 'retained job error', '{"kind":"subagent","parentSessionID":"ses_main","childSessionID":"ses_child","agent":"synthetic","description":"owned work"}', 1, 2),
('notify_other', 'job_other', 'ses_child', 'ses_main', 'subagent', 'Other job', 'completed', 'UNRELATED-JOB-CONTENT', NULL, '{}', 1, 2);
INSERT INTO credential VALUES ('synthetic', 'EXCLUDED-GLOBAL-VALUE');
INSERT INTO schedule VALUES ('synthetic', 'ses_main', 'EXCLUDED-SCHEDULE-VALUE');
