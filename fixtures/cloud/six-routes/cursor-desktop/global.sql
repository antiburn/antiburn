CREATE TABLE cursorDiskKV (key TEXT PRIMARY KEY, value BLOB);
CREATE TABLE composerHeaders (composerId TEXT PRIMARY KEY, workspaceId TEXT, value TEXT);
INSERT INTO composerHeaders VALUES ('synthetic-desktop-composer', 'synthetic-desktop', '{}');
INSERT INTO cursorDiskKV VALUES (
    'composerData:synthetic-desktop-composer',
    '{"_v":18,"composerId":"synthetic-desktop-composer","fullConversationHeadersOnly":[],"conversationMap":{},"headerLog":{"generation":"synthetic-generation","chunkCount":1,"chunkSize":256,"count":2}}'
);
INSERT INTO cursorDiskKV VALUES (
    'composerConvHeaders:synthetic-desktop-composer:000000',
    '[{"bubbleId":"desktop-user","type":1},{"bubbleId":"desktop-reply","type":2}]'
);
INSERT INTO cursorDiskKV VALUES ('bubbleId:synthetic-desktop-composer:desktop-user', '{"bubbleId":"desktop-user","type":1,"createdAt":1767225601000,"text":"Synthetic Desktop prompt"}');
INSERT INTO cursorDiskKV VALUES ('bubbleId:synthetic-desktop-composer:desktop-reply', '{"bubbleId":"desktop-reply","type":2,"createdAt":1767225602000,"text":"Synthetic Desktop reply"}');
INSERT INTO cursorDiskKV VALUES ('bubbleId:synthetic-desktop-composer:unreferenced', 'do not capture');
