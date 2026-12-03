-- Synthetic Cursor IDE global store (`User/globalStorage/state.vscdb`).
CREATE TABLE cursorDiskKV (key TEXT PRIMARY KEY, value BLOB);
INSERT INTO cursorDiskKV VALUES (
    'composerData:synthetic-ide-composer',
    '{"composerId":"synthetic-ide-composer","workspaceId":"synthetic-workspace","name":"Synthetic native title","fullConversationHeadersOnly":[{"bubbleId":"synthetic-user"},{"bubbleId":"synthetic-assistant"}],"unknown":true}'
);
INSERT INTO cursorDiskKV VALUES ('bubbleId:synthetic-ide-composer:synthetic-user', '{"bubbleId":"synthetic-user","type":1,"text":"Synthetic prompt"}');
INSERT INTO cursorDiskKV VALUES ('bubbleId:synthetic-ide-composer:synthetic-assistant', '{"bubbleId":"synthetic-assistant","type":2,"text":"Synthetic reply"}');
INSERT INTO cursorDiskKV VALUES ('bubbleId:synthetic-ide-composer:unreferenced', 'do not capture');
INSERT INTO cursorDiskKV VALUES ('unrelated.global.state', 'do not capture');
